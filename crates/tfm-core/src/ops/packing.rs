//! Copying and moving into a ZIP file, a new one or an existing one.

use super::change::Change;
use super::{
    Answer, Cancelled, Choices, Conflict, Destination, Question, Step, Worker, lock_progress,
};
use crate::apple_double;
use crate::files::{FileKind, Meta, is_zip_name};
use crate::pack::{OnError, Protection, entry_name};
use crate::sftp::disconnected_server;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

/// Something that is completely in the archive, as it was when it was packed.
type Packed = (PathBuf, Meta);

/// What to do about the place of a new archive.
enum Place {
    Free,
    Replace,
    Add,
}

impl Worker {
    pub(super) fn pack(
        &mut self,
        sources: &[PathBuf],
        mut path: PathBuf,
        protection: Option<Protection>,
        moving: bool,
    ) -> Result<(), Cancelled> {
        if let Some(dir) = path.parent() {
            self.insist(dir, |_| fs::create_dir_all(dir))?;
        }
        // Windows would create a hidden part of another file for "a:b.zip".
        if let Err(e) = self.files.check_name(&path) {
            return Err(self.stop(&path, e.to_string()));
        }
        let mut replace = match self.settle(sources, &mut path, true)? {
            Place::Free => false,
            Place::Replace => true,
            Place::Add => {
                return self.pack_into(sources, &Destination::Into(path), protection, moving);
            }
        };
        self.count(sources)?;
        let mut change = self.new_change(&path, protection);
        self.start_writing(&mut change)?;
        let mut packed = Vec::new();
        for src in sources {
            let name = PathBuf::from(src.file_name().unwrap_or_default());
            self.pack_item(&mut change, src, name, &mut packed)?;
        }
        self.enter(&path)?;
        let origin = self.origin_of(sources);
        let tmp = change.tmp();
        let finished = change.finish().and_then(|()| match origin {
            Some(origin) => self.platform.mark_origin(&origin, &tmp),
            None => Ok(()),
        });
        if let Err(e) = finished {
            return Err(self.stop(&path, self.platform.explain_error(&path, &e)));
        }
        self.nothing_packed = packed.is_empty();
        if packed.is_empty() {
            return Ok(());
        }
        self.publish_archive(sources, &mut path, &tmp, &mut replace)?;
        if moving { self.delete_packed(packed) } else { Ok(()) }
    }

    /// The archive that something is copied into, and the place inside.
    pub(super) fn archive_for(&self, destination: &Destination) -> Option<(PathBuf, PathBuf)> {
        match destination {
            Destination::Into(path) => self.files.archive_of(path),
            Destination::Exact(path) | Destination::Typed(path) => {
                self.files.archive_of(path).filter(|(_, inner)| !inner.as_os_str().is_empty())
            }
            Destination::Zip { .. } => None,
        }
    }

    /// Copies or moves into an existing archive.
    pub(super) fn pack_into(
        &mut self,
        sources: &[PathBuf],
        destination: &Destination,
        protection: Option<Protection>,
        moving: bool,
    ) -> Result<(), Cancelled> {
        let Some((archive, inner)) = self.archive_for(destination) else { return Ok(()) };
        let mut change = self.open_change(&archive, protection)?;
        let folder_in = sources.iter().find_map(|src| self.folder_refusal(src, change.file()));
        if let Some(message) = folder_in {
            return Err(self.stop(&archive, message.into()));
        }
        let exact = matches!(destination, Destination::Exact(_));
        let (folder, name) = match (exact, inner.parent()) {
            (true, Some(folder)) => (folder, inner.file_name()),
            _ => (inner.as_path(), None),
        };
        let folder = self.insist(&archive.join(folder), |_| change.resolve(folder))?;
        // Moving within the archive only changes names.
        let renamed = |src: &PathBuf| moving && change.holds(src).is_some();
        let copied: Vec<_> = sources.iter().filter(|src| !renamed(src)).cloned().collect();
        self.count(&copied)?;
        self.expect_the_rest(&mut change);
        let mut packed = Vec::new();
        for src in sources {
            let place = folder.join(name.or(src.file_name()).unwrap_or_default());
            if moving && change.holds(src).is_some() {
                self.move_within(&mut change, src, place)?;
            } else {
                self.pack_item(&mut change, src, place, &mut packed)?;
            }
        }
        let origin = self.origin_of(sources);
        self.commit(change, origin.as_deref())?;
        if moving { self.delete_packed(packed) } else { Ok(()) }
    }

