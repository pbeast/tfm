//! Drives, copying, metadata and errors of Windows.

use super::{CopyProgress, Volume};
use std::ffi::{OsStr, c_void};
use std::fs::{self, File, FileTimes, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::NetworkManagement::WNet::WNetGetConnectionW;
use windows_sys::Win32::Storage::FileSystem::{
    COPY_FILE_FAIL_IF_EXISTS, CopyFileExW, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES, GetDiskFreeSpaceExW,
    GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW, GetVolumePathNameW,
    LPPROGRESS_ROUTINE_CALLBACK_REASON, SetFileAttributesW,
};
use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode};

/// The longest path Windows has, with the final zero.
const MAX_LONG_PATH: usize = 32768;

fn zero_ended(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// A path for the functions of Windows, which need a prefix for long ones.
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    const LONGEST_PLAIN: usize = 247;
    let path = std::path::absolute(path)?;
    let text = path.as_os_str();
    if text.encode_wide().count() <= LONGEST_PLAIN {
        return Ok(zero_ended(text));
    }
    let name: Vec<u16> = text.encode_wide().collect();
    let start = |s: &str| name.starts_with(&s.encode_utf16().collect::<Vec<_>>());
    let (prefix, skip) = if start(r"\\?\") || start(r"\\.\") {
        ("", 0)
    } else if start(r"\\") {
        (r"\\?\UNC\", 2)
    } else {
        (r"\\?\", 0)
    };
    Ok(prefix.encode_utf16().chain(name[skip..].iter().copied()).chain([0]).collect())
}

fn text_of(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

// --- Drives ---

enum Detail {
    Name(String),
    Space(u64, u64),
}

/// The drives, with what those say about themselves that answer in time.
pub fn volumes() -> io::Result<Vec<Volume>> {
    static WAITING: AtomicU32 = AtomicU32::new(0);
    // One bit for each letter.
    // SAFETY: the function has no parameters.
    let drives = unsafe { GetLogicalDrives() };
    if drives == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ask_all(drives, &WAITING, ask_drive))
}

/// Asks each drive on a thread of its own. `waiting` has the drives that a thread is still waiting
/// for, so that they don't get another one.
fn ask_all(
    drives: u32,
    waiting: &'static AtomicU32,
    ask: fn(char, &dyn Fn(Detail)),
) -> Vec<Volume> {
    const PATIENCE: Duration = Duration::from_millis(400);
    let mut volumes = Vec::new();
    let (send, receive) = mpsc::channel();
    for (letter, bit) in ('A'..='Z').zip((0..).map(|i| 1u32 << i)) {
        if drives & bit == 0 {
            continue;
        }
        let row = volumes.len();
        let path = PathBuf::from(format!("{letter}:\\"));
        volumes.push(Volume { name: format!("{letter}:"), path, space: None });
        if waiting.fetch_or(bit, Ordering::Relaxed) & bit != 0 {
            continue;
        }
        let send = send.clone();
        let started = std::thread::Builder::new().name("drive".into()).spawn(move || {
            ask(letter, &|detail| drop(send.send((row, detail))));
            waiting.fetch_and(!bit, Ordering::Relaxed);
        });
        if started.is_err() {
            waiting.fetch_and(!bit, Ordering::Relaxed);
        }
    }
    drop(send);
    let end = Instant::now() + PATIENCE;
    // Ends early when all threads are done.
    while let Ok((row, detail)) =
        receive.recv_timeout(end.saturating_duration_since(Instant::now()))
    {
        let volume: &mut Volume = &mut volumes[row];
        match detail {
            // The letter stays first, because it is also the key in the menu.
            Detail::Name(name) => volume.name = format!("{} {name}", volume.name),
            Detail::Space(free, total) => volume.space = Some((free, total)),
        }
    }
    volumes
}

/// Can take long for a network drive, and for a disk that has to start first.
fn ask_drive(letter: char, tell: &dyn Fn(Detail)) {
    const DRIVE_REMOTE: u32 = 4;
    let root = zero_ended(OsStr::new(&format!("{letter}:\\")));
    let mut name = [0u16; 1024];
    let mut length = name.len() as u32;
    // SAFETY: the strings end with a zero, the lengths are those of the buffers, and what isn't
    // asked for may be null.
    unsafe {
        // Without this, Windows may ask in a window to insert a disk.
        SetThreadErrorMode(SEM_FAILCRITICALERRORS, null_mut());
        let named = if GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE {
            // The address says more than the label, and is known without asking the server.
            let device = zero_ended(OsStr::new(&format!("{letter}:")));
            WNetGetConnectionW(device.as_ptr(), name.as_mut_ptr(), &mut length) == 0
        } else {
            GetVolumeInformationW(
                root.as_ptr(),
                name.as_mut_ptr(),
                length,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                0,
            ) != 0
        };
        let name = text_of(&name);
        if named && !name.trim().is_empty() {
            tell(Detail::Name(name));
        }
        let (mut free, mut total) = (0, 0);
        if GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut total, null_mut()) != 0 && total > 0 {
            tell(Detail::Space(free, total));
        }
    }
}

// --- Copying ---

struct Context<'a, 'b> {
    progress: &'a mut CopyProgress<'b>,
    copied: u64,
}

unsafe extern "system" fn on_progress(
    _size: i64,
    _transferred: i64,
    _stream_size: i64,
    stream_transferred: i64,
    stream: u32,
    _reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
    _src: HANDLE,
    _dst: HANDLE,
    context: *const c_void,
) -> u32 {
    const PROGRESS_CONTINUE: u32 = 0;
    const PROGRESS_CANCEL: u32 = 1;
    // SAFETY: Windows passes the context set in copy_file, which outlives the call.
    let context = unsafe { &mut *context.cast_mut().cast::<Context>() };
    // The first stream is the content. The others don't count in the size of the file.
    if stream == 1 {
        context.copied = stream_transferred as u64;
    }
    if (context.progress)(context.copied) { PROGRESS_CONTINUE } else { PROGRESS_CANCEL }
}

/// Copies a regular file. Windows also copies its attributes, the date and additional streams, and
/// removes an unfinished copy.
pub fn copy_file(src: &Path, dst: &Path, progress: &mut CopyProgress) -> io::Result<()> {
    let (src, dst) = (wide(src)?, wide(dst)?);
    let mut context = Context { progress, copied: 0 };
    // SAFETY: the strings end with a zero, and they and the context outlive the call.
    let copied = unsafe {
        CopyFileExW(
            src.as_ptr(),
            dst.as_ptr(),
            Some(on_progress),
            (&raw mut context).cast(),
            null_mut(),
            COPY_FILE_FAIL_IF_EXISTS,
        )
    };
    if copied == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

// --- Metadata ---

/// Those that users and programs set. The others describe how something is stored.
const COPIED_ATTRIBUTES: u32 = FILE_ATTRIBUTE_READONLY
    | FILE_ATTRIBUTE_HIDDEN
    | FILE_ATTRIBUTE_SYSTEM
    | FILE_ATTRIBUTE_ARCHIVE
    | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;

fn set_attributes(path: &Path, attributes: u32) -> io::Result<()> {
    let attributes = match attributes & COPIED_ATTRIBUTES {
        0 => FILE_ATTRIBUTE_NORMAL,
        some => some,
    };
    let path = wide(path)?;
    // SAFETY: the path ends with a zero.
    if unsafe { SetFileAttributesW(path.as_ptr(), attributes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn set_times(path: &Path, times: FileTimes) -> io::Result<()> {
    // Folders can't be opened without the flag.
    let mut options = OpenOptions::new();
    options.access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    options.open(path)?.set_times(times)
}

pub fn copy_dir_metadata(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = src.symlink_metadata()?;
    let times = FileTimes::new().set_modified(meta.modified()?).set_created(meta.created()?);
    set_times(dst, times)?;
    set_attributes(dst, meta.file_attributes())
}

pub fn keep_metadata(old: &Path, new: &Path) -> io::Result<()> {
    let meta = old.symlink_metadata()?;
    mark_origin(old, new)?;
    set_times(new, FileTimes::new().set_created(meta.created()?))?;
    set_attributes(new, meta.file_attributes())
}

/// Removes an empty folder, also a read-only one. Windows refuses that, although the attribute
/// doesn't protect folders: Windows itself sets it on those with their own icon.
pub fn remove_dir(path: &Path) -> io::Result<()> {
    let result = fs::remove_dir(path);
    let denied = result.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied);
    let Some(meta) = denied.then(|| path.symlink_metadata().ok()).flatten() else {
        return result;
    };
    let attributes = meta.file_attributes();
    if !meta.is_dir() || attributes & FILE_ATTRIBUTE_READONLY == 0 {
        return result;
    }
    set_attributes(path, attributes & !FILE_ATTRIBUTE_READONLY)?;
    fs::remove_dir(path).inspect_err(|_| {
        let _ = set_attributes(path, attributes);
    })
}

/// Whether reading a file, or listing a folder, would download it.
pub fn is_offline(meta: &Metadata) -> bool {
    let signs = if meta.is_dir() {
        // The others can be set on a folder whose list of files is already here.
        FILE_ATTRIBUTE_RECALL_ON_OPEN
    } else {
        FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
            | FILE_ATTRIBUTE_OFFLINE
    };
    meta.file_attributes() & signs != 0
}

/// Copies the "from the internet" mark, which is an additional stream of the file.
pub fn mark_origin(archive: &Path, copy: &Path) -> io::Result<()> {
    const LONGEST: u64 = 64 * 1024;
    let meta = copy.symlink_metadata()?;
    // As in Explorer, only files have it.
    if !meta.is_file() {
        return Ok(());
    }
    let mut mark = Vec::new();
    // Usually there is none.
    let read = File::open(mark_of(archive)).and_then(|f| f.take(LONGEST).read_to_end(&mut mark));
    if read.is_err() || mark.is_empty() {
        return Ok(());
    }
    let attributes = meta.file_attributes();
    let read_only = attributes & FILE_ATTRIBUTE_READONLY != 0;
    if read_only {
        set_attributes(copy, attributes & !FILE_ATTRIBUTE_READONLY)?;
    }
    let written = fs::write(mark_of(copy), &mark);
    if read_only {
        set_attributes(copy, attributes)?;
    }
    match written {
        // Such as a USB stick with FAT. Explorer extracts files there without the mark, too.
        Err(_) if !stores_streams(copy) => Ok(()),
        other => other,
    }
}

fn mark_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(":Zone.Identifier");
    name.into()
}

/// Whether the volume of a file can store additional streams, also if that isn't known.
fn stores_streams(path: &Path) -> bool {
    const FILE_NAMED_STREAMS: u32 = 0x0004_0000;
    let Ok(path) = wide(path) else { return true };
    let mut root = vec![0u16; MAX_LONG_PATH];
    let mut flags = 0;
    // SAFETY: the strings end with a zero, the length is that of the buffer, and what isn't asked
    // for may be null.
    let known = unsafe {
        GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) != 0
            && GetVolumeInformationW(
                root.as_ptr(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                &mut flags,
                null_mut(),
                0,
            ) != 0
    };
    !known || flags & FILE_NAMED_STREAMS != 0
}

// --- Errors ---

/// Says what to do about an error, or `None` if Windows's own words have to do.
pub fn explain(path: &Path, error: &io::Error) -> Option<&'static str> {
    const FAT32_LIMIT: u64 = 4 << 30;
    let too_large = || path.metadata().is_ok_and(|m| m.is_file() && m.len() >= FAT32_LIMIT);
    // All of them, by number:
    // https://learn.microsoft.com/windows/win32/debug/system-error-codes
    Some(match error.raw_os_error()? {
        // ACCESS_DENIED
        5 => {
            "Windows didn't allow this. You may not have permission for this item, it may be read-only, \
             or a program is using it. If it belongs to Windows or to all users, start your terminal with \
             \"Run as administrator\"."
        }
        // WRITE_PROTECT
        19 => "The disk is write-protected.",
        // NOT_READY
        21 => "The drive isn't ready. Check that there is a disk in it.",
        // SHARING_VIOLATION, LOCK_VIOLATION, USER_MAPPED_FILE
        32 | 33 | 1224 => "Another program is using this item. Close it there, and try again.",
        // Windows also says this about disks with FAT32 that have enough space.
        39 | 112 if too_large() => {
            "There isn't enough free space on the disk, or the file is too large for it. Disks \
             formatted as FAT32 can't store files of 4 GB or more."
        }
        // HANDLE_DISK_FULL, DISK_FULL
        39 | 112 => "There isn't enough free space on the disk.",
        // REM_NOT_LIST, BAD_NETPATH, NETNAME_DELETED, BAD_NET_NAME, SEM_TIMEOUT,
        // CONNECTION_UNAVAIL, NETWORK_UNREACHABLE, HOST_UNREACHABLE
        51 | 53 | 64 | 67 | 121 | 1201 | 1231 | 1232 => {
            "The network folder can't be reached. Check the connection, and that the other \
             computer is on."
        }
        // INVALID_NAME
        123 => {
            "Windows can't use this name. These characters aren't allowed: \
             \\ / : * ? \" < > |"
        }
        // FILENAME_EXCED_RANGE
        206 => "The name or the path is too long for Windows.",
        // FILE_TOO_LARGE, FILE_SYSTEM_LIMITATION
        223 | 665 => {
            "The file is too large for the file system of this disk. FAT32 can't store files of \
             4 GB or more."
        }
        // CLOUD_FILE_PROVIDER_NOT_RUNNING
        362 => {
            "This item is only in the cloud, and the program that downloads it, such as OneDrive, \
             isn't running. Start it, and try again."
        }
        // CLOUD_FILE_NETWORK_UNAVAILABLE
        388 => "This item is only in the cloud, and there is no connection to download it.",
        // DISK_QUOTA_EXCEEDED
        1295 => "Your storage quota on this disk is used up.",
        // PRIVILEGE_NOT_HELD
        1314 => {
            "Windows lets only administrators create links. Turn on Developer Mode in the Settings \
             of Windows, or start your terminal with \"Run as administrator\"."
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::native;
    use std::time::SystemTime;

    const MARK: &str = "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.com/a.zip\r\n";

    fn attributes(path: &Path) -> u32 {
        path.symlink_metadata().unwrap().file_attributes()
    }

    fn some_time() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000)
    }

    #[test]
    fn drives_have_their_letter_first_and_the_system_one_has_its_space() {
        let volumes = volumes().unwrap();
        for v in &volumes {
            assert!(v.path.to_string_lossy().starts_with(&v.name[..2]), "{v:?}");
        }
        let system = PathBuf::from(std::env::var("SystemDrive").unwrap() + "\\");
        let system = volumes.iter().find(|v| v.path == system).unwrap();
        let (free, total) = system.space.unwrap();
        assert!(0 < free && free < total);
    }

    #[test]
    fn a_drive_that_does_not_respond_is_listed_without_waiting_for_it() {
        static WAITING: AtomicU32 = AtomicU32::new(0);
        static ASKED: AtomicU32 = AtomicU32::new(0);
        fn ask(letter: char, tell: &dyn Fn(Detail)) {
            tell(Detail::Name("name".into()));
            if letter == 'B' {
                ASKED.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(Duration::from_secs(60));
            }
            tell(Detail::Space(1, 2));
        }
        let start = Instant::now();
        let volumes = ask_all(0b111, &WAITING, ask);
        assert!(start.elapsed() < Duration::from_secs(10));
        let names: Vec<_> = volumes.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["A: name", "B: name", "C: name"]);
        let spaces: Vec<_> = volumes.iter().map(|v| v.space).collect();
        assert_eq!(spaces, [Some((1, 2)), None, Some((1, 2))]);

        // Opening the menu again doesn't add to the threads that wait.
        assert_eq!(ask_all(0b010, &WAITING, ask)[0].name, "B:");
        assert_eq!(ASKED.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_copy_has_the_date_attributes_and_streams_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let [a, b] = ["a.txt", "b.txt"].map(|n| dir.path().join(n));
        fs::write(&a, "content").unwrap();
        fs::write(mark_of(&a), MARK).unwrap();
        set_times(&a, FileTimes::new().set_modified(some_time())).unwrap();
        set_attributes(&a, FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN).unwrap();
        let mut reported = Vec::new();
        copy_file(&a, &b, &mut |n| {
            reported.push(n);
            true
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&b).unwrap(), "content");
        assert_eq!(fs::read_to_string(mark_of(&b)).unwrap(), MARK);
        assert_eq!(b.metadata().unwrap().modified().unwrap(), some_time());
        assert_ne!(attributes(&b) & FILE_ATTRIBUTE_READONLY, 0);
        assert_ne!(attributes(&b) & FILE_ATTRIBUTE_HIDDEN, 0);
        // The streams don't count, or the progress would be over 100%.
        assert_eq!(reported.last(), Some(&7));
        for file in [&a, &b] {
            set_attributes(file, 0).unwrap();
        }
    }

    #[test]
    fn a_large_copy_reports_its_progress_and_can_be_cancelled() {
        const SIZE: u64 = 64 << 20;
        let dir = tempfile::tempdir().unwrap();
        let [a, b] = ["a", "b"].map(|n| dir.path().join(n));
        File::create(&a).unwrap().set_len(SIZE).unwrap();
        let mut partly = 0;
        let mut last = 0;
        copy_file(&a, &b, &mut |n| {
            assert!(last <= n && n <= SIZE);
            last = n;
            partly += usize::from(0 < n && n < SIZE);
            true
        })
        .unwrap();
        assert!(partly > 1);
        assert_eq!(last, SIZE);
        fs::remove_file(&b).unwrap();

        copy_file(&a, &b, &mut |n| {
            last = n;
            n == 0
        })
        .unwrap_err();
        assert!(last < SIZE);
        assert!(!b.exists());
    }

    #[test]
    fn a_copy_never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let [a, b] = ["a", "b"].map(|n| dir.path().join(n));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        let e = copy_file(&a, &b, &mut |_| true).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
    }

    #[test]
    fn long_paths_work() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("a".repeat(150)).join("b".repeat(150));
        let copy = folder.with_file_name("c".repeat(150));
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir(&copy).unwrap();
        let [a, b] = [folder.join("a.txt"), copy.join("a.txt")];
        fs::write(&a, "a").unwrap();
        fs::write(mark_of(&a), MARK).unwrap();
        copy_file(&a, &b, &mut |_| true).unwrap();
        mark_origin(&a, &b).unwrap();
        set_attributes(&folder, FILE_ATTRIBUTE_HIDDEN).unwrap();
        copy_dir_metadata(&folder, &copy).unwrap();
        assert_eq!(fs::read_to_string(&b).unwrap(), "a");
        assert_ne!(attributes(&copy) & FILE_ATTRIBUTE_HIDDEN, 0);
    }

    #[test]
    fn paths_get_the_prefix_only_when_long() {
        let long = "x".repeat(300);
        for (path, expected) in [
            (r"C:\a".to_string(), r"C:\a".to_string()),
            (format!(r"C:\{long}"), format!(r"\\?\C:\{long}")),
            (format!(r"\\server\share\{long}"), format!(r"\\?\UNC\server\share\{long}")),
            (format!(r"\\?\C:\{long}"), format!(r"\\?\C:\{long}")),
        ] {
            assert_eq!(text_of(&wide(Path::new(&path)).unwrap()), expected);
        }
    }

    #[test]
    fn a_copied_folder_has_the_dates_and_attributes() {
        let dir = tempfile::tempdir().unwrap();
        let [a, b] = ["a", "b"].map(|n| dir.path().join(n));
        for folder in [&a, &b] {
            fs::create_dir(folder).unwrap();
        }
        let created = some_time() - Duration::from_secs(1000);
        set_times(&a, FileTimes::new().set_modified(some_time()).set_created(created)).unwrap();
        // Read-only is what makes Explorer show a folder's own icon.
        set_attributes(&a, FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN).unwrap();
        copy_dir_metadata(&a, &b).unwrap();
        let meta = b.metadata().unwrap();
        assert_eq!(meta.modified().unwrap(), some_time());
        assert_eq!(meta.created().unwrap(), created);
        let both = FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN;
        assert_eq!(meta.file_attributes() & both, both);
        for folder in [&a, &b] {
            set_attributes(folder, 0).unwrap();
        }
    }

    #[test]
    fn read_only_folders_can_be_removed_unless_something_is_inside() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("a");
        let file = folder.join("a.txt");
        fs::create_dir(&folder).unwrap();
        fs::write(&file, "a").unwrap();
        set_attributes(&folder, FILE_ATTRIBUTE_READONLY).unwrap();
        remove_dir(&folder).unwrap_err();
        assert_eq!(fs::read_to_string(&file).unwrap(), "a");
        assert_ne!(attributes(&folder) & FILE_ATTRIBUTE_READONLY, 0);
        fs::remove_file(&file).unwrap();
        remove_dir(&folder).unwrap();
        assert!(!folder.exists());
    }

    #[test]
    fn extracted_files_get_the_mark_of_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let [archive, file, folder] = ["a.zip", "a.txt", "folder"].map(|n| dir.path().join(n));
        fs::write(&archive, "").unwrap();
        fs::write(&file, "a").unwrap();
        fs::create_dir(&folder).unwrap();
        mark_origin(&archive, &file).unwrap();
        assert!(!mark_of(&file).exists());

        fs::write(mark_of(&archive), MARK).unwrap();
        set_attributes(&file, FILE_ATTRIBUTE_READONLY).unwrap();
        mark_origin(&archive, &file).unwrap();
        mark_origin(&archive, &folder).unwrap();
        assert_eq!(fs::read_to_string(mark_of(&file)).unwrap(), MARK);
        assert_eq!(fs::read_to_string(&file).unwrap(), "a");
        assert_ne!(attributes(&file) & FILE_ATTRIBUTE_READONLY, 0);
        assert!(!mark_of(&folder).exists());
        set_attributes(&file, 0).unwrap();
    }

    /// Otherwise adding a file to a downloaded archive would make its content look safe.
    #[test]
    fn a_changed_archive_keeps_its_mark_and_attributes() {
        let dir = tempfile::tempdir().unwrap();
        let [old, new] = ["old", "new"].map(|n| dir.path().join(n));
        fs::write(&old, "old").unwrap();
        fs::write(&new, "new").unwrap();
        fs::write(mark_of(&old), MARK).unwrap();
        set_attributes(&old, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_READONLY).unwrap();
        keep_metadata(&old, &new).unwrap();
        assert_eq!(fs::read_to_string(&new).unwrap(), "new");
        assert_eq!(fs::read_to_string(mark_of(&new)).unwrap(), MARK);
        let both = FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN;
        assert_eq!(attributes(&new) & both, both);
        for file in [&old, &new] {
            set_attributes(file, 0).unwrap();
        }
    }

    #[test]
    fn files_that_are_elsewhere_are_offline() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        fs::write(&file, "a").unwrap();
        assert!(!is_offline(&file.metadata().unwrap()));
        assert!(!is_offline(&dir.path().metadata().unwrap()));
        // The only one of these attributes that a program can simply set.
        let path = wide(&file).unwrap();
        // SAFETY: the path ends with a zero.
        assert_ne!(unsafe { SetFileAttributesW(path.as_ptr(), FILE_ATTRIBUTE_OFFLINE) }, 0);
        assert!(is_offline(&file.metadata().unwrap()));
    }

    #[test]
    fn errors_come_with_advice() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        fs::write(&file, "a").unwrap();
        let _open = OpenOptions::new().read(true).share_mode(0).open(&file).unwrap();
        let e = File::open(&file).unwrap_err();
        assert!(native().explain_error(&file, &e).contains("Another program is using this"));
        let full = io::Error::from_raw_os_error(112);
        assert!(!native().explain_error(&file, &full).contains("FAT32"));
        let own = io::Error::other("tfm's own words");
        assert_eq!(native().explain_error(&file, &own), "tfm's own words");
    }
}
