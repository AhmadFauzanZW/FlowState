//! Corruption is injected only into a new disposable native PostgreSQL cluster.
//! No DATABASE_URL, pre-existing database, or object-format changes are involved.
use super::setup_tests::Cluster;
use super::*;
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use tower::ServiceExt;

const AUTHOR: &str = "11111111111111111111111111111111";

async fn seed(db: &PgPool) {
    for (owner, id) in [
        ("owner", AUTHOR),
        ("other", "22222222222222222222222222222222"),
    ] {
        sqlx::query("INSERT INTO accounts(username,id,password_hash) VALUES($1,$2,'unused')")
            .bind(owner)
            .bind(id)
            .execute(db)
            .await
            .unwrap();
        for name in ["repo", "elsewhere"] {
            sqlx::query("INSERT INTO repositories(owner,name) VALUES($1,$2)")
                .bind(owner)
                .bind(name)
                .execute(db)
                .await
                .unwrap();
        }
    }
}

async fn put(db: &PgPool, owner: &str, name: &str, id: &str, payload: Value) {
    sqlx::query("INSERT INTO objects(owner,name,id,payload) VALUES($1,$2,$3,$4) ON CONFLICT(owner,name,id) DO UPDATE SET payload=EXCLUDED.payload")
        .bind(owner).bind(name).bind(id).bind(payload).execute(db).await.unwrap();
}

async fn store(db: &PgPool, record: &ObjectRecord) {
    put(db, "owner", "repo", &record.id, json!(record)).await;
}

fn commit(tree: &ObjectRecord, parents: Vec<String>, message: &str) -> ObjectRecord {
    Object::Commit(Commit {
        tree: tree.id.clone(),
        parents,
        author_id: AUTHOR.into(),
        username: "owner".into(),
        display_name: "owner".into(),
        timestamp: 1,
        message: message.into(),
    })
    .record()
    .unwrap()
}

