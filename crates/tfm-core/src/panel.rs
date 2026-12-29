//! One panel: a folder's entries, the cursor, sorting and selection.

use crate::mask::{Mask, MaskMode, fold, quick_match};
use crate::platform::Platform;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The ".." entry.
    Parent,
    Dir,
    File,
    LinkToDir,
    LinkToFile,
    BrokenLink,
    /// Sockets, pipes, devices.
    Special,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: OsString,
    pub kind: Kind,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub hidden: bool,
    /// A file the system would run, as far as the folder listing tells.
    pub executable: bool,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, Kind::Parent | Kind::Dir | Kind::LinkToDir)
    }

    pub fn display_name(&self) -> String {
        display(&self.name)
    }
}

/// A name that is safe to draw: control characters could otherwise disturb the terminal.
pub fn display(name: &OsStr) -> String {
    name.to_string_lossy().chars().map(|c| if c.is_control() { '\u{fffd}' } else { c }).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Extension,
    Modified,
    Size,
    Unsorted,
}

pub struct Panel {
    platform: Arc<dyn Platform>,
    path: PathBuf,
    all: Vec<Entry>,
    /// Indexes into `all`, after hiding and sorting.
    visible: Vec<usize>,
    selected: HashSet<OsString>,
    cursor: usize,
    pub sort: SortKey,
    pub reverse: bool,
    show_hidden: bool,
    dir_modified: Option<SystemTime>,
    /// Whether the executable permission means anything here.
    marks_executables: bool,
}

