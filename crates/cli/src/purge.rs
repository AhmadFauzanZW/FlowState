//! Interactive owner-only sensitive-path purge with hidden password prompt and local object GC.
use super::*;
use forge_core::{matches_purge_path, rewrite_history};
use std::io::{self, BufRead};

#[derive(Deserialize)]
struct PurgeResponse {
    removed_entries: usize,
    rewritten_refs: usize,
    deleted_objects: u64,
    invalidated_approvals: u64,
    refs: BTreeMap<String, Option<String>>,
}

pub(super) fn normalize_purge_path(raw: &str) -> Result<(String, bool, String)> {
    ensure!(
        !raw.chars().any(char::is_control),
        "path must not contain control characters"
    );
    let normalized = raw.replace('\\', "/");
    let mut s = normalized.as_str();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    ensure!(
        !s.is_empty() && !s.starts_with('/') && s != ".",
        "use a repository-relative path (e.g. .env or secrets/), not: {raw}"
    );
    let dir_only = s.ends_with('/');
    let trimmed = s.trim_end_matches('/');
    ensure!(
        !trimmed.is_empty() && trimmed != ".",
        "invalid purge path: {raw}"
    );
    validate_path(trimmed)?;
    let display = if dir_only {
        format!("{trimmed}/")
    } else {
        trimmed.to_owned()
    };
    Ok((trimmed.to_owned(), dir_only, display))
}

pub(super) fn read_line_prompt(prompt: &str) -> Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

#[cfg(windows)]
pub(super) fn read_password_hidden(prompt: &str) -> Result<String> {
    use std::io::IsTerminal;
    type Handle = *mut std::ffi::c_void;
    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const ENABLE_ECHO_INPUT: u32 = 0x0004;
    const INVALID_HANDLE_VALUE: Handle = (-1isize) as Handle;

    unsafe extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> Handle;
        fn GetConsoleMode(h_console_handle: Handle, lp_mode: *mut u32) -> i32;
        fn SetConsoleMode(h_console_handle: Handle, dw_mode: u32) -> i32;
    }

    struct ModeGuard {
        handle: Handle,
        original: u32,
    }
    impl Drop for ModeGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = SetConsoleMode(self.handle, self.original);
            }
        }
    }

    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    let mut mode: u32 = 0;
    let guard = if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
        let ok = unsafe { GetConsoleMode(handle, &mut mode) };
        if ok != 0 {
            let disabled = unsafe { SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) };
            ensure!(disabled != 0, "failed to hide password input");
            Some(ModeGuard {
                handle,
                original: mode,
            })
        } else if io::stderr().is_terminal() && io::stdin().is_terminal() {
            bail!("failed to hide input on this terminal; use FORGE_TOKEN instead");
        } else {
            if io::stderr().is_terminal() {
                eprintln!("Warning: console echo control unavailable; input may be visible if typed interactively.");
            }
            None
        }
    } else {
        None
    };

    print!("{prompt}");
    io::stdout().flush()?;
    let mut password = String::new();
    let res = io::stdin().lock().read_line(&mut password);
    drop(guard);
    println!();
    res?;
    Ok(password.trim_end_matches(['\r', '\n']).to_owned())
}

