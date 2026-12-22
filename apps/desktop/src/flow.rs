use anyhow::{bail, ensure, Context, Result};
use forge_core::{valid_id, validate_branch, validate_path, Commit, Object, ObjectRecord, Tree, MAX_BLOB};
use serde::Deserialize;
use similar::TextDiff;
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const MAX_STATE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_OBJECT_BYTES: u64 = 16 * 1024 * 1024;

/// RAM-only token wrapper. Intentionally does NOT implement Debug or Display so secrets
/// cannot be formatted into logs, error messages, or UI text by accident.
#[derive(Clone)]
pub struct SessionToken {
    inner: String,
}

impl SessionToken {
    pub fn new(raw: String) -> Result<Self> {
        let trimmed = raw.trim().to_owned();
        ensure!(!trimmed.is_empty(), "token cannot be empty");
        ensure!(
            !trimmed.chars().any(|c| c == '\0' || c == '\r' || c == '\n'),
            "token contains invalid control characters"
        );
        Ok(Self { inner: trimmed })
    }

    pub fn as_str(&self) -> &str {
        &self.inner
    }

    pub fn clear(&mut self) {
        // SAFETY: Writing 0x00 bytes preserves valid UTF-8, and volatile writes prevent
        // dead-store elimination of the secret wipe in release builds.
        unsafe {
            for byte in self.inner.as_bytes_mut() {
                std::ptr::write_volatile(byte, 0);
            }
        }
        self.inner.clear();
    }
}

impl Drop for SessionToken {
    fn drop(&mut self) {
        self.clear();
    }
}

