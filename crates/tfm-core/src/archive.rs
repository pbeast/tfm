//! Reading ZIP files. Paths are relative to the top of the archive.
//!
//! Archives come from anywhere, so nothing in them is trusted: names can't lead out of the
//! archive, links can't lead out of what is being copied, and no file may get larger than announced.

use crate::apple_double::{self, Attributes};
use crate::files::{FileKind, Listing, Meta, ReadWith, Source, Stamp};
use crate::pack::{Encryption, Protection};
use crate::panel::{Entry, Kind};
use crate::platform::{CopyProgress, Platform};
use chrono::{Local, TimeZone};
use std::collections::HashMap;
use std::collections::hash_map::Entry as Slot;
use std::ffi::{OsStr, OsString};
use std::fs::{File, FileTimes, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};
use zip::read::ZipFile;
use zip::result::{ZipError, ZipResult};
use zip::{ExtraField, System, ZipArchive, ZipReadOptions};

/// Longer names and deeper folders are no use on any disk, but could fill the memory.
const MAX_NAME: usize = 4096;
const MAX_DEPTH: usize = 256;
const MAX_LINK: u64 = 4096;
/// As many links are followed as macOS does.
const MAX_LINKS_FOLLOWED: usize = 32;
/// A larger file isn't read completely just to check the password.
const MAX_CHECK: u64 = 16 * 1024 * 1024;
const COPY_BLOCK: usize = 128 * 1024;

const TYPE: u32 = 0o170_000;
const TYPE_DIR: u32 = 0o040_000;
const TYPE_FILE: u32 = 0o100_000;
const TYPE_LINK: u32 = 0o120_000;

/// Reads a shared file from a position of its own, so that several threads can use the archive.
pub(crate) struct Reader {
    file: Arc<File>,
    len: u64,
    pos: u64,
    block: Vec<u8>,
    block_start: u64,
}

impl Reader {
    const BLOCK: usize = 32 * 1024;

    fn new(file: File) -> io::Result<Reader> {
        let len = file.metadata()?.len();
        Ok(Reader { file: Arc::new(file), len, pos: 0, block: Vec::new(), block_start: 0 })
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        #[cfg(unix)]
        return std::os::unix::fs::FileExt::read_at(&*self.file, buf, offset);
        #[cfg(windows)]
        return std::os::windows::fs::FileExt::seek_read(&*self.file, buf, offset);
    }
}

