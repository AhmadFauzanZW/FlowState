use super::*;

const PREFIX: &str = "flowstate_invite_v1_";
const FORBIDDEN: ApiError = ApiError(
    StatusCode::FORBIDDEN,
    "forbidden",
    "installation administrator required",
);
const UNAVAILABLE: ApiError = ApiError(
    StatusCode::FORBIDDEN,
    "invite_unavailable",
    "account invitation is not available",
);
const CAP: ApiError = ApiError(
    StatusCode::CONFLICT,
    "invite_limit",
    "active invitation limit reached",
);
// Bound concurrent anonymous redemption through lookup, hashing and commit.
// A reverse proxy still needs a request rate policy.
static REDEMPTION_JOBS: Semaphore = Semaphore::const_new(4);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewInvite {
    username: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Redemption {
    username: String,
    password: String,
    invite_code: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Registration {
    username: String,
    password: String,
}

/// Open self-registration: creates an ordinary (non-admin) account with no repo access.
/// Requires a completed installation so it can never pre-empt first-owner setup.
pub(super) async fn register(
    State(app): State<App>,
    Json(body): Json<Registration>,
) -> Result<impl IntoResponse> {
    if !slug(&body.username) || !(12..=256).contains(&body.password.len()) {
        return Err(BAD);
    }
    let _permit = REDEMPTION_JOBS.try_acquire().map_err(|_| busy())?;
    let password_hash = hash_new_password(&app, body.password).await?;
    let mut tx = app.db.begin().await?;
    if lock_admin(&mut tx).await?.is_none() {
        return Err(UNAVAILABLE);
    }
    // A username reserved by a live invitation stays reserved for its invitee.
    let reserved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM account_invites WHERE username=$1 AND expires_at > clock_timestamp())",
    )
    .bind(&body.username)
    .fetch_one(&mut *tx)
    .await?;
    if reserved {
        return Err(CONFLICT);
    }
    let inserted = sqlx::query(
        "INSERT INTO accounts(username,password_hash,id,is_installation_admin) VALUES($1,$2,$3,false) ON CONFLICT (username) DO NOTHING"
    ).bind(&body.username).bind(password_hash).bind(&secret()[..32]).execute(&mut *tx).await?.rows_affected();
    if inserted == 0 {
        return Err(CONFLICT);
    }
    telegram::enqueue(&mut *tx,&app,telegram::ADMIN,"self_registered",
        json!({"username":&body.username}),None).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({"username":body.username}))))
}

pub(super) async fn is_admin(app: &App, username: &str) -> Result<bool> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT is_installation_admin FROM accounts WHERE username=$1",
    )
    .bind(username)
    .fetch_optional(&app.db)
    .await?
    .unwrap_or(false))
}

async fn require_admin(app: &App, headers: &HeaderMap) -> Result<String> {
    let actor = session_actor(app, headers).await?;
    if !is_admin(app, &actor).await? {
        return Err(FORBIDDEN);
    }
    Ok(actor)
}

pub(super) async fn list(State(app): State<App>, headers: HeaderMap) -> Result<impl IntoResponse> {
    require_admin(&app, &headers).await?;
    let items: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('invite_id',invite_id,'username',username,'expires_at',expires_at)
         FROM account_invites WHERE expires_at > statement_timestamp() ORDER BY expires_at,invite_id LIMIT 100"
    ).fetch_all(&app.db).await?;
    Ok(Json(json!({"items":items})))
}

// Serialize issuance (cap and username uniqueness) with redemption. Both acquire
// this row before locking or modifying any invite rows. Revocation only locks an invite.
async fn lock_admin(tx: &mut Transaction<'_, Postgres>) -> Result<Option<String>> {
    sqlx::query("SET LOCAL lock_timeout = '2s'")
        .execute(&mut **tx)
        .await?;
    Ok(sqlx::query_scalar(
        "SELECT username FROM accounts WHERE is_installation_admin FOR NO KEY UPDATE",
    )
    .fetch_optional(&mut **tx)
    .await?)
}

