mod flow;
mod icons;
mod theme;
mod tree_model;

use flow::{ChangeKind, LoadedPatch, PrDetail, PrSummary, RepoSnapshot, SessionToken, StatusEntry};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    diff::{Diff, DiffFile, DiffMode, DiffState},
    input::{Input, InputContentType, InputEvent, InputState},
    list::ListItem,
    menu::PopupMenuItem,
    resizable::{h_resizable, resizable_panel},
    tree::{tree, TreeState},
    ActiveTheme, Disableable, Root, Sizable, WindowExt,
};
use std::{collections::HashMap, env, path::PathBuf, rc::Rc};
use theme::colors;
use tree_model::{build_tree, CheckState, NodeMeta};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Changes,
    History,
    Prs,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChangesView {
    Tree,
    Flat,
}

struct Workbench {
    repo_path: Option<PathBuf>,
    snapshot: RepoSnapshot,
    selected_entry: Option<StatusEntry>,
    active_patch: Option<LoadedPatch>,
    diff_state: Entity<DiffState>,
    diff_mode: DiffMode,
    tree_state: Entity<TreeState>,
    node_meta: HashMap<String, NodeMeta>,
    prs: Vec<PrSummary>,
    selected_pr: Option<PrDetail>,
    session_token: Option<SessionToken>,
    tab: SidebarTab,
    changes_view: ChangesView,
    show_guide: bool,
    cli_detected: Option<String>,
    cli_checked: bool,
    copied_snippet: Option<&'static str>,
    show_output: bool,
    output_log: Vec<String>,
    busy: bool,
    status_message: String,
    is_error: bool,
    filter_input: Entity<InputState>,
    commit_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl Workbench {
    fn new(initial_repo: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter files…"));
        let commit_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Describe your changes…"));
        let diff_state = cx.new(|cx| DiffState::new(Vec::<DiffFile>::new(), cx));
        let tree_state = cx.new(|cx| TreeState::new(cx));

        let filter_sub = cx.subscribe(&filter_input, |view, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                view.rebuild_tree(cx);
                cx.notify();
            }
        });

        let show_guide = initial_repo.is_none();
        let mut this = Self {
            repo_path: initial_repo,
            snapshot: RepoSnapshot::default(),
            selected_entry: None,
            active_patch: None,
            diff_state,
            diff_mode: DiffMode::Unified,
            tree_state,
            node_meta: HashMap::new(),
            prs: Vec::new(),
            selected_pr: None,
            session_token: None,
            tab: SidebarTab::Changes,
            changes_view: ChangesView::Tree,
            show_guide,
            cli_detected: None,
            cli_checked: false,
            copied_snippet: None,
            show_output: false,
            output_log: Vec::new(),
            busy: false,
            status_message: "Ready.".into(),
            is_error: false,
            filter_input,
            commit_input,
            _subscriptions: vec![filter_sub],
        };

