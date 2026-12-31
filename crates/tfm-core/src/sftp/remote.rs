//! A server as a place with files. The paths are those with `sftp://` at the start.

use super::address::{name, split};
use super::client::{Attrs, Client};
use super::{Connection, SetAside, lost, lost_with, set_aside};
use crate::files::{FileKind, Listing, Meta, ReadWith, Source, Stamp};
use crate::panel::{Entry, Kind};
use crate::platform::CopyProgress;
use crate::store::{DiskStore, Store, pour};
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

const POSIX_RENAME: &str = "posix-rename@openssh.com";

pub struct RemoteFs {
    pub(crate) server: String,
    pub(crate) connection: Arc<Connection>,
    /// For what is copied to this computer.
    pub(crate) disk: DiskStore,
}

fn meta(attrs: &Attrs) -> Meta {
    let kind = match attrs.mode.map(|m| m & 0o170_000) {
        Some(0o040_000) => FileKind::Dir,
        Some(0o120_000) => FileKind::Link,
        Some(0o100_000 | 0) | None => FileKind::File,
        Some(_) => FileKind::Special,
    };
    let time = |t| SystemTime::UNIX_EPOCH + Duration::from_secs(u64::from(t));
    Meta {
        kind,
        size: attrs.size.unwrap_or(0),
        modified: attrs.modified.map(time),
        offline: false,
        mode: attrs.mode.map(|m| m & 0o7777),
    }
}

fn joined(dir: &[u8], name: &[u8]) -> Vec<u8> {
    let slash: &[u8] = if dir.ends_with(b"/") { b"" } else { b"/" };
    [dir, slash, name].concat()
}

fn parent(path: &[u8]) -> Option<&[u8]> {
    let slash = path.iter().rposition(|&b| b == b'/')?;
    if path.len() == 1 { None } else { Some(&path[..slash.max(1)]) }
}

impl RemoteFs {
    /// Runs requests for a path. If the connection is lost, the error says which one.
    fn on<T>(&self, path: &Path, f: impl FnOnce(&Client, &[u8]) -> io::Result<T>) -> io::Result<T> {
        let (_, there) = split(path).ok_or(io::ErrorKind::InvalidInput)?;
        let client = self.connection.client();
        f(client, &there).map_err(|e| {
            let ours = e.kind() == io::ErrorKind::ConnectionAborted && client.is_closed();
            // An error of another server passes through here when copying from one to the other.
            if !ours || super::disconnected_server(&e).is_some() {
                return e;
            }
            lost_with(&self.server, set_aside(&e).map(Path::to_path_buf))
        })
    }

    /// The path `there` without links. `path` is for the error.
    pub(crate) fn real_path(&self, path: &Path, there: &[u8]) -> io::Result<Vec<u8>> {
        self.on(path, |client, _| client.real_path(there))
    }

    /// Gives something new its permissions and date. Some servers can't do that, for example those
    /// in front of cloud storage, and refuse it. The content is what matters.
    fn finish(&self, path: &Path, meta: &Meta, default: u32) -> io::Result<()> {
        let modified = meta.modified.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
        let attrs = Attrs {
            size: None,
            mode: Some(meta.mode.unwrap_or(default) & 0o777),
            modified: modified.and_then(|t| t.as_secs().try_into().ok()),
        };
        match self.on(path, |client, there| client.set_attrs(there, &attrs)) {
            Err(e) if super::disconnected_server(&e).is_some() => Err(e),
            _ => Ok(()),
        }
    }

    /// Whether two names in one folder, of which `b` was found, are the same item because the server
    /// doesn't tell capitals apart. Then its list has only one of them.
    pub(crate) fn is_other_case(&self, a: &Path, b: &Path) -> bool {
        let (Some(folder), Some(old), Some(new)) = (a.parent(), a.file_name(), b.file_name())
        else {
            return false;
        };
        old != new
            && a.parent() == b.parent()
            && crate::ops::differs_in_case_only(a, b)
            && self.names(folder).is_ok_and(|names| {
                names.iter().any(|n| n == old) && !names.iter().any(|n| n == new)
            })
    }

