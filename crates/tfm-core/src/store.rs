//! Changing files wherever they are, as [`Source`](crate::files::Source) is for reading them. ZIP
//! files aren't among the places, because they are written in one go: see `ops::change`.

use crate::files::Meta;
use crate::platform::{CopyProgress, Platform};
use std::ffi::OsStr;
#[cfg(unix)]
use std::fs::File;
use std::fs::{self, FileTimes, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path};
use std::sync::Arc;

/// A place that files can be put into. Every method may be slow and may fail.
pub trait Store: Send + Sync {
    /// Creates a folder and those above it. It may exist.
    fn create_dirs(&self, dir: &Path) -> io::Result<()>;

    /// Creates a folder that only the user can read, until it gets its metadata.
    fn create_private_dir(&self, dir: &Path) -> io::Result<()>;

    /// Removes a file or a link.
    fn remove_file(&self, path: &Path) -> io::Result<()>;

    /// Removes an empty folder.
    fn remove_dir(&self, path: &Path) -> io::Result<()>;

    /// Renames within this place. Without `replace`, fails with `AlreadyExists` if `dst` exists.
    fn rename(&self, src: &Path, dst: &Path, replace: bool) -> io::Result<()>;

    /// Renames a finished temporary copy into place.
    fn publish(&self, tmp: &Path, dst: &Path, replace: bool) -> io::Result<()> {
        self.rename(tmp, dst, replace)
    }

    /// Removes an unfinished temporary copy, if there is one.
    fn discard(&self, tmp: &Path) -> io::Result<()>;

    /// Creates a file with this content, and gives it the permissions and the date. `dst` must not
    /// exist.
    fn write_new(
        &self,
        dst: &Path,
        meta: &Meta,
        content: &mut dyn Read,
        progress: &mut CopyProgress,
    ) -> io::Result<()>;

    fn write_link(&self, dst: &Path, target: &Path) -> io::Result<()>;

    fn set_dir_metadata(&self, dir: &Path, meta: &Meta) -> io::Result<()>;
}

/// Copies everything in blocks.
pub(crate) fn pour(
    from: &mut dyn Read,
    to: &mut dyn Write,
    progress: &mut CopyProgress,
) -> io::Result<u64> {
    let mut block = vec![0; 256 * 1024];
    let mut copied = 0;
    loop {
        let n = match from.read(&mut block) {
            Ok(0) => return Ok(copied),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        to.write_all(&block[..n])?;
        copied += n as u64;
        if !progress(copied) {
            return Err(io::Error::other("cancelled"));
        }
    }
}

/// This computer's disks.
pub struct DiskStore(pub Arc<dyn Platform>);

fn set_mode(path: &Path, meta: &Meta) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(mode) = meta.mode {
        // Running with the rights of the owner is nothing to take over from elsewhere.
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode & 0o777);
        return fs::set_permissions(path, mode);
    }
    let _ = (path, meta);
    Ok(())
}

impl Store for DiskStore {
    fn create_dirs(&self, dir: &Path) -> io::Result<()> {
        if !dir.is_dir() {
            for part in dir.components() {
                if let Component::Normal(name) = part {
                    check_name(name)?;
                }
            }
        }
        fs::create_dir_all(dir)
    }

    fn create_private_dir(&self, dir: &Path) -> io::Result<()> {
        #[allow(unused_mut)]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(dir)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTypeExt;
            if path.symlink_metadata()?.file_type().is_symlink_dir() {
                return fs::remove_dir(path);
            }
        }
        fs::remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.0.remove_dir(path)
    }

    fn rename(&self, src: &Path, dst: &Path, replace: bool) -> io::Result<()> {
        dst.file_name().map_or(Ok(()), check_name)?;
        self.0.rename(src, dst, replace)
    }

    fn publish(&self, tmp: &Path, dst: &Path, replace: bool) -> io::Result<()> {
        self.0.publish(tmp, dst, replace)
    }

    fn discard(&self, tmp: &Path) -> io::Result<()> {
        self.0.discard(tmp);
        Ok(())
    }

    fn write_new(
        &self,
        dst: &Path,
        meta: &Meta,
        content: &mut dyn Read,
        progress: &mut CopyProgress,
    ) -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(dst)?;
        pour(content, &mut file, progress)?;
        if let Some(modified) = meta.modified {
            file.set_times(FileTimes::new().set_modified(modified))?;
        }
        drop(file);
        set_mode(dst, meta)
    }

    fn write_link(&self, dst: &Path, target: &Path) -> io::Result<()> {
        #[cfg(unix)]
        return std::os::unix::fs::symlink(target, dst);
        #[cfg(not(unix))]
        {
            let _ = (dst, target);
            let text = "tfm can't create links from other places on this system yet.";
            Err(io::Error::new(io::ErrorKind::Unsupported, text))
        }
    }

    fn set_dir_metadata(&self, dir: &Path, meta: &Meta) -> io::Result<()> {
        // Opening a folder to change its date works on Unix only.
        #[cfg(unix)]
        if let Some(modified) = meta.modified {
            File::open(dir)?.set_times(FileTimes::new().set_modified(modified))?;
        }
        set_mode(dir, meta)
    }
}

