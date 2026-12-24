use super::*;
use crate::conflicts_diff as diff;
use crate::conflicts_diff::TextFile;
use serde::Serialize;

#[derive(Clone, Serialize)]
struct ChangelogEntryItem {
    line: String,
    date: String,
    username: String,
    text: String,
    candidate: String,
    path: String,
    file_line: usize,
    cancelled: bool,
    reason: Option<String>,
}

#[derive(Clone, Serialize)]
struct ChangelogError {
    candidate: String,
    path: String,
    line: usize,
    text: String,
    message: String,
}

struct ChangelogData {
    path: String,
    changed: bool,
    target_text: Option<TextFile>,
    target_present: bool,
    entries: Vec<ChangelogEntryItem>,
    errors: Vec<ChangelogError>,
}

pub(super) const MAX_CANDIDATES: usize = 8;
pub(super) const MAX_PATHS: usize = 32;
const MAX_PROPOSALS: usize = 32;
const MAX_BRANCHES: usize = 64;
const DIFF_BUDGET: usize = 2 * 1024 * 1024;
const PROPOSAL_PREVIEW_CHARS: usize = 65_536;
const DIFF_OPS_PER_PAIR: usize = 400;
const LIMIT: ApiError = ApiError(StatusCode::BAD_REQUEST, "workspace_limit", "workspace exceeds candidate or differing-path limit");
const STALE: ApiError = ApiError(StatusCode::CONFLICT, "stale_workspace", "target or candidate head changed; reload the workspace");
const INCOMPLETE: ApiError = ApiError(StatusCode::BAD_REQUEST, "incomplete_decisions", "every differing path needs an explicit decision");

#[derive(Clone)]
struct Candidate {
    ref_name: String,
    head: String,
    kind: &'static str,
    pr: Option<i64>,
    title: Option<String>,
    creator: Option<String>,
    tree: forge_core::Tree,
}

struct WorkspaceParts {
    target_head: String,
    target_tree: forge_core::Tree,
    base: Option<(String, forge_core::Tree)>,
    candidates: Vec<Candidate>,
}

#[derive(Clone)]
struct BlobInfo {
    size: usize,
    text: Option<TextFile>,
}

async fn load_blob(tx: &mut Transaction<'_, Postgres>, owner: &str, name: &str, id: &str) -> Result<BlobInfo> {
    let record = read_object(tx, owner, name, id).await?.ok_or(INTERNAL)?;
    let Object::Blob(bytes) = record.decode().map_err(|_| INTERNAL)? else { return Err(INTERNAL); };
    Ok(BlobInfo { size: bytes.len(), text: TextFile::parse(&bytes) })
}

async fn cached_blob(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    name: &str,
    id: &str,
    cache: &mut BTreeMap<String, BlobInfo>,
) -> Result<BlobInfo> {
    if let Some(info) = cache.get(id) {
        return Ok(info.clone());
    }
    let info = load_blob(tx, owner, name, id).await?;
    cache.insert(id.to_owned(), info.clone());
    Ok(info)
}

fn root_changelog_key(tree: &forge_core::Tree) -> Option<String> {
    tree.keys().find(|path| diff::is_root_changelog(path)).cloned()
}

fn meta_json(entry: Option<&String>, info: Option<&BlobInfo>) -> Value {
    match (entry, info) {
        (Some(id), Some(info)) => json!({
            "present": true,
            "blob": id,
            "size": info.size,
            "binary": info.text.is_none(),
        }),
        (Some(id), None) => json!({"present": true, "blob": id, "size": null, "binary": null}),
        _ => json!({"present": false, "blob": null, "size": 0, "binary": false}),
    }
}

/// Returns Some(source_tree) when this open PR needs the conflict workspace
/// (conflict or an ambiguous common ancestor), None when it still auto-merges.
async fn workspace_needed_tree(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    name: &str,
    source_head: &str,
    target_head: &str,
    target_tree: &forge_core::Tree,
) -> Result<Option<forge_core::Tree>> {
    if source_head == target_head {
        return Ok(None);
    }
    let source_commit = read_commit(tx, owner, name, source_head).await?;
    let source_history = ancestry(tx, owner, name, source_head).await?;
    if source_history.contains_key(target_head) {
        return Ok(None);
    }
    let target_history = ancestry(tx, owner, name, target_head).await?;
    if target_history.contains_key(source_head) {
        return Ok(None);
    }
    let mut common: BTreeSet<&String> = source_history.keys().filter(|id| target_history.contains_key(*id)).collect();
    let common_parents: Vec<&String> = common.iter().flat_map(|id| source_history[*id].parents.iter()).collect();
    for parent in common_parents {
        common.remove(parent);
    }
    let source_tree = read_tree(tx, owner, name, &source_commit.tree).await?;
    if common.len() != 1 {
        return Ok(Some(source_tree));
    }
    let base_id = &source_history[*common.first().ok_or(INTERNAL)?].tree;
    let base_tree = read_tree(tx, owner, name, base_id).await?;
    if merge_trees(&base_tree, target_tree, &source_tree).is_err() {
        Ok(Some(source_tree))
    } else {
        Ok(None)
    }
}