pub fn redact_secret(text: &str, token: Option<&SessionToken>) -> String {
    match token {
        Some(tok) if !tok.as_str().is_empty() => text.replace(tok.as_str(), "[REDACTED]"),
        _ => text.to_owned(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct PrSummary {
    pub number: i64,
    pub source: String,
    pub target: String,
    pub title: String,
    pub status: String,
    pub merged_head: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct PrListResponse {
    items: Vec<PrSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct PrDetail {
    pub number: i64,
    pub source: String,
    pub target: String,
    pub title: String,
    pub status: String,
    pub merged_head: Option<String>,
    #[serde(default)]
    pub changed_paths: Vec<String>,
    #[serde(default)]
    pub review: Option<serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    StagedAdd,
    StagedModify,
    StagedDelete,
    Modified,
    Deleted,
    Untracked,
}

impl ChangeKind {
    pub fn is_staged(self) -> bool {
        matches!(self, Self::StagedAdd | Self::StagedModify | Self::StagedDelete)
    }

    pub fn is_tracked_unstaged(self) -> bool {
        matches!(self, Self::Modified | Self::Deleted)
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::StagedAdd => "S+",
            Self::StagedModify => "SM",
            Self::StagedDelete => "SD",
            Self::Modified => "M",
            Self::Deleted => "D",
            Self::Untracked => "U",
        }
    }

    pub fn mode_label(self) -> &'static str {
        match self {
            Self::StagedAdd => "New (Staged)",
            Self::StagedModify => "HEAD → Staged",
            Self::StagedDelete => "HEAD → Staged Delete",
            Self::Modified => "HEAD → Worktree",
            Self::Deleted => "HEAD → Deleted",
            Self::Untracked => "Untracked (New File)",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusEntry {
    pub kind: ChangeKind,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CommitEntry {
    pub id: String,
    pub short_id: String,
    pub parents: Vec<String>,
    pub author_id: String,
    pub username: String,
    pub display_name: String,
    pub timestamp: i64,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchEntry {
    pub name: String,
    pub current: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AheadBehind {
    pub ahead: usize,
    pub behind: usize,
}

#[derive(Clone, Debug, Default)]
pub struct RepoSnapshot {
    pub branch: String,
    pub head: Option<String>,
    pub remote: Option<String>,
    pub origin: Option<String>,
    pub remote_head: Option<String>,
    pub ahead_behind: Option<AheadBehind>,
    pub pending_recovery: bool,
    pub entries: Vec<StatusEntry>,
    pub ignored_count: usize,
    pub branches: Vec<BranchEntry>,
    pub commits: Vec<CommitEntry>,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct LoadedPatch {
    pub path: String,
    pub mode_label: String,
    pub patch: Option<String>,
    pub additions: usize,
    pub deletions: usize,
    pub note: Option<String>,
}

#[derive(Deserialize)]
struct RawStatusJson {
    branch: String,
    head: Option<String>,
    remote: Option<String>,
    origin: Option<String>,
    remote_head: Option<String>,
    staged: Vec<RawStagedItem>,
    modified: Vec<String>,
    deleted: Vec<String>,
    untracked: Vec<String>,
    ignored_count: usize,
}

#[derive(Deserialize)]
struct RawStagedItem {
    path: String,
    kind: String,
}

#[derive(Deserialize)]
struct RawState {
    branch: String,
    heads: BTreeMap<String, Option<String>>,
    #[serde(default)]
    staged: BTreeMap<String, Option<String>>,
}

pub fn flow_bin() -> PathBuf {
    env::var_os("FORGE_FLOW_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("flow"))
}

/// Non-mutating check to verify `flow` CLI is callable on this machine.
pub fn probe_flow_cli() -> Option<String> {
    let bin = flow_bin();
    let mut cmd = Command::new(&bin);
    cmd.arg("--help")
        .env_remove("FORGE_TOKEN")
        .env_remove("FORGE_SESSION");
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.output().ok()?;
    if out.status.success() {
        Some(bin.display().to_string())
    } else {
        None
    }
}

fn run_flow(repo: &Path, args: &[&str]) -> Result<String> {
    run_flow_inner(Some(repo), args, None)
}

fn run_flow_authed(repo: Option<&Path>, args: &[&str], token: &SessionToken) -> Result<String> {
    run_flow_inner(repo, args, Some(token))
}

fn run_flow_inner(repo: Option<&Path>, args: &[&str], token: Option<&SessionToken>) -> Result<String> {
    let mut cmd = Command::new(flow_bin());
    if let Some(dir) = repo {
        cmd.current_dir(dir);
    }
    cmd.args(args);
    match token {
        Some(tok) => {
            cmd.env("FORGE_TOKEN", tok.as_str());
        }
        None => {
            // Do not leak an inherited shell FORGE_TOKEN to local-only commands.
            cmd.env_remove("FORGE_TOKEN");
        }
    }
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let output = cmd.output().with_context(|| {
        format!(
            "failed to run `{}` (is `flow` on PATH or FORGE_FLOW_BIN set?)",
            flow_bin().display()
        )
    })?;
    let stdout = redact_secret(&String::from_utf8_lossy(&output.stdout), token);
    let stderr = redact_secret(&String::from_utf8_lossy(&output.stderr), token);
    if !output.status.success() {
        let detail = stderr.trim();
        if detail.contains("unexpected argument '--json'") {
            bail!(
                "`{}` does not support Phase 1 `--json` flags yet. Rebuild/install `flow` from main or set FORGE_FLOW_BIN.",
                flow_bin().display()
            );
        }
        if detail.is_empty() {
            bail!("flow {} exited with {}", args.join(" "), output.status);
        }
        bail!("{detail}");
    }
    Ok(stdout)
}

pub fn has_forge_dir(repo: &Path) -> bool {
    let meta = repo.join(".forge");
    fs::symlink_metadata(&meta)
        .map(|m| m.is_dir() && !m.file_type().is_symlink())
        .unwrap_or(false)
}

pub fn pending_recovery(repo: &Path) -> bool {
    fs::symlink_metadata(repo.join(".forge").join("checkout.json")).is_ok()
}

pub fn load_snapshot(repo: &Path) -> RepoSnapshot {
    if !has_forge_dir(repo) {
        return RepoSnapshot {
            error: Some("Selected folder does not contain a FlowState (.forge) workspace.".into()),
            ..Default::default()
        };
    }

    if pending_recovery(repo) {
        let branch = read_state(repo)
            .map(|s| s.branch)
            .unwrap_or_else(|_| "(pending recovery)".into());
        return RepoSnapshot {
            branch,
            pending_recovery: true,
            error: Some(
                "Checkout recovery is pending (.forge/checkout.json). Run `flow recover` before making changes."
                    .into(),
            ),
            ..Default::default()
        };
    }

    let mut snap = RepoSnapshot::default();
    match run_flow(repo, &["status", "--json"]) {
        Ok(out) => match serde_json::from_str::<RawStatusJson>(&out) {
            Ok(parsed) => {
                snap.branch = parsed.branch;
                snap.head = parsed.head;
                snap.remote = parsed.remote;
                snap.origin = parsed.origin;
                snap.remote_head = parsed.remote_head;
                snap.ignored_count = parsed.ignored_count;

                let mut entries = Vec::new();
                for s in parsed.staged {
                    let kind = match s.kind.as_str() {
                        "add" => ChangeKind::StagedAdd,
                        "delete" => ChangeKind::StagedDelete,
                        _ => ChangeKind::StagedModify,
                    };
                    entries.push(StatusEntry { kind, path: s.path });
                }
                for path in parsed.modified {
                    entries.push(StatusEntry {
                        kind: ChangeKind::Modified,
                        path,
                    });
                }
                for path in parsed.deleted {
                    entries.push(StatusEntry {
                        kind: ChangeKind::Deleted,
                        path,
                    });
                }
                for path in parsed.untracked {
                    entries.push(StatusEntry {
                        kind: ChangeKind::Untracked,
                        path,
                    });
                }
                entries.sort_by(|a, b| a.path.cmp(&b.path));
                snap.entries = entries;
            }
            Err(err) => {
                snap.error = Some(format!("Failed to parse `flow status --json`: {err}"));
                return snap;
            }
        },
        Err(err) => {
            snap.error = Some(err.to_string());
            return snap;
        }
    }

    if let Ok(out) = run_flow(repo, &["branch"]) {
        snap.branches = parse_branches(&out);
    }

    match run_flow(repo, &["log", "--json"]) {
        Ok(out) => match serde_json::from_str::<Vec<CommitEntry>>(&out) {
            Ok(commits) => snap.commits = commits,
            Err(err) => snap.error = Some(format!("Failed to parse `flow log --json`: {err}")),
        },
        Err(err) => {
            if snap.error.is_none() {
                snap.error = Some(err.to_string());
            }
        }
    }

    if let (Some(local), Some(remote)) = (snap.head.as_deref(), snap.remote_head.as_deref()) {
        snap.ahead_behind = compute_ahead_behind(repo, local, remote).ok();
    }

    snap
}

pub fn stage_path(repo: &Path, rel_path: &str) -> Result<String> {
    validate_path(rel_path)?;
    run_flow(repo, &["add", "--", rel_path])?;
    Ok(format!("Staged `{rel_path}`."))
}

pub fn unstage_path(repo: &Path, rel_path: &str) -> Result<String> {
    validate_path(rel_path)?;
    let out = run_flow(repo, &["unstage", "--", rel_path])?;
    let count = out.lines().filter(|l| l.starts_with("unstaged ")).count();
    Ok(format!("Unstaged `{rel_path}` ({count} file(s))."))
}

pub fn discard_path(repo: &Path, rel_path: &str) -> Result<String> {
    validate_path(rel_path)?;
    let out = run_flow(repo, &["discard", "--", rel_path])?;
    let count = out.lines().filter(|l| l.starts_with("discarded ")).count();
    Ok(format!("Discarded `{rel_path}` ({count} file(s) restored to HEAD)."))
}

pub fn ignore_add(repo: &Path, rel_path: &str, is_dir: bool) -> Result<String> {
    validate_path(rel_path)?;
    let pattern = if is_dir {
        format!("{}/", rel_path.trim_end_matches('/'))
    } else {
        rel_path.to_owned()
    };
    let out = run_flow(repo, &["ignore", "add", "--", &pattern])?;
    Ok(out.trim().to_owned())
}

pub fn commit_staged(repo: &Path, message: &str) -> Result<String> {
    let trimmed = message.trim();
    ensure!(!trimmed.is_empty(), "commit message cannot be empty");
    let out = run_flow(repo, &["commit", "-m", trimmed])?;
    Ok(out.trim().to_owned())
}

pub fn create_branch(repo: &Path, branch: &str) -> Result<String> {
    let name = branch.trim();
    validate_branch(name)?;
    run_flow(repo, &["branch", name])?;
    run_flow(repo, &["switch", name])?;
    Ok(format!("Created and switched to `{name}`."))
}

pub fn switch_branch(repo: &Path, branch: &str) -> Result<String> {
    validate_branch(branch)?;
    run_flow(repo, &["switch", branch])?;
    Ok(format!("Switched to `{branch}`."))
}

pub fn recover_checkout(repo: &Path) -> Result<String> {
    let out = run_flow(repo, &["recover"])?;
    Ok(out.trim().to_owned())
}

fn validate_server_url(raw: &str) -> Result<String> {
    let s = raw.trim().trim_end_matches('/');
    ensure!(!s.is_empty(), "server URL cannot be empty");
    let lower = s.to_ascii_lowercase();
    let loopback = lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("http://[::1]");
    ensure!(
        lower.starts_with("https://") || loopback,
        "server URL must use HTTPS (or loopback HTTP for local development)"
    );
    ensure!(
        !s.contains('@') && !s.contains('?') && !s.contains('#') && !s.chars().any(char::is_whitespace),
        "server URL must be a plain origin without credentials, query, or fragment"
    );
    Ok(s.to_owned())
}

fn validate_repo_slug(raw: &str) -> Result<String> {
    let s = raw.trim();
    let parts: Vec<_> = s.split('/').collect();
    ensure!(
        parts.len() == 2
            && parts.iter().all(|p| !p.is_empty()
                && p.len() <= 64
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))),
        "repository must be lowercase `owner/name`"
    );
    Ok(s.to_owned())
}

pub fn configure_remote(
    repo: &Path,
    server: &str,
    repository: &str,
    replace: bool,
) -> Result<String> {
    let origin = validate_server_url(server)?;
    let slug = validate_repo_slug(repository)?;
    let sub = if replace { "set" } else { "add" };
    let out = run_flow(repo, &["--server", &origin, "remote", sub, "--", &slug])?;
    Ok(out.trim().to_owned())
}

pub fn clone_repo(
    target_dir: &Path,
    server: &str,
    repository: &str,
    token: &SessionToken,
) -> Result<String> {
    let origin = validate_server_url(server)?;
    let slug = validate_repo_slug(repository)?;
    let dir_str = target_dir
        .to_str()
        .context("target directory path must be valid UTF-8")?;
    let out = run_flow_authed(None, &["--server", &origin, "clone", "--", &slug, dir_str], token)?;
    Ok(out.trim().to_owned())
}

pub fn push_branch(repo: &Path, origin: &str, token: &SessionToken) -> Result<String> {
    let server = validate_server_url(origin)?;
    let out = run_flow_authed(Some(repo), &["--server", &server, "push"], token)?;
    Ok(out.trim().to_owned())
}

pub fn pull_branch(repo: &Path, origin: &str, token: &SessionToken) -> Result<String> {
    let server = validate_server_url(origin)?;
    let out = run_flow_authed(Some(repo), &["--server", &server, "pull"], token)?;
    Ok(out.trim().to_owned())
}

pub fn pr_list(repo: &Path, origin: &str, token: &SessionToken) -> Result<Vec<PrSummary>> {
    let server = validate_server_url(origin)?;
    let out = run_flow_authed(Some(repo), &["--server", &server, "pr", "list"], token)?;
    let parsed: PrListResponse =
        serde_json::from_str(&out).context("failed to parse `flow pr list` JSON")?;
    Ok(parsed.items)
}

pub fn pr_show(repo: &Path, origin: &str, number: i64, token: &SessionToken) -> Result<PrDetail> {
    let server = validate_server_url(origin)?;
    let num = number.to_string();
    let out = run_flow_authed(Some(repo), &["--server", &server, "pr", "show", &num], token)?;
    serde_json::from_str(&out).context("failed to parse `flow pr show` JSON")
}

pub fn pr_create(
    repo: &Path,
    origin: &str,
    base: &str,
    title: &str,
    token: &SessionToken,
) -> Result<PrSummary> {
    let server = validate_server_url(origin)?;
    let base = base.trim();
    let title = title.trim();
    validate_branch(base)?;
    ensure!(!title.is_empty(), "PR title cannot be empty");
    let base_arg = format!("--base={base}");
    let title_arg = format!("--title={title}");
    let out = run_flow_authed(
        Some(repo),
        &["--server", &server, "pr", "create", &base_arg, &title_arg],
        token,
    )?;
    serde_json::from_str(&out).context("failed to parse `flow pr create` JSON")
}

pub fn pr_merge(repo: &Path, origin: &str, number: i64, token: &SessionToken) -> Result<PrSummary> {
    let server = validate_server_url(origin)?;
    let num = number.to_string();
    let out = run_flow_authed(Some(repo), &["--server", &server, "pr", "merge", &num], token)?;
    serde_json::from_str(&out).context("failed to parse `flow pr merge` JSON")
}

pub fn reveal_in_file_manager(repo: &Path, rel_path: &str) -> Result<()> {
    validate_path(rel_path)?;
    let mut full = repo.to_path_buf();
    for part in rel_path.split('/') {
        full.push(part);
    }
    #[cfg(windows)]
    {
        if full.is_file() {
            Command::new("explorer.exe")
                .arg(format!("/select,{}", full.display()))
                .spawn()?;
        } else {
            let target = if full.exists() { &full } else { full.parent().unwrap_or(repo) };
            Command::new("explorer.exe").arg(target).spawn()?;
        }
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        if full.is_file() {
            cmd.arg("-R").arg(&full);
        } else {
            cmd.arg(if full.exists() { &full } else { repo });
        }
        cmd.spawn()?;
        return Ok(());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target = if full.is_dir() { &full } else { full.parent().unwrap_or(repo) };
        Command::new("xdg-open").arg(target).spawn()?;
        return Ok(());
    }
}

pub fn format_timestamp(nanos: i64) -> String {
    if nanos <= 0 {
        return "—".into();
    }
    let secs = (nanos / 1_000_000_000) as u64;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(secs);
    let diff = now.saturating_sub(secs);
    if diff < 60 {
        format!("{diff}s ago")
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

fn parse_branches(output: &str) -> Vec<BranchEntry> {
    output
        .lines()
        .filter_map(|line| {
            if let Some(rest) = line.strip_prefix("* ") {
                Some(BranchEntry {
                    name: rest.trim().to_owned(),
                    current: true,
                })
            } else if let Some(rest) = line.strip_prefix("  ") {
                let name = rest.trim();
                (!name.is_empty()).then(|| BranchEntry {
                    name: name.to_owned(),
                    current: false,
                })
            } else {
                None
            }
        })
        .collect()
}

fn read_regular_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("failed to inspect {}", path.display()))?;
    ensure!(
        !meta.file_type().is_symlink(),
        "refusing to read symlink: {}",
        path.display()
    );
    ensure!(
        meta.is_file(),
        "path is not a regular file: {}",
        path.display()
    );
    ensure!(
        meta.len() <= limit,
        "file exceeds read limit ({} bytes): {}",
        limit,
        path.display()
    );
    let file = fs::File::open(path)?;
    let mut buf = Vec::with_capacity(meta.len().min(64 * 1024) as usize);
    file.take(limit.saturating_add(1)).read_to_end(&mut buf)?;
    ensure!(buf.len() as u64 <= limit, "file grew past read limit");
    Ok(buf)
}

fn read_state(repo: &Path) -> Result<RawState> {
    let bytes = read_regular_bounded(&repo.join(".forge").join("state.json"), MAX_STATE_BYTES)?;
    serde_json::from_slice(&bytes).context("failed to parse .forge/state.json")
}

fn read_object(repo: &Path, id: &str) -> Result<Object> {
    ensure!(valid_id(id), "invalid object id: {id}");
    let path = repo.join(".forge").join("objects").join(id);
    let bytes = read_regular_bounded(&path, MAX_OBJECT_BYTES)?;
    let record: ObjectRecord =
        serde_json::from_slice(&bytes).with_context(|| format!("invalid object record {id}"))?;
    ensure!(record.id == id, "object id mismatch for {id}");
    record.decode()
}

fn read_commit(repo: &Path, id: &str) -> Result<Commit> {
    match read_object(repo, id)? {
        Object::Commit(c) => Ok(c),
        _ => bail!("object {id} is not a commit"),
    }
}

fn read_head_tree(repo: &Path, state: &RawState) -> Result<Tree> {
    let Some(Some(commit_id)) = state.heads.get(&state.branch) else {
        return Ok(BTreeMap::new());
    };
    let commit = read_commit(repo, commit_id)?;
    match read_object(repo, &commit.tree)? {
        Object::Tree(t) => Ok(t),
        _ => bail!("tree object {} is not a tree", commit.tree),
    }
}

fn read_blob_bytes(repo: &Path, id: &str) -> Result<Vec<u8>> {
    match read_object(repo, id)? {
        Object::Blob(b) => Ok(b),
        _ => bail!("object {id} is not a blob"),
    }
}

fn read_worktree_blob(repo: &Path, rel_path: &str) -> Result<Option<Vec<u8>>> {
    let mut full = repo.to_path_buf();
    for part in rel_path.split('/') {
        full.push(part);
    }
    match fs::symlink_metadata(&full) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
        Ok(_) => Ok(Some(read_regular_bounded(&full, MAX_BLOB as u64)?)),
    }
}

fn ancestors(repo: &Path, start: &str) -> Result<HashSet<String>> {
    let mut stack = vec![start.to_owned()];
    let mut seen = HashSet::new();
    while let Some(id) = stack.pop() {
        if seen.insert(id.clone()) {
            ensure!(seen.len() <= 2_000, "commit walk limit exceeded");
            stack.extend(read_commit(repo, &id)?.parents);
        }
    }
    Ok(seen)
}

fn compute_ahead_behind(repo: &Path, local: &str, remote: &str) -> Result<AheadBehind> {
    if local == remote {
        return Ok(AheadBehind { ahead: 0, behind: 0 });
    }
    let local_anc = ancestors(repo, local)?;
    let remote_anc = ancestors(repo, remote)?;
    let ahead = local_anc.difference(&remote_anc).count();
    let behind = remote_anc.difference(&local_anc).count();
    Ok(AheadBehind { ahead, behind })
}

fn decode_utf8_text(bytes: &[u8]) -> Option<&str> {
    if bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

/// Builds a standard unified git-style patch string for `gpui_component::diff::DiffFile::parse`.
/// Never modifies workspace state, locks, or objects.
pub fn load_patch_for_entry(repo: &Path, entry: &StatusEntry) -> Result<LoadedPatch> {
    validate_path(&entry.path)?;
    let state = read_state(repo)?;
    let head_tree = read_head_tree(repo, &state)?;

    let old_bytes = match (entry.kind, head_tree.get(&entry.path)) {
        (ChangeKind::Untracked | ChangeKind::StagedAdd, _) => None,
        (_, Some(id)) => Some(read_blob_bytes(repo, id)?),
        (_, None) => None,
    };

    let new_bytes = match entry.kind {
        ChangeKind::StagedAdd | ChangeKind::StagedModify => match state.staged.get(&entry.path) {
            Some(Some(id)) => Some(read_blob_bytes(repo, id)?),
            _ => None,
        },
        ChangeKind::StagedDelete | ChangeKind::Deleted => None,
        ChangeKind::Modified | ChangeKind::Untracked => read_worktree_blob(repo, &entry.path)?,
    };

    let old_raw = old_bytes.as_deref().unwrap_or(&[]);
    let new_raw = new_bytes.as_deref().unwrap_or(&[]);

    let (Some(old_text), Some(new_text)) = (decode_utf8_text(old_raw), decode_utf8_text(new_raw))
    else {
        return Ok(LoadedPatch {
            path: entry.path.clone(),
            mode_label: entry.kind.mode_label().into(),
            patch: None,
            additions: 0,
            deletions: 0,
            note: Some(format!(
                "Binary or non-UTF-8 content (old: {} B, new: {} B).",
                old_raw.len(),
                new_raw.len()
            )),
        });
    };

    let diff = TextDiff::from_lines(old_text, new_text);
    let mut additions = 0usize;
    let mut deletions = 0usize;
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => additions += 1,
            similar::ChangeTag::Delete => deletions += 1,
            similar::ChangeTag::Equal => {}
        }
    }

    let old_header = if old_bytes.is_none() {
        "/dev/null".to_owned()
    } else {
        format!("a/{}", entry.path)
    };
    let new_header = if new_bytes.is_none() {
        "/dev/null".to_owned()
    } else {
        format!("b/{}", entry.path)
    };

    let mut body = diff
        .unified_diff()
        .context_radius(3)
        .header(&old_header, &new_header)
        .to_string();

    if body.is_empty() {
        return Ok(LoadedPatch {
            path: entry.path.clone(),
            mode_label: entry.kind.mode_label().into(),
            patch: None,
            additions: 0,
            deletions: 0,
            note: Some(if new_raw.is_empty() && old_raw.is_empty() {
                "Empty file.".into()
            } else {
                "No line differences.".into()
            }),
        });
    }

    let mut patch = format!("diff --git a/{} b/{}\n", entry.path, entry.path);
    if old_bytes.is_none() {
        patch.push_str("new file mode 100644\n");
    } else if new_bytes.is_none() {
        patch.push_str("deleted file mode 100644\n");
    }
    patch.push_str(&body);
    if !patch.ends_with('\n') {
        patch.push('\n');
    }
    body.clear();

    Ok(LoadedPatch {
        path: entry.path.clone(),
        mode_label: entry.kind.mode_label().into(),
        patch: Some(patch),
        additions,
        deletions,
        note: None,
    })
}
