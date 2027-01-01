//! Copy, move, Trash and delete on a worker thread.
//!
//! The worker publishes a [`Progress`] snapshot and sends a [`Question`] when it needs a decision;
//! it then waits for the [`Answer`].

mod change;
mod packing;

use crate::files::{FileKind, Files, Meta, NAME_EXISTS};
use crate::pack::Protection;
use crate::panel::Kind;
use crate::platform::{Platform, TRASH};
use crate::sftp::{address, disconnected_server, set_aside};
use std::ffi::OsString;
use std::fmt;
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Copy,
    Move,
    Trash,
    Delete,
    /// Creates the sources as folders.
    MakeDir,
    /// Creates symbolic links to the sources, with their full paths or with relative ones.
    Link {
        relative: bool,
    },
}

#[derive(Debug, Clone)]
pub enum Destination {
    /// Put the sources into this folder, creating it if needed.
    Into(PathBuf),
    /// Give the single source exactly this path.
    Exact(PathBuf),
    /// Whichever of the two fits, for a place that takes time to look at.
    Typed(PathBuf),
    /// Put the sources into a new ZIP file with exactly this path.
    Zip { path: PathBuf, protection: Option<Protection> },
}

impl Destination {
    /// Where a source goes, or the ZIP file that it goes into.
    pub fn place_of(&self, source: &Path) -> PathBuf {
        match self {
            Destination::Into(dir) => dir.join(source.file_name().unwrap_or_default()),
            Destination::Exact(path) | Destination::Typed(path) | Destination::Zip { path, .. } => {
                path.clone()
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub kind: OpKind,
    pub sources: Vec<PathBuf>,
    /// Required for copying, moving and links, ignored otherwise.
    pub destination: Option<Destination>,
}

#[derive(Debug, Clone, Default)]
pub struct Progress {
    /// Still counting what there is to do.
    pub counting: bool,
    pub items_done: u64,
    pub items_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: PathBuf,
}

#[derive(Debug, Clone, Copy)]
pub struct FileInfo {
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl From<&Meta> for FileInfo {
    fn from(m: &Meta) -> Self {
        FileInfo { is_dir: m.is_dir(), size: m.size, modified: m.modified }
    }
}

impl From<&Metadata> for FileInfo {
    fn from(m: &Metadata) -> Self {
        FileInfo { is_dir: m.is_dir(), size: m.len(), modified: m.modified().ok() }
    }
}

#[derive(Debug, Clone)]
pub enum Question {
    /// The destination exists. `Overwrite` is only accepted when `can_overwrite` is set.
    Conflict {
        source: PathBuf,
        source_info: FileInfo,
        destination: PathBuf,
        destination_info: FileInfo,
        can_overwrite: bool,
    },
    /// The new ZIP file exists. The answer is `Overwrite` or `Add`, if possible, `Rename` or
    /// `Cancel`.
    ArchiveExists { path: PathBuf, info: FileInfo, can_overwrite: bool, can_add: bool },
    /// New files need the password of this archive. The answer is `Password` or `Cancel`.
    Password {
        path: PathBuf,
        /// Whether the last one didn't fit.
        wrong: bool,
    },
    Error {
        path: PathBuf,
        message: String,
        choices: Choices,
        /// The server to connect to before trying again, if that is the reason.
        disconnected: Option<String>,
    },
}

/// What can be answered to an error, besides `Cancel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choices {
    RetryOrSkip,
    /// The operation makes no sense without this step.
    Retry,
    /// The operation can't go on.
    Stop,
}

/// A password, which `Debug` doesn't show.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("…")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// Conflicts only.
    Overwrite {
        all: bool,
    },
    /// Conflicts only: use this name instead.
    Rename(OsString),
    /// Existing ZIP files only: put the files into it.
    Add,
    Password(Secret),
    /// Errors only.
    Retry,
    Skip {
        all: bool,
    },
    Cancel,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub cancelled: bool,
    pub skipped: u64,
    /// No ZIP file was created, because everything for it was skipped.
    pub nothing_packed: bool,
}

struct Shared {
    cancel: AtomicBool,
    progress: Mutex<Progress>,
}

fn lock_progress(shared: &Shared) -> MutexGuard<'_, Progress> {
    shared.progress.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A running operation. Dropping it cancels the operation and waits for its cleanup.
pub struct Job {
    pub kind: OpKind,
    pub sources: Vec<PathBuf>,
    shared: Arc<Shared>,
    questions: Receiver<Question>,
    answers: Option<Sender<Answer>>,
    thread: Option<JoinHandle<Summary>>,
}

pub enum Event {
    Question(Question),
    Finished(Summary),
}

impl Job {
    pub fn start(files: impl Into<Files>, request: Request) -> Job {
        let files = files.into();
        let shared = Arc::new(Shared {
            cancel: AtomicBool::new(false),
            progress: Mutex::new(Progress { counting: true, ..Progress::default() }),
        });
        let (question_tx, questions) = mpsc::channel();
        let (answers, answer_rx) = mpsc::channel();
        let (kind, sources) = (request.kind, request.sources.clone());
        let mut worker = Worker {
            platform: files.platform().clone(),
            files,
            root: PathBuf::new(),
            shared: shared.clone(),
            talk: Talk {
                shared: shared.clone(),
                questions: question_tx,
                answers: Arc::new(Mutex::new(answer_rx)),
            },
            overwrite_all: false,
            skip_conflicts: false,
            skip_errors: false,
            skip_disconnected: false,
            note: None,
            left: Vec::new(),
            skipped: 0,
            nothing_packed: false,
            taken: Vec::new(),
        };
        let thread = thread::spawn(move || {
            let cancelled = worker.run(request).is_err();
            let Worker { skipped, nothing_packed, .. } = worker;
            Summary { cancelled, skipped, nothing_packed }
        });
        Job { kind, sources, shared, questions, answers: Some(answers), thread: Some(thread) }
    }

    pub fn progress(&self) -> Progress {
        lock_progress(&self.shared).clone()
    }

    pub fn cancel(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
        // Closing the channel wakes a worker that is waiting for an answer.
        self.answers = None;
    }

    pub fn answer(&self, answer: Answer) {
        if let Some(tx) = &self.answers {
            let _ = tx.send(answer);
        }
    }

    /// Returns the next question, or the result once the worker is done. Doesn't block.
    pub fn poll(&mut self) -> Option<Event> {
        match self.questions.try_recv() {
            Ok(q) => Some(Event::Question(q)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                let summary = self.thread.take()?.join();
                // A panicking worker didn't finish its work.
                Some(Event::Finished(
                    summary.unwrap_or(Summary { cancelled: true, ..Summary::default() }),
                ))
            }
        }
    }
}

impl Job {
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Cancelled;

/// `Ok(true)`: completely done. `Ok(false)`: something in it was skipped.
type Step = Result<bool, Cancelled>;

enum Conflict {
    Replace,
    Skip,
    /// The destination has another name now, or the answer didn't fit.
    LookAgain,
}

struct Worker {
    platform: Arc<dyn Platform>,
    files: Files,
    /// The folder of the source being copied; links inside an archive mustn't lead out of it.
    root: PathBuf,
    shared: Arc<Shared>,
    talk: Talk,
    overwrite_all: bool,
    skip_conflicts: bool,
    skip_errors: bool,
    /// Asked about separately, because it is a problem of everything that follows.
    skip_disconnected: bool,
    /// What else to say about the next error.
    note: Option<String>,
    /// Unfinished copies that couldn't be removed.
    left: Vec<PathBuf>,
    skipped: u64,
    nothing_packed: bool,
    /// What was moved out of archives, and still has to be removed there.
    taken: Vec<PathBuf>,
}

/// Asks the user, and waits for the answer.
#[derive(Clone)]
struct Talk {
    shared: Arc<Shared>,
    questions: Sender<Question>,
    answers: Arc<Mutex<Receiver<Answer>>>,
}

impl Talk {
    fn check(&self) -> Result<(), Cancelled> {
        if self.shared.cancel.load(Ordering::Relaxed) { Err(Cancelled) } else { Ok(()) }
    }

    fn ask(&self, question: Question) -> Result<Answer, Cancelled> {
        self.check()?;
        self.questions.send(question).map_err(|_| Cancelled)?;
        let answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        match answers.recv() {
            Ok(Answer::Cancel) | Err(_) => Err(Cancelled),
            Ok(answer) => Ok(answer),
        }
    }
}

impl Worker {
    fn run(&mut self, request: Request) -> Result<(), Cancelled> {
        let Request { kind, mut sources, mut destination } = request;
        if let Some(Destination::Typed(path)) = destination {
            let looked = self.attempt(&path, |w| match w.files.metadata(&path, true) {
                // "photos" to "Photos" can find the folder itself, but means its new name.
                Ok(_) if matches!(&sources[..], [one] if w.files.is_other_case(one, &path)) => {
                    Ok(false)
                }
                Ok(meta) => Ok(meta.is_dir()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e),
            })?;
            let Some(folder) = looked else { return Ok(()) };
            let folder = folder || sources.len() > 1;
            destination =
                Some(if folder { Destination::Into(path) } else { Destination::Exact(path) });
        }
        let leaving = match kind {
            OpKind::Move => self.open_sources(&sources, destination.as_ref())?,
            _ => Vec::new(),
        };
        match (kind, destination) {
            (OpKind::Trash, _) => {
                self.update(|p| {
                    p.counting = false;
                    p.items_total = sources.len() as u64;
                });
                for path in &sources {
                    self.enter(path)?;
                    self.attempt(path, |w| {
                        if address::is_remote(path) {
                            return Err(io::Error::other(format!("A server has no {TRASH}.")));
                        }
                        if w.files.is_inside(path) {
                            return Err(io::Error::other(format!("A ZIP file has no {TRASH}.")));
                        }
                        w.platform.trash(path)
                    })?;
                    self.update(|p| p.items_done += 1);
                }
            }
            (OpKind::Delete, _) => {
                let (inside, outside): (Vec<_>, Vec<_>) =
                    sources.into_iter().partition(|p| self.files.is_inside(p));
                self.count(&outside)?;
                for path in &outside {
                    self.delete(path)?;
                }
                self.delete_inside(&inside)?;
            }
            (OpKind::MakeDir, _) => {
                let (inside, outside): (Vec<_>, Vec<_>) =
                    sources.into_iter().partition(|p| self.files.is_inside(p));
                for path in &outside {
                    self.attempt(path, |w| {
                        // On the disk, the user has been told already.
                        if address::is_remote(path) && w.files.metadata(path, false).is_ok() {
                            return Err(io::Error::other(NAME_EXISTS));
                        }
                        w.files.create_dirs(path)
                    })?;
                }
                self.make_dirs_inside(&inside)?;
            }
            (OpKind::Link { relative }, Some(destination)) => {
                self.link(&sources, &destination, relative)?;
            }
            (OpKind::Copy | OpKind::Move | OpKind::Link { .. }, None) => {}
            (OpKind::Copy | OpKind::Move, Some(Destination::Zip { path, .. }))
                if address::is_remote(&path) =>
            {
                let text = "A ZIP file can't be created on a server. Create it on this computer \
                    and copy it.";
                return Err(self.stop(&path, text.into()));
            }
            (OpKind::Copy | OpKind::Move, Some(Destination::Zip { path, protection })) => {
                self.pack(&sources, path, protection, kind == OpKind::Move)?;
            }
            (OpKind::Copy | OpKind::Move, Some(destination))
                if self.archive_for(&destination).is_some() =>
            {
                self.pack_into(&sources, &destination, None, kind == OpKind::Move)?;
            }
            (OpKind::Copy | OpKind::Move, Some(destination)) => {
                let folder = match &destination {
                    Destination::Into(dir) => Some(dir.as_path()),
                    Destination::Exact(path)
                    | Destination::Typed(path)
                    | Destination::Zip { path, .. } => path.parent(),
                };
                if let Some(dir) = folder
                    && self.attempt(dir, |w| w.files.create_dirs(dir))?.is_none()
                {
                    return Ok(());
                }
                let target = |src: &Path| destination.place_of(src);
                let moving = kind == OpKind::Move;
                if moving {
                    // Most moves are a plain rename; only count what is left.
                    let mut rest = Vec::new();
                    for src in sources {
                        self.enter(&src)?;
                        if self.files.is_inside(&src) {
                            rest.push(src);
                            continue;
                        }
                        let Err(e) = self.files.rename(&src, &target(&src), false) else {
                            continue;
                        };
                        if let Some(name) = set_aside(&e) {
                            self.note_aside(name);
                            if !self.failed_with(&src, &e)? {
                                continue;
                            }
                        }
                        rest.push(src);
                    }
                    sources = rest;
                }
                self.count(&sources)?;
                for src in &sources {
                    self.root = src.parent().unwrap_or(src).to_path_buf();
                    self.transfer(src, target(src), moving)?;
                }
            }
        }
        self.remove_taken(leaving)
    }

    fn link(
        &mut self,
        sources: &[PathBuf],
        destination: &Destination,
        relative: bool,
    ) -> Result<(), Cancelled> {
        self.update(|p| {
            p.counting = false;
            p.items_total = sources.len() as u64;
        });
        for target in sources {
            let link = destination.place_of(target);
            self.enter(&link)?;
            self.attempt(&link, |w| {
                // Before creating a folder for it.
                if let Some(problem) = w.files.link_problem(target, &link) {
                    return Err(io::Error::other(problem));
                }
                if let Some(folder) = link.parent() {
                    w.files.create_dirs(folder)?;
                }
                w.files.create_link(target, &link, relative)
            })?;
            self.update(|p| p.items_done += 1);
        }
        Ok(())
    }

    // --- Talking to the UI ---

    fn update(&self, f: impl FnOnce(&mut Progress)) {
        f(&mut lock_progress(&self.shared));
    }

    fn check(&self) -> Result<(), Cancelled> {
        self.talk.check()
    }

    fn enter(&self, path: &Path) -> Result<(), Cancelled> {
        self.check()?;
        self.update(|p| p.current = path.to_path_buf());
        Ok(())
    }

    fn ask(&self, question: Question) -> Result<Answer, Cancelled> {
        self.talk.ask(question)
    }

    /// Reports an error. Returns true to retry, false to skip.
    fn failed(&mut self, path: &Path, message: String) -> Step {
        self.failed_without(path, message, None)
    }

    fn failed_with(&mut self, path: &Path, e: &io::Error) -> Step {
        let mut message = self.platform.explain_error(path, e);
        if let Some(note) = self.note.take() {
            message = format!("{message}\n{note}");
        }
        self.failed_without(path, message, disconnected_server(e).map(String::from))
    }

    fn failed_without(
        &mut self,
        path: &Path,
        message: String,
        disconnected: Option<String>,
    ) -> Step {
        self.check()?;
        let lost = disconnected.is_some();
        if !(if lost { self.skip_disconnected } else { self.skip_errors }) {
            let (path, choices) = (path.to_path_buf(), Choices::RetryOrSkip);
            match self.ask(Question::Error { path, message, choices, disconnected })? {
                Answer::Retry => return Ok(true),
                Answer::Skip { all } if lost => self.skip_disconnected = all,
                Answer::Skip { all } => self.skip_errors = all,
                _ => {}
            }
        }
        self.skipped += 1;
        Ok(false)
    }

    /// Runs `f` until it succeeds or the user skips it (`None`).
    fn attempt<T>(
        &mut self,
        path: &Path,
        mut f: impl FnMut(&mut Self) -> io::Result<T>,
    ) -> Result<Option<T>, Cancelled> {
        loop {
            match f(self) {
                Ok(value) => return Ok(Some(value)),
                Err(e) => {
                    if !self.failed_with(path, &e)? {
                        return Ok(None);
                    }
                }
            }
        }
    }

    // --- Counting ---

    fn count(&self, sources: &[PathBuf]) -> Result<(), Cancelled> {
        let mut stack = sources.to_vec();
        self.update(|p| p.counting = true);
        while let Some(path) = stack.pop() {
            self.check()?;
            // Errors are reported when the item is processed.
            let Ok(meta) = self.files.metadata(&path, false) else { continue };
            self.update(|p| {
                p.items_total += 1;
                if !meta.is_dir() {
                    p.bytes_total += meta.size;
                }
            });
            if !meta.is_dir() {
                continue;
            }
            if address::is_remote(&path) {
                self.count_remote(path)?;
            } else if let Ok(children) = self.files.children(&path) {
                stack.extend(children);
            }
        }
        self.update(|p| p.counting = false);
        Ok(())
    }

    /// Counts what is in a folder on a server. Its list says everything, so that not every file
    /// takes a request of its own.
    fn count_remote(&self, folder: PathBuf) -> Result<(), Cancelled> {
        let mut stack = vec![folder];
        while let Some(folder) = stack.pop() {
            self.check()?;
            let Ok(listing) = self.files.list(&folder) else { continue };
            self.update(|p| {
                p.items_total += listing.entries.len() as u64;
                p.bytes_total += listing.entries.iter().map(|e| e.size).sum::<u64>();
            });
            let folders = listing.entries.iter().filter(|e| e.kind == Kind::Dir);
            stack.extend(folders.map(|e| folder.join(&e.name)));
        }
        Ok(())
    }

    fn item_done(&self, meta: &Meta) {
        self.update(|p| {
            p.items_done += 1;
            if !meta.is_dir() {
                p.bytes_done += meta.size;
            }
        });
    }

    // --- Deleting ---

    fn delete(&mut self, path: &Path) -> Step {
        self.enter(path)?;
        let Some(meta) = self.attempt(path, |w| w.files.metadata(path, false))? else {
            return Ok(false);
        };
        let done = if meta.is_dir() {
            let Some(children) = self.attempt(path, |w| w.files.children(path))? else {
                return Ok(false);
            };
            let mut complete = true;
            for child in children {
                complete &= self.delete(&child)?;
            }
            // A folder with skipped items stays; that isn't another error.
            complete && self.attempt(path, |w| w.files.remove_dir(path))?.is_some()
        } else {
            self.attempt(path, |w| w.files.remove_file(path))?.is_some()
        };
        self.item_done(&meta);
        Ok(done)
    }

    // --- Copying and moving ---

    /// Removes something that was moved. What is in an archive goes at the end, all at once.
    fn remove_source(&mut self, path: &Path, is_dir: bool) -> io::Result<()> {
        if self.files.is_inside(path) {
            self.taken.push(path.to_path_buf());
            return Ok(());
        }
        if is_dir { self.files.remove_dir(path) } else { self.files.remove_file(path) }
    }

    fn transfer(&mut self, src: &Path, mut dst: PathBuf, moving: bool) -> Step {
        self.enter(src)?;
        let Some(meta) = self.attempt(src, |w| w.files.metadata(src, false))? else {
            return Ok(false);
        };
        let inside = match meta.is_dir() {
            true => self.attempt(src, |w| w.files.contains(src, &dst))?,
            false => Some(false),
        };
        let Some(inside) = inside else { return Ok(false) };
        if inside {
            let message = "A folder can't be copied or moved into itself.".to_string();
            while self.failed(src, message.clone())? {}
            return Ok(false);
        }
        let mut replace = false;
        let mut aside = None;
        loop {
            // First, because Windows would find another file or folder under such a name.
            if let Err(e) = self.files.check_name(&dst) {
                while self.failed(src, e.to_string())? {}
                return Ok(false);
            }
            if !replace && let Ok(existing) = self.files.metadata(&dst, false) {
                if self.files.same_file(src, &dst) {
                    // Changing only the case of a name finds the source itself on macOS and Windows.
                    let renamed = src != dst && self.files.same_place(src, &dst);
                    if moving && renamed && differs_in_case_only(src, &dst) {
                        let renamed = self.attempt(src, |w| w.files.rename(src, &dst, true))?;
                        self.item_done(&meta);
                        return Ok(renamed.is_some());
                    }
                    let message = "The source and the destination are the same file.".to_string();
                    while self.failed(src, message.clone())? {}
                    return Ok(false);
                }
                if meta.is_dir() && existing.is_dir() {
                    return self.transfer_dir(src, &dst, &meta, moving, true);
                }
                let can_overwrite =
                    !meta.is_dir() && !existing.is_dir() && !self.reads_from(src, &dst);
                match self.conflict(src, &meta, &mut dst, (&existing).into(), can_overwrite)? {
                    Conflict::Replace => replace = true,
                    Conflict::Skip => return Ok(self.skip(&meta)),
                    Conflict::LookAgain => continue,
                }
            }

            if moving && !self.files.is_inside(src) {
                let renamed = self
                    .put_back(&mut aside, &dst)
                    .and_then(|()| self.files.rename(src, &dst, replace));
                self.after_replacing(&mut aside, &dst, renamed.as_ref().err());
                match renamed {
                    Ok(()) => {
                        self.item_done(&meta);
                        return Ok(true);
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists && !replace => continue,
                    Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {}
                    Err(e) => {
                        if self.failed_with(src, &e)? {
                            continue;
                        }
                        return Ok(false);
                    }
                }
            }
            if meta.is_dir() {
                return self.transfer_dir(src, &dst, &meta, moving, false);
            }
            // None: the destination appeared in the meantime, so ask about it.
            if let Some(done) = self.transfer_file(src, &dst, &meta, moving, replace)? {
                return Ok(done);
            }
        }
    }

    /// Gives a file that was to be replaced its name again, after replacing it failed halfway.
    fn put_back(&mut self, aside: &mut Option<PathBuf>, dst: &Path) -> io::Result<()> {
        let Some(old) = aside.as_deref() else { return Ok(()) };
        match self.files.rename(old, dst, false) {
            // Then it still has its name, or the new file is there already.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                self.note_aside(old);
                return Err(e);
            }
            _ => {}
        }
        *aside = None;
        Ok(())
    }

    /// Remembers where the old file is if replacing it has failed, or else removes it.
    fn after_replacing(
        &mut self,
        aside: &mut Option<PathBuf>,
        dst: &Path,
        error: Option<&io::Error>,
    ) {
        let Some(e) = error else {
            self.left.extend(aside.take().filter(|old| self.files.discard(old).is_err()));
            return;
        };
        if let Some(name) = set_aside(e) {
            *aside = Some(dst.with_file_name(name));
        }
        if let Some(old) = aside {
            self.note_aside(old);
        }
    }

    fn note_aside(&mut self, old: &Path) {
        let name = old.file_name().unwrap_or_default().to_string_lossy();
        self.note = Some(format!("The old file may now have the name {name}"));
    }

    /// Whether something in an archive would replace that archive itself.
    fn reads_from(&self, src: &Path, dst: &Path) -> bool {
        self.files.is_inside(src)
            && self.files.archive_of(src).is_some_and(|(archive, _)| {
                self.files.same_file(&archive, dst)
                    || archive.canonicalize().is_ok_and(|a| self.files.same_file(&a, dst))
            })
    }

    /// Decides what to do about a destination that exists. The user may change its name.
    fn conflict(
        &mut self,
        src: &Path,
        meta: &Meta,
        dst: &mut PathBuf,
        existing: FileInfo,
        can_overwrite: bool,
    ) -> Result<Conflict, Cancelled> {
        if can_overwrite && self.overwrite_all {
            return Ok(Conflict::Replace);
        }
        if self.skip_conflicts {
            return Ok(Conflict::Skip);
        }
        let answer = self.ask(Question::Conflict {
            source: src.to_path_buf(),
            source_info: meta.into(),
            destination: dst.clone(),
            destination_info: existing,
            can_overwrite,
        })?;
        Ok(match answer {
            Answer::Overwrite { all } if can_overwrite => {
                self.overwrite_all |= all;
                Conflict::Replace
            }
            Answer::Rename(name) => {
                dst.set_file_name(name);
                Conflict::LookAgain
            }
            Answer::Skip { all } => {
                self.skip_conflicts |= all;
                Conflict::Skip
            }
            _ => Conflict::LookAgain,
        })
    }

    fn skip(&mut self, meta: &Meta) -> bool {
        self.skipped += 1;
        self.item_done(meta);
        false
    }

    fn transfer_dir(
        &mut self,
        src: &Path,
        dst: &Path,
        meta: &Meta,
        moving: bool,
        merge: bool,
    ) -> Step {
        let Some(children) = self.attempt(src, |w| w.files.children(src))? else {
            return Ok(false);
        };
        // A server can have several names, or be this computer. Then everything would seem to be
        // there already, and empty folders would be removed. What is below needs no check.
        let top = src.parent() == Some(&self.root);
        if moving && merge && top && !self.files.is_inside(src) && !self.files.same_place(src, dst)
        {
            let checked = self.attempt(src, |w| match w.files.same_folder(src, dst)? {
                true => {
                    let text = "The source and the destination are the same folder.";
                    Err(io::Error::other(text))
                }
                false => Ok(()),
            })?;
            if checked.is_none() {
                return Ok(false);
            }
        }
        if !merge && self.attempt(dst, |w| w.files.create_private_dir(dst))?.is_none() {
            return Ok(false);
        }
        let mut complete = true;
        for child in children {
            let target = dst.join(child.file_name().unwrap_or_default());
            complete &= self.transfer(&child, target, moving)?;
        }
        // Last, because the folder may be read-only and because adding files changes its date.
        if !merge {
            complete &= self.attempt(dst, |w| w.files.copy_dir_metadata(src, dst))?.is_some();
        }
        if moving && complete {
            complete = self.attempt(src, |w| w.remove_source(src, true))?.is_some();
        }
        self.item_done(meta);
        Ok(complete)
    }

    fn transfer_file(
        &mut self,
        src: &Path,
        dst: &Path,
        meta: &Meta,
        moving: bool,
        replace: bool,
    ) -> Result<Option<bool>, Cancelled> {
        if meta.kind == FileKind::Special {
            let message = "Pipes, sockets and devices can't be copied.".to_string();
            while self.failed(src, message.clone())? {}
            return Ok(Some(false));
        }
        let before = lock_progress(&self.shared).bytes_done;
        // Something elsewhere could be the same file, which only shows once there is a new one.
        let elsewhere = !self.files.is_inside(src) && !self.files.same_place(src, dst);
        let suspicious =
            elsewhere && (src.file_name() == dst.file_name() || differs_in_case_only(src, dst));
        let mut aside = None;
        let published = self.attempt(src, |w| {
            // There may be a new connection now.
            w.left.retain(|tmp| w.files.discard(tmp).is_err());
            w.put_back(&mut aside, dst)?;
            let tmp = temporary_name(dst);
            let shared = w.shared.clone();
            let result = w
                .files
                .copy_file(src, &w.root, &tmp, &mut |copied| {
                    let mut p = lock_progress(&shared);
                    p.bytes_done = before + copied;
                    !shared.cancel.load(Ordering::Relaxed)
                })
                .and_then(|()| {
                    if shared.cancel.load(Ordering::Relaxed) {
                        return Err(io::Error::other("cancelled"));
                    }
                    if suspicious
                        && let Some(folder) = src.parent()
                        && w.files.shows(folder, &tmp)?
                    {
                        let text = "The source and the destination are the same file.";
                        return Err(io::Error::other(text));
                    }
                    w.files.publish(&tmp, dst, replace)
                });
            w.after_replacing(&mut aside, dst, result.as_ref().err());
            // After a successful rename there is nothing left at the temporary name.
            if result.is_err() && w.files.discard(&tmp).is_err() {
                let name = tmp.file_name().unwrap_or_default().to_string_lossy();
                let text = format!("An unfinished copy is left: {name}");
                w.note = Some(match w.note.take() {
                    Some(note) => format!("{note}\n{text}"),
                    None => text,
                });
                w.left.push(tmp);
            }
            w.update(|p| p.bytes_done = before);
            match result {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && !replace => Ok(false),
                Err(e) => Err(e),
            }
        })?;
        match published {
            Some(false) => return Ok(None),
            None => {
                self.item_done(meta);
                return Ok(Some(false));
            }
            Some(true) => {}
        }
        let done = !moving || self.attempt(src, |w| w.remove_source(src, false))?.is_some();
        self.item_done(meta);
        Ok(Some(done))
    }
}

pub(crate) fn temporary_name(dst: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    dst.with_file_name(format!(".tfm-{}-{n}.partial", std::process::id()))
}

pub(crate) fn differs_in_case_only(a: &Path, b: &Path) -> bool {
    let fold = |p: &Path| p.file_name().map(|n| crate::mask::fold(&n.to_string_lossy()));
    fold(a) == fold(b)
}