impl Clone for Reader {
    fn clone(&self) -> Reader {
        let file = self.file.clone();
        Reader { file, len: self.len, pos: 0, block: Vec::new(), block_start: 0 }
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let cached = |r: &Reader| {
            let start = usize::try_from(r.pos.checked_sub(r.block_start)?).ok()?;
            (start < r.block.len()).then_some(start)
        };
        if cached(self).is_none() {
            if buf.len() >= Self::BLOCK {
                let n = self.read_at(buf, self.pos)?;
                self.pos += n as u64;
                return Ok(n);
            }
            let mut block = std::mem::take(&mut self.block);
            block.resize(Self::BLOCK, 0);
            let n = self.read_at(&mut block, self.pos)?;
            block.truncate(n);
            self.block = block;
            self.block_start = self.pos;
        }
        let Some(start) = cached(self) else { return Ok(0) };
        let n = buf.len().min(self.block.len() - start);
        buf[..n].copy_from_slice(&self.block[start..start + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.len.checked_add_signed(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
        };
        self.pos = pos.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

/// Stops a file that unpacks to more than the archive announced.
struct Limited<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Limited<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.left = self.left.checked_sub(n as u64).ok_or_else(|| {
            let text = "This file is larger than the ZIP file says, so it was stopped.";
            io::Error::new(io::ErrorKind::InvalidData, text)
        })?;
        Ok(n)
    }
}

struct Node {
    kind: FileKind,
    size: u64,
    modified: Option<SystemTime>,
    /// Permissions, if the archive has them.
    mode: Option<u32>,
    /// Position in the archive; `None` for a folder that only the names of others mention.
    index: Option<usize>,
    children: Vec<OsString>,
    /// Where a link leads, if that can be read without a password.
    target: Option<PathBuf>,
}

impl Node {
    fn dir() -> Node {
        Node {
            kind: FileKind::Dir,
            size: 0,
            modified: None,
            mode: None,
            index: None,
            children: Vec::new(),
            target: None,
        }
    }

    fn meta(&self) -> Meta {
        let Node { kind, size, modified, mode, .. } = *self;
        Meta { kind, size, modified, offline: false, mode }
    }
}

/// An entry as it is in the archive, which may be hidden by another one with the same path.
#[derive(Debug, Clone)]
pub struct Stored {
    pub index: usize,
    /// `None` if the name is unsafe.
    pub path: Option<PathBuf>,
    pub is_dir: bool,
    pub packed_size: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Unlock {
    Done,
    WrongPassword,
}

pub struct Archive {
    path: PathBuf,
    platform: Arc<dyn Platform>,
    stamp: Stamp,
    zip: ZipArchive<Reader>,
    nodes: HashMap<PathBuf, Node>,
    /// Entries left out because their names are unsafe or contradict others.
    pub refused: usize,
    /// The smallest encrypted entry, to check a password with.
    encrypted: Option<usize>,
    password: Mutex<Option<String>>,
}

fn explain(e: ZipError) -> io::Error {
    let invalid = |text: String| io::Error::new(io::ErrorKind::InvalidData, text);
    match e {
        ZipError::Io(e) => e,
        ZipError::InvalidPassword => io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The password of this ZIP file doesn't fit this file.",
        ),
        ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => io::Error::new(
            io::ErrorKind::PermissionDenied,
            "This file is protected by a password. Leave the ZIP file and enter it again to type it.",
        ),
        ZipError::InvalidArchive(why) => {
            invalid(format!("This isn't a ZIP file, or it is damaged ({why})."))
        }
        ZipError::CompressionMethodNotSupported(id) => {
            invalid(format!("tfm doesn't know how this file is compressed (method {id})."))
        }
        ZipError::UnsupportedArchive(why) => {
            invalid(format!("tfm can't read this kind of ZIP file ({why})."))
        }
        e => invalid(e.to_string()),
    }
}

/// The parts of a name in an archive, or `None` if it isn't safe.
fn parts(name: &str) -> Option<Vec<&str>> {
    if name.len() > MAX_NAME {
        return None;
    }
    let mut parts = Vec::new();
    // Some Windows programs write backslashes.
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return None,
            // On Windows a colon would mean a drive or a hidden stream.
            p if p.contains('\0') || (cfg!(windows) && p.contains(':')) => return None,
            p => parts.push(p),
        }
    }
    (parts.len() <= MAX_DEPTH).then_some(parts)
}

/// Whether tfm shows an entry with this name, and under the same one.
pub(crate) fn is_safe_name(name: &str) -> bool {
    parts(name).is_some_and(|parts| parts.join("/") == name)
}

/// ZIP files store the local time, without saying where.
fn local_time(t: zip::DateTime) -> Option<SystemTime> {
    let (year, month, day) = (t.year().into(), t.month().into(), t.day().into());
    let (hour, minute, second) = (t.hour().into(), t.minute().into(), t.second().into());
    let time = Local.with_ymd_and_hms(year, month, day, hour, minute, second).earliest()?;
    Some(time.into())
}

impl Archive {
    pub fn stamp_of(path: &Path) -> Stamp {
        path.metadata().map_or((0, None), |m| (m.len(), m.modified().ok()))
    }

    pub fn open(path: &Path, platform: Arc<dyn Platform>) -> io::Result<Archive> {
        // Before reading, so that a change in the meantime is noticed.
        let stamp = Self::stamp_of(path);
        let zip = ZipArchive::new(Reader::new(File::open(path)?)?).map_err(explain)?;
        let mut archive = Archive {
            path: path.to_path_buf(),
            platform,
            stamp,
            zip,
            nodes: HashMap::from([(PathBuf::new(), Node::dir())]),
            refused: 0,
            encrypted: None,
            password: Mutex::new(None),
        };
        archive.index()?;
        Ok(archive)
    }

