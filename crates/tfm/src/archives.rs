//! Going into archives and opening files from them. Neither may hold up the user, so the list is
//! read on a thread, and files are unpacked by an ordinary copy operation.

use crate::app::{App, password_label};
use crate::dialog::{Dialog, Purpose};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tfm_core::files::{Entered, is_zip_name};
use tfm_core::ops::{Destination, OpKind, Request};
use tfm_core::sftp::address;

/// An archive whose list is being read. Dropping it only forgets about the result.
pub struct Opening {
    pub archive: PathBuf,
    /// The folder to show, in the archive or deeper.
    path: PathBuf,
    result: Receiver<io::Result<Entered>>,
}

/// What to do with a file from an archive once it is unpacked.
pub struct Unpacked {
    /// Removed together with the file when dropped.
    _dir: TempDir,
    /// The copy.
    pub file: PathBuf,
    /// Its place in the archive.
    pub path: PathBuf,
    pub view: bool,
}

impl Unpacked {
    /// A temporary file with this content, to view it under the name `path`.
    pub fn temporary(path: PathBuf, name: &str, content: &[u8]) -> io::Result<Unpacked> {
        let dir = tempfile::Builder::new().prefix("tfm-").tempdir()?;
        let file = dir.path().join(name);
        std::fs::write(&file, content)?;
        Ok(Unpacked { _dir: dir, file, path, view: true })
    }
}

impl App {
    /// Whether the panel shows the inside of an archive.
    pub fn in_archive(&self) -> bool {
        self.files.archive_of(self.panel().path()).is_some()
    }

    /// Says why something isn't possible inside an archive. Returns whether that is so.
    pub fn refuse_in_archive(&mut self, text: &str) -> bool {
        let refuse = self.in_archive();
        if refuse {
            self.notice = Some(text.into());
        }
        refuse
    }

    /// Enters an archive in the active panel, asking for a password if it needs one.
    pub fn enter_archive(&mut self, path: PathBuf, archive: PathBuf, password: Option<String>) {
        let (sender, result) = mpsc::channel();
        let (files, zip) = (self.files.clone(), archive.clone());
        thread::spawn(move || {
            // Nobody listens any more if the user gave up.
            let _ = sender.send(files.enter(&zip, password));
        });
        self.opening = Some(Opening { archive, path, result });
        // Usually it takes no time, so don't show a dialog before.
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(150) {
            self.poll_opening();
            if self.opening.is_none() {
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
        self.dialog = Some(Dialog::Opening);
    }

    pub fn poll_opening(&mut self) {
        let Some(opening) = &self.opening else { return };
        let result = match opening.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(io::Error::other("Reading it failed.")),
        };
        let Some(Opening { archive, path, .. }) = self.opening.take() else { return };
        if matches!(self.dialog, Some(Dialog::Opening)) {
            self.dialog = None;
        }
        match result {
            Ok(Entered::Ready { refused }) => {
                self.show_dir(&path);
                if refused > 0 {
                    let text = "entries with unsafe names aren't shown";
                    self.notice = Some(format!("{refused} {text}"));
                }
            }
            Ok(Entered::NeedsPassword { wrong }) => {
                let label = password_label(&archive, wrong);
                self.ask("Password", label, "", Purpose::Password { archive, path });
            }
            Err(e) => self.error(&archive, &e),
        }
    }

    pub fn stop_opening(&mut self) {
        self.opening = None;
        self.dialog = None;
        self.close_unused_archives();
    }

    /// Lets go of archives that no panel is in, so that their volumes can be ejected.
    pub fn close_unused_archives(&self) {
        let [a, b] = &self.panels;
        self.files.close_unused(&[a.panel.path(), b.panel.path()]);
    }

    /// Unpacks or downloads a file to a temporary folder, to view it or open it in its application.
    pub fn unpack(&mut self, path: PathBuf, view: bool) {
        let name = path.file_name().unwrap_or_default().to_os_string();
        if !view && is_zip_name(&path) {
            let text = if address::is_remote(&path) {
                "Copy this ZIP file to this computer first (F5) to look inside it"
            } else {
                "Copy this ZIP file out first (F5) to look inside it"
            };
            self.notice = Some(text.into());
            return;
        }
        let dir = match tempfile::Builder::new().prefix("tfm-").tempdir() {
            Ok(dir) => dir,
            Err(e) => return self.message("Error", format!("No temporary folder: {e}")),
        };
        let file = dir.path().join(name);
        let request = Request {
            kind: OpKind::Copy,
            sources: vec![path.clone()],
            destination: Some(Destination::Exact(file.clone())),
        };
        self.start_job(request, Some(Unpacked { _dir: dir, file, path, view }));
    }

    pub fn unpacked(&mut self, unpacked: Unpacked) {
        if unpacked.view {
            let file = unpacked.file.clone();
            return self.view_file(&file, unpacked.path.clone(), Some(unpacked));
        }
        if self.platform.is_program(&unpacked.file) {
            return self.refuse_program(&unpacked.path);
        }
        // Changes wouldn't get back into the archive or to the server, so let the application know.
        let locked = unpacked.file.metadata().and_then(|m| {
            let mut permissions = m.permissions();
            permissions.set_readonly(true);
            // The system runs some files instead of opening them if they are executable.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                permissions.set_mode(permissions.mode() & !0o111);
            }
            std::fs::set_permissions(&unpacked.file, permissions)
        });
        if let Err(e) = locked {
            return self.error(&unpacked.file, &e);
        }
        self.open_in_application(&unpacked.file);
        // The application may read it at any time, so it stays until tfm quits.
        self.opened.push(unpacked);
    }

    /// Whether a typed destination would be inside an archive.
    pub fn is_in_archive(&self, path: &Path, text: &str) -> bool {
        self.files.archive_of(path).is_some_and(|(_, inner)| {
            !inner.as_os_str().is_empty() || text.ends_with(std::path::is_separator)
        })
    }
}