fn assert_internal<T>(result: Result<T>) {
    match result {
        Err(error) => {
            assert_eq!(error.0, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(error.1, "internal_error");
            assert_eq!(error.2, "operation failed");
        }
        Ok(_) => panic!("stored row identity mismatch must fail closed"),
    }
}

#[tokio::test]
async fn lookup_rejects_self_consistent_different_object_at_requested_key() {
    let (_cluster, db) = Cluster::new().await;
    seed(&db).await;
    let requested = Object::Blob(b"requested".to_vec()).record().unwrap();
    let substituted = Object::Blob(b"different valid object".to_vec())
        .record()
        .unwrap();
    assert_ne!(requested.id, substituted.id);
    assert!(
        substituted.decode().is_ok(),
        "fixture must have a valid self-hash"
    );
    put(&db, "owner", "repo", &requested.id, json!(substituted)).await;
    let mut tx = db.begin().await.unwrap();
    assert_internal(read_object(&mut tx, "owner", "repo", &requested.id).await);
    tx.rollback().await.unwrap();
    db.close().await;
}

#[tokio::test]
async fn lookup_preserves_valid_records_missing_rows_scope_and_decode_validation() {
    let (_cluster, db) = Cluster::new().await;
    seed(&db).await;
    let blob = Object::Blob(b"fixture".to_vec()).record().unwrap();
    let tree = Object::Tree(BTreeMap::from([("file.txt".into(), blob.id.clone())]))
        .record()
        .unwrap();
    let head = commit(&tree, vec![], "root");
    for record in [&blob, &tree, &head] {
        store(&db, record).await;
        let mut tx = db.begin().await.unwrap();
        let actual = read_object(&mut tx, "owner", "repo", &record.id)
            .await
            .ok()
            .unwrap()
            .unwrap();
        assert_eq!(json!(actual), json!(record));
        assert!(actual.decode().is_ok());
        tx.rollback().await.unwrap();
    }
    // Owner and repository are both part of the lookup; neither is a fallback.
    let isolated = Object::Blob(b"isolated".to_vec()).record().unwrap();
    for (owner, name) in [("other", "repo"), ("owner", "elsewhere")] {
        put(&db, owner, name, &isolated.id, json!(isolated)).await;
    }
    let mut tx = db.begin().await.unwrap();
    assert!(read_object(&mut tx, "owner", "repo", &isolated.id)
        .await
        .ok()
        .unwrap()
        .is_none());
    assert!(read_object(&mut tx, "owner", "repo", &"0".repeat(64))
        .await
        .ok()
        .unwrap()
        .is_none());
    assert!(read_commit(&mut tx, "owner", "repo", &"0".repeat(64))
        .await
        .is_err());
    assert!(read_tree(&mut tx, "owner", "repo", &tree.id).await.is_ok());
    assert!(read_commit(&mut tx, "owner", "repo", &head.id)
        .await
        .is_ok());
    tx.rollback().await.unwrap();

    let mut embedded_only = json!(blob);
    embedded_only["id"] = json!(isolated.id);
    let malformed = json!({"id": blob.id, "kind": "blob"});
    for payload in [embedded_only, malformed] {
        put(&db, "owner", "repo", &blob.id, payload).await;
        let mut tx = db.begin().await.unwrap();
        assert_internal(read_object(&mut tx, "owner", "repo", &blob.id).await);
        tx.rollback().await.unwrap();
    }
    // Matching ID is not a substitute for the consumer's canonical/hash checks.
    for data in ["%%%", tree.data.as_str()] {
        let mut corrupt = json!(head);
        corrupt["data"] = json!(data);
        put(&db, "owner", "repo", &head.id, corrupt).await;
        let mut tx = db.begin().await.unwrap();
        let record = read_object(&mut tx, "owner", "repo", &head.id)
            .await
            .ok()
            .unwrap()
            .unwrap();
        assert!(record.decode().is_err());
        assert_internal(read_commit(&mut tx, "owner", "repo", &head.id).await);
        tx.rollback().await.unwrap();
    }
    db.close().await;
}

async fn request(
    app: &Router,
    token: Option<&str>,
    method: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("/api/v1/repos/{path}"))
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let value = serde_json::from_slice(
        &to_bytes(response.into_body(), 17 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    (status, value)
}

// Full fixture state, not only counts: failed push/merge must not replace payloads,
// add objects, move refs, or mark the PR merged.
async fn manifest(db: &PgPool) -> Value {
    sqlx::query_scalar("SELECT jsonb_build_object('objects',(SELECT jsonb_agg(to_jsonb(o) ORDER BY owner,name,id) FROM objects o),'refs',(SELECT jsonb_agg(to_jsonb(r) ORDER BY owner,name,branch) FROM refs r),'prs',(SELECT jsonb_agg(to_jsonb(p) ORDER BY owner,name,number) FROM pull_requests p))")
        .fetch_one(db).await.unwrap()
}

#[tokio::test]
async fn consumers_reject_substituted_graph_objects_without_leak_or_mutation() {
    let (_cluster, db) = Cluster::new().await;
    seed(&db).await;
    let token = format!("{SESSION_PREFIX}{}", secret());
    sqlx::query("INSERT INTO credentials(hash,username,expires_at) VALUES($1,'owner',now()+interval '1 hour')")
        .bind(Sha256::digest(token.as_bytes()).to_vec()).execute(&db).await.unwrap();
    let other_token = format!("{SESSION_PREFIX}{}", secret());
    sqlx::query("INSERT INTO credentials(hash,username,expires_at) VALUES($1,'other',now()+interval '1 hour')")
        .bind(Sha256::digest(other_token.as_bytes()).to_vec()).execute(&db).await.unwrap();
    let app = app_router(App {
        db: db.clone(),
        password_jobs: Arc::new(Semaphore::new(4)),
        sync_jobs: Arc::new(Semaphore::new(4)),
        release_downloads: Arc::new(Semaphore::new(4)),
        releases_dir: None,
        bootstrap_hash: None,
    });
    let base_tree = Object::Tree(BTreeMap::new()).record().unwrap();
    let base = commit(&base_tree, vec![], "base");
    let blob = Object::Blob(b"source fixture".to_vec()).record().unwrap();
    let source_tree = Object::Tree(BTreeMap::from([("source.txt".into(), blob.id.clone())]))
        .record()
        .unwrap();
    let source = commit(&source_tree, vec![base.id.clone()], "source");
    let target_blob = Object::Blob(b"target fixture".to_vec()).record().unwrap();
    let target_tree = Object::Tree(BTreeMap::from([(
        "target.txt".into(),
        target_blob.id.clone(),
    )]))
    .record()
    .unwrap();
    let target = commit(&target_tree, vec![base.id.clone()], "target");
    for record in [
        &base_tree,
        &base,
        &blob,
        &source_tree,
        &source,
        &target_blob,
        &target_tree,
        &target,
    ] {
        store(&db, record).await;
    }
    for (branch, head) in [("main", &target.id), ("feature", &source.id)] {
        sqlx::query("INSERT INTO refs(owner,name,branch,head) VALUES('owner','repo',$1,$2)")
            .bind(branch)
            .bind(head)
            .execute(&db)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO pull_requests(owner,name,number,source,target,title) VALUES('owner','repo',1,'feature','main','fixture')")
        .execute(&db).await.unwrap();

    let reads = [
        (
            "POST",
            "owner/repo/sync/fetch",
            json!({"wants":["feature"],"have":[]}),
        ),
        ("GET", "owner/repo/browse?ref=feature", Value::Null),
        (
            "GET",
            "owner/repo/blob?ref=feature&path=source.txt",
            Value::Null,
        ),
        ("GET", "owner/repo/prs/1", Value::Null),
    ];
    for (method, path, body) in &reads {
        let (status, value) = request(&app, Some(&token), method, path, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "positive {path}");
        if path.contains("/blob?") {
            assert_eq!(value["preview"]["content"], "source fixture");
        }
        if path.ends_with("/sync/fetch") {
            assert_eq!(value["objects"].as_array().unwrap().len(), 5);
        }
    }
    let replacement_blob = Object::Blob(b"different fixture".to_vec())
        .record()
        .unwrap();
    let replacement_tree = Object::Tree(BTreeMap::from([(
        "wrong.txt".into(),
        replacement_blob.id.clone(),
    )]))
    .record()
    .unwrap();
    let replacement_commit = commit(&base_tree, vec![], "different commit");
    let generic = json!({"error":{"code":"internal_error","message":"operation failed"}});
    // Source commit/tree/blob plus base commit exercise browser, preview, sync,
    // PR show, merge ancestry and divergent-merge tree reads where applicable.
    for (original, replacement, graph_level) in [
        (&source, &replacement_commit, "commit"),
        (&source_tree, &replacement_tree, "tree"),
        (&blob, &replacement_blob, "blob"),
        (&base, &replacement_commit, "ancestor"),
    ] {
        assert_ne!(original.id, replacement.id);
        assert!(replacement.decode().is_ok());
        put(&db, "owner", "repo", &original.id, json!(replacement)).await;
        let before = manifest(&db).await;
        for (method, path, body) in &reads {
            // Browse/show do not load blob content or traverse commit parents.
            if graph_level == "blob" && !path.contains("/blob?") && !path.ends_with("/sync/fetch") {
                continue;
            }
            if graph_level == "ancestor" && !path.ends_with("/sync/fetch") {
                continue;
            }
            let actual = request(&app, Some(&token), method, path, body.clone()).await;
            assert_eq!(
                actual,
                (StatusCode::INTERNAL_SERVER_ERROR, generic.clone()),
                "{graph_level} {path}"
            );
        }
        let push = json!({"ref":"feature","expected_head":source.id,"new_head":source.id,"objects":[source]});
        assert_eq!(
            request(&app, Some(&token), "POST", "owner/repo/sync/push", push).await,
            (StatusCode::INTERNAL_SERVER_ERROR, generic.clone()),
            "stored corruption must not use incoming fallback"
        );
        if graph_level != "blob" {
            // merge compares trees; it does not read blob contents
            assert_eq!(
                request(
                    &app,
                    Some(&token),
                    "POST",
                    "owner/repo/prs/1/merge",
                    Value::Null
                )
                .await,
                (StatusCode::INTERNAL_SERVER_ERROR, generic.clone()),
                "merge {graph_level}"
            );
        }
        // Handler-valid inaccessible/missing requests keep the identical private404.
        let mut protected = reads.to_vec();
        protected.push((
            "POST",
            "owner/repo/sync/push",
            json!({"ref":"feature","expected_head":source.id,"new_head":source.id,"objects":[]}),
        ));
        protected.push(("POST", "owner/repo/prs/1/merge", Value::Null));
        for (method, path, body) in &protected {
            let denied = request(&app, None, method, path, body.clone()).await;
            let other_denied = request(&app, Some(&other_token), method, path, body.clone()).await;
            assert_eq!(denied, other_denied);
            let absent = request(
                &app,
                Some(&token),
                method,
                &path.replace("owner/repo", "owner/absent"),
                body.clone(),
            )
            .await;
            assert_eq!(denied, absent);
            assert_eq!(
                denied,
                (
                    StatusCode::NOT_FOUND,
                    json!({"error":{"code":"not_found","message":"resource not found"}})
                )
            );
        }
        assert_eq!(
            before,
            manifest(&db).await,
            "failed operations must preserve the complete manifest"
        );
        store(&db, original).await;
    }
    // Positive mutation controls ensure the fixture supports real push and divergent merge.
    let push =
        json!({"ref":"feature","expected_head":source.id,"new_head":source.id,"objects":[source]});
    assert_eq!(
        request(&app, Some(&token), "POST", "owner/repo/sync/push", push)
            .await
            .0,
        StatusCode::OK
    );
    let (status, merged) = request(
        &app,
        Some(&token),
        "POST",
        "owner/repo/prs/1/merge",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let merged_id = merged["merged_head"].as_str().unwrap();
    let mut tx = db.begin().await.unwrap();
    let merged_commit = read_commit(&mut tx, "owner", "repo", merged_id)
        .await
        .ok()
        .unwrap();
    assert_eq!(merged_commit.parents, vec![target.id, source.id]);
    let merged_tree = read_tree(&mut tx, "owner", "repo", &merged_commit.tree)
        .await
        .ok()
        .unwrap();
    assert_eq!(merged_tree.len(), 2);
    tx.rollback().await.unwrap();
    db.close().await;
}

async fn resource_app(db: &PgPool) -> (Router, String) {
    seed(db).await;
    let token = format!("{SESSION_PREFIX}{}", secret());
    sqlx::query("INSERT INTO credentials(hash,username,expires_at) VALUES($1,'owner',now()+interval '1 hour')")
        .bind(Sha256::digest(token.as_bytes()).to_vec()).execute(db).await.unwrap();
    (
        app_router(App {
            db: db.clone(),
            password_jobs: Arc::new(Semaphore::new(4)),
            sync_jobs: Arc::new(Semaphore::new(4)),
            release_downloads: Arc::new(Semaphore::new(4)),
            releases_dir: None,
            bootstrap_hash: None,
        }),
        token,
    )
}

#[tokio::test]
async fn resource_repeated_blob_push_and_have_fetch_reject_without_mutation() {
    let (_cluster, db) = Cluster::new().await;
    let (app, token) = resource_app(&db).await;
    let blob = Object::Blob(vec![7; 10 * 1024 * 1024]).record().unwrap();
    let tree = Object::Tree(
        (0..11)
            .map(|i| (format!("file{i:02}"), blob.id.clone()))
            .collect(),
    )
    .record()
    .unwrap();
    let head = commit(&tree, vec![], "over expanded limit");
    store(&db, &blob).await;
    let before = manifest(&db).await;
    let (status, _) = request(
        &app,
        Some(&token),
        "POST",
        "owner/repo/sync/push",
        json!({"ref":"main","expected_head":null,"new_head":head.id,"objects":[tree,head]}),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(manifest(&db).await, before);
    for record in [&tree, &head] {
        store(&db, record).await;
    }
    sqlx::query("INSERT INTO refs(owner,name,branch,head) VALUES('owner','repo','main',$1)")
        .bind(&head.id)
        .execute(&db)
        .await
        .unwrap();
    let before = manifest(&db).await;
    for (path, body) in [
        (
            "owner/repo/sync/push",
            json!({"ref":"main","expected_head":head.id,"new_head":head.id,"objects":[]}),
        ),
        (
            "owner/repo/sync/fetch",
            json!({"wants":["main"],"have":[blob.id]}),
        ),
    ] {
        let (status, _) = request(&app, Some(&token), "POST", path, body).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{path}");
        assert_eq!(manifest(&db).await, before);
    }
    db.close().await;
}

#[tokio::test]
async fn resource_push_charges_all_supplied_base64_before_persistence() {
    let (_cluster, db) = Cluster::new().await;
    let (app, token) = resource_app(&db).await;
    let mut records = Vec::new();
    let mut paths = BTreeMap::new();
    for i in 0..12u8 {
        let blob = Object::Blob(vec![i; 990_000]).record().unwrap();
        paths.insert(format!("file{i}"), blob.id.clone());
        store(&db, &blob).await; // Already present records still count in transfer.
        records.push(blob);
    }
    let tree = Object::Tree(paths).record().unwrap();
    let head = commit(&tree, vec![], "aggregate");
    records.extend([tree, head.clone()]);
    let before = manifest(&db).await;
    let body = json!({"ref":"main","expected_head":null,"new_head":head.id,"objects":records});
    assert!(body.to_string().len() < 16 * 1024 * 1024);
    let (status, _) = request(
        &app,
        Some(&token),
        "POST",
        "owner/repo/sync/push",
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(manifest(&db).await, before);
    // Legacy stored graph: fetch charges only the records it emits, with the same cap.
    for value in body["objects"].as_array().unwrap() {
        let record: ObjectRecord = serde_json::from_value(value.clone()).unwrap();
        store(&db, &record).await;
    }
    sqlx::query("INSERT INTO refs(owner,name,branch,head) VALUES('owner','repo','main',$1)")
        .bind(&head.id)
        .execute(&db)
        .await
        .unwrap();
    let before = manifest(&db).await;
    let (status, _) = request(
        &app,
        Some(&token),
        "POST",
        "owner/repo/sync/fetch",
        json!({"wants":["main"],"have":[]}),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(manifest(&db).await, before);
    db.close().await;
}

#[tokio::test]
async fn resource_max_blob_roundtrips_and_snapshot_boundary_is_inclusive() {
    let (_cluster, db) = Cluster::new().await;
    let (app, token) = resource_app(&db).await;
    let blob = Object::Blob(vec![9; 10 * 1024 * 1024]).record().unwrap();
    let tree = Object::Tree(
        (0..10)
            .map(|i| (format!("file{i:02}"), blob.id.clone()))
            .collect(),
    )
    .record()
    .unwrap();
    let head = commit(&tree, vec![], "100 MiB inclusive, small metadata");
    let records = json!([blob, tree, head]);
    let (status, _) = request(
        &app,
        Some(&token),
        "POST",
        "owner/repo/sync/push",
        json!({"ref":"main","expected_head":null,"new_head":head.id,"objects":records}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, fetched) = request(
        &app,
        Some(&token),
        "POST",
        "owner/repo/sync/fetch",
        json!({"wants":["main"],"have":[]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let fetched: Vec<ObjectRecord> = serde_json::from_value(fetched["objects"].clone()).unwrap();
    assert_eq!(fetched.len(), 3);
    for record in &fetched {
        assert!(records.as_array().unwrap().contains(&json!(record)));
        assert!(record.decode().is_ok());
    }
    let (status, fetched_have) = request(
        &app,
        Some(&token),
        "POST",
        "owner/repo/sync/fetch",
        json!({"wants":["main"],"have":[blob.id]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched_have["objects"].as_array().unwrap().len(), 2);
    // History totals are not snapshot totals: a second distinct 100 MiB tree is legal.
    let history_tree = Object::Tree(
        (0..10)
            .map(|i| (format!("history{i:02}"), blob.id.clone()))
            .collect(),
    )
    .record()
    .unwrap();
    let history = commit(
        &history_tree,
        vec![head.id.clone()],
        "another independent snapshot",
    );
    let (status, _) = request(&app, Some(&token), "POST", "owner/repo/sync/push",
        json!({"ref":"history","expected_head":null,"new_head":history.id,"objects":[history_tree,history]})).await;
    assert_eq!(status, StatusCode::OK);
    let one = Object::Blob(vec![1]).record().unwrap();
    let Object::Tree(mut paths) = tree.decode().unwrap() else {
        panic!("tree")
    };
    paths.insert("one-more-byte".into(), one.id.clone());
    let over_tree = Object::Tree(paths).record().unwrap();
    let over = commit(&over_tree, vec![head.id.clone()], "100 MiB + 1");
    let before = manifest(&db).await;
    let (status, _) = request(&app, Some(&token), "POST", "owner/repo/sync/push",
        json!({"ref":"main","expected_head":head.id,"new_head":over.id,"objects":[one,over_tree,over]})).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(manifest(&db).await, before);
    // A pruned commit is not an invitation to audit all of its historical trees.
    let (status, fetched) = request(
        &app,
        Some(&token),
        "POST",
        "owner/repo/sync/fetch",
        json!({"wants":["main"],"have":[head.id]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["objects"], json!([]));
    db.close().await;
}

#[tokio::test]
async fn resource_merge_preflight_rejects_expanded_result_and_legacy_fast_forward() {
    let (_cluster, db) = Cluster::new().await;
    let (app, token) = resource_app(&db).await;
    let blob = Object::Blob(vec![3; 10 * 1024 * 1024]).record().unwrap();
    let empty = Object::Tree(BTreeMap::new()).record().unwrap();
    let base = commit(&empty, vec![], "base");
    let source_tree = Object::Tree(
        (0..6)
            .map(|i| (format!("source{i}"), blob.id.clone()))
            .collect(),
    )
    .record()
    .unwrap();
    let target_tree = Object::Tree(
        (0..6)
            .map(|i| (format!("target{i}"), blob.id.clone()))
            .collect(),
    )
    .record()
    .unwrap();
    let source = commit(&source_tree, vec![base.id.clone()], "source");
    let target = commit(&target_tree, vec![base.id.clone()], "target");
    for record in [
        &blob,
        &empty,
        &base,
        &source_tree,
        &target_tree,
        &source,
        &target,
    ] {
        store(&db, record).await;
    }
    for (branch, head) in [("main", &target.id), ("feature", &source.id)] {
        sqlx::query("INSERT INTO refs(owner,name,branch,head) VALUES('owner','repo',$1,$2)")
            .bind(branch)
            .bind(head)
            .execute(&db)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO pull_requests(owner,name,number,source,target,title) VALUES('owner','repo',1,'feature','main','resource fixture')").execute(&db).await.unwrap();
    let before = manifest(&db).await;
    let (status, _) = request(
        &app,
        Some(&token),
        "POST",
        "owner/repo/prs/1/merge",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(manifest(&db).await, before);
    // Authorized disposable legacy injection: result is overlimit even on fast-forward/unborn/no-op.
    let over_tree = Object::Tree(
        (0..11)
            .map(|i| (format!("file{i}"), blob.id.clone()))
            .collect(),
    )
    .record()
    .unwrap();
    let over = commit(&over_tree, vec![target.id.clone()], "legacy");
    store(&db, &over_tree).await;
    store(&db, &over).await;
    sqlx::query("UPDATE refs SET head=$1 WHERE branch='feature'")
        .bind(&over.id)
        .execute(&db)
        .await
        .unwrap();
    for target_head in [Some(&target.id), None, Some(&over.id)] {
        sqlx::query("UPDATE refs SET head=$1 WHERE branch='main'")
            .bind(target_head)
            .execute(&db)
            .await
            .unwrap();
        let before = manifest(&db).await;
        let (status, _) = request(
            &app,
            Some(&token),
            "POST",
            "owner/repo/prs/1/merge",
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(manifest(&db).await, before);
    }
    // Positive production wiring: six + four occurrences merges at exactly 100 MiB.
    let smaller_tree = Object::Tree(
        (0..4)
            .map(|i| (format!("target{i}"), blob.id.clone()))
            .collect(),
    )
    .record()
    .unwrap();
    let smaller = commit(&smaller_tree, vec![base.id.clone()], "smaller target");
    store(&db, &smaller_tree).await;
    store(&db, &smaller).await;
    for (branch, head) in [("main", &smaller.id), ("feature", &source.id)] {
        sqlx::query("UPDATE refs SET head=$1 WHERE branch=$2")
            .bind(head)
            .bind(branch)
            .execute(&db)
            .await
            .unwrap();
    }
    let (status, value) = request(
        &app,
        Some(&token),
        "POST",
        "owner/repo/prs/1/merge",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let merged = value["merged_head"].as_str().unwrap();
    let mut tx = db.begin().await.unwrap();
    let commit = read_commit(&mut tx, "owner", "repo", merged)
        .await
        .ok()
        .unwrap();
    assert_eq!(commit.parents, vec![smaller.id, source.id]);
    assert_eq!(
        read_tree(&mut tx, "owner", "repo", &commit.tree)
            .await
            .ok()
            .unwrap()
            .len(),
        10
    );
    tx.rollback().await.unwrap();
    db.close().await;
}

#[tokio::test]
async fn resource_fetch_validation_cannot_bypass_graph_count_via_have() {
    let (_cluster, db) = Cluster::new().await;
    let (app, token) = resource_app(&db).await;
    let mut paths = BTreeMap::new();
    let mut have = Vec::new();
    let mut tx = db.begin().await.unwrap();
    for i in 0..1000u32 {
        let blob = Object::Blob(i.to_be_bytes().to_vec()).record().unwrap();
        paths.insert(format!("file{i:04}"), blob.id.clone());
        have.push(blob.id.clone());
        save_object(&mut tx, "owner", "repo", &blob)
            .await
            .ok()
            .unwrap();
    }
    let tree = Object::Tree(paths).record().unwrap();
    let head = commit(&tree, vec![], "count");
    for r in [&tree, &head] {
        save_object(&mut tx, "owner", "repo", r).await.ok().unwrap();
    }
    tx.commit().await.unwrap();
    sqlx::query("INSERT INTO refs(owner,name,branch,head) VALUES('owner','repo','main',$1)")
        .bind(&head.id)
        .execute(&db)
        .await
        .unwrap();
    let before = manifest(&db).await;
    let (status, _) = request(
        &app,
        Some(&token),
        "POST",
        "owner/repo/sync/fetch",
        json!({"wants":["main"],"have":have}),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(manifest(&db).await, before);
    let (status, _) = request(
        &app,
        None,
        "POST",
        "owner/repo/sync/fetch",
        json!({"wants":["main"],"have":[]}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    db.close().await;
}
