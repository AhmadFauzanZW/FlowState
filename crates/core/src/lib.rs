use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

#[cfg(test)]
mod resource_tests;

pub type Id = String;
pub type Tree = BTreeMap<String, Id>;
pub const MAX_BLOB: usize = 10 * 1024 * 1024;
// Operational policy only: never part of canonical encoding or object identity.
pub const MAX_TRANSFER: usize = 15 * 1024 * 1024;
pub const MAX_SNAPSHOT: usize = 100 * 1024 * 1024;
pub const MAX_SYNC_OBJECTS: usize = 1000;

/// Inclusive byte budget; overflow and rejection leave the running total unchanged.
pub fn charge_bytes(total: &mut usize, amount: usize, limit: usize) -> Result<()> {
    let next = total.checked_add(amount).context("resource byte budget overflow")?;
    ensure!(next <= limit, "resource byte limit exceeded");
    *total = next;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub tree: Id,
    pub parents: Vec<Id>,
    pub author_id: String,
    pub username: String,
    pub display_name: String,
    pub timestamp: i64,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Object {
    Blob(Vec<u8>),
    Tree(Tree),
    Commit(Commit),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectRecord {
    pub id: Id,
    pub kind: String,
    pub data: String,
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn validate_path(path: &str) -> Result<()> {
    ensure!(path.len() <= 4096, "path too long");
    for part in path.split('/') {
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || ["COM", "LPT"].iter().any(|prefix| {
                stem.strip_prefix(*prefix).is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
            });
        ensure!(
            !reserved && !part.is_empty() && part.len() <= 255
                && !part.ends_with(['.', ' ']) && !part.eq_ignore_ascii_case(".forge")
                && !part.chars().any(|c| c.is_control() || "\\:\"<>|?*".contains(c)),
            "invalid repository path: {path}"
        );
    }
    Ok(())
}

fn validate_tree(tree: &Tree) -> Result<()> {
    ensure!(tree.len() <= 10_000, "too many tree entries");
    let mut files = HashSet::new();
    let mut dirs = BTreeMap::new();
    for path in tree.keys() {
        validate_path(path)?;
        let folded = path.to_lowercase();
        ensure!(files.insert(folded.clone()) && !dirs.contains_key(&folded), "colliding path");
        for (index, _) in path.match_indices('/') {
            let dir = &path[..index];
            let folded = dir.to_lowercase();
            ensure!(!files.contains(&folded), "file/directory collision");
            if let Some(previous) = dirs.insert(folded, dir) {
                ensure!(previous == dir, "colliding directory spelling");
            }
        }
    }
    Ok(())
}

pub fn validate_branch(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && name.len() <= 128
            && name.split('/').all(|p| p.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                && !p.ends_with('.') && !p.to_ascii_lowercase().ends_with(".lock") && !p.contains("..")),
        "invalid branch name"
    );
    validate_path(name)
}

fn put_hash(out: &mut Vec<u8>, id: &str) -> Result<()> {
    ensure!(valid_id(id), "invalid object ID");
    out.extend(hex::decode(id)?);
    Ok(())
}

fn hash(kind: &str, bytes: &[u8]) -> Id {
    let mut sha = Sha256::new();
    sha.update(b"forge-object\0v1\0");
    sha.update(kind.as_bytes());
    sha.update([0]);
    sha.update(bytes);
    hex::encode(sha.finalize())
}

impl Object {
    pub fn record(&self) -> Result<ObjectRecord> {
        let (kind, bytes) = self.encode()?;
        Ok(ObjectRecord { id: hash(kind, &bytes), kind: kind.into(), data: URL_SAFE_NO_PAD.encode(bytes) })
    }

    fn encode(&self) -> Result<(&'static str, Vec<u8>)> {
        let mut out = Vec::new();
        let kind = match self {
            Self::Blob(data) => {
                ensure!(data.len() <= MAX_BLOB, "blob exceeds size limit");
                out.extend(b"FGB1");
                out.extend((data.len() as u64).to_be_bytes());
                out.extend(data);
                "blob"
            }
            Self::Tree(tree) => {
                validate_tree(tree)?;
                out.extend(b"FGT1");
                out.extend((tree.len() as u32).to_be_bytes());
                for (path, id) in tree {
                    out.extend((path.len() as u32).to_be_bytes());
                    out.extend(path.as_bytes());
                    put_hash(&mut out, id)?;
                }
                "tree"
            }
            Self::Commit(c) => {
                ensure!(c.parents.len() <= 2 && (c.parents.len() != 2 || c.parents[0] != c.parents[1]), "invalid commit parents");
                ensure!(c.author_id.len() == 32, "invalid author ID");
                let author = hex::decode(&c.author_id)?;
                ensure!(hex::encode(&author) == c.author_id, "noncanonical author ID");
                ensure!(!c.username.is_empty() && c.username.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b)), "invalid username");
                ensure!(c.message.len() <= 65_536 && !c.message.contains('\0'), "invalid commit message");
                out.extend(b"FGC1");
                put_hash(&mut out, &c.tree)?;
                out.push(c.parents.len() as u8);
                for parent in &c.parents { put_hash(&mut out, parent)?; }
                out.extend(author);
                for value in [&c.username, &c.display_name] {
                    out.extend(u16::try_from(value.len())?.to_be_bytes());
                    out.extend(value.as_bytes());
                }
                out.extend(c.timestamp.to_be_bytes());
                out.extend((c.message.len() as u32).to_be_bytes());
                out.extend(c.message.as_bytes());
                "commit"
            }
        };
        Ok((kind, out))
    }
}

