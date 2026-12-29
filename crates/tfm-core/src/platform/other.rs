//! Windows and everything else, on top of the standard library. Enough to build and test;
//! proper Windows support comes after v1.

use super::{CopyProgress, Platform, Volume};
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io;
use std::path::Path;
use std::process::Command;

pub struct Other;

#[cfg(windows)]
fn is_program_name(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| ["exe", "bat", "cmd", "com"].iter().any(|p| e.eq_ignore_ascii_case(p)))
}

impl Platform for Other {
    fn volumes(&self) -> io::Result<Vec<Volume>> {
        #[cfg(windows)]
        {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                safe fn GetLogicalDrives() -> u32;
            }
            // One bit for each letter.
            let drives = GetLogicalDrives();
            let letters = ('A'..='Z').enumerate().filter(|(i, _)| drives & (1 << i) != 0);
            let volume =
                |c| Volume { name: format!("{c}:"), path: format!("{c}:\\").into(), space: None };
            Ok(letters.map(|(_, c)| volume(c)).collect())
        }
        #[cfg(not(windows))]
        Ok(vec![Volume { name: "/".into(), path: "/".into(), space: None }])
    }

    fn copy_file(&self, src: &Path, dst: &Path, progress: &mut CopyProgress) -> io::Result<()> {
        if src.symlink_metadata()?.is_symlink() {
            let target = fs::read_link(src)?;
            #[cfg(unix)]
            return std::os::unix::fs::symlink(target, dst);
            #[cfg(windows)]
            return if src.is_dir() {
                std::os::windows::fs::symlink_dir(target, dst)
            } else {
                std::os::windows::fs::symlink_file(target, dst)
            };
        }
        let copied = fs::copy(src, dst)?;
        progress(copied);
        Ok(())
    }

    fn copy_dir_metadata(&self, _src: &Path, _dst: &Path) -> io::Result<()> {
        Ok(())
    }

    fn rename(&self, src: &Path, dst: &Path, replace: bool) -> io::Result<()> {
        if !replace && dst.symlink_metadata().is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(src, dst)
    }

    fn trash(&self, _path: &Path) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The Recycle Bin isn't supported on this system yet. Use Shift+F8 (or Ctrl+W) to delete permanently.",
        ))
    }

    fn is_hidden(&self, name: &OsStr, _meta: &Metadata) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const HIDDEN: u32 = 2;
            if _meta.file_attributes() & HIDDEN != 0 {
                return true;
            }
        }
        name.as_encoded_bytes().starts_with(b".")
    }

    fn same_file(&self, a: &Path, b: &Path) -> bool {
        #[cfg(unix)]
        return super::unix::same_file(a, b);
        #[cfg(windows)]
        {
            // Resolve only the folders, so that a link isn't confused with its target.
            let resolve = |p: &Path| {
                p.symlink_metadata().ok()?;
                let parent = p.parent()?.canonicalize().ok()?;
                Some(parent.join(p.file_name()?).to_string_lossy().to_lowercase())
            };
            resolve(a).is_some_and(|a| Some(a) == resolve(b))
        }
    }

    fn is_program(&self, path: &Path) -> bool {
        #[cfg(unix)]
        return super::unix::is_program(path);
        #[cfg(windows)]
        is_program_name(path)
    }

    #[cfg(unix)]
    fn is_executable(&self, _name: &OsStr, meta: &Metadata) -> bool {
        super::unix::is_executable(meta)
    }

    #[cfg(windows)]
    fn is_executable(&self, name: &OsStr, meta: &Metadata) -> bool {
        meta.is_file() && is_program_name(Path::new(name))
    }

    fn explain_error(&self, _path: &Path, error: &io::Error) -> String {
        error.to_string()
    }

    fn shell_command(&self, command: &str) -> Command {
        #[cfg(unix)]
        return super::unix::shell_command(command);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let mut c = Command::new("cmd");
            c.arg("/C").raw_arg(command);
            c
        }
    }

    fn editor_command(&self, file: &Path) -> Command {
        #[cfg(unix)]
        return super::unix::editor_command(file);
        #[cfg(windows)]
        {
            let editor = std::env::var("EDITOR").unwrap_or_else(|_| "notepad".into());
            let mut words = editor.split_whitespace();
            let mut c = Command::new(words.next().unwrap_or("notepad"));
            c.args(words).arg(file);
            c
        }
    }

    fn open_command(&self, file: &Path) -> Command {
        let mut c = Command::new(if cfg!(windows) { "explorer" } else { "xdg-open" });
        c.arg(file);
        c
    }

    #[cfg(windows)]
    fn shift_held(&self) -> bool {
        #[link(name = "user32")]
        unsafe extern "system" {
            safe fn GetAsyncKeyState(key: i32) -> i16;
        }
        const VK_SHIFT: i32 = 0x10;
        // The highest bit says that it is down now.
        GetAsyncKeyState(VK_SHIFT) < 0
    }

    fn quote(&self, name: &str) -> String {
        #[cfg(unix)]
        return super::unix::quote(name);
        #[cfg(windows)]
        if name.contains([' ', '&', '(', ')', '^', ';', ',']) {
            format!("\"{name}\"")
        } else {
            name.into()
        }
    }
}
