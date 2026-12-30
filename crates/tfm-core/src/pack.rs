//! Writing ZIP files, one entry after the other.

use crate::files::Meta;
use crate::platform::CopyProgress;
use chrono::{Datelike, Local, TimeZone, Timelike};
use std::cell::RefCell;
use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::rc::Rc;
use std::time::SystemTime;
use zip::result::{ZipError, ZipResult};
use zip::unstable::write::FileOptionsExt;
use zip::write::{FullFileOptions, SimpleFileOptions};
use zip::{AesMode, ZipArchive, ZipWriter};

/// From here on, an entry gets the larger size fields, with some room for a file that grows.
const LARGE: u64 = 0xF000_0000;
const BLOCK: usize = 128 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Encryption {
    #[default]
    Aes256,
    /// The original encryption of ZIP files. Almost every program knows it, but it is weak.
    Legacy,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Protection {
    pub method: Encryption,
    pub password: String,
}

impl fmt::Debug for Protection {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Protection").field("method", &self.method).finish_non_exhaustive()
    }
}

/// The file that an archive is written to.
pub trait Store: Read + Write + Seek {
    fn truncate(&mut self, len: u64) -> io::Result<()>;

    /// Waits until everything is on the disk.
    fn sync(&mut self) -> io::Result<()>;
}

impl Store for File {
    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.set_len(len)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.sync_all()
    }
}

/// Decides what happens after a failed write, such as on a full disk: true tries it again, false
/// gives up the archive.
pub type OnError = Box<dyn FnMut(&io::Error) -> bool>;

/// Hides failed writes from the `zip` crate. After one, the crate can't continue, and may even drop
/// the entry before the one being written. So a write is tried until it works, or the archive is
/// given up, and then nothing is written any more.
struct Output<S> {
    store: S,
    pos: u64,
    len: u64,
    /// Where the store is, unless a failure left that open.
    at: Option<u64>,
    on_error: OnError,
    given_up: bool,
}

impl<S: Store> Output<S> {
    /// Repeats `f` until it works. Returns `None` if the archive is given up.
    fn insist<T>(&mut self, mut f: impl FnMut(&mut Self) -> io::Result<T>) -> Option<T> {
        while !self.given_up {
            match f(self) {
                Ok(value) => return Some(value),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.at = None;
                    self.given_up = !(self.on_error)(&e);
                }
            }
        }
        None
    }

    fn write(&mut self, buf: &[u8]) -> usize {
        let written = self.insist(|o| {
            if o.at != Some(o.pos) {
                o.store.seek(SeekFrom::Start(o.pos))?;
            }
            match o.store.write(buf)? {
                0 if !buf.is_empty() => Err(io::ErrorKind::WriteZero.into()),
                n => Ok(n),
            }
        });
        let n = written.unwrap_or(buf.len());
        self.pos += n as u64;
        self.len = self.len.max(self.pos);
        self.at = Some(self.pos);
        n
    }

    /// Cuts off everything after the current position.
    fn cut(&mut self) {
        let end = self.pos;
        self.insist(|o| o.store.truncate(end));
        self.len = end;
    }
}

/// What the `zip` crate writes to.
struct Handle<S>(Rc<RefCell<Output<S>>>);

impl<S: Store> Write for Handle<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(self.0.borrow_mut().write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<S: Store> Seek for Handle<S> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let mut output = self.0.borrow_mut();
        let pos = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => output.len.checked_add_signed(n),
            SeekFrom::Current(n) => output.pos.checked_add_signed(n),
        };
        output.pos = pos.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(output.pos)
    }
}

pub struct Packer<S: Store = File> {
    zip: ZipWriter<Handle<S>>,
    output: Rc<RefCell<Output<S>>>,
    protection: Option<Protection>,
    /// The name and size of every entry, to check the finished archive.
    entries: Vec<(String, u64)>,
    /// An entry was lost, so the archive is of no use.
    broken: bool,
}

fn explain(e: ZipError) -> io::Error {
    match e {
        ZipError::Io(e) => e,
        e => io::Error::other(e.to_string()),
    }
}

fn seconds(time: SystemTime) -> Option<i64> {
    time.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs().try_into().ok()
}

/// ZIP files store the local time, from 1980 to 2107.
fn local_time(time: SystemTime) -> Option<zip::DateTime> {
    let t = Local.timestamp_opt(seconds(time)?, 0).single()?;
    let year = t.year().try_into().ok()?;
    let (month, day) = (t.month() as u8, t.day() as u8);
    let (hour, minute, second) = (t.hour() as u8, t.minute() as u8, t.second() as u8);
    zip::DateTime::from_date_and_time(year, month, day, hour, minute, second).ok()
}