impl ObjectRecord {
    pub fn decode(&self) -> Result<Object> {
        ensure!(valid_id(&self.id) && self.data.len() <= 15 * 1024 * 1024, "invalid object record");
        let bytes = URL_SAFE_NO_PAD.decode(&self.data)?;
        ensure!(hash(&self.kind, &bytes) == self.id, "object hash mismatch");
        let mut r = Reader(&bytes);
        let object = match (self.kind.as_str(), r.take(4)?) {
            ("blob", b"FGB1") => {
                let len = usize::try_from(u64::from_be_bytes(r.fixed()?))?;
                ensure!(len <= MAX_BLOB, "blob too large");
                Object::Blob(r.take(len)?.to_vec())
            }
            ("tree", b"FGT1") => {
                let count = r.u32()?;
                ensure!(count <= 10_000, "too many entries");
                let mut tree = Tree::new();
                for _ in 0..count {
                    let len = r.u32()?;
                    let path = r.string(len)?;
                    ensure!(tree.last_key_value().is_none_or(|(prev, _)| prev < &path), "tree is not strictly sorted");
                    tree.insert(path, hex::encode(r.take(32)?));
                }
                validate_tree(&tree)?;
                Object::Tree(tree)
            }
            ("commit", b"FGC1") => {
                let tree = hex::encode(r.take(32)?);
                let count = r.take(1)?[0];
                ensure!(count <= 2, "too many parents");
                let mut parents = Vec::new();
                for _ in 0..count { parents.push(hex::encode(r.take(32)?)); }
                let author_id = hex::encode(r.take(16)?);
                let username = r.short_string()?;
                let display_name = r.short_string()?;
                let timestamp = i64::from_be_bytes(r.fixed()?);
                let len = r.u32()?;
                let message = r.string(len)?;
                Object::Commit(Commit { tree, parents, author_id, username, display_name, timestamp, message })
            }
            _ => bail!("unknown object type or format"),
        };
        ensure!(r.0.is_empty() && object.encode()?.1 == bytes, "noncanonical object encoding");
        Ok(object)
    }
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        ensure!(len <= self.0.len(), "truncated object");
        let (data, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(data)
    }
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().context("invalid numeric field")
    }
    fn u32(&mut self) -> Result<usize> { Ok(u32::from_be_bytes(self.fixed()?) as usize) }
    fn string(&mut self, len: usize) -> Result<String> { Ok(std::str::from_utf8(self.take(len)?)?.into()) }
    fn short_string(&mut self) -> Result<String> {
        let len = u16::from_be_bytes(self.fixed()?) as usize;
        self.string(len)
    }
}

