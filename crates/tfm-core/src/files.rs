//! Reading files wherever they are: on a disk or inside an archive.
//!
//! A place inside an archive is an ordinary path, such as `/x/photos.zip/2024/a.jpg`. Nothing on a
//! disk can be below a file, so such a path can't mean anything else. [`Files`] finds the
//! [`Source`] that a path belongs to; panels, previews and copying don't know the difference.

use crate::apple_double::Attributes;
use crate::archive::{Archive, Unlock};
use crate::panel::{Entry, Kind};
use crate::platform::{self, CopyProgress, Platform};
use crate::sftp::remote::RemoteFs;
use crate::sftp::{Remotes, address, disconnected_server};
use crate::store::{self, DiskStore, Store};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Dir,
    File,
    Link,
    /// Sockets, pipes, devices.
    Special,
}

#[derive(Debug, Clone, Copy)]
pub struct Meta {
    pub kind: FileKind,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Whether reading the content would download it.
    pub offline: bool,
    /// Unix permissions, where there are any.
    pub mode: Option<u32>,
}

impl Meta {
    pub fn is_dir(&self) -> bool {
        self.kind == FileKind::Dir
    }
}

/// Changes when a folder does: a size and a date.
pub type Stamp = (u64, Option<SystemTime>);

/// The contents of a folder.
#[derive(Default)]
pub struct Listing {
    pub entries: Vec<Entry>,
    pub stamp: Stamp,
    /// Whether the executable permission means anything here.
    pub marks_executables: bool,
    /// How many names are left out, because they are unsafe or not possible on this system.
    pub refused: usize,
}

/// Something that has files. Every method may be slow and may fail.
pub trait Source: Send + Sync {
    /// The entries of a folder, without "..".
    fn list(&self, dir: &Path) -> io::Result<Listing>;

    /// Only the names in a folder.
    fn names(&self, dir: &Path) -> io::Result<Vec<OsString>>;

    fn stamp(&self, dir: &Path) -> Stamp;

    /// Whether the folder or anything in it changed since it was listed.
    fn is_stale(&self, dir: &Path, listing: &Listing) -> bool;

    fn metadata(&self, path: &Path, follow: bool) -> io::Result<Meta>;

    /// The extended attributes of a file or folder that an archive should keep.
    fn attributes(&self, _path: &Path) -> io::Result<Attributes> {
        Ok(Attributes::new())
    }

    /// Where a link leads, as it is stored.
    fn link_target(&self, path: &Path) -> io::Result<PathBuf>;

    /// Lets `f` read a file from its start.
    fn read(&self, path: &Path, f: &mut ReadWith) -> io::Result<()>;

    /// Copies a file or a link (as a link) to a new file on the disk, with its metadata. `root` is
    /// the folder that the whole copy starts from.
    fn copy_file(
        &self,
        path: &Path,
        root: &Path,
        dst: &Path,
        progress: &mut CopyProgress,
    ) -> io::Result<()>;

    /// Gives a folder on the disk the metadata of this one.
    fn copy_dir_metadata(&self, path: &Path, dst: &Path) -> io::Result<()>;
}

pub type ReadWith<'a> = dyn FnMut(&mut dyn Read) -> io::Result<()> + 'a;

struct Disk(Arc<dyn Platform>);

impl Disk {
    fn meta(&self, m: &Metadata) -> Meta {
        let kind = if m.is_symlink() {
            FileKind::Link
        } else if m.is_dir() {
            FileKind::Dir
        } else if m.is_file() {
            FileKind::File
        } else {
            FileKind::Special
        };
        let offline = self.0.is_offline(m);
        #[cfg(unix)]
        let mode = Some(std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o7777);
        #[cfg(not(unix))]
        let mode = None;
        Meta { kind, size: m.len(), modified: m.modified().ok(), offline, mode }
    }
}

