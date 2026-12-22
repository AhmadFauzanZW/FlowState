//! `.flowignore`: workspace-root ignore rules with linear/DP matching and symlink guards.
use super::*;

pub(super) const FILE_NAME: &str = ".flowignore";
const MAX_IGNORE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug)]
struct Rule {
    raw: String,
    pattern: String,
    negated: bool,
    dir_only: bool,
    anchored: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct FlowIgnore {
    rules: Vec<Rule>,
}

fn normalize_case(s: &str) -> String {
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_owned()
    }
}

pub(super) fn sanitize_pattern(raw: &str) -> Result<String> {
    ensure!(
        !raw.chars().any(|c| c.is_control()),
        "ignore pattern must not contain control characters"
    );
    let mut s = raw.trim().replace('\\', "/");
    let negated = if let Some(rest) = s.strip_prefix('!') {
        s = rest.to_owned();
        true
    } else {
        false
    };
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_owned();
    }
    ensure!(
        !s.is_empty() && s != "/" && s != ".",
        "invalid ignore pattern: {raw}"
    );
    Ok(if negated { format!("!{s}") } else { s })
}

fn parse_rule(line: &str) -> Option<Rule> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let raw = trimmed.to_owned();
    let mut s = trimmed.replace('\\', "/");
    let negated = if let Some(rest) = s.strip_prefix('!') {
        s = rest.to_owned();
        true
    } else {
        false
    };
    let dir_only = s.ends_with('/');
    if dir_only {
        s = s.trim_end_matches('/').to_owned();
    }
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_owned();
    }
    let anchored = if let Some(rest) = s.strip_prefix('/') {
        s = rest.to_owned();
        true
    } else {
        s.contains('/')
    };
    if s.is_empty() {
        return None;
    }
    Some(Rule {
        raw,
        pattern: normalize_case(&s),
        negated,
        dir_only,
        anchored,
    })
}