pub fn merge_trees(base: &Tree, target: &Tree, source: &Tree) -> Result<Tree, Vec<String>> {
    let paths: std::collections::BTreeSet<_> = base.keys().chain(target.keys()).chain(source.keys()).collect();
    let mut merged = Tree::new();
    let mut conflicts = std::collections::BTreeSet::new();
    for path in paths {
        let (base, target, source) = (base.get(path), target.get(path), source.get(path));
        let result = if target == source || source == base { target }
            else if target == base { source }
            else { conflicts.insert(path.clone()); continue };
        if let Some(id) = result { merged.insert(path.clone(), id.clone()); }
    }
    for path in merged.keys() {
        for (index, _) in path.match_indices('/') {
            let prefix = &path[..index];
            if merged.contains_key(prefix) {
                conflicts.insert(prefix.to_owned());
                conflicts.insert(path.clone());
            }
        }
    }
    if conflicts.is_empty() { Ok(merged) } else { Err(conflicts.into_iter().collect()) }
}

/// True if `entry_path` matches a purged file path or directory prefix (case-insensitive).
pub fn matches_purge_path(entry_path: &str, target: &str, dir_only: bool) -> bool {
    let lower = entry_path.to_lowercase();
    let target_lower = target.to_lowercase();
    if dir_only {
        lower.starts_with(&format!("{target_lower}/"))
    } else {
        lower == target_lower || lower.starts_with(&format!("{target_lower}/"))
    }
}

pub struct PurgeRewrite {
    pub new_heads: BTreeMap<String, Option<String>>,
    pub new_objects: BTreeMap<String, ObjectRecord>,
    pub commit_map: BTreeMap<String, String>,
    pub reachable_ids: HashSet<String>,
    pub removed_entries: usize,
    pub rewritten_refs: usize,
}

/// Rewrite all reachable commits and trees removing `target`, preserving commit metadata and DAG shape.
pub fn rewrite_history(
    refs: &BTreeMap<String, Option<String>>,
    objects: &BTreeMap<String, Object>,
    target: &str,
    dir_only: bool,
) -> Result<PurgeRewrite> {
    struct Ctx<'a> {
        objects: &'a BTreeMap<String, Object>,
        target: &'a str,
        dir_only: bool,
        tree_map: BTreeMap<String, String>,
        commit_map: BTreeMap<String, String>,
        visiting: HashSet<String>,
        new_objects: BTreeMap<String, ObjectRecord>,
        reachable_ids: HashSet<String>,
        removed_entries: usize,
    }

    fn rewrite_commit(ctx: &mut Ctx<'_>, id: &str) -> Result<String> {
        if let Some(mapped) = ctx.commit_map.get(id) {
            return Ok(mapped.clone());
        }
        ensure!(ctx.visiting.insert(id.to_owned()), "commit cycle detected");
        let Some(Object::Commit(commit)) = ctx.objects.get(id) else {
            bail!("missing or invalid commit object: {id}");
        };
        let mut new_parents = Vec::with_capacity(commit.parents.len());
        let mut parents_changed = false;
        for parent in &commit.parents {
            let rewritten = rewrite_commit(ctx, parent)?;
            if rewritten != *parent {
                parents_changed = true;
            }
            new_parents.push(rewritten);
        }
        let new_tree_id = if let Some(cached) = ctx.tree_map.get(&commit.tree) {
            cached.clone()
        } else {
            let Some(Object::Tree(tree)) = ctx.objects.get(&commit.tree) else {
                bail!("missing or invalid tree object: {}", commit.tree);
            };
            let mut filtered = Tree::new();
            let mut removed_here = 0usize;
            for (path, blob_id) in tree {
                if matches_purge_path(path, ctx.target, ctx.dir_only) {
                    removed_here += 1;
                } else {
                    filtered.insert(path.clone(), blob_id.clone());
                }
            }
            ctx.removed_entries += removed_here;
            let mapped_tree = if removed_here == 0 {
                ctx.reachable_ids.insert(commit.tree.clone());
                for blob_id in filtered.values() {
                    ensure!(matches!(ctx.objects.get(blob_id), Some(Object::Blob(_))), "missing blob object: {blob_id}");
                    ctx.reachable_ids.insert(blob_id.clone());
                }
                commit.tree.clone()
            } else {
                for blob_id in filtered.values() {
                    ensure!(matches!(ctx.objects.get(blob_id), Some(Object::Blob(_))), "missing blob object: {blob_id}");
                    ctx.reachable_ids.insert(blob_id.clone());
                }
                let record = Object::Tree(filtered).record()?;
                let new_id = record.id.clone();
                ctx.reachable_ids.insert(new_id.clone());
                ctx.new_objects.entry(new_id.clone()).or_insert(record);
                new_id
            };
            ctx.tree_map.insert(commit.tree.clone(), mapped_tree.clone());
            mapped_tree
        };
        let tree_changed = new_tree_id != commit.tree;
        let mapped_commit = if !parents_changed && !tree_changed {
            ctx.reachable_ids.insert(id.to_owned());
            id.to_owned()
        } else {
            let rewritten = Object::Commit(Commit {
                tree: new_tree_id,
                parents: new_parents,
                author_id: commit.author_id.clone(),
                username: commit.username.clone(),
                display_name: commit.display_name.clone(),
                timestamp: commit.timestamp,
                message: commit.message.clone(),
            })
            .record()?;
            let new_id = rewritten.id.clone();
            ctx.reachable_ids.insert(new_id.clone());
            ctx.new_objects.entry(new_id.clone()).or_insert(rewritten);
            new_id
        };
        ctx.visiting.remove(id);
        ctx.commit_map.insert(id.to_owned(), mapped_commit.clone());
        Ok(mapped_commit)
    }

    let mut ctx = Ctx {
        objects,
        target,
        dir_only,
        tree_map: BTreeMap::new(),
        commit_map: BTreeMap::new(),
        visiting: HashSet::new(),
        new_objects: BTreeMap::new(),
        reachable_ids: HashSet::new(),
        removed_entries: 0,
    };

    let mut new_heads = BTreeMap::new();
    let mut rewritten_refs = 0usize;
    for (branch, head) in refs {
        let new_head = match head.as_deref() {
            None => None,
            Some(old_id) => {
                let mapped = rewrite_commit(&mut ctx, old_id)?;
                if mapped != old_id {
                    rewritten_refs += 1;
                }
                Some(mapped)
            }
        };
        new_heads.insert(branch.clone(), new_head);
    }

    Ok(PurgeRewrite {
        new_heads,
        new_objects: ctx.new_objects,
        commit_map: ctx.commit_map,
        reachable_ids: ctx.reachable_ids,
        removed_entries: ctx.removed_entries,
        rewritten_refs,
    })
}