    fn index(&mut self) -> io::Result<()> {
        let zip = self.zip.clone();
        let mut smallest = u64::MAX;
        for index in 0..zip.len() {
            let entry = zip.by_index_data(index).map_err(explain)?;
            let name = entry.name().map_err(explain)?;
            // From MS-DOS there are no permissions, and the crate makes some up.
            let mode = entry.unix_mode().filter(|_| entry.system() != System::Dos);
            let kind = match mode.map_or(0, |m| m & TYPE) {
                _ if name.ends_with(['/', '\\']) || entry.is_dir() => FileKind::Dir,
                TYPE_DIR => FileKind::Dir,
                TYPE_LINK => FileKind::Link,
                0 | TYPE_FILE => FileKind::File,
                _ => FileKind::Special,
            };
            if entry.encrypted() && kind != FileKind::Dir {
                // An empty file says little about the password.
                let size = if entry.size() == 0 { u64::MAX - 1 } else { entry.size() };
                if size < smallest {
                    smallest = size;
                    self.encrypted = Some(index);
                }
            }
            let mut node = Node {
                kind,
                size: if kind == FileKind::Dir { 0 } else { entry.size() },
                modified: entry.last_modified().and_then(local_time),
                // Some programs leave the permissions empty.
                mode: mode.map(|m| m & 0o777).filter(|&m| m != 0),
                index: Some(index),
                children: Vec::new(),
                target: None,
            };
            if kind == FileKind::Link && !entry.encrypted() {
                node.target = self.read_link(index).ok();
            }
            match parts(&name) {
                Some(parts) => self.insert(&parts, node),
                None => self.refused += 1,
            }
        }
        Ok(())
    }

    fn insert(&mut self, parts: &[&str], node: Node) {
        let Some((_, folders)) = parts.split_last() else { return };
        let mut parent = PathBuf::new();
        for folder in folders {
            self.add(&parent, folder, Node::dir());
            parent.push(folder);
        }
        self.add(&parent, parts[parts.len() - 1], node);
    }

    fn add(&mut self, parent: &Path, name: &str, node: Node) {
        match self.nodes.entry(parent.join(name)) {
            Slot::Vacant(slot) => {
                slot.insert(node);
                if let Some(parent) = self.nodes.get_mut(parent) {
                    parent.children.push(name.into());
                }
            }
            Slot::Occupied(mut slot) => {
                let old = slot.get_mut();
                match (old.kind == FileKind::Dir, node.kind == FileKind::Dir) {
                    (true, true) if node.index.is_some() => {
                        let children = std::mem::take(&mut old.children);
                        *old = Node { children, ..node };
                    }
                    (true, true) => {}
                    // As other programs do, the last one counts.
                    (false, false) => *old = node,
                    // A name can't be both. The folder counts, because it has files.
                    (false, true) => {
                        *old = node;
                        self.refused += 1;
                    }
                    (true, false) => self.refused += 1,
                }
            }
        }
    }

    pub fn stamp(&self) -> Stamp {
        self.stamp
    }

    // --- Changing it ---

    /// Every entry, in the order of the archive.
    pub fn stored(&self) -> io::Result<Vec<Stored>> {
        let entry = |index| {
            let entry = self.zip.by_index_data(index).map_err(explain)?;
            let name = entry.name().map_err(explain)?;
            Ok(Stored {
                index,
                path: parts(&name).map(|parts| parts.iter().collect()),
                is_dir: name.ends_with(['/', '\\']) || entry.is_dir(),
                packed_size: entry.compressed_size(),
            })
        };
        (0..self.zip.len()).map(entry).collect()
    }

