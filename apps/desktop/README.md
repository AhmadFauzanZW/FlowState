# FlowState Desktop

Native desktop VCS workbench built with **GPUI** (`0.3.0`) and **`gpui-component`** (`1.1.0`).

This crate intentionally has its own `[workspace]` so root `cargo build --workspace` (CLI and server) does not pull GPU/windowing dependencies or bloat its `target/`.

## Lean storage profile

`Cargo.toml` sets `debug = "line-tables-only"` for this crate and `debug = 0` for all dependencies to keep `target/` PDB files small on Windows MSVC without replacing global `cargo`.

### Optional cleanup (`cargo-sweep`)

When `apps/desktop/target/` grows after dependency updates or branch switches, prune stale build artifacts without wiping everything and triggering a full rebuild:

```powershell
cargo install cargo-sweep
cargo sweep --time 7 apps/desktop
```

You can also use `cargo sweep --installed` after upgrading Rust so artifacts from older `rustc` versions are removed automatically.

## Prerequisites

- Rust `1.100.1+` (or `>= 1.95`) with `x86_64-pc-windows-msvc` (MSVC C++ Build Tools + Windows SDK)
- `flow` binary built from `main` (includes `status --json`, `log --json`, `unstage`, and `discard`) on `PATH`, or set `FORGE_FLOW_BIN`

## Run

From `apps/desktop/`:

```powershell
cargo run
```

Or pass a FlowState workspace path directly:

```powershell
cargo run -- C:\path\to\workspace
```

## Capabilities

### Design System & Onboarding
- **Termix Dark+ theme (`src/theme.rs`):** aligned with `apps/web` design tokens (`#282c34` canvas, `#21252b` sidebar/rail, `#2f343d` surface, `#3d414b` hairlines, `#cd9bff` accent, `#61afef` focus ring, `#a8cd8d` positive, `#f0a0a6` negative), meeting WCAG AA+ contrast across text/surface pairings.
- **Navigation rail & inline icons (`src/icons.rs`):** 48px persistent rail with the `FlowStateMark` emblem, Changes/History/PRs/Guide views, live count badges, Output Log toggle, and RAM-token status indicator.
- **Interactive Onboarding Hub:** shown automatically when no workspace is open (and always accessible via the Guide rail icon) with a live 4-step checklist (`flow` CLI probe, RAM token, open/clone workspace, link remote) and copyable terminal snippets.

### Local Workbench (Phases 0–2)
- **Selective staging tree:** directory-first `Tree` with tri-state `Checkbox` (all / some / none staged per folder), live filter input, and **Tree / Flat** view toggle.
- **Right-click context menu (`Shift+F10` supported):** Stage, Unstage, Discard Changes (two-step safety: staged files require Unstage before Discard; tracked unstaged paths show a confirmation dialog; untracked files are never deleted; disabled items explain why), Add to `.flowignore`, Reveal in File Manager, and Copy Relative Path.
- **Virtualized diff viewer:** powered by `gpui-component`'s `Diff` / `DiffState` with **Unified / Split** toggle, copy/select-all, and binary/oversize fallback guards.
- **History & branches:** structured `flow log --json` history (author, relative timestamp, merge parent count), branch switcher, **+ Branch** dialog, ahead/behind badge (`head` vs `remote_head`), collapsible CLI log drawer, and pending `.forge/checkout.json` recovery banner.

### Remote Sync & Pull Requests (Phase 3)
- **RAM-only `FORGE_TOKEN`:** click **Token** in the top bar to enter a PAT/session token in a masked password dialog (`InputContentType::Password` + mask toggle). The token lives solely in process memory (never written to disk, workspace, CLI args, or logs), is zeroed on **Clear Token** / exit, and is redacted if echoed in subprocess output. Non-network commands strip `FORGE_TOKEN` from their child environment.
- **Remote & Clone:** configure `origin` / `owner/name` via **Remote**, or **Clone** a repository straight into a chosen local folder. Server URLs must use HTTPS (or loopback HTTP for local development).
- **Push / Pull:** delegates strictly to `flow --server <origin> push|pull` using the workspace's configured origin.
- **PRs tab:** list, create, inspect (`status`, `source → target`, `changed_paths`, branch-protection review status), and merge pull requests with confirmation. Protected-branch approvals and web-session merges remain in `apps/web`.
- **Security note:** review authentication/token handling and remote sync boundaries as L2 security-sensitive before production use.
