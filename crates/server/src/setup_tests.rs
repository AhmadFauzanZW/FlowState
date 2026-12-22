//! Every database test creates its own native PostgreSQL cluster in the OS temp directory.
//! Requires initdb and pg_ctl on PATH. Never reads DATABASE_URL or existing PG services.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};
use tower::ServiceExt;

pub(super) struct Cluster {
    root: PathBuf,
}
impl Cluster {
    pub(super) async fn new() -> (Self, PgPool) {
        let (cluster, db) = Self::unmigrated().await;
        sqlx::migrate!()
            .run(&db)
            .await
            .expect("migrate disposable PostgreSQL");
        (cluster, db)
    }

    pub(super) async fn unmigrated() -> (Self, PgPool) {
        let root = std::env::temp_dir().join(format!("flowstate-setup-test-{}", secret()));
        std::fs::create_dir(&root).expect("create disposable cluster directory");
        let cluster = Self { root };
        let output = Command::new("initdb")
            .arg("-D")
            .arg(cluster.root.join("data"))
            .args([
                "-U",
                "flowstate_test",
                "--auth=trust",
                "--no-locale",
                "-E",
                "UTF8",
            ])
            .output()
            .expect("initdb must be on PATH");
        assert!(output.status.success(), "disposable initdb failed");
        let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = reservation.local_addr().unwrap().port();
        drop(reservation);
        // Explicit null stdio avoids inherited pipe handles keeping output() alive on Windows.
        let log = cluster.root.join("postgres.log");
        let options = if cfg!(windows) {
            format!("-h 127.0.0.1 -p {port}")
        } else {
            format!("-h 127.0.0.1 -p {port} -c unix_socket_directories=''")
        };
        let status = Command::new("pg_ctl")
            .arg("-D")
            .arg(cluster.root.join("data"))
            .arg("-l")
            .arg(&log)
            .args(["-o", &options, "-w", "start"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("pg_ctl must be on PATH");
        assert!(status.success(), "disposable PostgreSQL start failed: {}", std::fs::read_to_string(&log).unwrap_or_default());
        let db = PgPoolOptions::new()
            .max_connections(10)
            .connect(&format!(
                "postgres://flowstate_test@127.0.0.1:{port}/postgres"
            ))
            .await
            .expect("connect disposable PostgreSQL");
        (cluster, db)
    }
}
impl Drop for Cluster {
    fn drop(&mut self) {
        let status = Command::new("pg_ctl")
            .arg("-D")
            .arg(self.root.join("data"))
            .args(["-m", "immediate", "-w", "stop"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !status.is_ok_and(|s| s.success()) {
            eprintln!("disposable PostgreSQL shutdown failed");
        }
        // Retain the unique disposable directory for inspection; no recursive path deletion.
    }
}
fn test_app(db: PgPool, operator_secret: &str) -> Router {
    app_router(App {
        db,
        password_jobs: Arc::new(Semaphore::new(4)),
        sync_jobs: Arc::new(Semaphore::new(4)),
        release_downloads: Arc::new(Semaphore::new(4)),
        releases_dir: None,
        bootstrap_hash: bootstrap_digest(operator_secret),
    })
}
fn setup_request(values: &[&str], username: &str) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/v1/setup")
        .header("content-type", "application/json");
    for value in values {
        request = request.header(BOOTSTRAP_HEADER, *value);
    }
    request
        .body(Body::from(
            json!({"username":username,"password":"disposable-test-password"}).to_string(),
        ))
        .unwrap()
}
async fn account_count(db: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM accounts")
        .fetch_one(db)
        .await
        .unwrap()
}
async fn response_json(response: Response, status: StatusCode) -> Value {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()["cache-control"], "no-store");
    serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap()
}
#[tokio::test]
async fn missing_bootstrap_cannot_claim_empty_instance() {
    let (_cluster, db) = Cluster::new().await;
    let response = test_app(db.clone(), &secret())
        .oneshot(setup_request(&[], "intruder"))
        .await
        .unwrap();
    response_json(response, StatusCode::FORBIDDEN).await;
    assert_eq!(account_count(&db).await, 0);
    db.close().await;
}
#[tokio::test]
async fn only_operator_can_setup_and_initialized_instance_stays_closed() {
    let (_cluster, db) = Cluster::new().await;
    let operator_secret = secret();
    let wrong = secret();
    let app = test_app(db.clone(), &operator_secret);
    let malformed = "A".repeat(64);
    let values = [
        vec![],
        vec![wrong.as_str()],
        vec![""],
        vec!["short"],
        vec![malformed.as_str()],
        vec![operator_secret.as_str(), operator_secret.as_str()],
    ];
    let mut rejection = None;
    for headers in &values {
        let response = app
            .clone()
            .oneshot(setup_request(headers, "intruder"))
            .await
            .unwrap();
        let body = response_json(response, StatusCode::FORBIDDEN).await;
        if let Some(expected) = &rejection {
            assert_eq!(&body, expected);
        }
        rejection = Some(body);
        assert_eq!(account_count(&db).await, 0);
    }
    let response = app
        .clone()
        .oneshot(setup_request(&[&operator_secret], "owner"))
        .await
        .unwrap();
    assert_eq!(
        response_json(response, StatusCode::CREATED).await,
        json!({"username":"owner"})
    );
    let before: (String, String, String) =
        sqlx::query_as("SELECT username,id,password_hash FROM accounts")
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(
        Argon2::default()
            .verify_password(
                b"disposable-test-password",
                &PasswordHash::new(&before.2).unwrap()
            )
            .is_ok()
    );
    for headers in [vec![], vec![wrong.as_str()], vec![operator_secret.as_str()]] {
        let response = app
            .clone()
            .oneshot(setup_request(&headers, "second"))
            .await
            .unwrap();
        response_json(response, StatusCode::CONFLICT).await;
        assert_eq!(account_count(&db).await, 1);
    }
    let after: (String, String, String) =
        sqlx::query_as("SELECT username,id,password_hash FROM accounts")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(before, after);
    // Restart without a configured secret is allowed once initialized, but setup remains closed.
    let restarted = prepare_app(db.clone(), None)
        .await
        .ok()
        .expect("initialized restart");
    response_json(
        app_router(restarted)
            .oneshot(setup_request(&[&operator_secret], "second"))
            .await
            .unwrap(),
        StatusCode::CONFLICT,
    )
    .await;
    db.close().await;
}
#[tokio::test]
async fn two_authorized_attempts_reach_database_lock_but_only_one_wins() {
    let (_cluster, db) = Cluster::new().await;
    let operator_secret = secret();
    let app = test_app(db.clone(), &operator_secret);
    let mut blocker = db.begin().await.unwrap();
    sqlx::query("LOCK TABLE accounts IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let mut jobs = Vec::new();
    for name in ["owner_a", "owner_b"] {
        let (app, barrier, key) = (app.clone(), barrier.clone(), operator_secret.clone());
        jobs.push(tokio::spawn(async move {
            barrier.wait().await;
            app.oneshot(setup_request(&[&key], name)).await.unwrap()
        }));
    }
    barrier.wait().await;
    // Observe both actual transactions waiting at the lock, not timing-dependent sleeps.
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let waiting: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND query='LOCK TABLE accounts IN SHARE ROW EXCLUSIVE MODE'")
                .fetch_one(&db).await.unwrap();
            if waiting == 2 { break; }
            tokio::task::yield_now().await;
        }
    }).await.expect("both setup transactions must reach the database lock");
    blocker.commit().await.unwrap();
    let mut statuses = Vec::new();
    for job in jobs {
        let response = job.await.unwrap();
        let status = response.status();
        response_json(response, status).await;
        statuses.push(status.as_u16());
    }
    statuses.sort();
    assert_eq!(statuses, [201, 409]);
    assert_eq!(account_count(&db).await, 1);
    db.close().await;
}
#[tokio::test]
async fn empty_database_requires_secret_and_database_failure_is_closed() {
    let (_cluster, db) = Cluster::new().await;
    assert!(prepare_app(db.clone(), None).await.is_err());
    // Defense in depth if accounts become empty after an initialized restart without config.
    response_json(
        test_app(db.clone(), "")
            .oneshot(setup_request(&[&secret()], "intruder"))
            .await
            .unwrap(),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(account_count(&db).await, 0);
    assert!(
        prepare_app(db.clone(), bootstrap_digest(&secret()))
            .await
            .is_ok()
    );
    let app = test_app(db.clone(), &secret());
    db.close().await;
    assert!(prepare_app(db, bootstrap_digest(&secret())).await.is_err());
    response_json(
        app.oneshot(setup_request(&[], "intruder")).await.unwrap(),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
    .await;
}
#[test]
fn malformed_configuration_never_becomes_optional_or_leaks_its_value() {
    assert!(
        bootstrap_config(Err(std::env::VarError::NotPresent))
            .unwrap()
            .is_none()
    );
    assert!(bootstrap_config(Ok(secret())).unwrap().is_some());
    for value in [
        String::new(),
        "x".repeat(64),
        "A".repeat(64),
        "0".repeat(63),
        "0".repeat(65),
        format!(" {}", secret()),
        format!("{}\n", secret()),
    ] {
        assert!(matches!(
            bootstrap_config(Ok(value)),
            Err("invalid FORGE_BOOTSTRAP_SECRET configuration")
        ));
    }
    assert!(
        bootstrap_config(Err(std::env::VarError::NotUnicode(
            std::ffi::OsString::from("opaque")
        )))
        .is_err()
    );
}
#[tokio::test]
async fn unauthorized_setup_precedes_password_work_and_validation_is_preserved() {
    let (_cluster, db) = Cluster::new().await;
    let key = secret();
    let app = App {
        db: db.clone(),
        bootstrap_hash: bootstrap_digest(&key),
        password_jobs: Arc::new(Semaphore::new(0)),
        sync_jobs: Arc::new(Semaphore::new(4)),
        release_downloads: Arc::new(Semaphore::new(4)),
        releases_dir: None,
    };
    let router = app_router(app);
    response_json(
        router
            .clone()
            .oneshot(setup_request(&[], "bad/slug"))
            .await
            .unwrap(),
        StatusCode::FORBIDDEN,
    )
    .await;
    response_json(
        router
            .clone()
            .oneshot(setup_request(&[&key], "bad/slug"))
            .await
            .unwrap(),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let mut short_password = setup_request(&[&key], "owner");
    *short_password.body_mut() =
        Body::from(json!({"username":"owner", "password":"short"}).to_string());
    response_json(
        router.clone().oneshot(short_password).await.unwrap(),
        StatusCode::BAD_REQUEST,
    )
    .await;
    response_json(
        router
            .clone()
            .oneshot(setup_request(&[&key], "owner"))
            .await
            .unwrap(),
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;
    let malformed = Request::builder()
        .method("POST")
        .uri("/api/v1/setup")
        .header("content-type", "application/json")
        .body(Body::from("{"))
        .unwrap();
    let response = router.oneshot(malformed).await.unwrap();
    assert!(response.status().is_client_error());
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(account_count(&db).await, 0);
    db.close().await;
}
