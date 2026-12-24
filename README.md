# FlowState

Self-hosted code forge: Rust/Axum API, SQLx/PostgreSQL, Next.js 15/React 19 web UI, and the `flow` CLI. Its custom `forge-v1` VCS is **not Git-compatible**; Git clone/push, hooks and server-side execution of repository code are not supported.

## Active workspace

| Path | Responsibility |
|---|---|
| `crates/core/src/lib.rs` | Canonical objects, hashes, path validation, snapshot merge, history purge rewrite (`forge-core`) |
| `crates/cli/src/main.rs` | `flow` binary (`flowstate-cli`), local workspace, directory staging, remote linking and sync |
| `crates/cli/src/ignore.rs` | `.flowignore` parser, linear/DP glob matcher, and `flow ignore` helpers |
| `crates/cli/src/purge.rs` | `flow purge` interactive confirmation, hidden password prompt, and local object GC |
| `crates/cli/src/mcp.rs` | Read-focused stdio MCP server exposing the conflict workspace; `submit_proposal` stores only untrusted drafts |
| `crates/server/src/main.rs` | `forge-server`, Axum routes/auth/transactions |
| `crates/server/src/purge.rs` | `POST /api/v1/repos/{owner}/{name}/purge` owner password-verified history purge |
| `crates/server/src/releases.rs` | Session-only auth-gated release manifest, installer scripts, and SHA-256 streaming downloads (`FORGE_RELEASES_DIR`) |
| `crates/server/src/telegram.rs` | Optional Telegram broadcast outbox worker (env-only, transactional enqueue, retry/backoff) |
| `crates/server/src/conflicts_diff.rs` | Text diff, keep-all union, changelog entry parser/validator |
| `crates/server/src/conflicts.rs` | Conflict workspace, AI proposal storage, owner-only resolution commit |
| `crates/server/migrations/` | PostgreSQL migrations, applied at server startup |
| `apps/web/src/app/page.tsx` | Setup/login, private repositories, Downloads hub, and CLI PAT management |
| `apps/web/src/components/DownloadsHub.tsx` | Authenticated downloads, one-liner installers, and onboarding guide |
| `apps/web/src/components/RepoBrowser.tsx` | Branch/folder browser and text preview |
| `apps/web/src/components/ConflictWorkspace.tsx` | Candidate comparison, changelog decisions, and owner resolution commit UI |
| `apps/web/next.config.ts` | `/api/*` rewrite to API origin |
| `apps/desktop/` | Standalone GPUI `0.3.0` + `gpui-component` `1.1.0` desktop GUI with Termix Dark+ theme and onboarding hub |
| `.github/workflows/release.yml` | Cross-platform release matrix (Windows `x86_64`, Linux `x86_64`, macOS `aarch64`) + SHA-256 `manifest.json` |
| `scripts/install.ps1`, `scripts/install.sh` | Authenticated one-liner installers (CLI + optional GUI, SHA-256 verified, guided onboarding) |
| `scripts/Invoke-TeamAgent.ps1` | Optional local agent dispatcher; requirements below |

`cmd/`, `internal/`, `web/` and `go.mod` retain the historical Go/static-UI implementation. They are not the active deployment or backup model. Current Rust source files are monoliths: coordinate one writer per file.

## Development commands (not run by this document)

Provision Rust (CLI minimum 1.89), PostgreSQL, Node.js/npm and project dependencies separately. On Windows use Developer PowerShell with MSVC C++ Build Tools and Windows SDK. From the root:

```powershell
cargo build --workspace
# Only after selecting an isolated development DB and securely supplying DATABASE_URL:
$env:FORGE_BIND = '127.0.0.1:8080'
cargo run -p forge-server
```

From `apps/web/`, with dependencies already provisioned:

```powershell
$env:FLOWSTATE_API_URL = 'http://127.0.0.1:8080'
npm run build
# For authorized local development instead:
npm run dev -- -p 3100
```

`DATABASE_URL` is required; do not paste its value into docs/logs. Server rejects non-loopback binds. **Startup runs SQLx migrations before listening; migration 0002 deletes existing sessions on first application.** Review schema/backup/recovery before using valuable data. `FLOWSTATE_API_URL` defaults to loopback; treat the Next rewrite as build configuration until verified otherwise. The UI serves its bundled JetBrains Mono font locally; no third-party font request is required. No explicit health/readiness or graceful-shutdown handler is present.

## Dokploy Application