/// Linear-time two-pointer glob matcher for a single path segment (`*` and `?`).
fn match_segment(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_match = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            star_match = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            star_match += 1;
            ti = star_match;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Polynomial-time path glob matcher supporting `**`, `*`, and `?` across `/` segments.
fn match_path(pattern: &str, path: &str) -> bool {
    let p: Vec<&str> = pattern.split('/').collect();
    let t: Vec<&str> = path.split('/').collect();
    let (pn, tn) = (p.len(), t.len());
    let mut dp = vec![vec![false; tn + 1]; pn + 1];
    dp[0][0] = true;
    for i in 1..=pn {
        if p[i - 1] == "**" {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=pn {
        for j in 1..=tn {
            if p[i - 1] == "**" {
                dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
            } else if dp[i - 1][j - 1] && match_segment(p[i - 1], t[j - 1]) {
                dp[i][j] = true;
            }
        }
    }
    dp[pn][tn]
}

impl FlowIgnore {
    pub(super) fn load(root: &Path) -> Result<Self> {
        let path = root.join(FILE_NAME);
        match fs::symlink_metadata(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err.into()),
            Ok(_) => (),
        }
        let bytes = read_bounded(&path, MAX_IGNORE_BYTES)?;
        let text = std::str::from_utf8(&bytes).context(".flowignore must be valid UTF-8")?;
        let rules = text.lines().filter_map(parse_rule).collect();
        Ok(Self { rules })
    }

    pub(super) fn matched_rule(&self, rel_path: &str, is_dir: bool) -> Option<(bool, &str)> {
        let path = normalize_case(rel_path);
        let name = path.rsplit('/').next().unwrap_or(&path);
        let mut result: Option<(bool, &str)> = None;
        for rule in &self.rules {
            let matched = if rule.anchored {
                if rule.dir_only {
                    (is_dir && match_path(&rule.pattern, &path))
                        || path.starts_with(&format!("{}/", rule.pattern))
                } else {
                    match_path(&rule.pattern, &path)
                        || (rule.pattern.ends_with("/**")
                            && is_dir
                            && path == rule.pattern.trim_end_matches("/**"))
                }
            } else if rule.dir_only {
                let mut hit = false;
                for (idx, part) in path.split('/').enumerate() {
                    let is_last = idx == path.split('/').count() - 1;
                    if (!is_last || is_dir) && match_segment(&rule.pattern, part) {
                        hit = true;
                        break;
                    }
                }
                hit
            } else {
                match_segment(&rule.pattern, name)
                    || path.split('/').any(|part| match_segment(&rule.pattern, part))
            };
            if matched {
                result = Some((!rule.negated, &rule.raw));
            }
        }
        result
    }

    pub(super) fn is_ignored(&self, rel_path: &str, is_dir: bool) -> bool {
        self.matched_rule(rel_path, is_dir).is_some_and(|(ignored, _)| ignored)
    }

    /// True if a negation rule could re-include a descendant inside `rel_dir`.
    pub(super) fn may_unignore_inside(&self, rel_dir: &str) -> bool {
        let dir = normalize_case(rel_dir);
        let prefix = format!("{dir}/");
        self.rules.iter().any(|rule| {
            rule.negated
                && (!rule.anchored
                    || rule.pattern.starts_with(&prefix)
                    || rule.pattern.starts_with("**/")
                    || prefix.starts_with(&format!("{}/", rule.pattern)))
        })
    }
}

pub(super) fn read_lines(root: &Path) -> Result<Vec<String>> {
    let path = root.join(FILE_NAME);
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
        Ok(_) => (),
    }
    let bytes = read_bounded(&path, MAX_IGNORE_BYTES)?;
    let text = std::str::from_utf8(&bytes).context(".flowignore must be valid UTF-8")?;
    Ok(text.lines().map(str::to_owned).collect())
}

pub(super) fn write_lines(root: &Path, lines: &[String]) -> Result<()> {
    let path = root.join(FILE_NAME);
    if fs::symlink_metadata(&path).is_ok() {
        check_node(&path, false)?;
    }
    let mut content = lines.join("\n");
    if !content.is_empty() {
        content.push('\n');
    }
    ensure!(content.len() <= MAX_IGNORE_BYTES, ".flowignore exceeds 1 MiB limit");
    atomic_write(&path, content.as_bytes())
}

pub(super) fn add_patterns(root: &Path, patterns: &[String]) -> Result<(Vec<String>, Vec<String>)> {
    let mut lines = read_lines(root)?;
    let mut existing: HashSet<String> = lines.iter().map(|l| l.trim().to_owned()).collect();
    let mut added = Vec::new();
    let mut skipped = Vec::new();
    for raw in patterns {
        let pattern = sanitize_pattern(raw)?;
        if existing.insert(pattern.clone()) {
            lines.push(pattern.clone());
            added.push(pattern);
        } else {
            skipped.push(pattern);
        }
    }
    if !added.is_empty() {
        write_lines(root, &lines)?;
    }
    Ok((added, skipped))
}

pub(super) struct IgnoreTemplate {
    pub(super) name: &'static str,
    pub(super) description: &'static str,
    pub(super) patterns: &'static [&'static str],
}

pub(super) const TEMPLATES: &[IgnoreTemplate] = &[
    IgnoreTemplate {
        name: "env",
        description: "Environment files and private keys",
        patterns: &[".env", ".env.*", "!.env.example", "!.env.template", "*.pem", "*.key"],
    },
    IgnoreTemplate {
        name: "os",
        description: "macOS, Windows, and temp swap files",
        patterns: &[".DS_Store", "Thumbs.db", "desktop.ini", "*.swp", "*.tmp"],
    },
    IgnoreTemplate {
        name: "ide",
        description: "VS Code and JetBrains metadata",
        patterns: &[".vscode/", ".idea/", "*.iml", ".project", ".classpath"],
    },
    IgnoreTemplate {
        name: "ai",
        description: "Local AI agent caches and code indexes",
        patterns: &[".opencode/", ".claude/", ".commandcode/", ".omp/", ".codegraph/", ".cursor/"],
    },
    IgnoreTemplate {
        name: "node",
        description: "Node.js / npm / pnpm / Bun dependencies and builds",
        patterns: &["node_modules/", "dist/", "build/", "coverage/", ".cache/", "*.tsbuildinfo", "npm-debug.log*", "yarn-error.log*"],
    },
    IgnoreTemplate {
        name: "nextjs",
        description: "Next.js / Turborepo build outputs",
        patterns: &[".next/", "out/", ".vercel/", ".turbo/"],
    },
    IgnoreTemplate {
        name: "flutter",
        description: "Flutter / Dart caches, builds, and ephemeral plugin links",
        patterns: &[".dart_tool/", "build/", ".flutter-plugins", ".flutter-plugins-dependencies", "ephemeral/", "Generated.xcconfig", "flutter_export_environment.sh"],
    },
    IgnoreTemplate {
        name: "rust",
        description: "Cargo target artifacts and Windows PDBs",
        patterns: &["target/", "*.rs.bk", "*.pdb"],
    },
    IgnoreTemplate {
        name: "python",
        description: "Python bytecode, virtualenvs, and tool caches",
        patterns: &["__pycache__/", "*.pyc", "*.pyo", "*.pyd", ".venv/", "venv/", ".pytest_cache/", ".mypy_cache/", ".ruff_cache/", "dist/", "*.egg-info/"],
    },
    IgnoreTemplate {
        name: "go",
        description: "Go build outputs and coverage files",
        patterns: &["bin/", "coverage.out", "*.test", "*.out"],
    },
    IgnoreTemplate {
        name: "java",
        description: "Maven / Gradle outputs and JVM crash logs",
        patterns: &["target/", "build/", ".gradle/", "*.class", "*.jar", "hs_err_pid*"],
    },
    IgnoreTemplate {
        name: "dotnet",
        description: ".NET / Visual Studio build outputs",
        patterns: &["bin/", "obj/", "*.user", "*.suo", ".vs/"],
    },
];

