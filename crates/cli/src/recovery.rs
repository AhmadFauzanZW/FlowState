//! checkout-v1: immutable intent, derived replay, state publication, then journal removal.
//! This is process/I/O-error recovery, not power-loss durability or a hostile-writer sandbox.
use super::*;
use serde::de::{MapAccess, Visitor};
use std::fmt;

pub(super) const MAX_STATE: usize = 10 * 1024 * 1024;
pub(super) const MAX_JOURNAL: usize = 2 * MAX_STATE + 4096;
const PENDING: &str =
    "checkout pending: use flow recover; do not use older binaries or delete checkout.json";

// Serde structs reject duplicate named fields. Maps need their own duplicate-key guard.
pub(super) fn unique_map<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<BTreeMap<String, Option<String>>, D::Error> {
    struct Unique;
    impl<'de> Visitor<'de> for Unique {
        type Value = BTreeMap<String, Option<String>>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a map with unique keys")
        }
        fn visit_map<M: MapAccess<'de>>(
            self,
            mut map: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut result = BTreeMap::new();
            while let Some((key, value)) = map.next_entry::<String, Option<String>>()? {
                if result.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate state map key"));
                }
            }
            Ok(result)
        }
    }
    d.deserialize_map(Unique)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Operation {
    Switch,
    Pull,
    Clone,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: String,
    operation: Operation,
    before: State,
    after: State,
}

fn head(s: &State) -> Option<&str> {
    s.heads.get(&s.branch).and_then(|h| h.as_deref())
}

fn validate_state(s: &State) -> Result<()> {
    validate_branch(&s.branch)?;
    ensure!(s.heads.contains_key(&s.branch), "missing current branch");
    for (branch, id) in s.heads.iter().chain(&s.remote_heads) {
        validate_branch(branch)?;
        ensure!(
            id.as_deref().is_none_or(valid_id),
            "invalid state object ID"
        );
    }
    for (path, id) in &s.staged {
        validate_path(path)?;
        ensure!(
            id.as_deref().is_none_or(valid_id),
            "invalid staged object ID"
        );
    }
    if let Some(remote) = &s.remote {
        repo_path(remote)?;
    }
    if let Some(origin) = &s.origin {
        let u = Url::parse(origin)?;
        let loopback = matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        ensure!(
            (u.scheme() == "https" || u.scheme() == "http" && loopback)
                && u.host_str().is_some()
                && u.username().is_empty()
                && u.password().is_none()
                && u.path() == "/"
                && u.query().is_none()
                && u.fragment().is_none(),
            "unsupported state origin"
        );
    }
    ensure!(
        serde_json::to_vec(s)?.len() <= MAX_STATE,
        "state exceeds 10 MiB serialized limit"
    );
    Ok(())
}

pub(super) fn read_state(meta: &Path) -> Result<State> {
    let s = serde_json::from_slice(&read_bounded(&meta.join("state.json"), MAX_STATE)?)
        .context("unsupported or malformed state metadata (unknown/duplicate fields refused)")?;
    validate_state(&s)?;
    Ok(s)
}