async fn common_base(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    name: &str,
    heads: &[String],
) -> Result<Option<(String, forge_core::Tree)>> {
    let mut histories = Vec::with_capacity(heads.len());
    for head in heads {
        histories.push(ancestry(tx, owner, name, head).await?);
    }
    let Some(first) = histories.first() else { return Ok(None); };
    let mut common: BTreeSet<String> = first.keys().cloned().collect();
    for history in &histories[1..] {
        common.retain(|id| history.contains_key(id));
    }
    let parents: Vec<String> = common
        .iter()
        .filter_map(|id| histories[0].get(id))
        .flat_map(|commit| commit.parents.iter().cloned())
        .collect();
    for parent in parents {
        common.remove(&parent);
    }
    if common.len() != 1 {
        return Ok(None);
    }
    let base_id = common.into_iter().next().ok_or(INTERNAL)?;
    let base_commit = histories[0].get(&base_id).ok_or(INTERNAL)?;
    let tree = read_tree(tx, owner, name, &base_commit.tree).await?;
    Ok(Some((base_id, tree)))
}

async fn load_workspace_parts(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    name: &str,
    target: &str,
    branches: &[String],
) -> Result<WorkspaceParts> {
    if validate_branch(target).is_err() {
        return Err(BAD);
    }
    let mut extra_branches: Vec<String> = Vec::new();
    let mut seen_extra = BTreeSet::new();
    for raw in branches {
        if validate_branch(raw).is_err() || raw == target {
            return Err(BAD);
        }
        if seen_extra.insert(raw.clone()) {
            extra_branches.push(raw.clone());
        }
    }
    if branches.len() > MAX_BRANCHES || extra_branches.len() > MAX_BRANCHES {
        return Err(LIMIT);
    }
    let target_head = read_ref(tx, owner, name, target).await?.flatten().ok_or(MISSING)?;
    let target_commit = read_commit(tx, owner, name, &target_head).await?;
    let target_tree = read_tree(tx, owner, name, &target_commit.tree).await?;

    let open_prs: Vec<(i64, String, String, Option<String>)> = sqlx::query_as(
        "SELECT number,source,title,creator FROM pull_requests
         WHERE owner=$1 AND name=$2 AND target=$3 AND status='open' ORDER BY number LIMIT 100",
    )
    .bind(owner)
    .bind(name)
    .bind(target)
    .fetch_all(&mut **tx)
    .await?;
    let mut pr_info: BTreeMap<String, (i64, String, Option<String>)> = BTreeMap::new();
    for (number, source, title, creator) in &open_prs {
        pr_info.entry(source.clone()).or_insert((*number, title.clone(), creator.clone()));
    }

    let mut candidates: BTreeMap<String, Candidate> = BTreeMap::new();
    for (number, source, title, creator) in open_prs {
        if candidates.contains_key(&source) {
            continue;
        }
        let source_head = read_ref(tx, owner, name, &source).await?.flatten();
        let Some(source_head) = source_head else { continue; };
        let Some(source_tree) = workspace_needed_tree(tx, owner, name, &source_head, &target_head, &target_tree).await? else {
            continue;
        };
        candidates.insert(source.clone(), Candidate {
            ref_name: source,
            head: source_head,
            kind: "pr",
            pr: Some(number),
            title: Some(title),
            creator,
            tree: source_tree,
        });
    }
    for branch in extra_branches {
        if candidates.contains_key(&branch) {
            continue;
        }
        let branch_head = read_ref(tx, owner, name, &branch).await?.flatten().ok_or(MISSING)?;
        let commit = read_commit(tx, owner, name, &branch_head).await?;
        let tree = read_tree(tx, owner, name, &commit.tree).await?;
        let info = pr_info.get(&branch);
        candidates.insert(branch.clone(), Candidate {
            ref_name: branch,
            head: branch_head,
            kind: "branch",
            pr: info.map(|item| item.0),
            title: info.map(|item| item.1.clone()),
            creator: info.and_then(|item| item.2.clone()),
            tree,
        });
    }
    if candidates.len() > MAX_CANDIDATES {
        return Err(LIMIT);
    }
    let candidates: Vec<Candidate> = candidates.into_values().collect();
    let mut heads = vec![target_head.clone()];
    heads.extend(candidates.iter().map(|candidate| candidate.head.clone()));
    let base = common_base(tx, owner, name, &heads).await?;
    Ok(WorkspaceParts { target_head, target_tree, base, candidates })
}

fn differing_paths(target_tree: &forge_core::Tree, candidates: &[Candidate]) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    for candidate in candidates {
        for path in candidate.tree.keys().chain(target_tree.keys()) {
            if diff::is_root_changelog(path) {
                continue;
            }
            if candidate.tree.get(path) != target_tree.get(path) {
                paths.insert(path.clone());
            }
        }
    }
    paths
}

