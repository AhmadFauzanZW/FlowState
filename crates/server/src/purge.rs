use super::*;
use forge_core::{matches_purge_path, rewrite_history, validate_path};
use std::collections::BTreeMap;

const MAX_PURGE_OBJECTS: i64 = 50_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PurgeRequest {
    path: String,
    confirm_repo: String,
    confirm_path: String,
    password: String,
}

fn normalize_target(raw: &str) -> Result<(String, bool)> {
    if raw.chars().any(char::is_control) {
        return Err(BAD);
    }
    let normalized = raw.replace('\\', "/");
    let mut s = normalized.as_str();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    if s.is_empty() || s.starts_with('/') || s == "." {
        return Err(BAD);
    }
    let dir_only = s.ends_with('/');
    let trimmed = s.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "." || validate_path(trimmed).is_err() {
        return Err(BAD);
    }
    Ok((trimmed.to_owned(), dir_only))
}

async fn require_owner_grant<'e>(
    db: impl sqlx::PgExecutor<'e>,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<String> {
    let Grant { username, pat } = grant_from(db, headers).await.map_err(|error| {
        if error.0 == StatusCode::UNAUTHORIZED {
            MISSING
        } else {
            error
        }
    })?;
    if username != owner {
        return Err(MISSING);
    }
    if let Some(pat) = pat {
        if !pat.allows_scope(true) || !pat.repositories.contains(&format!("{owner}/{name}")) {
            return Err(MISSING);
        }
    }
    Ok(username)
}

pub(super) async fn verify_account_password(app: &App, username: &str, password: String) -> Result<()> {
    let permit = app.password_jobs.clone().try_acquire_owned().map_err(|_| busy())?;
    let hash: Option<String> = sqlx::query_scalar("SELECT password_hash FROM accounts WHERE username=$1")
        .bind(username)
        .fetch_optional(&app.db)
        .await?;
    let valid = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match hash {
            Some(hash) => PasswordHash::new(&hash)
                .is_ok_and(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok()),
            None => false,
        }
    })
    .await
    .map_err(|_| INTERNAL)?;
    if !valid {
        return Err(DENIED);
    }
    Ok(())
}