Use a Dockerfile build from the repository root (`Dockerfile`, context `.`). The image runs Next.js on port `3000` and Rust on `127.0.0.1:8080` in one container; do not publish either port directly to the internet. Route only the configured HTTPS domain to container port `3000` via Dokploy. PostgreSQL must stay on the private service network. Supply `DATABASE_URL` and, for an empty database, `FORGE_BOOTSTRAP_SECRET` as runtime secrets only, never build args. No `FORGE_BIND` or `FLOWSTATE_API_URL` override is needed for this image.

Optional Telegram broadcasts add four runtime-only variables: `TELEGRAM_BOT_TOKEN` (bot credential, never commit/log/print), `TELEGRAM_TEAM_CHAT_ID`, `TELEGRAM_ADMIN_CHAT_ID`, and `FORGE_PUBLIC_URL` (public HTTPS origin linked at the end of messages; loopback HTTP allowed only for local development). Leave any of them unset to disable that stream. A stream is enabled only when the bot token and its chat ID are set; partial configuration disables the stream instead of failing startup. Startup logs which streams are enabled and whether links are configured, never the token. No settings UI, inbound bot webhook, or per-repo routing exists. Do not place bot tokens or chat IDs into build args or the repository; use placeholders in any copied command.

**Migration 0006** adds only the notification outbox table. **Migration 0007** adds `pull_requests.status` (`open`/`merged`/`superseded`), `conflict_proposals`, and `conflict_resolutions`. Stop older writers and take a verified consistent backup before applying either migration. After 0007, older binaries still test `merged_head IS NULL` instead of `status`, so they can mis-handle superseded pull requests: do not run older writers against the migrated schema. Roll back with a reviewed forward fix or consistent restore including migration history, not a binary downgrade.

Before opening access, check `/api/v1/setup/status` through HTTPS and verify the ingress forwards API bodies up to 16 MiB intact and rejects larger bodies without logging credentials or content. Follow the setup ceremony below; rotate/remove the bootstrap configuration after initial setup. Deployment starts SQLx migrations automatically. Rehearse backup and restore before using valuable data. To roll back a first install, stop the Application without deleting the PostgreSQL service or volume; for later releases, check schema compatibility against the intended image first.

## First-owner setup (operator only)

Before starting against an empty database, securely supply `FORGE_BOOTSTRAP_SECRET`: a CSPRNG-generated 32-byte value encoded as exactly **64 lowercase hexadecimal characters**. There is no default, automatic generation, trimming or fallback. Do not reuse an account password. Keep it out of shell history, files in this workspace, logs, screenshots, URLs and `NEXT_PUBLIC_*` variables. Use a trusted operator secret-injection mechanism and transfer it to the setup browser only over a trusted channel.

- A supplied malformed, empty or non-Unicode value aborts startup before database access. An absent value aborts startup if accounts are empty, after migrations but **before listening**. This does not prevent migration side effects; review the migration warning above.
- Open the trusted web UI, enter the operator bootstrap secret and choose the first owner's username/password. The UI sends the secret only in `X-FlowState-Bootstrap-Secret` on `POST /api/v1/setup`; the JSON body remains `{username,password}`. It keeps the input in memory and clears it after every attempt, without browser storage. Do not allow browser/password-manager persistence of this operator secret.
- If a setup response is lost or unreadable, or setup returns `409`/a server error, the UI checks initialization status without repeating setup. An initialized instance switches to login without claiming that this attempt created the account. If the status check also fails, the UI explains the uncertain outcome and asks you to reload to check before retrying; the bootstrap input is still cleared.
- Missing, incorrect, malformed or repeated bootstrap headers receive the same `403`. Successful setup returns `201 {username}` without a session; sign in separately. Once any account exists, setup returns `409` regardless of bootstrap authorization for a valid JSON credentials body. Framework JSON/body-limit errors may occur before that check. Setup responses carry `Cache-Control: no-store`.
- The server retains only the SHA-256 bootstrap digest in application state and compares with a constant-time primitive. PostgreSQL table locking and a transactional recheck ensure only one setup winner, including competing authorized requests.
- Remove the bootstrap configuration after successful setup and restart. Initialized databases can start without it and remain closed to setup. “One-time” means **while accounts are nonempty**, not a permanent install marker: deleting/restoring all accounts reopens bootstrap only when a secret is configured. Without one, startup fails and runtime setup remains forbidden. An initialized database without an installation administrator refuses to start.
- Keep the listener loopback-only and external access HTTPS. A reverse proxy must forward the operator's header, **never inject it for every visitor**, and redact that header and request bodies from proxy/APM logs. Do not treat Host/Forwarded/client-IP claims as authorization. This control does not close the other production gates below.