/// Whether Windows can't have a file with this name, or would take it for something else.
fn windows_refuses(name: &str) -> bool {
    let device = |name: &str| {
        let name = name.to_uppercase();
        let port = name.strip_prefix("COM").or_else(|| name.strip_prefix("LPT"));
        matches!(&*name, "CON" | "PRN" | "AUX" | "NUL")
            || port.is_some_and(|n| {
                let mut n = n.chars();
                matches!(n.next(), Some('1'..='9' | '¹' | '²' | '³')) && n.next().is_none()
            })
    };
    // After ":" is the name of a hidden stream. Dots and spaces at the end are dropped.
    name.contains(|c: char| c < ' ' || ":*?\"<>|".contains(c))
        || name.ends_with(['.', ' '])
        || device(name)
}

/// Fails if this computer can't have a file or folder with this name.
pub(crate) fn check_name(name: &OsStr) -> io::Result<()> {
    if cfg!(windows) && windows_refuses(&name.to_string_lossy()) {
        let text = "Windows can't store a file or folder with this name.";
        return Err(io::Error::new(io::ErrorKind::InvalidFilename, text));
    }
    Ok(())
}

/// Whether `path` is inside the folder `folder`. `path` itself needn't exist.
pub(crate) fn contains(folder: &Path, path: &Path) -> bool {
    let (Ok(folder), Some(Ok(parent))) =
        (folder.canonicalize(), path.parent().map(Path::canonicalize))
    else {
        return false;
    };
    parent.starts_with(folder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::FileKind;
    use crate::platform::native;
    use std::time::{Duration, SystemTime};

    fn meta(size: u64) -> Meta {
        let modified = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000));
        Meta { kind: FileKind::File, size, modified, offline: false, mode: Some(0o640) }
    }

    #[test]
    fn writes_a_file_with_its_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        let store = DiskStore(native());
        let mut seen = 0;
        let mut progress = |n| {
            seen = n;
            true
        };
        store.write_new(&path, &meta(3), &mut &b"abc"[..], &mut progress).unwrap();
        assert_eq!(seen, 3);
        assert_eq!(fs::read(&path).unwrap(), b"abc");
        let written = path.metadata().unwrap();
        assert_eq!(written.modified().ok(), meta(3).modified);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(written.permissions().mode() & 0o7777, 0o640);
        }
    }

    #[test]
    fn never_writes_over_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        fs::write(&path, "old").unwrap();
        let store = DiskStore(native());
        let e = store.write_new(&path, &meta(3), &mut &b"new"[..], &mut |_| true).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"old");
    }

    #[test]
    fn stops_when_told_to() {
        let dir = tempfile::tempdir().unwrap();
        let store = DiskStore(native());
        let content = vec![0; 1_000_000];
        let path = dir.path().join("a");
        assert!(store.write_new(&path, &meta(0), &mut &content[..], &mut |_| false).is_err());
    }

    #[test]
    fn names_that_windows_cannot_store_are_refused() {
        let bad = [
            "a:b",
            "a*",
            "a?",
            "\"a",
            "<a",
            "a>",
            "a|b",
            "a\u{7}",
            "a.",
            "a ",
            "...",
            "CON",
            "nul",
            "Aux",
            "PRN",
            "COM1",
            "lpt9",
            "COM\u{b9}",
        ];
        for name in bad {
            assert!(windows_refuses(name), "{name:?}");
        }
        for name in
            ["a", ".a", "a.b", "a b", " a", "CONSOLE", "COM0", "COM10", "null", "é", "nul.txt"]
        {
            assert!(!windows_refuses(name), "{name:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_refused_name_leaves_no_hidden_stream() {
        let dir = tempfile::tempdir().unwrap();
        let (a, stream) = (dir.path().join("a"), dir.path().join("bc:d"));
        fs::write(&a, "x").unwrap();
        let store = DiskStore(native());
        assert!(store.rename(&a, &stream, false).is_err());
        assert!(store.create_dirs(&dir.path().join("d.").join("e")).is_err());
        assert!(store.create_dirs(&dir.path().join("d").join("e")).is_ok());
        assert_eq!(fs::read(&a).unwrap(), b"x");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