async fn union_for_path(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    name: &str,
    base_tree: Option<&forge_core::Tree>,
    target_tree: &forge_core::Tree,
    candidates: &[Candidate],
    path: &str,
) -> Result<std::result::Result<Option<Vec<u8>>, &'static str>> {
    let Some(base_tree) = base_tree else { return Ok(Err("no_common_base")); };
    let base_entry = base_tree.get(path);
    let mut cache = BTreeMap::new();
    let base_info = match base_entry {
        Some(id) => Some(cached_blob(tx, owner, name, id, &mut cache).await?),
        None => None,
    };
    if base_info.as_ref().is_some_and(|info| info.text.is_none()) {
        return Ok(Err("non_text"));
    }
    let target_entry = target_tree.get(path);
    let mut variant_entries: Vec<Option<String>> = Vec::new();
    if target_entry != base_entry {
        variant_entries.push(target_entry.cloned());
    }
    for candidate in candidates {
        let entry = candidate.tree.get(path);
        if entry != base_entry {
            let entry = entry.cloned();
            if !variant_entries.contains(&entry) {
                variant_entries.push(entry);
            }
        }
    }
    let mut variant_files: Vec<Option<TextFile>> = Vec::new();
    for entry in &variant_entries {
        match entry {
            Some(id) => {
                let info = cached_blob(tx, owner, name, id, &mut cache).await?;
                if info.text.is_none() {
                    return Ok(Err("non_text"));
                }
                variant_files.push(info.text.clone());
            }
            None => variant_files.push(None),
        }
    }
    let variant_refs: Vec<Option<&TextFile>> = variant_files.iter().map(|item| item.as_ref()).collect();
    Ok(diff::union_text(base_info.as_ref().and_then(|info| info.text.as_ref()), &variant_refs))
}

fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    let count = text.chars().count();
    if count <= max_chars {
        (text.to_owned(), false)
    } else {
        (text.chars().take(max_chars).collect(), true)
    }
}

async fn collect_changelog(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    name: &str,
    target_tree: &forge_core::Tree,
    candidates: &[Candidate],
) -> Result<ChangelogData> {
    let target_key = root_changelog_key(target_tree);
    let target_entry = target_key.as_ref().and_then(|key| target_tree.get(key).cloned());
    let mut target_text: Option<TextFile> = None;
    let mut errors: Vec<ChangelogError> = Vec::new();
    let mut changed = false;
    if let Some(id) = &target_entry {
        let info = load_blob(tx, owner, name, id).await?;
        match info.text {
            Some(text) => target_text = Some(text),
            None => errors.push(ChangelogError {
                candidate: String::new(),
                path: target_key.clone().unwrap_or_else(|| "CHANGELOG.md".into()),
                line: 0,
                text: String::new(),
                message: "CHANGELOG.md must be UTF-8 text under the preview limit".into(),
            }),
        }
    }
    let target_lines: Vec<String> = target_text.as_ref().map(|text| text.lines.clone()).unwrap_or_default();
    let mut entries: Vec<ChangelogEntryItem> = Vec::new();
    let mut seen_lines = BTreeSet::new();
    let mut account_cache: BTreeMap<String, bool> = BTreeMap::new();
    let mut first_candidate_key: Option<String> = None;

    for candidate in candidates {
        let key = root_changelog_key(&candidate.tree);
        let entry = key.as_ref().and_then(|key| candidate.tree.get(key).cloned());
        if key.is_some() && first_candidate_key.is_none() {
            first_candidate_key = key.clone();
        }
        if entry == target_entry {
            continue;
        }
        changed = true;
        let candidate_path = key.clone().unwrap_or_else(|| "CHANGELOG.md".into());
        let Some(id) = entry else { continue; };
        let info = load_blob(tx, owner, name, &id).await?;
        let Some(text) = info.text else {
            errors.push(ChangelogError {
                candidate: candidate.ref_name.clone(),
                path: candidate_path,
                line: 0,
                text: String::new(),
                message: "CHANGELOG.md must be UTF-8 text under the preview limit".into(),
            });
            continue;
        };
        let Some(added) = diff::added_lines(&target_lines, &text.lines) else {
            errors.push(ChangelogError {
                candidate: candidate.ref_name.clone(),
                path: candidate_path,
                line: 0,
                text: String::new(),
                message: "CHANGELOG.md diff exceeds bounds".into(),
            });
            continue;
        };
        for (line_number, raw_line) in added {
            let normalized = raw_line.trim_end_matches('\r');
            if !normalized.starts_with("- [") {
                continue;
            }
            let Some(parsed) = diff::parse_entry(normalized) else {
                errors.push(ChangelogError {
                    candidate: candidate.ref_name.clone(),
                    path: candidate_path.clone(),
                    line: line_number,
                    text: truncate_chars(normalized, 200).0,
                    message: "entry must match - [YYYY-MM-DD] @username: text".into(),
                });
                continue;
            };
            let known = if let Some(known) = account_cache.get(&parsed.username) {
                *known
            } else {
                let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts WHERE username=$1)")
                    .bind(&parsed.username)
                    .fetch_one(&mut **tx)
                    .await?;
                account_cache.insert(parsed.username.clone(), exists);
                exists
            };
            if !known {
                errors.push(ChangelogError {
                    candidate: candidate.ref_name.clone(),
                    path: candidate_path.clone(),
                    line: line_number,
                    text: truncate_chars(normalized, 200).0,
                    message: format!("unknown author @{}", parsed.username),
                });
                continue;
            }
            if target_lines.iter().any(|line| line.trim_end_matches('\r') == normalized)
                || !seen_lines.insert(normalized.to_owned())
            {
                continue;
            }
            entries.push(ChangelogEntryItem {
                line: normalized.to_owned(),
                date: parsed.date,
                username: parsed.username,
                text: parsed.text,
                candidate: candidate.ref_name.clone(),
                path: candidate_path.clone(),
                file_line: line_number,
                cancelled: parsed.cancelled,
                reason: parsed.reason,
            });
        }
    }
    let path = target_key
        .clone()
        .or(first_candidate_key)
        .unwrap_or_else(|| "CHANGELOG.md".into());
    Ok(ChangelogData { path, changed, target_text, target_present: target_key.is_some(), entries, errors })
}

