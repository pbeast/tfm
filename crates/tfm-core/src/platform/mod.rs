//! The one interface to operating-system specific behaviour.

use crate::apple_double::Attributes;
use std::ffi::OsStr;
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(target_os = "macos"))]
mod other;
#[cfg(windows)]
mod recycle;
#[cfg(windows)]
mod win;
#[cfg(any(windows, test))]
mod windowed;

/// What the system calls the place for deleted files.
pub const TRASH: &str = if cfg!(windows) { "Recycle Bin" } else { "Trash" };

/// Receives the bytes copied so far in the current file; returns false to cancel.
pub type CopyProgress<'a> = dyn FnMut(u64) -> bool + 'a;

/// A mounted volume, or a drive on Windows.
#[derive(Debug, Clone)]
pub struct Volume {
    pub name: String,
    pub path: PathBuf,
    /// Free and total bytes, where known.
    pub space: Option<(u64, u64)>,
}

pub trait Platform: Send + Sync {
    /// The volumes a user would expect to see, the startup volume first. Must not wait for
    /// network volumes that don't respond.
    fn volumes(&self) -> io::Result<Vec<Volume>>;

    /// Copies a regular file or a symbolic link (as a link) with its metadata. `dst` must not exist.
    fn copy_file(&self, src: &Path, dst: &Path, progress: &mut CopyProgress) -> io::Result<()>;

    /// Copies permissions, dates and extended attributes of a folder.
    fn copy_dir_metadata(&self, src: &Path, dst: &Path) -> io::Result<()>;

    /// The extended attributes of a file or folder that an archive should keep.
    fn attributes(&self, _path: &Path) -> io::Result<Attributes> {
        Ok(Attributes::new())
    }

    /// Gives a copy extended attributes, as far as its disk can store them.
    fn set_attributes(&self, _copy: &Path, _attributes: &Attributes) {}

    /// Marks something copied out of an archive the way the archive itself is marked, so that the
    /// system is as careful with it as with other files from the internet.
    fn mark_origin(&self, _archive: &Path, _copy: &Path) -> io::Result<()> {
        Ok(())
    }

    /// Gives the new version of a file everything that belongs to the old one, except its content
    /// and its date.
    fn keep_metadata(&self, old: &Path, new: &Path) -> io::Result<()> {
        std::fs::set_permissions(new, old.metadata()?.permissions())
    }

    /// Renames within a volume. Without `replace`, fails with `AlreadyExists` if `dst` exists.
    fn rename(&self, src: &Path, dst: &Path, replace: bool) -> io::Result<()>;

    /// Renames a finished temporary copy into place. Unlike [`Platform::rename`], this has to
    /// work for a copy that inherited a "locked" flag from its source.
    fn publish(&self, tmp: &Path, dst: &Path, replace: bool) -> io::Result<()> {
        self.rename(tmp, dst, replace)
    }

    /// Removes an unfinished temporary copy, ignoring errors.
    fn discard(&self, tmp: &Path) {
        let _ = std::fs::remove_file(tmp);
    }

