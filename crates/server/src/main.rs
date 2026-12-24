use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    extract::rejection::QueryRejection,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forge_core::{Object, ObjectRecord, Commit, validate_branch, validate_path, valid_id, merge_trees,
    charge_bytes, MAX_TRANSFER, MAX_SNAPSHOT, MAX_SYNC_OBJECTS};
use rand_core::{OsRng, RngCore};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction, postgres::PgPoolOptions};
use std::{collections::{BTreeMap, BTreeSet}, net::SocketAddr, sync::Arc};
use tokio::sync::Semaphore;
use subtle::ConstantTimeEq;

mod account_invites;
mod branch_protection;
mod purge;
mod releases;
mod conflicts;
mod conflicts_diff;
mod repo_collaborators;
mod telegram;
#[cfg(test)]
mod invite_tests;
#[cfg(test)]
mod setup_tests;
#[cfg(test)]
mod object_tests;

#[derive(Clone)]
struct App {
    db: PgPool,
    password_jobs: Arc<Semaphore>,
    sync_jobs: Arc<Semaphore>,
    release_downloads: Arc<Semaphore>,
    releases_dir: Option<std::path::PathBuf>,
    bootstrap_hash: Option<[u8; 32]>,
    telegram: Option<Arc<telegram::TelegramConfig>>,
}

#[derive(Clone, Copy, Debug)]
struct ApiError(StatusCode, &'static str, &'static str);
type Result<T> = std::result::Result<T, ApiError>;
const BAD: ApiError = ApiError(StatusCode::BAD_REQUEST, "invalid_request", "invalid input");
const DENIED: ApiError = ApiError(StatusCode::UNAUTHORIZED, "unauthorized", "valid credentials required");
const MISSING: ApiError = ApiError(StatusCode::NOT_FOUND, "not_found", "resource not found");
const CONFLICT: ApiError = ApiError(StatusCode::CONFLICT, "conflict", "resource already exists or changed");
const INTERNAL: ApiError = ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", "operation failed");

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":{"code":self.1,"message":self.2}}))).into_response()
    }
}
impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        if error.as_database_error().is_some_and(|err| err.is_unique_violation()) {
            CONFLICT
        } else {
            INTERNAL
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credentials { username: String, password: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewRepo { name: String }

fn slug(value: &str) -> bool {
    !value.is_empty() && value.len() <= 63 &&
    value.as_bytes()[0].is_ascii_alphanumeric() &&
    value.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn secret() -> String {
    let mut value = [0; 32];
    OsRng.fill_bytes(&mut value);
    hex::encode(value)
}
const SESSION_PREFIX: &str = "flowstate_session_v1_";
const PAT_PREFIX: &str = "flowstate_pat_v1_";
const READ_SCOPE: &str = "repo:read";
const WRITE_SCOPE: &str = "repo:write";

struct Grant {
    username: String,
    pat: Option<PatRestrictions>,
}
struct PatRestrictions {
    scopes: Vec<String>,
    repositories: Vec<String>,
}
impl PatRestrictions {
    fn allows_scope(&self, write: bool) -> bool {
        self.scopes.iter().any(|scope| scope == WRITE_SCOPE || (!write && scope == READ_SCOPE))
    }
}
fn token_hash(headers: &HeaderMap) -> Result<(bool, Vec<u8>)> {
    let token = headers.get("authorization").and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer ")).ok_or(DENIED)?;
    let (is_pat, suffix) = if let Some(suffix) = token.strip_prefix(PAT_PREFIX) {
        (true, suffix)
    } else {
        (false, token.strip_prefix(SESSION_PREFIX).ok_or(DENIED)?)
    };
    if suffix.len() != 64 || !suffix.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(DENIED);
    }
    Ok((is_pat, Sha256::digest(token.as_bytes()).to_vec()))
}
async fn grant(app: &App, headers: &HeaderMap) -> Result<Grant> {
    grant_from(&app.db, headers).await
}
async fn grant_from<'e>(db: impl sqlx::PgExecutor<'e>, headers: &HeaderMap) -> Result<Grant> {
    let (is_pat, hash) = token_hash(headers)?;
    if is_pat {
        let (username, scopes, repositories) = sqlx::query_as::<_, (String, Vec<String>, Vec<String>)>(
            "SELECT username,scopes,repositories FROM personal_tokens WHERE hash=$1 AND expires_at > statement_timestamp()"
        ).bind(hash).fetch_optional(db).await?.ok_or(DENIED)?;
        Ok(Grant { username, pat: Some(PatRestrictions { scopes, repositories }) })
    } else {
        let username = sqlx::query_scalar("SELECT username FROM credentials WHERE hash=$1 AND expires_at > statement_timestamp()")
            .bind(hash).fetch_optional(db).await?.ok_or(DENIED)?;
        Ok(Grant { username, pat: None })
    }
}
async fn session_actor(app: &App, headers: &HeaderMap) -> Result<String> {
    let grant = grant(app, headers).await?;
    if grant.pat.is_some() { return Err(DENIED); }
    Ok(grant.username)
}
async fn lock_repo(app: &App, owner: &str, name: &str) -> Result<Transaction<'static, Postgres>> {
    let mut tx = app.db.begin().await?;
    // Membership is read again after waiting for the repository lock.
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED").execute(&mut *tx).await?;
    sqlx::query_scalar::<_, String>("SELECT name FROM repositories WHERE owner=$1 AND name=$2 FOR UPDATE")
        .bind(owner).bind(name).fetch_optional(&mut *tx).await?.ok_or(MISSING)?;
    Ok(tx)
}
const BOOTSTRAP_HEADER: &str = "x-flowstate-bootstrap-secret";
const BOOTSTRAP_DENIED: ApiError = ApiError(StatusCode::FORBIDDEN, "forbidden", "valid bootstrap authorization required");

fn bootstrap_digest(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    Some(Sha256::digest(value.as_bytes()).into())
}

fn bootstrap_config(value: std::result::Result<String, std::env::VarError>)
    -> std::result::Result<Option<[u8; 32]>, &'static str> {
    match value {
        Ok(value) => bootstrap_digest(&value).map(Some).ok_or("invalid FORGE_BOOTSTRAP_SECRET configuration"),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err("invalid FORGE_BOOTSTRAP_SECRET configuration"),
    }
}

async fn prepare_app(db: PgPool, bootstrap_hash: Option<[u8; 32]>)
    -> std::result::Result<App, &'static str> {
    let releases_dir = releases::parse_releases_dir(std::env::var("FORGE_RELEASES_DIR"))?;
    let telegram = telegram::config_from_env()?.map(Arc::new);
    let app = App {
        db,
        bootstrap_hash,
        password_jobs: Arc::new(Semaphore::new(4)),
        sync_jobs: Arc::new(Semaphore::new(4)),
        release_downloads: Arc::new(Semaphore::new(4)),
        releases_dir,
        telegram,
    };
    let (has_accounts, has_admin): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM accounts), EXISTS(SELECT 1 FROM accounts WHERE is_installation_admin)"
    ).fetch_one(&app.db).await.map_err(|_| "setup state check failed")?;
    if has_accounts && !has_admin {
        return Err("installation administrator missing; verify the database and restore from a reviewed backup");
    }
    if !has_accounts && app.bootstrap_hash.is_none() {
        return Err("FORGE_BOOTSTRAP_SECRET is required for initial setup");
    }
    Ok(app)
}

fn authorize_bootstrap(app: &App, headers: &HeaderMap) -> Result<()> {
    let mut values = headers.get_all(BOOTSTRAP_HEADER).iter();
    let provided = values.next().and_then(|value| value.to_str().ok())
        .and_then(bootstrap_digest).ok_or(BOOTSTRAP_DENIED)?;
    if values.next().is_some() { return Err(BOOTSTRAP_DENIED); }
    let expected = app.bootstrap_hash.as_ref().ok_or(BOOTSTRAP_DENIED)?;
    if !bool::from(expected.ct_eq(&provided)) { return Err(BOOTSTRAP_DENIED); }
    Ok(())
}