fn options<'k>(
    meta: &Meta,
    protection: Option<&'k Protection>,
) -> ZipResult<FullFileOptions<'k, 'static>> {
    let mut options = SimpleFileOptions::default().large_file(meta.size >= LARGE);
    if let Some(mode) = meta.mode {
        options = options.unix_permissions(mode & 0o777);
    }
    if let Some(time) = meta.modified.and_then(local_time) {
        options = options.last_modified_time(time);
    }
    let mut options: FullFileOptions<'k, 'static> = options.into_full_options();
    // The exact time in UTC, as other programs add it. The field has 31 bits for it.
    let exact = meta.modified.and_then(seconds).and_then(|s| i32::try_from(s).ok());
    if let Some(time) = exact {
        options = options.with_extended_timestamp(Some(time.unsigned_abs()), None, None)?;
    }
    match protection {
        None => Ok(options),
        Some(Protection { method: Encryption::Aes256, password }) => {
            Ok(options.with_aes_encryption(AesMode::Aes256, password))
        }
        Some(Protection { method: Encryption::Legacy, password }) => {
            options.with_deprecated_encryption(password.as_bytes())
        }
    }
}

fn incomplete() -> io::Error {
    io::Error::other("The ZIP file turned out incomplete, so it wasn't created.")
}

impl<S: Store> Packer<S> {
    /// Writes to an empty file, which it also has to be able to read.
    pub fn new(store: S, protection: Option<Protection>, on_error: OnError) -> Packer<S> {
        let output = Output { store, pos: 0, len: 0, at: Some(0), on_error, given_up: false };
        let output = Rc::new(RefCell::new(output));
        let zip = ZipWriter::new(Handle(output.clone()));
        Packer { zip, output, protection, entries: Vec::new(), broken: false }
    }

    pub fn add_dir(&mut self, name: &str, meta: &Meta) -> io::Result<()> {
        let options = options(meta, None).map_err(explain)?;
        let name = format!("{name}/");
        let result = self.zip.add_directory(name.as_str(), options);
        self.started(result)?;
        self.added(name, 0)
    }

    pub fn add_link(&mut self, name: &str, target: &Path, meta: &Meta) -> io::Result<()> {
        let target = target.to_str().ok_or_else(|| {
            let text = "This link leads to a name that isn't Unicode, which ZIP files can't store.";
            io::Error::new(io::ErrorKind::InvalidData, text)
        })?;
        let target = if cfg!(windows) { target.replace('\\', "/") } else { target.into() };
        // Archive Utility can't open an archive with a link that is encrypted with AES.
        let protection = self.protection.as_ref().filter(|p| p.method == Encryption::Legacy);
        let options = options(meta, protection).map_err(explain)?;
        let size = target.len() as u64;
        let result = self.zip.add_symlink(name, target, options);
        self.started(result)?;
        self.added(name.into(), size)
    }

    /// Adds a file. If that fails, or `progress` returns false, the archive stays without it.
    pub fn add_file(
        &mut self,
        name: &str,
        meta: &Meta,
        from: &mut dyn Read,
        progress: &mut CopyProgress,
    ) -> io::Result<()> {
        let options = options(meta, self.protection.as_ref()).map_err(explain)?;
        let result = self.zip.start_file(name, options);
        self.started(result)?;
        match self.write_content(from, progress) {
            Ok(size) => self.added(name.into(), size),
            Err(e) => {
                // The crate has already removed a file that got too large.
                if self.zip.is_writing_file()
                    && let Err(e) = self.zip.abort_file()
                {
                    self.broken = true;
                    return Err(explain(e));
                }
                self.output.borrow_mut().cut();
                Err(e)
            }
        }
    }

