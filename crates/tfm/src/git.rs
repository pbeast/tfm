//! Git in the program: the status of the active panel's repository, read on a thread, so that a
//! large repository never holds up the user.

use crate::app::App;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};
use tfm_core::git::{self, Problem, Status};
use tfm_core::sftp::address;

const INTERVAL: Duration = Duration::from_secs(2);

type Answer = Result<Option<Status>, Problem>;

/// A status that is being read. Dropping it only forgets about the result.
struct Query {
    started: Instant,
    result: Receiver<Answer>,
}

#[derive(Default)]
pub struct Git {
    /// The panel's folder, and the repository that it is in.
    folder: Option<PathBuf>,
    repository: Option<PathBuf>,
    /// Always of `repository`.
    status: Option<Status>,
    problem: Option<Problem>,
    query: Option<Query>,
    /// Something changed after the query was started.
    again: bool,
    /// When to look next. None: now.
    due: Option<Instant>,
}

impl Git {
    /// The status of the active panel's repository, as soon as it is known.
    pub fn status(&self) -> Option<&Status> {
        self.status.as_ref()
    }

    /// Reads the status again, because something may have changed.
    pub fn refresh(&mut self) {
        self.again = self.query.is_some();
        self.due = None;
    }

    pub fn is_busy(&self) -> bool {
        self.query.is_some()
    }

    /// Forgets everything that is known about another repository.
    fn follow(&mut self, folder: Option<&Path>) {
        self.folder = folder.map(Path::to_path_buf);
        // Git goes by the real place of a folder, not by the link that led there. On Windows, the
        // real place would come in a form that programs can't use as their folder.
        let real = |f: &Path| if cfg!(windows) { Some(f.into()) } else { f.canonicalize().ok() };
        let real = folder.and_then(real);
        let repository = real.as_deref().and_then(git::find_repository).map(Path::to_path_buf);
        if repository != self.repository {
            *self = Git { folder: self.folder.take(), repository, ..Git::default() };
        }
    }

    fn collect(&mut self) {
        let Some(query) = &self.query else { return };
        let answer = match query.result.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(Problem::Failed("Git gave no answer".into())),
        };
        // Large repositories are read less often, to take at most 5% of the time.
        let pause = INTERVAL.max(query.started.elapsed() * 20);
        self.due = (!self.again).then(|| Instant::now() + pause);
        self.again = false;
        self.query = None;
        (self.status, self.problem) = match answer {
            Ok(status) => (status, None),
            Err(problem) => (None, Some(problem)),
        };
    }

    fn update(&mut self, folder: Option<&Path>) {
        let due = self.due.is_none_or(|due| Instant::now() >= due);
        // Also from time to time, because a repository can come and go.
        if self.folder.as_deref() != folder || (due && self.query.is_none()) {
            self.follow(folder);
        }
        self.collect();
        let due = self.due.is_none_or(|due| Instant::now() >= due);
        if self.query.is_some() || !due {
            return;
        }
        let Some(repository) = self.repository.clone() else {
            self.due = Some(Instant::now() + INTERVAL);
            return;
        };
        let (sender, result) = mpsc::channel();
        thread::spawn(move || {
            // Nobody listens any more if the user went to another repository.
            let _ = sender.send(git::status(&repository));
        });
        self.query = Some(Query { started: Instant::now(), result });
    }
}

impl App {
    pub(crate) fn poll_git(&mut self) {
        let folder = self.panel().path();
        let on_disk = !address::is_remote(folder) && !self.in_archive();
        let folder = on_disk.then(|| folder.to_path_buf());
        self.git.update(folder.as_deref());
    }
}