    /// Removes an empty folder.
    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_dir(path)
    }

    /// Moves an item to the Trash, or the Recycle Bin on Windows. Never deletes permanently.
    fn trash(&self, path: &Path) -> io::Result<()>;

    fn is_hidden(&self, name: &OsStr, meta: &Metadata) -> bool;

    /// Whether the content is only in the cloud, so that reading it would download it.
    fn is_offline(&self, _meta: &Metadata) -> bool {
        false
    }

    /// Whether two paths are the same file on disk (not following links).
    fn same_file(&self, a: &Path, b: &Path) -> bool;

    /// Whether Enter should run the file rather than open it.
    fn is_program(&self, path: &Path) -> bool;

    /// Whether the system would run the file, going only by what a folder listing says about it.
    fn is_executable(&self, name: &OsStr, meta: &Metadata) -> bool;

    /// Whether [`Platform::is_executable`] means anything in this folder. Volumes that can't store
    /// the permission often report it for every file.
    fn marks_executables(&self, _folder: &Path) -> bool {
        true
    }

    /// Describes an error for the user, with what to do about it where that is known.
    fn explain_error(&self, path: &Path, error: &io::Error) -> String;

    /// Runs a command line in the user's shell.
    fn shell_command(&self, command: &str) -> Command;

    /// Opens a file in the user's editor.
    fn editor_command(&self, file: &Path) -> Command;

    /// Opens a file in its default application.
    fn open_command(&self, file: &Path) -> Command;

    /// Whether a program has windows of its own and doesn't use the terminal, so that there is
    /// nothing to wait for.
    fn is_windowed(&self, _program: &Path) -> bool {
        false
    }

    /// Whether a command line only starts such a program.
    fn starts_windowed(&self, _command: &str, _folder: &Path) -> bool {
        false
    }

    /// Starts a windowed program without waiting for it, and without giving it the terminal.
    fn start(&self, command: &mut Command) -> io::Result<()> {
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(drop)
    }

    /// Shows the system's own window with the properties of a file or folder.
    fn show_properties(&self, _path: &Path) -> io::Result<()> {
        Err(io::Error::other("tfm can't show the system's properties window here yet."))
    }

    /// Whether a Shift key of this computer's keyboard is held down. Terminals report Shift alone
    /// only in a mode in which characters composed from several keys get lost.
    fn shift_held(&self) -> bool {
        false
    }

    /// Quotes a name for the command line if it needs it.
    fn quote(&self, name: &str) -> String;
}

/// Creates a symbolic link. Fails if there is something at `link`. Windows has to know whether it
/// leads to a folder.
pub(crate) fn create_link(target: &Path, link: &Path, to_dir: bool) -> io::Result<()> {
    #[cfg(windows)]
    return if to_dir {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    };
    #[cfg(unix)]
    {
        let _ = to_dir;
        std::os::unix::fs::symlink(target, link)
    }
}

/// The implementation for the system tfm was built for.
pub fn native() -> Arc<dyn Platform> {
    #[cfg(target_os = "macos")]
    return Arc::new(macos::MacOs);
    #[cfg(not(target_os = "macos"))]
    return Arc::new(other::Other);
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    pub fn same_file(a: &Path, b: &Path) -> bool {
        match (a.symlink_metadata(), b.symlink_metadata()) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }

    pub fn is_executable(meta: &Metadata) -> bool {
        meta.is_file() && meta.mode() & 0o111 != 0
    }

    pub fn is_program(path: &Path) -> bool {
        use std::io::Read;
        let Ok(meta) = path.metadata() else {
            return false;
        };
        if !is_executable(&meta) {
            return false;
        }
        // Some volumes mark every file executable, so look at the contents as well.
        let mut magic = [0u8; 4];
        let read = std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut magic));
        read.is_ok()
            && (magic.starts_with(b"#!")
                || magic == *b"\x7fELF"
                || matches!(
                    u32::from_be_bytes(magic),
                    0xcafe_babe | 0xcffa_edfe | 0xcefa_edfe | 0xfeed_face | 0xfeed_facf
                ))
    }

    pub fn shell_command(command: &str) -> Command {
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
        let mut c = Command::new(shell);
        c.arg("-c").arg(command);
        c
    }

    pub fn editor_command(file: &Path) -> Command {
        let editor = std::env::var("EDITOR")
            .ok()
            .filter(|e| !e.trim().is_empty())
            .unwrap_or_else(|| "vi".into());
        // $EDITOR may contain arguments ("code -w"), so the shell has to split it.
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(format!("{editor} \"$1\"")).arg("tfm").arg(file);
        c
    }

    pub fn quote(name: &str) -> String {
        let plain = |c: char| c.is_alphanumeric() || "_-./,+@%".contains(c);
        if !name.is_empty() && name.chars().all(plain) {
            name.into()
        } else {
            format!("'{}'", name.replace('\'', r"'\''"))
        }
    }
}