pub(super) async fn purge_path(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<PurgeRequest>,
) -> Result<impl IntoResponse> {
    let repo = format!("{owner}/{name}");
    if body.confirm_repo != repo || body.confirm_path != body.path {
        return Err(BAD);
    }
    let (target, dir_only) = normalize_target(&body.path)?;
    if body.password.is_empty() || body.password.len() > 256 {
        return Err(DENIED);
    }

    let actor = require_owner_grant(&app.db, &headers, &owner, &name).await?;
    let _sync = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    verify_account_password(&app, &actor, body.password).await?;

    let mut tx = lock_repo(&app, &owner, &name).await?;
    let locked_actor = require_owner_grant(&mut *tx, &headers, &owner, &name).await?;
    if locked_actor != actor {
        return Err(MISSING);
    }

    let ref_rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT branch,head FROM refs WHERE owner=$1 AND name=$2 ORDER BY branch")
            .bind(&owner)
            .bind(&name)
            .fetch_all(&mut *tx)
            .await?;
    if ref_rows.is_empty() {
        return Err(MISSING);
    }
    let refs: BTreeMap<String, Option<String>> = ref_rows.into_iter().collect();

    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM (SELECT 1 FROM objects WHERE owner=$1 AND name=$2 LIMIT $3) bounded",
    )
    .bind(&owner)
    .bind(&name)
    .bind(MAX_PURGE_OBJECTS + 1)
    .fetch_one(&mut *tx)
    .await?;
    if count > MAX_PURGE_OBJECTS {
        return Err(TOO_LARGE);
    }

    let rows: Vec<(String, Value)> =
        sqlx::query_as("SELECT id,payload FROM objects WHERE owner=$1 AND name=$2")
            .bind(&owner)
            .bind(&name)
            .fetch_all(&mut *tx)
            .await?;
    let mut objects = BTreeMap::new();
    for (id, value) in rows {
        let record: ObjectRecord = serde_json::from_value(value).map_err(|_| INTERNAL)?;
        if record.id != id {
            return Err(INTERNAL);
        }
        objects.insert(id, record.decode().map_err(|_| INTERNAL)?);
    }

    let report = rewrite_history(&refs, &objects, &target, dir_only).map_err(|_| INTERNAL)?;

    for record in report.new_objects.values() {
        save_object(&mut tx, &owner, &name, record).await?;
    }
    for (branch, new_head) in &report.new_heads {
        if refs.get(branch) != Some(new_head) {
            sqlx::query("UPDATE refs SET head=$4 WHERE owner=$1 AND name=$2 AND branch=$3")
                .bind(&owner)
                .bind(&name)
                .bind(branch)
                .bind(new_head)
                .execute(&mut *tx)
                .await?;
        }
    }

    let keep_ids: Vec<String> = report.reachable_ids.iter().cloned().collect();
    let deleted_objects = sqlx::query(
        "DELETE FROM objects WHERE owner=$1 AND name=$2 AND NOT (id = ANY($3))",
    )
    .bind(&owner)
    .bind(&name)
    .bind(&keep_ids)
    .execute(&mut *tx)
    .await?
    .rows_affected();

    let pr_rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT number,merged_head FROM pull_requests WHERE owner=$1 AND name=$2 AND merged_head IS NOT NULL",
    )
    .bind(&owner)
    .bind(&name)
    .fetch_all(&mut *tx)
    .await?;
    for (number, old_head) in pr_rows {
        if !report.reachable_ids.contains(&old_head) {
            let remapped = report.commit_map.get(&old_head).cloned();
            sqlx::query(
                "UPDATE pull_requests SET merged_head=$4 WHERE owner=$1 AND name=$2 AND number=$3",
            )
            .bind(&owner)
            .bind(&name)
            .bind(number)
            .bind(remapped)
            .execute(&mut *tx)
            .await?;
        }
    }

    let invalidated_approvals = sqlx::query(
        "DELETE FROM pr_approvals WHERE owner=$1 AND name=$2
         AND (NOT (source_head = ANY($3)) OR (target_head IS NOT NULL AND NOT (target_head = ANY($3))))",
    )
    .bind(&owner)
    .bind(&name)
    .bind(&keep_ids)
    .execute(&mut *tx)
    .await?
    .rows_affected();

    // Verify no reachable kept tree still contains the purged path.
    for id in &keep_ids {
        if let Some(Object::Tree(tree)) = objects.get(id) {
            if tree.keys().any(|k| matches_purge_path(k, &target, dir_only)) {
                return Err(INTERNAL);
            }
        }
    }

    tx.commit().await?;

    // Structured audit event without secrets, passwords, or file contents.
    eprintln!(
        "{}",
        json!({
            "event": "repo_path_purged",
            "actor": actor,
            "repo": repo,
            "path": body.path,
            "removed_entries": report.removed_entries,
            "rewritten_refs": report.rewritten_refs,
            "deleted_objects": deleted_objects,
            "invalidated_approvals": invalidated_approvals,
        })
    );

    Ok(Json(json!({
        "repository": repo,
        "path": body.path,
        "removed_entries": report.removed_entries,
        "rewritten_refs": report.rewritten_refs,
        "deleted_objects": deleted_objects,
        "invalidated_approvals": invalidated_approvals,
        "refs": report.new_heads,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_core::Commit;

    fn make_commit(tree_id: &str, parents: Vec<String>, message: &str) -> ObjectRecord {
        Object::Commit(Commit {
            tree: tree_id.into(),
            parents,
            author_id: "1".repeat(32),
            username: "owner".into(),
            display_name: "owner".into(),
            timestamp: 1,
            message: message.into(),
        })
        .record()
        .unwrap()
    }

    #[test]
    fn rewrite_history_strips_file_and_dir_and_drops_unreachable_secret_blob() {
        let secret_blob = Object::Blob(b"TOP_SECRET=123".to_vec()).record().unwrap();
        let keep_blob = Object::Blob(b"hello".to_vec()).record().unwrap();
        let t1 = Object::Tree(BTreeMap::from([
            (".env".into(), secret_blob.id.clone()),
            ("README.md".into(), keep_blob.id.clone()),
        ]))
        .record()
        .unwrap();
        let c1 = make_commit(&t1.id, vec![], "init");
        let t2 = Object::Tree(BTreeMap::from([
            ("README.md".into(), keep_blob.id.clone()),
            ("secrets/key.txt".into(), secret_blob.id.clone()),
        ]))
        .record()
        .unwrap();
        let c2 = make_commit(&t2.id, vec![c1.id.clone()], "add key");

        let mut objects = BTreeMap::new();
        for rec in [&secret_blob, &keep_blob, &t1, &c1, &t2, &c2] {
            objects.insert(rec.id.clone(), rec.decode().unwrap());
        }
        let refs = BTreeMap::from([("main".into(), Some(c2.id.clone()))]);

        let first = rewrite_history(&refs, &objects, ".env", false).unwrap();
        assert_eq!(first.removed_entries, 1);
        assert_eq!(first.rewritten_refs, 1);
        // Secret blob is still referenced by secrets/key.txt in c2.
        assert!(first.reachable_ids.contains(&secret_blob.id));
        assert!(!first.reachable_ids.contains(&c1.id));
        assert!(!first.reachable_ids.contains(&c2.id));

        for rec in first.new_objects.values() {
            objects.insert(rec.id.clone(), rec.decode().unwrap());
        }
        let second = rewrite_history(&first.new_heads, &objects, "secrets", true).unwrap();
        assert_eq!(second.removed_entries, 1);
        // Once both .env and secrets/ are stripped, the secret blob is unreachable and purged.
        assert!(!second.reachable_ids.contains(&secret_blob.id));
        assert!(second.reachable_ids.contains(&keep_blob.id));
    }

    #[test]
    fn normalize_target_rejects_absolute_and_traversal_paths() {
        assert!(normalize_target("/.env").is_err());
        assert!(normalize_target("../.env").is_err());
        assert!(normalize_target(".").is_err());
        assert!(normalize_target(".forge/state.json").is_err());
        assert_eq!(normalize_target("./secrets/").unwrap(), ("secrets".into(), true));
        assert_eq!(normalize_target(".env").unwrap(), (".env".into(), false));
    }
}