#[cfg(all(not(windows), any(target_os = "linux", target_os = "macos")))]
pub(super) fn read_password_hidden(prompt: &str) -> Result<String> {
    use std::io::IsTerminal;
    use std::os::fd::AsRawFd;

    const TCSANOW: i32 = 0;

    #[cfg(target_os = "linux")]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Termios {
        c_iflag: u32,
        c_oflag: u32,
        c_cflag: u32,
        c_lflag: u32,
        c_line: u8,
        c_cc: [u8; 32],
        c_ispeed: u32,
        c_ospeed: u32,
    }
    #[cfg(target_os = "linux")]
    const ECHO: u32 = 0o10;

    #[cfg(target_os = "macos")]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Termios {
        c_iflag: u64,
        c_oflag: u64,
        c_cflag: u64,
        c_lflag: u64,
        c_cc: [u8; 20],
        c_ispeed: u64,
        c_ospeed: u64,
    }
    #[cfg(target_os = "macos")]
    const ECHO: u64 = 0x8;

    unsafe extern "C" {
        fn tcgetattr(fd: i32, termios_p: *mut Termios) -> i32;
        fn tcsetattr(fd: i32, optional_actions: i32, termios_p: *const Termios) -> i32;
    }

    struct TermiosGuard {
        fd: i32,
        original: Termios,
    }
    impl Drop for TermiosGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = tcsetattr(self.fd, TCSANOW, &self.original);
            }
        }
    }

    let stdin = io::stdin();
    let guard = if stdin.is_terminal() {
        let fd = stdin.as_raw_fd();
        let mut term: Termios = unsafe { std::mem::zeroed() };
        if unsafe { tcgetattr(fd, &mut term) } != 0 {
            bail!("failed to read terminal settings to hide input");
        }
        let original = term;
        term.c_lflag &= !ECHO;
        if unsafe { tcsetattr(fd, TCSANOW, &term) } != 0 {
            bail!("failed to disable terminal echo to hide input");
        }
        Some(TermiosGuard { fd, original })
    } else {
        None
    };

    print!("{prompt}");
    io::stdout().flush()?;
    let mut password = String::new();
    let res = stdin.lock().read_line(&mut password);
    drop(guard);
    println!();
    res?;
    Ok(password.trim_end_matches(['\r', '\n']).to_owned())
}

#[cfg(all(not(windows), not(any(target_os = "linux", target_os = "macos"))))]
pub(super) fn read_password_hidden(prompt: &str) -> Result<String> {
    use std::io::IsTerminal;
    use std::process::Command;

    struct EchoGuard {
        stty: &'static str,
        saved: String,
    }
    impl Drop for EchoGuard {
        fn drop(&mut self) {
            let _ = Command::new(self.stty).arg(&self.saved).status();
        }
    }

    let stdin = io::stdin();
    let guard = if stdin.is_terminal() {
        let stty = ["/bin/stty", "/usr/bin/stty"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .context("cannot locate stty to hide terminal input")?;
        let out = Command::new(stty).arg("-g").output()?;
        ensure!(out.status.success(), "failed to read terminal settings to hide input");
        let saved = String::from_utf8(out.stdout)?.trim().to_owned();
        ensure!(!saved.is_empty(), "empty terminal settings from stty -g");
        let status = Command::new(stty).arg("-echo").status()?;
        ensure!(status.success(), "failed to disable terminal echo to hide input");
        Some(EchoGuard { stty, saved })
    } else {
        None
    };

    print!("{prompt}");
    io::stdout().flush()?;
    let mut password = String::new();
    let res = stdin.lock().read_line(&mut password);
    drop(guard);
    println!();
    res?;
    Ok(password.trim_end_matches(['\r', '\n']).to_owned())
}

fn load_local_objects(w: &Workspace) -> Result<BTreeMap<String, Object>> {
    let dir = w.meta.join("objects");
    let mut objects = BTreeMap::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|_| anyhow::anyhow!("non-UTF-8 object filename"))?;
        if !valid_id(&name) {
            continue;
        }
        objects.insert(name.clone(), w.record(&name)?.decode()?);
    }
    Ok(objects)
}

fn collect_reachable_local(
    objects: &BTreeMap<String, Object>,
    heads: impl Iterator<Item = String>,
) -> HashSet<String> {
    let mut stack: Vec<String> = heads.collect();
    let mut seen = HashSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        match objects.get(&id) {
            Some(Object::Commit(c)) => {
                stack.push(c.tree.clone());
                stack.extend(c.parents.iter().cloned());
            }
            Some(Object::Tree(t)) => {
                stack.extend(t.values().cloned());
            }
            _ => (),
        }
    }
    seen
}

