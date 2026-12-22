# FlowState Desktop (Phase 0 Spike)

Native desktop VCS workbench built with **GPUI** (`0.3.0`) and **`gpui-component`** (`1.1.0`).

This crate intentionally has its own `[workspace]` so root `cargo build --workspace` (CLI and server) does not pull GPU/windowing dependencies or bloat its `target/`.

## Lean storage profile

`Cargo.toml` sets `debug = "line-tables-only"` for this crate and `debug = 0` for all dependencies to keep `target/` PDB files small on Windows MSVC without replacing global `cargo`.

## Prerequisites

- Rust 1.89+ with `x86_64-pc-windows-msvc` (MSVC C++ Build Tools + Windows SDK)
- `flow` binary on `PATH` (or set `FORGE_FLOW_BIN`)

## Run

From `apps/desktop/`:

```powershell
cargo run
```

Or pass a FlowState workspace path directly:

```powershell
cargo run -- C:\path\to\workspace
```

## Phase 0 scope

- Mutations (`add`, `commit`, `switch`, `recover`) delegate strictly to the `flow` CLI.
- Unified diff rendering reads `.forge/state.json` and `.forge/objects/*` read-only via `forge-core` (bounded reads, symlink refusal, object ID check).
- No untracked listing, Unstage, Discard, remote Push/Pull, PRs, or token handling yet (planned for Phases 1–3).