impl Source for Disk {
    fn list(&self, dir: &Path) -> io::Result<Listing> {
        let stamp = self.stamp(dir);
        let marks_executables = self.0.marks_executables(dir);
        let mut entries = Vec::new();
        for item in fs::read_dir(dir)? {
            let item = item?;
            // An entry can disappear between listing and reading it.
            let Ok(meta) = item.metadata() else { continue };
            let kind = match self.meta(&meta).kind {
                FileKind::Link => match fs::metadata(item.path()) {
                    Ok(m) if m.is_dir() => Kind::LinkToDir,
                    Ok(_) => Kind::LinkToFile,
                    Err(_) => Kind::BrokenLink,
                },
                FileKind::Dir => Kind::Dir,
                FileKind::File => Kind::File,
                FileKind::Special => Kind::Special,
            };
            let name = item.file_name();
            entries.push(Entry {
                hidden: self.0.is_hidden(&name, &meta),
                executable: marks_executables && self.0.is_executable(&name, &meta),
                size: if kind == Kind::Dir { 0 } else { meta.len() },
                modified: meta.modified().ok(),
                name,
                kind,
            });
        }
        Ok(Listing { entries, stamp, marks_executables, refused: 0 })
    }

    fn names(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        fs::read_dir(dir)?.map(|e| e.map(|e| e.file_name())).collect()
    }

    fn stamp(&self, dir: &Path) -> Stamp {
        (0, dir.metadata().and_then(|m| m.modified()).ok())
    }

    fn is_stale(&self, dir: &Path, listing: &Listing) -> bool {
        self.stamp(dir) != listing.stamp
            || listing.entries.iter().filter(|e| e.kind != Kind::Parent).any(|e| {
                dir.join(&e.name).symlink_metadata().is_ok_and(|m| {
                    let executable = listing.marks_executables && self.0.is_executable(&e.name, &m);
                    m.modified().ok() != e.modified
                        || (!m.is_dir() && m.len() != e.size)
                        || executable != e.executable
                })
            })
    }

    fn metadata(&self, path: &Path, follow: bool) -> io::Result<Meta> {
        let meta = if follow { path.metadata() } else { path.symlink_metadata() };
        meta.map(|m| self.meta(&m))
    }

    fn link_target(&self, path: &Path) -> io::Result<PathBuf> {
        fs::read_link(path)
    }

    fn read(&self, path: &Path, f: &mut ReadWith) -> io::Result<()> {
        f(&mut File::open(path)?)
    }

    fn attributes(&self, path: &Path) -> io::Result<Attributes> {
        self.0.attributes(path)
    }

    fn copy_file(
        &self,
        path: &Path,
        _root: &Path,
        dst: &Path,
        progress: &mut CopyProgress,
    ) -> io::Result<()> {
        self.0.copy_file(path, dst, progress)
    }

    fn copy_dir_metadata(&self, path: &Path, dst: &Path) -> io::Result<()> {
        self.0.copy_dir_metadata(path, dst)
    }
}

/// What happened when entering an archive.
#[derive(Debug, PartialEq, Eq)]
pub enum Entered {
    /// It can be read. Some entries are left out because their names are unsafe.
    Ready { refused: usize },
    NeedsPassword {
        /// Whether one was given, but didn't fit.
        wrong: bool,
    },
}

/// The right to change an archive, until it is dropped.
pub struct ArchiveLock {
    path: PathBuf,
    changing: Arc<Mutex<HashSet<PathBuf>>>,
}

impl Drop for ArchiveLock {
    fn drop(&mut self) {
        lock(&self.changing).remove(&self.path);
    }
}

/// Everything tfm can read. Cloning is cheap, and the clones share the open archives.
#[derive(Clone)]
pub struct Files {
    platform: Arc<dyn Platform>,
    disk: Arc<Disk>,
    archives: Arc<Mutex<HashMap<PathBuf, Arc<Archive>>>>,
    /// Kept only in memory, for as long as tfm runs.
    passwords: Arc<Mutex<HashMap<PathBuf, String>>>,
    /// The archives that operations are changing.
    changing: Arc<Mutex<HashSet<PathBuf>>>,
    remotes: Remotes,
}