### Account registration and invitations

- **Open registration:** after first-owner setup, anyone who can reach the server can create an ordinary account at `POST /api/v1/register` (login → **Daftar akun baru**, leave the invite code empty). Before setup it returns 403, so it cannot pre-empt the bootstrap owner. Usernames reserved by a live invitation return 409. New accounts are never admins and see no other owner's repos. If the server is reachable by untrusted users, apply proxy rate limits or keep it on a private network/VPN; there is no on/off switch or CAPTCHA.
- The installation administrator can still open **Admin → Undangan baru**, enter the intended username, and share that username and the one-time code privately to reserve a username. The recipient opens **Daftar akun baru** from login and fills in the code; after creating the account, sign in separately. Codes expire in 24 hours and admins can revoke them. If the response is lost, check whether the account can sign in before asking for another code. Admin authority requires a session, not a PAT.
- Newly registered or invited accounts are ordinary accounts and gain no access to anyone else's repositories unless invited to that repo separately. Only a code digest is stored. Forward requests over HTTPS and redact **request and response bodies** at the proxy/APM for invitation routes; `no-store` does not prevent logging. Apply abuse limits at the proxy.
- **Migration 0003:** stop all older writers, take and verify a backup, and verify the sole existing account is the person who should administer invitations before starting the new binary. The migration promotes that account and invalidates existing sessions; have the admin sign in again. An empty database still requires bootstrap; more than one preexisting account aborts 0003. Earlier pending migrations can have already applied. Do not run an older writer against the migrated schema. Roll back with a reviewed consistent restore (including migration history), or use a forward fix; switching binaries alone is not safe.
- Before exposing a restored database, invalidate every pending invitation (clear `account_invites` under operator control while traffic and writers are stopped); old codes can otherwise become valid again. Verify the administrator and account inventory before reopening access.

### Setup and invitation regression checks

With dependencies already provisioned, run from the root:

```powershell
cargo test --workspace --locked --offline
node --test apps/web/src/app/*.test.mjs
cargo build --workspace --locked --offline
```

Server tests require native PostgreSQL `initdb` and `pg_ctl` on PATH. They fail (not silently skip) if unavailable. Each database test creates its own new cluster under the OS temporary directory with loopback-only, ephemeral-port **trust authentication**, never using `DATABASE_URL` or an existing service. Run only on a trusted development machine; other local users could access those disposable fixtures. Clusters stop on fixture drop; unique `flowstate-setup-test-*` directories are retained for inspection, not deleted automatically. These tests are not a production-database or backup/restore drill. Client request/submission-controller tests require Node.js with native TypeScript stripping (Node 22.18+). The page invokes the tested controller, but these are not browser E2E and do not replace browser interaction checks. Run `npm run build` from `apps/web/` for the production web build; do not supply real secret-bearing environment files to verification builds.

## Private repository collaborators

The owner opens a repo, chooses **Settings → Collaborators → Undang kolaborator**, and invites an existing account as **Read** or **Write**. The recipient accepts in **Inbox**. An installation admin has no special access to other owners’ repos. Read allows browse, clone and pull; Write also permits push, including to `main` unless it is protected. Grant Write only to trusted users. The owner can downgrade or revoke access. Read can list and inspect PRs; Write can create them. Collaborator management requires an owner session, not a PAT. A read already authorized before revocation may finish. Sync limits still apply; at 900 total refs only the owner can create new refs, up to the existing fetch limit of 1,000.

**Migration 0004** only adds the collaborator table; existing repos stay private and existing permissions are unchanged. Rehearse with a consistent backup and stop old writers before upgrade. An older binary will not recognize migration 0004: use a reviewed forward fix or consistent restore (including migration history) for rollback and reconcile collaborator grants before reopening traffic. Never remove the migration record or drop membership data as a shortcut.

## Branch rules and protected pull requests

In a repo, open **Settings → Branches** as the owner. Select a branch and choose **Atur proteksi** or **Edit aturan**, set the required approval count (1–10), and name reviewers and people allowed to merge. A protected branch rejects all direct pushes, including the owner's. The PR creator and source-tip author cannot approve. Approvals and a merge request bind the source head, target head, and active rule revision; refresh and review again if any change. The web shows text previews pinned to the two reviewed commits, not a line diff. Only a named current Write collaborator or explicitly named owner can merge with a session, not a PAT. Use the web for protected merges; `flow pr merge` only supports unprotected targets. A protected branch refuses conflicting merges and source histories that introduce pre-merged two-parent commits. PRs with an unknown creator (created before migration 0005) must be recreated to target a protected branch.

