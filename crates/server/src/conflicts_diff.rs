use serde::Serialize;

pub const MAX_TEXT: usize = 1024 * 1024;
pub const MAX_DIFF_OPS: usize = 2000;
const MAX_LCS_CELLS: usize = 4_000_000;

#[derive(Clone, Debug, Serialize)]
pub struct DiffOp {
    pub op: &'static str,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct TextFile {
    pub lines: Vec<String>,
    pub trailing_newline: bool,
}

impl TextFile {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_TEXT || bytes.contains(&0) {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let trailing_newline = text.ends_with('\n');
        let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
        if trailing_newline {
            lines.pop();
        }
        Some(Self { lines, trailing_newline })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.lines.join("\n").into_bytes();
        if self.trailing_newline && !self.lines.is_empty() {
            out.push(b'\n');
        }
        out
    }

    pub fn from_lines(lines: Vec<String>, trailing_newline: bool) -> Self {
        Self { lines, trailing_newline }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Equal,
    Delete,
    Insert,
}

struct RawOp {
    kind: Kind,
    old_line: Option<usize>,
    new_line: Option<usize>,
}

fn lcs_ops(old: &[String], new: &[String]) -> Option<Vec<RawOp>> {
    let (n, m) = (old.len(), new.len());
    let cells = (n + 1).checked_mul(m + 1)?;
    if cells > MAX_LCS_CELLS {
        return None;
    }
    let mut table = vec![0u32; cells];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * (m + 1) + j] = if old[i] == new[j] {
                table[(i + 1) * (m + 1) + j + 1] + 1
            } else {
                table[(i + 1) * (m + 1) + j].max(table[i * (m + 1) + j + 1])
            };
        }
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if old[i] == new[j] {
            ops.push(RawOp { kind: Kind::Equal, old_line: Some(i + 1), new_line: Some(j + 1) });
            i += 1;
            j += 1;
        } else if table[(i + 1) * (m + 1) + j] >= table[i * (m + 1) + j + 1] {
            ops.push(RawOp { kind: Kind::Delete, old_line: Some(i + 1), new_line: None });
            i += 1;
        } else {
            ops.push(RawOp { kind: Kind::Insert, old_line: None, new_line: Some(j + 1) });
            j += 1;
        }
    }
    while i < n {
        ops.push(RawOp { kind: Kind::Delete, old_line: Some(i + 1), new_line: None });
        i += 1;
    }
    while j < m {
        ops.push(RawOp { kind: Kind::Insert, old_line: None, new_line: Some(j + 1) });
        j += 1;
    }
    Some(ops)
}

fn fallback_ops(old: &[String], new: &[String]) -> Vec<RawOp> {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let mut ops = Vec::new();
    for i in 0..prefix {
        ops.push(RawOp { kind: Kind::Equal, old_line: Some(i + 1), new_line: Some(i + 1) });
    }
    for i in prefix..old.len() - suffix {
        ops.push(RawOp { kind: Kind::Delete, old_line: Some(i + 1), new_line: None });
    }
    for j in prefix..new.len() - suffix {
        ops.push(RawOp { kind: Kind::Insert, old_line: None, new_line: Some(j + 1) });
    }
    for i in 0..suffix {
        ops.push(RawOp {
            kind: Kind::Equal,
            old_line: Some(old.len() - suffix + i + 1),
            new_line: Some(new.len() - suffix + i + 1),
        });
    }
    ops
}