    /// Lets `f` have an entry as it is stored, neither decrypted nor unpacked.
    pub(crate) fn with_stored<T>(
        &self,
        index: usize,
        f: impl FnOnce(ZipFile<'_, Reader>) -> ZipResult<T>,
    ) -> io::Result<T> {
        let mut zip = self.zip.clone();
        zip.by_index_raw(index).and_then(f).map_err(explain)
    }

    pub fn comment(&self) -> &[u8] {
        self.zip.comment()
    }

    /// Whether something else comes before the archive in the file, such as a program.
    pub fn has_prefix(&self) -> io::Result<bool> {
        // Some programs count it in the offsets, so look at the start of the file as well.
        let mut start = [0; 2];
        let read = self.zip.clone().into_inner().read_at(&mut start, 0)?;
        Ok(self.zip.offset() != 0 || start[..read] != *b"PK")
    }

    /// The flags of an entry, as they are stored.
    pub(crate) fn flags(&self, index: usize) -> io::Result<u16> {
        let place = self.zip.by_index_data(index).map_err(explain)?.central_header_start() + 8;
        let mut flags = [0; 2];
        match self.zip.clone().into_inner().read_at(&mut flags, place)? {
            2 => Ok(u16::from_le_bytes(flags)),
            _ => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }

    /// Where a folder really is, if there are links on the way.
    pub fn resolve(&self, dir: &Path) -> io::Result<PathBuf> {
        let (path, node) = self.locate(dir, true)?;
        if node.kind == FileKind::Dir { Ok(path) } else { Err(io::ErrorKind::NotADirectory.into()) }
    }

    /// What an entry is, without following links.
    pub(crate) fn meta(&self, path: &Path) -> Option<Meta> {
        self.nodes.get(path).map(Node::meta)
    }

    /// How new files are protected to match the others. `None` if nothing is encrypted.
    pub fn encryption(&self) -> Option<Encryption> {
        self.encrypted?;
        let mut zip = self.zip.clone();
        let aes = (0..zip.len()).any(|i| {
            let encrypted = zip.by_index_data(i).is_ok_and(|e| e.encrypted());
            encrypted && matches!(zip.get_aes_verification_key_and_salt(i), Ok(Some(_)))
        });
        Some(if aes { Encryption::Aes256 } else { Encryption::Legacy })
    }

    /// The same with the password, if it is known.
    pub fn protection(&self) -> Option<Protection> {
        let password = self.password()?;
        self.encryption().map(|method| Protection { method, password })
    }

    // --- Passwords ---

    fn password(&self) -> Option<String> {
        self.password.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn is_unlocked(&self) -> bool {
        self.encrypted.is_none() || self.password().is_some()
    }

    /// Checks a password and keeps it.
    pub fn unlock(&self, password: &str) -> io::Result<Unlock> {
        if let Some(index) = self.encrypted {
            let mut zip = self.zip.clone();
            match zip.by_index_decrypt(index, password.as_bytes()) {
                Err(ZipError::InvalidPassword) => return Ok(Unlock::WrongPassword),
                Err(ZipError::Io(e)) => return Err(e),
                // Another problem than the password, which reading the file will report.
                Err(_) => {}
                // The old encryption accepts one wrong password in 256, but then the content is
                // wrong as well.
                Ok(file) if file.size() <= MAX_CHECK => {
                    let mut content = Limited { left: file.size(), inner: file };
                    if io::copy(&mut content, &mut io::sink()).is_err() {
                        return Ok(Unlock::WrongPassword);
                    }
                }
                Ok(_) => {}
            }
        }
        *self.password.lock().unwrap_or_else(PoisonError::into_inner) = Some(password.into());
        Ok(Unlock::Done)
    }

    // --- Finding things ---

    /// Finds an entry, following links on the way there and optionally the last one.
    fn find(&self, path: &Path, follow: bool) -> io::Result<&Node> {
        self.locate(path, follow).map(|(_, node)| node)
    }

    fn locate(&self, path: &Path, follow: bool) -> io::Result<(PathBuf, &Node)> {
        // Links have nothing below them, so a path with one on the way isn't found here.
        if let Some(node) = self.nodes.get(path)
            && !(follow && node.kind == FileKind::Link)
        {
            return Ok((path.to_path_buf(), node));
        }
        let missing = || io::Error::from(io::ErrorKind::NotFound);
        let mut left: Vec<OsString> = path.iter().rev().map(OsStr::to_os_string).collect();
        let mut at = PathBuf::new();
        let mut followed = 0;
        while let Some(part) = left.pop() {
            if part == ".." {
                if !at.pop() {
                    return Err(missing());
                }
                continue;
            }
            at.push(&part);
            let node = self.nodes.get(&at).ok_or_else(missing)?;
            if node.kind == FileKind::Link && (follow || !left.is_empty()) {
                followed += 1;
                let target = node.target.as_ref().filter(|t| !t.has_root()).ok_or_else(missing)?;
                if followed > MAX_LINKS_FOLLOWED {
                    return Err(missing());
                }
                left.extend(target.iter().rev().filter(|p| *p != ".").map(OsStr::to_os_string));
                at.pop();
            }
        }
        let node = self.nodes.get(&at).ok_or_else(missing)?;
        Ok((at, node))
    }

    fn dir(&self, path: &Path) -> io::Result<&Node> {
        let node = self.find(path, true)?;
        if node.kind == FileKind::Dir { Ok(node) } else { Err(io::ErrorKind::NotADirectory.into()) }
    }

    /// Lets `f` read an entry, whose exact date comes along if the archive has it.
    fn with_entry<T>(
        &self,
        index: usize,
        f: impl FnOnce(&mut dyn Read, Option<SystemTime>) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut zip = self.zip.clone();
        let encrypted = zip.by_index_data(index).map_err(explain)?.encrypted();
        let password = self.password().filter(|_| encrypted);
        let options = ZipReadOptions::new().password(password.as_deref().map(str::as_bytes));
        let file = zip.by_index_with_options(index, options).map_err(explain)?;
        let modified = exact_time(&file);
        f(&mut Limited { left: file.size(), inner: file }, modified)
    }

    fn read_link(&self, index: usize) -> io::Result<PathBuf> {
        let mut target = String::new();
        self.with_entry(index, |r, _| r.take(MAX_LINK).read_to_string(&mut target))?;
        Ok(target.into())
    }

    /// The extended attributes that macOS has put into the archive for an item. Without them, or if
    /// they can't be read, the item is still of use.
    fn kept_attributes(&self, item: &Path) -> Attributes {
        let node = apple_double::place(item).and_then(|place| self.nodes.get(&place));
        let index = node
            .filter(|n| n.kind == FileKind::File && n.size <= apple_double::MAX_SIZE)
            .and_then(|n| n.index);
        let read = |index| {
            let mut data = Vec::new();
            self.with_entry(index, |r, _| r.read_to_end(&mut data)).ok()?;
            apple_double::read(&data)
        };
        index.and_then(read).unwrap_or_default()
    }

    /// Gives a copy the attributes, date and permissions, and the mark of files from the internet.
    fn finish(
        &self,
        item: &Path,
        dst: &Path,
        node: &Node,
        modified: Option<SystemTime>,
        always: u32,
    ) -> io::Result<()> {
        self.platform.mark_origin(&self.path, dst)?;
        // Before the permissions, which may not allow it.
        self.platform.set_attributes(dst, &self.kept_attributes(item));
        if let Some(time) = modified.or(node.modified) {
            open_for_dates(dst)?.set_times(FileTimes::new().set_modified(time))?;
        }
        #[cfg(unix)]
        if let Some(mode) = node.mode {
            use std::os::unix::fs::PermissionsExt;
            // The user has to be able to read what they copied.
            std::fs::set_permissions(dst, std::fs::Permissions::from_mode(mode | always))?;
        }
        #[cfg(not(unix))]
        let _ = always;
        Ok(())
    }
}

/// Opens a file or folder to change its dates.
fn open_for_dates(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(not(windows))]
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        // Folders can't be opened without it.
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        options.access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    }
    options.open(path)
}

fn exact_time<R: Read>(file: &ZipFile<R>) -> Option<SystemTime> {
    let seconds = file.extra_data_fields().find_map(|field| match field {
        ExtraField::ExtendedTimestamp(t) => t.mod_time(),
        _ => None,
    })?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds.into()))
}

