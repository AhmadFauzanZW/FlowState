use anyhow::{bail, ensure, Context, Result};
use clap::{Parser, Subcommand};
use forge_core::{validate_branch, validate_path, valid_id, Commit, Object, ObjectRecord, Tree, MAX_BLOB,
    charge_bytes, MAX_TRANSFER, MAX_SNAPSHOT, MAX_SYNC_OBJECTS};
use reqwest::{blocking::Client, Method, Url};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs, io::{Read, Write}, path::{Path, PathBuf}, time::{Duration, SystemTime, UNIX_EPOCH},
};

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
    RepoCreate { name: String },
    Clone { repository: String, directory: PathBuf },
    Status,
    Recover,
    Add { #[arg(required = true)] paths: Vec<String> },
    Commit { #[arg(short, long)] message: String },
    Log,
    Branch { name: Option<String> },
    Switch { name: String },
    Push,
    Pull,
    Pr {
        #[command(subcommand)]
        command: PrCommand,
    },
}

#[derive(Subcommand)]
enum PrCommand {
    Create { #[arg(long, default_value = "main")] base: String, #[arg(long)] title: String },
    List,
    Show { number: i64 },
    Merge { number: i64 },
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

fn validate_node(meta: &fs::Metadata, directory: bool) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(meta.file_attributes() & 0x400 == 0, "reparse points are unsupported");
    }
    ensure!(!meta.file_type().is_symlink() && if directory { meta.is_dir() } else { meta.is_file() }, "unsupported filesystem entry");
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

struct Api { client: Client, origin: Url, token: String }
impl Api {
    fn connect(origin: Url) -> Result<Self> {
        let loopback = matches!(origin.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        ensure!((origin.scheme() == "https" || origin.scheme() == "http" && loopback)
            && origin.username().is_empty() && origin.password().is_none()
            && origin.path() == "/" && origin.query().is_none() && origin.fragment().is_none(),
            "server must be an HTTPS origin or loopback HTTP origin");
        Ok(Self {
            client: Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(45)).build()?,
            origin, token: env::var("FORGE_TOKEN").context("set FORGE_TOKEN for the selected server")?,
        })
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

fn repo_path(repository: &str) -> Result<String> {
    let segments: Vec<_> = repository.split('/').collect();
    ensure!(segments.len() == 2 && segments.iter().all(|segment| !segment.is_empty() && segment.len() <= 64 &&
        segment.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte))),
        "repository must be owner/name");
    Ok(format!("/api/v1/repos/{repository}"))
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
        Command::RepoCreate { name } => {
            let api = Api::connect(args.server)?;
            let response: Value = api.send(Method::POST, "/api/v1/repos", Some(json!({"name":name})))?;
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
        Command::Recover => {
            let mut w = Workspace::open_recovery()?;
            w.recover_pending()?;
            println!("Checkout recovery complete (or no checkout pending)");
        }
        command => {
            let mut w = Workspace::open()?;
            match command {
                Command::Status => {
                    let tree = w.tree(w.head())?;
                    println!("On branch {}", w.state.branch);
                    for path in w.state.staged.keys() { println!("staged {path}"); }
                    for (path, id) in &tree {
                        if w.state.staged.contains_key(path) { continue; }
                        let file = w.file(path)?;
                        match fs::symlink_metadata(&file) {
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound => println!("deleted {path}"),
                            Err(err) => return Err(err.into()),
                            Ok(_) if Object::Blob(read_bounded(&file, MAX_BLOB)?).record()?.id != *id => println!("modified {path}"),
                            Ok(_) => (),
                        }
                    }
                }
                Command::Add { paths } => {
                    let tree = w.tree(w.head())?;
                    for path in paths {
                        let file = w.file(&path)?;
                        let id = match fs::symlink_metadata(&file) {
                            Ok(_) => Some(w.write_object(&Object::Blob(read_bounded(&file, MAX_BLOB)?))?),
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound && tree.contains_key(&path) => None,
                            Err(err) => return Err(err.into()),
                        };
                        w.state.staged.insert(path, id);
                    }
                    w.save()?;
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
                Command::Log => {
                    let mut head = w.head().map(str::to_owned);
                    let mut limit = 1000;
                    while let Some(id) = head {
                        ensure!(limit > 0, "history limit reached");
                        limit -= 1;
                        let commit = w.commit(&id)?;
                        println!("{} {}", &id[..12], serde_json::to_string(&commit.message)?);
                        head = commit.parents.first().cloned();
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
                Command::Push => {
                    let api = w.api(args.server)?;
                    let remote = w.remote()?;
                    let head = w.head().context("no commit to push")?.to_owned();
                    let expected = w.state.remote_heads.get(&w.state.branch).and_then(|x| x.as_deref());
                    let objects = w.upload_records(&head, expected)?;
                    let _: Value = api.send(Method::POST, &format!("{remote}/sync/push"),
                        Some(json!({"ref":w.state.branch,"expected_head":expected,"new_head":head,"objects":objects})))?;
                    w.state.remote_heads.insert(w.state.branch.clone(), Some(head.clone()));
                    w.save()?;
                    println!("Pushed {} to {head}", w.state.branch);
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
                Command::Recover | Command::Init { .. } | Command::RepoCreate { .. } | Command::Clone { .. } => unreachable!(),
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






