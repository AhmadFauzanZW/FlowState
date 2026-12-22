mod flow;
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
            cx.new(|cx| InputState::new(window, cx).placeholder("Commit message…"));
        let diff_state = cx.new(|cx| DiffState::new(Vec::<DiffFile>::new(), cx));
        let tree_state = cx.new(|cx| TreeState::new(cx));

        let filter_sub = cx.subscribe(&filter_input, |view, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                view.rebuild_tree(cx);
                cx.notify();
            }
        });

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
            show_output: false,
            output_log: Vec::new(),
            busy: false,
            status_message: "Ready.".into(),
            is_error: false,
            filter_input,
            commit_input,
            _subscriptions: vec![filter_sub],
        };

        if this.repo_path.is_some() {
            this.refresh(cx);
        }
        this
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

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let repo_label = self
            .repo_path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "No workspace open".into());
        let repo_full = self
            .repo_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let ab_badge = self.snapshot.ahead_behind.as_ref().map(|ab| {
            format!("↑{} ↓{}", ab.ahead, ab.behind)
        });

        let remote_label = self
            .snapshot
            .remote
            .clone()
            .unwrap_or_else(|| "+ Remote".into());
        let has_remote = self.snapshot.remote.is_some() && self.snapshot.origin.is_some();
        let has_token = self.session_token.is_some();
        let can_sync = has_remote && has_token && !self.busy && !self.snapshot.pending_recovery;

        div()
            .flex()
            .items_center()
            .justify_between()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .overflow_hidden()
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(theme.accent)
                            .text_color(theme.accent_foreground)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("FlowState"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(repo_label),
                    )
                    .when(!repo_full.is_empty(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(repo_full),
                        )
                    })
                    .when_some(ab_badge, |el, badge| {
                        el.child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(theme.secondary)
                                .font_family("Consolas")
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(badge),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .children(self.snapshot.branches.iter().take(2).map(|branch| {
                        let name = branch.name.clone();
                        let active = branch.current;
                        Button::new(SharedString::from(format!("branch-{name}")))
                            .xsmall()
                            .label(if active {
                                format!("* {name}")
                            } else {
                                name.clone()
                            })
                            .when(active, |b| b.primary())
                            .disabled(self.busy || self.snapshot.pending_recovery || active)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.switch_branch(name.clone(), cx);
                            }))
                    }))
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
                            .disabled(!can_sync)
                            .on_click(cx.listener(|view, _, _, cx| view.push(cx))),
                    )
                    .child(
                        Button::new("token-btn")
                            .xsmall()
                            .label(if has_token { "Token Set" } else { "Token" })
                            .when(has_token, |b| b.primary())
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
                            .label("Refresh")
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
            .px_4()
            .py_2()
            .bg(rgb(0x4a1d1d))
            .border_b_1()
            .border_color(rgb(0x8f3434))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0xffd7d7))
                    .child("Pending checkout recovery (.forge/checkout.json). Mutations are disabled until recovery finishes."),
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
            ChangeKind::StagedAdd => rgb(0x4ec98f),
            ChangeKind::StagedModify => rgb(0x73daca),
            ChangeKind::StagedDelete => rgb(0xf7768e),
            ChangeKind::Modified => rgb(0xe5b567),
            ChangeKind::Deleted => rgb(0xe06c75),
            ChangeKind::Untracked => rgb(0x7aa2f7),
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

        tree(&self.tree_state, move |ix, entry, _selected, _, cx| {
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
            let fg = cx.theme().foreground;
            let muted = cx.theme().muted_foreground;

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
                        .child(
                            div()
                                .text_xs()
                                .text_color(if meta.is_dir { muted } else { fg })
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
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(Self::badge_color(e.kind))
                        .child(e.kind.badge())
                        .into_any_element(),
                    None => div()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("{}/{}", meta.staged_count, meta.file_count))
                        .into_any_element(),
                });

            ListItem::new(ix)
                .h(px(26.))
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
        let (muted, fg, accent) = {
            let t = cx.theme();
            (t.muted_foreground, t.foreground, t.accent)
        };
        let disabled = self.busy || self.snapshot.pending_recovery;

        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .px_2()
                    .py_0p5()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(format!("{title} ({})", items.len())),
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
                    .id(SharedString::from(format!("flat-{}-{}", entry.kind.badge(), entry.path)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(if is_selected {
                        accent.opacity(0.22)
                    } else {
                        transparent_black()
                    })
                    .hover(|s| s.bg(accent.opacity(0.12)))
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
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(Self::badge_color(entry.kind))
                                    .child(entry.kind.badge()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(fg)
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
        let (sidebar_bg, border_color, muted_fg, accent_color, fg_color) = {
            let t = cx.theme();
            (t.sidebar, t.border, t.muted_foreground, t.accent, t.foreground)
        };
        let staged_count = self
            .snapshot
            .entries
            .iter()
            .filter(|e| e.kind.is_staged())
            .count();
        let filter = self.filter_input.read(cx).value().to_string();
        let needle = filter.trim().to_ascii_lowercase();

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(sidebar_bg)
            .border_r_1()
            .border_color(border_color)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .p_2()
                    .border_b_1()
                    .border_color(border_color)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("tab-changes")
                                    .xsmall()
                                    .label(format!("Changes ({})", self.snapshot.entries.len()))
                                    .when(self.tab == SidebarTab::Changes, |b| b.primary())
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.tab = SidebarTab::Changes;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("tab-history")
                                    .xsmall()
                                    .label(format!("History ({})", self.snapshot.commits.len()))
                                    .when(self.tab == SidebarTab::History, |b| b.primary())
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.tab = SidebarTab::History;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("tab-prs")
                                    .xsmall()
                                    .label(format!("PRs ({})", self.prs.len()))
                                    .when(self.tab == SidebarTab::Prs, |b| b.primary())
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.tab = SidebarTab::Prs;
                                        if view.remote_and_token().is_some() {
                                            view.load_prs(cx);
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(self.tab == SidebarTab::Changes, |el| {
                        el.child(
                            Button::new("toggle-view")
                                .xsmall()
                                .label(match self.changes_view {
                                    ChangesView::Tree => "Tree",
                                    ChangesView::Flat => "Flat",
                                })
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.changes_view = match view.changes_view {
                                        ChangesView::Tree => ChangesView::Flat,
                                        ChangesView::Flat => ChangesView::Tree,
                                    };
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .when(self.tab == SidebarTab::Changes, |el| {
                el.child(
                    div()
                        .px_2()
                        .pt_2()
                        .child(Input::new(&self.filter_input)),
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
                                    .p_3()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(if self.repo_path.is_none() {
                                        "No workspace open."
                                    } else {
                                        "Working tree clean."
                                    })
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
                                let parent_tag = if commit.parents.len() > 1 {
                                    format!("merge ({})", commit.parents.len())
                                } else {
                                    String::new()
                                };
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .px_2()
                                    .py_1p5()
                                    .rounded_sm()
                                    .hover(|s| s.bg(accent_color.opacity(0.08)))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .font_family("Consolas")
                                                    .text_xs()
                                                    .text_color(rgb(0x7aa2f7))
                                                    .child(commit.short_id.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted_fg)
                                                    .child(flow::format_timestamp(commit.timestamp)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(fg_color)
                                            .truncate()
                                            .child(commit.message.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .text_xs()
                                            .text_color(muted_fg)
                                            .child(commit.username.clone())
                                            .when(!parent_tag.is_empty(), |el| {
                                                el.child(parent_tag)
                                            }),
                                    )
                            }))
                            .when(self.snapshot.commits.is_empty(), |el| {
                                el.child(
                                    div()
                                        .p_2()
                                        .text_xs()
                                        .text_color(muted_fg)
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
                                    .gap_2()
                                    .p_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted_fg)
                                            .child("Configure a remote repository to manage PRs."),
                                    )
                                    .child(
                                        Button::new("prs-config-remote")
                                            .small()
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
                                    .gap_2()
                                    .p_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted_fg)
                                            .child("Set a RAM-only FORGE_TOKEN to load PRs."),
                                    )
                                    .child(
                                        Button::new("prs-set-token")
                                            .small()
                                            .primary()
                                            .label("Set Token")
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
                                            .gap_1()
                                            .child(
                                                Button::new("pr-refresh")
                                                    .xsmall()
                                                    .label("Refresh PRs")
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
                                        let status_color = if pr.status == "merged" {
                                            rgb(0xbb9af7)
                                        } else {
                                            rgb(0x4ec98f)
                                        };
                                        div()
                                            .id(SharedString::from(format!("pr-{num}")))
                                            .flex()
                                            .flex_col()
                                            .gap_0p5()
                                            .px_2()
                                            .py_1p5()
                                            .rounded_sm()
                                            .cursor_pointer()
                                            .bg(if active {
                                                accent_color.opacity(0.22)
                                            } else {
                                                transparent_black()
                                            })
                                            .hover(|s| s.bg(accent_color.opacity(0.10)))
                                            .on_click(cx.listener(move |view, _, _, cx| {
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
                                                            .text_color(fg_color)
                                                            .child(format!("#{num}")),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(status_color)
                                                            .child(pr.status.clone()),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(fg_color)
                                                    .truncate()
                                                    .child(pr.title.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted_fg)
                                                    .child(format!("{} → {}", pr.source, pr.target)),
                                            )
                                    }))
                                    .when(self.prs.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .p_2()
                                                .text_xs()
                                                .text_color(muted_fg)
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
                    .border_t_1()
                    .border_color(border_color)
                    .child(Input::new(&self.commit_input))
                    .child(
                        Button::new("commit-btn")
                            .primary()
                            .label(format!("Commit Staged ({staged_count})"))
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
        let theme = cx.theme();
        let can_merge = pr.status == "open" && !self.busy && !self.snapshot.pending_recovery;
        let pr_clone = pr.clone();
        let status_color = if pr.status == "merged" {
            rgb(0xbb9af7)
        } else {
            rgb(0x4ec98f)
        };
        let protected_note = pr.review.is_some();

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.background)
            .p_5()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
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
                                            .font_family("Consolas")
                                            .text_sm()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("#{}", pr.number)),
                                    )
                                    .child(
                                        div()
                                            .text_base()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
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
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(status_color)
                                            .child(pr.status.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_color(theme.muted_foreground)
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
                        .text_color(theme.muted_foreground)
                        .child(format!("Merged head: {head}")),
                )
            })
            .when(protected_note, |el| {
                el.child(
                    div()
                        .p_3()
                        .rounded_sm()
                        .bg(theme.secondary)
                        .text_xs()
                        .text_color(theme.foreground)
                        .child("Branch protection is enabled on this target branch. Approvals and protected merges require an authorized web session in apps/web (PATs cannot approve or merge protected PRs)."),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child(format!("Changed Paths ({})", pr.changed_paths.len())),
                    )
                    .child(
                        div()
                            .id("pr-paths-scroll")
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .overflow_y_scroll()
                            .font_family("Consolas")
                            .text_xs()
                            .children(pr.changed_paths.iter().map(|path| {
                                div()
                                    .py_0p5()
                                    .text_color(theme.foreground)
                                    .child(path.clone())
                            }))
                            .when(pr.changed_paths.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_color(theme.muted_foreground)
                                        .child("No changed path summary returned."),
                                )
                            }),
                    ),
            )
    }

    fn render_diff_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.tab == SidebarTab::Prs {
            if let Some(pr) = &self.selected_pr {
                return self.render_pr_detail_pane(pr, cx).into_any_element();
            }
        }
        let theme = cx.theme();

        if self.repo_path.is_none() {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .bg(theme.background)
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child("Open a FlowState repository to begin"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("GPUI + gpui-component local VCS workbench"),
                )
                .child(
                    Button::new("empty-open")
                        .primary()
                        .label("Open Folder")
                        .on_click(cx.listener(|view, _, _, cx| view.open_folder_dialog(cx))),
                )
                .into_any_element();
        }

        let Some(patch) = &self.active_patch else {
            return div()
                .flex()
                .size_full()
                .items_center()
                .justify_center()
                .bg(theme.background)
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(if self.snapshot.entries.is_empty() {
                    "Working tree clean."
                } else {
                    "Select a file to inspect its read-only diff."
                })
                .into_any_element();
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.background)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .overflow_hidden()
                            .child(
                                div()
                                    .font_family("Consolas")
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(patch.path.clone()),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(theme.secondary)
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(patch.mode_label.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .font_family("Consolas")
                                    .text_xs()
                                    .child(
                                        div()
                                            .text_color(rgb(0x4ec98f))
                                            .child(format!("+{}", patch.additions)),
                                    )
                                    .child(
                                        div()
                                            .text_color(rgb(0xe06c75))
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
                            .p_4()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(note.clone())
                            .into_any_element(),
                        None => Diff::new(&self.diff_state).into_any_element(),
                    }),
            )
            .into_any_element()
    }

    fn render_output_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .id("output-drawer")
            .h(px(140.))
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .overflow_y_scroll()
            .p_2()
            .font_family("Consolas")
            .text_xs()
            .children(self.output_log.iter().rev().take(40).map(|line| {
                div()
                    .py_0p5()
                    .text_color(theme.foreground)
                    .child(line.clone())
            }))
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let text_color: Hsla = if self.is_error {
            rgb(0xf8b4b4).into()
        } else {
            theme.muted_foreground
        };

        div()
            .flex()
            .items_center()
            .justify_between()
            .px_4()
            .py_1()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .text_xs()
            .child(
                div()
                    .text_color(text_color)
                    .truncate()
                    .child(self.status_message.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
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
                            .text_color(theme.muted_foreground)
                            .child("mutations via `flow` CLI"),
                    ),
            )
    }
}

impl Render for Workbench {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_header(cx))
            .when(self.snapshot.pending_recovery, |el| {
                el.child(self.render_recovery_banner(cx))
            })
            .child(
                div().flex_1().overflow_hidden().child(
                    h_resizable("workbench-split")
                        .child(
                            resizable_panel()
                                .size(px(340.))
                                .child(self.render_sidebar(cx)),
                        )
                        .child(resizable_panel().child(self.render_diff_pane(cx))),
                ),
            )
            .when(self.show_output, |el| {
                el.child(self.render_output_drawer(cx))
            })
            .child(self.render_footer(cx))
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
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.), px(800.)),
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