    /// Changes the capitals of a name. The server would say that the new name is taken, so this
    /// takes another name in between.
    fn rename_case(&self, client: &Client, from: &[u8], to: &[u8]) -> io::Result<()> {
        let name = crate::ops::temporary_name(Path::new("x"));
        let between = joined(parent(to).unwrap_or(b"/"), name.as_os_str().as_encoded_bytes());
        let set_aside = |e: io::Error| io::Error::new(e.kind(), SetAside { reason: e, name });
        if let Err(e) = client.rename(from, &between) {
            // Without a reply, it may have happened.
            return Err(if client.is_closed() { set_aside(e) } else { e });
        }
        client.rename(&between, to).map_err(|e| match client.rename(&between, from) {
            Ok(()) => e,
            Err(_) => set_aside(e),
        })
    }

    /// Replaces a file on a server that can't do it in one step.
    fn replace(&self, client: &Client, from: &[u8], to: &[u8]) -> io::Result<()> {
        if client.lstat(to).is_err() {
            return client.rename(from, to);
        }
        let name = crate::ops::temporary_name(Path::new("x"));
        let aside = joined(parent(to).unwrap_or(b"/"), name.as_os_str().as_encoded_bytes());
        let set_aside = |e: io::Error| io::Error::new(e.kind(), SetAside { reason: e, name });
        if let Err(e) = client.rename(to, &aside) {
            // Without a reply, it may have happened.
            return Err(if client.is_closed() { set_aside(e) } else { e });
        }
        if let Err(e) = client.rename(from, to) {
            return Err(match client.rename(&aside, to) {
                Ok(()) => e,
                Err(_) => set_aside(e),
            });
        }
        // The new file is in place, so this is no reason to call it a failure.
        let _ = client.remove(&aside);
        Ok(())
    }
}

impl Source for RemoteFs {
    fn list(&self, dir: &Path) -> io::Result<Listing> {
        self.on(dir, |client, there| {
            let found = client.list(there)?;
            let is_link = |attrs: &Attrs| meta(attrs).kind == FileKind::Link;
            let links: Vec<_> = found
                .iter()
                .filter(|e| is_link(&e.attrs))
                .map(|e| joined(there, &e.name))
                .collect();
            let mut targets = client.stat_all(&links).into_iter();
            let mut listing = Listing { marks_executables: true, ..Listing::default() };
            for entry in &found {
                let about = meta(&entry.attrs);
                let kind = match about.kind {
                    FileKind::Dir => Kind::Dir,
                    FileKind::File => Kind::File,
                    FileKind::Special => Kind::Special,
                    FileKind::Link => match targets.next() {
                        Some(Ok(target)) if meta(&target).is_dir() => Kind::LinkToDir,
                        Some(Ok(_)) => Kind::LinkToFile,
                        _ => Kind::BrokenLink,
                    },
                };
                let Some(name) = name(&entry.name) else {
                    listing.refused += 1;
                    continue;
                };
                listing.entries.push(Entry {
                    name: name.to_os_string(),
                    kind,
                    size: if kind == Kind::Dir { 0 } else { about.size },
                    modified: about.modified,
                    hidden: entry.name.starts_with(b"."),
                    executable: kind == Kind::File && about.mode.unwrap_or(0) & 0o111 != 0,
                });
            }
            if client.is_closed() { Err(lost(&self.server)) } else { Ok(listing) }
        })
    }

    fn names(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        self.on(dir, |client, there| {
            let names = client.list(there)?;
            // Leaving something out silently would make a copy incomplete.
            names
                .iter()
                .map(|e| name(&e.name).map(OsString::from))
                .collect::<Option<_>>()
                .ok_or_else(|| {
                    io::Error::other("This folder has names that aren't possible on this system.")
                })
        })
    }

    fn stamp(&self, _dir: &Path) -> Stamp {
        Stamp::default()
    }

    /// Finding out would take as long as listing it again.
    fn is_stale(&self, _dir: &Path, _listing: &Listing) -> bool {
        false
    }

    fn metadata(&self, path: &Path, follow: bool) -> io::Result<Meta> {
        self.on(path, |client, there| {
            if follow { client.stat(there) } else { client.lstat(there) }.map(|a| meta(&a))
        })
    }