pub(super) fn find_template(name: &str) -> Option<&'static IgnoreTemplate> {
    let key = name.trim().to_ascii_lowercase();
    TEMPLATES.iter().find(|t| t.name == key)
}

fn dir_has_entry(dir: &Path, predicate: impl Fn(&str) -> bool) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        if let Ok(name) = entry.file_name().into_string() {
            if predicate(&name) {
                return true;
            }
        }
    }
    false
}

/// Detect applicable templates at the workspace root and one directory level deep.
pub(super) fn detect_templates(root: &Path) -> Vec<&'static str> {
    let mut dirs = vec![root.to_path_buf()];
    if let Ok(rd) = fs::read_dir(root) {
        for entry in rd.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.eq_ignore_ascii_case(".forge")
                || name.eq_ignore_ascii_case(".git")
                || name.eq_ignore_ascii_case("node_modules")
                || name.eq_ignore_ascii_case("target")
            {
                continue;
            }
            if let Ok(meta) = fs::symlink_metadata(entry.path()) {
                if !is_reparse_or_symlink(&meta) && meta.is_dir() {
                    dirs.push(entry.path());
                }
            }
        }
    }

    let mut found: Vec<&'static str> = vec!["env", "os", "ide"];
    let mut push_unique = |name: &'static str| {
        if !found.contains(&name) {
            found.push(name);
        }
    };

    for dir in &dirs {
        if dir_has_entry(dir, |n| {
            matches!(n, ".opencode" | ".claude" | ".commandcode" | ".omp" | ".codegraph" | ".cursor")
        }) {
            push_unique("ai");
        }
        if dir_has_entry(dir, |n| n == "package.json") {
            push_unique("node");
        }
        if dir_has_entry(dir, |n| n.starts_with("next.config.")) {
            push_unique("nextjs");
        }
        if dir_has_entry(dir, |n| n == "pubspec.yaml") {
            push_unique("flutter");
        }
        if dir_has_entry(dir, |n| n == "Cargo.toml") {
            push_unique("rust");
        }
        if dir_has_entry(dir, |n| matches!(n, "pyproject.toml" | "requirements.txt" | "setup.py")) {
            push_unique("python");
        }
        if dir_has_entry(dir, |n| n == "go.mod") {
            push_unique("go");
        }
        if dir_has_entry(dir, |n| matches!(n, "pom.xml" | "build.gradle" | "build.gradle.kts")) {
            push_unique("java");
        }
        if dir_has_entry(dir, |n| n.ends_with(".csproj") || n.ends_with(".sln")) {
            push_unique("dotnet");
        }
    }

    found
}

