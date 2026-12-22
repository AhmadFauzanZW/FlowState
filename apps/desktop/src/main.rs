mod flow;

use flow::{DiffLineKind, FileDiff, FileStatus, RepoSnapshot, StatusEntry};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    input::{Input, InputState},
    resizable::{h_resizable, resizable_panel},
    ActiveTheme, Disableable, Root, Sizable,
};
use std::{env, path::PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Changes,
    History,
}

struct Workbench {
    repo_path: Option<PathBuf>,
    snapshot: RepoSnapshot,
    selected_entry: Option<StatusEntry>,
    active_diff: Option<FileDiff>,
    tab: SidebarTab,
    busy: bool,
    status_message: String,
    is_error: bool,
    commit_input: Entity<InputState>,
}

impl Workbench {
    fn new(initial_repo: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let commit_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Commit message..."));

        let mut this = Self {
            repo_path: initial_repo,
            snapshot: RepoSnapshot::default(),
            selected_entry: None,
            active_diff: None,
            tab: SidebarTab::Changes,
            busy: false,
            status_message: "Ready.".into(),
            is_error: false,
            commit_input,
        };

        if this.repo_path.is_some() {
            this.refresh(cx);
        }
        this
    }

    fn set_notice(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_message = msg.into();
        self.is_error = is_error;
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
                    view.active_diff = None;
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
        self.set_notice("Refreshing workspace…", false);
        cx.notify();

        let prev_selected = self.selected_entry.clone();
        let task = cx.background_executor().spawn(async move {
            let snap = flow::load_snapshot(&repo);
            let next_selected = prev_selected
                .and_then(|prev| {
                    snap.entries
                        .iter()
                        .find(|e| e.path == prev.path && e.status == prev.status)
                        .or_else(|| snap.entries.iter().find(|e| e.path == prev.path))
                        .cloned()
                })
                .or_else(|| snap.entries.first().cloned());

            let diff = match (&next_selected, snap.pending_recovery) {
                (Some(entry), false) => flow::diff_for_entry(&repo, entry).ok(),
                _ => None,
            };
            (snap, next_selected, diff)
        });

        cx.spawn(async move |this, cx| {
            let (snap, next_selected, diff) = task.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                if let Some(err) = snap.error.clone() {
                    view.set_notice(err, true);
                } else {
                    view.set_notice(
                        format!(
                            "Branch `{}` — {} change(s), {} commit(s).",
                            snap.branch,
                            snap.entries.len(),
                            snap.commits.len()
                        ),
                        false,
                    );
                }
                view.snapshot = snap;
                view.selected_entry = next_selected;
                view.active_diff = diff;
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
        self.active_diff = None;
        cx.notify();

        let task = cx
            .background_executor()
            .spawn(async move { flow::diff_for_entry(&repo, &entry) });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(diff) => view.active_diff = Some(diff),
                    Err(err) => view.set_notice(format!("Diff error: {err}"), true),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn stage_entry(&mut self, path: String, cx: &mut Context<Self>) {
        if self.busy || self.snapshot.pending_recovery {
            return;
        }
        let Some(repo) = self.repo_path.clone() else {
            return;
        };
        self.busy = true;
        self.set_notice(format!("Staging `{path}`…"), false);
        cx.notify();

        let path_for_task = path.clone();
        let task = cx
            .background_executor()
            .spawn(async move { flow::stage_path(&repo, &path_for_task) });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(()) => {
                        view.set_notice(format!("Staged `{path}`."), false);
                        view.refresh(cx);
                    }
                    Err(err) => {
                        view.set_notice(format!("Stage failed: {err}"), true);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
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
            self.set_notice("Enter a commit message first.", true);
            cx.notify();
            return;
        }

        self.busy = true;
        self.set_notice("Committing staged changes…", false);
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
                        view.set_notice(summary, false);
                        view.refresh(cx);
                    }
                    Err(err) => {
                        view.set_notice(format!("Commit failed: {err}"), true);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn switch_branch(&mut self, branch: String, cx: &mut Context<Self>) {
        if self.busy || self.snapshot.pending_recovery || branch == self.snapshot.branch {
            return;
        }
        let Some(repo) = self.repo_path.clone() else {
            return;
        };
        self.busy = true;
        self.set_notice(format!("Switching to `{branch}`…"), false);
        cx.notify();

        let branch_for_task = branch.clone();
        let task = cx
            .background_executor()
            .spawn(async move { flow::switch_branch(&repo, &branch_for_task) });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(()) => {
                        view.set_notice(format!("Switched to `{branch}`."), false);
                        view.refresh(cx);
                    }
                    Err(err) => {
                        view.set_notice(format!("Switch failed: {err}"), true);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn recover(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(repo) = self.repo_path.clone() else {
            return;
        };
        self.busy = true;
        self.set_notice("Running `flow recover`…", false);
        cx.notify();

        let task = cx
            .background_executor()
            .spawn(async move { flow::recover_checkout(&repo) });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(msg) => {
                        view.set_notice(msg, false);
                        view.refresh(cx);
                    }
                    Err(err) => {
                        view.set_notice(format!("Recovery failed: {err}"), true);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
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
                    .gap_3()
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
                                .child(repo_full),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(!self.snapshot.branches.is_empty(), |el| {
                        el.children(self.snapshot.branches.iter().take(4).map(|branch| {
                            let name = branch.name.clone();
                            let active = branch.current;
                            Button::new(SharedString::from(format!("branch-{name}")))
                                .small()
                                .label(if active {
                                    format!("* {name}")
                                } else {
                                    name.clone()
                                })
                                .disabled(self.busy || self.snapshot.pending_recovery || active)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.switch_branch(name.clone(), cx);
                                }))
                        }))
                    })
                    .child(
                        Button::new("open-folder")
                            .small()
                            .label("Open Folder")
                            .disabled(self.busy)
                            .on_click(cx.listener(|view, _, _, cx| view.open_folder_dialog(cx))),
                    )
                    .child(
                        Button::new("refresh")
                            .small()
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

    fn render_file_section(
        &self,
        title: &str,
        status: FileStatus,
        badge_color: Rgba,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let items: Vec<_> = self
            .snapshot
            .entries
            .iter()
            .filter(|e| e.status == status)
            .cloned()
            .collect();
        let count = items.len();
        let theme = cx.theme();
        let can_stage = status != FileStatus::Staged && !self.busy && !self.snapshot.pending_recovery;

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
                    .py_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(format!("{title} ({count})")),
            )
            .children(items.into_iter().map(|entry| {
                let is_selected = self
                    .selected_entry
                    .as_ref()
                    .is_some_and(|s| s.path == entry.path && s.status == entry.status);
                let select_entry = entry.clone();
                let stage_path = entry.path.clone();
                let row_bg = if is_selected {
                    theme.accent.opacity(0.22)
                } else {
                    transparent_black()
                };
                let badge = match entry.status {
                    FileStatus::Staged => "S",
                    FileStatus::Modified => "M",
                    FileStatus::Deleted => "D",
                };

                div()
                    .id(SharedString::from(format!("{badge}-{}", entry.path)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(row_bg)
                    .hover(|s| s.bg(theme.accent.opacity(0.12)))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.select_entry(select_entry.clone(), cx);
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
                                    .text_color(badge_color)
                                    .child(badge),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(entry.path.clone()),
                            ),
                    )
                    .when(can_stage, |el| {
                        el.child(
                            Button::new(SharedString::from(format!("stage-{}", entry.path)))
                                .xsmall()
                                .label("Stage")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.stage_entry(stage_path.clone(), cx);
                                })),
                        )
                    })
            }))
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (sidebar_bg, border_color, muted_fg, accent_color, fg_color) = {
            let theme = cx.theme();
            (
                theme.sidebar,
                theme.border,
                theme.muted_foreground,
                theme.accent,
                theme.foreground,
            )
        };
        let staged_count = self
            .snapshot
            .entries
            .iter()
            .filter(|e| e.status == FileStatus::Staged)
            .count();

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
                    .gap_1()
                    .p_2()
                    .border_b_1()
                    .border_color(border_color)
                    .child(
                        Button::new("tab-changes")
                            .small()
                            .label(format!("Changes ({})", self.snapshot.entries.len()))
                            .when(self.tab == SidebarTab::Changes, |b| b.primary())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.tab = SidebarTab::Changes;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("tab-history")
                            .small()
                            .label(format!("History ({})", self.snapshot.commits.len()))
                            .when(self.tab == SidebarTab::History, |b| b.primary())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.tab = SidebarTab::History;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_2()
                    .child(match self.tab {
                        SidebarTab::Changes => div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(self.render_file_section(
                                "Staged",
                                FileStatus::Staged,
                                rgb(0x4ec98f),
                                cx,
                            ))
                            .child(self.render_file_section(
                                "Modified",
                                FileStatus::Modified,
                                rgb(0xe5b567),
                                cx,
                            ))
                            .child(self.render_file_section(
                                "Deleted",
                                FileStatus::Deleted,
                                rgb(0xe06c75),
                                cx,
                            ))
                            .child(
                                div()
                                    .px_2()
                                    .pt_2()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child("Phase 0 spike: untracked files, Unstage, and Discard arrive in Phase 1 CLI additions."),
                            )
                            .into_any_element(),
                        SidebarTab::History => div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(self.snapshot.commits.iter().map(|commit| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .hover(|s| s.bg(accent_color.opacity(0.08)))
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
                                            .text_color(fg_color)
                                            .truncate()
                                            .child(commit.message.clone()),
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

    fn render_diff_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                        .child("Phase 0 GPUI + gpui-component workbench spike"),
                )
                .child(
                    Button::new("empty-open")
                        .primary()
                        .label("Open Folder")
                        .on_click(cx.listener(|view, _, _, cx| view.open_folder_dialog(cx))),
                )
                .into_any_element();
        }

        let Some(diff) = &self.active_diff else {
            return div()
                .flex()
                .size_full()
                .items_center()
                .justify_center()
                .bg(theme.background)
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(if self.snapshot.entries.is_empty() {
                    "Working tree clean (no tracked changes)."
                } else {
                    "Select a changed file to view its read-only diff."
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
                            .child(
                                div()
                                    .font_family("Consolas")
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(diff.path.clone()),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(theme.secondary)
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(diff.mode_label.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .font_family("Consolas")
                            .text_xs()
                            .child(div().text_color(rgb(0x4ec98f)).child(format!("+{}", diff.additions)))
                            .child(div().text_color(rgb(0xe06c75)).child(format!("-{}", diff.deletions))),
                    ),
            )
            .child(
                div()
                    .id("diff-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .overflow_x_scroll()
                    .font_family("Consolas")
                    .text_xs()
                    .child(match &diff.note {
                        Some(note) => div()
                            .p_4()
                            .text_color(theme.muted_foreground)
                            .child(note.clone())
                            .into_any_element(),
                        None => div()
                            .flex()
                            .flex_col()
                            .py_1()
                            .children(diff.lines.iter().map(|line| {
                                let (prefix, row_bg, text_color): (&str, Hsla, Hsla) = match line.kind {
                                    DiffLineKind::Hunk => ("", rgba(0x3b82f624).into(), rgb(0x7aa2f7).into()),
                                    DiffLineKind::Context => (" ", transparent_black(), theme.foreground),
                                    DiffLineKind::Added => ("+", rgba(0x22c55e22).into(), rgb(0xb7f5c8).into()),
                                    DiffLineKind::Removed => ("-", rgba(0xef444422).into(), rgb(0xf8b4b4).into()),
                                };
                                let old_s = line
                                    .old_no
                                    .map(|n| format!("{n:>4}"))
                                    .unwrap_or_else(|| "    ".into());
                                let new_s = line
                                    .new_no
                                    .map(|n| format!("{n:>4}"))
                                    .unwrap_or_else(|| "    ".into());

                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .px_3()
                                    .py_0p5()
                                    .bg(row_bg)
                                    .child(
                                        div()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("{old_s} {new_s}")),
                                    )
                                    .child(div().text_color(text_color).child(format!("{prefix}{}", line.text)))
                            }))
                            .into_any_element(),
                    }),
            )
            .into_any_element()
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let text_color = if self.is_error {
            rgb(0xf8b4b4)
        } else {
            theme.muted_foreground.into()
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
            .child(div().text_color(text_color).truncate().child(self.status_message.clone()))
            .child(
                div()
                    .text_color(theme.muted_foreground)
                    .child("Local workbench spike • mutations via `flow` CLI"),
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
                                .size(px(320.))
                                .child(self.render_sidebar(cx)),
                        )
                        .child(resizable_panel().child(self.render_diff_pane(cx))),
                ),
            )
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
                size(px(1200.), px(760.)),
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