impl Panel {
    pub fn new(platform: Arc<dyn Platform>, path: &Path) -> io::Result<Panel> {
        let mut panel = Panel {
            platform,
            path: path.to_path_buf(),
            all: Vec::new(),
            visible: Vec::new(),
            selected: HashSet::new(),
            cursor: 0,
            sort: SortKey::Name,
            reverse: false,
            show_hidden: false,
            dir_modified: None,
            marks_executables: true,
        };
        panel.open(path)?;
        Ok(panel)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn entries(&self) -> impl ExactSizeIterator<Item = &Entry> {
        self.visible.iter().map(|&i| &self.all[i])
    }

    pub fn current(&self) -> Option<&Entry> {
        self.visible.get(self.cursor).map(|&i| &self.all[i])
    }

    /// Full path of the entry under the cursor; `None` on "..".
    pub fn current_path(&self) -> Option<PathBuf> {
        let e = self.current().filter(|e| e.kind != Kind::Parent)?;
        Some(self.path.join(&e.name))
    }

    pub fn move_to(&mut self, index: usize) {
        self.cursor = index.min(self.len().saturating_sub(1));
    }

    pub fn move_by(&mut self, delta: isize) {
        self.move_to(self.cursor.saturating_add_signed(delta));
    }

    pub fn move_to_name(&mut self, name: &OsStr) -> bool {
        let found = self.entries().position(|e| e.name == name);
        if let Some(i) = found {
            self.cursor = i;
        }
        found.is_some()
    }

    // --- Reading folders ---

    /// Returns the entries, and whether the executable permission means anything there.
    fn read(&self, path: &Path) -> io::Result<(Vec<Entry>, bool)> {
        let mut all = Vec::new();
        if path.parent().is_some() {
            all.push(Entry {
                name: "..".into(),
                kind: Kind::Parent,
                size: 0,
                modified: None,
                hidden: false,
                executable: false,
            });
        }
        let marks_executables = self.platform.marks_executables(path);
        for item in fs::read_dir(path)? {
            let item = item?;
            // An entry can disappear between listing and reading it.
            let Ok(meta) = item.metadata() else { continue };
            let kind = if meta.is_symlink() {
                match fs::metadata(item.path()) {
                    Ok(m) if m.is_dir() => Kind::LinkToDir,
                    Ok(_) => Kind::LinkToFile,
                    Err(_) => Kind::BrokenLink,
                }
            } else if meta.is_dir() {
                Kind::Dir
            } else if meta.is_file() {
                Kind::File
            } else {
                Kind::Special
            };
            let name = item.file_name();
            all.push(Entry {
                hidden: self.platform.is_hidden(&name, &meta),
                executable: marks_executables && self.platform.is_executable(&name, &meta),
                size: if kind == Kind::Dir { 0 } else { meta.len() },
                modified: meta.modified().ok(),
                name,
                kind,
            });
        }
        Ok((all, marks_executables))
    }

    /// Opens a folder. On failure the panel stays as it was.
    pub fn open(&mut self, path: &Path) -> io::Result<()> {
        let dir_modified = path.metadata().and_then(|m| m.modified()).ok();
        let (all, marks_executables) = self.read(path)?;
        let came_from = (self.path.parent() == Some(path))
            .then(|| self.path.file_name().map(OsStr::to_os_string))
            .flatten();
        self.dir_modified = dir_modified;
        self.path = path.to_path_buf();
        self.all = all;
        self.marks_executables = marks_executables;
        self.selected.clear();
        self.cursor = 0;
        self.arrange();
        if let Some(name) = came_from {
            self.move_to_name(&name);
        }
        Ok(())
    }

    /// Rereads the folder, keeping the cursor and selection. If the folder is gone, opens the
    /// nearest one that still exists.
    pub fn reload(&mut self) -> io::Result<()> {
        let dir_modified = self.path.metadata().and_then(|m| m.modified()).ok();
        match self.read(&self.path) {
            Ok((all, marks_executables)) => {
                let name = self.current().map(|e| e.name.clone());
                self.dir_modified = dir_modified;
                self.all = all;
                self.marks_executables = marks_executables;
                self.arrange();
                if let Some(name) = name {
                    self.move_to_name(&name);
                }
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut result = Err(e);
                for dir in self.path.clone().ancestors().skip(1) {
                    result = self.open(dir);
                    if result.is_ok() {
                        break;
                    }
                }
                result
            }
            Err(e) => {
                // Don't retry on every check when the folder can't be read.
                self.dir_modified = dir_modified;
                Err(e)
            }
        }
    }

    /// Whether the folder or anything in it changed since it was read.
    pub fn is_stale(&self) -> bool {
        self.path.metadata().and_then(|m| m.modified()).ok() != self.dir_modified
            || self.all.iter().filter(|e| e.kind != Kind::Parent).any(|e| {
                self.path.join(&e.name).symlink_metadata().is_ok_and(|m| {
                    let executable =
                        self.marks_executables && self.platform.is_executable(&e.name, &m);
                    m.modified().ok() != e.modified
                        || (!m.is_dir() && m.len() != e.size)
                        || executable != e.executable
                })
            })
    }

    // --- Sorting and hiding ---

    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    pub fn set_show_hidden(&mut self, show: bool) {
        self.show_hidden = show;
        self.rearrange();
    }

    /// Sorts by a key; choosing the current key again reverses the order, as in FAR.
    pub fn sort_by(&mut self, key: SortKey) {
        self.reverse = self.sort == key && !self.reverse;
        self.sort = key;
        self.rearrange();
    }

    fn rearrange(&mut self) {
        let name = self.current().map(|e| e.name.clone());
        self.arrange();
        if let Some(name) = name {
            self.move_to_name(&name);
        }
    }

    fn arrange(&mut self) {
        let mut order: Vec<(usize, String, String)> = self
            .all
            .iter()
            .enumerate()
            .filter(|(_, e)| self.show_hidden || !e.hidden)
            .map(|(i, e)| {
                let ext = match Path::new(&e.name).extension() {
                    Some(x) if self.sort == SortKey::Extension && !e.is_dir() => {
                        fold(&x.to_string_lossy())
                    }
                    _ => String::new(),
                };
                (i, fold(&e.name.to_string_lossy()), ext)
            })
            .collect();
        let (all, sort, reverse) = (&self.all, self.sort, self.reverse);
        order.sort_by(|(ai, an, ax), (bi, bn, bx)| {
            let (a, b) = (&all[*ai], &all[*bi]);
            let group = |e: &Entry| match e.kind {
                Kind::Parent => 0,
                _ if e.is_dir() => 1,
                _ => 2,
            };
            let by_name = || an.cmp(bn).then_with(|| a.name.cmp(&b.name));
            let by_key = match sort {
                SortKey::Name => by_name(),
                SortKey::Extension => ax.cmp(bx).then_with(by_name),
                // Newest and largest first.
                SortKey::Modified => b.modified.cmp(&a.modified).then_with(by_name),
                SortKey::Size => b.size.cmp(&a.size).then_with(by_name),
                SortKey::Unsorted => Ordering::Equal,
            };
            let by_key = if reverse { by_key.reverse() } else { by_key };
            group(a).cmp(&group(b)).then(by_key)
        });
        self.visible = order.into_iter().map(|(i, _, _)| i).collect();
        // Never keep something selected that the user can't see.
        let names: HashSet<&OsStr> =
            self.visible.iter().map(|&i| all[i].name.as_os_str()).collect();
        self.selected.retain(|n| names.contains(n.as_os_str()));
        self.move_to(self.cursor);
    }

    // --- Selection ---

    pub fn is_selected(&self, entry: &Entry) -> bool {
        self.selected.contains(&entry.name)
    }

    pub fn toggle_current(&mut self) {
        let Some(e) = self.current().filter(|e| e.kind != Kind::Parent) else {
            return;
        };
        let name = e.name.clone();
        if !self.selected.remove(&name) {
            self.selected.insert(name);
        }
    }

    /// Selects or deselects the entries at these positions, except "..".
    pub fn set_selected(&mut self, rows: std::ops::RangeInclusive<usize>, select: bool) {
        for row in rows {
            let Some(&i) = self.visible.get(row) else { break };
            let e = &self.all[i];
            if e.kind == Kind::Parent {
                continue;
            }
            if select {
                self.selected.insert(e.name.clone());
            } else {
                self.selected.remove(&e.name);
            }
        }
    }

    /// Changes the selection by mask, of files and optionally folders. Returns how many changed.
    pub fn select_mask(&mut self, mask: &Mask, mode: MaskMode, folders: bool) -> usize {
        let names: Vec<OsString> = self
            .entries()
            .filter(|e| e.kind != Kind::Parent && (folders || !e.is_dir()))
            .filter(|e| mask.matches(&e.name.to_string_lossy()))
            .map(|e| e.name.clone())
            .collect();
        let mut changed = 0;
        for name in names {
            let select = match mode {
                MaskMode::Select => true,
                MaskMode::Deselect => false,
                MaskMode::Invert => !self.selected.contains(&name),
            };
            let did = if select { self.selected.insert(name) } else { self.selected.remove(&name) };
            changed += usize::from(did);
        }
        changed
    }

    pub fn deselect(&mut self, paths: &[PathBuf]) {
        for p in paths {
            if p.parent() == Some(&self.path)
                && let Some(name) = p.file_name()
            {
                self.selected.remove(name);
            }
        }
    }

    /// Number and total size of the selected entries.
    pub fn selection_summary(&self) -> (usize, u64) {
        self.entries()
            .filter(|e| self.is_selected(e))
            .fold((0, 0), |(n, size), e| (n + 1, size + e.size))
    }

    /// What an operation applies to: the selection, or the entry under the cursor.
    pub fn targets(&self) -> Vec<PathBuf> {
        if self.selected.is_empty() {
            return self.current_path().into_iter().collect();
        }
        self.entries().filter(|e| self.is_selected(e)).map(|e| self.path.join(&e.name)).collect()
    }

    // --- Quick find ---

    /// Moves to the first match at or after `from`, wrapping around.
    pub fn find(&mut self, typed: &str, from: usize, backwards: bool) -> bool {
        let len = self.len();
        let found = (0..len)
            .map(|i| if backwards { (from + len - i) % len } else { (from + i) % len })
            .find(|&i| {
                let e = &self.all[self.visible[i]];
                e.kind != Kind::Parent && quick_match(typed, &e.name.to_string_lossy())
            });
        if let Some(i) = found {
            self.cursor = i;
        }
        found.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::native;

    fn setup() -> (tempfile::TempDir, Panel) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        for (name, size) in [("b.txt", 3), ("A.rs", 1), ("c.rs", 2), (".hid", 9)] {
            fs::write(dir.path().join(name), vec![0; size]).unwrap();
        }
        let panel = Panel::new(native(), dir.path()).unwrap();
        (dir, panel)
    }

    fn names(p: &Panel) -> Vec<String> {
        p.entries().map(Entry::display_name).collect()
    }

    #[test]
    fn sorts_folders_first() {
        let (_dir, mut p) = setup();
        assert_eq!(names(&p), ["..", "sub", "A.rs", "b.txt", "c.rs"]);
        p.sort_by(SortKey::Size);
        assert_eq!(names(&p), ["..", "sub", "b.txt", "c.rs", "A.rs"]);
        p.sort_by(SortKey::Size);
        assert_eq!(names(&p), ["..", "sub", "A.rs", "c.rs", "b.txt"]);
        p.sort_by(SortKey::Extension);
        assert_eq!(names(&p), ["..", "sub", "A.rs", "c.rs", "b.txt"]);
    }

    #[test]
    fn hiding_drops_selection_of_hidden_files() {
        let (_dir, mut p) = setup();
        p.set_show_hidden(true);
        assert!(p.move_to_name(OsStr::new(".hid")));
        p.toggle_current();
        assert_eq!(p.selection_summary(), (1, 9));
        p.set_show_hidden(false);
        assert_eq!(p.selection_summary(), (0, 0));
    }

    #[test]
    fn masks_invert_and_targets() {
        let (dir, mut p) = setup();
        assert_eq!(p.targets(), Vec::<PathBuf>::new()); // on ".."
        assert_eq!(p.select_mask(&Mask::parse("*.rs").unwrap(), MaskMode::Select, false), 2);
        assert_eq!(p.targets(), [dir.path().join("A.rs"), dir.path().join("c.rs")]);
        assert_eq!(p.select_mask(&Mask::parse("*").unwrap(), MaskMode::Invert, false), 3);
        assert_eq!(p.targets(), [dir.path().join("b.txt")]);
        // With folders, but never "..".
        assert_eq!(p.select_mask(&Mask::parse("*").unwrap(), MaskMode::Select, true), 3);
        assert_eq!(p.targets().len(), 4);
        assert_eq!(p.select_mask(&Mask::parse("*|b*").unwrap(), MaskMode::Deselect, true), 3);
        assert_eq!(p.targets(), [dir.path().join("b.txt")]);
        p.deselect(&[dir.path().join("b.txt")]);
        assert_eq!(p.selection_summary().0, 0);
    }

    #[test]
    fn going_up_lands_on_the_folder_left() {
        let (dir, mut p) = setup();
        p.open(&dir.path().join("sub")).unwrap();
        assert_eq!(names(&p), [".."]);
        p.open(dir.path()).unwrap();
        assert_eq!(p.current().unwrap().display_name(), "sub");
    }

    #[test]
    fn failing_to_open_changes_nothing() {
        let (dir, mut p) = setup();
        assert!(p.open(&dir.path().join("missing")).is_err());
        assert_eq!(p.path(), dir.path());
        assert_eq!(p.len(), 5);
    }

    #[test]
    fn reload_leaves_a_deleted_folder() {
        let (dir, mut p) = setup();
        p.open(&dir.path().join("sub")).unwrap();
        fs::remove_dir(dir.path().join("sub")).unwrap();
        assert!(p.is_stale());
        p.reload().unwrap();
        assert_eq!(p.path(), dir.path());
    }

    #[test]
    fn notices_a_file_that_only_grew() {
        let (dir, p) = setup();
        assert!(!p.is_stale());
        fs::write(dir.path().join("b.txt"), "longer than before").unwrap();
        assert!(p.is_stale());
    }

    #[cfg(unix)]
    #[test]
    fn executable_files_are_marked() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (dir, mut p) = setup();
        let chmod = |mode| {
            let path = dir.path().join("b.txt");
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        let marked = |p: &Panel| -> Vec<String> {
            p.entries().filter(|e| e.executable).map(Entry::display_name).collect()
        };
        symlink("b.txt", dir.path().join("link")).unwrap();
        p.reload().unwrap();
        assert!(marked(&p).is_empty() && !p.is_stale());
        // Only the permission changes, which the panel has to notice.
        chmod(0o755);
        assert!(p.is_stale());
        p.reload().unwrap();
        assert_eq!(marked(&p), ["b.txt"]);
        assert!(!p.is_stale());
        chmod(0o644);
        assert!(p.is_stale());
    }

    #[test]
    fn quick_find_wraps() {
        let (_dir, mut p) = setup();
        assert!(p.find("c", 0, false));
        assert_eq!(p.cursor(), 4);
        assert!(p.find("a", 4, false));
        assert_eq!(p.cursor(), 2);
        assert!(!p.find("zz", 0, false));
        assert_eq!(p.cursor(), 2);
    }
}