async fn proposals_for(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    name: &str,
    target: &str,
) -> Result<Vec<Value>> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'path',path,'proposer',proposer,'rationale',rationale,
            'updated_at',updated_at,'content',content)
         FROM conflict_proposals WHERE owner=$1 AND name=$2 AND target=$3 ORDER BY path LIMIT 65",
    )
    .bind(owner)
    .bind(name)
    .bind(target)
    .fetch_all(&mut **tx)
    .await?;
    if rows.len() > MAX_PROPOSALS {
        return Err(LIMIT);
    }
    let mut budget = 1024 * 1024usize;
    let mut out = Vec::with_capacity(rows.len());
    for mut row in rows {
        let content = row.get("content").and_then(Value::as_str).unwrap_or_default().to_owned();
        let max_chars = PROPOSAL_PREVIEW_CHARS.min(budget);
        let (preview, truncated) = truncate_chars(&content, max_chars);
        budget = budget.saturating_sub(preview.chars().count());
        if let Some(object) = row.as_object_mut() {
            object.remove("content");
            object.insert("content_preview".into(), json!(preview));
            object.insert("content_truncated".into(), json!(truncated || preview.chars().count() < content.chars().count()));
        }
        out.push(row);
    }
    Ok(out)
}

async fn workspace_json(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    name: &str,
    target: &str,
    branches: &[String],
) -> Result<Value> {
    let parts = load_workspace_parts(tx, owner, name, target, branches).await?;
    let paths = differing_paths(&parts.target_tree, &parts.candidates);
    if paths.len() > MAX_PATHS {
        return Err(LIMIT);
    }
    let base_tree = parts.base.as_ref().map(|(_, tree)| tree);
    let mut diff_budget = DIFF_BUDGET;
    let mut paths_json = Vec::new();
    for path in &paths {
        let mut cache: BTreeMap<String, BlobInfo> = BTreeMap::new();
        let target_entry = parts.target_tree.get(path);
        let target_info = match target_entry {
            Some(id) => Some(cached_blob(tx, owner, name, id, &mut cache).await?),
            None => None,
        };
        let base_entry = base_tree.and_then(|tree| tree.get(path));
        let base_info = match base_entry {
            Some(id) => Some(cached_blob(tx, owner, name, id, &mut cache).await?),
            None => None,
        };
        let mut candidate_infos: Vec<Option<BlobInfo>> = Vec::with_capacity(parts.candidates.len());
        for candidate in &parts.candidates {
            let info = match candidate.tree.get(path) {
                Some(id) => Some(cached_blob(tx, owner, name, id, &mut cache).await?),
                None => None,
            };
            candidate_infos.push(info);
        }
        let empty_lines: Vec<String> = Vec::new();
        let mut candidates_json = Vec::new();
        let mut changed_by = Vec::new();
        for (index, candidate) in parts.candidates.iter().enumerate() {
            let candidate_entry = candidate.tree.get(path);
            let candidate_info = &candidate_infos[index];
            let status = if candidate_entry == target_entry {
                "same"
            } else {
                changed_by.push(candidate.ref_name.clone());
                if candidate_entry.is_none() {
                    "deleted"
                } else if target_entry.is_none() {
                    "added"
                } else {
                    "modified"
                }
            };
            let binary = target_entry.is_some_and(|_| target_info.as_ref().is_some_and(|info| info.text.is_none()))
                || candidate_entry.is_some_and(|_| candidate_info.as_ref().is_some_and(|info| info.text.is_none()));
            let mut diff_ops: Vec<diff::DiffOp> = Vec::new();
            let mut diff_truncated = false;
            if status != "same" && binary {
                // Metadata only.
            } else if status != "same" {
                let old_lines = target_info.as_ref().and_then(|info| info.text.as_ref()).map(|text| &text.lines).unwrap_or(&empty_lines);
                let new_lines = candidate_info.as_ref().and_then(|info| info.text.as_ref()).map(|text| &text.lines).unwrap_or(&empty_lines);
                let (ops, truncated) = diff::display_diff(old_lines, new_lines, DIFF_OPS_PER_PAIR);
                let cost: usize = ops.iter().map(|op| op.text.len() + 48).sum();
                if cost > diff_budget {
                    diff_truncated = true;
                } else {
                    diff_budget -= cost;
                    diff_ops = ops;
                    diff_truncated = truncated;
                }
            }
            let meta = meta_json(candidate_entry, candidate_info.as_ref());
            candidates_json.push(json!({
                "ref": candidate.ref_name,
                "pr": candidate.pr,
                "title": candidate.title,
                "creator": candidate.creator,
                "status": status,
                "present": meta["present"],
                "blob": meta["blob"],
                "size": meta["size"],
                "binary": binary,
                "diff": diff_ops,
                "diff_truncated": diff_truncated,
            }));
        }
        let union_result = union_for_path(tx, owner, name, base_tree, &parts.target_tree, &parts.candidates, path).await?;
        let union_json = match union_result {
            Ok(bytes) => match bytes {
                Some(bytes) => {
                    let (preview, preview_truncated) = truncate_chars(&String::from_utf8_lossy(&bytes), PROPOSAL_PREVIEW_CHARS);
                    json!({"available": true, "reason": null, "present": true, "size": bytes.len(),
                        "preview": preview, "preview_truncated": preview_truncated})
                }
                None => json!({"available": true, "reason": null, "present": false, "size": 0,
                    "preview": "", "preview_truncated": false}),
            },
            Err(reason) => json!({"available": false, "reason": reason}),
        };
        paths_json.push(json!({
            "path": path,
            "changed_by": changed_by,
            "target": meta_json(target_entry, target_info.as_ref()),
            "base": if base_tree.is_some() { meta_json(base_entry, base_info.as_ref()) } else { Value::Null },
            "candidates": candidates_json,
            "union": union_json,
        }));
    }
    let mut candidate_meta = Vec::new();
    for candidate in &parts.candidates {
        let changed: Vec<String> = paths
            .iter()
            .filter(|path| candidate.tree.get(*path) != parts.target_tree.get(*path))
            .cloned()
            .collect();
        candidate_meta.push(json!({
            "ref": candidate.ref_name,
            "head": candidate.head,
            "kind": candidate.kind,
            "pr": candidate.pr,
            "title": candidate.title,
            "creator": candidate.creator,
            "changed_paths": changed,
        }));
    }
    let changelog = collect_changelog(tx, owner, name, &parts.target_tree, &parts.candidates).await?;
    let proposals = proposals_for(tx, owner, name, target).await?;
    Ok(json!({
        "repo": format!("{owner}/{name}"),
        "target": target,
        "target_head": parts.target_head,
        "common_base": parts.base.as_ref().map(|(id, _)| id),
        "candidates": candidate_meta,
        "paths": paths_json,
        "changelog": {
            "path": changelog.path,
            "changed": changelog.changed,
            "target_present": changelog.target_present,
            "entries": changelog.entries,
            "errors": changelog.errors,
            "suggested_cancelled": false,
        },
        "proposals": proposals,
        "decisions_required": paths_json.len(),
        "limits": {"max_candidates": MAX_CANDIDATES, "max_paths": MAX_PATHS, "diff_budget": DIFF_BUDGET},
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkspaceQuery {
    target: String,
    #[serde(default)]
    branch: Vec<String>,
}

pub(super) async fn get_workspace(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<WorkspaceQuery>,
) -> Result<impl IntoResponse> {
    repo_collaborators::content_actor(&app.db, &headers, &owner, &name, false).await?;
    validate_branch(&query.target).map_err(|_| BAD)?;
    for branch in &query.branch {
        if validate_branch(branch).is_err() || branch == &query.target {
            return Err(BAD);
        }
    }
    let _job = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY").execute(&mut *tx).await?;
    repo_collaborators::locked_content_actor(&mut tx, &headers, &owner, &name, false).await?;
    let value = workspace_json(&mut tx, &owner, &name, &query.target, &query.branch).await?;
    tx.commit().await?;
    Ok(([("cache-control", "no-store")], Json(value)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewProposal {
    target: String,
    path: String,
    content: String,
    #[serde(default)]
    rationale: String,
}

pub(super) async fn submit_proposal(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<NewProposal>,
) -> Result<impl IntoResponse> {
    repo_collaborators::content_actor(&app.db, &headers, &owner, &name, true).await?;
    validate_branch(&body.target).map_err(|_| BAD)?;
    validate_path(&body.path).map_err(|_| BAD)?;
    if diff::is_root_changelog(&body.path) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "changelog_path", "CHANGELOG.md is resolved with entry decisions, not AI proposals"));
    }
    if body.content.len() > diff::MAX_TEXT || body.content.contains('\0') {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, "proposal_too_large", "proposal content exceeds the text limit"));
    }
    if Object::Blob(body.content.as_bytes().to_vec()).record().is_err() {
        return Err(BAD);
    }
    let rationale = body.rationale.trim().to_owned();
    if rationale.len() > 2000 || rationale.contains('\0') {
        return Err(BAD);
    }
    let _job = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = lock_repo(&app, &owner, &name).await?;
    let actor = repo_collaborators::locked_content_actor(&mut tx, &headers, &owner, &name, true).await?;
    if read_ref(&mut tx, &owner, &name, &body.target).await?.is_none() {
        return Err(MISSING);
    }
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT id FROM conflict_proposals WHERE owner=$1 AND name=$2 AND target=$3 AND path=$4",
    )
    .bind(&owner)
    .bind(&name)
    .bind(&body.target)
    .bind(&body.path)
    .fetch_optional(&mut *tx)
    .await?;
    if existing.is_none() {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM conflict_proposals WHERE owner=$1 AND name=$2 AND target=$3",
        )
        .bind(&owner)
        .bind(&name)
        .bind(&body.target)
        .fetch_one(&mut *tx)
        .await?;
        if count as usize >= MAX_PROPOSALS {
            return Err(LIMIT);
        }
    }
    let id = existing.unwrap_or_else(|| secret().chars().take(32).collect());
    let row: Value = sqlx::query_scalar(
        "INSERT INTO conflict_proposals(id,owner,name,target,path,proposer,content,rationale)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8)
         ON CONFLICT(owner,name,target,path) DO UPDATE SET
            proposer=EXCLUDED.proposer, content=EXCLUDED.content, rationale=EXCLUDED.rationale,
            updated_at=statement_timestamp()
         RETURNING jsonb_build_object('id',id,'path',path,'target',target,'proposer',proposer,
            'rationale',rationale,'created_at',created_at,'updated_at',updated_at)",
    )
    .bind(&id)
    .bind(&owner)
    .bind(&name)
    .bind(&body.target)
    .bind(&body.path)
    .bind(&actor)
    .bind(&body.content)
    .bind(&rationale)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(([("cache-control", "no-store")], Json(row)))
}

