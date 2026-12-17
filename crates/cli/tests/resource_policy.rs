//! Actual CLI command wiring, isolated workspace; no services/environment credentials.
use forge_core::{Commit, Object, Tree, MAX_BLOB};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::Path, process::Command};

fn flow(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_flow"))
        .current_dir(root)
        .env_remove("FORGE_TOKEN")
        .env_remove("FORGE_SERVER")
        .args(args)
        .output()
        .unwrap()
}
fn manifest(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, at: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}
#[test]
fn init_accepts_a_path_and_refuses_to_reinitialize() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let nested = root.join("fresh");
    // Missing directories are created, like `git init <path>`.
    assert!(flow(root, &["init", nested.to_str().unwrap()]).status.success());
    assert!(nested.join(".forge/state.json").is_file());
    // Existing content is preserved: init never deletes user files.
    let existing = root.join("existing");
    fs::create_dir(&existing).unwrap();
    fs::write(existing.join("keep.txt"), b"user").unwrap();
    assert!(flow(root, &["init", "existing"]).status.success());
    assert_eq!(fs::read(existing.join("keep.txt")).unwrap(), b"user");
    // A second init on the same directory must fail instead of recreating objects.
    let again = flow(&existing, &["init"]);
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("already a FlowState workspace"));
}

#[test]
fn commit_and_switch_reject_expansion_before_any_manifest_change() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    assert!(flow(root, &["init"]).status.success());
    let blob = Object::Blob(vec![6; MAX_BLOB]).record().unwrap();
    let one = Object::Blob(vec![1]).record().unwrap();
    let mut tree: Tree = (0..10)
        .map(|i| (format!("file{i:02}"), blob.id.clone()))
        .collect();
    tree.insert("one-more-byte".into(), one.id.clone());
    let tree_record = Object::Tree(tree.clone()).record().unwrap();
    let head = Object::Commit(Commit {
        tree: tree_record.id.clone(),
        parents: vec![],
        author_id: "1".repeat(32),
        username: "owner".into(),
        display_name: "owner".into(),
        timestamp: 1,
        message: "legacy".into(),
    })
    .record()
    .unwrap();
    for record in [&blob, &one, &tree_record, &head] {
        fs::write(
            root.join(".forge/objects").join(&record.id),
            serde_json::to_vec(record).unwrap(),
        )
        .unwrap();
    }
    let state_path = root.join(".forge/state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["staged"] = json!(tree);
    fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    let before = manifest(root);
    let output = flow(root, &["commit", "-m", "must reject"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("resource byte limit exceeded"));
    assert_eq!(manifest(root), before);
    state["staged"] = json!({});
    state["heads"]["legacy"] = json!(head.id);
    fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    let before = manifest(root);
    let output = flow(root, &["switch", "legacy"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("resource byte limit exceeded"));
    assert_eq!(manifest(root), before);
}
