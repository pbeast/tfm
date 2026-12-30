//! Copying and moving into a new ZIP file.

use super::{
    Answer, Cancelled, Choices, Question, Step, Worker, contains, lock_progress, remove_file,
    temporary_name,
};
use crate::files::{FileKind, Meta};
use crate::pack::{OnError, Packer, Protection, entry_name};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

/// Something that is completely in the archive, as it was when it was packed.
type Packed = (PathBuf, Meta);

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
        let mut replace = self.settle(sources, &mut path)?;
        self.count(sources)?;
        let tmp = temporary_name(&path);
        let file = self.insist(&path, |_| {
            OpenOptions::new().read(true).write(true).create_new(true).open(&tmp)
        })?;
        let packer = Packer::new(file, protection, self.on_write_error(&path));
        let packed = self.write_archive(sources, &path, &tmp, packer).and_then(|packed| {
            if !packed.is_empty() {
                self.publish_archive(sources, &mut path, &tmp, &mut replace)?;
            }
            Ok(packed)
        });
        // After a successful rename there is nothing left at the temporary name.
        if !matches!(&packed, Ok(packed) if !packed.is_empty()) {
            self.platform.discard(&tmp);
        }
        let packed = packed?;
        self.nothing_packed = packed.is_empty();
        if moving { self.delete_packed(packed) } else { Ok(()) }
    }

    /// Runs a step that the archive can't do without, until it succeeds. "Skip all" doesn't apply.
    fn insist<T>(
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
                    match self.ask(Question::Error { path, message, choices })? {
                        Answer::Retry => {}
                        _ => return Err(Cancelled),
                    }
                }
            }
        }
    }

    /// Says why the archive can't be created.
    fn stop(&self, path: &Path, message: String) -> Cancelled {
        let _ =
            self.ask(Question::Error { path: path.to_path_buf(), message, choices: Choices::Stop });
        Cancelled
    }

    /// Asks about writes that fail, for example because the disk is full.
    fn on_write_error(&self, path: &Path) -> OnError {
        let (talk, platform, path) = (self.talk.clone(), self.platform.clone(), path.to_path_buf());
        Box::new(move |e| {
            let message = platform.explain_error(&path, e);
            let choices = Choices::Retry;
            let answer = talk.ask(Question::Error { path: path.clone(), message, choices });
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
            *replace = self.settle(sources, path)?;
        }
    }

    /// Finds out whether the archive can get this path, which the user may change. Returns whether
    /// it replaces a file.
    fn settle(&mut self, sources: &[PathBuf], path: &mut PathBuf) -> Result<bool, Cancelled> {
        loop {
            if let Some(message) = self.refusal(sources, path) {
                return Err(self.stop(path, message.into()));
            }
            let Ok(existing) = path.symlink_metadata() else { return Ok(false) };
            let can_overwrite = !existing.is_dir();
            let info = (&existing).into();
            match self.ask(Question::ArchiveExists { path: path.clone(), info, can_overwrite })? {
                Answer::Overwrite { .. } if can_overwrite => return Ok(true),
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
            if self.platform.same_file(file.as_deref().unwrap_or(src), path) {
                return Some("The new ZIP file would replace something that goes into it.");
            }
            let folder = src.symlink_metadata().is_ok_and(|m| m.is_dir());
            (folder && contains(src, path))
                .then_some("The new ZIP file can't be inside a folder that goes into it.")
        })
    }

    /// Writes the complete archive, and returns what is in it.
    fn write_archive(
        &mut self,
        sources: &[PathBuf],
        path: &Path,
        tmp: &Path,
        mut packer: Packer,
    ) -> Result<Vec<Packed>, Cancelled> {
        let mut packed = Vec::new();
        for src in sources {
            let name = Path::new(src.file_name().unwrap_or_default());
            self.pack_item(&mut packer, tmp, src, name, &mut packed)?;
        }
        self.enter(path)?;
        let origin = sources.first().and_then(|s| self.files.archive_of(s));
        let finished = packer.finish().and_then(|()| match origin {
            Some((archive, inner)) if !inner.as_os_str().is_empty() => {
                self.platform.mark_origin(&archive, tmp)
            }
            _ => Ok(()),
        });
        match finished {
            Ok(()) => Ok(packed),
            Err(e) => Err(self.stop(path, self.platform.explain_error(path, &e))),
        }
    }

    /// Adds an item under the given name. What is completely in the archive goes to `packed`, a
    /// folder after everything in it.
    fn pack_item(
        &mut self,
        packer: &mut Packer,
        tmp: &Path,
        src: &Path,
        name: &Path,
        packed: &mut Vec<Packed>,
    ) -> Step {
        self.enter(src)?;
        // The unfinished archive itself, in a folder that has another path as well. Its name is
        // unique.
        if src.file_name() == tmp.file_name() {
            return Ok(false);
        }
        let Some((mut meta, entry)) =
            self.attempt(src, |w| Ok((w.files.metadata(src, false)?, entry_name(name)?)))?
        else {
            return Ok(false);
        };
        let mut complete = true;
        match meta.kind {
            FileKind::Dir => {
                let children = self.attempt(src, |w| {
                    let children = w.files.children(src)?;
                    packer.add_dir(&entry, &meta)?;
                    Ok(children)
                })?;
                let Some(children) = children else { return Ok(false) };
                for child in children {
                    let name = name.join(child.file_name().unwrap_or_default());
                    complete &= self.pack_item(packer, tmp, &child, &name, packed)?;
                }
            }
            FileKind::Link => {
                let added = self
                    .attempt(src, |w| packer.add_link(&entry, &w.files.link_target(src)?, &meta))?;
                complete = added.is_some();
            }
            FileKind::File => match self.pack_file(packer, src, &entry)? {
                Some(now) => meta = now,
                None => complete = false,
            },
            FileKind::Special => {
                let message = "Pipes, sockets and devices can't be packed.".to_string();
                while self.failed(src, message.clone())? {}
                complete = false;
            }
        }
        self.item_done(&meta);
        if complete {
            packed.push((src.to_path_buf(), meta));
        }
        Ok(complete)
    }

    /// Returns the metadata from just before the file was read.
    fn pack_file(
        &mut self,
        packer: &mut Packer,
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
                !kept.contains(&path) && self.attempt(&path, |_| fs::remove_dir(&path))?.is_some()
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
            remove_file(path)
        })?;
        Ok(deleted.is_some())
    }
}