    fn link_target(&self, path: &Path) -> io::Result<PathBuf> {
        let target = self.on(path, |client, there| client.read_link(there))?;
        #[cfg(unix)]
        return Ok(PathBuf::from(<OsString as std::os::unix::ffi::OsStringExt>::from_vec(target)));
        #[cfg(not(unix))]
        return String::from_utf8(target).map(PathBuf::from).map_err(io::Error::other);
    }

    fn read(&self, path: &Path, f: &mut ReadWith) -> io::Result<()> {
        self.on(path, |client, there| f(&mut client.open(there)?))
    }

    fn copy_file(
        &self,
        path: &Path,
        _root: &Path,
        dst: &Path,
        progress: &mut CopyProgress,
    ) -> io::Result<()> {
        let meta = self.metadata(path, false)?;
        if meta.kind == FileKind::Link {
            return self.disk.write_link(dst, &self.link_target(path)?);
        }
        self.read(path, &mut |from| self.disk.write_new(dst, &meta, from, progress))
    }

    fn copy_dir_metadata(&self, path: &Path, dst: &Path) -> io::Result<()> {
        self.disk.set_dir_metadata(dst, &self.metadata(path, false)?)
    }
}

impl Store for RemoteFs {
    fn create_dirs(&self, dir: &Path) -> io::Result<()> {
        fn create(client: &Client, dir: &[u8]) -> io::Result<()> {
            match client.stat(dir) {
                Ok(attrs) if meta(&attrs).is_dir() => Ok(()),
                Ok(_) => Err(io::Error::other("There is a file with the name of the folder.")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if let Some(parent) = parent(dir) {
                        create(client, parent)?;
                    }
                    client.make_dir(dir, 0o755)
                }
                Err(e) => Err(e),
            }
        }
        self.on(dir, create)
    }

    fn create_private_dir(&self, dir: &Path) -> io::Result<()> {
        self.on(dir, |client, there| client.make_dir(there, 0o700))
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.on(path, |client, there| client.remove(there))
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.on(path, |client, there| client.remove_dir(there))
    }

    fn rename(&self, src: &Path, dst: &Path, replace: bool) -> io::Result<()> {
        let (_, from) = split(src).ok_or(io::ErrorKind::InvalidInput)?;
        let case_only = crate::ops::differs_in_case_only(src, dst) && src != dst;
        self.on(dst, |client, to| {
            if case_only && client.lstat(to).is_ok() && self.is_other_case(src, dst) {
                return self.rename_case(client, &from, to);
            }
            if replace && client.has(POSIX_RENAME) {
                return client.posix_rename(&from, to);
            }
            if replace {
                return self.replace(client, &from, to);
            }
            // The server has to refuse it as well, but not every one keeps to that.
            if client.lstat(to).is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            client.rename(&from, to).map_err(|e| match client.lstat(to) {
                // It appeared in the meantime.
                Ok(_) if client.lstat(&from).is_ok() => io::ErrorKind::AlreadyExists.into(),
                _ => e,
            })
        })
    }

    fn discard(&self, tmp: &Path) -> io::Result<()> {
        match self.remove_file(tmp) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    fn write_new(
        &self,
        dst: &Path,
        meta: &Meta,
        content: &mut dyn Read,
        progress: &mut CopyProgress,
    ) -> io::Result<()> {
        self.on(dst, |client, there| {
            let mut file = client.create_new(there, 0o600)?;
            let sent = pour(content, &mut file, progress)?;
            if file.finish()? == sent {
                return Ok(());
            }
            Err(io::Error::other("The file on the server hasn't got the size of the original."))
        })?;
        self.finish(dst, meta, 0o644)
    }

    fn write_link(&self, dst: &Path, target: &Path) -> io::Result<()> {
        let target = target.as_os_str().as_encoded_bytes();
        // Servers expect slashes.
        #[cfg(windows)]
        let target =
            &target.iter().map(|&b| if b == b'\\' { b'/' } else { b }).collect::<Vec<_>>()[..];
        self.on(dst, |client, there| client.symlink(target, there))
    }

    fn set_dir_metadata(&self, dir: &Path, meta: &Meta) -> io::Result<()> {
        self.finish(dir, meta, 0o755)
    }
}