pub(super) async fn show_proposal(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name, proposal_id)): Path<(String, String, String)>,
) -> Result<impl IntoResponse> {
    repo_collaborators::content_actor(&app.db, &headers, &owner, &name, false).await?;
    if proposal_id.len() != 32 || !proposal_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(MISSING);
    }
    let row: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'path',path,'target',target,'proposer',proposer,
            'rationale',rationale,'updated_at',updated_at,'content',content)
         FROM conflict_proposals WHERE id=$1 AND owner=$2 AND name=$3",
    )
    .bind(&proposal_id)
    .bind(&owner)
    .bind(&name)
    .fetch_optional(&app.db)
    .await?;
    let row = row.ok_or(MISSING)?;
    Ok(([("cache-control", "no-store")], Json(row)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolveCandidate {
    r#ref: String,
    head: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    path: String,
    choice: String,
    #[serde(default)]
    candidate: Option<String>,
    #[serde(default)]
    proposal_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangelogDecision {
    entry: String,
    cancelled: bool,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResolveRequest {
    target: String,
    target_head: String,
    #[serde(default)]
    branches: Vec<String>,
    candidates: Vec<ResolveCandidate>,
    decisions: Vec<Decision>,
    #[serde(default)]
    changelog: Vec<ChangelogDecision>,
}

fn diagnostic(code: &'static str, message: &'static str, key: &'static str, items: Value) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": {"code": code, "message": message}, key: items}))).into_response()
}

pub(super) async fn resolve(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<ResolveRequest>,
) -> Result<Response> {
    let actor = require_owner_session(&app.db, &headers, &owner).await?;
    validate_branch(&body.target).map_err(|_| BAD)?;
    if !valid_id(&body.target_head) {
        return Err(BAD);
    }
    let _job = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = lock_repo(&app, &owner, &name).await?;
    let locked_actor = require_owner_session(&mut *tx, &headers, &owner).await?;
    if locked_actor != actor {
        return Err(MISSING);
    }
    let parts = load_workspace_parts(&mut tx, &owner, &name, &body.target, &body.branches).await?;
    if parts.target_head != body.target_head || parts.candidates.is_empty() {
        return Err(STALE);
    }
    if parts.candidates.len() != body.candidates.len() {
        return Err(STALE);
    }
    let mut reviewed: BTreeMap<String, String> = BTreeMap::new();
    for candidate in &body.candidates {
        if validate_branch(&candidate.r#ref).is_err() || !valid_id(&candidate.head) {
            return Err(BAD);
        }
        if reviewed.insert(candidate.r#ref.clone(), candidate.head.clone()).is_some() {
            return Err(BAD);
        }
    }
    for candidate in &parts.candidates {
        if reviewed.get(&candidate.ref_name) != Some(&candidate.head) {
            return Err(STALE);
        }
    }
    if reviewed.len() != parts.candidates.len() {
        return Err(STALE);
    }

    let paths = differing_paths(&parts.target_tree, &parts.candidates);
    if paths.len() > MAX_PATHS {
        return Err(LIMIT);
    }
    let mut decisions: BTreeMap<String, Decision> = BTreeMap::new();
    for decision in body.decisions {
        if validate_path(&decision.path).is_err() || diff::is_root_changelog(&decision.path) {
            return Err(BAD);
        }
        if decisions.insert(decision.path.clone(), decision).is_some() {
            return Err(BAD);
        }
    }
    if decisions
        .keys()
        .any(|path| !paths.contains(path))
    {
        return Err(ApiError(StatusCode::BAD_REQUEST, "unknown_decision", "decision does not match a differing path"));
    }
    if paths.iter().any(|path| !decisions.contains_key(path)) {
        return Err(INCOMPLETE);
    }

    let base_tree = parts.base.as_ref().map(|(_, tree)| tree);
    let mut new_tree = parts.target_tree.clone();
    let mut new_records: BTreeMap<String, ObjectRecord> = BTreeMap::new();
    for (path, decision) in &decisions {
        let result_entry: Option<String> = match decision.choice.as_str() {
            "target" => parts.target_tree.get(path).cloned(),
            "candidate" => {
                let reference = decision.candidate.as_deref().ok_or(BAD)?;
                let candidate = parts.candidates.iter().find(|candidate| candidate.ref_name == reference).ok_or(BAD)?;
                candidate.tree.get(path).cloned()
            }
            "union" => {
                if decision.candidate.is_some() || decision.proposal_id.is_some() {
                    return Err(BAD);
                }
                match union_for_path(&mut tx, &owner, &name, base_tree, &parts.target_tree, &parts.candidates, path).await? {
                    Ok(Some(bytes)) => {
                        let record = Object::Blob(bytes).record().map_err(|_| BAD)?;
                        let id = record.id.clone();
                        new_records.insert(id.clone(), record);
                        Some(id)
                    }
                    Ok(None) => None,
                    Err(reason) => {
                        return Ok(diagnostic("union_unavailable", "keep-all union is not available for this path", "reason", json!(reason)));
                    }
                }
            }
            "proposal" => {
                let proposal_id = decision.proposal_id.as_deref().ok_or(BAD)?;
                let content: Option<String> = sqlx::query_scalar(
                    "SELECT content FROM conflict_proposals WHERE id=$1 AND owner=$2 AND name=$3 AND target=$4 AND path=$5",
                )
                .bind(proposal_id)
                .bind(&owner)
                .bind(&name)
                .bind(&body.target)
                .bind(path)
                .fetch_optional(&mut *tx)
                .await?;
                let content = content.ok_or(ApiError(StatusCode::BAD_REQUEST, "unknown_proposal", "proposal not found for this path"))?;
                let record = Object::Blob(content.into_bytes()).record().map_err(|_| BAD)?;
                let id = record.id.clone();
                new_records.insert(id.clone(), record);
                Some(id)
            }
            _ => return Err(BAD),
        };
        match result_entry {
            Some(id) => { new_tree.insert(path.clone(), id); }
            None => { new_tree.remove(path); }
        }
    }

    let changelog = collect_changelog(&mut tx, &owner, &name, &parts.target_tree, &parts.candidates).await?;
    if changelog.changed {
        if !changelog.errors.is_empty() {
            return Ok(diagnostic(
                "changelog_attribution",
                "CHANGELOG.md entries must be - [YYYY-MM-DD] @username: text with an existing account",
                "errors",
                json!(changelog.errors),
            ));
        }
        let mut cancel_decisions: BTreeMap<String, ChangelogDecision> = BTreeMap::new();
        for decision in body.changelog {
            let entry = decision.entry.trim_end_matches('\r').to_owned();
            if cancel_decisions.insert(entry, decision).is_some() {
                return Err(ApiError(StatusCode::BAD_REQUEST, "invalid_changelog_decision", "duplicate changelog entry decision"));
            }
        }
        let entry_lines: BTreeSet<String> = changelog.entries.iter().map(|entry| entry.line.clone()).collect();
        if let Some(extra) = cancel_decisions.keys().find(|line| !entry_lines.contains(*line)) {
            return Ok(diagnostic("invalid_changelog_decision", "changelog decision does not match an added entry", "entries", json!([extra])));
        }
        let missing: Vec<&String> = entry_lines.iter().filter(|line| !cancel_decisions.contains_key(*line)).collect();
        if !missing.is_empty() {
            return Ok(diagnostic("invalid_changelog_decision", "every added changelog entry needs a confirmed status", "missing", json!(missing)));
        }
        let mut final_lines = changelog.target_text.as_ref().map(|text| text.lines.clone()).unwrap_or_default();
        let target_trailing = changelog.target_text.as_ref().map(|text| text.trailing_newline).unwrap_or(false);
        let mut bad_cancel: Vec<Value> = Vec::new();
        for entry in &changelog.entries {
            let decision = cancel_decisions.get(&entry.line).ok_or(BAD)?;
            if decision.cancelled {
                if entry.cancelled {
                    bad_cancel.push(json!({"entry": entry.line, "error": "entry is already marked DIBATALKAN"}));
                    continue;
                }
                let reason = decision.reason.as_deref().unwrap_or("").trim();
                if reason.is_empty() || reason.chars().count() > 500 || reason.chars().any(|c| c.is_control()) {
                    bad_cancel.push(json!({"entry": entry.line, "error": "cancelled entries need a non-empty reason of at most 500 characters"}));
                    continue;
                }
                final_lines.push(format!("{} — DIBATALKAN: {reason}", entry.line));
            } else {
                final_lines.push(entry.line.clone());
            }
        }
        if !bad_cancel.is_empty() {
            return Ok(diagnostic("invalid_changelog_decision", "cancelled entries need a reason", "errors", json!(bad_cancel)));
        }
        for key in new_tree.keys().filter(|path| diff::is_root_changelog(path)).cloned().collect::<Vec<_>>() {
            new_tree.remove(&key);
        }
        if changelog.target_present || !changelog.entries.is_empty() {
            let trailing = if changelog.entries.is_empty() { target_trailing } else { true };
            let final_text = TextFile::from_lines(final_lines, trailing);
            let bytes = final_text.to_bytes();
            let record = Object::Blob(bytes).record().map_err(|_| BAD)?;
            let id = record.id.clone();
            new_records.insert(id.clone(), record);
            new_tree.insert(changelog.path.clone(), id);
        }
    } else if !body.changelog.is_empty() {
        return Ok(diagnostic("invalid_changelog_decision", "no added changelog entries to decide", "entries", json!([])));
    }
    if decisions.is_empty() && !changelog.changed {
        return Err(ApiError(StatusCode::BAD_REQUEST, "nothing_to_resolve", "there are no differing paths or changelog entries to resolve"));
    }

    let tree_record = Object::Tree(new_tree.clone()).record().map_err(|_| BAD)?;
    let tree_id = tree_record.id.clone();
    new_records.insert(tree_id.clone(), tree_record);

    let host_id: String = sqlx::query_scalar("SELECT id FROM accounts WHERE username=$1")
        .bind(&actor)
        .fetch_one(&mut *tx)
        .await?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| INTERNAL)?
        .as_nanos()
        .try_into()
        .map_err(|_| INTERNAL)?;
    let changed_count = decisions.len() + usize::from(changelog.changed);
    let commit = Object::Commit(Commit {
        tree: tree_id.clone(),
        parents: vec![parts.target_head.clone()],
        author_id: host_id,
        username: actor.clone(),
        display_name: actor.clone(),
        timestamp,
        message: format!("Host resolution on {}: {} path(s) decided", body.target, changed_count),
    })
    .record()
    .map_err(|_| INTERNAL)?;
    let commit_id = commit.id.clone();
    new_records.insert(commit_id.clone(), commit);

    for record in new_records.values() {
        save_object(&mut tx, &owner, &name, record).await?;
    }
    let mut incoming: BTreeMap<String, &ObjectRecord> = BTreeMap::new();
    for (id, record) in &new_records {
        if record.kind == "blob" {
            incoming.insert(id.clone(), record);
        }
    }
    let mut looked_up = BTreeSet::new();
    let mut sizes = BTreeMap::new();
    snapshot_budget(&mut tx, &owner, &name, &new_tree, &incoming, &mut looked_up, &mut sizes, INTERNAL).await?;

    let rule_present = branch_protection::rule(&mut tx, &owner, &name, &body.target).await?.is_some();
    let updated = sqlx::query("UPDATE refs SET head=$4 WHERE owner=$1 AND name=$2 AND branch=$3 AND head=$5")
        .bind(&owner)
        .bind(&name)
        .bind(&body.target)
        .bind(&commit_id)
        .bind(&parts.target_head)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if updated != 1 {
        return Err(STALE);
    }
    let candidate_refs: Vec<String> = parts.candidates.iter().map(|candidate| candidate.ref_name.clone()).collect();
    let superseded: Vec<i64> = sqlx::query_scalar(
        "UPDATE pull_requests SET status='superseded'
         WHERE owner=$1 AND name=$2 AND target=$3 AND status='open' AND source = ANY($4)
         RETURNING number",
    )
    .bind(&owner)
    .bind(&name)
    .bind(&body.target)
    .bind(&candidate_refs)
    .fetch_all(&mut *tx)
    .await?;
    let audit_id: String = secret().chars().take(32).collect();
    let candidates_json: Vec<Value> = parts
        .candidates
        .iter()
        .map(|candidate| json!({"ref": candidate.ref_name, "head": candidate.head, "kind": candidate.kind, "pr": candidate.pr}))
        .collect();
    sqlx::query(
        "INSERT INTO conflict_resolutions(id,owner,name,target,old_head,new_head,candidates,superseded_prs,rule_present,actor)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
    )
    .bind(&audit_id)
    .bind(&owner)
    .bind(&name)
    .bind(&body.target)
    .bind(&parts.target_head)
    .bind(&commit_id)
    .bind(sqlx::types::Json(json!(candidates_json)))
    .bind(sqlx::types::Json(json!(superseded)))
    .bind(rule_present)
    .bind(&actor)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM conflict_proposals WHERE owner=$1 AND name=$2 AND target=$3")
        .bind(&owner)
        .bind(&name)
        .bind(&body.target)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    eprintln!("{}", json!({
        "event": "conflict_resolved",
        "actor": actor,
        "repo": format!("{owner}/{name}"),
        "target": body.target,
        "old_head": parts.target_head,
        "new_head": commit_id,
        "audit_id": audit_id,
        "superseded_prs": superseded,
        "rule_present": rule_present,
    }));
    Ok(([("cache-control", "no-store")], Json(json!({
        "resolved": true,
        "audit_id": audit_id,
        "repo": format!("{owner}/{name}"),
        "target": body.target,
        "head": commit_id,
        "tree": tree_id,
        "superseded_prs": superseded,
        "decisions": decisions.len(),
        "changelog": {"changed": changelog.changed, "entries": changelog.entries.len()},
        "rule_present": rule_present,
    }))).into_response())
}