pub(super) async fn create(
    State(app): State<App>,
    headers: HeaderMap,
    Json(body): Json<NewInvite>,
) -> Result<impl IntoResponse> {
    let actor = require_admin(&app, &headers).await?;
    if !slug(&body.username) {
        return Err(BAD);
    }
    let mut tx = app.db.begin().await?;
    if lock_admin(&mut tx).await?.as_deref() != Some(actor.as_str()) {
        return Err(FORBIDDEN);
    }
    sqlx::query("DELETE FROM account_invites WHERE expires_at <= statement_timestamp()")
        .execute(&mut *tx)
        .await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM accounts WHERE username=$1 UNION ALL SELECT 1 FROM account_invites WHERE username=$1)"
    ).bind(&body.username).fetch_one(&mut *tx).await?;
    if exists {
        return Err(CONFLICT);
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM account_invites")
        .fetch_one(&mut *tx)
        .await?;
    if count >= 100 {
        return Err(CAP);
    }
    let code = format!("{PREFIX}{}", secret());
    let id = secret();
    let invite: Value = sqlx::query_scalar(
        "INSERT INTO account_invites(invite_id,username,hash,expires_at) VALUES($1,$2,$3,clock_timestamp()+interval '24 hours')
         RETURNING jsonb_build_object('invite_id',invite_id,'username',username,'expires_at',expires_at)"
    ).bind(&id[..32]).bind(&body.username).bind(Sha256::digest(code.as_bytes()).to_vec()).fetch_one(&mut *tx).await?;
    telegram::enqueue(&mut *tx,&app,telegram::ADMIN,"account_invite_created",
        json!({"actor":&actor,"username":&body.username}),None).await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"invite":invite,"invite_code":code})),
    ))
}

pub(super) async fn revoke(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    require_admin(&app, &headers).await?;
    if id.len() != 32
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(MISSING);
    }
    let affected = sqlx::query("DELETE FROM account_invites WHERE invite_id=$1")
        .bind(id)
        .execute(&app.db)
        .await?
        .rows_affected();
    if affected == 0 {
        return Err(MISSING);
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn redeem(
    State(app): State<App>,
    Json(body): Json<Redemption>,
) -> Result<impl IntoResponse> {
    if !slug(&body.username) || !(12..=256).contains(&body.password.len()) {
        return Err(BAD);
    }
    let suffix = body.invite_code.strip_prefix(PREFIX).ok_or(UNAVAILABLE)?;
    if bootstrap_digest(suffix).is_none() {
        return Err(UNAVAILABLE);
    }
    let digest = Sha256::digest(body.invite_code.as_bytes()).to_vec();
    let _permit = REDEMPTION_JOBS.try_acquire().map_err(|_| busy())?;
    let eligible: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM account_invites WHERE hash=$1 AND username=$2 AND expires_at > statement_timestamp())
         AND EXISTS(SELECT 1 FROM accounts WHERE is_installation_admin)"
    ).bind(&digest).bind(&body.username).fetch_one(&app.db).await?;
    if !eligible {
        return Err(UNAVAILABLE);
    }
    let password_hash = hash_new_password(&app, body.password).await?;
    let mut tx = app.db.begin().await?;
    if lock_admin(&mut tx).await?.is_none() {
        return Err(UNAVAILABLE);
    }
    let id: String = sqlx::query_scalar(
        "SELECT invite_id FROM account_invites WHERE hash=$1 AND username=$2 FOR UPDATE",
    )
    .bind(&digest)
    .bind(&body.username)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(UNAVAILABLE)?;
    // Check expiry in a new statement after the row lock, not using transaction-start time.
    let deleted = sqlx::query(
        "DELETE FROM account_invites WHERE invite_id=$1 AND expires_at > clock_timestamp()",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if deleted == 0 {
        return Err(UNAVAILABLE);
    }
    let inserted = sqlx::query(
        "INSERT INTO accounts(username,password_hash,id,is_installation_admin) VALUES($1,$2,$3,false) ON CONFLICT (username) DO NOTHING"
    ).bind(&body.username).bind(password_hash).bind(&secret()[..32]).execute(&mut *tx).await?.rows_affected();
    if inserted == 0 {
        return Err(UNAVAILABLE);
    }
    telegram::enqueue(&mut *tx,&app,telegram::ADMIN,"account_invite_redeemed",
        json!({"username":&body.username}),None).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({"username":body.username}))))
}
