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

#[test]
fn add_stages_directories_and_rejects_absolute_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    assert!(flow(root, &["init"]).status.success());
    fs::create_dir_all(root.join("docs/sub")).unwrap();
    fs::write(root.join("docs/a.md"), b"alpha").unwrap();
    fs::write(root.join("docs/sub/b.md"), b"beta").unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join(".git/config"), b"ignore").unwrap();

    let abs = flow(root, &["add", "/docs/"]);
    assert!(!abs.status.success());
    assert!(String::from_utf8_lossy(&abs.stderr).contains("repository-relative"));

    let out = flow(root, &["add", "docs/"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let status = String::from_utf8_lossy(&flow(root, &["status"]).stdout).into_owned();
    assert!(status.contains("staged docs/a.md"), "{status}");
    assert!(status.contains("staged docs/sub/b.md"), "{status}");

    assert!(flow(root, &["commit", "-m", "docs"]).status.success());
    fs::remove_file(root.join("docs/sub/b.md")).unwrap();
    assert!(flow(root, &["add", "docs"]).status.success());
    let status = String::from_utf8_lossy(&flow(root, &["status"]).stdout).into_owned();
    assert!(status.contains("staged docs/sub/b.md"), "{status}");

    fs::write(root.join("root.txt"), b"root").unwrap();
    assert!(flow(root, &["add", "."]).status.success());
    let status = String::from_utf8_lossy(&flow(root, &["status"]).stdout).into_owned();
    assert!(status.contains("staged root.txt"), "{status}");
    assert!(!status.contains(".forge"), "{status}");
    assert!(!status.contains(".git"), "{status}");
}

#[test]
fn remote_add_set_and_show_manage_origin_safely() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    assert!(flow(root, &["init"]).status.success());

    let empty = String::from_utf8_lossy(&flow(root, &["remote"]).stdout).into_owned();
    assert!(empty.contains("no remote configured"), "{empty}");

    let bad_origin = flow(root, &["--server", "http://example.com", "remote", "add", "fauzan/moovepos"]);
    assert!(!bad_origin.status.success());
    assert!(String::from_utf8_lossy(&bad_origin.stderr).contains("HTTPS origin"));

    let add = flow(root, &["--server", "https://flowstate.chronaxis.id", "remote", "add", "fauzan/moovepos"]);
    assert!(add.status.success(), "{}", String::from_utf8_lossy(&add.stderr));

    let shown = String::from_utf8_lossy(&flow(root, &["remote", "show"]).stdout).into_owned();
    assert!(shown.contains("https://flowstate.chronaxis.id/ fauzan/moovepos"), "{shown}");

    let dup = flow(root, &["--server", "https://flowstate.chronaxis.id", "remote", "add", "fauzan/other"]);
    assert!(!dup.status.success());
    assert!(String::from_utf8_lossy(&dup.stderr).contains("already configured"));

    let state_path = root.join(".forge/state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["remote_heads"]["main"] = json!("a".repeat(64));
    fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();

    let replace = flow(root, &["--server", "https://flowstate.chronaxis.id", "remote", "set", "fauzan/other"]);
    assert!(replace.status.success(), "{}", String::from_utf8_lossy(&replace.stderr));
    let updated: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(updated["remote"], json!("fauzan/other"));
    assert_eq!(updated["remote_heads"], json!({}));
}

#[test]
fn flowignore_cli_and_add_respect_patterns_negation_and_force() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    assert!(flow(root, &["init"]).status.success());

    let empty = String::from_utf8_lossy(&flow(root, &["ignore"]).stdout).into_owned();
    assert!(empty.contains("no ignore patterns configured"), "{empty}");

    let added = flow(
        root,
        &[
            "ignore",
            "add",
            "node_modules/",
            "*.log",
            "docs/archive/",
            "!docs/archive/INDEX.md",
        ],
    );
    assert!(added.status.success(), "{}", String::from_utf8_lossy(&added.stderr));
    let dup = String::from_utf8_lossy(&flow(root, &["ignore", "add", "*.log"]).stdout).into_owned();
    assert!(dup.contains("already ignored *.log"), "{dup}");

    fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    fs::write(root.join("node_modules/pkg/index.js"), b"dep").unwrap();
    fs::create_dir_all(root.join("docs/archive")).unwrap();
    fs::write(root.join("docs/archive/old.html"), b"old").unwrap();
    fs::write(root.join("docs/archive/INDEX.md"), b"keep").unwrap();
    fs::write(root.join("docs/main.md"), b"main").unwrap();
    fs::write(root.join("debug.log"), b"log").unwrap();

    let chk = String::from_utf8_lossy(&flow(root, &["ignore", "check", "debug.log"]).stdout).into_owned();
    assert!(chk.contains("ignored debug.log"), "{chk}");
    let chk_keep = String::from_utf8_lossy(&flow(root, &["ignore", "check", "docs/archive/INDEX.md"]).stdout).into_owned();
    assert!(chk_keep.contains("not ignored docs/archive/INDEX.md"), "{chk_keep}");

    let out = flow(root, &["add", "."]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let status = String::from_utf8_lossy(&flow(root, &["status"]).stdout).into_owned();
    assert!(status.contains("staged .flowignore"), "{status}");
    assert!(status.contains("staged docs/main.md"), "{status}");
    assert!(status.contains("staged docs/archive/INDEX.md"), "{status}");
    assert!(!status.contains("node_modules"), "{status}");
    assert!(!status.contains("debug.log"), "{status}");
    assert!(!status.contains("docs/archive/old.html"), "{status}");

    let blocked = flow(root, &["add", "debug.log"]);
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains(".flowignore"));

    let forced = flow(root, &["add", "--force", "debug.log"]);
    assert!(forced.status.success(), "{}", String::from_utf8_lossy(&forced.stderr));
    let status = String::from_utf8_lossy(&flow(root, &["status"]).stdout).into_owned();
    assert!(status.contains("staged debug.log"), "{status}");

    let rm = String::from_utf8_lossy(&flow(root, &["ignore", "remove", "*.log"]).stdout).into_owned();
    assert!(rm.contains("removed *.log"), "{rm}");
    let list = String::from_utf8_lossy(&flow(root, &["ignore", "list"]).stdout).into_owned();
    assert!(!list.contains("*.log"), "{list}");
    assert!(list.contains("node_modules/"), "{list}");
}