/// Display diff from `old` to `new`, capped at `limit` operation entries.
/// Returns `(ops, truncated)`. Line numbers are 1-based and preserved from the
/// source files even when the op list is truncated.
pub fn display_diff(old: &[String], new: &[String], limit: usize) -> (Vec<DiffOp>, bool) {
    let limit = limit.min(MAX_DIFF_OPS);
    let (ops, capped) = match lcs_ops(old, new) {
        Some(ops) => (ops, false),
        None => (fallback_ops(old, new), true),
    };
    let mut out = Vec::new();
    for raw in ops.iter().take(limit) {
        let text = match (raw.kind.clone(), raw.old_line, raw.new_line) {
            (Kind::Delete, Some(i), _) => old.get(i - 1).cloned().unwrap_or_default(),
            (Kind::Insert, _, Some(j)) => new.get(j - 1).cloned().unwrap_or_default(),
            (Kind::Equal, Some(i), _) => old.get(i - 1).cloned().unwrap_or_default(),
            _ => String::new(),
        };
        out.push(DiffOp {
            op: match raw.kind {
                Kind::Equal => "eq",
                Kind::Delete => "del",
                Kind::Insert => "add",
            },
            old_line: raw.old_line,
            new_line: raw.new_line,
            text,
        });
    }
    (out, capped || ops.len() > limit)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    /// Half-open range in the base lines. Insertions have `base_start == base_end`.
    pub base_start: usize,
    pub base_end: usize,
    pub lines: Vec<String>,
}

fn hunks_from_ops(old: &[String], new: &[String], ops: &[RawOp]) -> Vec<Hunk> {
    let mut hunks = Vec::new();
    let mut current: Option<Hunk> = None;
    let mut old_pos = 0usize;
    for raw in ops {
        match raw.kind {
            Kind::Equal => {
                if let Some(h) = current.take() {
                    hunks.push(h);
                }
                old_pos += 1;
            }
            _ => {
                let entry = current.get_or_insert(Hunk { base_start: old_pos, base_end: old_pos, lines: Vec::new() });
                match raw.kind {
                    Kind::Delete => {
                        old_pos += 1;
                        entry.base_end = old_pos;
                    }
                    Kind::Insert => {
                        if let Some(line_no) = raw.new_line {
                            if let Some(line) = new.get(line_no - 1) {
                                entry.lines.push(line.clone());
                            }
                        }
                    }
                    Kind::Equal => unreachable!(),
                }
            }
        }
    }
    if let Some(h) = current {
        hunks.push(h);
    }
    // Reference old only for clarity: every consumed base line advances old_pos above.
    let _ = old;
    hunks
}

pub fn hunks(old: &[String], new: &[String]) -> Option<Vec<Hunk>> {
    let ops = lcs_ops(old, new)?;
    Some(hunks_from_ops(old, new, &ops))
}

/// Lines present in `new` but not matched in `old`, with their 1-based line number in `new`.
pub fn added_lines(old: &[String], new: &[String]) -> Option<Vec<(usize, String)>> {
    let ops = lcs_ops(old, new)?;
    Some(
        ops.into_iter()
            .filter_map(|raw| match (raw.kind, raw.new_line) {
                (Kind::Insert, Some(line)) => Some((line, new.get(line - 1).cloned().unwrap_or_default())),
                _ => None,
            })
            .collect(),
    )
}

fn insert_position_conflicts(p: usize, start: usize, end: usize) -> bool {
    if start == end {
        return false;
    }
    p >= start && p < end
}

fn edit_conflict(a: &Hunk, b: &Hunk) -> bool {
    let a_insert = a.base_start == a.base_end;
    let b_insert = b.base_start == b.base_end;
    if a_insert && b_insert {
        return false;
    }
    if a_insert {
        return insert_position_conflicts(a.base_start, b.base_start, b.base_end);
    }
    if b_insert {
        return insert_position_conflicts(b.base_start, a.base_start, a.base_end);
    }
    a.base_start < b.base_end && b.base_start < a.base_end
}

fn join_lines(lines: &[String], trailing: bool) -> Vec<u8> {
    let mut out = lines.join("\n").into_bytes();
    if trailing && !lines.is_empty() {
        out.push(b'\n');
    }
    out
}