/// Whether a link in the folder `from` stays inside `root` once it is copied. A ".." after a name
/// is refused as well, because the name could be another link.
fn stays_inside(target: &Path, from: &Path, root: &Path) -> bool {
    let mut depth = from.strip_prefix(root).map_or(0, |p| p.components().count());
    let mut named = false;
    target.components().all(|c| match c {
        Component::CurDir => true,
        Component::Normal(_) => {
            named = true;
            true
        }
        Component::ParentDir if !named && depth > 0 => {
            depth -= 1;
            true
        }
        _ => false,
    })
}

impl Source for Archive {
    fn list(&self, dir: &Path) -> io::Result<Listing> {
        let node = self.dir(dir)?;
        let entries = node.children.iter().filter_map(|name| {
            let path = dir.join(name);
            let node = self.find(&path, false).ok()?;
            let kind = match node.kind {
                FileKind::Dir => Kind::Dir,
                FileKind::File => Kind::File,
                FileKind::Special => Kind::Special,
                FileKind::Link => match self.find(&path, true) {
                    Ok(n) if n.kind == FileKind::Dir => Kind::LinkToDir,
                    Ok(_) => Kind::LinkToFile,
                    Err(_) => Kind::BrokenLink,
                },
            };
            Some(Entry {
                // macOS keeps Finder's information about the other files in "__MACOSX".
                hidden: name.as_encoded_bytes().starts_with(b".") || name == apple_double::FOLDER,
                executable: kind == Kind::File && node.mode.is_some_and(|m| m & 0o111 != 0),
                name: name.clone(),
                kind,
                size: node.size,
                modified: node.modified,
            })
        });
        Ok(Listing {
            entries: entries.collect(),
            stamp: self.stamp,
            marks_executables: true,
            refused: 0,
        })
    }

