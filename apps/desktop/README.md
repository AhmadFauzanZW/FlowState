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

## Phase 2 capabilities

- **Selective staging tree:** directory-first `Tree` with tri-state `Checkbox` (all / some / none staged per folder), live filter input, and **Tree / Flat** view toggle.
- **Right-click context menu (`Shift+F10` supported):** Stage, Unstage, Discard Changes (two-step safety: staged files require Unstage before Discard; tracked unstaged paths show a confirmation dialog; untracked files are never deleted), Add to `.flowignore`, Reveal in File Manager, and Copy Relative Path.
- **Virtualized diff viewer:** powered by `gpui-component`'s `Diff` / `DiffState` with **Unified / Split** toggle, copy/select-all, and binary/oversize fallback guards.
- **History & branches:** structured `flow log --json` history (author, relative timestamp, merge parent count), branch switcher, **+ Branch** dialog, ahead/behind badge (derived read-only from `head` vs `remote_head`), collapsible CLI log drawer, and pending `.forge/checkout.json` recovery banner.
- **Safety boundary:** mutations delegate strictly to `flow` CLI under OS lock; diffs read `.forge/state.json` and `.forge/objects/*` read-only via `forge-core` (bounded reads, symlink refusal, object ID check).
- **Deferred to Phase 3:** remote Push/Pull/Clone, PR panel, and `FORGE_TOKEN` credential UX (requires separate L2 security review).