pub(super) fn refuse_pending(meta: &Path) -> Result<()> {
    match fs::symlink_metadata(meta.join("checkout.json")) {
        Ok(_) => bail!(PENDING),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn validate_journal(j: &Journal) -> Result<()> {
    ensure!(
        j.version == "checkout-v1",
        "unsupported checkout journal version"
    );
    validate_state(&j.before)?;
    validate_state(&j.after)?;
    let b = &j.before;
    let a = &j.after;
    ensure!(
        b.staged.is_empty() && a.staged.is_empty(),
        "checkout requires empty staging"
    );
    ensure!(
        b.remote == a.remote && b.origin == a.origin,
        "checkout cannot change remote/origin"
    );
    match j.operation {
        Operation::Switch => ensure!(
            b.heads == a.heads && b.remote_heads == a.remote_heads,
            "invalid switch state delta"
        ),
        Operation::Pull | Operation::Clone => {
            ensure!(
                b.branch == a.branch && b.remote.is_some() && b.origin.is_some(),
                "invalid remote checkout state"
            );
            let mut expected = b.clone();
            let target = a
                .heads
                .get(&a.branch)
                .context("missing target branch")?
                .clone();
            expected.heads.insert(a.branch.clone(), target.clone());
            expected.remote_heads.insert(a.branch.clone(), target);
            ensure!(expected == *a, "invalid remote checkout state delta");
            if matches!(j.operation, Operation::Clone) {
                ensure!(
                    b.branch == "main"
                        && b.heads == BTreeMap::from([("main".into(), None)])
                        && b.remote_heads.is_empty(),
                    "clone requires initial unborn state"
                );
            } else {
                ensure!(head(a).is_some(), "pull requires a target commit");
            }
        }
    }
    Ok(())
}

// Shared 1000 unique-ID budget for both commits, trees and their blob validation.
fn trees(w: &Workspace, j: &Journal) -> Result<(Tree, Tree)> {
    let mut seen = HashSet::new();
    let mut sizes = BTreeMap::new();
    let mut load = |h: Option<&str>| -> Result<Tree> {
        let Some(h) = h else {
            return Ok(Tree::new());
        };
        let Object::Commit(c) = w.overlay_object(h, &BTreeMap::new(), &mut seen)? else {
            bail!("expected checkout commit");
        };
        let Object::Tree(t) = w.overlay_object(&c.tree, &BTreeMap::new(), &mut seen)? else {
            bail!("expected checkout tree");
        };
        w.snapshot_budget(&t, &BTreeMap::new(), &mut seen, &mut sizes)?;
        Ok(t)
    };
    let old = load(head(&j.before))?;
    let new = load(head(&j.after))?;
    // Validate the union's file/directory spelling and prefixes, not just each snapshot.
    // This intentionally rejects unsupported case-only and file<->directory transitions.
    let mut components = BTreeMap::new();
    let mut files = HashSet::new();
    for path in old.keys().chain(new.keys()) {
        let mut prefix = String::new();
        for part in path.split('/') {
            if !prefix.is_empty() {
                ensure!(
                    !files.contains(&prefix),
                    "unsupported file/directory transition"
                );
                prefix.push('/');
            }
            prefix.push_str(part);
            if let Some(previous) = components.insert(prefix.to_lowercase(), prefix.clone()) {
                ensure!(
                    previous == prefix,
                    "unsupported case/directory-spelling transition"
                );
            }
        }
        files.insert(path.clone());
    }
    // Prefix files can arrive after their children in chained old/new iterators.
    for path in old.keys().chain(new.keys()) {
        let mut parent = path.as_str();
        while let Some((p, _)) = parent.rsplit_once('/') {
            ensure!(!files.contains(p), "unsupported file/directory transition");
            parent = p;
        }
    }
    if matches!(j.operation, Operation::Pull) {
        if let Some(old) = head(&j.before) {
            ensure!(
                is_ancestor(w, old, head(&j.after).context("missing pull target")?)?,
                "pull would overwrite divergent history"
            );
        }
    }
    Ok((old, new))
}

// Inspect actual bytes using the canonical blob identity, never a journal-supplied file body.
fn actual(w: &Workspace, path: &str) -> Result<Option<String>> {
    let file = w.file(path)?;
    match fs::symlink_metadata(&file) {
        Ok(_) => Ok(Some(
            Object::Blob(read_bounded(&file, MAX_BLOB)?).record()?.id,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn allowed(
    w: &Workspace,
    path: &str,
    old: Option<&String>,
    new: Option<&String>,
    replay: bool,
) -> Result<()> {
    let found = actual(w, path)?;
    // A file that already matches the incoming blob is not a conflict, even on the first
    // checkout of a clone (where `old` is the empty tree).
    let ok = found.as_ref() == new
        || if !replay || old == new {
            found.as_ref() == old
        } else {
            found.as_ref() == old || found.as_ref() == new
        };
    ensure!(ok, "checkout conflict at {path:?}; preserve local edits outside the workspace and investigate before retrying flow recover");
    Ok(())
}

fn verify_target(w: &Workspace, new: &Tree) -> Result<()> {
    for (p, id) in new {
        allowed(w, p, Some(id), Some(id), false)?;
    }
    Ok(())
}

fn checkpoint(label: &str) -> Result<()> {
    #[cfg(test)]
    {
        super::recovery_tests::checkpoint(label)?;
    }
    let _ = label;
    Ok(())
}

impl Workspace {
    pub(super) fn checkout_transaction(
        &mut self,
        operation: Operation,
        after: State,
    ) -> Result<()> {
        refuse_pending(&self.meta)?;
        let before = read_state(&self.meta)?; // NOT self.state: download may update RAM remote_heads.
        let j = Journal {
            version: "checkout-v1".into(),
            operation,
            before,
            after,
        };
        validate_journal(&j)?;
        let (old, new) = trees(self, &j)?;
        for path in old.keys().chain(new.keys()) {
            allowed(self, path, old.get(path), new.get(path), false)?;
        }
        let bytes = serde_json::to_vec(&j)?;
        ensure!(
            bytes.len() <= MAX_JOURNAL,
            "checkout journal exceeds size limit"
        );
        checkpoint("journal-before")?;
        // No existing journal is replaced, even if an unexpected one appeared meanwhile.
        let path = self.meta.join("checkout.json");
        checkpoint("journal-temp")?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.meta)?;
        checkpoint("journal-write")?;
        tmp.write_all(&bytes)?;
        checkpoint("journal-sync")?;
        tmp.as_file().sync_all()?;
        checkpoint("journal-persist")?;
        tmp.persist_noclobber(&path)?;
        (|| {
            checkpoint("journal-after")?;
            self.finish_checkout(&j, &old, &new, false)
        })()
        .with_context(|| PENDING)
    }

    pub(super) fn recover_pending(&mut self) -> Result<()> {
        let path = self.meta.join("checkout.json");
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
            Ok(_) => (),
        }
        (|| {
            let j: Journal = serde_json::from_slice(&read_bounded(&path, MAX_JOURNAL)?)
                .context("unsupported or malformed checkout journal")?;
            validate_journal(&j)?;
            let current = read_state(&self.meta)?;
            ensure!(
                current == j.before || current == j.after,
                "state is neither before nor after checkout"
            );
            let (old, new) = trees(self, &j)?;
            // Equality (including no-op before==after) always takes verify-only path.
            self.finish_checkout(&j, &old, &new, current == j.after)
        })()
        .with_context(|| PENDING)
    }

    fn finish_checkout(
        &mut self,
        j: &Journal,
        old: &Tree,
        new: &Tree,
        committed: bool,
    ) -> Result<()> {
        if !committed {
            // Whole intermediate-state preflight BEFORE replay changes even its first file.
            for path in old.keys().chain(new.keys()) {
                allowed(self, path, old.get(path), new.get(path), true)?;
            }
            for (path, id) in new {
                if old.get(path) == Some(id) {
                    continue;
                }
                allowed(self, path, old.get(path), Some(id), true)?;
                if actual(self, path)?.as_ref() == Some(id) {
                    continue;
                }
                let dest = self.file(path)?;
                checkpoint("write-before")?;
                fs::create_dir_all(dest.parent().context("missing parent")?)?;
                allowed(self, path, old.get(path), Some(id), true)?;
                let Object::Blob(data) = self.record(id)?.decode()? else {
                    bail!("invalid tree blob");
                };
                atomic_write(&dest, &data)?;
                checkpoint("write-after")?;
            }
            for (path, id) in old.iter().filter(|(p, _)| !new.contains_key(*p)) {
                allowed(self, path, Some(id), None, true)?;
                if actual(self, path)?.is_none() {
                    continue;
                }
                checkpoint("delete-before")?;
                fs::remove_file(self.file(path)?)?;
                checkpoint("delete-after")?;
            }
            verify_target(self, new)?;
            ensure!(
                read_state(&self.meta)? == j.before,
                "state changed during checkout"
            );
            checkpoint("state-before")?;
            atomic_write(
                &self.meta.join("state.json"),
                &serde_json::to_vec(&j.after)?,
            )?;
            checkpoint("state-after")?;
        }
        verify_target(self, new)?;
        ensure!(
            read_state(&self.meta)? == j.after,
            "target state not published"
        );
        self.state = j.after.clone();
        checkpoint("finalize-before")?;
        check_node(&self.meta.join("checkout.json"), false)?;
        fs::remove_file(self.meta.join("checkout.json"))?;
        checkpoint("finalize-after")?;
        Ok(())
    }
}