impl From<Arc<dyn Platform>> for Files {
    fn from(platform: Arc<dyn Platform>) -> Files {
        let disk = Arc::new(Disk(platform.clone()));
        Files {
            platform,
            disk,
            archives: Arc::default(),
            passwords: Arc::default(),
            changing: Arc::default(),
            remotes: Remotes::default(),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub const NAME_EXISTS: &str = "This name already exists.";

/// The way from a folder to a path. Both must be full paths. `None` if they are on different drives.
fn relative(folder: &Path, path: &Path) -> Option<PathBuf> {
    let (mut from, mut to) = (folder.components().peekable(), path.components().peekable());
    while from.peek().is_some() && from.peek() == to.peek() {
        from.next();
        to.next();
    }
    // What is left begins with a drive if these differ.
    if !from.clone().chain(to.clone()).all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    let way: PathBuf = from.map(|_| Component::ParentDir).chain(to).collect();
    // The folder itself.
    Some(if way.as_os_str().is_empty() { ".".into() } else { way })
}

pub fn is_zip_name(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

impl Files {
    pub fn platform(&self) -> &Arc<dyn Platform> {
        &self.platform
    }

    /// The servers that tfm is connected to.
    pub fn remotes(&self) -> &Remotes {
        &self.remotes
    }

    fn remote(&self, path: &Path) -> Option<io::Result<Arc<RemoteFs>>> {
        let (server, _) = address::split(path)?;
        let disk = DiskStore(self.platform.clone());
        let connection = self.remotes.get(&server);
        Some(connection.map(|connection| Arc::new(RemoteFs { server, connection, disk })))
    }

    /// Splits a path into an archive and the place inside, which is empty for the archive itself.
    /// On a server, an archive is an ordinary file.
    pub fn archive_of(&self, path: &Path) -> Option<(PathBuf, PathBuf)> {
        if address::is_remote(path) {
            return None;
        }
        let mut archive = PathBuf::new();
        let mut parts = path.components();
        while let Some(part) = parts.next() {
            archive.push(part);
            // Only looks at the disk for names that could be one.
            if is_zip_name(&archive) && archive.metadata().is_ok_and(|m| m.is_file()) {
                return Some((archive, parts.as_path().to_path_buf()));
            }
        }
        None
    }

    /// Whether a path is a place inside an archive. The archive itself is an ordinary file.
    pub fn is_inside(&self, path: &Path) -> bool {
        self.archive_of(path).is_some_and(|(_, inner)| !inner.as_os_str().is_empty())
    }

    /// The archive that is open, if it is still the same file.
    fn opened(&self, path: &Path) -> Option<Arc<Archive>> {
        let archive = lock(&self.archives).get(path).cloned()?;
        (archive.stamp() == Archive::stamp_of(path)).then_some(archive)
    }

    /// Opens an archive without keeping it open.
    pub fn peek(&self, path: &Path) -> io::Result<Arc<Archive>> {
        if let Some(archive) = self.opened(path) {
            return Ok(archive);
        }
        let archive = Archive::open(path, self.platform.clone())?;
        let known = lock(&self.passwords).get(path).cloned();
        if let Some(password) = known {
            // It may be another archive now. If the password doesn't fit, this one stays locked.
            let _ = archive.unlock(&password);
        }
        Ok(Arc::new(archive))
    }

    fn archive(&self, path: &Path) -> io::Result<Arc<Archive>> {
        let archive = self.peek(path)?;
        lock(&self.archives).insert(path.to_path_buf(), archive.clone());
        Ok(archive)
    }

    /// Whether an archive can be entered without waiting and without asking for a password.
    pub fn is_ready(&self, archive: &Path) -> bool {
        self.opened(archive).is_some_and(|a| a.is_unlocked())
    }

    /// Reads the list of an archive and checks the password, which can take a while.
    pub fn enter(&self, path: &Path, password: Option<String>) -> io::Result<Entered> {
        let archive = self.archive(path)?;
        let ready = Ok(Entered::Ready { refused: archive.refused });
        if archive.is_unlocked() {
            return ready;
        }
        let known = lock(&self.passwords).get(path).cloned();
        let wrong = password.is_some();
        let Some(password) = password.or(known) else {
            return Ok(Entered::NeedsPassword { wrong });
        };
        match archive.unlock(&password)? {
            Unlock::Done => {
                lock(&self.passwords).insert(path.to_path_buf(), password);
                ready
            }
            Unlock::WrongPassword => Ok(Entered::NeedsPassword { wrong }),
        }
    }

    /// Returns `None` if another operation is changing the archive. Links have to be resolved.
    pub fn lock_archive(&self, path: &Path) -> Option<ArchiveLock> {
        let free = lock(&self.changing).insert(path.to_path_buf());
        free.then(|| ArchiveLock { path: path.to_path_buf(), changing: self.changing.clone() })
    }

    /// Reads the list of an archive again after a change, if it is open. `password` is that of new
    /// files in an archive that had none.
    pub fn refresh(&self, path: &Path, password: Option<String>) {
        if !lock(&self.archives).contains_key(path) {
            return;
        }
        if let Some(password) = password {
            lock(&self.passwords).insert(path.to_path_buf(), password);
        }
        // If this fails, the panel finds out.
        let _ = self.archive(path);
    }

    /// Closes the archives that none of these folders is in, so that their volumes can be ejected.
    pub fn close_unused(&self, folders: &[&Path]) {
        lock(&self.archives).retain(|path, _| folders.iter().any(|f| f.starts_with(path)));
    }

    /// The source of an item, and its path there. An archive itself is a file on the disk.
    fn item(&self, path: &Path) -> io::Result<(Arc<dyn Source>, PathBuf)> {
        if let Some(remote) = self.remote(path) {
            return Ok((remote?, path.to_path_buf()));
        }
        match self.archive_of(path) {
            Some((archive, inner)) if !inner.as_os_str().is_empty() => {
                Ok((self.archive(&archive)?, inner))
            }
            _ => Ok((self.disk.clone(), path.to_path_buf())),
        }
    }

    /// The source of a folder, and its path there. An archive itself is the folder at its top.
    fn folder(&self, path: &Path) -> io::Result<(Arc<dyn Source>, PathBuf)> {
        if let Some(remote) = self.remote(path) {
            return Ok((remote?, path.to_path_buf()));
        }
        match self.archive_of(path) {
            Some((archive, inner)) => Ok((self.archive(&archive)?, inner)),
            None => Ok((self.disk.clone(), path.to_path_buf())),
        }
    }

    // --- The same as in `Source`, for any path ---

    pub fn list(&self, dir: &Path) -> io::Result<Listing> {
        let (source, path) = self.folder(dir)?;
        source.list(&path)
    }

    /// The full paths of everything in a folder.
    pub fn children(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        let (source, path) = self.folder(dir)?;
        Ok(source.names(&path)?.into_iter().map(|n| dir.join(n)).collect())
    }

    pub fn stamp(&self, dir: &Path) -> Stamp {
        match self.archive_of(dir) {
            // Without opening it, because that may be what failed.
            Some((archive, _)) => Archive::stamp_of(&archive),
            None if address::is_remote(dir) => Stamp::default(),
            None => self.disk.stamp(dir),
        }
    }

    pub fn is_stale(&self, dir: &Path, listing: &Listing) -> bool {
        match self.archive_of(dir) {
            Some((archive, _)) => Archive::stamp_of(&archive) != listing.stamp,
            None => !address::is_remote(dir) && self.disk.is_stale(dir, listing),
        }
    }

    pub fn metadata(&self, path: &Path, follow: bool) -> io::Result<Meta> {
        let (source, path) = self.item(path)?;
        source.metadata(&path, follow)
    }

    pub fn attributes(&self, path: &Path) -> io::Result<Attributes> {
        let (source, path) = self.item(path)?;
        source.attributes(&path)
    }

    pub fn link_target(&self, path: &Path) -> io::Result<PathBuf> {
        let (source, path) = self.item(path)?;
        source.link_target(&path)
    }

    pub fn read(&self, path: &Path, f: &mut ReadWith) -> io::Result<()> {
        let (source, path) = self.item(path)?;
        source.read(&path, f)
    }

    pub fn copy_file(
        &self,
        path: &Path,
        root: &Path,
        dst: &Path,
        progress: &mut CopyProgress,
    ) -> io::Result<()> {
        if address::is_remote(dst) {
            return self.upload(path, root, dst, progress);
        }
        let (source, inner) = self.item(path)?;
        let root = match self.archive_of(root) {
            Some((_, root)) => root,
            None => root.to_path_buf(),
        };
        source.copy_file(&inner, &root, dst, progress)
    }

    /// Copies a file or a link to a server.
    fn upload(
        &self,
        path: &Path,
        root: &Path,
        dst: &Path,
        progress: &mut CopyProgress,
    ) -> io::Result<()> {
        let store = self.store(dst)?;
        let meta = self.metadata(path, false)?;
        if meta.kind != FileKind::Link {
            return self.read(path, &mut |from| store.write_new(dst, &meta, from, progress));
        }
        if !self.is_inside(path) {
            return store.write_link(dst, &self.link_target(path)?);
        }
        // Copying it to the disk checks whether it leads out of what is being copied.
        let dir = tempfile::Builder::new().prefix("tfm-").tempdir()?;
        let link = dir.path().join("link");
        self.copy_file(path, root, &link, progress)?;
        store.write_link(dst, &fs::read_link(link)?)
    }

    pub fn copy_dir_metadata(&self, path: &Path, dst: &Path) -> io::Result<()> {
        if address::is_remote(dst) {
            return self.store(dst)?.set_dir_metadata(dst, &self.metadata(path, false)?);
        }
        let (source, path) = self.item(path)?;
        source.copy_dir_metadata(&path, dst)
    }

    // --- The same as in `Store`, for any path that isn't inside an archive ---

    fn store(&self, path: &Path) -> io::Result<Arc<dyn Store>> {
        if let Some(remote) = self.remote(path) {
            return Ok(remote?);
        }
        Ok(Arc::new(DiskStore(self.platform.clone())))
    }

    /// Fails if the place of `path` can't have a file or folder with its name.
    pub fn check_name(&self, path: &Path) -> io::Result<()> {
        match path.file_name() {
            Some(name) if !address::is_remote(path) => store::check_name(name),
            _ => Ok(()),
        }
    }

    pub fn create_dirs(&self, dir: &Path) -> io::Result<()> {
        self.store(dir)?.create_dirs(dir)
    }

    pub fn create_private_dir(&self, dir: &Path) -> io::Result<()> {
        self.store(dir)?.create_private_dir(dir)
    }

    pub fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.store(path)?.remove_file(path)
    }

    pub fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.store(path)?.remove_dir(path)
    }

    /// Why there can't be a link at `link` that leads to `target`, going only by the two places.
    pub fn link_problem(&self, target: &Path, link: &Path) -> Option<&'static str> {
        if self.is_inside(target) || self.is_inside(link) {
            return Some("Links can't be created in ZIP files or lead into them.");
        }
        let same = self.same_place(target, link);
        (!same).then_some("A link can only lead to something on the same computer.")
    }

    /// Creates a symbolic link to `target`, with its full path or with the one from the link's
    /// folder, which must exist. Never replaces anything.
    pub fn create_link(&self, target: &Path, link: &Path, relative: bool) -> io::Result<()> {
        if let Some(problem) = self.link_problem(target, link) {
            return Err(io::Error::other(problem));
        }
        self.check_name(link)?;
        let exists = || io::Error::new(io::ErrorKind::AlreadyExists, NAME_EXISTS);
        // Servers don't say why they refuse it.
        if self.metadata(link, false).is_ok() {
            return Err(exists());
        }
        let path = match relative {
            true => self.relative_path(target, link)?,
            false => address::on_server(target).unwrap_or_else(|| target.to_path_buf()),
        };
        if address::is_remote(link) {
            return self.store(link)?.write_link(link, &path);
        }
        platform::create_link(&path, link, target.is_dir()).map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => exists(),
            _ => e,
        })
    }

    /// The way from the folder of `link` to `target`. The system follows it from the link's real
    /// folder, so links on the way to either of them have to be resolved.
    fn relative_path(&self, target: &Path, link: &Path) -> io::Result<PathBuf> {
        let real = |path: &Path| {
            let folder = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
            match address::split(path) {
                Some((server, _)) => {
                    let unusable = "The path has a name that isn't possible on this system.";
                    address::join(&server, &self.real(folder)?)
                        .ok_or_else(|| io::Error::other(unusable))
                }
                None => folder.canonicalize(),
            }
        };
        let name = target.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        relative(&real(link)?, &real(target)?.join(name)).ok_or_else(|| {
            io::Error::other("A relative path can't lead to another drive. Use the full path.")
        })
    }

    /// Fails with `CrossesDevices` if the file has to be copied instead.
    pub fn rename(&self, src: &Path, dst: &Path, replace: bool) -> io::Result<()> {
        if !self.same_place(src, dst) {
            return Err(io::ErrorKind::CrossesDevices.into());
        }
        self.store(dst)?.rename(src, dst, replace)
    }

    pub fn publish(&self, tmp: &Path, dst: &Path, replace: bool) -> io::Result<()> {
        self.store(dst)?.publish(tmp, dst, replace)
    }

    pub fn discard(&self, tmp: &Path) -> io::Result<()> {
        self.store(tmp)?.discard(tmp)
    }

    /// Whether both are on the disk or on the same server, so that a rename may be enough.
    pub fn same_place(&self, a: &Path, b: &Path) -> bool {
        address::split(a).map(|(server, _)| server) == address::split(b).map(|(server, _)| server)
    }

    /// Whether both paths lead to one account on one server, also under different names. Without a
    /// connection, or with other names for the address, this isn't known.
    fn same_account(&self, a: &Path, b: &Path) -> bool {
        let resolved = |path| Some(self.remote(path)?.ok()?.connection.resolved().clone());
        let (Some(a), Some(b)) = (resolved(a), resolved(b)) else { return false };
        a.user == b.user && a.host.eq_ignore_ascii_case(&b.host) && a.port == b.port
    }

    /// The path without links, as the computer that has it knows it.
    fn real(&self, path: &Path) -> io::Result<Vec<u8>> {
        match self.remote(path) {
            Some(remote) => {
                let (_, there) = address::split(path).ok_or(io::ErrorKind::InvalidInput)?;
                remote?.real_path(path, &there)
            }
            None => Ok(path.canonicalize()?.into_os_string().into_encoded_bytes()),
        }
    }

    /// Whether two paths are the same file (not following links). For different servers the answer
    /// is no, because it can't be known: see [`Files::shows`].
    pub fn same_file(&self, a: &Path, b: &Path) -> bool {
        if !address::is_remote(a) && !address::is_remote(b) {
            return self.platform.same_file(a, b);
        }
        let folder = |path: &Path| path.parent().and_then(|p| self.real(p).ok());
        self.same_account(a, b)
            && folder(a) == folder(b)
            && (a.file_name() == b.file_name() || self.is_other_case(a, b))
    }

    /// Whether `b` is the name of `a` in other capitals, on a server that doesn't tell them apart.
    /// `b` must have been found.
    pub(crate) fn is_other_case(&self, a: &Path, b: &Path) -> bool {
        self.same_place(a, b)
            && a.parent() == b.parent()
            && self.remote(a).is_some_and(|r| r.is_ok_and(|r| r.is_other_case(a, b)))
    }

    /// Whether a new item is also there in another place, which then is the same place under
    /// another name: a server can have several, or its files can be on this computer's disk.
    pub fn shows(&self, folder: &Path, new: &Path) -> io::Result<bool> {
        if self.same_place(folder, new) {
            return Ok(false);
        }
        match self.metadata(&folder.join(new.file_name().unwrap_or_default()), false) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            // Some servers don't say why. But not knowing must not count as a no.
            Err(e) if disconnected_server(&e).is_some() => Err(e),
            Err(e) => self.metadata(folder, false).map(|_| false).map_err(|_| e),
        }
    }

    /// Whether a new folder at `probe` is also in `folder`.
    fn shows_probe(&self, folder: &Path, probe: &Path) -> io::Result<bool> {
        self.create_private_dir(probe)?;
        let shown = self.shows(folder, probe);
        let _ = self.remove_dir(probe);
        shown
    }

    /// Whether two folders in different places are the same one, which only a new item in it shows.
    pub fn same_folder(&self, a: &Path, b: &Path) -> io::Result<bool> {
        self.shows_probe(a, &crate::ops::temporary_name(&b.join("x")))
    }

    /// Whether `path` is inside the folder `folder`. `path` itself needn't exist. Fails only if a
    /// connection is needed.
    pub fn contains(&self, folder: &Path, path: &Path) -> io::Result<bool> {
        if !address::is_remote(folder) && !address::is_remote(path) {
            return Ok(store::contains(folder, path));
        }
        let unknown = |e| if disconnected_server(&e).is_some() { Err(e) } else { Ok(false) };
        let Some(parent) = path.parent() else { return Ok(false) };
        let outer = match self.real(folder) {
            Ok(outer) => outer,
            Err(e) => return unknown(e),
        };
        let inner = match self.real(parent) {
            Ok(inner) => inner,
            Err(e) => return unknown(e),
        };
        let Some(rest) = inner.strip_prefix(&outer[..]) else { return Ok(false) };
        if !(rest.is_empty() || rest.starts_with(b"/") || outer.ends_with(b"/")) {
            return Ok(false);
        }
        if self.same_account(folder, path) {
            return Ok(true);
        }
        // The same path, but perhaps on another computer. A new folder shows whether it is.
        let mut place = folder.to_path_buf();
        place.extend(rest.split(|&b| b == b'/').filter_map(address::name));
        self.shows_probe(&place, &crate::ops::temporary_name(path)).or_else(unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_way_from_a_folder() {
        let way = |folder: &str, path: &str| {
            relative(Path::new(folder), Path::new(path)).map(|p| p.to_str().unwrap().to_owned())
        };
        let expect = |text: &str| Some(text.replace('/', std::path::MAIN_SEPARATOR_STR));
        assert_eq!(way("/a/b", "/a/b/x"), expect("x"));
        assert_eq!(way("/a/b", "/a/c/x"), expect("../c/x"));
        assert_eq!(way("/a/b", "/a/bc"), expect("../bc"));
        assert_eq!(way("/", "/a/x"), expect("a/x"));
        assert_eq!(way("/a/b", "/x"), expect("../../x"));
        assert_eq!(way("/a/b", "/a"), expect(".."));
        assert_eq!(way("/a/b", "/a/b"), expect("."));
        #[cfg(windows)]
        assert_eq!(way(r"C:\a", r"D:\x"), None);
    }
}
