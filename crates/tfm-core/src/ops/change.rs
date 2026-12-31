//! Changing an existing ZIP file: a new one is written next to it, and then takes its place.

use super::{
    Answer, Cancelled, Destination, FileInfo, Question, Secret, Worker, lock_progress,
    temporary_name,
};
use crate::apple_double;
use crate::archive::{Archive, Stored};
use crate::files::{ArchiveLock, Entered, FileKind, Meta};
use crate::pack::{Packer, Protection, entry_name};
use crate::platform::Platform;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

/// A temporary file, which is removed at the end unless it was renamed.
struct Temporary {
    path: PathBuf,
    platform: Arc<dyn Platform>,
}

impl Drop for Temporary {
    fn drop(&mut self) {
        self.platform.discard(&self.path);
    }
}

/// What the archive was before.
struct Old {
    archive: Arc<Archive>,
    _lock: ArchiveLock,
}

/// What one operation does to one archive. Added entries are written right away, to a temporary
/// file. What happens to the old ones is only remembered until the end. Paths are relative to the
/// top of the archive.
pub(super) struct Change {
    /// The archive as the user knows it.
    pub path: PathBuf,
    /// The same with links resolved.
    file: PathBuf,
    old: Option<Old>,
    // Before the temporary file, which has to be closed to be removed on Windows.
    packer: Option<Packer>,
    tmp: Temporary,
    /// The password that was typed for new files.
    typed: Option<Protection>,
    /// The bytes of the old archive that the progress already counts.
    expected: u64,
    /// Whether it is settled how new files are protected.
    protected: bool,
    added: HashMap<PathBuf, FileInfo>,
    /// Where old entries go, with everything below them; `None` if they are removed. The entry for
    /// the deepest folder counts.
    fates: HashMap<PathBuf, Option<PathBuf>>,
    /// The renamed ones by their new names.
    renamed: HashMap<PathBuf, PathBuf>,
}

impl Change {
    /// Where an old entry will be, or `None` if it goes.
    fn fate(&self, old: &Path) -> Option<PathBuf> {
        let decided = old.ancestors().find_map(|a| Some((a, self.fates.get(a)?)));
        match decided {
            None => Some(old.to_path_buf()),
            Some((_, None)) => None,
            Some((from, Some(to))) => Some(join(to, old.strip_prefix(from).unwrap_or(old))),
        }
    }

    /// The old entry that will have this path.
    fn origin(&self, path: &Path) -> Option<(PathBuf, Meta)> {
        let archive = &self.old.as_ref()?.archive;
        let moved = path.ancestors().find_map(|a| {
            let from = self.renamed.get(a)?;
            Some(join(from, path.strip_prefix(a).unwrap_or(path)))
        });
        moved.into_iter().chain([path.to_path_buf()]).find_map(|old| {
            let meta = archive.meta(&old)?;
            (self.fate(&old).as_deref() == Some(path)).then_some((old, meta))
        })
    }

    /// What will have this path, and whether it can be replaced.
    pub fn lookup(&self, path: &Path) -> Option<(FileInfo, bool)> {
        if let Some(info) = self.added.get(path) {
            return Some((*info, false));
        }
        self.origin(path).map(|(_, meta)| ((&meta).into(), true))
    }

    /// Removes an old entry and everything below it, with the attributes that macOS has put into
    /// the archive for them.
    pub fn remove(&mut self, path: &Path) {
        let attributes = [apple_double::place(path), apple_double::folder_of(path)];
        for path in [Some(path.to_path_buf())].into_iter().chain(attributes).flatten() {
            if let Some((old, _)) = self.origin(&path) {
                self.fates.insert(old, None);
            }
        }
    }

    /// Gives an old entry and everything below it another path, which has to be free. The
    /// attributes go with them.
    pub fn rename(&mut self, from: &Path, to: &Path) {
        // Some may be left from an item that isn't there any more.
        self.remove(to);
        self.set_path(from, to);
        for part in [apple_double::place, apple_double::folder_of] {
            let Some(from) = part(from).filter(|from| self.origin(from).is_some()) else {
                continue;
            };
            match part(to) {
                Some(to) => self.set_path(&from, &to),
                None => _ = self.fates.insert(from, None),
            }
        }
    }

