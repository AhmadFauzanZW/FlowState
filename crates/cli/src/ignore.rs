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