    fn write_content(
        &mut self,
        from: &mut dyn Read,
        progress: &mut CopyProgress,
    ) -> io::Result<u64> {
        let mut block = vec![0; BLOCK];
        let mut copied = 0;
        loop {
            let n = match from.read(&mut block) {
                Ok(0) => return Ok(copied),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            self.zip.write_all(&block[..n])?;
            copied += n as u64;
            if !progress(copied) {
                return Err(io::Error::other("cancelled"));
            }
        }
    }

    /// Checks whether an entry could be started. That also completes the one before, so if there
    /// still is an unfinished one, it is that one, and must not be removed.
    fn started(&mut self, result: ZipResult<()>) -> io::Result<()> {
        if self.broken {
            return Err(incomplete());
        }
        result.map_err(|e| {
            if self.zip.is_writing_file() {
                self.broken = true;
            } else {
                self.output.borrow_mut().cut();
            }
            explain(e)
        })
    }

    fn added(&mut self, name: String, size: u64) -> io::Result<()> {
        if self.output.borrow().given_up {
            return Err(incomplete());
        }
        self.entries.push((name, size));
        Ok(())
    }

    /// Completes the archive, waits until it is on the disk, and checks that everything is in it.
    pub fn finish(self) -> io::Result<()> {
        let Packer { zip, output, entries, broken, .. } = self;
        // Without the crate's own writer, nothing else is written.
        zip.finish().map_err(explain)?;
        let mut output = output.borrow_mut();
        output.cut();
        if broken || output.given_up {
            return Err(incomplete());
        }
        output.store.sync()?;
        output.store.rewind()?;
        let zip = ZipArchive::new(BufReader::new(&mut output.store)).map_err(explain)?;
        let mut complete = zip.len() == entries.len();
        for (i, (name, size)) in entries.iter().enumerate().take(zip.len()) {
            let entry = zip.by_index_data(i).map_err(explain)?;
            complete &= entry.name().map_err(explain)? == name.as_str() && entry.size() == *size;
        }
        if complete { Ok(()) } else { Err(incomplete()) }
    }
}

/// The name of an entry, or an error if other programs would read it as another name.
pub fn entry_name(path: &Path) -> io::Result<String> {
    let mut name = String::new();
    for part in path {
        let error = |text| io::Error::new(io::ErrorKind::InvalidInput, text);
        let part = part
            .to_str()
            .ok_or_else(|| error("This name isn't Unicode, which ZIP files can't store."))?;
        if part.contains('\\') {
            let text =
                "This name has a backslash, which many programs read as a folder in a ZIP file.";
            return Err(error(text));
        }
        if !name.is_empty() {
            name.push('/');
        }
        name.push_str(part);
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::FileKind;
    use std::cell::Cell;
    use std::io::Cursor;

    /// A full disk: writes past `room` fail.
    struct Small {
        content: Cursor<Vec<u8>>,
        room: Rc<Cell<u64>>,
    }

    impl Read for Small {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.content.read(buf)
        }
    }

    impl Write for Small {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let left = self.room.get().saturating_sub(self.content.position());
            if left == 0 {
                return Err(io::ErrorKind::StorageFull.into());
            }
            let n = buf.len().min(left as usize);
            self.content.write(&buf[..n])
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for Small {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.content.seek(to)
        }
    }

    impl Store for Small {
        fn truncate(&mut self, len: u64) -> io::Result<()> {
            self.content.get_mut().truncate(len as usize);
            Ok(())
        }

        fn sync(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Packs three files, a folder and a link with a disk that is full after `room` bytes. Returns
    /// how often it asked, and the result.
    fn pack(method: Option<Encryption>, room: u64, retry: bool) -> (u32, io::Result<()>) {
        let meta = |kind| Meta { kind, size: 5, modified: None, offline: false, mode: None };
        let protection = method.map(|method| Protection { method, password: "x".into() });
        let room = Rc::new(Cell::new(room));
        let asked = Rc::new(Cell::new(0));
        let (more, count) = (room.clone(), asked.clone());
        let on_error = move |_: &io::Error| {
            count.set(count.get() + 1);
            if retry {
                more.set(u64::MAX);
            }
            retry
        };
        let store = Small { content: Cursor::default(), room };
        let mut p = Packer::new(store, protection, Box::new(on_error));
        let mut all = || {
            for name in ["a", "b", "c"] {
                p.add_file(name, &meta(FileKind::File), &mut &b"hello"[..], &mut |_| true)?;
            }
            p.add_dir("d", &meta(FileKind::Dir))?;
            p.add_link("l", Path::new("a"), &meta(FileKind::Link))
        };
        let added = all();
        let finished = p.finish();
        (asked.get(), added.and(finished))
    }

    /// Tries a disk that gets full at every single byte, on several threads because deriving the
    /// keys for AES takes long.
    fn fill_at_every_byte(method: Option<Encryption>) {
        const THREADS: u64 = 8;
        std::thread::scope(|scope| {
            for first in 0..THREADS {
                scope.spawn(move || {
                    for room in (first..).step_by(THREADS as usize) {
                        // `finish` checks that everything is there.
                        let (asked, result) = pack(method, room, true);
                        assert!(result.is_ok(), "{room}: {result:?}");
                        if asked == 0 {
                            assert!(room > 300, "the disk was never full");
                            break;
                        }
                        assert_eq!(asked, 1, "{room}");
                        let (asked, result) = pack(method, room, false);
                        assert!(asked == 1 && result.is_err(), "{room}");
                    }
                });
            }
        });
    }

    #[test]
    fn a_full_disk_loses_nothing() {
        fill_at_every_byte(None);
    }

    #[test]
    fn a_full_disk_loses_nothing_with_aes() {
        fill_at_every_byte(Some(Encryption::Aes256));
    }

    #[test]
    fn a_full_disk_loses_nothing_with_legacy() {
        fill_at_every_byte(Some(Encryption::Legacy));
    }
}