        this.probe_cli(cx);
        if this.repo_path.is_some() {
            this.refresh(cx);
        }
        this
    }

    fn probe_cli(&mut self, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async move { flow::probe_flow_cli() });
        cx.spawn(async move |this, cx| {
            let detected = task.await;
            let _ = this.update(cx, |view, cx| {
                view.cli_detected = detected;
                view.cli_checked = true;
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_snippet(&mut self, key: &'static str, text: &'static str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        self.copied_snippet = Some(key);
        self.status_message = "Copied command to clipboard.".into();
        self.is_error = false;
        cx.notify();
    }

    fn log_output(&mut self, msg: String, is_error: bool) {
        let safe = flow::redact_secret(&msg, self.session_token.as_ref());
        self.status_message = safe.clone();
        self.is_error = is_error;
        self.output_log.push(safe);
        if self.output_log.len() > 200 {
            self.output_log.remove(0);
        }
    }

    fn rebuild_tree(&mut self, cx: &mut Context<Self>) {
        let filter = self.filter_input.read(cx).value().to_string();
        let (items, meta) = build_tree(&self.snapshot.entries, &filter);
        self.node_meta = meta;
        self.tree_state.update(cx, |state, cx| {
            state.set_items(items, cx);
        });
    }

    fn apply_patch(&mut self, loaded: Option<LoadedPatch>, cx: &mut Context<Self>) {
        let files = loaded
            .as_ref()
            .and_then(|p| p.patch.as_deref())
            .and_then(|raw| DiffFile::parse(raw).ok())
            .unwrap_or_default();
        let mode = self.diff_mode;
        self.diff_state.update(cx, |state, cx| {
            state.set_mode(mode, cx);
            state.set_files(files, cx);
        });
        self.active_patch = loaded;
    }

    fn open_folder_dialog(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let start = self.repo_path.clone();
        let rx = cx.background_executor().spawn(async move {
            let mut dialog = rfd::FileDialog::new().set_title("Open FlowState Workspace");
            if let Some(dir) = start {
                dialog = dialog.set_directory(dir);
            }
            dialog.pick_folder()
        });

        cx.spawn(async move |this, cx| {
            if let Some(folder) = rx.await {
                let _ = this.update(cx, |view, cx| {
                    view.repo_path = Some(folder);
                    view.show_guide = false;
                    view.selected_entry = None;
                    view.apply_patch(None, cx);
                    view.refresh(cx);
                });
            }
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo_path.clone() else {
            return;
        };
        self.busy = true;
        self.status_message = "Refreshing workspace…".into();
        self.is_error = false;
        cx.notify();

        let prev_selected = self.selected_entry.clone();
        let task = cx.background_executor().spawn(async move {
            let snap = flow::load_snapshot(&repo);
            let next_selected = prev_selected
                .and_then(|prev| {
                    snap.entries
                        .iter()
                        .find(|e| e.path == prev.path && e.kind == prev.kind)
                        .or_else(|| snap.entries.iter().find(|e| e.path == prev.path))
                        .cloned()
                })
                .or_else(|| snap.entries.first().cloned());

            let patch = match (&next_selected, snap.pending_recovery) {
                (Some(entry), false) => flow::load_patch_for_entry(&repo, entry).ok(),
                _ => None,
            };
            (snap, next_selected, patch)
        });

        cx.spawn(async move |this, cx| {
            let (snap, next_selected, patch) = task.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                if let Some(err) = snap.error.clone() {
                    view.log_output(err, true);
                } else {
                    let msg = format!(
                        "`{}` — {} change(s), {} commit(s), {} ignored.",
                        snap.branch,
                        snap.entries.len(),
                        snap.commits.len(),
                        snap.ignored_count
                    );
                    view.status_message = msg;
                    view.is_error = false;
                }
                view.snapshot = snap;
                view.selected_entry = next_selected;
                view.rebuild_tree(cx);
                view.apply_patch(patch, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn select_entry(&mut self, entry: StatusEntry, cx: &mut Context<Self>) {
        let Some(repo) = self.repo_path.clone() else {
            return;
        };
        self.show_guide = false;
        self.selected_entry = Some(entry.clone());
        self.apply_patch(None, cx);
        cx.notify();

        let task = cx
            .background_executor()
            .spawn(async move { flow::load_patch_for_entry(&repo, &entry) });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(loaded) => view.apply_patch(Some(loaded), cx),
                    Err(err) => view.log_output(format!("Diff error: {err}"), true),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_repo_action<F>(&mut self, label: String, action: F, cx: &mut Context<Self>)
    where
        F: FnOnce(PathBuf) -> anyhow::Result<String> + Send + 'static,
    {
        if self.busy {
            return;
        }
        let Some(repo) = self.repo_path.clone() else {
            return;
        };
        self.busy = true;
        self.status_message = format!("{label}…");
        self.is_error = false;
        cx.notify();

        let task = cx.background_executor().spawn(async move { action(repo) });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(msg) => {
                        view.log_output(msg, false);
                        view.refresh(cx);
                    }
                    Err(err) => {
                        view.log_output(format!("{label} failed: {err}"), true);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn stage_path(&mut self, rel: String, cx: &mut Context<Self>) {
        if self.snapshot.pending_recovery {
            return;
        }
        let label = format!("Staging `{rel}`");
        self.run_repo_action(label, move |repo| flow::stage_path(&repo, &rel), cx);
    }

    fn unstage_path(&mut self, rel: String, cx: &mut Context<Self>) {
        if self.snapshot.pending_recovery {
            return;
        }
        let label = format!("Unstaging `{rel}`");
        self.run_repo_action(label, move |repo| flow::unstage_path(&repo, &rel), cx);
    }

    fn confirm_discard(&mut self, meta: NodeMeta, window: &mut Window, cx: &mut Context<Self>) {
        if self.snapshot.pending_recovery || !meta.can_discard() {
            return;
        }
        let rel = meta.rel_path.clone();
        let desc = if meta.is_dir {
            format!(
                "Restore tracked files under `{rel}/` back to HEAD? Unstaged local edits inside this folder will be lost. Untracked files are untouched."
            )
        } else {
            format!(
                "Restore `{rel}` back to HEAD? Local edits to this file will be lost."
            )
        };
        let entity = cx.entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let entity = entity.clone();
            let rel = rel.clone();
            dialog
                .confirm()
                .title("Discard Changes")
                .description(desc.clone())
                .on_ok(move |_, _, cx| {
                    let rel = rel.clone();
                    entity.update(cx, |view, cx| {
                        let label = format!("Discarding `{rel}`");
                        view.run_repo_action(
                            label,
                            move |repo| flow::discard_path(&repo, &rel),
                            cx,
                        );
                    });
                    true
                })
        });
    }

    fn open_new_branch_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.snapshot.pending_recovery || self.repo_path.is_none() {
            return;
        }
        let branch_input = cx.new(|cx| InputState::new(window, cx).placeholder("feat/my-branch"));
        let entity = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let branch_input = branch_input.clone();
            let entity = entity.clone();
            dialog
                .title("Create Branch")
                .child(Input::new(&branch_input))
                .on_ok(move |_, _, cx| {
                    let name = branch_input.read(cx).value().to_string();
                    if name.trim().is_empty() {
                        return false;
                    }
                    entity.update(cx, |view, cx| {
                        let label = format!("Creating branch `{}`", name.trim());
                        view.run_repo_action(
                            label,
                            move |repo| flow::create_branch(&repo, &name),
                            cx,
                        );
                    });
                    true
                })
        });
    }

    fn ignore_add_path(&mut self, rel: String, is_dir: bool, cx: &mut Context<Self>) {
        if self.snapshot.pending_recovery {
            return;
        }
        let label = format!("Adding `{rel}` to .flowignore");
        self.run_repo_action(label, move |repo| flow::ignore_add(&repo, &rel, is_dir), cx);
    }

    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.snapshot.pending_recovery {
            return;
        }
        let Some(repo) = self.repo_path.clone() else {
            return;
        };
        let message = self.commit_input.read(cx).value().to_string();
        if message.trim().is_empty() {
            self.log_output("Enter a commit message first.".into(), true);
            cx.notify();
            return;
        }
        self.busy = true;
        self.status_message = "Committing staged changes…".into();
        self.is_error = false;
        cx.notify();

        let task = cx
            .background_executor()
            .spawn(async move { flow::commit_staged(&repo, &message) });
        let commit_input = self.commit_input.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.busy = false;
                match result {
                    Ok(summary) => {
                        commit_input.update(cx, |state, cx| state.set_value("", window, cx));
                        view.log_output(summary, false);
                        view.refresh(cx);
                    }
                    Err(err) => {
                        view.log_output(format!("Commit failed: {err}"), true);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn switch_branch(&mut self, branch: String, cx: &mut Context<Self>) {
        if self.snapshot.pending_recovery || branch == self.snapshot.branch {
            return;
        }
        let label = format!("Switching to `{branch}`");
        self.run_repo_action(label, move |repo| flow::switch_branch(&repo, &branch), cx);
    }

    fn recover(&mut self, cx: &mut Context<Self>) {
        self.run_repo_action(
            "Running `flow recover`".into(),
            |repo| flow::recover_checkout(&repo),
            cx,
        );
    }

    fn open_token_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let has_token = self.session_token.is_some();
        let token_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("flowstate_pat_v1_…");
            state.set_masked(true, window, cx);
            state
        });
        let entity = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let token_input = token_input.clone();
            let save_entity = entity.clone();
            let clear_entity = entity.clone();
            let mut d = dialog
                .title("FORGE_TOKEN (RAM Only)")
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .child("Stored only in memory for this session and passed via subprocess env. Never saved to disk or logs."),
                        )
                        .child(
                            Input::new(&token_input)
                                .mask_toggle()
                                .content_type(InputContentType::Password),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    let raw = token_input.read(cx).value().to_string();
                    token_input.update(cx, |s, cx| s.set_value("", window, cx));
                    match SessionToken::new(raw) {
                        Ok(tok) => {
                            save_entity.update(cx, |view, cx| {
                                view.session_token = Some(tok);
                                view.log_output("Session token set in memory.".into(), false);
                                if view.tab == SidebarTab::Prs {
                                    view.load_prs(cx);
                                }
                                cx.notify();
                            });
                            true
                        }
                        Err(err) => {
                            save_entity.update(cx, |view, cx| {
                                view.log_output(format!("Invalid token: {err}"), true);
                                cx.notify();
                            });
                            false
                        }
                    }
                });
            if has_token {
                d = d.child(
                    div().pt_2().child(
                        Button::new("clear-token-btn")
                            .small()
                            .label("Clear Token from Memory")
                            .on_click(move |_, window, cx| {
                                clear_entity.update(cx, |view, cx| {
                                    if let Some(mut tok) = view.session_token.take() {
                                        tok.clear();
                                    }
                                    view.prs.clear();
                                    view.selected_pr = None;
                                    view.log_output("Session token cleared from memory.".into(), false);
                                    cx.notify();
                                });
                                window.close_dialog(cx);
                            }),
                    ),
                );
            }
            d
        });
    }

    fn open_remote_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.snapshot.pending_recovery || self.repo_path.is_none() {
            return;
        }
        let default_origin = self
            .snapshot
            .origin
            .clone()
            .unwrap_or_else(|| "http://127.0.0.1:8080".into());
        let default_repo = self.snapshot.remote.clone().unwrap_or_default();
        let replace = self.snapshot.remote.is_some();
        let server_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("https://forge.example.com");
            s.set_value(default_origin, window, cx);
            s
        });
        let slug_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("owner/name");
            s.set_value(default_repo, window, cx);
            s
        });
        let entity = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let server_input = server_input.clone();
            let slug_input = slug_input.clone();
            let entity = entity.clone();
            dialog
                .title(if replace {
                    "Update Remote"
                } else {
                    "Add Remote"
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(div().text_xs().child("Server origin (HTTPS or loopback HTTP)"))
                        .child(Input::new(&server_input))
                        .child(div().text_xs().child("Repository (owner/name)"))
                        .child(Input::new(&slug_input)),
                )
                .on_ok(move |_, _, cx| {
                    let server = server_input.read(cx).value().to_string();
                    let slug = slug_input.read(cx).value().to_string();
                    entity.update(cx, |view, cx| {
                        let label = format!("Configuring remote `{}`", slug.trim());
                        view.run_repo_action(
                            label,
                            move |repo| flow::configure_remote(&repo, &server, &slug, replace),
                            cx,
                        );
                    });
                    true
                })
        });
    }

    fn open_clone_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.session_token.is_none() {
            self.log_output("Set FORGE_TOKEN first before cloning.".into(), true);
            self.open_token_dialog(window, cx);
            return;
        }
        let server_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("http://127.0.0.1:8080");
            s.set_value("http://127.0.0.1:8080", window, cx);
            s
        });
        let slug_input = cx.new(|cx| InputState::new(window, cx).placeholder("owner/name"));
        let dir_input = cx.new(|cx| InputState::new(window, cx).placeholder("C:\\path\\to\\new-folder"));
        let entity = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let server_input = server_input.clone();
            let slug_input = slug_input.clone();
            let dir_input = dir_input.clone();
            let entity = entity.clone();
            dialog
                .title("Clone Repository")
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(div().text_xs().child("Server origin (HTTPS or loopback HTTP)"))
                        .child(Input::new(&server_input))
                        .child(div().text_xs().child("Repository (owner/name)"))
                        .child(Input::new(&slug_input))
                        .child(div().text_xs().child("Target local folder"))
                        .child(Input::new(&dir_input)),
                )
                .on_ok(move |_, _, cx| {
                    let server = server_input.read(cx).value().to_string();
                    let slug = slug_input.read(cx).value().to_string();
                    let dir = PathBuf::from(dir_input.read(cx).value().trim().to_owned());
                    if dir.as_os_str().is_empty() {
                        return false;
                    }
                    entity.update(cx, |view, cx| {
                        let Some(token) = view.session_token.clone() else {
                            view.log_output("Session token not set.".into(), true);
                            return;
                        };
                        view.busy = true;
                        view.status_message = format!("Cloning `{}`…", slug.trim());
                        view.is_error = false;
                        cx.notify();
                        let dir_for_task = dir.clone();
                        let task = cx.background_executor().spawn(async move {
                            flow::clone_repo(&dir_for_task, &server, &slug, &token)
                        });
                        cx.spawn(async move |this, cx| {
                            let res = task.await;
                            let _ = this.update(cx, |view, cx| {
                                view.busy = false;
                                match res {
                                    Ok(msg) => {
                                        view.repo_path = Some(dir);
                                        view.show_guide = false;
                                        view.selected_entry = None;
                                        view.apply_patch(None, cx);
                                        view.log_output(msg, false);
                                        view.refresh(cx);
                                    }
                                    Err(err) => {
                                        view.log_output(format!("Clone failed: {err}"), true);
                                        cx.notify();
                                    }
                                }
                            });
                        })
                        .detach();
                    });
                    true
                })
        });
    }

    fn remote_and_token(&self) -> Option<(PathBuf, String, SessionToken)> {
        let repo = self.repo_path.clone()?;
        let origin = self.snapshot.origin.clone()?;
        let token = self.session_token.clone()?;
        Some((repo, origin, token))
    }

    fn push(&mut self, cx: &mut Context<Self>) {
        if self.snapshot.pending_recovery {
            return;
        }
        let Some((_, origin, token)) = self.remote_and_token() else {
            self.log_output("Configure a remote and set FORGE_TOKEN before pushing.".into(), true);
            cx.notify();
            return;
        };
        self.run_repo_action(
            format!("Pushing `{}`", self.snapshot.branch),
            move |repo| flow::push_branch(&repo, &origin, &token),
            cx,
        );
    }

    fn pull(&mut self, cx: &mut Context<Self>) {
        if self.snapshot.pending_recovery {
            return;
        }
        let Some((_, origin, token)) = self.remote_and_token() else {
            self.log_output("Configure a remote and set FORGE_TOKEN before pulling.".into(), true);
            cx.notify();
            return;
        };
        self.run_repo_action(
            format!("Pulling `{}`", self.snapshot.branch),
            move |repo| flow::pull_branch(&repo, &origin, &token),
            cx,
        );
    }

    fn load_prs(&mut self, cx: &mut Context<Self>) {
        let Some((repo, origin, token)) = self.remote_and_token() else {
            return;
        };
        self.busy = true;
        self.status_message = "Loading pull requests…".into();
        self.is_error = false;
        cx.notify();
        let task = cx
            .background_executor()
            .spawn(async move { flow::pr_list(&repo, &origin, &token) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match res {
                    Ok(items) => {
                        view.status_message = format!("Loaded {} pull request(s).", items.len());
                        view.is_error = false;
                        view.prs = items;
                    }
                    Err(err) => view.log_output(format!("PR list failed: {err}"), true),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_pr(&mut self, number: i64, cx: &mut Context<Self>) {
        let Some((repo, origin, token)) = self.remote_and_token() else {
            return;
        };
        self.selected_entry = None;
        self.selected_pr = None;
        cx.notify();
        let task = cx
            .background_executor()
            .spawn(async move { flow::pr_show(&repo, &origin, number, &token) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(detail) => view.selected_pr = Some(detail),
                    Err(err) => view.log_output(format!("PR details failed: {err}"), true),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_create_pr_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.snapshot.pending_recovery || self.remote_and_token().is_none() {
            return;
        }
        let base_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("main");
            s.set_value("main", window, cx);
            s
        });
        let title_input = cx.new(|cx| InputState::new(window, cx).placeholder("Pull request title…"));
        let source = self.snapshot.branch.clone();
        let entity = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let base_input = base_input.clone();
            let title_input = title_input.clone();
            let entity = entity.clone();
            dialog
                .title(format!("New PR from `{source}`"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(div().text_xs().child("Target base branch"))
                        .child(Input::new(&base_input))
                        .child(div().text_xs().child("Title"))
                        .child(Input::new(&title_input)),
                )
                .on_ok(move |_, _, cx| {
                    let base = base_input.read(cx).value().to_string();
                    let title = title_input.read(cx).value().to_string();
                    if base.trim().is_empty() || title.trim().is_empty() {
                        return false;
                    }
                    entity.update(cx, |view, cx| {
                        let Some((repo, origin, token)) = view.remote_and_token() else {
                            return;
                        };
                        view.busy = true;
                        view.status_message = "Creating pull request…".into();
                        cx.notify();
                        let task = cx.background_executor().spawn(async move {
                            flow::pr_create(&repo, &origin, &base, &title, &token)
                        });
                        cx.spawn(async move |this, cx| {
                            let res = task.await;
                            let _ = this.update(cx, |view, cx| {
                                view.busy = false;
                                match res {
                                    Ok(pr) => {
                                        view.log_output(
                                            format!("Created PR #{}: {}", pr.number, pr.title),
                                            false,
                                        );
                                        view.load_prs(cx);
                                    }
                                    Err(err) => {
                                        view.log_output(format!("PR create failed: {err}"), true);
                                        cx.notify();
                                    }
                                }
                            });
                        })
                        .detach();
                    });
                    true
                })
        });
    }

    fn confirm_merge_pr(&mut self, pr: PrDetail, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.snapshot.pending_recovery || pr.status != "open" {
            return;
        }
        let number = pr.number;
        let desc = format!(
            "Merge PR #{number} (`{}` → `{}`)? Ensure branch protection requirements are satisfied.",
            pr.source, pr.target
        );
        let entity = cx.entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let entity = entity.clone();
            dialog
                .confirm()
                .title(format!("Merge PR #{number}"))
                .description(desc.clone())
                .on_ok(move |_, _, cx| {
                    entity.update(cx, |view, cx| {
                        let Some((repo, origin, token)) = view.remote_and_token() else {
                            return;
                        };
                        view.busy = true;
                        view.status_message = format!("Merging PR #{number}…");
                        cx.notify();
                        let task = cx.background_executor().spawn(async move {
                            flow::pr_merge(&repo, &origin, number, &token)
                        });
                        cx.spawn(async move |this, cx| {
                            let res = task.await;
                            let _ = this.update(cx, |view, cx| {
                                view.busy = false;
                                match res {
                                    Ok(merged) => {
                                        view.log_output(
                                            format!("Merged PR #{} ({}).", merged.number, merged.status),
                                            false,
                                        );
                                        view.selected_pr = None;
                                        view.load_prs(cx);
                                    }
                                    Err(err) => {
                                        view.log_output(format!("PR merge failed: {err}"), true);
                                        cx.notify();
                                    }
                                }
                            });
                        })
                        .detach();
                    });
                    true
                })
        });
    }

    fn toggle_diff_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        self.diff_mode = mode;
        self.diff_state.update(cx, |state, cx| {
            state.set_mode(mode, cx);
        });
        cx.notify();
    }

    fn render_rail_button(
        &self,
        id: &'static str,
        active: bool,
        icon: impl IntoElement,
        badge_count: Option<usize>,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .w(px(36.))
            .h(px(36.))
            .rounded(px(3.))
            .cursor_pointer()
            .border_1()
            .border_color(if active {
                colors::ACCENT_BORDER.opacity(0.45)
            } else {
                colors::TRANSPARENT
            })
            .bg(if active {
                colors::SELECTED_BG
            } else {
                colors::TRANSPARENT
            })
            .hover(|s| {
                s.bg(if active {
                    colors::SELECTED_STRONG
                } else {
                    colors::SURFACE
                })
            })
            .when(active, |el| {
                el.child(
                    div()
                        .absolute()
                        .left(px(-6.))
                        .top(px(6.))
                        .bottom(px(6.))
                        .w(px(2.))
                        .rounded_full()
                        .bg(colors::ACCENT),
                )
            })
            .child(icon)
            .when_some(badge_count.filter(|n| *n > 0), |el, n| {
                el.child(
                    div()
                        .absolute()
                        .top(px(2.))
                        .right(px(1.))
                        .px(px(4.))
                        .rounded_full()
                        .bg(colors::ACCENT)
                        .text_color(colors::SIDEBAR)
                        .text_size(px(9.))
                        .font_weight(FontWeight::BOLD)
                        .child(if n > 99 { "99+".into() } else { n.to_string() }),
                )
            })
            .on_click(cx.listener(on_click))
    }

    fn render_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let changes_active = !self.show_guide && self.tab == SidebarTab::Changes;
        let history_active = !self.show_guide && self.tab == SidebarTab::History;
        let prs_active = !self.show_guide && self.tab == SidebarTab::Prs;
        let guide_active = self.show_guide;
        let has_token = self.session_token.is_some();
        let changes_count = self.snapshot.entries.len();
        let open_prs_count = self.prs.iter().filter(|p| p.status == "open").count();

        div()
            .flex()
            .flex_col()
            .items_center()
            .flex_shrink_0()
            .w(px(48.))
            .h_full()
            .bg(colors::SIDEBAR)
            .border_r_1()
            .border_color(colors::BORDER)
            .pb_2()
            .child(
                div()
                    .id("rail-brand")
                    .flex()
                    .items_center()
                    .justify_center()
                    .w_full()
                    .h(px(44.))
                    .mb_2()
                    .border_b_1()
                    .border_color(colors::BORDER)
                    .cursor_pointer()
                    .hover(|s| s.bg(colors::SURFACE))
                    .child(icons::brand_mark(22., colors::ACCENT))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.show_guide = !view.show_guide || view.repo_path.is_none();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1p5()
                    .w_full()
                    .child(self.render_rail_button(
                        "rail-changes",
                        changes_active,
                        icons::changes(
                            18.,
                            if changes_active {
                                colors::ACCENT
                            } else {
                                colors::MUTED
                            },
                        ),
                        (changes_count > 0).then_some(changes_count),
                        |view, _, _, cx| {
                            view.tab = SidebarTab::Changes;
                            if view.repo_path.is_some() {
                                view.show_guide = false;
                            }
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(self.render_rail_button(
                        "rail-history",
                        history_active,
                        icons::history(
                            18.,
                            if history_active {
                                colors::ACCENT
                            } else {
                                colors::MUTED
                            },
                        ),
                        None,
                        |view, _, _, cx| {
                            view.tab = SidebarTab::History;
                            if view.repo_path.is_some() {
                                view.show_guide = false;
                            }
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(self.render_rail_button(
                        "rail-prs",
                        prs_active,
                        icons::pr(
                            18.,
                            if prs_active {
                                colors::ACCENT
                            } else {
                                colors::MUTED
                            },
                        ),
                        (open_prs_count > 0).then_some(open_prs_count),
                        |view, _, _, cx| {
                            view.tab = SidebarTab::Prs;
                            if view.repo_path.is_some() {
                                view.show_guide = false;
                            }
                            if view.remote_and_token().is_some() {
                                view.load_prs(cx);
                            }
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(self.render_rail_button(
                        "rail-guide",
                        guide_active,
                        icons::book(
                            18.,
                            if guide_active {
                                colors::ACCENT
                            } else {
                                colors::MUTED
                            },
                        ),
                        None,
                        |view, _, _, cx| {
                            view.show_guide = true;
                            cx.notify();
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .mt_auto()
                    .pt_2()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1p5()
                    .border_t_1()
                    .border_color(colors::BORDER)
                    .child(self.render_rail_button(
                        "rail-log",
                        self.show_output,
                        icons::terminal(
                            17.,
                            if self.show_output {
                                colors::ACCENT
                            } else {
                                colors::MUTED
                            },
                        ),
                        None,
                        |view, _, _, cx| {
                            view.show_output = !view.show_output;
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .id("rail-token")
                            .relative()
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(36.))
                            .h(px(36.))
                            .rounded(px(3.))
                            .cursor_pointer()
                            .border_1()
                            .border_color(if has_token {
                                colors::POSITIVE_BORDER
                            } else {
                                colors::BORDER
                            })
                            .bg(if has_token {
                                colors::POSITIVE_BG
                            } else {
                                colors::TRANSPARENT
                            })
                            .hover(|s| s.bg(colors::SURFACE))
                            .child(icons::key(
                                16.,
                                if has_token {
                                    colors::POSITIVE
                                } else {
                                    colors::MUTED
                                },
                            ))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_token_dialog(window, cx);
                            })),
                    ),
            )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let repo_label = self
            .repo_path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Get Started".into());
        let ab_badge = self.snapshot.ahead_behind.as_ref().map(|ab| {
            (ab.ahead, ab.behind)
        });
        let remote_label = self
            .snapshot
            .remote
            .clone()
            .unwrap_or_else(|| "Link remote".into());
        let has_remote = self.snapshot.remote.is_some() && self.snapshot.origin.is_some();
        let has_token = self.session_token.is_some();
        let can_sync = has_remote && has_token && !self.busy && !self.snapshot.pending_recovery;

        div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(44.))
            .pr_3()
            .border_b_1()
            .border_color(colors::BORDER)
            .bg(colors::SIDEBAR)
            .child(
                div()
                    .flex()
                    .items_center()
                    .h_full()
                    .gap_2()
                    .overflow_hidden()
                    // Flush active workspace location tab matching apps/web .workspace-location
                    .child(
                        div()
                            .relative()
                            .flex()
                            .items_center()
                            .gap_2()
                            .h_full()
                            .px_3()
                            .bg(colors::CANVAS)
                            .border_r_1()
                            .border_color(colors::BORDER)
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .right_0()
                                    .h(px(2.))
                                    .bg(colors::ACCENT),
                            )
                            .child(icons::folder(14., colors::ACCENT))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors::INK)
                                    .child(if self.show_guide && self.repo_path.is_none() {
                                        "Onboarding".to_owned()
                                    } else {
                                        repo_label
                                    }),
                            ),
                    )
                    .when(self.repo_path.is_some() && !self.snapshot.branch.is_empty(), |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .px_2()
                                .py(px(3.))
                                .rounded(px(3.))
                                .bg(colors::SURFACE)
                                .border_1()
                                .border_color(colors::BORDER)
                                .child(icons::branch(12., colors::ACCENT))
                                .child(
                                    div()
                                        .font_family("Consolas")
                                        .text_xs()
                                        .text_color(colors::INK)
                                        .child(self.snapshot.branch.clone()),
                                ),
                        )
                    })
                    .when_some(ab_badge, |el, (ahead, behind)| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .px_2()
                                .py(px(3.))
                                .rounded(px(3.))
                                .bg(colors::SURFACE)
                                .border_1()
                                .border_color(colors::BORDER)
                                .font_family("Consolas")
                                .text_xs()
                                .child(
                                    div()
                                        .text_color(if ahead > 0 {
                                            colors::POSITIVE
                                        } else {
                                            colors::MUTED
                                        })
                                        .child(format!("↑{ahead}")),
                                )
                                .child(
                                    div()
                                        .text_color(if behind > 0 {
                                            colors::WARNING
                                        } else {
                                            colors::MUTED
                                        })
                                        .child(format!("↓{behind}")),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .children(
                        self.snapshot
                            .branches
                            .iter()
                            .filter(|b| !b.current)
                            .take(2)
                            .map(|branch| {
                                let name = branch.name.clone();
                                Button::new(SharedString::from(format!("branch-{name}")))
                                    .xsmall()
                                    .label(name.clone())
                                    .disabled(self.busy || self.snapshot.pending_recovery)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.switch_branch(name.clone(), cx);
                                    }))
                            }),
                    )
                    .child(
                        Button::new("new-branch")
                            .xsmall()
                            .label("+ Branch")
                            .disabled(
                                self.busy
                                    || self.snapshot.pending_recovery
                                    || self.repo_path.is_none(),
                            )
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_new_branch_dialog(window, cx);
                            })),
                    )
                    .child(
                        Button::new("remote-btn")
                            .xsmall()
                            .label(remote_label)
                            .disabled(
                                self.busy
                                    || self.snapshot.pending_recovery
                                    || self.repo_path.is_none(),
                            )
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_remote_dialog(window, cx);
                            })),
                    )
                    .child(
                        Button::new("pull-btn")
                            .xsmall()
                            .label("Pull")
                            .disabled(!can_sync)
                            .on_click(cx.listener(|view, _, _, cx| view.pull(cx))),
                    )
                    .child(
                        Button::new("push-btn")
                            .xsmall()
                            .label("Push")
                            .when(can_sync, |b| b.primary())
                            .disabled(!can_sync)
                            .on_click(cx.listener(|view, _, _, cx| view.push(cx))),
                    )
                    .child(
                        Button::new("token-btn")
                            .xsmall()
                            .label(if has_token { "Token OK" } else { "Token" })
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_token_dialog(window, cx);
                            })),
                    )
                    .child(
                        Button::new("clone-btn")
                            .xsmall()
                            .label("Clone")
                            .disabled(self.busy)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_clone_dialog(window, cx);
                            })),
                    )
                    .child(
                        Button::new("open-folder")
                            .xsmall()
                            .label("Open")
                            .disabled(self.busy)
                            .on_click(cx.listener(|view, _, _, cx| view.open_folder_dialog(cx))),
                    )
                    .child(
                        Button::new("refresh")
                            .xsmall()
                            .icon(icons::refresh(13., colors::INK_SOFT))
                            .disabled(self.busy || self.repo_path.is_none())
                            .on_click(cx.listener(|view, _, _, cx| view.refresh(cx))),
                    ),
            )
    }

    fn render_recovery_banner(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_4()
            .py_2()
            .bg(colors::NEGATIVE_BG)
            .border_b_1()
            .border_color(colors::NEGATIVE_BORDER)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icons::warning(15., colors::NEGATIVE))
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors::NEGATIVE)
                            .child("Pending checkout recovery (.forge/checkout.json). Mutations are paused until recovery finishes."),
                    ),
            )
            .child(
                Button::new("run-recover")
                    .small()
                    .label("Run flow recover")
                    .disabled(self.busy)
                    .on_click(cx.listener(|view, _, _, cx| view.recover(cx))),
            )
    }

    fn badge_color(kind: ChangeKind) -> Rgba {
        match kind {
            ChangeKind::StagedAdd => colors::POSITIVE,
            ChangeKind::StagedModify => colors::TEAL,
            ChangeKind::StagedDelete => colors::NEGATIVE,
            ChangeKind::Modified => colors::WARNING,
            ChangeKind::Deleted => colors::NEGATIVE,
            ChangeKind::Untracked => colors::INFO,
        }
    }

    fn render_tree_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let meta_map = Rc::new(self.node_meta.clone());
        let selected_path = self.selected_entry.as_ref().map(|e| e.path.clone());
        let disabled = self.busy || self.snapshot.pending_recovery;
        let entity_for_row = cx.entity();
        let entity_for_menu = cx.entity();
        let meta_for_menu = meta_map.clone();
        let repo_for_menu = self.repo_path.clone();

        tree(&self.tree_state, move |ix, entry, _selected, _, _| {
            let id = entry.item().id.as_ref();
            let Some(meta) = meta_map.get(id).cloned() else {
                return ListItem::new(ix).child(entry.item().label.clone());
            };
            let is_selected = !meta.is_dir
                && selected_path
                    .as_deref()
                    .is_some_and(|p| p == meta.rel_path);
            let checked = meta.check == CheckState::Checked;
            let indeterminate = meta.check == CheckState::Indeterminate;
            let cb_entity = entity_for_row.clone();
            let cb_meta = meta.clone();
            let click_entity = entity_for_row.clone();
            let click_entry = meta.entry.clone();

            let row_content = div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .overflow_hidden()
                        .child(
                            Checkbox::new(SharedString::from(format!("cb-{id}")))
                                .checked(checked)
                                .indeterminate(indeterminate)
                                .disabled(disabled)
                                .on_click(move |_, _, cx| {
                                    let meta = cb_meta.clone();
                                    cb_entity.update(cx, |view, cx| {
                                        if meta.check == CheckState::Checked {
                                            view.unstage_path(meta.rel_path, cx);
                                        } else {
                                            view.stage_path(meta.rel_path, cx);
                                        }
                                    });
                                }),
                        )
                        .when(meta.is_dir, |el| el.child(icons::folder(13., colors::ACCENT)))
                        .child(
                            div()
                                .text_xs()
                                .text_color(if meta.is_dir {
                                    colors::INK_SOFT
                                } else {
                                    colors::INK
                                })
                                .font_weight(if meta.is_dir {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .truncate()
                                .child(meta.label.clone()),
                        ),
                )
                .child(match &meta.entry {
                    Some(e) => div()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(2.))
                        .bg(colors::SURFACE)
                        .font_family("Consolas")
                        .text_size(px(10.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(Self::badge_color(e.kind))
                        .child(e.kind.badge())
                        .into_any_element(),
                    None => div()
                        .font_family("Consolas")
                        .text_size(px(10.))
                        .text_color(colors::MUTED)
                        .child(format!("{}/{}", meta.staged_count, meta.file_count))
                        .into_any_element(),
                });

            ListItem::new(ix)
                .h(px(28.))
                .selected(is_selected)
                .when_some(click_entry, |item, e| {
                    item.on_click(move |_, _, cx| {
                        let e = e.clone();
                        click_entity.update(cx, |view, cx| {
                            view.select_entry(e, cx);
                        });
                    })
                })
                .child(row_content)
        })
        .context_menu(move |_, entry, menu, _, _| {
            let Some(meta) = meta_for_menu.get(entry.item().id.as_ref()).cloned() else {
                return menu;
            };
            let can_stage = !disabled && meta.check != CheckState::Checked;
            let can_unstage = !disabled && meta.check != CheckState::Unchecked;
            let can_discard = !disabled && meta.can_discard();
            let discard_label = match meta.discard_disabled_reason() {
                None if meta.is_dir => "Discard Folder Changes…".to_owned(),
                None => "Discard Changes…".to_owned(),
                Some(reason) if meta.is_dir => format!("Discard Folder ({reason})"),
                Some(reason) => format!("Discard ({reason})"),
            };

            let s_entity = entity_for_menu.clone();
            let s_rel = meta.rel_path.clone();
            let u_entity = entity_for_menu.clone();
            let u_rel = meta.rel_path.clone();
            let d_entity = entity_for_menu.clone();
            let d_meta = meta.clone();
            let i_entity = entity_for_menu.clone();
            let i_rel = meta.rel_path.clone();
            let i_dir = meta.is_dir;
            let r_repo = repo_for_menu.clone();
            let r_rel = meta.rel_path.clone();
            let c_rel = meta.rel_path.clone();

            menu.item(
                PopupMenuItem::new(if meta.is_dir { "Stage Folder" } else { "Stage" })
                    .disabled(!can_stage)
                    .on_click(move |_, _, cx| {
                        let rel = s_rel.clone();
                        s_entity.update(cx, |view, cx| view.stage_path(rel, cx));
                    }),
            )
            .item(
                PopupMenuItem::new(if meta.is_dir {
                    "Unstage Folder"
                } else {
                    "Unstage"
                })
                .disabled(!can_unstage)
                .on_click(move |_, _, cx| {
                    let rel = u_rel.clone();
                    u_entity.update(cx, |view, cx| view.unstage_path(rel, cx));
                }),
            )
            .separator()
            .item(
                PopupMenuItem::new(discard_label)
                    .disabled(!can_discard)
                    .on_click(move |_, window, cx| {
                        let meta = d_meta.clone();
                        d_entity.update(cx, |view, cx| view.confirm_discard(meta, window, cx));
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new("Add to .flowignore")
                    .disabled(disabled)
                    .on_click(move |_, _, cx| {
                        let rel = i_rel.clone();
                        i_entity.update(cx, |view, cx| view.ignore_add_path(rel, i_dir, cx));
                    }),
            )
            .item(
                PopupMenuItem::new("Reveal in File Manager")
                    .disabled(r_repo.is_none())
                    .on_click(move |_, _, _| {
                        if let Some(repo) = &r_repo {
                            let _ = flow::reveal_in_file_manager(repo, &r_rel);
                        }
                    }),
            )
            .item(PopupMenuItem::new("Copy Relative Path").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(c_rel.clone()));
            }))
        })
    }

    fn render_flat_group(
        &self,
        title: &str,
        items: Vec<StatusEntry>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let disabled = self.busy || self.snapshot.pending_recovery;

        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_0p5()
                    .child(
                        div()
                            .text_size(px(10.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors::MUTED)
                            .child(title.to_uppercase()),
                    )
                    .child(
                        div()
                            .font_family("Consolas")
                            .text_size(px(10.))
                            .text_color(colors::MUTED)
                            .child(items.len().to_string()),
                    ),
            )
            .children(items.into_iter().map(|entry| {
                let is_selected = self
                    .selected_entry
                    .as_ref()
                    .is_some_and(|s| s.path == entry.path && s.kind == entry.kind);
                let sel_entry = entry.clone();
                let act_rel = entry.path.clone();
                let is_staged = entry.kind.is_staged();
                let can_discard = entry.kind.is_tracked_unstaged();
                let discard_meta = NodeMeta {
                    rel_path: entry.path.clone(),
                    label: entry.path.clone(),
                    is_dir: false,
                    check: if is_staged {
                        CheckState::Checked
                    } else {
                        CheckState::Unchecked
                    },
                    file_count: 1,
                    staged_count: usize::from(is_staged),
                    untracked_count: usize::from(entry.kind == ChangeKind::Untracked),
                    entry: Some(entry.clone()),
                };

                div()
                    .id(SharedString::from(format!(
                        "flat-{}-{}",
                        entry.kind.badge(),
                        entry.path
                    )))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1p5()
                    .rounded(px(3.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if is_selected {
                        colors::ACCENT_BORDER.opacity(0.6)
                    } else {
                        colors::TRANSPARENT
                    })
                    .bg(if is_selected {
                        colors::SELECTED_BG
                    } else {
                        colors::TRANSPARENT
                    })
                    .hover(|s| s.bg(colors::SURFACE))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.select_entry(sel_entry.clone(), cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .overflow_hidden()
                            .child(
                                div()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(2.))
                                    .bg(colors::SURFACE)
                                    .font_family("Consolas")
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(Self::badge_color(entry.kind))
                                    .child(entry.kind.badge()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors::INK)
                                    .truncate()
                                    .child(entry.path.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(can_discard && !disabled, |el| {
                                let m = discard_meta.clone();
                                el.child(
                                    Button::new(SharedString::from(format!(
                                        "disc-{}",
                                        entry.path
                                    )))
                                    .xsmall()
                                    .label("Discard")
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.confirm_discard(m.clone(), window, cx);
                                    })),
                                )
                            })
                            .when(!disabled, |el| {
                                el.child(
                                    Button::new(SharedString::from(format!(
                                        "tog-{}-{}",
                                        entry.kind.badge(),
                                        entry.path
                                    )))
                                    .xsmall()
                                    .label(if is_staged { "Unstage" } else { "Stage" })
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        if is_staged {
                                            view.unstage_path(act_rel.clone(), cx);
                                        } else {
                                            view.stage_path(act_rel.clone(), cx);
                                        }
                                    })),
                                )
                            }),
                    )
            }))
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let staged_count = self
            .snapshot
            .entries
            .iter()
            .filter(|e| e.kind.is_staged())
            .count();
        let filter = self.filter_input.read(cx).value().to_string();
        let needle = filter.trim().to_ascii_lowercase();

        let title = match self.tab {
            SidebarTab::Changes => format!("Changes · {}", self.snapshot.entries.len()),
            SidebarTab::History => format!("History · {}", self.snapshot.commits.len()),
            SidebarTab::Prs => format!("Pull Requests · {}", self.prs.len()),
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors::SIDEBAR)
            .border_r_1()
            .border_color(colors::BORDER)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .h(px(40.))
                    .px_3()
                    .border_b_1()
                    .border_color(colors::BORDER)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(match self.tab {
                                SidebarTab::Changes => icons::changes(14., colors::ACCENT),
                                SidebarTab::History => icons::history(14., colors::ACCENT),
                                SidebarTab::Prs => icons::pr(14., colors::ACCENT),
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors::INK)
                                    .child(title),
                            ),
                    )
                    .when(self.tab == SidebarTab::Changes, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .border_1()
                                .border_color(colors::BORDER)
                                .rounded(px(3.))
                                .child(
                                    div()
                                        .id("view-tree")
                                        .px_1p5()
                                        .py(px(3.))
                                        .cursor_pointer()
                                        .bg(if self.changes_view == ChangesView::Tree {
                                            colors::SELECTED_BG
                                        } else {
                                            colors::TRANSPARENT
                                        })
                                        .child(icons::tree(
                                            13.,
                                            if self.changes_view == ChangesView::Tree {
                                                colors::ACCENT
                                            } else {
                                                colors::MUTED
                                            },
                                        ))
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.changes_view = ChangesView::Tree;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    div()
                                        .id("view-flat")
                                        .px_1p5()
                                        .py(px(3.))
                                        .border_l_1()
                                        .border_color(colors::BORDER)
                                        .cursor_pointer()
                                        .bg(if self.changes_view == ChangesView::Flat {
                                            colors::SELECTED_BG
                                        } else {
                                            colors::TRANSPARENT
                                        })
                                        .child(icons::list(
                                            13.,
                                            if self.changes_view == ChangesView::Flat {
                                                colors::ACCENT
                                            } else {
                                                colors::MUTED
                                            },
                                        ))
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.changes_view = ChangesView::Flat;
                                            cx.notify();
                                        })),
                                ),
                        )
                    }),
            )
            .when(self.tab == SidebarTab::Changes, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_2p5()
                        .py_2()
                        .border_b_1()
                        .border_color(colors::BORDER)
                        .child(icons::search(13., colors::MUTED))
                        .child(div().flex_1().child(Input::new(&self.filter_input))),
                )
            })
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_2()
                    .child(match self.tab {
                        SidebarTab::Changes => {
                            if self.snapshot.entries.is_empty() {
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap_2()
                                    .p_6()
                                    .child(icons::check(20., colors::POSITIVE))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors::INK)
                                            .child(if self.repo_path.is_none() {
                                                "No workspace open"
                                            } else {
                                                "Working tree clean"
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors::MUTED)
                                            .child(if self.repo_path.is_none() {
                                                "Open or clone a repository from the guide."
                                            } else {
                                                "Edits will appear here automatically."
                                            }),
                                    )
                                    .into_any_element()
                            } else {
                                match self.changes_view {
                                    ChangesView::Tree => div()
                                        .size_full()
                                        .child(self.render_tree_view(cx))
                                        .into_any_element(),
                                    ChangesView::Flat => {
                                        let keep = |e: &&StatusEntry| {
                                            needle.is_empty()
                                                || e.path.to_ascii_lowercase().contains(&needle)
                                        };
                                        let staged: Vec<_> = self
                                            .snapshot
                                            .entries
                                            .iter()
                                            .filter(|e| e.kind.is_staged())
                                            .filter(keep)
                                            .cloned()
                                            .collect();
                                        let changes: Vec<_> = self
                                            .snapshot
                                            .entries
                                            .iter()
                                            .filter(|e| e.kind.is_tracked_unstaged())
                                            .filter(keep)
                                            .cloned()
                                            .collect();
                                        let untracked: Vec<_> = self
                                            .snapshot
                                            .entries
                                            .iter()
                                            .filter(|e| e.kind == ChangeKind::Untracked)
                                            .filter(keep)
                                            .cloned()
                                            .collect();

                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_3()
                                            .child(self.render_flat_group("Staged", staged, cx))
                                            .child(self.render_flat_group("Changes", changes, cx))
                                            .child(self.render_flat_group(
                                                "Untracked",
                                                untracked,
                                                cx,
                                            ))
                                            .into_any_element()
                                    }
                                }
                            }
                        }
                        SidebarTab::History => div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .children(self.snapshot.commits.iter().map(|commit| {
                                let is_merge = commit.parents.len() > 1;
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .px_2p5()
                                    .py_2()
                                    .rounded(px(3.))
                                    .border_1()
                                    .border_color(colors::BORDER)
                                    .bg(colors::CANVAS)
                                    .hover(|s| s.bg(colors::SURFACE))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .w(px(6.))
                                                            .h(px(6.))
                                                            .rounded_full()
                                                            .bg(if is_merge {
                                                                colors::ACCENT
                                                            } else {
                                                                colors::FOCUS
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .font_family("Consolas")
                                                            .text_xs()
                                                            .text_color(colors::FOCUS)
                                                            .child(commit.short_id.clone()),
                                                    )
                                                    .when(is_merge, |el| {
                                                        el.child(
                                                            div()
                                                                .px_1()
                                                                .rounded(px(2.))
                                                                .bg(colors::SELECTED_BG)
                                                                .text_size(px(10.))
                                                                .text_color(colors::ACCENT)
                                                                .child(format!(
                                                                    "merge · {}",
                                                                    commit.parents.len()
                                                                )),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.))
                                                    .text_color(colors::MUTED)
                                                    .child(flow::format_timestamp(commit.timestamp)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors::INK)
                                            .truncate()
                                            .child(commit.message.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(colors::MUTED)
                                            .child(commit.username.clone()),
                                    )
                            }))
                            .when(self.snapshot.commits.is_empty(), |el| {
                                el.child(
                                    div()
                                        .p_4()
                                        .text_xs()
                                        .text_color(colors::MUTED)
                                        .child("No commits yet."),
                                )
                            })
                            .into_any_element(),
                        SidebarTab::Prs => {
                            let has_remote =
                                self.snapshot.remote.is_some() && self.snapshot.origin.is_some();
                            let has_token = self.session_token.is_some();
                            if !has_remote {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2p5()
                                    .p_3()
                                    .rounded(px(3.))
                                    .border_1()
                                    .border_color(colors::BORDER)
                                    .bg(colors::CANVAS)
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors::INK_SOFT)
                                            .child("Link a remote repository to browse and merge pull requests."),
                                    )
                                    .child(
                                        Button::new("prs-config-remote")
                                            .small()
                                            .primary()
                                            .label("Configure Remote")
                                            .disabled(
                                                self.busy
                                                    || self.snapshot.pending_recovery
                                                    || self.repo_path.is_none(),
                                            )
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.open_remote_dialog(window, cx);
                                            })),
                                    )
                                    .into_any_element()
                            } else if !has_token {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2p5()
                                    .p_3()
                                    .rounded(px(3.))
                                    .border_1()
                                    .border_color(colors::BORDER)
                                    .bg(colors::CANVAS)
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors::INK_SOFT)
                                            .child("Set a RAM-only FORGE_TOKEN to load pull requests securely."),
                                    )
                                    .child(
                                        Button::new("prs-set-token")
                                            .small()
                                            .primary()
                                            .label("Set RAM Token")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.open_token_dialog(window, cx);
                                            })),
                                    )
                                    .into_any_element()
                            } else {
                                let selected_num = self.selected_pr.as_ref().map(|p| p.number);
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                Button::new("pr-refresh")
                                                    .xsmall()
                                                    .label("Refresh")
                                                    .disabled(self.busy)
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.load_prs(cx);
                                                    })),
                                            )
                                            .child(
                                                Button::new("pr-new")
                                                    .xsmall()
                                                    .primary()
                                                    .label("+ New PR")
                                                    .disabled(
                                                        self.busy || self.snapshot.pending_recovery,
                                                    )
                                                    .on_click(cx.listener(|view, _, window, cx| {
                                                        view.open_create_pr_dialog(window, cx);
                                                    })),
                                            ),
                                    )
                                    .children(self.prs.iter().map(|pr| {
                                        let num = pr.number;
                                        let active = selected_num == Some(num);
                                        let (pill_fg, pill_bg, pill_border) =
                                            if pr.status == "merged" {
                                                (
                                                    colors::ACCENT,
                                                    colors::SELECTED_BG,
                                                    colors::ACCENT_BORDER,
                                                )
                                            } else {
                                                (
                                                    colors::POSITIVE,
                                                    colors::POSITIVE_BG,
                                                    colors::POSITIVE_BORDER,
                                                )
                                            };
                                        div()
                                            .id(SharedString::from(format!("pr-{num}")))
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .px_2p5()
                                            .py_2()
                                            .rounded(px(3.))
                                            .cursor_pointer()
                                            .border_1()
                                            .border_color(if active {
                                                colors::ACCENT_BORDER
                                            } else {
                                                colors::BORDER
                                            })
                                            .bg(if active {
                                                colors::SELECTED_BG
                                            } else {
                                                colors::CANVAS
                                            })
                                            .hover(|s| s.bg(colors::SURFACE))
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.show_guide = false;
                                                view.select_pr(num, cx);
                                            }))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .child(
                                                        div()
                                                            .font_family("Consolas")
                                                            .text_xs()
                                                            .text_color(colors::MUTED)
                                                            .child(format!("#{num}")),
                                                    )
                                                    .child(
                                                        div()
                                                            .px_1p5()
                                                            .py(px(1.))
                                                            .rounded(px(2.))
                                                            .border_1()
                                                            .border_color(pill_border)
                                                            .bg(pill_bg)
                                                            .text_size(px(10.))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(pill_fg)
                                                            .child(pr.status.clone()),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors::INK)
                                                    .truncate()
                                                    .child(pr.title.clone()),
                                            )
                                            .child(
                                                div()
                                                    .font_family("Consolas")
                                                    .text_size(px(10.))
                                                    .text_color(colors::MUTED)
                                                    .child(format!("{} → {}", pr.source, pr.target)),
                                            )
                                    }))
                                    .when(self.prs.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .p_3()
                                                .text_xs()
                                                .text_color(colors::MUTED)
                                                .child("No pull requests yet."),
                                        )
                                    })
                                    .into_any_element()
                            }
                        }
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .bg(colors::SIDEBAR)
                    .border_t_1()
                    .border_color(colors::BORDER)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors::MUTED)
                                    .child("COMMIT MESSAGE"),
                            )
                            .child(
                                div()
                                    .font_family("Consolas")
                                    .text_size(px(10.))
                                    .text_color(if staged_count > 0 {
                                        colors::POSITIVE
                                    } else {
                                        colors::MUTED
                                    })
                                    .child(format!("{staged_count} staged")),
                            ),
                    )
                    .child(Input::new(&self.commit_input))
                    .child(
                        Button::new("commit-btn")
                            .primary()
                            .label(if staged_count > 0 {
                                format!("Commit {staged_count} staged file(s)")
                            } else {
                                "Stage files to commit".to_owned()
                            })
                            .disabled(
                                self.busy
                                    || self.snapshot.pending_recovery
                                    || staged_count == 0
                                    || self.repo_path.is_none(),
                            )
                            .on_click(cx.listener(|view, _, window, cx| view.commit(window, cx))),
                    ),
            )
    }

    fn render_pr_detail_pane(&self, pr: &PrDetail, cx: &mut Context<Self>) -> impl IntoElement {
        let can_merge = pr.status == "open" && !self.busy && !self.snapshot.pending_recovery;
        let pr_clone = pr.clone();
        let (pill_fg, pill_bg, pill_border) = if pr.status == "merged" {
            (colors::ACCENT, colors::SELECTED_BG, colors::ACCENT_BORDER)
        } else {
            (colors::POSITIVE, colors::POSITIVE_BG, colors::POSITIVE_BORDER)
        };
        let protected_note = pr.review.is_some();

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors::CANVAS)
            .p_6()
            .gap_5()
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap_4()
                    .pb_4()
                    .border_b_1()
                    .border_color(colors::BORDER)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_family("Consolas")
                                            .text_sm()
                                            .text_color(colors::MUTED)
                                            .child(format!("#{}", pr.number)),
                                    )
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors::INK)
                                            .child(pr.title.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_xs()
                                    .child(
                                        div()
                                            .px_2()
                                            .py(px(2.))
                                            .rounded(px(3.))
                                            .border_1()
                                            .border_color(pill_border)
                                            .bg(pill_bg)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pill_fg)
                                            .child(pr.status.clone()),
                                    )
                                    .child(
                                        div()
                                            .font_family("Consolas")
                                            .text_color(colors::INK_SOFT)
                                            .child(format!("{} → {}", pr.source, pr.target)),
                                    ),
                            ),
                    )
                    .when(pr.status == "open", |el| {
                        el.child(
                            Button::new("merge-pr-btn")
                                .primary()
                                .label("Merge PR")
                                .disabled(!can_merge)
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.confirm_merge_pr(pr_clone.clone(), window, cx);
                                })),
                        )
                    }),
            )
            .when_some(pr.merged_head.clone(), |el, head| {
                el.child(
                    div()
                        .font_family("Consolas")
                        .text_xs()
                        .text_color(colors::MUTED)
                        .child(format!("Merged head: {head}")),
                )
            })
            .when(protected_note, |el| {
                el.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2p5()
                        .p_3()
                        .rounded(px(3.))
                        .border_1()
                        .border_color(colors::WARNING_BORDER)
                        .bg(colors::WARNING_BG)
                        .child(icons::shield(15., colors::WARNING))
                        .child(
                            div()
                                .text_xs()
                                .text_color(colors::WARNING)
                                .child("Branch protection is active on this target branch. Approvals and protected merges require an authorized web session in apps/web."),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors::MUTED)
                            .child(format!("CHANGED PATHS ({})", pr.changed_paths.len())),
                    )
                    .child(
                        div()
                            .id("pr-paths-scroll")
                            .flex()
                            .flex_col()
                            .p_2()
                            .rounded(px(3.))
                            .border_1()
                            .border_color(colors::BORDER)
                            .bg(colors::SIDEBAR)
                            .overflow_y_scroll()
                            .font_family("Consolas")
                            .text_xs()
                            .children(pr.changed_paths.iter().map(|path| {
                                div()
                                    .px_2()
                                    .py_1()
                                    .text_color(colors::INK_SOFT)
                                    .child(path.clone())
                            }))
                            .when(pr.changed_paths.is_empty(), |el| {
                                el.child(
                                    div()
                                        .p_2()
                                        .text_color(colors::MUTED)
                                        .child("No changed path summary returned."),
                                )
                            }),
                    ),
            )
    }

    fn render_snippet_card(
        &self,
        key: &'static str,
        title: &'static str,
        command: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let copied = self.copied_snippet == Some(key);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(3.))
            .border_1()
            .border_color(colors::BORDER)
            .bg(colors::SIDEBAR)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors::INK)
                            .child(title),
                    )
                    .child(
                        Button::new(SharedString::from(format!("copy-{key}")))
                            .xsmall()
                            .icon(if copied {
                                icons::check(12., colors::POSITIVE)
                            } else {
                                icons::copy(12., colors::INK_SOFT)
                            })
                            .label(if copied { "Copied" } else { "Copy" })
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.copy_snippet(key, command, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(px(3.))
                    .bg(colors::CANVAS)
                    .border_1()
                    .border_color(colors::BORDER)
                    .font_family("Consolas")
                    .text_xs()
                    .text_color(colors::ACCENT_TEXT)
                    .child(command),
            )
    }

    fn render_checklist_row(
        &self,
        step: &'static str,
        title: &'static str,
        detail: String,
        done: bool,
        action_id: &'static str,
        action_label: &'static str,
        on_action: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_3()
            .py_2p5()
            .rounded(px(3.))
            .border_1()
            .border_color(if done {
                colors::POSITIVE_BORDER
            } else {
                colors::BORDER
            })
            .bg(if done {
                colors::POSITIVE_BG
            } else {
                colors::SIDEBAR
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .w(px(24.))
                            .h(px(24.))
                            .rounded_full()
                            .border_1()
                            .border_color(if done {
                                colors::POSITIVE
                            } else {
                                colors::BORDER_STRONG
                            })
                            .bg(colors::CANVAS)
                            .child(if done {
                                icons::check(13., colors::POSITIVE).into_any_element()
                            } else {
                                div()
                                    .font_family("Consolas")
                                    .text_size(px(10.))
                                    .text_color(colors::MUTED)
                                    .child(step)
                                    .into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .overflow_hidden()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors::INK)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if done {
                                        colors::POSITIVE
                                    } else {
                                        colors::MUTED
                                    })
                                    .truncate()
                                    .child(detail),
                            ),
                    ),
            )
            .child(
                Button::new(action_id)
                    .xsmall()
                    .when(!done, |b| b.primary())
                    .label(action_label)
                    .on_click(cx.listener(on_action)),
            )
    }

    fn render_onboarding_hub(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let cli_ok = self.cli_detected.is_some();
        let cli_detail = match (&self.cli_detected, self.cli_checked) {
            (Some(path), _) => format!("Detected: {path}"),
            (None, true) => "Not found on PATH. Run the FlowState installer or set FORGE_FLOW_BIN.".into(),
            (None, false) => "Checking local `flow` binary…".into(),
        };
        let has_token = self.session_token.is_some();
        let has_repo = self.repo_path.is_some();
        let has_remote = self.snapshot.remote.is_some() && self.snapshot.origin.is_some();

        div()
            .id("onboarding-scroll")
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .bg(colors::CANVAS)
            .p_6()
            .gap_5()
            // Hero header
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .p_5()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(colors::BORDER)
                    .bg(colors::SIDEBAR)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_4()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(48.))
                                    .h(px(48.))
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(colors::ACCENT_BORDER)
                                    .bg(colors::SELECTED_BG)
                                    .child(icons::brand_mark(28., colors::ACCENT)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_lg()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(colors::INK)
                                                    .child("FlowState Desktop"),
                                            )
                                            .child(
                                                div()
                                                    .px_1p5()
                                                    .py(px(1.))
                                                    .rounded(px(2.))
                                                    .border_1()
                                                    .border_color(colors::ACCENT_BORDER)
                                                    .bg(colors::SELECTED_BG)
                                                    .font_family("Consolas")
                                                    .text_size(px(10.))
                                                    .text_color(colors::ACCENT)
                                                    .child("forge-v1"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors::MUTED)
                                            .child("Self-hosted code collaboration workbench. Stage cleanly, inspect diffs, and sync over HTTPS with zero Git dependency."),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("hero-open")
                                    .primary()
                                    .icon(icons::folder(14., colors::ACCENT_TEXT))
                                    .label("Open Workspace")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.open_folder_dialog(cx);
                                    })),
                            )
                            .child(
                                Button::new("hero-clone")
                                    .icon(icons::cloud(14., colors::INK))
                                    .label("Clone Repo")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.open_clone_dialog(window, cx);
                                    })),
                            ),
                    ),
            )
            // Interactive setup checklist
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors::MUTED)
                            .child("GETTING STARTED CHECKLIST"),
                    )
                    .child(self.render_checklist_row(
                        "1",
                        "Verify FlowState CLI (`flow`)",
                        cli_detail,
                        cli_ok,
                        "step-check-cli",
                        if cli_ok { "Re-check" } else { "Check Again" },
                        |view, _, _, cx| view.probe_cli(cx),
                        cx,
                    ))
                    .child(self.render_checklist_row(
                        "2",
                        "Load a RAM-only FORGE_TOKEN",
                        if has_token {
                            "Token stored in memory for this session only (never saved to disk).".into()
                        } else {
                            "Create a scoped Read/Write token under Token CLI on the web, then paste it here.".into()
                        },
                        has_token,
                        "step-token",
                        if has_token { "Manage" } else { "Set Token" },
                        |view, _, window, cx| view.open_token_dialog(window, cx),
                        cx,
                    ))
                    .child(self.render_checklist_row(
                        "3",
                        "Open or clone a local workspace",
                        self.repo_path
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "Choose an existing .forge folder or clone from your FlowState server.".into()),
                        has_repo,
                        "step-open",
                        if has_repo { "Switch" } else { "Open Folder" },
                        |view, _, _, cx| view.open_folder_dialog(cx),
                        cx,
                    ))
                    .child(self.render_checklist_row(
                        "4",
                        "Link remote repository",
                        if has_remote {
                            format!(
                                "{} on {}",
                                self.snapshot.remote.as_deref().unwrap_or(""),
                                self.snapshot.origin.as_deref().unwrap_or("")
                            )
                        } else {
                            "Connect your local workspace to owner/name on your FlowState server.".into()
                        },
                        has_remote,
                        "step-remote",
                        if has_remote { "Edit" } else { "Link Remote" },
                        |view, _, window, cx| view.open_remote_dialog(window, cx),
                        cx,
                    )),
            )
            // Quick terminal tutorial
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors::MUTED)
                            .child("QUICK TERMINAL TUTORIAL"),
                    )
                    .child(self.render_snippet_card(
                        "init-connect",
                        "Initialize and link an existing project folder",
                        "flow init\nflow ignore init --detect\nflow connect",
                        cx,
                    ))
                    .child(self.render_snippet_card(
                        "first-push",
                        "Stage, commit, and push your first snapshot",
                        "flow add .\nflow commit -m \"initial commit\"\nflow push",
                        cx,
                    )),
            )
            // Safety guarantees grid
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .p_3()
                            .rounded(px(3.))
                            .border_1()
                            .border_color(colors::BORDER)
                            .bg(colors::SIDEBAR)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(icons::shield(13., colors::POSITIVE))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors::INK)
                                            .child("RAM-only credentials"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors::MUTED)
                                    .child("Tokens live only in memory, are wiped on exit, and are redacted from CLI output logs."),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .p_3()
                            .rounded(px(3.))
                            .border_1()
                            .border_color(colors::BORDER)
                            .bg(colors::SIDEBAR)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(icons::warning(13., colors::WARNING))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors::INK)
                                            .child("Two-step discard safety"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors::MUTED)
                                    .child("Staged files must be unstaged before discarding. Untracked files are never deleted automatically."),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .p_3()
                            .rounded(px(3.))
                            .border_1()
                            .border_color(colors::BORDER)
                            .bg(colors::SIDEBAR)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(icons::arrow_right(13., colors::FOCUS))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors::INK)
                                            .child("Safe checkout recovery"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors::MUTED)
                                    .child("If switch or pull is interrupted, a recovery banner lets you roll forward via `flow recover`."),
                            ),
                    ),
            )
    }

    fn render_diff_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.show_guide || self.repo_path.is_none() {
            return self.render_onboarding_hub(cx).into_any_element();
        }
        if self.tab == SidebarTab::Prs {
            if let Some(pr) = &self.selected_pr {
                return self.render_pr_detail_pane(pr, cx).into_any_element();
            }
        }

        let Some(patch) = &self.active_patch else {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .bg(colors::CANVAS)
                .child(icons::brand_mark(36., colors::BORDER_STRONG))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors::INK_SOFT)
                        .child(if self.snapshot.entries.is_empty() {
                            "Working tree clean — nothing to diff."
                        } else {
                            "Select a file in the sidebar to inspect its diff."
                        }),
                )
                .child(
                    Button::new("empty-open-guide")
                        .xsmall()
                        .label("Open Onboarding Guide")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.show_guide = true;
                            cx.notify();
                        })),
                )
                .into_any_element();
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors::CANVAS)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(40.))
                    .px_4()
                    .border_b_1()
                    .border_color(colors::BORDER)
                    .bg(colors::SIDEBAR)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .overflow_hidden()
                            .child(
                                div()
                                    .font_family("Consolas")
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors::INK)
                                    .truncate()
                                    .child(patch.path.clone()),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .py(px(2.))
                                    .rounded(px(2.))
                                    .border_1()
                                    .border_color(colors::BORDER)
                                    .bg(colors::SURFACE)
                                    .text_size(px(10.))
                                    .text_color(colors::INK_SOFT)
                                    .child(patch.mode_label.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .font_family("Consolas")
                                    .text_xs()
                                    .child(
                                        div()
                                            .text_color(colors::POSITIVE)
                                            .child(format!("+{}", patch.additions)),
                                    )
                                    .child(
                                        div()
                                            .text_color(colors::NEGATIVE)
                                            .child(format!("-{}", patch.deletions)),
                                    ),
                            )
                            .child(
                                Button::new("mode-unified")
                                    .xsmall()
                                    .label("Unified")
                                    .when(self.diff_mode == DiffMode::Unified, |b| b.primary())
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_diff_mode(DiffMode::Unified, cx);
                                    })),
                            )
                            .child(
                                Button::new("mode-split")
                                    .xsmall()
                                    .label("Split")
                                    .when(self.diff_mode == DiffMode::Split, |b| b.primary())
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_diff_mode(DiffMode::Split, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .child(match &patch.note {
                        Some(note) => div()
                            .p_5()
                            .text_xs()
                            .text_color(colors::MUTED)
                            .child(note.clone())
                            .into_any_element(),
                        None => Diff::new(&self.diff_state).into_any_element(),
                    }),
            )
            .into_any_element()
    }

    fn render_output_drawer(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("output-drawer")
            .h(px(148.))
            .border_t_1()
            .border_color(colors::BORDER)
            .bg(colors::SIDEBAR)
            .overflow_y_scroll()
            .px_3()
            .py_2()
            .font_family("Consolas")
            .text_xs()
            .children(self.output_log.iter().rev().take(40).map(|line| {
                div()
                    .py_0p5()
                    .text_color(colors::INK_SOFT)
                    .child(line.clone())
            }))
            .when(self.output_log.is_empty(), |el| {
                el.child(
                    div()
                        .text_color(colors::MUTED)
                        .child("No CLI output yet."),
                )
            })
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let dot_color = if self.is_error {
            colors::NEGATIVE
        } else if self.busy {
            colors::WARNING
        } else if self.session_token.is_some() {
            colors::POSITIVE
        } else {
            colors::MUTED
        };
        let short_head = self
            .snapshot
            .head
            .as_deref()
            .map(|h| &h[..h.len().min(8)])
            .unwrap_or("unborn");

        div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(28.))
            .px_3()
            .border_t_1()
            .border_color(colors::BORDER)
            .bg(colors::SIDEBAR)
            .text_size(px(11.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .overflow_hidden()
                    .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(dot_color))
                    .child(
                        div()
                            .text_color(if self.is_error {
                                colors::NEGATIVE
                            } else {
                                colors::INK_SOFT
                            })
                            .truncate()
                            .child(self.status_message.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .when(self.repo_path.is_some(), |el| {
                        el.child(
                            div()
                                .font_family("Consolas")
                                .text_color(colors::MUTED)
                                .child(format!("head:{short_head}")),
                        )
                    })
                    .child(
                        Button::new("toggle-output")
                            .xsmall()
                            .label(if self.show_output {
                                "Hide Log".to_owned()
                            } else {
                                format!("Log ({})", self.output_log.len())
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.show_output = !view.show_output;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .font_family("Consolas")
                            .text_color(colors::MUTED)
                            .child("forge-v1"),
                    ),
            )
    }
}

impl Render for Workbench {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = cx.theme();
        div()
            .flex()
            .flex_row()
            .size_full()
            .bg(colors::CANVAS)
            .text_color(colors::INK)
            .child(self.render_rail(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .h_full()
                    .overflow_hidden()
                    .child(self.render_header(cx))
                    .when(self.snapshot.pending_recovery, |el| {
                        el.child(self.render_recovery_banner(cx))
                    })
                    .child(
                        div().flex_1().overflow_hidden().child(
                            if self.repo_path.is_none() && self.show_guide {
                                self.render_onboarding_hub(cx).into_any_element()
                            } else {
                                h_resizable("workbench-split")
                                    .child(
                                        resizable_panel()
                                            .size(px(330.))
                                            .child(self.render_sidebar(cx)),
                                    )
                                    .child(resizable_panel().child(self.render_diff_pane(cx)))
                                    .into_any_element()
                            },
                        ),
                    )
                    .when(self.show_output, |el| {
                        el.child(self.render_output_drawer(cx))
                    })
                    .child(self.render_footer(cx)),
            )
    }
}

fn initial_repo_from_args() -> Option<PathBuf> {
    if let Some(arg) = env::args_os().nth(1) {
        return Some(PathBuf::from(arg));
    }
    let cwd = env::current_dir().ok()?;
    flow::has_forge_dir(&cwd).then_some(cwd)
}

fn main() {
    let initial_repo = initial_repo_from_args();
    gpui_platform::application().run(move |cx| {
        gpui_component::init(cx);
        theme::apply_termix_dark_theme(cx);
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("FlowState".into()),
                ..Default::default()
            }),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1320.), px(840.)),
                cx,
            ))),
            ..Default::default()
        };
        let task = cx.open_window(options, move |window, cx| {
            let repo = initial_repo.clone();
            let view = cx.new(|cx| Workbench::new(repo, window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        });
        cx.spawn(async move |_| {
            task.await.expect("failed to open FlowState desktop window");
        })
        .detach();
    });
}