#[cfg(test)]
mod purge_tests {
    use super::*;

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
        assert!(first.reachable_ids.contains(&secret_blob.id));
        assert!(!first.reachable_ids.contains(&c1.id));
        assert!(!first.reachable_ids.contains(&c2.id));

        for rec in first.new_objects.values() {
            objects.insert(rec.id.clone(), rec.decode().unwrap());
        }
        let second = rewrite_history(&first.new_heads, &objects, "secrets", true).unwrap();
        assert_eq!(second.removed_entries, 1);
        assert!(!second.reachable_ids.contains(&secret_blob.id));
        assert!(second.reachable_ids.contains(&keep_blob.id));
    }

    #[test]
    fn rewrite_history_handles_merge_commit_and_empty_tree() {
        let secret = Object::Blob(b"API_KEY=xyz".to_vec()).record().unwrap();
        let t_secret = Object::Tree(BTreeMap::from([(".env".into(), secret.id.clone())]))
            .record()
            .unwrap();
        let c1 = make_commit(&t_secret.id, vec![], "c1");
        let c2 = make_commit(&t_secret.id, vec![c1.id.clone()], "c2");
        let merge = make_commit(&t_secret.id, vec![c1.id.clone(), c2.id.clone()], "merge");

        let mut objects = BTreeMap::new();
        for rec in [&secret, &t_secret, &c1, &c2, &merge] {
            objects.insert(rec.id.clone(), rec.decode().unwrap());
        }
        let refs = BTreeMap::from([
            ("main".into(), Some(merge.id.clone())),
            ("feat".into(), Some(c2.id.clone())),
        ]);

        let res = rewrite_history(&refs, &objects, ".env", false).unwrap();
        assert_eq!(res.rewritten_refs, 2);
        assert!(!res.reachable_ids.contains(&secret.id));
        let new_main = res.new_heads["main"].as_ref().unwrap();
        let Object::Commit(mc) = res.new_objects[new_main].decode().unwrap() else {
            panic!("expected commit");
        };
        assert_eq!(mc.parents.len(), 2);
        let Object::Tree(mt) = res.new_objects[&mc.tree].decode().unwrap() else {
            panic!("expected tree");
        };
        assert!(mt.is_empty());
    }
}