pub(super) fn cleanup_local_after_purge(
    w: &mut Workspace,
    api: &Api,
    target: &str,
    dir_only: bool,
    server_refs: &BTreeMap<String, Option<String>>,
) -> Result<usize> {
    let mut objects = load_local_objects(w)?;
    // Rewrite every local branch whose old head is present in .forge/objects so
    // deterministic rewritten commits/trees exist locally without re-downloading.
    let local_refs: BTreeMap<String, Option<String>> = w
        .state
        .heads
        .iter()
        .filter(|(_, head)| head.as_deref().is_none_or(|id| objects.contains_key(id)))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if !local_refs.is_empty() {
        let rewrite = rewrite_history(&local_refs, &objects, target, dir_only)?;
        for record in rewrite.new_objects.values() {
            w.write_record(record)?;
            objects.insert(record.id.clone(), record.decode()?);
        }
        for (branch, head) in rewrite.new_heads {
            w.state.heads.insert(branch, head);
        }
    }
    for (branch, head) in server_refs {
        w.state.remote_heads.insert(branch.clone(), head.clone());
        if w.state.heads.contains_key(branch) {
            w.state.heads.insert(branch.clone(), head.clone());
        }
        // If the server had commits not cached locally, fetch the clean rewritten tip.
        if let Some(id) = head.as_deref() {
            if !objects.contains_key(id) {
                w.state.remote_heads.remove(branch);
                let _ = download(w, api, branch)?;
                objects = load_local_objects(w)?;
            }
        }
    }
    w.state
        .staged
        .retain(|path, _| !matches_purge_path(path, target, dir_only));
    w.save()?;

    let reachable = collect_reachable_local(
        &objects,
        w.state
            .heads
            .values()
            .chain(w.state.remote_heads.values())
            .filter_map(|h| h.clone()),
    );
    let obj_dir = w.meta.join("objects");
    let mut deleted = 0usize;
    for entry in fs::read_dir(&obj_dir)? {
        let entry = entry?;
        let name = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(_) => continue,
        };
        if valid_id(&name) && !reachable.contains(&name) {
            let p = entry.path();
            check_node(&p, false)?;
            fs::remove_file(p)?;
            deleted += 1;
        }
    }
    Ok(deleted)
}

pub(super) fn run_purge(w: &mut Workspace, server: Url, raw_path: &str) -> Result<()> {
    let api = w.api(server)?;
    let remote = w.remote()?;
    let repository = w.state.remote.clone().context("no remote configured")?;
    let (target, dir_only, display_path) = normalize_purge_path(raw_path)?;

    println!("WARNING: Destructive history purge for {repository}");
    println!("  Path to purge : {display_path}");
    println!("  This will:");
    println!("    - Rewrite ALL branches on the server and local workspace");
    println!("    - Permanently delete unreachable objects (including the secret blob) from DB and .forge/objects");
    println!("    - Invalidate PR approvals on rewritten commits");
    println!("    - Add {display_path} to .flowignore");
    println!("  NOTE: Rotate/revoke any exposed credentials immediately. Collaborators must re-clone.");

    let confirm_repo = read_line_prompt(&format!("Type repository ({repository}) to confirm: "))?;
    ensure!(confirm_repo == repository, "confirmation repository mismatch; aborted");
    let confirm_path = read_line_prompt(&format!("Type path ({display_path}) to confirm: "))?;
    ensure!(confirm_path == display_path, "confirmation path mismatch; aborted");
    let password = read_password_hidden("Account password: ")?;
    ensure!(!password.is_empty(), "password is required; aborted");

    let response: PurgeResponse = api.send(
        Method::POST,
        &format!("{remote}/purge"),
        Some(json!({
            "path": display_path,
            "confirm_repo": confirm_repo,
            "confirm_path": confirm_path,
            "password": password,
        })),
    )?;
    drop(password);

    let local_deleted = cleanup_local_after_purge(w, &api, &target, dir_only, &response.refs)?;
    let (added, _) = ignore::add_patterns(&w.root, &[display_path.clone()])?;

    println!("Purged {display_path} from {repository}:");
    println!("  Removed tree entries : {}", response.removed_entries);
    println!("  Rewritten branches   : {}", response.rewritten_refs);
    println!("  Server objects purged: {}", response.deleted_objects);
    println!("  Local objects purged : {local_deleted}");
    println!("  PR approvals cleared : {}", response.invalidated_approvals);
    if !added.is_empty() {
        println!("  Added to .flowignore : {}", added.join(", "));
    }
    println!("Reminder: rotate/revoke any exposed secrets immediately and ask collaborators to re-clone.");
    Ok(())
}