/// Variants are optional text files (None = path absent), each already known
/// to differ from base. Returns the union result: None means the path should be
/// absent. Errors are stable reason codes for unavailable unions.
pub fn union_text(
    base: Option<&TextFile>,
    variants: &[Option<&TextFile>],
) -> std::result::Result<Option<Vec<u8>>, &'static str> {
    let empty = Vec::new();
    let base_lines = base.map(|file| &file.lines).unwrap_or(&empty);
    let base_present = base.is_some();
    let mut edits: Vec<(Hunk, usize, usize)> = Vec::new();
    let mut any_variant_present = false;
    for (variant_index, variant) in variants.iter().enumerate() {
        if let Some(file) = variant {
            any_variant_present = true;
            let variant_hunks = hunks(base_lines, &file.lines).ok_or("text_too_large")?;
            for (hunk_index, hunk) in variant_hunks.into_iter().enumerate() {
                if hunk.base_start == hunk.base_end && hunk.lines.is_empty() {
                    continue;
                }
                edits.push((hunk, variant_index, hunk_index));
            }
        } else if base_present && !base_lines.is_empty() {
            // Whole-file deletion against a present base.
            edits.push((Hunk { base_start: 0, base_end: base_lines.len(), lines: Vec::new() }, variant_index, 0));
        }
    }
    for i in 0..edits.len() {
        for j in (i + 1)..edits.len() {
            if edits[i].1 == edits[j].1 {
                continue;
            }
            if edit_conflict(&edits[i].0, &edits[j].0) {
                return Err("overlapping_changes");
            }
        }
    }
    edits.sort_by_key(|(hunk, variant_index, hunk_index)| (hunk.base_start, *variant_index, *hunk_index));
    let mut out: Vec<String> = Vec::new();
    let mut cursor = 0usize;
    for (hunk, _, _) in &edits {
        if hunk.base_start > cursor {
            out.extend(base_lines[cursor..hunk.base_start].iter().cloned());
            cursor = hunk.base_start;
        }
        out.extend(hunk.lines.iter().cloned());
        if hunk.base_end > cursor {
            cursor = hunk.base_end;
        }
    }
    if cursor < base_lines.len() {
        out.extend(base_lines[cursor..].iter().cloned());
    }
    if base_lines.is_empty() && out.is_empty() && !(base_present || any_variant_present) {
        return Ok(None);
    }
    let trailing = base.map(|file| file.trailing_newline).unwrap_or(false)
        || variants.iter().flatten().any(|file| file.trailing_newline);
    if !base_present && !any_variant_present {
        return Ok(None);
    }
    if !base_present && out.is_empty() && !any_variant_present {
        return Ok(None);
    }
    if base_present && !any_variant_present && out.is_empty() {
        return Ok(None);
    }
    Ok(Some(join_lines(&out, trailing)))
}

pub fn is_root_changelog(path: &str) -> bool {
    !path.contains('/') && path.eq_ignore_ascii_case("CHANGELOG.md")
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub date: String,
    pub username: String,
    pub text: String,
    pub cancelled: bool,
    pub reason: Option<String>,
}
const CANCELLED_SUFFIX: &str = " — DIBATALKAN: ";

/// Parses exactly `- [YYYY-MM-DD] @username: text` (text non-empty after trim).
pub fn parse_entry(line: &str) -> Option<Entry> {
    let rest = line.strip_prefix("- [")?;
    let close = rest.find(']')?;
    let date = &rest[..close];
    let date_bytes = date.as_bytes();
    if date_bytes.len() != 10
        || date_bytes[4] != b'-'
        || date_bytes[7] != b'-'
        || !date_bytes.iter().enumerate().all(|(i, b)| matches!(i, 4 | 7) || b.is_ascii_digit())
    {
        return None;
    }
    let month: u32 = date[5..7].parse().ok()?;
    let day: u32 = date[8..10].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let after = rest[close + 1..].strip_prefix(' ')?;
    let body = after.strip_prefix('@')?;
    let (username, entry_text) = body.split_once(": ")?;
    if username.is_empty()
        || username.len() > 64
        || !username.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return None;
    }
    if entry_text.trim().is_empty() {
        return None;
    }
    let entry_text = entry_text.trim_end_matches('\r').to_owned();
    if let Some((base, reason)) = entry_text.split_once(CANCELLED_SUFFIX) {
        if !base.trim().is_empty() && !reason.trim().is_empty() {
            return Some(Entry {
                date: date.to_owned(),
                username: username.to_owned(),
                text: base.to_owned(),
                cancelled: true,
                reason: Some(reason.trim().to_owned()),
            });
        }
    }
    Some(Entry { date: date.to_owned(), username: username.to_owned(), text: entry_text, cancelled: false, reason: None })
}