When a merge no longer auto-merges (same-file conflict or ambiguous merge base), the **Konflik** tab opens the conflict workspace for that target branch. Open PRs that need it, plus owner-added branch refs, appear as candidates side by side with line diffs and optional full text/metadata; binary files show metadata only. All repo members with read access can view the workspace and AI proposals. Only the repository owner (web session) can decide each differing path: target version, one candidate, a stored AI proposal, or keep-all union. Keep-all union is available only for text paths with one shared common base and non-overlapping changes. Every differing path must be decided, and `CHANGELOG.md` entries are handled separately: added entries in `- [YYYY-MM-DD] @username: text` format are gathered, validated against existing accounts, and each needs a confirmed keep/cancel status. Rejected entries are rewritten inline as `— DIBATALKAN: alasan`; target entries are preserved.

The owner commits one single-parent resolution commit on the target branch (CAS on the prior target head; stale workspaces return `409 stale_workspace`). Candidate source branches stay intact; matching open PRs become `superseded` and can no longer be merged (`pr_superseded`). No octopus merge, force-discard, or automatic rollback exists. The audit row is in `conflict_resolutions`; the resolution commit does not run repository code. **Migration 0007 and the superseded status** must be deployed together with all writers that understand it; older writers can still treat superseded PRs as open.

**Migration 0005** adds branch rules, approval and rule audit records, and nullable PR creator metadata. Existing refs are unchanged and start **unprotected**. Stop all old writers and verify backup/restore before migration; do not activate rules until all writers enforce them. Never run an older writer with active rules. After migration, rollback requires a reviewed forward fix or consistent restore of schema/data/migration history; it is not a binary downgrade. See the resource limits below; protected merges reject excess reachable graph/snapshot usage, but that does not remove per-transfer byte limits.

## CLI and current scope

After build use `target/debug/flow` (`target\debug\flow.exe` on Windows), or an independently installed `flow`. `--server`/`FORGE_SERVER` selects an origin (default `http://127.0.0.1:8080`). Remote operations resolve a token with precedence: non-empty `FORGE_TOKEN` environment variable first, then your OS credential store (Windows Credential Manager via DPAPI, or Unix `$XDG_CONFIG_HOME/flowstate/credentials.json` / `~/.config/flowstate/credentials.json` with `0700`/`0600` permissions, strictly outside `.forge/`). Run `flow login` (with `--server` / `FORGE_SERVER`) or `flow connect` to paste and verify a token via a hidden prompt; run `flow logout` to remove it. Use a scoped PAT for routine CLI operations; `repo-create` exists but requires a session, so normal PAT-based onboarding creates the repo in the web UI first.

Command grammar (examples, not executed):

```text
flow init [PATH]
flow login
flow logout
flow connect [--repo OWNER/NAME]
flow repo-create NAME
flow rename NEW_NAME
flow clone OWNER/REPO DIRECTORY
flow remote [show | add OWNER/REPO | set OWNER/REPO]
flow status [-u|--untracked] [--tracked-only] [--json]
flow tracked
flow add [-f|--force] PATH [PATH ...]
flow unstage PATH [PATH ...]
flow discard PATH [PATH ...]
flow ignore [list | add PATTERN ... | remove PATTERN ... | check PATH | templates | init [--detect] [--dry-run] [TEMPLATES...]]
flow purge PATH
flow commit -m "message"
flow log
flow branch [NAME]
flow switch NAME
flow push
flow pull
flow recover
flow pr create --base main --title "title"
flow pr list
flow pr show NUMBER
flow pr merge NUMBER
flow conflict workspace --repo OWNER/NAME --target BRANCH [--branch BRANCH ...]
flow conflict candidates --repo OWNER/NAME --target BRANCH [--branch BRANCH ...]
flow conflict workspaces --repo OWNER/NAME
flow conflict path --repo OWNER/NAME --ref BRANCH --path PATH
flow conflict pr --repo OWNER/NAME --number NUMBER
flow conflict proposals --repo OWNER/NAME --target BRANCH [--branch BRANCH ...]
flow conflict proposal --repo OWNER/NAME --id PROPOSAL_ID
flow conflict submit-proposal --repo OWNER/NAME --target BRANCH --path PATH [--rationale TEXT] < draft.txt
flow mcp
```