    /// The archive that the sources are in.
    fn origin_of(&self, sources: &[PathBuf]) -> Option<PathBuf> {
        let (archive, inner) = self.files.archive_of(sources.first()?)?;
        (!inner.as_os_str().is_empty()).then_some(archive)
    }

    /// Runs a step that the archive can't do without, until it succeeds. "Skip all" doesn't apply.
    pub(super) fn insist<T>(
        &mut self,
        path: &Path,
        mut f: impl FnMut(&mut Self) -> io::Result<T>,
    ) -> Result<T, Cancelled> {
        loop {
            match f(self) {
                Ok(value) => return Ok(value),
                Err(e) => {
                    let message = self.platform.explain_error(path, &e);
                    let choices = Choices::Retry;
                    let path = path.to_path_buf();
                    let disconnected = disconnected_server(&e).map(String::from);
                    match self.ask(Question::Error { path, message, choices, disconnected })? {
                        Answer::Retry => {}
                        _ => return Err(Cancelled),
                    }
                }
            }
        }
    }

    /// Says why the archive can't be created or changed.
    pub(super) fn stop(&self, path: &Path, message: String) -> Cancelled {
        let _ = self.ask(Question::Error {
            path: path.to_path_buf(),
            message,
            choices: Choices::Stop,
            disconnected: None,
        });
        Cancelled
    }

    /// Asks about writes that fail, for example because the disk is full.
    pub(super) fn on_write_error(&self, path: &Path) -> OnError {
        let (talk, platform, path) = (self.talk.clone(), self.platform.clone(), path.to_path_buf());
        Box::new(move |e| {
            let message = platform.explain_error(&path, e);
            let choices = Choices::Retry;
            let answer = talk.ask(Question::Error {
                path: path.clone(),
                message,
                choices,
                disconnected: None,
            });
            let retry = matches!(answer, Ok(Answer::Retry));
            if !retry {
                talk.shared.cancel.store(true, Ordering::Relaxed);
            }
            retry
        })
    }

    fn publish_archive(
        &mut self,
        sources: &[PathBuf],
        path: &mut PathBuf,
        tmp: &Path,
        replace: &mut bool,
    ) -> Result<(), Cancelled> {
        loop {
            // Completing the archive may have taken a while.
            self.check()?;
            let published =
                self.insist(path, |w| match w.platform.publish(tmp, path, *replace) {
                    Ok(()) => Ok(true),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists && !*replace => Ok(false),
                    Err(e) => Err(e),
                })?;
            if published {
                return Ok(());
            }
            // The destination appeared in the meantime, so ask about it.
            *replace = matches!(self.settle(sources, path, false)?, Place::Replace);
        }
    }

    /// Finds out whether the archive can get this path, which the user may change. `add` allows
    /// putting the sources into the archive that is there.
    fn settle(
        &mut self,
        sources: &[PathBuf],
        path: &mut PathBuf,
        add: bool,
    ) -> Result<Place, Cancelled> {
        loop {
            if let Some(message) = self.refusal(sources, path) {
                return Err(self.stop(path, message.into()));
            }
            let Ok(existing) = path.symlink_metadata() else { return Ok(Place::Free) };
            let can_overwrite = !existing.is_dir();
            let info = (&existing).into();
            // Whether it is one, not only by its name.
            let can_add =
                add && can_overwrite && is_zip_name(path) && self.files.peek(path).is_ok();
            let path_now = path.clone();
            let question = Question::ArchiveExists { path: path_now, info, can_overwrite, can_add };
            match self.ask(question)? {
                Answer::Overwrite { .. } if can_overwrite => return Ok(Place::Replace),
                Answer::Add if can_add => return Ok(Place::Add),
                Answer::Rename(name) => path.set_file_name(name),
                _ => {}
            }
        }
    }

