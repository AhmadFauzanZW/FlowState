use super::*;
use crate::setup_tests::Cluster;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use tower::ServiceExt;

const INVITES: &str = "/api/v1/account-invites";
const PASSWORD: &str = "synthetic-test-password";

async fn legacy_schema(db: &PgPool) {
    sqlx::raw_sql(include_str!("../migrations/0001_schema.sql"))
        .execute(db)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../migrations/0002_personal_tokens.sql"))
        .execute(db)
        .await
        .unwrap();
}

#[tokio::test]
async fn migration_promotes_the_single_legacy_account_and_invalidates_sessions() {
    let (_cluster, db) = Cluster::unmigrated().await;
    legacy_schema(&db).await;
    sqlx::query("INSERT INTO accounts VALUES('owner','legacy-id','test-hash');")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO credentials VALUES($1,'owner',now()+interval '1 day')")
        .bind(vec![1_u8; 32])
        .execute(&db)
        .await
        .unwrap();
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0003_account_invites.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT is_installation_admin FROM accounts WHERE username='owner'"
        )
        .fetch_one(&db)
        .await
        .unwrap()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM credentials")
            .fetch_one(&db)
            .await
            .unwrap(),
        0
    );
    assert!(prepare_app(db.clone(), None).await.is_ok());
    sqlx::query("UPDATE accounts SET is_installation_admin=false")
        .execute(&db)
        .await
        .unwrap();
    assert!(prepare_app(db.clone(), None).await.is_err());
    db.close().await;
}

#[tokio::test]
async fn migration_does_not_choose_from_multiple_legacy_accounts() {
    let (_cluster, db) = Cluster::unmigrated().await;
    legacy_schema(&db).await;
    sqlx::query("INSERT INTO accounts VALUES('owner','legacy-id','test-hash'),('other','legacy-id2','test-hash')")
        .execute(&db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let error = sqlx::raw_sql(include_str!("../migrations/0003_account_invites.sql"))
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("requires at most one existing account")
    );
    tx.rollback().await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM accounts")
            .fetch_one(&db)
            .await
            .unwrap(),
        2
    );
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT to_regclass('account_invites') IS NOT NULL")
            .fetch_one(&db)
            .await
            .unwrap()
    );
    db.close().await;
}

async fn call(
    router: &Router,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: Value,
) -> Response {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    let req = if let Some(bearer) = bearer {
        req.header("authorization", format!("Bearer {bearer}"))
    } else {
        req
    };
    router
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
}

async fn json_at(response: Response, status: StatusCode) -> Value {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()["cache-control"], "no-store");
    serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap()
}