`conflict` commands print JSON and resolve the token exactly like the CLI (`FORGE_TOKEN` first, then OS credential store). They never resolve or merge. `submit-proposal` reads UTF-8 content from stdin and stores an untrusted draft (owner, Read/Write member, or scoped token with write access; the proposer identity comes from the authenticated account). `flow mcp` runs the stdio MCP server for conflict-workspace tooling: tools `list_workspaces`, `list_candidates`, `read_path_at_ref`, `pr_metadata`, and `submit_proposal`. It shells out to the same `flow` binary and passes `--server`; the token stays in `FORGE_TOKEN` or the OS credential store, never in MCP config examples or tool arguments. Agents can read candidates/diffs/PR metadata and submit untrusted drafts only; they cannot commit, merge, or resolve. **AI proposals are untrusted input**: the host must inspect them before choosing one, and selecting a proposal writes its text into the resolution commit under the host's session. There is no ACP endpoint. The workspace UI is code-verified by build but still needs a visual/interaction pass and separate security review before production acceptance.

Create a branch with `branch NAME`, then `switch NAME`; there is no `switch -c`. `init [PATH]` creates the directory if missing and refuses to re-initialize an existing workspace. `clone` accepts an existing directory without overwriting conflicting local files. To attach an already-initialized workspace to an existing remote repo created in the web UI, run `flow connect --repo OWNER/REPO` (or `flow remote add OWNER/REPO`). If you committed locally before linking a remote, `flow push` automatically re-authors unpushed `local` commits with your verified `/api/v1/me` identity before uploading (updating local `.forge/objects/` and branch head only after the server accepts the push). `flow remote set OWNER/REPO` replaces the remote/origin and clears cached `remote_heads` when either changes.

`connect` interactively initializes (if needed), validates and links your server URL + `owner/name` remote in `.forge/state.json`, checks your existing token (`FORGE_TOKEN` env first, then OS credential store) against `/api/v1/me`, prompts for a hidden token when missing or rejected with `401` (saving only after `/api/v1/me` succeeds and warning if an env `FORGE_TOKEN` overrides the saved login), and notes if `HEAD` contains `local`-authored commits that `push` will re-author. `login` and `logout` manage the per-origin token in the OS credential store outside `.forge/`. `rename` renames the repository on the server (requires owner web session token) and updates the local remote; after renaming on the website under `Settings -> General`, run `flow remote set OWNER/NEW_NAME` on other clones.

`status` shows tracked changes only (`staged`, `deleted`, `modified`) without scanning untracked files, keeping it fast when FlowState runs beside Git to track selected files (for example docs, changelogs, or `.env`). Pass `-u` / `--untracked` to include untracked files, or run `flow tracked` (alias `ls-files`) to list all files currently tracked (`HEAD` plus staged changes). `status --json` still includes `untracked` and `ignored_count` by default for desktop compatibility; pass `--tracked-only` to skip the walk in JSON mode.

