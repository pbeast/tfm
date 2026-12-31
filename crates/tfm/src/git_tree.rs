//! Arranges changed files by their folders, for the Git panel.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use tfm_core::git::Changed;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub path: PathBuf,
    /// The part of the path that the folders above don't show.
    pub name: PathBuf,
    /// The lines of the tree before it.
    pub lines: String,
    pub folded: bool,
    /// How many changed files are in it.
    pub files: usize,
}

pub enum Node<'a> {
    Folder(Folder),
    /// A file, and the lines of the tree before it.
    File(&'a Changed, String),
}

/// The files by folder, with the folders first. Those in folded folders are left out.
pub fn tree<'a>(files: &'a [Changed], is_folded: &dyn Fn(&Path) -> bool) -> Vec<Node<'a>> {
    let mut files: Vec<&Changed> = files.iter().collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut nodes = Vec::new();
    level(&files, Path::new(""), None, is_folded, &mut nodes);
    nodes
}

/// The folder directly in `above` that the file is in, if it is in one.
fn folder_in<'a>(file: &'a Changed, above: &Path) -> Option<&'a OsStr> {
    let mut parts = file.path.strip_prefix(above).ok()?.components();
    let first = parts.next()?;
    parts.next().map(|_| first.as_os_str())
}

/// Adds what is in the folder `above`. `lines` are those that pass by from the levels over it; the
/// top level has none.
fn level<'a>(
    files: &[&'a Changed],
    above: &Path,
    lines: Option<&str>,
    is_folded: &dyn Fn(&Path) -> bool,
    nodes: &mut Vec<Node<'a>>,
) {
    let same_folder = |a: &&Changed, b: &&Changed| folder_in(a, above) == folder_in(b, above);
    let (here, inside): (Vec<_>, Vec<_>) =
        files.iter().copied().partition(|f| folder_in(f, above).is_none());
    let mut groups = inside.chunk_by(same_folder).peekable();
    while let Some(group) = groups.next() {
        let Some(first) = folder_in(group[0], above) else { continue };
        let mut path = above.join(first);
        // A folder with nothing but one other folder shares its row.
        while let Some(next) = folder_in(group[0], &path)
            && group.iter().all(|f| folder_in(f, &path) == Some(next))
        {
            path.push(next);
        }
        let last = groups.peek().is_none() && here.is_empty();
        let folded = is_folded(&path);
        nodes.push(Node::Folder(Folder {
            name: path.strip_prefix(above).unwrap_or(&path).into(),
            path: path.clone(),
            lines: lines
                .map(|l| format!("{l}{}", if last { "└─" } else { "├─" }))
                .unwrap_or_default(),
            folded,
            files: group.len(),
        }));
        if !folded {
            let passing = lines.map(|l| format!("{l}{}", if last { "  " } else { "│ " }));
            level(group, &path, Some(&passing.unwrap_or_default()), is_folded, nodes);
        }
    }
    for (i, file) in here.iter().enumerate() {
        let end = if i + 1 == here.len() { "└── " } else { "├── " };
        // On the top level, under the names of the folders.
        let lines = lines.map_or("  ".into(), |l| format!("{l}{end}"));
        nodes.push(Node::File(file, lines));
    }
}