pub(super) fn resolve_template_names(raw_args: &[String]) -> Result<Vec<&'static IgnoreTemplate>> {
    let mut out: Vec<&'static IgnoreTemplate> = Vec::new();
    let mut seen = HashSet::new();
    for raw in raw_args {
        for part in raw.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let tpl = find_template(trimmed).with_context(|| {
                let valid: Vec<_> = TEMPLATES.iter().map(|t| t.name).collect();
                format!(
                    "unknown ignore template `{trimmed}` (available: {})",
                    valid.join(", ")
                )
            })?;
            if seen.insert(tpl.name) {
                out.push(tpl);
            }
        }
    }
    ensure!(!out.is_empty(), "select at least one template");
    Ok(out)
}

pub(super) fn prompt_templates(root: &Path) -> Result<Vec<&'static IgnoreTemplate>> {
    use std::io::BufRead;
    let detected = detect_templates(root);
    println!("Available .flowignore templates:");
    for (idx, tpl) in TEMPLATES.iter().enumerate() {
        let mark = if detected.contains(&tpl.name) { " [detected]" } else { "" };
        println!("  {:>2}) {:<8} - {}{}", idx + 1, tpl.name, tpl.description, mark);
    }
    print!("Select templates (e.g. 1,5,7 | names | d=auto-detect | a=all): ");
    std::io::stdout().flush()?;
    let mut input = String::new();
    std::io::stdin().lock().read_line(&mut input)?;
    let trimmed = input.trim();
    ensure!(!trimmed.is_empty(), "no templates selected");
    if trimmed.eq_ignore_ascii_case("a") || trimmed.eq_ignore_ascii_case("all") {
        return Ok(TEMPLATES.iter().collect());
    }
    if trimmed.eq_ignore_ascii_case("d") || trimmed.eq_ignore_ascii_case("detect") {
        let names: Vec<String> = detected.into_iter().map(str::to_owned).collect();
        return resolve_template_names(&names);
    }
    let mut picked: Vec<&'static IgnoreTemplate> = Vec::new();
    let mut seen = HashSet::new();
    for token in trimmed.split([',', ' ']).filter(|s| !s.is_empty()) {
        let tpl = if let Ok(num) = token.parse::<usize>() {
            TEMPLATES
                .get(num.wrapping_sub(1))
                .with_context(|| format!("template number out of range: {num}"))?
        } else {
            find_template(token).with_context(|| format!("unknown template: {token}"))?
        };
        if seen.insert(tpl.name) {
            picked.push(tpl);
        }
    }
    ensure!(!picked.is_empty(), "no templates selected");
    Ok(picked)
}

pub(super) fn apply_templates(
    root: &Path,
    templates: &[&'static IgnoreTemplate],
    dry_run: bool,
) -> Result<(Vec<String>, Vec<String>)> {
    let mut lines = read_lines(root)?;
    let mut existing: HashSet<String> = lines.iter().map(|l| l.trim().to_owned()).collect();
    let mut added = Vec::new();
    let mut skipped = Vec::new();

    for tpl in templates {
        let mut tpl_added = Vec::new();
        for raw in tpl.patterns {
            let pattern = sanitize_pattern(raw)?;
            if existing.insert(pattern.clone()) {
                tpl_added.push(pattern.clone());
                added.push(pattern);
            } else {
                skipped.push(pattern);
            }
        }
        if !tpl_added.is_empty() {
            if !lines.is_empty() && !lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(format!("# --- {} ---", tpl.name));
            lines.extend(tpl_added);
        }
    }

    if !dry_run && !added.is_empty() {
        write_lines(root, &lines)?;
    }
    Ok((added, skipped))
}

pub(super) fn remove_patterns(root: &Path, patterns: &[String]) -> Result<(Vec<String>, Vec<String>)> {
    let lines = read_lines(root)?;
    let targets: Vec<String> = patterns
        .iter()
        .map(|raw| sanitize_pattern(raw))
        .collect::<Result<Vec<_>>>()?;
    let target_set: HashSet<&str> = targets.iter().map(String::as_str).collect();
    let mut kept = Vec::with_capacity(lines.len());
    let mut removed_set = HashSet::new();
    for line in lines {
        let key = line.trim();
        if target_set.contains(key) {
            removed_set.insert(key.to_owned());
        } else {
            kept.push(line);
        }
    }
    let mut removed = Vec::new();
    let mut missing = Vec::new();
    for target in targets {
        if removed_set.contains(&target) {
            removed.push(target);
        } else {
            missing.push(target);
        }
    }
    if !removed.is_empty() {
        write_lines(root, &kept)?;
    }
    Ok((removed, missing))
}