`add` accepts files, directories (`docs`, `docs/`, `.\docs\`), and `.`, walking recursively while skipping `.forge`/`.git` and rejecting symlinks, reparse points, and absolute paths (`/docs/`). It accumulates per-path staging (including tracked-file deletions).

### `.flowignore` and `flow ignore`

Place ignore patterns in `.flowignore` at the workspace root (UTF-8, max 1 MiB, symlink/reparse refused, safe to commit). Supported rules: blank lines and `#` comments, `*` / `?` / `**` globs, leading `/` (root-anchored), trailing `/` (directory-only), and `!pattern` negation (last match wins). `.forge` and `.git` are always skipped during directory walks.

- `flow ignore` / `flow ignore list`: list active rules.
- `flow ignore add PATTERN [PATTERN ...]`: append deduplicated patterns atomically.
- `flow ignore remove PATTERN [PATTERN ...]`: remove exact patterns atomically.
- `flow ignore check PATH`: show whether a path is ignored and which rule matched.
- `flow ignore templates`: list built-in stack templates (`env`, `os`, `ide`, `ai`, `node`, `nextjs`, `flutter`, `rust`, `python`, `go`, `java`, `dotnet`).
- `flow ignore init [--detect] [--dry-run] [TEMPLATES...]`: append one or more stack templates (space- or comma-separated, auto-detected with `--detect`, or picked interactively when omitted). Note: `env` ignores `.env` and `.env.*`; use `flow add -f .env` or `flow ignore remove .env .env.*` if tracking `.env` intentionally.
- `flow unstage PATH [PATH ...]` / `flow discard PATH [PATH ...]`: remove paths from staging without touching working files, or restore tracked paths to `HEAD` (untracked files are never deleted by `discard`).
- `flow add` skips ignored untracked paths during directory walks (still entering ignored directories when a negation rule may re-include descendants, and preserving already-tracked files). Passing an ignored file directly is refused unless `-f` / `--force` is given.

### Authenticated releases & one-liner installers (`FORGE_RELEASES_DIR`)

All release metadata, installer scripts, and binary downloads are **strictly session-only** (PATs and unauthenticated requests are rejected with `401`):

- `GET /api/v1/releases`: returns `{ "configured": bool, "latest": manifest | null }` with `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`.
- `GET /api/v1/releases/{version}/{asset}`: streams a manifest-listed binary (non-symlink regular file, `<= 256 MiB`, `Content-Disposition: attachment`, `X-FlowState-Sha256`) under a 4-permit semaphore. Logs `release_downloaded` without secrets.
- `GET /api/v1/releases/scripts/{install.ps1|install.sh}`: serves the embedded installer script matching this repo commit.
- Build cross-platform bundles via `.github/workflows/release.yml` (`v*` tag or manual dispatch) producing `flow` + `flowstate-desktop` for Windows `x86_64`, Linux `x86_64`, and macOS `aarch64` plus `latest/manifest.json` with SHA-256 checksums. Copy `bundle/latest/*` atomically into `FORGE_RELEASES_DIR/latest/` on the server (readable by uid `1001`). Zero database migrations required.
- Logged-in users open **Unduhan** in the web navigation rail for direct SHA-256-verified downloads, PowerShell/Bash one-liners (hidden session token prompt, RAM only), and step-by-step onboarding through first push.

### Managing repositories (`rename` and `delete`)

Both endpoints require the repository **owner's web session token** (PATs, collaborators, and missing/unauthenticated calls all return uniform `404 not_found`), enforce `Cache-Control: no-store` and a 4 KiB body cap, and require zero database migrations:

- **`POST /api/v1/repos/{owner}/{name}/rename`** (web `Settings -> General` or CLI `flow rename NEW_NAME`): body `{"name":"new-name"}`. Atomically swaps all repository rows across `repositories`, `objects`, `refs`, `branch_rules`, `pull_requests`, `pr_approvals`, `repo_collaborators`, `branch_rule_events`, `conflict_proposals`, and `conflict_resolutions`, updates `personal_tokens.repositories` allowlists (serialized with `create_token`'s `FOR SHARE OF r`), returns `409 Conflict` if the target name exists, and logs `repo_renamed`. Local clones should run `flow remote set OWNER/NEW_NAME` (or `flow connect`).
- **`POST /api/v1/repos/{owner}/{name}/delete`** (web `Settings -> Danger zone`): body `{"confirm_repo":"owner/name","password":"..."}`. Verifies exact `owner/name` and Argon2 account password before acquiring `sync_jobs` or row locks, re-checks the owner session inside `lock_repo`, deletes all repository data (including protected branches, conflict proposals and resolution audit rows), prunes/revokes `personal_tokens` allowlists referencing the repo, and logs `repo_deleted` without secrets or contents.

### Purging sensitive files from history (`flow purge`)

Removing a file with `flow ignore` or a normal commit does **not** erase it from immutable commit/object history. To purge a leaked file or directory across all branches:

1. Rotate/revoke the exposed credential immediately (history purge cannot undo exposure).
2. Run `flow purge PATH` (requires the updated `forge-server` deployed, owner credentials with `repo:write` PAT allowlist or owner session, and interactive confirmation).
3. The CLI prompts for exact `OWNER/NAME`, exact `PATH`, and your account password via hidden terminal input (never saved or logged).
4. `POST /api/v1/repos/{owner}/{name}/purge` (`Cache-Control: no-store`, 8 KiB body cap, zero DB migrations, `MAX_PURGE_OBJECTS = 50,000`) verifies the owner grant and Argon2 password, rewrites all refs in one `lock_repo` transaction (including protected branches), deletes all unreachable `objects` rows, remaps `pull_requests.merged_head` (or clears to `NULL` if unmapped), deletes invalidated `pr_approvals`, and logs a structured `repo_path_purged` audit event without file contents, secrets, or passwords.
5. After server success, the CLI rewrites local branch objects (or fetches missing rewritten tips), garbage-collects unreachable `.forge/objects/*`, cleans matching staged entries, and adds `PATH` to `.flowignore`. Collaborators must re-clone to discard their old local object caches.

Remote-linked commit calls `/me` and is not offline. Log follows first parents. Pull fetches and checks ancestry before checkout; only push uses server ref compare-and-swap.

Workspace: `.forge/state.json`, `.forge/objects/<64-hex-id>` JSON `ObjectRecord`s, `.forge/workspace.lock`, plus `.forge/checkout.json` **only while checkout is pending** (approved additive `checkout-v1` protocol). The state schema, canonical object bytes and hash domain are unchanged. Do not make unrelated format/layout changes. Current commits support 0/1/2 parents in `forge-v1`; 2-parent commits need supporting readers. 0/1 bytes stay unchanged, but older binaries are untested; there is no negotiation endpoint or general compatibility guarantee.

## Authentication, limits and readiness

- Browser session and PAT both use Bearer. Session: `flowstate_session_v1_` + 64 lowercase hex, SHA-256 stored, 12-hour expiry. Browser keeps it in React memory, not cookies/localStorage. Cookie/CSRF/Origin enforcement is not implemented; session redesign remains OPEN.
- PAT: `flowstate_pat_v1_` + 64 lowercase hex, separate public metadata `token_id` of 32 hex, SHA-256 stored, expiry 1–90 days, exact `owner/name` allowlist, `repo:read` / `repo:write` (write implies read). Only sessions manage PATs or create repos. PAT access is the intersection of its scope, allowlist, and the account’s current repository permission. Re-granting repository access can restore previously issued PAT access; revoke the PAT itself to permanently disable it. Denied and missing private repository resources both return 404.
- Registered API covers setup/status, setup, session, me, open registration, account invitations, tokens, repo list/create, owner session-only repo rename (`POST /api/v1/repos/{owner}/{name}/rename`) and delete (`POST /api/v1/repos/{owner}/{name}/delete`), private repo collaborators, refs, browse/blob, PR list/create/show/merge, sync fetch/push, owner password-verified history purge (`POST /api/v1/repos/{owner}/{name}/purge`), and conflict workspace routes (`GET /api/v1/repos/{owner}/{name}/conflicts`, `POST …/conflicts/proposals`, `GET …/conflicts/proposals/{id}`, owner-session-only `POST …/conflicts/resolve`, all `Cache-Control: no-store`, JSON bodies capped at 2 MiB). Browser uses query **`ref`**, not `branch`, and returns text preview or metadata with `binary`/`too_large` reason. There are no HTTP history/archive/sync-info routes. PR/merge code is present, **not an approved complete workflow**; superseded PRs are rejected on merge and protected-branch approval now checks `status='open'`.
- HTTP body cap remains 16 MiB, CLI response cap 17 MiB, blob cap 10 MiB, preview cap 1 MiB, tree cap 10,000 files, and existing distinct count/graph caps 1,000. Push/fetch and CLI transfer budgets are **15 MiB inclusive, summed `ObjectRecord.data` base64 string byte lengths**: push charges every supplied record, including records already stored; fetch charges emitted records. JSON overhead is outside this sum but still subject to transport caps. A maximum 10 MiB blob with small tree/commit metadata fits; not every maximum metadata/history combination is guaranteed to fit.
- Expanded snapshot budget is **100 MiB inclusive, summed decoded blob content lengths for every path occurrence in one tree**, not unique blob bytes or history totals. Arithmetic is checked. Server push checks reachable trees before saving objects/ref; fetch checks emitted trees, including blob references pruned by `have`, without auditing pruned commit history. Additional validation lookups share a 1,000 unique-ID sync budget; original traversal guards remain. Merge validates its result before object/ref/PR writes (including fast-forward/no-op/unborn targets); its snapshot validation separately caps unique blob lookups at 1,000.
- CLI validates fetched records/graph against incoming + existing cache before any downloaded object or remote-head update, validates commit targets before tree/commit/state writes, and preflights checkout before worktree writes. Download graph validation is bounded at 1,000 visited `(id,kind)` pairs and 1,000 unique lookup IDs, including existing history. Clone may leave initial directory/metadata scaffolding on rejection. Checkout retains path/ID metadata and decodes/writes one changed blob at a time after full resource/path/dirty checks; sync JSON remains buffered, not unbounded streaming. Legacy overlimit snapshots may be refused, never automatically deleted.
- These are operator safety bounds, **not hard peak-RSS, throughput or production-capacity guarantees**. Storage/retention quotas, graph-growth continuation and measured workload/capacity remain OPEN; scoped B06-D04 numeric policy approval does not close those gates.
- Checkout is atomic per file, not across the workspace. The recovery candidate below handles process interruption/I/O errors; it is not a power-loss durability guarantee. Server object lookup rejects requested row-ID/payload-ID mismatches with a generic internal error; canonical decode/type checks remain at consumers. This is not a whole-graph corruption audit: paths that do not load an object (including fetch `have` pruning) do not validate it.

This is a source-derived baseline, not runtime/security/production certification. HTTPS/external-origin policy, independent security acceptance of setup protection, sustained rate limits, resource quotas, recovery, operational capacity and RPO/RTO still need decisions and verification. PostgreSQL backups must be transaction-consistent with schema/migration history; copying a Go data folder is not a Rust backup. Restore isolated, check schema/app compatibility before auto-migration, and address credentials resurrected by old backups.

## Interrupted checkout: `flow recover`

Switch, pull and clone preflight both snapshots (100 MiB per-path expansion each, a shared 1,000 unique object lookups), staged/dirty files, paths and conflicts before atomically publishing `.forge/checkout.json`. The immutable journal contains exactly `version: "checkout-v1"`, `operation: "switch"|"pull"|"clone"`, and complete `before`/`after` State metadata: no file bodies, credentials or arbitrary deletion lists. Before-State comes from disk, including before a download's RAM-only remote-head update. Replay derives deterministic writes then deletions from validated canonical objects, writes one blob at a time, verifies the target, publishes after-State, verifies again and removes the journal **last**. Downloaded immutable objects are retained on failure.

While the journal exists, ordinary commands (including status) refuse and direct you to **`flow recover`**, which takes the same OS workspace lock and explicitly rolls forward to the original target; no automatic rollback, force or discard mode exists. A residual `workspace.lock` is normal, not a stale owner: never unlink it or bypass its OS lock. Recovery without a journal is a no-op.

Recovery validates the entire intermediate worktree before changing any file, then rechecks each operation's path/ancestors and expected bytes. Replacements allow only old/new content (not absence), creates allow absence/new content, deletions allow old content/absence, unchanged tracked files must match. If state is already after-State (also before==after/no-op), recovery only verifies the target and finalizes; it never replays old deletions. Old-only paths are then untracked and left untouched. Third-state metadata, unknown bytes, missing/corrupt objects, blockers, symlinks/reparse points or malformed metadata cause refusal, not forced overwrite. Preserve conflicting edits outside the workspace at your chosen safe location, investigate and retry; corrupt metadata requires manual investigation. Do not delete the journal or clone over the workspace as a shortcut.

State JSON reads are capped at 10 MiB; each journal State must serialize to at most 10 MiB; raw journal input is capped at 20 MiB + 4 KiB before JSON parsing. Unknown fields and duplicate fields/map keys are refused (including ordinary State reads), not silently discarded. Branches, IDs, staged paths, repository and credential-free HTTPS/loopback origin metadata are validated. Unsupported legacy metadata is left intact for manual investigation. Case-only/directory-spelling and file↔directory transitions are conservatively rejected **before journal publication**. Empty created directories and orphan temporary files may remain; recovery never recursively removes directories or unrelated files.

**Do not use older binaries while a journal is pending**: they do not understand it and cannot be trusted as writers. No backward-writer compatibility is claimed. Downgrade only after recovery finishes and state/worktree are verified. This is scoped process-interruption/I/O-error recovery, **not** whole-workspace atomic visibility, hard-crash/power-loss durability, or defense against a hostile concurrent same-user writer. Separate security review/acceptance of this candidate remains required; other production gates stay open.

## Contributor and local documentation notes

Read [AGENTS.md](AGENTS.md) for safety, no-tests-without-user-ask, Git authorization, branch retention and no-attribution policy. Do not install, start services, add tests or perform Git writes unless authorized for the task. Builds historically passed during bootstrap; no fresh build, test or runtime claim is made by PREP-06 documentation work.

`docs/` is intentionally ignored/local-only and may be absent on clone; do not force-add. When available: `docs/plan.md` (scope), `docs/api.md` (wire/format/workspace), `docs/db.md` (schema/recovery), `docs/prep06/BASELINE.md` (findings/open decisions/proposed QA/packages), `docs/AGENT_HANDOFF.md` (continuity), and `docs/legacy/` (pre-integration originals). These are supplemental, not prerequisites to understand this README.

The optional dispatcher requires local `docs/team-models.json`, its configured worker instructions, mapped installed skills, Pi CLI and verified provider/model access. Even dry-run needs the local mapping; it will not work on an unprovisioned clone. `-Run` triggers inference, GPT requires `-AllowGpt`, and no automatic fallback exists. Check provider access and usage limits when dispatching. Do not modify model configuration without authorization or treat helper flags as a security sandbox.