    fn names(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        Ok(self.dir(dir)?.children.clone())
    }

    fn stamp(&self, _dir: &Path) -> Stamp {
        Self::stamp_of(&self.path)
    }

    fn is_stale(&self, dir: &Path, listing: &Listing) -> bool {
        Source::stamp(self, dir) != listing.stamp
    }

    fn metadata(&self, path: &Path, follow: bool) -> io::Result<Meta> {
        self.find(path, follow).map(Node::meta)
    }

    fn attributes(&self, path: &Path) -> io::Result<Attributes> {
        self.locate(path, false).map(|(path, _)| self.kept_attributes(&path))
    }

    fn link_target(&self, path: &Path) -> io::Result<PathBuf> {
        let node = self.find(path, false)?;
        match (node.kind, node.index) {
            (FileKind::Link, Some(index)) => self.read_link(index),
            _ => Err(io::Error::new(io::ErrorKind::InvalidInput, "This isn't a link.")),
        }
    }

    fn read(&self, path: &Path, f: &mut ReadWith) -> io::Result<()> {
        let node = self.find(path, true)?;
        match (node.kind, node.index) {
            (FileKind::File, Some(index)) => self.with_entry(index, |r, _| f(r)),
            _ => Err(io::Error::new(io::ErrorKind::InvalidInput, "This isn't a file.")),
        }
    }

    fn copy_file(
        &self,
        path: &Path,
        root: &Path,
        dst: &Path,
        progress: &mut CopyProgress,
    ) -> io::Result<()> {
        let (item, node) = self.locate(path, false)?;
        let index = node.index.ok_or(io::ErrorKind::InvalidInput)?;
        if node.kind == FileKind::Link {
            let target = self.read_link(index)?;
            if !stays_inside(&target, path.parent().unwrap_or(Path::new("")), root) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "This link leads outside of what is being copied, to {}, so tfm doesn't copy it.",
                        crate::panel::display(target.as_os_str())
                    ),
                ));
            }
            #[cfg(unix)]
            return std::os::unix::fs::symlink(target, dst);
            #[cfg(not(unix))]
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "tfm can't copy links out of ZIP files on this system yet.",
            ));
        }
        self.with_entry(index, |from, modified| {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            if node.mode.is_some() {
                // Private until it gets its own permissions.
                std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            }
            let mut to = options.open(dst)?;
            let mut block = vec![0; COPY_BLOCK];
            let mut copied = 0;
            loop {
                let n = from.read(&mut block)?;
                if n == 0 {
                    break;
                }
                to.write_all(&block[..n])?;
                copied += n as u64;
                if !progress(copied) {
                    return Err(io::Error::other("cancelled"));
                }
            }
            drop(to);
            self.finish(&item, dst, node, modified, 0o400)
        })
    }

    fn copy_dir_metadata(&self, path: &Path, dst: &Path) -> io::Result<()> {
        let (item, node) = self.locate(path, false)?;
        // The new folder is private until now, and not every archive says what it should be.
        let node =
            &Node { mode: node.mode.or(Some(0o755)), modified: node.modified, ..Node::dir() };
        self.finish(&item, dst, node, None, 0o500)
    }
}
