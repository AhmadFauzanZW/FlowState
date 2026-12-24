use anyhow::{bail, ensure, Context, Result};
use clap::{Parser, Subcommand};
use forge_core::{validate_branch, validate_path, valid_id, Commit, Object, ObjectRecord, Tree, MAX_BLOB,
    charge_bytes, MAX_TRANSFER, MAX_SNAPSHOT, MAX_SYNC_OBJECTS};
use reqwest::{blocking::Client, Method, Url};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    env, fs, io::{Read, Write}, path::{Path, PathBuf}, time::{Duration, SystemTime, UNIX_EPOCH},
};

mod credentials;
mod ignore;
mod mcp;
mod purge;
mod recovery;
#[cfg(test)]
mod resource_tests;
#[cfg(test)]
mod recovery_tests;

#[derive(Parser)]
#[command(about = "FlowState version control")]
struct Args {
    #[arg(long, env = "FORGE_SERVER", default_value = "http://127.0.0.1:8080", global = true)]
    server: Url,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Init {
        /// Directory to initialize; defaults to the current directory.
        #[arg(value_name = "PATH")]
        path: Option<PathBuf>,
    },
    /// Verify and save a FlowState token in your OS credential store (outside `.forge/`).
    Login,
    /// Remove the saved FlowState token for the selected server from your OS credential store.
    Logout,
    RepoCreate { name: String },
    /// Interactively connect this workspace to a FlowState server and remote repository.
    Connect {
        /// Repository path (`owner/name`) to link; prompts when omitted.
        #[arg(short, long)]
        repo: Option<String>,
    },
    /// Rename the linked repository on the server (web session token) and update local remote.
    Rename {
        /// New repository name (or `owner/new-name` matching the current owner).
        name: String,
    },
    Clone { repository: String, directory: PathBuf },
    Status {
        /// Output machine-readable JSON status (includes untracked files unless --tracked-only is set).
        #[arg(long)]
        json: bool,
        /// Include untracked files in plain-text status output.
        #[arg(short = 'u', long, conflicts_with = "tracked_only")]
        untracked: bool,
        /// Skip scanning untracked files (default for plain-text status; opt-in for --json).
        #[arg(long, conflicts_with = "untracked")]
        tracked_only: bool,
    },
    /// List files currently tracked by FlowState (HEAD plus staged changes).
    #[command(alias = "ls-files")]
    Tracked,
    Recover,
    Add {
        /// Stage paths even if matched by .flowignore.
        #[arg(short, long)]
        force: bool,
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Remove paths (files or directories) from staging without modifying working files.
    Unstage {
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Restore tracked paths (files or directories) to HEAD and clear them from staging.
    Discard {
        #[arg(required = true)]
        paths: Vec<String>,
    },
    Ignore {
        #[command(subcommand)]
        command: Option<IgnoreCommand>,
    },
    /// Purge a sensitive file or directory from all history (owner + password required).
    Purge {
        path: String,
    },
    Commit { #[arg(short, long)] message: String },
    Log {
        /// Output machine-readable JSON commit history.
        #[arg(long)]
        json: bool,
    },
    Branch { name: Option<String> },
    Switch { name: String },
    Remote {
        #[command(subcommand)]
        command: Option<RemoteCommand>,
    },
    Push,
    Pull,
    Pr {
        #[command(subcommand)]
        command: PrCommand,
    },
    /// Conflict workspace and JSON commands for tooling (no resolve/commit).
    Conflict {
        #[command(subcommand)]
        command: ConflictCommand,
    },
    /// Run the read-only conflict workspace stdio MCP server (submit_proposal stores drafts only).
    Mcp,
}

#[derive(Subcommand)]
enum RemoteCommand {
    Show,
    Add { repository: String },
    Set { repository: String },
}

#[derive(Subcommand)]
enum IgnoreCommand {
    List,
    Add { #[arg(required = true)] patterns: Vec<String> },
    Remove { #[arg(required = true)] patterns: Vec<String> },
    Check { path: String },
    /// List built-in .flowignore tech-stack templates.
    Templates,
    /// Initialize or append .flowignore from one or more stack templates.
    Init {
        /// Auto-detect stack templates from files in the workspace.
        #[arg(long)]
        detect: bool,
        /// Preview patterns without modifying .flowignore.
        #[arg(long)]
        dry_run: bool,
        /// Template names (space- or comma-separated); omit for interactive picker.
        templates: Vec<String>,
    },
}

#[derive(Subcommand)]
enum PrCommand {
    Create { #[arg(long, default_value = "main")] base: String, #[arg(long)] title: String },
    List,
    Show { number: i64 },
    Merge { number: i64 },
}

#[derive(Subcommand)]
enum ConflictCommand {
    /// Print the full conflict workspace JSON for a target branch.
    Workspace {
        #[arg(long)] repo: String,
        #[arg(long)] target: String,
        #[arg(long = "branch")] branch: Vec<String>,
    },
    /// Print candidate heads and changed paths for a target branch.
    Candidates {
        #[arg(long)] repo: String,
        #[arg(long)] target: String,
        #[arg(long = "branch")] branch: Vec<String>,
    },
    /// List target branches that have open pull requests (workspace keys).
    Workspaces { #[arg(long)] repo: String },
    /// Read one path at a branch ref (text preview or metadata).
    Path {
        #[arg(long)] repo: String,
        #[arg(long = "ref")] reference: String,
        #[arg(long)] path: String,
    },
    /// Read pull request metadata, review state and changed paths.
    Pr { #[arg(long)] repo: String, #[arg(long)] number: i64 },
    /// Print AI proposals stored for a target branch (preview text).
    Proposals {
        #[arg(long)] repo: String,
        #[arg(long)] target: String,
        #[arg(long = "branch")] branch: Vec<String>,
    },
    /// Print one AI proposal including full content.
    Proposal { #[arg(long)] repo: String, #[arg(long)] id: String },
    /// Submit an untrusted draft proposal; content is read from stdin.
    SubmitProposal {
        #[arg(long)] repo: String,
        #[arg(long)] target: String,
        #[arg(long)] path: String,
        #[arg(long)] rationale: Option<String>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    branch: String,
    #[serde(deserialize_with = "recovery::unique_map")]
    heads: BTreeMap<String, Option<String>>,
    #[serde(deserialize_with = "recovery::unique_map")]
    remote_heads: BTreeMap<String, Option<String>>,
    #[serde(deserialize_with = "recovery::unique_map")]
    staged: BTreeMap<String, Option<String>>,
    remote: Option<String>,
    origin: Option<String>,
}

struct Workspace { root: PathBuf, meta: PathBuf, state: State, _lock: fs::File }

impl Workspace {
    fn init(root: &Path, remote: Option<String>, origin: Option<String>) -> Result<Self> {
        let root = root.canonicalize()?;
        let meta = root.join(".forge");
        if fs::symlink_metadata(&meta).is_ok() {
            check_node(&meta, true)?;
            recovery::refuse_pending(&meta)?;
            bail!("already a FlowState workspace");
        }
        fs::create_dir(&meta).context("cannot initialize .forge")?;
        fs::create_dir(meta.join("objects"))?;
        let state = State { branch: "main".into(), heads: BTreeMap::from([("main".into(), None)]), remote, origin, ..State::default() };
        let lock = lock_workspace(&meta)?;
        let w = Self { root, meta, state, _lock: lock };
        w.save()?;
        Ok(w)
    }

    fn open() -> Result<Self> { Self::open_mode(false) }

    fn open_recovery() -> Result<Self> { Self::open_mode(true) }

    fn open_mode(recover: bool) -> Result<Self> {
        let current = env::current_dir()?;
        let root = current.ancestors().find(|p| p.join(".forge").is_dir())
            .context("no FlowState workspace found")?.to_path_buf();
        let meta = root.join(".forge");
        check_node(&meta, true)?;
        let lock = lock_workspace(&meta)?;
        if !recover { recovery::refuse_pending(&meta)?; }
        check_node(&meta.join("objects"), true)?;
        let state = recovery::read_state(&meta)?;
        validate_branch(&state.branch)?;
        ensure!(state.heads.contains_key(&state.branch), "missing current branch");
        Ok(Self { root, meta, state, _lock: lock })
    }

    fn save(&self) -> Result<()> {
        atomic_write(&self.meta.join("state.json"), &serde_json::to_vec(&self.state)?)
    }

    fn remote(&self) -> Result<String> {
        let remote = self.state.remote.as_ref().context("clone a remote repository first")?;
        repo_path(remote)
    }

    fn api(&self, origin: Url) -> Result<Api> {
        ensure!(self.state.origin.as_deref() == Some(origin.as_str()), "server does not match clone origin");
        Api::connect(origin)
    }

    fn head(&self) -> Option<&str> {
        self.state.heads.get(&self.state.branch).and_then(|head| head.as_deref())
    }

    fn write_object(&self, object: &Object) -> Result<String> {
        let record = object.record()?;
        self.write_record(&record)?;
        Ok(record.id)
    }

    fn write_record(&self, record: &ObjectRecord) -> Result<()> {
        record.decode()?;
        let path = self.meta.join("objects").join(&record.id);
        if fs::symlink_metadata(&path).is_ok() {
            self.record(&record.id)?;
            return Ok(());
        }
        atomic_write(&path, &serde_json::to_vec(record)?)
    }

    fn record(&self, id: &str) -> Result<ObjectRecord> {
        ensure!(valid_id(id), "invalid object ID");
        let path = self.meta.join("objects").join(id);
        let record: ObjectRecord = serde_json::from_slice(&read_bounded(&path, 16 * 1024 * 1024)?)?;
        ensure!(record.id == id, "object does not match its filename");
        record.decode()?;
        Ok(record)
    }

    fn commit(&self, id: &str) -> Result<Commit> {
        match self.record(id)?.decode()? {
            Object::Commit(commit) => Ok(commit),
            _ => bail!("expected commit object"),
        }
    }

    fn tree(&self, head: Option<&str>) -> Result<Tree> {
        let Some(head) = head else { return Ok(Tree::new()); };
        match self.record(&self.commit(head)?.tree)?.decode()? {
            Object::Tree(tree) => Ok(tree),
            _ => bail!("expected tree object"),
        }
    }

    fn file(&self, path: &str) -> Result<PathBuf> {
        validate_path(path)?;
        let mut result = self.root.clone();
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            result.push(part);
            match fs::symlink_metadata(&result) {
                Ok(meta) => validate_node(&meta, parts.peek().is_some())?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                Err(error) => return Err(error.into()),
            }
        }
        Ok(result)
    }

    fn resolve_entry(&self, path: &str) -> Result<(PathBuf, Option<fs::Metadata>)> {
        validate_path(path)?;
        let mut result = self.root.clone();
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            result.push(part);
            match fs::symlink_metadata(&result) {
                Ok(meta) => {
                    if parts.peek().is_some() {
                        validate_node(&meta, true)?;
                    } else {
                        validate_node(&meta, meta.is_dir())?;
                        return Ok((result, Some(meta)));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if parts.peek().is_none() {
                        return Ok((result, None));
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok((result, None))
    }

    fn overlay_object(&self, id: &str, incoming: &BTreeMap<String, &ObjectRecord>, looked_up: &mut HashSet<String>) -> Result<Object> {
        ensure!(valid_id(id), "invalid object ID");
        looked_up.insert(id.to_owned());
        ensure!(looked_up.len() <= MAX_SYNC_OBJECTS, "snapshot lookup limit exceeded");
        if let Some(record) = incoming.get(id) {
            ensure!(record.id == id, "object ID mismatch");
            // Existing immutable cache wins, just as it does in write_record.
            let path = self.meta.join("objects").join(id);
            match fs::symlink_metadata(path) {
                Ok(_) => return self.record(id)?.decode(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return record.decode(),
                Err(error) => return Err(error.into()),
            }
        }
        self.record(id)?.decode()
    }

    fn snapshot_budget(&self, tree: &Tree, incoming: &BTreeMap<String, &ObjectRecord>,
        looked_up: &mut HashSet<String>, sizes: &mut BTreeMap<String, usize>) -> Result<()> {
        let mut bytes = 0;
        for id in tree.values() {
            let size = if let Some(size) = sizes.get(id) { *size } else {
                let Object::Blob(data) = self.overlay_object(id, incoming, looked_up)? else { bail!("invalid tree blob"); };
                let size = data.len();
                sizes.insert(id.clone(), size);
                size
            };
            charge_bytes(&mut bytes, size, MAX_SNAPSHOT)?;
        }
        Ok(())
    }

    fn preflight_fetch(&self, response: &Fetch, head: Option<&str>) -> Result<()> {
        ensure!(response.objects.len() <= MAX_SYNC_OBJECTS && response.refs.len() <= MAX_SYNC_OBJECTS, "fetch count limit exceeded");
        let mut bytes = 0;
        let mut incoming = BTreeMap::new();
        for record in &response.objects {
            charge_bytes(&mut bytes, record.data.len(), MAX_TRANSFER)?;
            ensure!(incoming.insert(record.id.clone(), record).is_none(), "duplicate fetch object");
        }
        // Validate the whole batch before the first object-cache write, not one record at a time.
        for record in &response.objects { record.decode()?; }
        let mut pending: Vec<_> = head.into_iter().map(|id| (id.to_owned(), "commit")).collect();
        let mut seen = HashSet::new();
        let mut looked_up = HashSet::new();
        let mut sizes = BTreeMap::new();
        while let Some((id, kind)) = pending.pop() {
            if !seen.insert((id.clone(), kind)) { continue; }
            ensure!(seen.len() <= MAX_SYNC_OBJECTS, "fetch graph limit exceeded");
            match (self.overlay_object(&id, &incoming, &mut looked_up)?, kind) {
                (Object::Commit(c), "commit") => {
                    pending.extend(c.parents.into_iter().map(|id| (id, "commit")));
                    pending.push((c.tree, "tree"));
                }
                (Object::Tree(tree), "tree") => {
                    self.snapshot_budget(&tree, &incoming, &mut looked_up, &mut sizes)?;
                    pending.extend(tree.into_values().map(|id| (id, "blob")));
                }
                (Object::Blob(_), "blob") => (),
                _ => bail!("invalid fetch object type"),
            }
        }
        ensure!(incoming.keys().all(|id| looked_up.contains(id)), "unreachable fetch object");
        Ok(())
    }

    fn upload_records(&self, head: &str, expected: Option<&str>) -> Result<Vec<ObjectRecord>> {
        let mut stack = vec![head.to_string()];
        let mut seen = HashSet::new();
        let mut records = Vec::new();
        let mut bytes = 0usize;
        let mut looked_up = HashSet::new();
        let mut sizes = BTreeMap::new();
        while let Some(id) = stack.pop() {
            if Some(id.as_str()) == expected || !seen.insert(id.clone()) { continue; }
            let record = self.record(&id)?;
            charge_bytes(&mut bytes, record.data.len(), MAX_TRANSFER)?;
            ensure!(records.len() < MAX_SYNC_OBJECTS, "push exceeds transfer limit");
            looked_up.insert(id.clone());
            ensure!(looked_up.len() <= MAX_SYNC_OBJECTS, "push lookup limit exceeded");
            match record.decode()? {
                Object::Commit(commit) => { stack.extend(commit.parents); stack.push(commit.tree); }
                Object::Tree(tree) => {
                    self.snapshot_budget(&tree, &BTreeMap::new(), &mut looked_up, &mut sizes)?;
                    stack.extend(tree.into_values());
                },
                Object::Blob(_) => (),
            }
            records.push(record);
        }
        Ok(records)
    }
}

fn is_local_commit(commit: &Commit) -> bool {
    commit.author_id.len() == 32
        && commit.author_id.bytes().all(|b| b == b'0')
        && commit.username == "local"
}

fn reauthor_local_commits(
    head: &str,
    objects: Vec<ObjectRecord>,
    user: &User,
) -> Result<(String, Vec<ObjectRecord>, Vec<ObjectRecord>, usize)> {
    let mut record_map: BTreeMap<String, ObjectRecord> = BTreeMap::new();
    let mut commits: BTreeMap<String, Commit> = BTreeMap::new();
    for record in objects {
        if let Ok(Object::Commit(commit)) = record.decode() {
            commits.insert(record.id.clone(), commit);
        }
        record_map.insert(record.id.clone(), record);
    }

    // Iterative post-order DAG traversal bounded by record_map.len().
    let mut stack: Vec<(String, bool)> = vec![(head.to_owned(), false)];
    let mut visited: HashSet<String> = HashSet::new();
    let mut order: Vec<String> = Vec::new();
    while let Some((id, expanded)) = stack.pop() {
        if expanded {
            order.push(id);
            continue;
        }
        if !commits.contains_key(&id) || !visited.insert(id.clone()) {
            continue;
        }
        stack.push((id.clone(), true));
        if let Some(commit) = commits.get(&id) {
            for parent in commit.parents.iter().rev() {
                if commits.contains_key(parent) && !visited.contains(parent) {
                    stack.push((parent.clone(), false));
                }
            }
        }
    }

    let mut id_remap: BTreeMap<String, String> = BTreeMap::new();
    let mut new_records: Vec<ObjectRecord> = Vec::new();
    let mut rewritten_count = 0usize;
    let mut removed_ids: HashSet<String> = HashSet::new();

    for old_id in order {
        let Some(orig) = commits.get(&old_id) else { continue };
        let new_parents: Vec<String> = orig
            .parents
            .iter()
            .map(|p| id_remap.get(p).cloned().unwrap_or_else(|| p.clone()))
            .collect();
        let parents_changed = new_parents != orig.parents;
        let local = is_local_commit(orig);
        if !local && !parents_changed {
            continue;
        }
        let mut updated = orig.clone();
        updated.parents = new_parents;
        if local {
            updated.author_id = user.id.clone();
            updated.username = user.username.clone();
            updated.display_name = user.display_name.clone();
            rewritten_count += 1;
        }
        let new_rec = Object::Commit(updated).record()?;
        if new_rec.id != old_id {
            id_remap.insert(old_id.clone(), new_rec.id.clone());
            removed_ids.insert(old_id);
        }
        new_records.push(new_rec);
    }

    // Drop old rewritten commit records and insert new records (deduplicated).
    let mut final_map: BTreeMap<String, ObjectRecord> = BTreeMap::new();
    for (id, rec) in record_map {
        if !removed_ids.contains(&id) {
            final_map.insert(id, rec);
        }
    }
    for rec in &new_records {
        final_map.insert(rec.id.clone(), rec.clone());
    }

    let mut bytes = 0usize;
    for rec in final_map.values() {
        charge_bytes(&mut bytes, rec.data.len(), MAX_TRANSFER)?;
    }
    ensure!(final_map.len() <= MAX_SYNC_OBJECTS, "push exceeds transfer limit");

    let new_head = id_remap.get(head).cloned().unwrap_or_else(|| head.to_owned());
    Ok((new_head, final_map.into_values().collect(), new_records, rewritten_count))
}

fn lock_workspace(meta: &Path) -> Result<fs::File> {
    let path = meta.join("workspace.lock");
    let file = fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path);
    let file = match file {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            check_node(&path, false)?;
            fs::OpenOptions::new().read(true).write(true).open(&path)?
        }
        Err(error) => return Err(error.into()),
    };
    file.try_lock().map_err(|error| anyhow::anyhow!("cannot lock workspace: {error}"))?;
    Ok(file)
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn validate_node(meta: &fs::Metadata, directory: bool) -> Result<()> {
    ensure!(!is_reparse_or_symlink(meta), "reparse points are unsupported");
    ensure!(if directory { meta.is_dir() } else { meta.is_file() }, "unsupported filesystem entry");
    Ok(())
}

fn check_node(path: &Path, directory: bool) -> Result<()> { validate_node(&fs::symlink_metadata(path)?, directory) }

fn read_bounded(path: &Path, max: usize) -> Result<Vec<u8>> {
    check_node(path, false)?;
    let mut data = Vec::new();
    fs::File::open(path)?.take((max + 1) as u64).read_to_end(&mut data)?;
    ensure!(data.len() <= max, "file exceeds size limit");
    Ok(data)
}

fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    #[cfg(test)] recovery_tests::checkpoint("atomic-temp")?;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("path has no parent")?)?;
    #[cfg(test)] recovery_tests::checkpoint("atomic-write")?;
    tmp.write_all(data)?;
    #[cfg(test)] recovery_tests::checkpoint("atomic-sync")?;
    tmp.as_file().sync_all()?;
    #[cfg(test)] recovery_tests::checkpoint("atomic-persist")?;
    tmp.persist(path)?;
    #[cfg(test)] recovery_tests::checkpoint("atomic-persisted")?;
    Ok(())
}

fn validate_origin(origin: &Url) -> Result<()> {
    let loopback = matches!(origin.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    ensure!((origin.scheme() == "https" || origin.scheme() == "http" && loopback)
        && origin.username().is_empty() && origin.password().is_none()
        && origin.path() == "/" && origin.query().is_none() && origin.fragment().is_none(),
        "server must be an HTTPS origin or loopback HTTP origin");
    Ok(())
}

enum TokenSource {
    Env,
    Store,
}

impl TokenSource {
    fn label(&self) -> &'static str {
        match self {
            TokenSource::Env => "FORGE_TOKEN environment variable",
            TokenSource::Store => "saved credential store",
        }
    }
}

fn sanitize_terminal_text(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn read_env_token() -> Result<Option<String>> {
    match env::var_os("FORGE_TOKEN") {
        None => Ok(None),
        Some(raw) => {
            let text = raw
                .into_string()
                .map_err(|_| anyhow::anyhow!("FORGE_TOKEN must be valid UTF-8"))?;
            if text.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(
                    credentials::validate_token(&text).context("invalid FORGE_TOKEN")?,
                ))
            }
        }
    }
}

fn resolve_token_opt(origin: &Url) -> Result<Option<(String, TokenSource)>> {
    if let Some(token) = read_env_token()? {
        return Ok(Some((token, TokenSource::Env)));
    }
    if let Some(token) = credentials::load_token(origin)? {
        return Ok(Some((token, TokenSource::Store)));
    }
    Ok(None)
}

fn resolve_token(origin: &Url) -> Result<(String, TokenSource)> {
    resolve_token_opt(origin)?.with_context(|| {
        format!(
            "no token configured for {}; run `flow login` or `flow connect`, or set FORGE_TOKEN",
            origin.origin().ascii_serialization()
        )
    })
}

fn warn_if_env_token_overrides(saved_token: &str) {
    match env::var_os("FORGE_TOKEN") {
        Some(raw) => {
            let differs = match raw.into_string() {
                Ok(env_val) => !env_val.trim().is_empty() && env_val.trim() != saved_token,
                Err(_) => true,
            };
            if differs {
                println!("Warning: FORGE_TOKEN is currently set in this terminal and overrides your saved login.");
                println!("Clear it so `flow` uses your saved credential:");
                println!("  PowerShell: Remove-Item Env:FORGE_TOKEN");
                println!("  Bash/Zsh:   unset FORGE_TOKEN");
            }
        }
        None => {}
    }
}

fn verify_and_save_token(origin: &Url, raw_token: &str) -> Result<()> {
    let token = credentials::validate_token(raw_token)?;
    let api = Api::with_token(origin.clone(), token.clone())?;
    let id: Identity = api.send(Method::GET, "/api/v1/me", None)?;
    let location = credentials::save_token(origin, &token)?;
    println!(
        "Verified and saved login as {} ({}) in {location}",
        sanitize_terminal_text(&id.user.username),
        sanitize_terminal_text(&id.user.display_name)
    );
    warn_if_env_token_overrides(&token);
    Ok(())
}

struct Api { client: Client, origin: Url, token: String }
impl Api {
    fn with_token(origin: Url, token: String) -> Result<Self> {
        validate_origin(&origin)?;
        let token = credentials::validate_token(&token)?;
        Ok(Self {
            client: Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(45)).build()?,
            origin,
            token,
        })
    }

    fn connect(origin: Url) -> Result<Self> {
        validate_origin(&origin)?;
        let (token, _) = resolve_token(&origin)?;
        Self::with_token(origin, token)
    }

    fn send<T: DeserializeOwned>(&self, method: Method, path: &str, body: Option<Value>) -> Result<T> {
        let request = self.client.request(method, self.origin.join(path)?).bearer_auth(&self.token);
        let mut response = if let Some(body) = body { request.json(&body) } else { request }.send()?;
        let status = response.status();
        let mut data = Vec::new();
        (&mut response).take(17 * 1024 * 1024 + 1).read_to_end(&mut data)?;
        ensure!(data.len() <= 17 * 1024 * 1024, "response exceeds size limit");
        if !status.is_success() {
            let details = serde_json::from_slice::<Value>(&data).unwrap_or_default();
            // Re-serialize to keep any remote terminal control characters escaped.
            bail!("server returned {status}: {details}");
        }
        Ok(serde_json::from_slice(&data)?)
    }
}

#[derive(Deserialize)]
struct Fetch { objects: Vec<ObjectRecord>, refs: Vec<Branch> }
#[derive(Deserialize)]
struct Branch { name: String, head: Option<String> }
#[derive(Deserialize)]
struct User { id: String, username: String, display_name: String }
#[derive(Deserialize)]
struct Identity { user: User }

fn encode_query(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn conflict_workspace_path(target: &str, branches: &[String]) -> Result<String> {
    validate_branch(target)?;
    let mut query = format!("?target={}", encode_query(target));
    for branch in branches {
        validate_branch(branch)?;
        ensure!(branch != target, "branch must differ from target");
        query.push_str("&branch=");
        query.push_str(&encode_query(branch));
    }
    Ok(query)
}

fn run_conflict(origin: Url, command: ConflictCommand) -> Result<()> {
    let api = Api::connect(origin)?;
    let print = |value: &Value| -> Result<()> { println!("{}", serde_json::to_string_pretty(value)?); Ok(()) };
    match command {
        ConflictCommand::Workspace { repo, target, branch } => {
            let base = repo_path(&repo)?;
            let query = conflict_workspace_path(&target, &branch)?;
            let value: Value = api.send(Method::GET, &format!("{base}/conflicts{query}"), None)?;
            print(&value)?;
        }
        ConflictCommand::Candidates { repo, target, branch } => {
            let base = repo_path(&repo)?;
            let query = conflict_workspace_path(&target, &branch)?;
            let value: Value = api.send(Method::GET, &format!("{base}/conflicts{query}"), None)?;
            let output = json!({
                "repo": value.get("repo").cloned().unwrap_or(Value::Null),
                "target": value.get("target").cloned().unwrap_or(Value::Null),
                "target_head": value.get("target_head").cloned().unwrap_or(Value::Null),
                "common_base": value.get("common_base").cloned().unwrap_or(Value::Null),
                "candidates": value.get("candidates").cloned().unwrap_or(json!([])),
            });
            print(&output)?;
        }
        ConflictCommand::Workspaces { repo } => {
            let base = repo_path(&repo)?;
            let response: Value = api.send(Method::GET, &format!("{base}/prs"), None)?;
            let mut by_target: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            if let Some(items) = response.get("items").and_then(Value::as_array) {
                for pr in items {
                    if pr.get("status").and_then(Value::as_str) != Some("open") {
                        continue;
                    }
                    let Some(target) = pr.get("target").and_then(Value::as_str) else { continue; };
                    by_target.entry(target.to_owned()).or_default().push(pr.clone());
                }
            }
            let workspaces: Vec<Value> = by_target
                .into_iter()
                .map(|(target, open_prs)| json!({"target": target, "open_prs": open_prs}))
                .collect();
            print(&json!({"repository": repo, "workspaces": workspaces}))?;
        }
        ConflictCommand::Path { repo, reference, path } => {
            let base = repo_path(&repo)?;
            validate_branch(&reference)?;
            validate_path(&path)?;
            let value: Value = api.send(
                Method::GET,
                &format!("{base}/blob?ref={}&path={}", encode_query(&reference), encode_query(&path)),
                None,
            )?;
            print(&value)?;
        }
        ConflictCommand::Pr { repo, number } => {
            let base = repo_path(&repo)?;
            let value: Value = api.send(Method::GET, &format!("{base}/prs/{number}"), None)?;
            print(&value)?;
        }
        ConflictCommand::Proposals { repo, target, branch } => {
            let base = repo_path(&repo)?;
            let query = conflict_workspace_path(&target, &branch)?;
            let value: Value = api.send(Method::GET, &format!("{base}/conflicts{query}"), None)?;
            let output = json!({
                "repo": value.get("repo").cloned().unwrap_or(Value::Null),
                "target": value.get("target").cloned().unwrap_or(Value::Null),
                "proposals": value.get("proposals").cloned().unwrap_or(json!([])),
            });
            print(&output)?;
        }
        ConflictCommand::Proposal { repo, id } => {
            let base = repo_path(&repo)?;
            ensure!(
                id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "proposal id must be 32 hex characters"
            );
            let value: Value = api.send(Method::GET, &format!("{base}/conflicts/proposals/{id}"), None)?;
            print(&value)?;
        }
        ConflictCommand::SubmitProposal { repo, target, path, rationale } => {
            let base = repo_path(&repo)?;
            validate_branch(&target)?;
            validate_path(&path)?;
            let rationale = rationale.unwrap_or_default();
            ensure!(rationale.len() <= 2000 && !rationale.contains('\0'), "rationale must be at most 2000 characters");
            let mut data = Vec::new();
            {
                let stdin = std::io::stdin();
                stdin.lock().take((1024 * 1024 + 1) as u64).read_to_end(&mut data)?;
            }
            ensure!(data.len() <= 1024 * 1024, "proposal content exceeds 1 MiB text limit");
            let content = String::from_utf8(data).context("proposal content must be UTF-8 text")?;
            ensure!(!content.contains('\0'), "proposal content must be text without NUL bytes");
            let body = json!({"target": target, "path": path, "content": content, "rationale": rationale});
            let value: Value = api.send(Method::POST, &format!("{base}/conflicts/proposals"), Some(body))?;
            print(&value)?;
        }
    }
    Ok(())
}

fn repo_path(repository: &str) -> Result<String> {
    let segments: Vec<_> = repository.split('/').collect();
    ensure!(segments.len() == 2 && segments.iter().all(|segment| !segment.is_empty() && segment.len() <= 64 &&
        segment.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte))),
        "repository must be owner/name");
    Ok(format!("/api/v1/repos/{repository}"))
}

fn normalize_add_path(raw: &str) -> Result<String> {
    let normalized = raw.replace('\\', "/");
    let mut s = normalized.as_str();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    if s == "." || s.is_empty() {
        return Ok(String::new());
    }
    ensure!(!s.starts_with('/'), "use a repository-relative path (e.g. docs), not an absolute path: {raw}");
    let trimmed = s.trim_end_matches('/');
    if trimmed == "." || trimmed.is_empty() {
        return Ok(String::new());
    }
    validate_path(trimmed)?;
    Ok(trimmed.to_owned())
}

fn collect_dir_files(
    w: &Workspace,
    rel_dir: &str,
    tree: &Tree,
    flowignore: &ignore::FlowIgnore,
    force: bool,
    out: &mut Vec<String>,
) -> Result<()> {
    let dir_path = if rel_dir.is_empty() {
        check_node(&w.root, true)?;
        w.root.clone()
    } else {
        let (path, meta) = w.resolve_entry(rel_dir)?;
        let meta = meta.context("directory not found")?;
        validate_node(&meta, true)?;
        path
    };
    let mut entries: Vec<_> = fs::read_dir(&dir_path)?.collect::<std::result::Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name().into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF-8 filename in directory"))?;
        if name.eq_ignore_ascii_case(".forge") || name.eq_ignore_ascii_case(".git") {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        let child = if rel_dir.is_empty() { name } else { format!("{rel_dir}/{name}") };
        if is_reparse_or_symlink(&meta) {
            let child_prefix = format!("{child}/");
            let tracked = tree.contains_key(&child)
                || tree.keys().any(|k| k.starts_with(&child_prefix))
                || w.state.staged.contains_key(&child)
                || w.state.staged.keys().any(|k| k.starts_with(&child_prefix));
            if tracked {
                validate_node(&meta, meta.is_dir())?;
            }
            // Never traverse or report untracked symlinks/reparse points (e.g. Flutter plugin links).
            continue;
        }
        let is_dir = meta.is_dir();
        validate_node(&meta, is_dir)?;
        if is_dir {
            if !force && flowignore.is_ignored(&child, true) && !flowignore.may_unignore_inside(&child) {
                let child_prefix = format!("{child}/");
                if !tree.keys().any(|k| k.starts_with(&child_prefix)) {
                    continue;
                }
            }
            collect_dir_files(w, &child, tree, flowignore, force, out)?;
        } else {
            validate_path(&child)?;
            if !force && !tree.contains_key(&child) && flowignore.is_ignored(&child, false) {
                continue;
            }
            out.push(child);
        }
    }
    Ok(())
}

fn collect_untracked_files(
    w: &Workspace,
    rel_dir: &str,
    tree: &Tree,
    flowignore: &ignore::FlowIgnore,
    out: &mut Vec<String>,
    ignored_count: &mut usize,
) -> Result<()> {
    let dir_path = if rel_dir.is_empty() {
        check_node(&w.root, true)?;
        w.root.clone()
    } else {
        let (path, meta) = w.resolve_entry(rel_dir)?;
        let meta = meta.context("directory not found")?;
        validate_node(&meta, true)?;
        path
    };
    let mut entries: Vec<_> = fs::read_dir(&dir_path)?.collect::<std::result::Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name().into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF-8 filename in directory"))?;
        if name.eq_ignore_ascii_case(".forge") || name.eq_ignore_ascii_case(".git") {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        let child = if rel_dir.is_empty() { name } else { format!("{rel_dir}/{name}") };
        if is_reparse_or_symlink(&meta) {
            let child_prefix = format!("{child}/");
            let tracked = tree.contains_key(&child)
                || tree.keys().any(|k| k.starts_with(&child_prefix))
                || w.state.staged.contains_key(&child)
                || w.state.staged.keys().any(|k| k.starts_with(&child_prefix));
            if tracked {
                validate_node(&meta, meta.is_dir())?;
            }
            // Never traverse or report untracked symlinks/reparse points (e.g. Flutter plugin links).
            continue;
        }
        let is_dir = meta.is_dir();
        validate_node(&meta, is_dir)?;
        if is_dir {
            if flowignore.is_ignored(&child, true) && !flowignore.may_unignore_inside(&child) {
                let child_prefix = format!("{child}/");
                if !tree.keys().any(|k| k.starts_with(&child_prefix))
                    && !w.state.staged.keys().any(|k| k.starts_with(&child_prefix))
                {
                    *ignored_count += 1;
                    continue;
                }
            }
            collect_untracked_files(w, &child, tree, flowignore, out, ignored_count)?;
        } else {
            validate_path(&child)?;
            if tree.contains_key(&child) || w.state.staged.contains_key(&child) {
                continue;
            }
            if flowignore.is_ignored(&child, false) {
                *ignored_count += 1;
                continue;
            }
            out.push(child);
        }
    }
    Ok(())
}

fn ensure_safe_parents(root: &Path, rel_path: &str) -> Result<PathBuf> {
    validate_path(rel_path)?;
    let mut cur = root.to_path_buf();
    let mut parts = rel_path.split('/').peekable();
    while let Some(part) = parts.next() {
        cur.push(part);
        let is_dir = parts.peek().is_some();
        match fs::symlink_metadata(&cur) {
            Ok(meta) => validate_node(&meta, is_dir)?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if is_dir {
                    fs::create_dir(&cur)?;
                }
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(cur)
}

fn matches_prefix(path: &str, rel: &str) -> bool {
    rel.is_empty() || path == rel || path.starts_with(&format!("{rel}/"))
}

fn download(w: &mut Workspace, api: &Api, want: &str) -> Result<Option<String>> {
    let remote = w.remote()?;
    let have: Vec<&str> = w.state.remote_heads.get(want).and_then(|head| head.as_deref()).into_iter().collect();
    let response: Fetch = api.send(Method::POST, &format!("{remote}/sync/fetch"), Some(json!({"wants":[want],"have":have})))?;
    let head = response.refs.iter().find(|b| b.name == want).context("missing requested ref")?.head.clone();
    w.preflight_fetch(&response, head.as_deref())?;
    for object in response.objects { w.write_record(&object)?; }
    w.state.remote_heads.insert(want.into(), head.clone());
    Ok(head)
}

fn is_ancestor(w: &Workspace, ancestor: &str, descendant: &str) -> Result<bool> {
    let mut queue = vec![descendant.to_owned()];
    let mut seen = HashSet::new();
    while let Some(id) = queue.pop() {
        if id == ancestor { return Ok(true); }
        if seen.insert(id.clone()) {
            ensure!(seen.len() <= 10_000, "commit traversal limit exceeded");
            queue.extend(w.commit(&id)?.parents);
        }
    }
    Ok(false)
}

fn run(args: Args) -> Result<()> {
    match args.command {
        Command::Init { path } => {
            let root = match path {
                Some(path) => {
                    if fs::symlink_metadata(&path).is_err() { fs::create_dir_all(&path)?; }
                    path
                }
                None => env::current_dir()?,
            };
            Workspace::init(&root, None, None)?;
            println!("Initialized FlowState workspace");
        }
        Command::Login => {
            validate_origin(&args.server)?;
            let origin_key = credentials::normalize_origin_key(&args.server)?;
            println!("Logging in to {origin_key}");
            if matches!(args.server.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")) {
                println!("Hint: pass --server <url> or set FORGE_SERVER if this is not your server.");
            }
            let raw = purge::read_password_hidden("Paste FlowState token (hidden): ")?;
            ensure!(!raw.trim().is_empty(), "token is required; aborted");
            verify_and_save_token(&args.server, &raw)?;
        }
        Command::Logout => {
            validate_origin(&args.server)?;
            let origin_key = credentials::normalize_origin_key(&args.server)?;
            if credentials::delete_token(&args.server)? {
                println!("Removed saved login for {origin_key}");
            } else {
                println!("No saved login found for {origin_key}");
            }
            if env::var_os("FORGE_TOKEN").is_some_and(|v| !v.to_string_lossy().trim().is_empty()) {
                println!("Note: FORGE_TOKEN is still set in this terminal session.");
                println!("  PowerShell: Remove-Item Env:FORGE_TOKEN");
                println!("  Bash/Zsh:   unset FORGE_TOKEN");
            }
        }
        Command::Connect { repo } => {
            let root = env::current_dir()?;
            let in_workspace = root.ancestors().any(|p| p.join(".forge").is_dir());
            let mut w = if in_workspace {
                Workspace::open()?
            } else {
                let answer = purge::read_line_prompt(&format!(
                    "No FlowState workspace found in {}. Initialize here? [Y/n]: ",
                    root.display()
                ))?;
                let trimmed = answer.trim().to_ascii_lowercase();
                if !trimmed.is_empty() && trimmed != "y" && trimmed != "yes" {
                    println!("Cancelled.");
                    return Ok(());
                }
                Workspace::init(&root, None, None)?
            };

            let default_origin = w.state.origin.clone().unwrap_or_else(|| args.server.to_string());
            let server_input = purge::read_line_prompt(&format!("Server URL [{default_origin}]: "))?;
            let origin_raw = if server_input.trim().is_empty() {
                default_origin
            } else {
                server_input.trim().to_owned()
            };
            let origin = Url::parse(&origin_raw)
                .map_err(|_| anyhow::anyhow!("invalid server URL; enter a valid https:// or loopback http:// origin"))?;
            validate_origin(&origin)?;

            let repo_raw = if let Some(passed) = repo {
                passed
            } else {
                let default_repo = w.state.remote.clone().unwrap_or_default();
                let prompt = if default_repo.is_empty() {
                    "Repository (owner/name): ".to_owned()
                } else {
                    format!("Repository (owner/name) [{default_repo}]: ")
                };
                let entered = purge::read_line_prompt(&prompt)?;
                if entered.trim().is_empty() {
                    default_repo
                } else {
                    entered.trim().to_owned()
                }
            };
            ensure!(!repo_raw.is_empty(), "repository (owner/name) is required");
            repo_path(&repo_raw)?;

            let origin_str = origin.to_string();
            if w.state.remote.as_deref() != Some(repo_raw.as_str())
                || w.state.origin.as_deref() != Some(origin_str.as_str())
            {
                w.state.remote_heads.clear();
            }
            w.state.remote = Some(repo_raw.clone());
            w.state.origin = Some(origin_str.clone());
            w.save()?;
            println!("Linked remote {repo_raw} on {origin_str}");

            let mut needs_prompt = false;
            match resolve_token_opt(&origin) {
                Ok(Some((existing_token, source))) => {
                    match Api::with_token(origin.clone(), existing_token)
                        .and_then(|api| api.send::<Identity>(Method::GET, "/api/v1/me", None))
                    {
                        Ok(id) => println!(
                            "Verified server connection as {} ({}) via {}",
                            sanitize_terminal_text(&id.user.username),
                            sanitize_terminal_text(&id.user.display_name),
                            source.label()
                        ),
                        Err(err) => {
                            let msg = err.to_string();
                            println!(
                                "Warning: could not verify token from {} against {origin_str}: {err:#}",
                                source.label()
                            );
                            if msg.contains("server returned 401 ") {
                                needs_prompt = true;
                            }
                        }
                    }
                }
                Ok(None) => {
                    println!(
                        "No token configured for {}.",
                        credentials::normalize_origin_key(&origin)?
                    );
                    needs_prompt = true;
                }
                Err(err) => {
                    println!("Warning: could not read existing token: {err:#}");
                }
            }
            if needs_prompt {
                let raw = purge::read_password_hidden("Paste FlowState token (hidden, Enter to skip): ")?;
                if raw.trim().is_empty() {
                    println!("Skipped saving token. Run `flow login` or `flow connect` later, or set FORGE_TOKEN.");
                } else if let Err(err) = verify_and_save_token(&origin, &raw) {
                    println!("Warning: token was not saved: {err:#}");
                }
            }

            let mut cursor = w.head().map(str::to_owned);
            let mut steps = 0usize;
            while let Some(id) = cursor {
                if steps >= 1000 { break; }
                steps += 1;
                if let Ok(commit) = w.commit(&id) {
                    if is_local_commit(&commit) {
                        println!("Note: branch '{}' has commit(s) authored as 'local'; `flow push` will automatically re-author them with your FlowState identity once your token is valid.", w.state.branch);
                        break;
                    }
                    cursor = commit.parents.first().cloned();
                } else {
                    break;
                }
            }
        }
        Command::RepoCreate { name } => {
            let api = Api::connect(args.server)?;
            let response: Value = match api.send(Method::POST, "/api/v1/repos", Some(json!({"name":name}))) {
                Ok(value) => value,
                Err(error) if error.to_string().contains("401 Unauthorized") => {
                    return Err(error.context("repo-create requires a web session token (PATs cannot create repos); create the repo in the web UI, then link with `flow remote add owner/name` or `flow clone owner/name <dir>`"));
                }
                Err(error) => return Err(error),
            };
            println!("{response}");
        }
        Command::Clone { repository, directory } => {
            repo_path(&repository)?;
            let api = Api::connect(args.server)?;
            // An existing directory is allowed: checkout's preflight refuses to overwrite a
            // local file that differs from the remote blob, so real conflicts still abort.
            if fs::symlink_metadata(&directory).is_ok() { check_node(&directory, true)?; }
            else { fs::create_dir(&directory)?; }
            let mut w = Workspace::init(&directory, Some(repository), Some(api.origin.to_string()))?;
            let head = download(&mut w, &api, "main")?;
            let mut after = w.state.clone();
            after.heads.insert("main".into(), head);
            w.checkout_transaction(recovery::Operation::Clone, after)?;
            println!("Cloned into {:?}", directory);
        }
        Command::Conflict { command } => {
            run_conflict(args.server, command)?;
        }
        Command::Mcp => {
            mcp::serve(args.server.as_str())?;
        }
        Command::Recover => {
            let mut w = Workspace::open_recovery()?;
            w.recover_pending()?;
            println!("Checkout recovery complete (or no checkout pending)");
        }
        command => {
            let mut w = Workspace::open()?;
            match command {
                Command::Status { json: as_json, untracked: include_untracked, tracked_only } => {
                    let tree = w.tree(w.head())?;
                    let scan_untracked = include_untracked || (as_json && !tracked_only);
                    let mut staged = Vec::new();
                    for (path, entry) in &w.state.staged {
                        let kind = match entry {
                            None => "delete",
                            Some(_) if tree.contains_key(path) => "modify",
                            Some(_) => "add",
                        };
                        staged.push(json!({"path": path, "kind": kind}));
                    }
                    let mut modified = Vec::new();
                    let mut deleted = Vec::new();
                    for (path, id) in &tree {
                        if w.state.staged.contains_key(path) { continue; }
                        let file = w.file(path)?;
                        match fs::symlink_metadata(&file) {
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound => deleted.push(path.clone()),
                            Err(err) => return Err(err.into()),
                            Ok(_) if Object::Blob(read_bounded(&file, MAX_BLOB)?).record()?.id != *id => modified.push(path.clone()),
                            Ok(_) => (),
                        }
                    }
                    let mut untracked = Vec::new();
                    let mut ignored_count = 0usize;
                    if scan_untracked {
                        let flowignore = ignore::FlowIgnore::load(&w.root)?;
                        collect_untracked_files(&w, "", &tree, &flowignore, &mut untracked, &mut ignored_count)?;
                    }
                    if as_json {
                        let remote_head = w.state.remote_heads.get(&w.state.branch).and_then(|h| h.as_deref());
                        println!("{}", serde_json::to_string_pretty(&json!({
                            "branch": w.state.branch,
                            "head": w.head(),
                            "remote": w.state.remote,
                            "origin": w.state.origin,
                            "remote_head": remote_head,
                            "staged": staged,
                            "modified": modified,
                            "deleted": deleted,
                            "untracked": untracked,
                            "ignored_count": ignored_count,
                        }))?);
                    } else {
                        println!("On branch {}", w.state.branch);
                        for path in w.state.staged.keys() { println!("staged {path}"); }
                        for path in &deleted { println!("deleted {path}"); }
                        for path in &modified { println!("modified {path}"); }
                        for path in &untracked { println!("untracked {path}"); }
                    }
                }
                Command::Tracked => {
                    let tree = w.tree(w.head())?;
                    let mut tracked: BTreeSet<String> = tree.into_keys().collect();
                    for (path, entry) in &w.state.staged {
                        match entry {
                            Some(_) => { tracked.insert(path.clone()); }
                            None => { tracked.remove(path); }
                        }
                    }
                    for path in tracked {
                        println!("{path}");
                    }
                }
                Command::Add { force, paths } => {
                    let tree = w.tree(w.head())?;
                    let flowignore = ignore::FlowIgnore::load(&w.root)?;
                    let mut staged_updates: Vec<(String, Option<String>)> = Vec::new();
                    for raw in paths {
                        let rel = normalize_add_path(&raw)?;
                        if rel.is_empty() {
                            let mut files = Vec::new();
                            collect_dir_files(&w, "", &tree, &flowignore, force, &mut files)?;
                            let found: HashSet<&str> = files.iter().map(String::as_str).collect();
                            for file_rel in &files {
                                let file = w.file(file_rel)?;
                                let id = w.write_object(&Object::Blob(read_bounded(&file, MAX_BLOB)?))?;
                                staged_updates.push((file_rel.clone(), Some(id)));
                            }
                            for tracked in tree.keys() {
                                if !found.contains(tracked.as_str()) {
                                    staged_updates.push((tracked.clone(), None));
                                }
                            }
                            continue;
                        }
                        let (target, meta) = w.resolve_entry(&rel)?;
                        match meta {
                            Some(meta) if meta.is_dir() => {
                                let mut files = Vec::new();
                                collect_dir_files(&w, &rel, &tree, &flowignore, force, &mut files)?;
                                let prefix = format!("{rel}/");
                                let found: HashSet<&str> = files.iter().map(String::as_str).collect();
                                let tracked_under: Vec<_> = tree.keys().filter(|p| p.starts_with(&prefix)).cloned().collect();
                                if !force && files.is_empty() && tracked_under.is_empty() {
                                    if let Some((true, rule)) = flowignore.matched_rule(&rel, true) {
                                        bail!("directory is ignored by .flowignore (use --force to stage): {rel} (rule: {rule})");
                                    }
                                    bail!("directory has no files to stage: {rel}");
                                }
                                for file_rel in &files {
                                    let file = w.file(file_rel)?;
                                    let id = w.write_object(&Object::Blob(read_bounded(&file, MAX_BLOB)?))?;
                                    staged_updates.push((file_rel.clone(), Some(id)));
                                }
                                for tracked in tracked_under {
                                    if !found.contains(tracked.as_str()) {
                                        staged_updates.push((tracked, None));
                                    }
                                }
                            }
                            Some(_) => {
                                if !force && !tree.contains_key(&rel) {
                                    if let Some((true, rule)) = flowignore.matched_rule(&rel, false) {
                                        bail!("path is ignored by .flowignore (use --force to stage): {rel} (rule: {rule})");
                                    }
                                }
                                let id = w.write_object(&Object::Blob(read_bounded(&target, MAX_BLOB)?))?;
                                staged_updates.push((rel, Some(id)));
                            }
                            None => {
                                if tree.contains_key(&rel) {
                                    staged_updates.push((rel, None));
                                } else {
                                    let prefix = format!("{rel}/");
                                    let tracked_under: Vec<_> = tree.keys().filter(|p| p.starts_with(&prefix)).cloned().collect();
                                    ensure!(!tracked_under.is_empty(), "path not found: {rel}");
                                    for tracked in tracked_under {
                                        staged_updates.push((tracked, None));
                                    }
                                }
                            }
                        }
                    }
                    for (path, id) in staged_updates {
                        w.state.staged.insert(path, id);
                    }
                    w.save()?;
                }
                Command::Unstage { paths } => {
                    let mut to_remove: Vec<String> = Vec::new();
                    for raw in paths {
                        let rel = normalize_add_path(&raw)?;
                        let matched: Vec<_> = w.state.staged.keys()
                            .filter(|k| matches_prefix(k, &rel))
                            .cloned()
                            .collect();
                        ensure!(!matched.is_empty(), "no staged changes matching: {raw}");
                        for key in matched {
                            if !to_remove.contains(&key) {
                                to_remove.push(key);
                            }
                        }
                    }
                    for key in &to_remove {
                        w.state.staged.remove(key);
                    }
                    w.save()?;
                    for key in to_remove {
                        println!("unstaged {key}");
                    }
                }
                Command::Discard { paths } => {
                    ensure!(w.head().is_some(), "no commits yet; use `flow unstage` to unstage files");
                    let tree = w.tree(w.head())?;
                    let mut targets: Vec<String> = Vec::new();
                    for raw in paths {
                        let rel = normalize_add_path(&raw)?;
                        let matched: Vec<_> = tree.keys()
                            .filter(|k| matches_prefix(k, &rel))
                            .cloned()
                            .collect();
                        ensure!(
                            !matched.is_empty(),
                            "no tracked files matching: {raw} (untracked files are never deleted by discard)"
                        );
                        for key in matched {
                            if !targets.contains(&key) {
                                targets.push(key);
                            }
                        }
                    }
                    let mut total_bytes = 0usize;
                    let mut restored: Vec<(String, Vec<u8>, bool)> = Vec::new();
                    for key in &targets {
                        let id = &tree[key];
                        let Object::Blob(bytes) = w.record(id)?.decode()? else {
                            bail!("expected blob object for {key}");
                        };
                        charge_bytes(&mut total_bytes, bytes.len(), MAX_SNAPSHOT)?;
                        let file = w.file(key)?;
                        let unchanged = match fs::symlink_metadata(&file) {
                            Ok(_) => Object::Blob(read_bounded(&file, MAX_BLOB)?).record()?.id == *id,
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                            Err(err) => return Err(err.into()),
                        };
                        restored.push((key.clone(), bytes, unchanged));
                    }
                    let mut unstaged_count = 0usize;
                    for (key, bytes, unchanged) in restored {
                        if !unchanged {
                            let target = ensure_safe_parents(&w.root, &key)?;
                            atomic_write(&target, &bytes)?;
                            println!("discarded {key}");
                        }
                        if w.state.staged.remove(&key).is_some() {
                            unstaged_count += 1;
                        }
                    }
                    if unstaged_count > 0 {
                        w.save()?;
                    }
                }
                Command::Ignore { command } => {
                    match command {
                        None | Some(IgnoreCommand::List) => {
                            let lines = ignore::read_lines(&w.root)?;
                            let active: Vec<_> = lines
                                .into_iter()
                                .map(|line| line.trim().to_owned())
                                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                                .collect();
                            if active.is_empty() {
                                println!("no ignore patterns configured");
                            } else {
                                for pattern in active {
                                    println!("{pattern}");
                                }
                            }
                        }
                        Some(IgnoreCommand::Add { patterns }) => {
                            let (added, skipped) = ignore::add_patterns(&w.root, &patterns)?;
                            for pattern in added {
                                println!("ignored {pattern}");
                            }
                            for pattern in skipped {
                                println!("already ignored {pattern}");
                            }
                        }
                        Some(IgnoreCommand::Remove { patterns }) => {
                            let (removed, missing) = ignore::remove_patterns(&w.root, &patterns)?;
                            for pattern in removed {
                                println!("removed {pattern}");
                            }
                            for pattern in missing {
                                println!("not found {pattern}");
                            }
                        }
                        Some(IgnoreCommand::Check { path }) => {
                            let rel = normalize_add_path(&path)?;
                            ensure!(!rel.is_empty(), "specify a path to check");
                            let is_dir = path.ends_with('/') || path.ends_with('\\')
                                || w.resolve_entry(&rel).ok().and_then(|(_, m)| m).is_some_and(|m| m.is_dir());
                            let flowignore = ignore::FlowIgnore::load(&w.root)?;
                            match flowignore.matched_rule(&rel, is_dir) {
                                Some((true, rule)) => println!("ignored {rel} (rule: {rule})"),
                                _ => println!("not ignored {rel}"),
                            }
                        }
                        Some(IgnoreCommand::Templates) => {
                            for tpl in ignore::TEMPLATES {
                                println!("{:<8} - {}", tpl.name, tpl.description);
                            }
                        }
                        Some(IgnoreCommand::Init { detect, dry_run, templates }) => {
                            let selected = if detect {
                                let names: Vec<String> = ignore::detect_templates(&w.root)
                                    .into_iter()
                                    .map(str::to_owned)
                                    .collect();
                                println!("Detected templates: {}", names.join(", "));
                                ignore::resolve_template_names(&names)?
                            } else if !templates.is_empty() {
                                ignore::resolve_template_names(&templates)?
                            } else {
                                ignore::prompt_templates(&w.root)?
                            };
                            let (added, skipped) = ignore::apply_templates(&w.root, &selected, dry_run)?;
                            if dry_run {
                                if added.is_empty() {
                                    println!("dry-run: no new patterns would be added");
                                } else {
                                    println!("dry-run: would add {} pattern(s):", added.len());
                                    for pattern in added {
                                        println!("  {pattern}");
                                    }
                                }
                            } else {
                                let names: Vec<_> = selected.iter().map(|t| t.name).collect();
                                println!(
                                    "Updated .flowignore from [{}] ({} added, {} already present)",
                                    names.join(", "),
                                    added.len(),
                                    skipped.len()
                                );
                            }
                        }
                    }
                }
                Command::Commit { message } => {
                    ensure!(!w.state.staged.is_empty(), "no staged changes");
                    let mut tree = w.tree(w.head())?;
                    for (path, id) in &w.state.staged {
                        if let Some(id) = id { tree.insert(path.clone(), id.clone()); } else { tree.remove(path); }
                    }
                    w.snapshot_budget(&tree, &BTreeMap::new(), &mut HashSet::new(), &mut BTreeMap::new())?;
                    let user = if w.state.remote.is_some() {
                        let api = w.api(args.server)?;
                        api.send::<Identity>(Method::GET, "/api/v1/me", None)?.user
                    } else {
                        User { id: "0".repeat(32), username: "local".into(), display_name: "Local".into() }
                    };
                    let commit = Commit {
                        tree: w.write_object(&Object::Tree(tree))?,
                        parents: w.head().map(str::to_owned).into_iter().collect(),
                        author_id: user.id, username: user.username, display_name: user.display_name,
                        timestamp: i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())?, message,
                    };
                    let id = w.write_object(&Object::Commit(commit))?;
                    w.state.heads.insert(w.state.branch.clone(), Some(id.clone()));
                    w.state.staged.clear();
                    w.save()?;
                    println!("Committed {id}");
                }
                Command::Log { json: as_json } => {
                    let mut head = w.head().map(str::to_owned);
                    let mut limit = 1000;
                    let mut entries = Vec::new();
                    while let Some(id) = head {
                        ensure!(limit > 0, "history limit reached");
                        limit -= 1;
                        let commit = w.commit(&id)?;
                        if as_json {
                            entries.push(json!({
                                "id": id,
                                "short_id": &id[..12],
                                "parents": commit.parents,
                                "author_id": commit.author_id,
                                "username": commit.username,
                                "display_name": commit.display_name,
                                "timestamp": commit.timestamp,
                                "message": commit.message,
                            }));
                        } else {
                            println!("{} {}", &id[..12], serde_json::to_string(&commit.message)?);
                        }
                        head = commit.parents.first().cloned();
                    }
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&entries)?);
                    }
                }
                Command::Branch { name: None } => {
                    for branch in w.state.heads.keys() {
                        println!("{} {branch}", if branch == &w.state.branch { "*" } else { " " });
                    }
                }
                Command::Branch { name: Some(name) } => {
                    validate_branch(&name)?;
                    ensure!(!w.state.heads.contains_key(&name), "branch already exists");
                    let head = w.head().map(str::to_owned);
                    w.state.heads.insert(name, head);
                    w.save()?;
                }
                Command::Switch { name } => {
                    validate_branch(&name)?;
                    ensure!(w.state.heads.contains_key(&name), "unknown branch");
                    let mut after = w.state.clone();
                    after.branch = name;
                    w.checkout_transaction(recovery::Operation::Switch, after)?;
                }
                Command::Rename { name } => {
                    let current = w.state.remote.clone()
                        .context("no remote configured; run `flow connect` first or rename in the web UI")?;
                    repo_path(&current)?;
                    let (owner, old_name) = current.split_once('/')
                        .context("invalid configured remote")?;
                    let new_name = match name.split_once('/') {
                        Some((given_owner, given_name)) => {
                            ensure!(given_owner == owner, "cannot change repository owner during rename");
                            given_name.to_owned()
                        }
                        None => name,
                    };
                    let new_remote = format!("{owner}/{new_name}");
                    repo_path(&new_remote)?;
                    ensure!(new_name != old_name, "new repository name is unchanged");

                    let api = w.api(args.server)?;
                    let endpoint = format!("/api/v1/repos/{owner}/{old_name}/rename");
                    match api.send::<Value>(Method::POST, &endpoint, Some(json!({"name": new_name}))) {
                        Ok(_) => {
                            w.state.remote = Some(new_remote.clone());
                            w.save()?;
                            println!("Renamed {current} to {new_remote} on server and local remote");
                        }
                        Err(error) if error.to_string().contains("server returned 404 ") || error.to_string().contains("server returned 401 ") => {
                            return Err(error.context(format!(
                                "rename was rejected or not found (PATs cannot rename repos; owner web session required); rename it in the web UI under Settings -> General, then run `flow remote set {new_remote}`"
                            )));
                        }
                        Err(error) => return Err(error),
                    }
                }
                Command::Remote { command } => {
                    match command {
                        None | Some(RemoteCommand::Show) => match (&w.state.remote, &w.state.origin) {
                            (Some(remote), Some(origin)) => println!("{origin} {remote}"),
                            _ => println!("no remote configured"),
                        },
                        Some(RemoteCommand::Add { repository }) => {
                            repo_path(&repository)?;
                            validate_origin(&args.server)?;
                            ensure!(w.state.remote.is_none() && w.state.origin.is_none(),
                                "remote already configured; use `flow remote set <owner/name>` to replace");
                            let origin = args.server.to_string();
                            w.state.remote = Some(repository.clone());
                            w.state.origin = Some(origin.clone());
                            w.save()?;
                            println!("Configured remote {repository} on {origin}");
                        }
                        Some(RemoteCommand::Set { repository }) => {
                            repo_path(&repository)?;
                            validate_origin(&args.server)?;
                            let origin = args.server.to_string();
                            if w.state.remote.as_deref() != Some(repository.as_str())
                                || w.state.origin.as_deref() != Some(origin.as_str())
                            {
                                w.state.remote_heads.clear();
                            }
                            w.state.remote = Some(repository.clone());
                            w.state.origin = Some(origin.clone());
                            w.save()?;
                            println!("Configured remote {repository} on {origin}");
                        }
                    }
                }
                Command::Purge { path } => {
                    purge::run_purge(&mut w, args.server, &path)?;
                }
                Command::Push => {
                    let api = w.api(args.server)?;
                    let remote = w.remote()?;
                    let head = w.head().context("no commit to push")?.to_owned();
                    let expected = w.state.remote_heads.get(&w.state.branch).and_then(|x| x.as_deref());
                    let objects = w.upload_records(&head, expected)?;
                    let has_local = objects.iter().any(|record| {
                        matches!(record.decode(), Ok(Object::Commit(c)) if is_local_commit(&c))
                    });
                    let (push_head, push_objects, new_local_records, rewritten_count, reauthor_user) = if has_local {
                        let user = api.send::<Identity>(Method::GET, "/api/v1/me", None)
                            .context("cannot verify token to re-author local commits (run `flow login` or `flow connect`, and check token expiry, server URL, and repo:write scope)")?
                            .user;
                        let (nh, no, nr, cnt) = reauthor_local_commits(&head, objects, &user)?;
                        (nh, no, nr, cnt, Some(user.username))
                    } else {
                        (head, objects, Vec::new(), 0, None)
                    };
                    let _: Value = api.send(Method::POST, &format!("{remote}/sync/push"),
                        Some(json!({"ref":w.state.branch,"expected_head":expected,"new_head":push_head,"objects":push_objects})))?;
                    // Persist rewritten commit objects and updated branch head only after server accepts push.
                    for record in new_local_records {
                        w.write_object(&record.decode()?)?;
                    }
                    if rewritten_count > 0 {
                        w.state.heads.insert(w.state.branch.clone(), Some(push_head.clone()));
                        if let Some(username) = reauthor_user {
                            println!("Re-authored {rewritten_count} local commit(s) as {username}");
                        }
                    }
                    w.state.remote_heads.insert(w.state.branch.clone(), Some(push_head.clone()));
                    w.save()?;
                    println!("Pushed {} to {push_head}", w.state.branch);
                }
                Command::Pull => {
                    let api = w.api(args.server)?;
                    let branch = w.state.branch.clone();
                    let head = download(&mut w, &api, &branch)?.context("remote branch has no commits")?;
                    if let Some(old) = w.head() {
                        ensure!(is_ancestor(&w, old, &head)?, "pull would overwrite divergent local history");
                    }
                    let mut after = w.state.clone();
                    after.heads.insert(branch, Some(head.clone()));
                    w.checkout_transaction(recovery::Operation::Pull, after)?;
                    println!("Pulled {head}");
                }
                Command::Pr { command } => {
                    let api = w.api(args.server)?;
                    let path = format!("{}/prs", w.remote()?);
                    let response: Value = match command {
                        PrCommand::Create { base, title } => api.send(Method::POST, &path,
                            Some(json!({"source":w.state.branch,"target":base,"title":title})))?,
                        PrCommand::List => api.send(Method::GET, &path, None)?,
                        PrCommand::Show { number } => api.send(Method::GET, &format!("{path}/{number}"), None)?,
                        PrCommand::Merge { number } => api.send(Method::POST, &format!("{path}/{number}/merge"), None)?,
                    };
                    println!("{}", serde_json::to_string_pretty(&response)?);
                }
                Command::Recover | Command::Init { .. } | Command::Login | Command::Logout | Command::Connect { .. } | Command::RepoCreate { .. } | Command::Clone { .. } | Command::Conflict { .. } | Command::Mcp => unreachable!(),
            }
        }
    }
    Ok(())
}

fn main() {
    if let Err(error) = run(Args::parse()) {
        eprintln!("flow: {error:#}");
        std::process::exit(1);
    }
}