    fn refusal(&self, sources: &[PathBuf], path: &Path) -> Option<&'static str> {
        sources.iter().find_map(|src| {
            // Something in an archive is read from that archive.
            let inside = self.files.is_inside(src);
            let file = self.files.archive_of(src).filter(|_| inside).map(|(archive, _)| archive);
            if self.files.same_file(file.as_deref().unwrap_or(src), path) {
                return Some("The new ZIP file would replace something that goes into it.");
            }
            self.folder_refusal(src, path)
        })
    }

    /// Why an archive can't take a source from the disk.
    fn folder_refusal(&self, src: &Path, archive: &Path) -> Option<&'static str> {
        if self.files.same_file(src, archive) {
            return Some("A ZIP file can't go into itself.");
        }
        let folder = self.files.metadata(src, false).is_ok_and(|m| m.is_dir());
        (folder && self.files.contains(src, archive).unwrap_or(false))
            .then_some("The ZIP file can't be inside a folder that goes into it.")
    }

    /// Adds an item with the given path in the archive. What is completely there goes to `packed`,
    /// a folder after everything in it.
    fn pack_item(
        &mut self,
        change: &mut Change,
        src: &Path,
        mut place: PathBuf,
        packed: &mut Vec<Packed>,
    ) -> Step {
        self.enter(src)?;
        // The unfinished archive itself, in a folder that has another path as well.
        if change.is_temporary(src) {
            return Ok(false);
        }
        let Some(mut meta) = self.attempt(src, |w| w.files.metadata(src, false))? else {
            return Ok(false);
        };
        if place.starts_with(apple_double::FOLDER) && !meta.is_dir() && change.has_added(&place) {
            // These attributes came with their file already. On a disk they may be others.
            if !self.files.is_inside(src) {
                return Ok(self.skip(&meta));
            }
            self.item_done(&meta);
            packed.push((src.to_path_buf(), meta));
            return Ok(true);
        }
        let Some(merge) = self.find_room(change, src, &meta, &mut place)? else {
            return Ok(false);
        };
        let Some(entry) = self.attempt(src, |_| entry_name(&place))? else {
            return Ok(false);
        };
        let mut complete = true;
        match meta.kind {
            FileKind::Dir => {
                self.start_writing(change)?;
                let children = self.attempt(src, |w| {
                    let children = w.files.children(src)?;
                    if !merge {
                        change.packer()?.add_dir(&entry, &meta)?;
                        change.added(&place, &meta);
                    }
                    Ok(children)
                })?;
                let Some(children) = children else { return Ok(false) };
                if !merge {
                    complete &= self.pack_attributes(change, src, &place, &meta)?;
                }
                for child in children {
                    let place = place.join(child.file_name().unwrap_or_default());
                    complete &= self.pack_item(change, &child, place, packed)?;
                }
            }
            FileKind::Link => {
                self.protect(change)?;
                let added = self.attempt(src, |w| {
                    change.packer()?.add_link(&entry, &w.files.link_target(src)?, &meta)
                })?;
                complete = added.is_some();
            }
            FileKind::File => {
                self.protect(change)?;
                match self.pack_file(change, src, &entry)? {
                    Some(now) => meta = now,
                    None => complete = false,
                }
            }
            FileKind::Special => {
                let message = "Pipes, sockets and devices can't be packed.".to_string();
                while self.failed(src, message.clone())? {}
                complete = false;
            }
        }
        if complete && !meta.is_dir() {
            change.added(&place, &meta);
            if meta.kind == FileKind::File {
                complete = self.pack_attributes(change, src, &place, &meta)?;
            }
        }
        self.item_done(&meta);
        if complete {
            packed.push((src.to_path_buf(), meta));
        }
        Ok(complete)
    }

    /// Adds the extended attributes of an item that is in the archive now, if it has any.
    fn pack_attributes(
        &mut self,
        change: &mut Change,
        src: &Path,
        item: &Path,
        meta: &Meta,
    ) -> Step {
        let Some(place) = apple_double::place(item).filter(|p| !change.has_added(p)) else {
            return Ok(true);
        };
        let Some(attributes) = self.attempt(src, |w| w.files.attributes(src))? else {
            return Ok(false);
        };
        if attributes.is_empty() {
            return Ok(true);
        }
        // They can tell as much as the content.
        self.protect(change)?;
        let data = apple_double::write(&attributes);
        let (size, mode) = (data.len() as u64, Some(0o644));
        let meta = Meta { kind: FileKind::File, size, mode, ..*meta };
        let added = self.attempt(src, |w| {
            let name = entry_name(&place)?;
            change.packer()?.add_file(&name, &meta, &mut &data[..], &mut |_| {
                !w.shared.cancel.load(Ordering::Relaxed)
            })
        })?;
        if added.is_some() {
            change.added(&place, &meta);
        }
        Ok(added.is_some())
    }

    /// Moves an item to another place in the same archive.
    fn move_within(&mut self, change: &mut Change, src: &Path, mut place: PathBuf) -> Step {
        self.enter(src)?;
        let Some((meta, from)) = self.attempt(src, |w| {
            let from = change.holds(src).ok_or(io::ErrorKind::NotFound)?;
            Ok((w.files.metadata(src, false)?, from))
        })?
        else {
            return Ok(false);
        };
        let Some(merge) = self.find_room(change, src, &meta, &mut place)? else {
            return Ok(false);
        };
        if !merge {
            let named = self.attempt(src, |_| entry_name(&place))?.is_some();
            if named {
                // The one it replaces, if any.
                change.remove(&place);
                change.rename(&from, &place);
            }
            return Ok(named);
        }
        let Some(children) = self.attempt(src, |w| w.files.children(src))? else {
            return Ok(false);
        };
        let mut complete = true;
        for child in children {
            let place = place.join(child.file_name().unwrap_or_default());
            complete &= self.move_within(change, &child, place)?;
        }
        if complete {
            change.remove(&from);
        }
        Ok(complete)
    }

    /// Makes sure that an item can get its place in the archive, which the user may change.
    /// Returns whether it is a folder that goes into an existing one, or `None` to skip the item.
    fn find_room(
        &mut self,
        change: &Change,
        src: &Path,
        meta: &Meta,
        place: &mut PathBuf,
    ) -> Result<Option<bool>, Cancelled> {
        let from = change.holds(src);
        loop {
            let problem = match &from {
                Some(from) if from == place => {
                    Some("The source and the destination are the same file.")
                }
                Some(from) if meta.is_dir() && place.starts_with(from) => {
                    Some("A folder can't be copied or moved into itself.")
                }
                _ => None,
            };
            if let Some(message) = problem {
                while self.failed(src, message.into())? {}
                return Ok(None);
            }
            let Some((existing, replaceable)) = change.lookup(place) else {
                return Ok(Some(false));
            };
            if meta.is_dir() && existing.is_dir {
                return Ok(Some(true));
            }
            let can_overwrite = replaceable && !meta.is_dir() && !existing.is_dir;
            let mut shown = change.path.join(&*place);
            match self.conflict(src, meta, &mut shown, existing, can_overwrite)? {
                Conflict::Replace => return Ok(Some(false)),
                Conflict::Skip => {
                    self.skip(meta);
                    return Ok(None);
                }
                Conflict::LookAgain => {
                    place.set_file_name(shown.file_name().unwrap_or_default());
                }
            }
        }
    }

    /// Returns the metadata from just before the file was read.
    fn pack_file(
        &mut self,
        change: &mut Change,
        src: &Path,
        entry: &str,
    ) -> Result<Option<Meta>, Cancelled> {
        let before = lock_progress(&self.shared).bytes_done;
        self.attempt(src, |w| {
            // Again for every attempt, because the file may have grown.
            let meta = w.files.metadata(src, false)?;
            if meta.kind != FileKind::File {
                return Err(io::Error::other("This isn't the same file any more."));
            }
            let packer = change.packer()?;
            let result = w.files.read(src, &mut |from| {
                packer.add_file(entry, &meta, from, &mut |copied| {
                    lock_progress(&w.shared).bytes_done = before + copied;
                    !w.shared.cancel.load(Ordering::Relaxed)
                })
            });
            w.update(|p| p.bytes_done = before);
            result.map(|()| meta)
        })
    }

    /// Deletes what was moved into an archive, except what changed since.
    fn delete_packed(&mut self, packed: Vec<Packed>) -> Result<(), Cancelled> {
        // Folders that something stayed in, which is no problem of their own.
        let mut kept = HashSet::new();
        for (path, before) in packed {
            self.enter(&path)?;
            let deleted = if before.is_dir() {
                !kept.contains(&path)
                    && self.attempt(&path, |w| w.remove_source(&path, true))?.is_some()
            } else {
                self.delete_unchanged(&path, &before)?
            };
            if !deleted && let Some(parent) = path.parent() {
                kept.insert(parent.to_path_buf());
            }
        }
        Ok(())
    }

    fn delete_unchanged(&mut self, path: &Path, before: &Meta) -> Step {
        let deleted = self.attempt(path, |w| {
            let now = w.files.metadata(path, false)?;
            if (now.kind, now.size, now.modified) != (before.kind, before.size, before.modified) {
                let text = "This file changed after it was packed, so it wasn't deleted.";
                return Err(io::Error::other(text));
            }
            w.remove_source(path, false)
        })?;
        Ok(deleted.is_some())
    }
}