    fn set_path(&mut self, from: &Path, to: &Path) {
        self.fates.insert(from.to_path_buf(), Some(to.to_path_buf()));
        self.renamed.insert(to.to_path_buf(), from.to_path_buf());
    }

    /// Whether this operation has already written this path.
    pub fn has_added(&self, path: &Path) -> bool {
        self.added.contains_key(path)
    }

    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.fates.is_empty()
    }

    pub fn added(&mut self, path: &Path, meta: &Meta) {
        // Only now, because the old one stays if the new one fails.
        self.remove(path);
        self.added.insert(path.to_path_buf(), meta.into());
    }

    /// The temporary file's name, which is unique.
    pub fn is_temporary(&self, path: &Path) -> bool {
        path.file_name() == self.tmp.path.file_name()
    }

    /// The file that the archive is written to while it is incomplete.
    pub fn tmp(&self) -> PathBuf {
        self.tmp.path.clone()
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    /// Completes the file of a new archive.
    pub fn finish(&mut self) -> io::Result<()> {
        self.packer.take().map_or(Ok(()), Packer::finish)
    }

    /// The place of something that is in this archive itself.
    pub fn holds(&self, path: &Path) -> Option<PathBuf> {
        let Old { archive, .. } = self.old.as_ref()?;
        let (file, inner) = path.ancestors().find_map(|a| {
            let inner = path.strip_prefix(a).ok()?;
            (a.canonicalize().ok()? == self.file).then_some((a, inner))
        })?;
        debug_assert!(file.is_file());
        let folder = archive.resolve(inner.parent()?).ok()?;
        Some(folder.join(inner.file_name()?))
    }

    pub fn packer(&mut self) -> io::Result<&mut Packer> {
        self.packer.as_mut().ok_or_else(|| io::Error::other("the archive isn't open"))
    }

    /// The real path of a folder, which needn't exist yet.
    pub fn resolve(&self, dir: &Path) -> io::Result<PathBuf> {
        let Some(Old { archive, .. }) = &self.old else { return Ok(dir.to_path_buf()) };
        for existing in dir.ancestors() {
            match archive.resolve(existing) {
                Ok(real) => return Ok(join(&real, dir.strip_prefix(existing).unwrap_or(dir))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(dir.to_path_buf())
    }

    /// The old entries that stay, with their new names if they get one.
    fn remaining(&self, stored: Vec<Stored>) -> io::Result<Vec<(Stored, Option<String>)>> {
        let mut last = HashMap::new();
        for s in &stored {
            last.insert(s.path.clone(), s.index);
        }
        let mut remaining = Vec::new();
        for s in stored {
            // Unsafe names lead nowhere, so no operation is about them.
            let Some(path) = s.path.clone().filter(|p| !p.as_os_str().is_empty()) else {
                remaining.push((s, None));
                continue;
            };
            match self.fate(&path) {
                None => {}
                Some(to) if to == path => remaining.push((s, None)),
                // The new name can't be there twice, and the last one counts.
                Some(_) if last.get(&s.path) != Some(&s.index) => {}
                Some(to) => {
                    let end = if s.is_dir { "/" } else { "" };
                    let name = entry_name(&to)? + end;
                    remaining.push((s, Some(name)));
                }
            }
        }
        self.drop_empty(&mut remaining);
        Ok(remaining)
    }

    /// Leaves out the folders for attributes that this change has emptied.
    fn drop_empty(&self, remaining: &mut Vec<(Stored, Option<String>)>) {
        let ours = |path: &Path| path.starts_with(apple_double::FOLDER);
        if !self.fates.keys().any(|path| ours(path)) {
            return;
        }
        let place = |s: &Stored| self.fate(s.path.as_ref()?).filter(|path| ours(path));
        let files = remaining.iter().filter(|(s, _)| !s.is_dir).filter_map(|(s, _)| place(s));
        let used: HashSet<PathBuf> = files
            .chain(self.added.keys().cloned())
            .flat_map(|path| path.ancestors().map(Path::to_path_buf).collect::<Vec<_>>())
            .collect();
        remaining.retain(|(s, _)| !s.is_dir || place(s).is_none_or(|path| used.contains(&path)));
    }

    /// Folders that would vanish because the archive has no entry for them, and nothing is left in
    /// them.
    fn vanishing(&self, remaining: &[(Stored, Option<String>)]) -> Vec<PathBuf> {
        let mut there: HashSet<PathBuf> = HashSet::new();
        let kept = remaining.iter().filter_map(|(s, _)| self.fate(s.path.as_ref()?));
        for path in kept.chain(self.added.keys().cloned()) {
            there.extend(path.ancestors().map(Path::to_path_buf));
        }
        let mut vanishing: Vec<PathBuf> = Vec::new();
        for old in self.fates.keys() {
            let Some(folder) = old.parent().and_then(|p| self.fate(p)) else { continue };
            // Nobody misses an empty folder for attributes.
            if folder.starts_with(apple_double::FOLDER) {
                continue;
            }
            if !folder.as_os_str().is_empty() && !there.contains(&folder) {
                there.extend(folder.ancestors().map(Path::to_path_buf));
                vanishing.push(folder);
            }
        }
        vanishing
    }
}

/// Unlike `Path::join`, adds nothing to the end if there is nothing to add.
fn join(folder: &Path, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() { folder.to_path_buf() } else { folder.join(rest) }
}

impl Worker {
    /// Begins a new archive, which `commit` can't complete.
    pub(super) fn new_change(&self, path: &Path, typed: Option<Protection>) -> Change {
        Change {
            path: path.to_path_buf(),
            file: path.to_path_buf(),
            old: None,
            packer: None,
            tmp: Temporary { path: temporary_name(path), platform: self.platform.clone() },
            typed,
            expected: 0,
            protected: false,
            added: HashMap::new(),
            fates: HashMap::new(),
            renamed: HashMap::new(),
        }
    }

    /// Begins to change an archive.
    pub(super) fn open_change(
        &mut self,
        path: &Path,
        typed: Option<Protection>,
    ) -> Result<Change, Cancelled> {
        let (file, lock, archive, prefix) = self.insist(path, |w| {
            let file = fs::canonicalize(path)?;
            let busy = || io::Error::other("Another operation is changing this ZIP file.");
            let lock = w.files.lock_archive(&file).ok_or_else(busy)?;
            // Replacing it would work even if it is locked or read-only.
            OpenOptions::new().write(true).open(&file)?;
            let archive = w.files.peek(path)?;
            let prefix = archive.has_prefix()?;
            Ok((file, lock, archive, prefix))
        })?;
        if prefix {
            let text = "This ZIP file has something else before the archive, such as a program, \
                        which would be lost. So tfm doesn't change it.";
            return Err(self.stop(path, text.into()));
        }
        let mut change = self.new_change(&file, typed);
        change.path = path.to_path_buf();
        change.old = Some(Old { archive, _lock: lock });
        Ok(change)
    }

    /// Opens the temporary file, if that hasn't happened yet.
    pub(super) fn start_writing(&mut self, change: &mut Change) -> Result<(), Cancelled> {
        if change.packer.is_none() {
            let (path, tmp) = (change.path.clone(), change.tmp());
            let mut options = OpenOptions::new();
            options.read(true).write(true).create_new(true);
            #[cfg(unix)]
            if change.old.is_some() {
                // Private until it gets the permissions of the old one.
                std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            }
            let file = self.insist(&path, |_| options.open(&tmp))?;
            change.packer = Some(Packer::new(file, None, self.on_write_error(&path)));
        }
        Ok(())
    }

    /// Settles how new files are protected, before the first one. In a protected archive they get
    /// the same password as the others, so it may have to be asked for.
    pub(super) fn protect(&mut self, change: &mut Change) -> Result<(), Cancelled> {
        if change.protected {
            return Ok(());
        }
        let archive = change.old.as_ref().map(|old| old.archive.clone());
        let method = archive.as_ref().and_then(|a| a.encryption());
        let protection = match (archive, method) {
            (Some(archive), Some(method)) => {
                let password = match archive.protection() {
                    Some(known) => known.password,
                    None => self.find_password(&change.path, change.typed.take())?,
                };
                Some(Protection { method, password })
            }
            _ => change.typed.clone(),
        };
        self.start_writing(change)?;
        if let Some(packer) = &mut change.packer {
            packer.set_protection(protection);
        }
        change.protected = true;
        Ok(())
    }

    fn find_password(
        &mut self,
        archive: &Path,
        typed: Option<Protection>,
    ) -> Result<String, Cancelled> {
        let mut password = typed.map(|p| p.password);
        let mut asked = false;
        loop {
            let attempt = password.clone();
            let entered = self.insist(archive, |w| w.files.enter(archive, attempt.clone()))?;
            if let (Entered::Ready { .. }, Some(password)) = (entered, password) {
                return Ok(password);
            }
            let question = Question::Password { path: archive.to_path_buf(), wrong: asked };
            password = match self.ask(question)? {
                Answer::Password(Secret(text)) => Some(text),
                _ => None,
            };
            asked = true;
        }
    }

    /// Writes the rest of the changed archive and puts it in place. `origin` is the archive that
    /// new files came from, if any.
    pub(super) fn commit(
        &mut self,
        mut change: Change,
        origin: Option<&Path>,
    ) -> Result<(), Cancelled> {
        let Some(archive) = change.old.as_ref().map(|old| old.archive.clone()) else {
            return Ok(());
        };
        if change.is_empty() {
            return Ok(());
        }
        let path = change.path.clone();
        self.enter(&path)?;
        self.start_writing(&mut change)?;
        if let Err(e) = self.keep_the_rest(&mut change, &archive) {
            // Cancelling also ends up here.
            self.check()?;
            return Err(self.stop(&path, self.platform.explain_error(&path, &e)));
        }
        let (file, tmp) = (change.file.clone(), change.tmp());
        let finished = change.finish().and_then(|()| {
            self.platform.keep_metadata(&file, &tmp)?;
            origin.map_or(Ok(()), |origin| self.platform.mark_origin(origin, &tmp))
        });
        self.check()?;
        if let Err(e) = finished {
            return Err(self.stop(&path, self.platform.explain_error(&path, &e)));
        }
        self.insist(&path, |w| {
            if Archive::stamp_of(&file) != archive.stamp() {
                return Ok(false);
            }
            w.platform.publish(&tmp, &file, true).map(|()| true)
        })
        .and_then(|published| {
            if published {
                return Ok(());
            }
            let text =
                "Another program changed this ZIP file in the meantime, so tfm left it as it is.";
            Err(self.stop(&path, text.into()))
        })?;
        // Here, because reading the list can take a while.
        let typed = change.typed.filter(|_| archive.encryption().is_none());
        self.files.refresh(&path, typed.map(|p| p.password));
        Ok(())
    }

    /// Lets the progress count the old entries from the start, so that it doesn't jump back.
    pub(super) fn expect_the_rest(&self, change: &mut Change) {
        let stored = change.old.as_ref().and_then(|old| old.archive.stored().ok());
        change.expected = stored.unwrap_or_default().iter().map(|s| s.packed_size).sum();
        self.update(|p| p.bytes_total += change.expected);
    }

    fn keep_the_rest(&mut self, change: &mut Change, archive: &Archive) -> io::Result<()> {
        let remaining = change.remaining(archive.stored()?)?;
        let vanishing = change.vanishing(&remaining);
        let expected = change.expected;
        let packer = change.packer()?;
        for folder in vanishing {
            packer.add_dir(&entry_name(&folder)?, &new_folder())?;
        }
        let total: u64 = remaining.iter().map(|(s, _)| s.packed_size).sum();
        self.update(|p| p.bytes_total = (p.bytes_total + total).saturating_sub(expected));
        for (stored, name) in remaining {
            let before = lock_progress(&self.shared).bytes_done;
            let shared = self.shared.clone();
            let progress = move |written| {
                lock_progress(&shared).bytes_done = before + written;
                !shared.cancel.load(Ordering::Relaxed)
            };
            packer.keep(archive, stored.index, name.as_deref(), Box::new(progress))?;
            // The header was counted as well.
            self.update(|p| p.bytes_done = before + stored.packed_size);
        }
        packer.set_comment(archive.comment())
    }

    // --- Moving out ---

    /// Begins to change the archives that something is moved out of. Before anything is read, so
    /// that a change in the meantime is noticed. Moving within one archive is part of the change
    /// of the destination.
    pub(super) fn open_sources(
        &mut self,
        sources: &[PathBuf],
        destination: Option<&Destination>,
    ) -> Result<Vec<Change>, Cancelled> {
        let real = |path: &Path| path.canonicalize().ok();
        let into = destination.and_then(|d| real(&self.archive_for(d)?.0));
        let mut leaving: Vec<Change> = Vec::new();
        for src in sources {
            let Some((archive, inner)) = self.files.archive_of(src) else { continue };
            let known = leaving.iter().any(|c| c.path == archive);
            if !inner.as_os_str().is_empty() && !known && real(&archive) != into {
                leaving.push(self.open_change(&archive, None)?);
            }
        }
        Ok(leaving)
    }

    /// Removes from the archives what was moved out of them.
    pub(super) fn remove_taken(&mut self, leaving: Vec<Change>) -> Result<(), Cancelled> {
        let taken = std::mem::take(&mut self.taken);
        for mut change in leaving {
            for path in &taken {
                if let Some(place) = change.holds(path) {
                    change.remove(&place);
                }
            }
            self.commit(change, None)?;
        }
        Ok(())
    }

    // --- Deleting and making folders ---

    /// Splits a path into its archive and the real path inside.
    pub(super) fn place(&self, change: &Change, path: &Path) -> io::Result<PathBuf> {
        let inner = self.files.archive_of(path).map(|(_, inner)| inner).unwrap_or_default();
        let folder = change.resolve(inner.parent().unwrap_or(Path::new("")))?;
        Ok(folder.join(inner.file_name().ok_or(io::ErrorKind::InvalidInput)?))
    }

    /// Runs `f` for every path, with one change for each archive.
    fn change_each(
        &mut self,
        paths: &[PathBuf],
        mut f: impl FnMut(&mut Self, &mut Change, &Path) -> io::Result<()>,
    ) -> Result<(), Cancelled> {
        let mut archives: Vec<(PathBuf, Vec<&PathBuf>)> = Vec::new();
        for path in paths {
            let Some((archive, _)) = self.files.archive_of(path) else { continue };
            match archives.iter_mut().find(|(a, _)| *a == archive) {
                Some((_, paths)) => paths.push(path),
                None => archives.push((archive, vec![path])),
            }
        }
        for (archive, paths) in archives {
            let mut change = self.open_change(&archive, None)?;
            self.update(|p| {
                p.counting = false;
                p.items_total += paths.len() as u64;
            });
            for path in paths {
                self.enter(path)?;
                self.start_writing(&mut change)?;
                self.attempt(path, |w| f(w, &mut change, path))?;
                self.update(|p| p.items_done += 1);
            }
            self.commit(change, None)?;
        }
        Ok(())
    }

    pub(super) fn delete_inside(&mut self, paths: &[PathBuf]) -> Result<(), Cancelled> {
        self.change_each(paths, |w, change, path| {
            let place = w.place(change, path)?;
            change.lookup(&place).ok_or(io::ErrorKind::NotFound)?;
            change.remove(&place);
            Ok(())
        })
    }

    pub(super) fn make_dirs_inside(&mut self, paths: &[PathBuf]) -> Result<(), Cancelled> {
        self.change_each(paths, |w, change, path| {
            let place = w.place(change, path)?;
            if change.lookup(&place).is_some() {
                return Err(io::Error::other("This name already exists."));
            }
            let meta = new_folder();
            change.packer()?.add_dir(&entry_name(&place)?, &meta)?;
            change.added(&place, &meta);
            Ok(())
        })
    }
}

fn new_folder() -> Meta {
    let modified = Some(SystemTime::now());
    Meta { kind: FileKind::Dir, size: 0, modified, offline: false, mode: Some(0o755) }
}
