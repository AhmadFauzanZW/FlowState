use crate::flow::{ChangeKind, StatusEntry};
use gpui_component::tree::TreeItem;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckState {
    Unchecked,
    Indeterminate,
    Checked,
}

#[derive(Clone, Debug)]
pub struct NodeMeta {
    pub rel_path: String,
    pub label: String,
    pub is_dir: bool,
    pub check: CheckState,
    pub file_count: usize,
    pub staged_count: usize,
    pub untracked_count: usize,
    pub entry: Option<StatusEntry>,
}

impl NodeMeta {
    pub fn can_discard(&self) -> bool {
        if self.is_dir {
            // Safe two-step best practice: disallow direct folder Discard if any file is staged or only untracked.
            let tracked_unstaged = self
                .file_count
                .saturating_sub(self.staged_count)
                .saturating_sub(self.untracked_count);
            self.staged_count == 0 && tracked_unstaged > 0
        } else {
            self.entry
                .as_ref()
                .is_some_and(|e| e.kind.is_tracked_unstaged())
        }
    }

    pub fn discard_disabled_reason(&self) -> Option<&'static str> {
        if self.can_discard() {
            return None;
        }
        if self.is_dir {
            if self.staged_count > 0 {
                return Some("Unstage staged files in this folder before discarding");
            }
            return Some("No tracked unstaged changes in this folder");
        }
        match self.entry.as_ref().map(|e| e.kind) {
            Some(ChangeKind::StagedAdd | ChangeKind::StagedModify | ChangeKind::StagedDelete) => {
                Some("Unstage first before discarding (two-step safety)")
            }
            Some(ChangeKind::Untracked) => {
                Some("Untracked files are never deleted by `flow discard`")
            }
            _ => Some("Cannot discard"),
        }
    }
}

#[derive(Default)]
struct DirBuilder {
    dirs: BTreeMap<String, DirBuilder>,
    files: Vec<StatusEntry>,
}

pub fn build_tree(
    entries: &[StatusEntry],
    filter: &str,
) -> (Vec<TreeItem>, HashMap<String, NodeMeta>) {
    let needle = filter.trim().to_ascii_lowercase();
    let mut root = DirBuilder::default();

    for entry in entries {
        if !needle.is_empty() && !entry.path.to_ascii_lowercase().contains(&needle) {
            continue;
        }
        let parts: Vec<&str> = entry.path.split('/').collect();
        let mut cursor = &mut root;
        for dir in &parts[..parts.len().saturating_sub(1)] {
            cursor = cursor.dirs.entry((*dir).to_owned()).or_default();
        }
        cursor.files.push(entry.clone());
    }

    let mut meta_map = HashMap::new();
    let items = emit_children(&root, "", &mut meta_map);
    (items, meta_map)
}

fn emit_children(
    node: &DirBuilder,
    prefix: &str,
    meta_map: &mut HashMap<String, NodeMeta>,
) -> Vec<TreeItem> {
    let mut items = Vec::new();

    for (dir_name, child_dir) in &node.dirs {
        let rel_path = if prefix.is_empty() {
            dir_name.clone()
        } else {
            format!("{prefix}/{dir_name}")
        };
        let children = emit_children(child_dir, &rel_path, meta_map);
        let (file_count, staged_count, untracked_count) = summarize_dir(&children, meta_map);
        let check = if file_count > 0 && staged_count == file_count {
            CheckState::Checked
        } else if staged_count > 0 {
            CheckState::Indeterminate
        } else {
            CheckState::Unchecked
        };
        let id = format!("dir:{rel_path}");
        meta_map.insert(
            id.clone(),
            NodeMeta {
                rel_path: rel_path.clone(),
                label: dir_name.clone(),
                is_dir: true,
                check,
                file_count,
                staged_count,
                untracked_count,
                entry: None,
            },
        );
        items.push(
            TreeItem::new(id, dir_name.clone())
                .folder(true)
                .expanded(true)
                .children(children),
        );
    }

    let mut files = node.files.clone();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    for entry in files {
        let file_name = entry
            .path
            .rsplit('/')
            .next()
            .unwrap_or(&entry.path)
            .to_owned();
        let is_staged = entry.kind.is_staged();
        let is_untracked = entry.kind == ChangeKind::Untracked;
        let id = format!("file:{}", entry.path);
        meta_map.insert(
            id.clone(),
            NodeMeta {
                rel_path: entry.path.clone(),
                label: file_name.clone(),
                is_dir: false,
                check: if is_staged {
                    CheckState::Checked
                } else {
                    CheckState::Unchecked
                },
                file_count: 1,
                staged_count: usize::from(is_staged),
                untracked_count: usize::from(is_untracked),
                entry: Some(entry),
            },
        );
        items.push(TreeItem::new(id, file_name));
    }

    items
}

fn summarize_dir(
    children: &[TreeItem],
    meta_map: &HashMap<String, NodeMeta>,
) -> (usize, usize, usize) {
    let mut files = 0usize;
    let mut staged = 0usize;
    let mut untracked = 0usize;
    for child in children {
        if let Some(m) = meta_map.get(child.id.as_ref()) {
            files += m.file_count;
            staged += m.staged_count;
            untracked += m.untracked_count;
        }
    }
    (files, staged, untracked)
}