async fn login(router: &Router, username: &str) -> String {
    let response = call(
        router,
        "POST",
        "/api/v1/session",
        None,
        json!({"username":username,"password":PASSWORD}),
    )
    .await;
    json_at(response, StatusCode::OK).await["token"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn issue(router: &Router, admin: &str, username: &str) -> Value {
    json_at(
        call(
            router,
            "POST",
            INVITES,
            Some(admin),
            json!({"username":username}),
        )
        .await,
        StatusCode::CREATED,
    )
    .await
}

async fn redeem(router: &Router, username: &str, invitation: &Value) -> Response {
    call(
        router,
        "POST",
        "/api/v1/account-invites/redeem",
        None,
        json!({"username":username,"password":PASSWORD,"invite_code":invitation["invite_code"]}),
    )
    .await
}

#[tokio::test]
async fn closed_invitation_flow_preserves_account_and_repo_boundaries() {
    let (_cluster, db) = Cluster::new().await;
    let operator = secret();
    let router = app_router(
        prepare_app(db.clone(), bootstrap_digest(&operator))
            .await
            .unwrap(),
    );
    let setup = Request::post("/api/v1/setup")
        .header("content-type", "application/json")
        .header(BOOTSTRAP_HEADER, operator)
        .body(Body::from(
            json!({"username":"owner","password":PASSWORD}).to_string(),
        ))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(setup).await.unwrap().status(),
        StatusCode::CREATED
    );
    let admin = login(&router, "owner").await;
    let me = json_at(
        call(&router, "GET", "/api/v1/me", Some(&admin), Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(me["can_manage_account_invites"], true);
    assert_eq!(
        call(&router, "POST", INVITES, None, json!({"username":"member"}))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let oversized = call(
        &router,
        "POST",
        INVITES,
        Some(&admin),
        json!({"username":"a".repeat(4096)}),
    )
    .await;
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(oversized.headers()["cache-control"], "no-store");
    let invite = issue(&router, &admin, "member").await;
    let active = json_at(
        call(&router, "GET", INVITES, Some(&admin), Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(active, json!({"items":[invite["invite"]]}));
    assert_eq!(
        call(
            &router,
            "POST",
            INVITES,
            Some(&admin),
            json!({"username":"member"})
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    let denied = json_at(
        redeem(&router, "other", &invite).await,
        StatusCode::FORBIDDEN,
    )
    .await;
    let (left, right) = tokio::join!(
        redeem(&router, "member", &invite),
        redeem(&router, "member", &invite)
    );
    let mut statuses = [left.status(), right.status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::FORBIDDEN]);
    assert_eq!(
        json_at(
            redeem(&router, "member", &invite).await,
            StatusCode::FORBIDDEN
        )
        .await,
        denied
    );
    let member = login(&router, "member").await;
    let me = json_at(
        call(&router, "GET", "/api/v1/me", Some(&member), Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(me["can_manage_account_invites"], false);
    for (method, path, body) in [
        ("GET", INVITES.to_owned(), Value::Null),
        ("POST", INVITES.to_owned(), json!({"username":"another"})),
        (
            "DELETE",
            format!(
                "{INVITES}/{}",
                invite["invite"]["invite_id"].as_str().unwrap()
            ),
            Value::Null,
        ),
    ] {
        assert_eq!(
            call(&router, method, &path, Some(&member), body)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        call(
            &router,
            "POST",
            "/api/v1/repos",
            Some(&admin),
            json!({"name":"private"})
        )
        .await
        .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        call(
            &router,
            "GET",
            "/api/v1/repos/owner/private/refs",
            Some(&member),
            Value::Null
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    db.close().await;
}

#[tokio::test]
async fn revocation_expiry_and_pat_are_not_invitation_authority() {
    let (_cluster, db) = Cluster::new().await;
    let operator = secret();
    let router = app_router(
        prepare_app(db.clone(), bootstrap_digest(&operator))
            .await
            .unwrap(),
    );
    let setup = Request::post("/api/v1/setup")
        .header("content-type", "application/json")
        .header(BOOTSTRAP_HEADER, operator)
        .body(Body::from(
            json!({"username":"owner","password":PASSWORD}).to_string(),
        ))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(setup).await.unwrap().status(),
        StatusCode::CREATED
    );
    let admin = login(&router, "owner").await;
    assert_eq!(
        call(
            &router,
            "POST",
            "/api/v1/repos",
            Some(&admin),
            json!({"name":"private"})
        )
        .await
        .status(),
        StatusCode::CREATED
    );
    let pat = json_at(call(&router,"POST","/api/v1/tokens",Some(&admin),json!({"name":"fixture","scopes":["repo:write"],"repositories":["owner/private"],"expires_in_days":1})).await,StatusCode::CREATED).await;
    assert_eq!(
        call(
            &router,
            "GET",
            INVITES,
            pat["token_value"].as_str(),
            Value::Null
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    let me = json_at(
        call(
            &router,
            "GET",
            "/api/v1/me",
            pat["token_value"].as_str(),
            Value::Null,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(me["can_manage_account_invites"], false);
    let revoked = issue(&router, &admin, "revoked").await;
    let path = format!(
        "{INVITES}/{}",
        revoked["invite"]["invite_id"].as_str().unwrap()
    );
    let response = call(&router, "DELETE", &path, Some(&admin), Value::Null).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(
        call(&router, "DELETE", &path, Some(&admin), Value::Null)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let denied = json_at(
        redeem(&router, "revoked", &revoked).await,
        StatusCode::FORBIDDEN,
    )
    .await;
    let expired = issue(&router, &admin, "expired").await;
    sqlx::query("UPDATE account_invites SET expires_at=clock_timestamp()-interval '1 minute' WHERE username='expired'").execute(&db).await.unwrap();
    assert_eq!(
        json_at(
            redeem(&router, "expired", &expired).await,
            StatusCode::FORBIDDEN
        )
        .await,
        denied
    );
    let replacement = issue(&router, &admin, "expired").await;
    assert_ne!(
        replacement["invite"]["invite_id"],
        expired["invite"]["invite_id"]
    );
    assert_eq!(
        redeem(&router, "expired", &expired).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        redeem(&router, "expired", &replacement).await.status(),
        StatusCode::CREATED
    );
    db.close().await;
}

#[tokio::test]
async fn open_registration_creates_ordinary_accounts_only_after_setup() {
    let (_cluster, db) = Cluster::new().await;
    let operator = secret();
    let router = app_router(
        prepare_app(db.clone(), bootstrap_digest(&operator))
            .await
            .unwrap(),
    );
    const REGISTER: &str = "/api/v1/register";
    // Before setup: refused, and setup is not pre-empted.
    let early = call(&router, "POST", REGISTER, None, json!({"username":"early","password":PASSWORD})).await;
    assert_eq!(early.status(), StatusCode::FORBIDDEN);
    let setup = Request::post("/api/v1/setup")
        .header("content-type", "application/json")
        .header(BOOTSTRAP_HEADER, operator)
        .body(Body::from(json!({"username":"owner","password":PASSWORD}).to_string()))
        .unwrap();
    assert_eq!(router.clone().oneshot(setup).await.unwrap().status(), StatusCode::CREATED);
    let admin = login(&router, "owner").await;

    // Validation.
    assert_eq!(call(&router, "POST", REGISTER, None, json!({"username":"short","password":"x"})).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(call(&router, "POST", REGISTER, None, json!({"username":"Bad Name","password":PASSWORD})).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(call(&router, "POST", REGISTER, None, json!({"username":"x","password":PASSWORD,"admin":true})).await.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // Success creates a non-admin account with no repos.
    json_at(call(&router, "POST", REGISTER, None, json!({"username":"member","password":PASSWORD})).await, StatusCode::CREATED).await;
    let member = login(&router, "member").await;
    let me = json_at(call(&router, "GET", "/api/v1/me", Some(&member), Value::Null).await, StatusCode::OK).await;
    assert_eq!(me["can_manage_account_invites"], false);
    assert_eq!(call(&router, "GET", INVITES, Some(&member), Value::Null).await.status(), StatusCode::FORBIDDEN);

    // Existing usernames (including the admin) and invite-reserved usernames conflict.
    assert_eq!(call(&router, "POST", REGISTER, None, json!({"username":"member","password":PASSWORD})).await.status(), StatusCode::CONFLICT);
    assert_eq!(call(&router, "POST", REGISTER, None, json!({"username":"owner","password":PASSWORD})).await.status(), StatusCode::CONFLICT);
    let invitation = issue(&router, &admin, "reserved").await;
    assert_eq!(call(&router, "POST", REGISTER, None, json!({"username":"reserved","password":PASSWORD})).await.status(), StatusCode::CONFLICT);
    assert_eq!(redeem(&router, "reserved", &invitation).await.status(), StatusCode::CREATED);
    db.close().await;
}
