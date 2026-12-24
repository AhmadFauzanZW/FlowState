use super::*;

const LIMIT: i64 = 100;

pub(super) async fn role<'e>(
    db: impl sqlx::PgExecutor<'e>,
    username: &str,
    owner: &str,
    name: &str,
) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT 'owner'::text FROM repositories WHERE (owner,name)=($2,$3) AND owner=$1
         UNION ALL SELECT role FROM repo_collaborators WHERE (username,owner,name)=($1,$2,$3) AND accepted"
    ).bind(username).bind(owner).bind(name).fetch_optional(db).await?)
}

pub(super) async fn content_actor<'e>(
    db: impl sqlx::PgExecutor<'e> + Copy,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    write: bool,
) -> Result<String> {
    let Grant { username, pat } = repo_grant(db, headers).await?;
    if let Some(pat) = pat {
        if !pat.allows_scope(write) || !pat.repositories.contains(&format!("{owner}/{name}")) {
            return Err(MISSING);
        }
    }
    check_role(role(db, &username, owner, name).await?.as_deref(), write)?;
    Ok(username)
}

fn check_role(role: Option<&str>, write: bool) -> Result<()> {
    match role {
        Some("owner" | "write") => Ok(()),
        Some("read") if !write => Ok(()),
        _ => Err(MISSING),
    }
}

pub(super) async fn locked_content_actor(
    tx: &mut Transaction<'_, Postgres>,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    write: bool,
) -> Result<String> {
    let Grant { username, pat } = repo_grant(&mut **tx, headers).await?;
    if let Some(pat) = pat {
        if !pat.allows_scope(write) || !pat.repositories.contains(&format!("{owner}/{name}")) {
            return Err(MISSING);
        }
    }
    check_role(
        role(&mut **tx, &username, owner, name).await?.as_deref(),
        write,
    )?;
    Ok(username)
}

async fn repo_grant<'e>(db: impl sqlx::PgExecutor<'e>, headers: &HeaderMap) -> Result<Grant> {
    grant_from(db, headers).await.map_err(|error| {
        if error.0 == StatusCode::UNAUTHORIZED {
            MISSING
        } else {
            error
        }
    })
}

async fn require_repo_owner(app: &App, headers: &HeaderMap, owner: &str) -> Result<()> {
    let Grant { username, pat } = repo_grant(&app.db, headers).await?;
    if username != owner || pat.is_some() {
        return Err(MISSING);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    role: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Accept {
    invite_id: String,
}

pub(super) async fn list(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> Result<impl IntoResponse> {
    require_repo_owner(&app, &headers, &owner).await?;
    let mut tx = lock_repo(&app, &owner, &name).await?;
    let items: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('username',username,'role',role,'accepted',accepted)
         FROM repo_collaborators WHERE (owner,name)=($1,$2) ORDER BY username LIMIT 100",
    )
    .bind(owner)
    .bind(name)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"items":items})))
}

pub(super) async fn put(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name, username)): Path<(String, String, String)>,
    Json(body): Json<Change>,
) -> Result<StatusCode> {
    require_repo_owner(&app, &headers, &owner).await?;
    if !slug(&username) || username == owner || !matches!(body.role.as_str(), "read" | "write") {
        return Err(BAD);
    }
    let mut tx = lock_repo(&app, &owner, &name).await?;
    let updated =
        sqlx::query("UPDATE repo_collaborators SET role=$4 WHERE (owner,name,username)=($1,$2,$3)")
            .bind(&owner)
            .bind(&name)
            .bind(&username)
            .bind(&body.role)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    if updated == 0 {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM repo_collaborators WHERE (owner,name)=($1,$2)",
        )
        .bind(&owner)
        .bind(&name)
        .fetch_one(&mut *tx)
        .await?;
        if count >= LIMIT {
            return Err(CONFLICT);
        }
        let inserted = sqlx::query(
            "INSERT INTO repo_collaborators(owner,name,username,role,invite_id)
            SELECT $1,$2,username,$4,$5 FROM accounts WHERE username=$3",
        )
        .bind(&owner)
        .bind(&name)
        .bind(&username)
        .bind(&body.role)
        .bind(&secret()[..32])
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if inserted == 0 {
            return Err(MISSING);
        }
        telegram::enqueue(&mut *tx,&app,telegram::ADMIN,"collaborator_invited",json!({
            "repo":format!("{owner}/{name}"),"actor":owner,"username":username,"role":body.role}),None).await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn revoke(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name, username)): Path<(String, String, String)>,
) -> Result<StatusCode> {
    require_repo_owner(&app, &headers, &owner).await?;
    let mut tx = lock_repo(&app, &owner, &name).await?;
    let removed =
        sqlx::query("DELETE FROM repo_collaborators WHERE (owner,name,username)=($1,$2,$3)")
            .bind(&owner)
            .bind(&name)
            .bind(&username)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    if removed == 0 {
        return Err(MISSING);
    }
    sqlx::query("DELETE FROM pr_approvals WHERE (owner,name,username)=($1,$2,$3)")
        .bind(&owner).bind(&name).bind(&username).execute(&mut *tx).await?;
    telegram::enqueue(&mut *tx,&app,telegram::ADMIN,"collaborator_revoked",json!({
        "repo":format!("{owner}/{name}"),"actor":owner,"username":&username}),None).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn inbox(State(app): State<App>, headers: HeaderMap) -> Result<impl IntoResponse> {
    let username = session_actor(&app, &headers).await?;
    let items: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('owner',owner,'name',name,'role',role,'invite_id',invite_id)
         FROM repo_collaborators WHERE username=$1 AND NOT accepted ORDER BY owner,name LIMIT 100",
    )
    .bind(username)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({"items":items})))
}

pub(super) async fn accept(
    State(app): State<App>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<Accept>,
) -> Result<StatusCode> {
    let Grant { username, pat } = repo_grant(&app.db, &headers).await?;
    if pat.is_some() || body.invite_id.len() != 32 {
        return Err(MISSING);
    }
    let available: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM repo_collaborators
        WHERE (owner,name,username,invite_id)=($1,$2,$3,$4) AND NOT accepted)",
    )
    .bind(&owner)
    .bind(&name)
    .bind(&username)
    .bind(&body.invite_id)
    .fetch_one(&app.db)
    .await?;
    if !available {
        return Err(MISSING);
    }
    // Repeated accepts must not fill the pool while waiting for a busy repo.
    let _job = app.sync_jobs.try_acquire().map_err(|_| busy())?;
    let mut tx = lock_repo(&app, &owner, &name).await?;
    let current = repo_grant(&mut *tx, &headers).await?;
    if current.pat.is_some() || current.username != username {
        return Err(MISSING);
    }
    let updated = sqlx::query(
        "UPDATE repo_collaborators SET accepted=true
        WHERE (owner,name,username,invite_id)=($1,$2,$3,$4) AND NOT accepted",
    )
    .bind(&owner)
    .bind(&name)
    .bind(&username)
    .bind(&body.invite_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if updated == 0 {
        return Err(MISSING);
    }
    let role: String = sqlx::query_scalar(
        "SELECT role FROM repo_collaborators WHERE (owner,name,username)=($1,$2,$3)",
    )
    .bind(&owner)
    .bind(&name)
    .bind(&username)
    .fetch_one(&mut *tx)
    .await?;
    telegram::enqueue(&mut *tx,&app,telegram::ADMIN,"collaborator_accepted",json!({
        "repo":format!("{owner}/{name}"),"actor":&username,"role":role}),None).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
