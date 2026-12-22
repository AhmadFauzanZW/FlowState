use anyhow::{bail, ensure, Context, Result};
use forge_core::{valid_id, validate_path, Commit, Object, ObjectRecord, Tree, MAX_BLOB};
use serde::Deserialize;
use similar::{ChangeTag, TextDiff};
use std::{
    collections::BTreeMap,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Staged,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusEntry {
    pub status: FileStatus,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitEntry {
    pub short_id: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchEntry {
    pub name: String,
    pub current: bool,
}

#[derive(Clone, Debug, Default)]
pub struct RepoSnapshot {
    pub branch: String,
    pub pending_recovery: bool,
    pub entries: Vec<StatusEntry>,
    pub branches: Vec<BranchEntry>,
    pub commits: Vec<CommitEntry>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffLineKind {
    Hunk,
    Context,
    Added,
    Removed,
}

#[derive(Clone, Debug)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_no: Option<usize>,
    pub new_no: Option<usize>,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct FileDiff {
    pub path: String,
    pub mode_label: String,
    pub additions: usize,
    pub deletions: usize,
    pub note: Option<String>,
    pub lines: Vec<DiffLine>,
}

#[derive(Deserialize)]
struct RawState {
    branch: String,
    heads: BTreeMap<String, Option<String>>,
    #[serde(default)]
    staged: BTreeMap<String, Option<String>>,
}

fn flow_bin() -> PathBuf {
    env::var_os("FORGE_FLOW_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("flow"))
}

fn run_flow(repo: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new(flow_bin());
    cmd.current_dir(repo).args(args);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let output = cmd
        .output()
        .with_context(|| format!("failed to run `{}` (is `flow` on PATH?)", flow_bin().display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        let detail = stderr.trim();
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
    let path = repo.join(".forge").join("checkout.json");
    fs::symlink_metadata(path).is_ok()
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
    match run_flow(repo, &["status"]) {
        Ok(out) => {
            let (branch, entries) = parse_status(&out);
            snap.branch = branch;
            snap.entries = entries;
        }
        Err(err) => {
            snap.error = Some(err.to_string());
            return snap;
        }
    }

    match run_flow(repo, &["branch"]) {
        Ok(out) => snap.branches = parse_branches(&out),
        Err(err) => snap.error = Some(err.to_string()),
    }

    match run_flow(repo, &["log"]) {
        Ok(out) => snap.commits = parse_log(&out),
        Err(err) => {
            // Fresh repo with no commits may still succeed with empty output; preserve any error only if empty didn't happen.
            let msg = err.to_string();
            if snap.error.is_none() && !msg.contains("no commits") {
                snap.error = Some(msg);
            }
        }
    }

    snap
}

pub fn stage_path(repo: &Path, rel_path: &str) -> Result<()> {
    validate_path(rel_path)?;
    run_flow(repo, &["add", "--", rel_path])?;
    Ok(())
}

pub fn commit_staged(repo: &Path, message: &str) -> Result<String> {
    let trimmed = message.trim();
    ensure!(!trimmed.is_empty(), "commit message cannot be empty");
    let out = run_flow(repo, &["commit", "-m", trimmed])?;
    Ok(out.trim().to_owned())
}

pub fn switch_branch(repo: &Path, branch: &str) -> Result<()> {
    forge_core::validate_branch(branch)?;
    run_flow(repo, &["switch", branch])?;
    Ok(())
}

pub fn recover_checkout(repo: &Path) -> Result<String> {
    let out = run_flow(repo, &["recover"])?;
    Ok(out.trim().to_owned())
}

fn parse_status(output: &str) -> (String, Vec<StatusEntry>) {
    let mut branch = String::new();
    let mut entries = Vec::new();
    for line in output.lines() {
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix("On branch ") {
            branch = rest.to_owned();
        } else if let Some(rest) = line.strip_prefix("staged ") {
            entries.push(StatusEntry {
                status: FileStatus::Staged,
                path: rest.to_owned(),
            });
        } else if let Some(rest) = line.strip_prefix("modified ") {
            entries.push(StatusEntry {
                status: FileStatus::Modified,
                path: rest.to_owned(),
            });
        } else if let Some(rest) = line.strip_prefix("deleted ") {
            entries.push(StatusEntry {
                status: FileStatus::Deleted,
                path: rest.to_owned(),
            });
        }
    }
    (branch, entries)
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
                if name.is_empty() {
                    None
                } else {
                    Some(BranchEntry {
                        name: name.to_owned(),
                        current: false,
                    })
                }
            } else {
                None
            }
        })
        .collect()
}

fn parse_log(output: &str) -> Vec<CommitEntry> {
    output
        .lines()
        .filter_map(|line| {
            let (short_id, raw_msg) = line.split_once(' ')?;
            let message = serde_json::from_str::<String>(raw_msg)
                .unwrap_or_else(|_| raw_msg.trim_matches('"').to_owned());
            Some(CommitEntry {
                short_id: short_id.to_owned(),
                message,
            })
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
    ensure!(
        buf.len() as u64 <= limit,
        "file grew past read limit: {}",
        path.display()
    );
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

fn read_head_tree(repo: &Path, state: &RawState) -> Result<Tree> {
    let Some(Some(commit_id)) = state.heads.get(&state.branch) else {
        return Ok(BTreeMap::new());
    };
    let commit: Commit = match read_object(repo, commit_id)? {
        Object::Commit(c) => c,
        _ => bail!("head object {commit_id} is not a commit"),
    };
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

fn decode_utf8_text(bytes: &[u8]) -> Option<&str> {
    if bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

/// Read-only unified diff computed from `.forge/objects/*` and the working tree.
/// Never modifies workspace state, locks, or objects.
pub fn diff_for_entry(repo: &Path, entry: &StatusEntry) -> Result<FileDiff> {
    validate_path(&entry.path)?;
    let state = read_state(repo)?;
    let head_tree = read_head_tree(repo, &state)?;

    let old_bytes = match head_tree.get(&entry.path) {
        Some(id) => Some(read_blob_bytes(repo, id)?),
        None => None,
    };

    let (mode_label, new_bytes) = match entry.status {
        FileStatus::Staged => match state.staged.get(&entry.path) {
            Some(Some(id)) => ("HEAD → Staged".to_owned(), Some(read_blob_bytes(repo, id)?)),
            Some(None) => ("HEAD → Staged Delete".to_owned(), None),
            None => (
                "HEAD → Worktree".to_owned(),
                read_worktree_blob(repo, &entry.path)?,
            ),
        },
        FileStatus::Modified => (
            "HEAD → Worktree".to_owned(),
            read_worktree_blob(repo, &entry.path)?,
        ),
        FileStatus::Deleted => ("HEAD → Deleted".to_owned(), None),
    };

    let old_raw = old_bytes.as_deref().unwrap_or(&[]);
    let new_raw = new_bytes.as_deref().unwrap_or(&[]);

    let (Some(old_text), Some(new_text)) = (decode_utf8_text(old_raw), decode_utf8_text(new_raw))
    else {
        return Ok(FileDiff {
            path: entry.path.clone(),
            mode_label,
            additions: 0,
            deletions: 0,
            note: Some(format!(
                "Binary or non-UTF-8 content (old: {} B, new: {} B).",
                old_raw.len(),
                new_raw.len()
            )),
            lines: Vec::new(),
        });
    };

    let diff = TextDiff::from_lines(old_text, new_text);
    let mut lines = Vec::new();
    let mut additions = 0usize;
    let mut deletions = 0usize;

    for group in diff.grouped_ops(3) {
        if let (Some(first), Some(last)) = (group.first(), group.last()) {
            let old_start = first.old_range().start + 1;
            let old_len = last.old_range().end - first.old_range().start;
            let new_start = first.new_range().start + 1;
            let new_len = last.new_range().end - first.new_range().start;
            lines.push(DiffLine {
                kind: DiffLineKind::Hunk,
                old_no: None,
                new_no: None,
                text: format!("@@ -{old_start},{old_len} +{new_start},{new_len} @@"),
            });
        }

        for op in group {
            for change in diff.iter_changes(&op) {
                let text = change.value().trim_end_matches(['\r', '\n']).to_owned();
                match change.tag() {
                    ChangeTag::Equal => lines.push(DiffLine {
                        kind: DiffLineKind::Context,
                        old_no: change.old_index().map(|i| i + 1),
                        new_no: change.new_index().map(|i| i + 1),
                        text,
                    }),
                    ChangeTag::Insert => {
                        additions += 1;
                        lines.push(DiffLine {
                            kind: DiffLineKind::Added,
                            old_no: None,
                            new_no: change.new_index().map(|i| i + 1),
                            text,
                        });
                    }
                    ChangeTag::Delete => {
                        deletions += 1;
                        lines.push(DiffLine {
                            kind: DiffLineKind::Removed,
                            old_no: change.old_index().map(|i| i + 1),
                            new_no: None,
                            text,
                        });
                    }
                }
            }
        }
    }

    let note = if lines.is_empty() {
        Some("No line differences.".into())
    } else {
        None
    };

    Ok(FileDiff {
        path: entry.path.clone(),
        mode_label,
        additions,
        deletions,
        note,
        lines,
    })
}