async fn setup_no_store(mut response: Response) -> Response {
    response.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    response
}

async fn setup(State(app): State<App>, headers: HeaderMap, Json(body): Json<Credentials>) -> Result<impl IntoResponse> {
    if !setup_required(&app).await? { return Err(CONFLICT); }
    authorize_bootstrap(&app, &headers)?;
    if !slug(&body.username) || !(12..=256).contains(&body.password.len()) { return Err(BAD); }
    let hash = hash_new_password(&app, body.password).await?;
    let mut tx = app.db.begin().await?;
    sqlx::query("LOCK TABLE accounts IN SHARE ROW EXCLUSIVE MODE").execute(&mut *tx).await?;
    if sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM accounts)").fetch_one(&mut *tx).await? {
        return Err(CONFLICT);
    }
    sqlx::query("INSERT INTO accounts(username,password_hash,id,is_installation_admin) VALUES($1,$2,$3,true)")
        .bind(&body.username).bind(hash).bind(&secret()[..32]).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({"username":body.username}))))
}
async fn hash_new_password(app: &App, password: String) -> Result<String> {
    let permit = app.password_jobs.clone().try_acquire_owned().map_err(|_| busy())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        Argon2::default().hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
            .map(|hash| hash.to_string()).map_err(|_| INTERNAL)
    }).await.map_err(|_| INTERNAL)?
}
fn busy() -> ApiError {
    ApiError(StatusCode::TOO_MANY_REQUESTS, "busy", "retry shortly")
}
async fn session(State(app): State<App>, Json(body): Json<Credentials>) -> Result<impl IntoResponse> {
    if !slug(&body.username) || body.password.len() > 256 { return Err(DENIED); }
    let permit = app.password_jobs.clone().try_acquire_owned().map_err(|_| busy())?;
    let hash: Option<String> = sqlx::query_scalar("SELECT password_hash FROM accounts WHERE username=$1")
        .bind(&body.username).fetch_optional(&app.db).await?;
    let valid = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match hash {
            Some(hash) => PasswordHash::new(&hash).is_ok_and(|hash| Argon2::default().verify_password(body.password.as_bytes(), &hash).is_ok()),
            None => {
                let _ = Argon2::default().hash_password(body.password.as_bytes(), &SaltString::generate(&mut OsRng));
                false
            }
        }
    }).await.map_err(|_| INTERNAL)?;
    if !valid { return Err(DENIED); }
    let token = format!("{SESSION_PREFIX}{}", secret());
    sqlx::query("INSERT INTO credentials(hash,username,expires_at) VALUES($1,$2,now()+interval '12 hours')")
        .bind(Sha256::digest(token.as_bytes()).to_vec()).bind(&body.username).execute(&app.db).await?;
    let id: String = sqlx::query_scalar("SELECT id FROM accounts WHERE username=$1").bind(&body.username).fetch_one(&app.db).await?;
    Ok(([("cache-control","no-store")], Json(json!({"token":token,"user":{"id":id,"username":body.username,"display_name":body.username}}))))
}
async fn logout(State(app): State<App>, headers: HeaderMap) -> Result<StatusCode> {
    let (is_pat, hash) = token_hash(&headers)?;
    if is_pat { return Err(DENIED); }
    sqlx::query("DELETE FROM credentials WHERE hash=$1")
        .bind(hash).execute(&app.db).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn create_repo(State(app): State<App>, headers: HeaderMap, Json(body): Json<NewRepo>) -> Result<impl IntoResponse> {
    let owner = session_actor(&app, &headers).await?;
    if !slug(&body.name) { return Err(BAD); }
    let mut tx = app.db.begin().await?;
    sqlx::query("INSERT INTO repositories(owner,name) VALUES($1,$2)")
        .bind(&owner).bind(&body.name).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO refs(owner,name,branch) VALUES($1,$2,'main')")
        .bind(&owner).bind(&body.name).execute(&mut *tx).await?;
    telegram::enqueue(&mut *tx,&app,telegram::TEAM,"repo_created",
        json!({"repo":format!("{owner}/{}",body.name),"actor":&owner}),None).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({"owner":owner,"name":body.name,"default_branch":"main"}))))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteRepo {
    confirm_repo: String,
    password: String,
}
async fn require_owner_session<'e>(
    db: impl sqlx::PgExecutor<'e>,
    headers: &HeaderMap,
    owner: &str,
) -> Result<String> {
    let Grant { username, pat } = grant_from(db, headers).await.map_err(|error| {
        if error.0 == StatusCode::UNAUTHORIZED { MISSING } else { error }
    })?;
    if username != owner || pat.is_some() { return Err(MISSING); }
    Ok(username)
}
async fn delete_repo(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<DeleteRepo>,
) -> Result<impl IntoResponse> {
    let actor = require_owner_session(&app.db, &headers, &owner).await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM repositories WHERE owner=$1 AND name=$2)"
    ).bind(&owner).bind(&name).fetch_one(&app.db).await?;
    if !exists { return Err(MISSING); }
    let repo = format!("{owner}/{name}");
    if body.confirm_repo != repo { return Err(BAD); }
    if body.password.is_empty() || body.password.len() > 256 { return Err(DENIED); }
    let body_password = body.password;
    purge::verify_account_password(&app, &actor, body_password).await?;
    let _sync = app.sync_jobs.try_acquire().map_err(|_| busy())?;

    let mut tx = lock_repo(&app, &owner, &name).await?;
    let locked_actor = require_owner_session(&mut *tx, &headers, &owner).await?;
    if locked_actor != actor { return Err(MISSING); }

    // 0001_schema.sql has no ON DELETE CASCADE on pull_requests, refs, or objects.
    // Deleting them first also cascades pr_approvals and branch_rules.
    let deleted_prs = sqlx::query("DELETE FROM pull_requests WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).execute(&mut *tx).await?.rows_affected();
    sqlx::query("DELETE FROM conflict_proposals WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM conflict_resolutions WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).execute(&mut *tx).await?;
    let deleted_refs = sqlx::query("DELETE FROM refs WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).execute(&mut *tx).await?.rows_affected();
    let deleted_objects = sqlx::query("DELETE FROM objects WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).execute(&mut *tx).await?.rows_affected();

    // Update first to lock referencing PAT rows under READ COMMITTED EPQ, then
    // remove any token whose allowlist became empty so concurrent multi-repo
    // deletes cannot leave zombie empty-allowlist tokens or stale grants.
    let pruned_tokens = sqlx::query(
        "UPDATE personal_tokens SET repositories = array_remove(repositories, $1) WHERE $1 = ANY(repositories)"
    ).bind(&repo).execute(&mut *tx).await?.rows_affected();
    let deleted_tokens = sqlx::query(
        "DELETE FROM personal_tokens WHERE cardinality(repositories) = 0"
    ).execute(&mut *tx).await?.rows_affected();

    // Cascades repo_collaborators and branch_rule_events.
    let deleted_repo = sqlx::query("DELETE FROM repositories WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).execute(&mut *tx).await?.rows_affected();
    if deleted_repo == 0 { return Err(MISSING); }
    tx.commit().await?;

    eprintln!("{}", json!({
        "event": "repo_deleted",
        "actor": actor,
        "repo": repo,
        "deleted_objects": deleted_objects,
        "deleted_refs": deleted_refs,
        "deleted_prs": deleted_prs,
        "deleted_tokens": deleted_tokens,
        "pruned_tokens": pruned_tokens,
    }));

    Ok(Json(json!({
        "repository": repo,
        "deleted_objects": deleted_objects,
        "deleted_refs": deleted_refs,
        "deleted_prs": deleted_prs,
        "deleted_tokens": deleted_tokens,
        "pruned_tokens": pruned_tokens,
    })))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameRepo {
    name: String,
}
async fn rename_repo(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<RenameRepo>,
) -> Result<impl IntoResponse> {
    let actor = require_owner_session(&app.db, &headers, &owner).await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM repositories WHERE owner=$1 AND name=$2)"
    ).bind(&owner).bind(&name).fetch_one(&app.db).await?;
    if !exists { return Err(MISSING); }
    if !slug(&body.name) || body.name == name { return Err(BAD); }
    let old_repo = format!("{owner}/{name}");
    let new_repo = format!("{owner}/{}", body.name);

    let _sync = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = lock_repo(&app, &owner, &name).await?;
    let locked_actor = require_owner_session(&mut *tx, &headers, &owner).await?;
    if locked_actor != actor { return Err(MISSING); }

    // Zero-migration atomic copy-and-swap across non-cascading FKs in 0001..0005.
    // Unique violation on (owner, new_name) maps to 409 Conflict via From<sqlx::Error>.
    sqlx::query("INSERT INTO repositories(owner,name) VALUES($1,$2)")
        .bind(&owner).bind(&body.name).execute(&mut *tx).await?;
    sqlx::query("UPDATE objects SET name=$3 WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).bind(&body.name).execute(&mut *tx).await?;

    sqlx::query(
        "INSERT INTO refs(owner,name,branch,head)
         SELECT owner,$3,branch,head FROM refs WHERE owner=$1 AND name=$2"
    ).bind(&owner).bind(&name).bind(&body.name).execute(&mut *tx).await?;
    sqlx::query("UPDATE branch_rules SET name=$3 WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).bind(&body.name).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM refs WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).execute(&mut *tx).await?;

    sqlx::query(
        "INSERT INTO pull_requests(owner,name,number,source,target,title,merged_head,creator,status)
         SELECT owner,$3,number,source,target,title,merged_head,creator,status
         FROM pull_requests WHERE owner=$1 AND name=$2"
    ).bind(&owner).bind(&name).bind(&body.name).execute(&mut *tx).await?;
    sqlx::query("UPDATE pr_approvals SET name=$3 WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).bind(&body.name).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM pull_requests WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).execute(&mut *tx).await?;
    sqlx::query("UPDATE conflict_proposals SET name=$3 WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).bind(&body.name).execute(&mut *tx).await?;
    sqlx::query("UPDATE conflict_resolutions SET name=$3 WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).bind(&body.name).execute(&mut *tx).await?;

    sqlx::query("UPDATE repo_collaborators SET name=$3 WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).bind(&body.name).execute(&mut *tx).await?;
    sqlx::query("UPDATE branch_rule_events SET name=$3 WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).bind(&body.name).execute(&mut *tx).await?;

    let updated_tokens = sqlx::query(
        "UPDATE personal_tokens
         SET repositories = (
             SELECT array_agg(DISTINCT r ORDER BY r)
             FROM unnest(array_replace(repositories, $1, $2)) AS r
         )
         WHERE $1 = ANY(repositories)"
    ).bind(&old_repo).bind(&new_repo).execute(&mut *tx).await?.rows_affected();

    let deleted_old = sqlx::query("DELETE FROM repositories WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).execute(&mut *tx).await?.rows_affected();
    if deleted_old == 0 { return Err(MISSING); }
    tx.commit().await?;

    eprintln!("{}", json!({
        "event": "repo_renamed",
        "actor": actor,
        "old_repo": old_repo,
        "new_repo": new_repo,
        "updated_tokens": updated_tokens,
    }));

    Ok(Json(json!({
        "owner": owner,
        "old_name": name,
        "name": body.name,
        "default_branch": "main",
        "updated_tokens": updated_tokens,
    })))
}
async fn list_repos(State(app): State<App>, headers: HeaderMap) -> Result<impl IntoResponse> {
    let Grant { username, pat } = grant(&app, &headers).await?;
    if pat.as_ref().is_some_and(|restrictions| !restrictions.allows_scope(false)) { return Err(DENIED); }
    let repositories = pat.map(|restrictions| restrictions.repositories);
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT r.owner,r.name,CASE WHEN r.owner=$1 THEN 'owner' ELSE c.role END
         FROM repositories r LEFT JOIN repo_collaborators c ON (r.owner,r.name)=(c.owner,c.name) AND c.username=$1 AND c.accepted
         WHERE (r.owner=$1 OR c.username IS NOT NULL) AND ($2::text[] IS NULL OR (r.owner || '/' || r.name)=ANY($2))
         ORDER BY (r.owner=$1) DESC,r.owner,r.name LIMIT 100"
    ).bind(username).bind(repositories).fetch_all(&app.db).await?;
    let items: Vec<_> = rows.into_iter().map(|(owner,name,role)| json!({"owner":owner,"name":name,"default_branch":"main","role":role})).collect();
    Ok(([("cache-control","no-store")], Json(json!({"items":items}))))
}
async fn refs(State(app): State<App>, headers: HeaderMap, Path((owner,name)): Path<(String,String)>) -> Result<impl IntoResponse> {
    repo_collaborators::content_actor(&app.db, &headers, &owner, &name, false).await?;
    let rows: Vec<(String, Option<String>)> = sqlx::query_as("SELECT branch,head FROM refs WHERE owner=$1 AND name=$2 ORDER BY branch")
        .bind(owner).bind(name).fetch_all(&app.db).await?;
    if rows.is_empty() { return Err(MISSING); }
    Ok(Json(json!({"refs":rows.into_iter().collect::<BTreeMap<_,_>>()})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowseQuery {
    #[serde(rename = "ref")]
    branch: Option<String>,
    path: Option<String>,
}

fn browse_query(query: BrowseQuery, require_file: bool) -> Result<(String, String)> {
    let branch = query.branch.unwrap_or_else(|| "main".to_owned());
    let path = query.path.unwrap_or_default();
    if validate_branch(&branch).is_err()
        || (require_file && path.is_empty())
        || (!path.is_empty() && validate_path(&path).is_err()) {
        return Err(BAD);
    }
    Ok((branch, path))
}

async fn current_tree(app: &App, owner: &str, name: &str, branch: &str)
    -> Result<(Option<String>, forge_core::Tree)> {
    let mut tx = app.db.begin().await?;
    let head = read_ref(&mut tx, owner, name, branch).await?.ok_or(MISSING)?;
    let tree = if let Some(id) = &head {
        let commit = read_commit(&mut tx, owner, name, id).await?;
        read_tree(&mut tx, owner, name, &commit.tree).await?
    } else {
        forge_core::Tree::new()
    };
    tx.commit().await?;
    Ok((head, tree))
}

async fn browse(State(app): State<App>, headers: HeaderMap,
    Path((owner,name)): Path<(String,String)>, query: std::result::Result<Query<BrowseQuery>, QueryRejection>)
    -> Result<impl IntoResponse> {
    repo_collaborators::content_actor(&app.db, &headers, &owner, &name, false).await?;
    let Query(query) = query.map_err(|_| BAD)?;
    let (branch, path) = browse_query(query, false)?;
    let (head, tree) = current_tree(&app, &owner, &name, &branch).await?;
    let prefix = if path.is_empty() { String::new() } else { format!("{path}/") };
    if !path.is_empty() && !tree.keys().any(|key| key.starts_with(&prefix)) {
        return Err(MISSING);
    }
    let mut directories = BTreeSet::new();
    let mut files = BTreeMap::new();
    for (file_path, blob) in tree {
        if let Some(rest) = file_path.strip_prefix(&prefix) {
            if let Some((directory, _)) = rest.split_once('/') {
                directories.insert(directory.to_owned());
            } else {
                files.insert(rest.to_owned(), blob);
            }
        }
    }
    let entries: Vec<Value> = directories.into_iter()
        .map(|child| json!({"name":child,"path":format!("{prefix}{child}"),"type":"directory","blob":null}))
        .chain(files.into_iter().map(|(child, blob)|
            json!({"name":child,"path":format!("{prefix}{child}"),"type":"file","blob":blob})))
        .collect();
    let mut breadcrumbs = vec![json!({"name":"root","path":""})];
    let mut cursor = String::new();
    for component in path.split('/').filter(|part| !part.is_empty()) {
        if !cursor.is_empty() { cursor.push('/'); }
        cursor.push_str(component);
        breadcrumbs.push(json!({"name":component,"path":cursor}));
    }
    Ok(Json(json!({"repository":{"owner":owner,"name":name},"branch":branch,
        "head":head,"path":path,"breadcrumbs":breadcrumbs,"entries":entries})))
}

async fn blob_preview(State(app): State<App>, headers: HeaderMap,
    Path((owner,name)): Path<(String,String)>, query: std::result::Result<Query<BrowseQuery>, QueryRejection>)
    -> Result<impl IntoResponse> {
    repo_collaborators::content_actor(&app.db, &headers, &owner, &name, false).await?;
    let Query(query) = query.map_err(|_| BAD)?;
    let (branch, path) = browse_query(query, true)?;
    let (head, tree) = current_tree(&app, &owner, &name, &branch).await?;
    let head = head.ok_or(MISSING)?;
    let blob = tree.get(&path).ok_or(MISSING)?;
    let mut tx = app.db.begin().await?;
    let bytes = match read_object(&mut tx, &owner, &name, blob).await?.ok_or(INTERNAL)?
        .decode().map_err(|_| INTERNAL)? {
        Object::Blob(bytes) => bytes,
        _ => return Err(INTERNAL),
    };
    tx.commit().await?;
    let preview = if bytes.len() > 1024 * 1024 {
        json!({"kind":"unavailable","reason":"too_large"})
    } else if bytes.contains(&0) {
        json!({"kind":"unavailable","reason":"binary"})
    } else if let Ok(content) = std::str::from_utf8(&bytes) {
        json!({"kind":"text","encoding":"utf-8","content":content})
    } else {
        json!({"kind":"unavailable","reason":"binary"})
    };
    Ok(Json(json!({"repository":{"owner":owner,"name":name},"branch":branch,
        "head":head,"path":path,"blob":blob,"size":bytes.len(),"preview":preview})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewPr { source: String, target: String, title: String }
fn branch(value: &str) -> bool {
    validate_branch(value).is_ok()
}
async fn create_pr(State(app): State<App>, headers: HeaderMap, Path((owner,name)): Path<(String,String)>, Json(body): Json<NewPr>) -> Result<impl IntoResponse> {
    repo_collaborators::content_actor(&app.db,&headers,&owner,&name,true).await?;
    if !branch(&body.source) || !branch(&body.target) || body.source == body.target ||
        body.title.trim().is_empty() || body.title.len() > 256 || body.title.chars().any(char::is_control) { return Err(BAD); }
    let _job = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = lock_repo(&app, &owner, &name).await?;
    let actor = repo_collaborators::locked_content_actor(&mut tx,&headers,&owner,&name,true).await?;
    if read_ref(&mut tx, &owner, &name, &body.source).await?.flatten().is_none() ||
        read_ref(&mut tx, &owner, &name, &body.target).await?.is_none() { return Err(MISSING); }
    let number: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(number),0)+1 FROM pull_requests WHERE owner=$1 AND name=$2")
        .bind(&owner).bind(&name).fetch_one(&mut *tx).await?;
    sqlx::query("INSERT INTO pull_requests(owner,name,number,source,target,title,creator) VALUES($1,$2,$3,$4,$5,$6,$7)")
        .bind(&owner).bind(&name).bind(number).bind(&body.source).bind(&body.target).bind(&body.title).bind(&actor).execute(&mut *tx).await?;
    telegram::enqueue(&mut *tx,&app,telegram::TEAM,"pr_opened",json!({
        "repo":format!("{owner}/{name}"),"actor":actor,"number":number,"title":&body.title,
        "source":&body.source,"target":&body.target}),None).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(pr_json(number,body.source,body.target,body.title,None,"open"))))
}
fn pr_json(number:i64,source:String,target:String,title:String,merged_head:Option<String>,status:&str) -> Value {
    json!({"number":number,"source":source,"target":target,"title":title,
        "status":status,"merged":status=="merged","merged_head":merged_head})
}
async fn list_pr(State(app): State<App>, headers: HeaderMap, Path((owner,name)): Path<(String,String)>) -> Result<impl IntoResponse> {
    repo_collaborators::content_actor(&app.db,&headers,&owner,&name,false).await?;
    let _job = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY").execute(&mut *tx).await?;
    repo_collaborators::locked_content_actor(&mut tx,&headers,&owner,&name,false).await?;
    let rows: Vec<(i64,String,String,String,Option<String>,String)> =
        sqlx::query_as("SELECT number,source,target,title,merged_head,status FROM pull_requests WHERE owner=$1 AND name=$2 ORDER BY number DESC LIMIT 100")
        .bind(owner).bind(name).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let items: Vec<_> = rows.into_iter().map(|(num,source,target,title,head,status)|pr_json(num,source,target,title,head,&status)).collect();
    Ok(Json(json!({"items":items})))
}
async fn read_ref(tx:&mut Transaction<'_,Postgres>,owner:&str,name:&str,branch:&str)->Result<Option<Option<String>>> {
    Ok(sqlx::query_scalar("SELECT head FROM refs WHERE owner=$1 AND name=$2 AND branch=$3")
        .bind(owner).bind(name).bind(branch).fetch_optional(&mut **tx).await?)
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let bind: SocketAddr = std::env::var("FORGE_BIND").unwrap_or_else(|_| "127.0.0.1:8080".into()).parse()?;
    if !bind.ip().is_loopback() {
        return Err("FORGE_BIND must be loopback; expose the server through a local TLS reverse proxy".into());
    }
    // Validate supplied configuration before any database connection or migration.
    let bootstrap_hash = bootstrap_config(std::env::var("FORGE_BOOTSTRAP_SECRET"))?;
    let url = std::env::var("DATABASE_URL")?;
    let db = PgPoolOptions::new().max_connections(10).connect(&url).await.map_err(|_|"database connection failed")?;
    sqlx::migrate!().run(&db).await.map_err(|_|"database migration failed")?;
    // Empty databases must fail closed before opening an HTTP listener.
    let state = prepare_app(db, bootstrap_hash).await?;
    eprintln!("{}", json!({
        "event": "telegram_config",
        "team": state.telegram.as_ref().is_some_and(|config| config.enabled(telegram::TEAM)),
        "admin": state.telegram.as_ref().is_some_and(|config| config.enabled(telegram::ADMIN)),
        "links": state.telegram.as_ref().is_some_and(|_| std::env::var("FORGE_PUBLIC_URL").ok().is_some_and(|value| !value.trim().is_empty())),
    }));
    telegram::spawn_worker(state.clone());
    let app = app_router(state);
    let listener = tokio::net::TcpListener::bind(bind).await?;
    axum::serve(listener,app).await?;
    Ok(())
}

fn app_router(app: App) -> Router {
    let invites = Router::new()
        .route("/api/v1/account-invites",get(account_invites::list).post(account_invites::create))
        .route("/api/v1/account-invites/{invite_id}",axum::routing::delete(account_invites::revoke))
        .route("/api/v1/account-invites/redeem",post(account_invites::redeem))
        .route("/api/v1/register",post(account_invites::register))
        .layer(DefaultBodyLimit::max(4096))
        .layer(axum::middleware::map_response(setup_no_store));
    let collaborators = Router::new()
        .route("/api/v1/repo-invitations",get(repo_collaborators::inbox))
        .route("/api/v1/repos/{owner}/{name}/collaborators",get(repo_collaborators::list))
        .route("/api/v1/repos/{owner}/{name}/collaborators/{username}",axum::routing::put(repo_collaborators::put).delete(repo_collaborators::revoke))
        .route("/api/v1/repos/{owner}/{name}/collaboration/accept",post(repo_collaborators::accept))
        .layer(DefaultBodyLimit::max(4096))
        .layer(axum::middleware::map_response(setup_no_store));
    let protection = Router::new()
        .route("/api/v1/repos/{owner}/{name}/branch-rule",get(branch_protection::get_rule).put(branch_protection::put_rule))
        .route("/api/v1/repos/{owner}/{name}/prs/{number}/approval",axum::routing::put(branch_protection::approve))
        .route("/api/v1/repos/{owner}/{name}/prs/{number}/review-file",get(branch_protection::review_file))
        .layer(DefaultBodyLimit::max(8192))
        .layer(axum::middleware::map_response(setup_no_store));
    let purge_route = Router::new()
        .route("/api/v1/repos/{owner}/{name}/purge",post(purge::purge_path))
        .layer(DefaultBodyLimit::max(8192))
        .layer(axum::middleware::map_response(setup_no_store));
    let delete_repo_route = Router::new()
        .route("/api/v1/repos/{owner}/{name}/delete",post(delete_repo))
        .route("/api/v1/repos/{owner}/{name}/rename",post(rename_repo))
        .layer(DefaultBodyLimit::max(4096))
        .layer(axum::middleware::map_response(setup_no_store));
    let releases_routes = Router::new()
        .route("/api/v1/releases",get(releases::list_latest))
        .route("/api/v1/releases/scripts/{name}",get(releases::download_installer))
        .route("/api/v1/releases/{version}/{asset}",get(releases::download_asset))
        .layer(axum::middleware::map_response(releases::security_headers));
    let conflicts_route = Router::new()
        .route("/api/v1/repos/{owner}/{name}/conflicts",get(conflicts::get_workspace))
        .route("/api/v1/repos/{owner}/{name}/conflicts/proposals",post(conflicts::submit_proposal))
        .route("/api/v1/repos/{owner}/{name}/conflicts/proposals/{id}",get(conflicts::show_proposal))
        .route("/api/v1/repos/{owner}/{name}/conflicts/resolve",post(conflicts::resolve))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .layer(axum::middleware::map_response(setup_no_store));
    Router::new()
        .merge(invites)
        .merge(collaborators)
        .merge(protection)
        .merge(purge_route)
        .merge(delete_repo_route)
        .merge(releases_routes)
        .merge(conflicts_route)
        .route("/api/v1/setup/status",get(setup_status))
        .route("/api/v1/setup",post(setup).layer(axum::middleware::map_response(setup_no_store)))
        .route("/api/v1/tokens",get(list_tokens).post(create_token))
        .route("/api/v1/tokens/{token_id}",axum::routing::delete(revoke_token))
        .route("/api/v1/me",get(me))
        .route("/api/v1/session",post(session).delete(logout))
        .route("/api/v1/repos",get(list_repos).post(create_repo))
        .route("/api/v1/repos/{owner}/{name}/refs",get(refs))
        .route("/api/v1/repos/{owner}/{name}/browse",get(browse))
        .route("/api/v1/repos/{owner}/{name}/blob",get(blob_preview))
        .route("/api/v1/repos/{owner}/{name}/prs",get(list_pr).post(create_pr).layer(axum::middleware::map_response(setup_no_store)))
        .route("/api/v1/repos/{owner}/{name}/sync/push",post(push))
        .route("/api/v1/repos/{owner}/{name}/sync/fetch",post(fetch))
        .route("/api/v1/repos/{owner}/{name}/prs/{number}/merge",post(merge_pr).layer(DefaultBodyLimit::max(4096)))
        .route("/api/v1/repos/{owner}/{name}/prs/{number}",get(show_pr).layer(axum::middleware::map_response(setup_no_store)))
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .with_state(app)
}


#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Push {
    r#ref: String,
    expected_head: Option<String>,
    new_head: String,
    objects: Vec<ObjectRecord>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fetch { wants: Vec<String>, have: Vec<String> }
const MAX_OBJECTS: usize = MAX_SYNC_OBJECTS;
const TOO_LARGE: ApiError = ApiError(StatusCode::PAYLOAD_TOO_LARGE,"transfer_too_large","transfer exceeds the server limit");

async fn read_object(tx:&mut Transaction<'_,Postgres>,owner:&str,name:&str,id:&str) -> Result<Option<ObjectRecord>> {
    let value: Option<Value> = sqlx::query_scalar("SELECT payload FROM objects WHERE owner=$1 AND name=$2 AND id=$3")
        .bind(owner).bind(name).bind(id).fetch_optional(&mut **tx).await?;
    value.map(|v| {
        let record: ObjectRecord = serde_json::from_value(v).map_err(|_| INTERNAL)?;
        if record.id != id { return Err(INTERNAL); }
        Ok(record)
    }).transpose()
}
async fn save_object(tx:&mut Transaction<'_,Postgres>,owner:&str,name:&str,record:&ObjectRecord) -> Result<()> {
    sqlx::query("INSERT INTO objects(owner,name,id,payload) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING")
        .bind(owner).bind(name).bind(&record.id).bind(serde_json::to_value(record).map_err(|_| INTERNAL)?)
        .execute(&mut **tx).await?;
    Ok(())
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind { Commit, Tree, Blob }
fn outgoing(obj: Object, expected: Kind) -> Result<Vec<(String,Kind)>> {
    match (obj,expected) {
        (Object::Commit(c),Kind::Commit) => Ok(c.parents.into_iter().map(|id|(id,Kind::Commit))
            .chain(std::iter::once((c.tree,Kind::Tree))).collect()),
        (Object::Tree(t),Kind::Tree) => Ok(t.into_values().map(|id|(id,Kind::Blob)).collect()),
        (Object::Blob(_),Kind::Blob) => Ok(Vec::new()),
        _ => Err(BAD),
    }
}
// Blob-length cache retains metadata only. Additional snapshot lookups share a bounded
// unique-ID budget with normal sync reads, including references pruned by fetch `have`.
async fn snapshot_budget(
    tx: &mut Transaction<'_, Postgres>, owner: &str, name: &str,
    tree: &forge_core::Tree, incoming: &BTreeMap<String, &ObjectRecord>,
    looked_up: &mut BTreeSet<String>, sizes: &mut BTreeMap<String, usize>, invalid: ApiError,
) -> Result<()> {
    let mut bytes = 0;
    for id in tree.values() {
        let size = if let Some(size) = sizes.get(id) { *size } else {
            looked_up.insert(id.clone());
            if looked_up.len() > MAX_OBJECTS { return Err(TOO_LARGE); }
            let stored = read_object(tx, owner, name, id).await?;
            let record = stored.as_ref().or_else(|| incoming.get(id).copied()).ok_or(invalid)?;
            let Object::Blob(data) = record.decode().map_err(|_| invalid)? else { return Err(invalid); };
            let size = data.len();
            sizes.insert(id.clone(), size);
            size
        };
        // Charge every path, even when the decoded length came from the cache.
        charge_bytes(&mut bytes, size, MAX_SNAPSHOT).map_err(|_| TOO_LARGE)?;
    }
    Ok(())
}

async fn push(State(app):State<App>,headers:HeaderMap,Path((owner,name)):Path<(String,String)>,Json(body):Json<Push>)->Result<Response> {
    repo_collaborators::content_actor(&app.db,&headers,&owner,&name,true).await?;
    if validate_branch(&body.r#ref).is_err() || !valid_id(&body.new_head) ||
        body.expected_head.as_deref().is_some_and(|h|!valid_id(h)) { return Err(BAD); }
    if body.objects.len() > MAX_OBJECTS { return Err(TOO_LARGE); }
    let mut bytes = 0;
    for record in &body.objects {
        charge_bytes(&mut bytes, record.data.len(), MAX_TRANSFER).map_err(|_| TOO_LARGE)?;
    }
    let _sync = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = lock_repo(&app,&owner,&name).await?;
    let actor = repo_collaborators::locked_content_actor(&mut tx,&headers,&owner,&name,true).await?;
    if branch_protection::rule(&mut tx,&owner,&name,&body.r#ref).await?.is_some() { return Err(branch_protection::PROTECTED); }
    let user_id: String = sqlx::query_scalar("SELECT id FROM accounts WHERE username=$1")
        .bind(&actor).fetch_one(&mut *tx).await?;
    let reference = read_ref(&mut tx,&owner,&name,&body.r#ref).await?;
    let is_new_ref = reference.is_none();
    let old = reference.flatten();
    if old != body.expected_head {
        return Ok((StatusCode::CONFLICT,Json(json!({"error":{"code":"stale_ref","message":"branch changed; fetch and retry"},"head":old}))).into_response());
    }
    if is_new_ref {
        // Reserve the final 100 ref slots for the owner.
        let max = if actor == owner { MAX_OBJECTS } else { MAX_OBJECTS.saturating_sub(100) } as i64;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM (SELECT 1 FROM refs WHERE (owner,name)=($1,$2) LIMIT $3) bounded")
            .bind(&owner).bind(&name).bind(max).fetch_one(&mut *tx).await?;
        if count >= max { return Err(TOO_LARGE); }
    }
    let mut incoming = BTreeMap::new();
    for record in &body.objects {
        if incoming.insert(record.id.clone(),record).is_some() { return Err(BAD); }
    }
    let mut pending = vec![(body.new_head.clone(),Kind::Commit)];
    let mut seen = BTreeSet::new();
    let mut accepted = BTreeSet::new();
    let mut descends = old.is_none();
    let mut looked_up = BTreeSet::new();
    let mut sizes = BTreeMap::new();
    while let Some((id,kind)) = pending.pop() {
        if !seen.insert((id.clone(),kind)) { continue; }
        if seen.len() > MAX_OBJECTS { return Err(TOO_LARGE); }
        if kind == Kind::Commit && old.as_ref() == Some(&id) { descends = true; }
        looked_up.insert(id.clone());
        if looked_up.len() > MAX_OBJECTS { return Err(TOO_LARGE); }
        let stored = read_object(&mut tx,&owner,&name,&id).await?;
        let (record,fresh) = match stored.as_ref() {
            Some(record) => (record,false),
            None => (*incoming.get(&id).ok_or(BAD)?,true),
        };
        if let Some(supplied) = incoming.get(&id) {
            if record.kind != supplied.kind || record.data != supplied.data { return Err(BAD); }
            accepted.insert(id);
        }
        let object = record.decode().map_err(|_| BAD)?;
        if let Object::Commit(c) = &object {
            if fresh && (c.author_id != user_id || c.username != actor || c.display_name != actor) { return Err(BAD); }
        }
        if let Object::Tree(tree) = &object {
            snapshot_budget(&mut tx, &owner, &name, tree, &incoming, &mut looked_up, &mut sizes, BAD).await?;
        }
        pending.extend(outgoing(object,kind)?);
    }
    if !descends { return Err(CONFLICT); }
    if accepted.len() != incoming.len() { return Err(BAD); }
    for record in body.objects { save_object(&mut tx,&owner,&name,&record).await?; }
    sqlx::query("INSERT INTO refs(owner,name,branch,head) VALUES($1,$2,$3,$4) ON CONFLICT(owner,name,branch) DO UPDATE SET head=EXCLUDED.head")
        .bind(&owner).bind(&name).bind(&body.r#ref).bind(&body.new_head).execute(&mut *tx).await?;
    telegram::enqueue(&mut *tx,&app,telegram::TEAM,"push",json!({
        "repo":format!("{owner}/{name}"),"actor":actor,"branch":&body.r#ref}),None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ref":body.r#ref,"head":body.new_head})).into_response())
}
async fn fetch(State(app):State<App>,headers:HeaderMap,Path((owner,name)):Path<(String,String)>,Json(body):Json<Fetch>)->Result<impl IntoResponse> {
    repo_collaborators::content_actor(&app.db,&headers,&owner,&name,false).await?;
    if body.wants.len() > MAX_OBJECTS || body.have.len() > MAX_OBJECTS { return Err(TOO_LARGE); }
    if body.have.iter().any(|h|!valid_id(h)) { return Err(BAD); }
    let _sync = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = app.db.begin().await?;
    // Fetch only reads. A stable snapshot avoids holding the write lock during validation.
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY").execute(&mut *tx).await?;
    repo_collaborators::locked_content_actor(&mut tx,&headers,&owner,&name,false).await?;
    let refs: Vec<(String,Option<String>)> = sqlx::query_as("SELECT branch,head FROM refs WHERE owner=$1 AND name=$2 ORDER BY branch LIMIT 1001")
        .bind(&owner).bind(&name).fetch_all(&mut *tx).await?;
    if refs.len() > MAX_OBJECTS { return Err(TOO_LARGE); }
    let mut pending = Vec::new();
    if body.wants.is_empty() {
        pending.extend(refs.iter().filter_map(|(_,h)|h.clone()).map(|h|(h,Kind::Commit)));
    } else {
        for wanted in &body.wants {
            let (_,head) = refs.iter().find(|(b,h)|b==wanted || h.as_ref()==Some(wanted)).ok_or(MISSING)?;
            if let Some(head) = head { pending.push((head.clone(),Kind::Commit)); }
        }
    }
    let have: BTreeSet<_> = body.have.into_iter().collect();
    let mut seen = BTreeSet::new();
    let mut objects = Vec::new();
    let mut bytes = 0;
    let mut looked_up = BTreeSet::new();
    let mut sizes = BTreeMap::new();
    while let Some((id,kind)) = pending.pop() {
        if !seen.insert(id.clone()) { continue; }
        if seen.len() > MAX_OBJECTS { return Err(TOO_LARGE); }
        looked_up.insert(id.clone());
        if looked_up.len() > MAX_OBJECTS { return Err(TOO_LARGE); }
        if have.contains(&id) { continue; }
        let record = read_object(&mut tx,&owner,&name,&id).await?.ok_or(INTERNAL)?;
        charge_bytes(&mut bytes, record.data.len(), MAX_TRANSFER).map_err(|_| TOO_LARGE)?;
        let object = record.decode().map_err(|_| INTERNAL)?;
        if let Object::Tree(tree) = &object {
            snapshot_budget(&mut tx, &owner, &name, tree, &BTreeMap::new(), &mut looked_up, &mut sizes, INTERNAL).await?;
        }
        pending.extend(outgoing(object,kind)?);
        objects.push(record);
    }
    tx.commit().await?;
    let refs: Vec<_> = refs.into_iter().map(|(name,head)|json!({"name":name,"head":head})).collect();
    Ok(Json(json!({"refs":refs,"objects":objects})))
}


async fn read_commit(tx:&mut Transaction<'_,Postgres>,owner:&str,name:&str,id:&str)->Result<Commit> {
    match read_object(tx,owner,name,id).await?.ok_or(INTERNAL)?.decode().map_err(|_|INTERNAL)? {
        Object::Commit(c) => Ok(c),
        _ => Err(INTERNAL),
    }
}
async fn read_tree(tx:&mut Transaction<'_,Postgres>,owner:&str,name:&str,id:&str)->Result<forge_core::Tree> {
    match read_object(tx,owner,name,id).await?.ok_or(INTERNAL)?.decode().map_err(|_|INTERNAL)? {
        Object::Tree(tree) => Ok(tree),
        _ => Err(INTERNAL),
    }
}
async fn ancestry(tx:&mut Transaction<'_,Postgres>,owner:&str,name:&str,head:&str)->Result<BTreeMap<String,Commit>> {
    let mut ancestors = BTreeMap::new();
    let mut pending = vec![head.to_owned()];
    while let Some(id) = pending.pop() {
        if ancestors.contains_key(&id) { continue; }
        if ancestors.len() == MAX_OBJECTS { return Err(TOO_LARGE); }
        let commit = read_commit(tx,owner,name,&id).await?;
        pending.extend(commit.parents.iter().cloned());
        ancestors.insert(id,commit);
    }
    Ok(ancestors)
}
async fn merge_pr(State(app):State<App>,headers:HeaderMap,Path((owner,name,number)):Path<(String,String,i64)>, body: axum::body::Bytes)->Result<Response> {
    repo_collaborators::content_actor(&app.db,&headers,&owner,&name,true).await?;
    let _job = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = lock_repo(&app,&owner,&name).await?;
    let actor = repo_collaborators::locked_content_actor(&mut tx,&headers,&owner,&name,true).await?;
    let (source,target,title,merged_head,creator,status): (String,String,String,Option<String>,Option<String>,String) =
        sqlx::query_as("SELECT source,target,title,merged_head,creator,status FROM pull_requests WHERE owner=$1 AND name=$2 AND number=$3")
        .bind(&owner).bind(&name).bind(number).fetch_optional(&mut *tx).await?.ok_or(MISSING)?;
    if status == "superseded" {
        return Err(ApiError(StatusCode::CONFLICT,"pr_superseded","pull request was superseded by a host resolution"));
    }
    if status == "merged" || merged_head.is_some() {
        return Ok(Json(pr_json(number,source,target,title,merged_head,"merged")).into_response());
    }
    let rule = branch_protection::rule(&mut tx,&owner,&name,&target).await?;
    let actor = branch_protection::merger(&mut tx,&headers,&owner,rule.as_ref(),actor).await?;
    if rule.is_none() && !body.is_empty() && !matches!(serde_json::from_slice::<Value>(&body), Ok(Value::Null)) {
        return Err(branch_protection::STALE_REVIEW);
    }
    let source_head = read_ref(&mut tx,&owner,&name,&source).await?.flatten().ok_or(MISSING)?;
    let target_head = read_ref(&mut tx,&owner,&name,&target).await?.ok_or(MISSING)?;
    if let Some(rule) = &rule {
        let expected: branch_protection::Review = serde_json::from_slice(&body).map_err(|_| ApiError(StatusCode::BAD_REQUEST,"review_snapshot_required","open the pull request and supply its current review snapshot"))?;
        expected.validate(rule,&source_head,target_head.as_deref())?;
        let commit = read_commit(&mut tx,&owner,&name,&source_head).await?;
        let checked = branch_protection::check_merge(&mut tx,rule,&branch_protection::Snapshot {
            owner:&owner,name:&name,number,source_head:&source_head,target_head:target_head.as_deref(),
            creator:creator.as_deref(),source_author:&commit.username,
        }).await;
        if let Err(error) = checked {
            if error.1 == "review_required" {
                drop(tx);
                let key = format!("merge_blocked:{number}:{source_head}:{}:missing_approval", target_head.as_deref().unwrap_or("unborn"));
                telegram::try_enqueue(&app,telegram::TEAM,"merge_blocked",json!({
                    "repo":format!("{owner}/{name}"),"actor":actor,"number":number,"title":title,
                    "reason":"missing_approval"}),Some(key)).await;
            }
            return Err(error);
        }
    }
    let mut snapshot_checked = false;
    let merged = if let Some(target_head) = target_head {
        let source_history = ancestry(&mut tx,&owner,&name,&source_head).await?;
        if source_history.contains_key(&target_head) { source_head }
        else {
            let target_history = ancestry(&mut tx,&owner,&name,&target_head).await?;
            if target_history.contains_key(&source_head) { target_head }
            else {
                let mut common: BTreeSet<&String> = source_history.keys().filter(|id|target_history.contains_key(*id)).collect();
                let common_parents: Vec<&String> = common.iter().flat_map(|id|source_history[*id].parents.iter()).collect();
                for parent in common_parents { common.remove(parent); }
                if common.len() != 1 {
                    return Err(ApiError(StatusCode::CONFLICT,"ambiguous_merge_base","branches lack a unique common ancestor"));
                }
                let base_id = &source_history[*common.first().ok_or(INTERNAL)?].tree;
                let base = read_tree(&mut tx,&owner,&name,base_id).await?;
                let target_tree = read_tree(&mut tx,&owner,&name,&target_history[&target_head].tree).await?;
                let source_tree = read_tree(&mut tx,&owner,&name,&source_history[&source_head].tree).await?;
                let merged_tree = match merge_trees(&base,&target_tree,&source_tree) {
                    Ok(tree) => tree,
                    Err(paths) => {
                        drop(tx);
                        let key = format!("merge_blocked:{number}:{source_head}:{target_head}:conflict");
                        telegram::try_enqueue(&app,telegram::TEAM,"merge_blocked",json!({
                            "repo":format!("{owner}/{name}"),"actor":actor,"number":number,"title":title,
                            "reason":"conflict"}),Some(key)).await;
                        return Ok((StatusCode::CONFLICT,Json(json!({"error":{"code":"merge_conflict","message":"pull request has conflicts; open the conflict workspace to resolve them"},"paths":paths}))).into_response());
                    }
                };
                snapshot_budget(&mut tx, &owner, &name, &merged_tree, &BTreeMap::new(),
                    &mut BTreeSet::new(), &mut BTreeMap::new(), INTERNAL).await?;
                snapshot_checked = true;
                let tree = Object::Tree(merged_tree).record().map_err(|_|BAD)?;
                let author_id: String = sqlx::query_scalar("SELECT id FROM accounts WHERE username=$1")
                    .bind(&actor).fetch_one(&mut *tx).await?;
                let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_|INTERNAL)?.as_nanos().try_into().map_err(|_|INTERNAL)?;
                let commit = Object::Commit(Commit {
                    tree: tree.id.clone(), parents:vec![target_head,source_head], author_id,
                    username:actor.clone(),display_name:actor.clone(),timestamp,
                    message:format!("Merge pull request {number}: {title}"),
                }).record().map_err(|_|INTERNAL)?;
                if rule.is_some() {
                    let incoming = BTreeMap::from([(tree.id.clone(),&tree),(commit.id.clone(),&commit)]);
                    branch_protection::syncable_graph(&mut tx,&owner,&name,&commit.id,&incoming).await?;
                }
                save_object(&mut tx,&owner,&name,&tree).await?;
                save_object(&mut tx,&owner,&name,&commit).await?;
                commit.id
            }
        }
    } else { source_head };
    // Also cover fast-forward, no-op, and unborn-target merges of legacy snapshots.
    if !snapshot_checked {
        let result_commit = read_commit(&mut tx, &owner, &name, &merged).await?;
        let result_tree = read_tree(&mut tx, &owner, &name, &result_commit.tree).await?;
        snapshot_budget(&mut tx, &owner, &name, &result_tree, &BTreeMap::new(),
            &mut BTreeSet::new(), &mut BTreeMap::new(), INTERNAL).await?;
        if rule.is_some() {
            branch_protection::syncable_graph(&mut tx,&owner,&name,&merged,&BTreeMap::new()).await?;
        }
    }
    sqlx::query("UPDATE refs SET head=$4 WHERE owner=$1 AND name=$2 AND branch=$3")
        .bind(&owner).bind(&name).bind(&target).bind(&merged).execute(&mut *tx).await?;
    sqlx::query("UPDATE pull_requests SET merged_head=$4, status='merged' WHERE owner=$1 AND name=$2 AND number=$3")
        .bind(&owner).bind(&name).bind(number).bind(&merged).execute(&mut *tx).await?;
    telegram::enqueue(&mut *tx,&app,telegram::TEAM,"pr_merged",json!({
        "repo":format!("{owner}/{name}"),"actor":&actor,"number":number,"title":&title,"target":&target}),None).await?;
    tx.commit().await?;
    Ok(Json(pr_json(number,source,target,title,Some(merged),"merged")).into_response())
}


async fn me(State(app): State<App>, headers: HeaderMap) -> Result<impl IntoResponse> {
    let Grant { username, pat } = grant(&app, &headers).await?;
    let (id, is_admin): (String, bool) = sqlx::query_as("SELECT id,is_installation_admin FROM accounts WHERE username=$1")
        .bind(&username).fetch_one(&app.db).await?;
    Ok(([("cache-control","no-store")], Json(json!({"user":{"id":id,"username":username,"display_name":username},
        "can_manage_account_invites":pat.is_none() && is_admin}))))
}

async fn show_pr(State(app):State<App>, headers:HeaderMap, Path((owner,name,number)):Path<(String,String,i64)>)->Result<impl IntoResponse> {
    repo_collaborators::content_actor(&app.db,&headers,&owner,&name,false).await?;
    let _job = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY").execute(&mut *tx).await?;
    let actor = repo_collaborators::locked_content_actor(&mut tx,&headers,&owner,&name,false).await?;
    let (source,target,title,merged_head,creator,status): (String,String,String,Option<String>,Option<String>,String) =
        sqlx::query_as("SELECT source,target,title,merged_head,creator,status FROM pull_requests WHERE owner=$1 AND name=$2 AND number=$3")
        .bind(&owner).bind(&name).bind(number).fetch_optional(&mut *tx).await?.ok_or(MISSING)?;
    let mut result = pr_json(number,source.clone(),target.clone(),title,merged_head.clone(),&status);
    if status == "open" && merged_head.is_none() {
        let source_head = read_ref(&mut tx,&owner,&name,&source).await?.flatten().ok_or(MISSING)?;
        let target_head = read_ref(&mut tx,&owner,&name,&target).await?.flatten();
        let source_commit = read_commit(&mut tx,&owner,&name,&source_head).await?;
        if let Some(rule) = branch_protection::rule(&mut tx,&owner,&name,&target).await? {
            result["review"] = branch_protection::review_json(&mut tx,&rule,&branch_protection::Snapshot {
                owner:&owner,name:&name,number,source_head:&source_head,target_head:target_head.as_deref(),
                creator:creator.as_deref(),source_author:&source_commit.username,
            },&actor).await?;
            if token_hash(&headers)?.0 {
                result["review"]["can_approve"] = json!(false);
                result["review"]["can_merge"] = json!(false);
            }
        }
        let source_tree = read_tree(&mut tx,&owner,&name,&source_commit.tree).await?;
        let target_tree = if let Some(head) = target_head {
            let target_commit = read_commit(&mut tx,&owner,&name,&head).await?;
            read_tree(&mut tx,&owner,&name,&target_commit.tree).await?
        } else {
            BTreeMap::new()
        };
        let paths: Vec<_> = source_tree.keys().chain(target_tree.keys()).collect::<BTreeSet<_>>()
            .into_iter().filter(|path| source_tree.get(*path) != target_tree.get(*path)).collect();
        result["changed_paths"] = json!(paths);
    }
    tx.commit().await?;
    Ok(Json(result))
}





async fn setup_required(app: &App) -> Result<bool> {
    Ok(!sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM accounts)")
        .fetch_one(&app.db).await?)
}
async fn setup_status(State(app): State<App>) -> Result<impl IntoResponse> {
    Ok(([("cache-control","no-store")], Json(json!({"setup_required":setup_required(&app).await?}))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewToken {
    name: String,
    scopes: Vec<String>,
    repositories: Vec<String>,
    expires_in_days: i32,
}

async fn create_token(State(app): State<App>, headers: HeaderMap, Json(mut body): Json<NewToken>) -> Result<impl IntoResponse> {
    let owner = session_actor(&app, &headers).await?;
    let name = body.name.trim();
    if name.is_empty() || name.len() > 64 || name.chars().any(char::is_control)
        || !(1..=2).contains(&body.scopes.len()) || !(1..=100).contains(&body.repositories.len())
        || !(1..=90).contains(&body.expires_in_days)
        || body.scopes.iter().any(|scope| scope != READ_SCOPE && scope != WRITE_SCOPE)
    { return Err(BAD); }
    body.scopes.sort();
    body.scopes.dedup();
    body.repositories.sort();
    body.repositories.dedup();
    for qualified in &body.repositories {
        let (repo_owner, name) = qualified.split_once('/').ok_or(BAD)?;
        if !slug(repo_owner) || !slug(name) { return Err(MISSING); }
    }
    let write = body.scopes.iter().any(|scope| scope == WRITE_SCOPE);
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED").execute(&mut *tx).await?;
    let locked_repos: Vec<(String, String)> = sqlx::query_as(
        "SELECT r.owner, r.name FROM unnest($2::text[]) AS selected(repo)
         JOIN repositories r ON (r.owner,r.name)=(split_part(selected.repo,'/',1),split_part(selected.repo,'/',2))
         WHERE r.owner=$1 OR EXISTS (SELECT 1 FROM repo_collaborators c
              WHERE (c.owner,c.name,c.username)=(r.owner,r.name,$1) AND c.accepted AND (NOT $3 OR c.role='write'))
         ORDER BY r.owner, r.name
         FOR SHARE OF r"
    ).bind(&owner).bind(&body.repositories).bind(write).fetch_all(&mut *tx).await?;
    if locked_repos.len() != body.repositories.len() { return Err(MISSING); }
    let token = format!("{PAT_PREFIX}{}", secret());
    let id = secret();
    let metadata: Value = sqlx::query_scalar(
        "INSERT INTO personal_tokens(token_id,hash,username,name,scopes,repositories,expires_at)
         VALUES($1,$2,$3,$4,$5,$6,now()+make_interval(days => $7))
         RETURNING jsonb_build_object('token_id',token_id,'name',name,'scopes',scopes,'repositories',repositories,'created_at',created_at,'expires_at',expires_at)"
    ).bind(&id[..32]).bind(Sha256::digest(token.as_bytes()).to_vec()).bind(&owner)
        .bind(name).bind(&body.scopes).bind(&body.repositories).bind(body.expires_in_days)
        .fetch_one(&mut *tx).await?;
    telegram::enqueue(&mut *tx,&app,telegram::TEAM,"token_created",
        json!({"actor":&owner,"name":name,"scopes":&body.scopes}),None).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, [("cache-control","no-store")], Json(json!({"token":metadata,"token_value":token}))))
}

async fn list_tokens(State(app): State<App>, headers: HeaderMap) -> Result<impl IntoResponse> {
    let username = session_actor(&app, &headers).await?;
    let items: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('token_id',token_id,'name',name,'scopes',scopes,'repositories',repositories,'created_at',created_at,'expires_at',expires_at)
         FROM personal_tokens WHERE username=$1 AND expires_at > now() ORDER BY created_at DESC,token_id"
    ).bind(username).fetch_all(&app.db).await?;
    Ok(([("cache-control","no-store")], Json(json!({"items":items}))))
}

async fn revoke_token(State(app): State<App>, headers: HeaderMap, Path(token_id): Path<String>) -> Result<StatusCode> {
    let username = session_actor(&app, &headers).await?;
    let mut tx = app.db.begin().await?;
    let name: Option<String> = sqlx::query_scalar(
        "DELETE FROM personal_tokens WHERE username=$1 AND token_id=$2 RETURNING name")
        .bind(&username).bind(&token_id).fetch_optional(&mut *tx).await?;
    let Some(name) = name else { return Err(MISSING); };
    telegram::enqueue(&mut *tx,&app,telegram::ADMIN,"token_revoked",
        json!({"actor":username,"name":name}),None).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
