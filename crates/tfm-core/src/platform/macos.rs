use super::{CopyProgress, Platform, Volume, unix};
use crate::apple_double::{self, Attributes};
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL, NSPerformService};
use objc2_foundation::{NSFileManager, NSString, NSURL};
use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::fs::Metadata;
use std::io;
use std::os::macos::fs::MetadataExt;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;

pub struct MacOs;

// From <copyfile.h>.
type CopyState = *mut c_void;
type CopyCallback =
    extern "C" fn(c_int, c_int, CopyState, *const c_char, *const c_char, *mut c_void) -> c_int;

unsafe extern "C" {
    fn copyfile(from: *const c_char, to: *const c_char, state: CopyState, flags: u32) -> c_int;
    fn copyfile_state_alloc() -> CopyState;
    fn copyfile_state_free(state: CopyState) -> c_int;
    fn copyfile_state_set(state: CopyState, flag: u32, value: *const c_void) -> c_int;
    fn copyfile_state_get(state: CopyState, flag: u32, value: *mut c_void) -> c_int;
}

const COPYFILE_METADATA: u32 = 0b111; // ACL | STAT | XATTR
const COPYFILE_NOFOLLOW: u32 = (1 << 18) | (1 << 19);
const COPYFILE_CLONE: u32 = 1 << 24;
const COPYFILE_STATE_STATUS_CB: u32 = 6;
const COPYFILE_STATE_STATUS_CTX: u32 = 7;
const COPYFILE_STATE_COPIED: u32 = 8;
const COPYFILE_CONTINUE: c_int = 0;
const COPYFILE_QUIT: c_int = 2;

const LOCKED: u32 = libc::UF_IMMUTABLE | libc::SF_IMMUTABLE;

/// Calls `f` for the size, and again with a buffer. What it reads may grow in between.
fn read_sized(f: impl Fn(*mut u8, usize) -> isize) -> io::Result<Vec<u8>> {
    loop {
        let size = f(ptr::null_mut(), 0);
        let size = usize::try_from(size).map_err(|_| io::Error::last_os_error())?;
        if size == 0 {
            return Ok(Vec::new());
        }
        let mut buf = vec![0; size];
        match usize::try_from(f(buf.as_mut_ptr(), size)) {
            Ok(len) => {
                buf.truncate(len);
                return Ok(buf);
            }
            Err(_) => {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(libc::ERANGE) {
                    return Err(e);
                }
            }
        }
    }
}

struct State(CopyState);

impl Drop for State {
    fn drop(&mut self) {
        // SAFETY: the state came from copyfile_state_alloc and is freed once.
        unsafe { copyfile_state_free(self.0) };
    }
}

struct Context<'a, 'b> {
    progress: &'a mut CopyProgress<'b>,
}

extern "C" fn on_progress(
    _what: c_int,
    _stage: c_int,
    state: CopyState,
    _src: *const c_char,
    _dst: *const c_char,
    context: *mut c_void,
) -> c_int {
    let mut copied: libc::off_t = 0;
    // SAFETY: copyfile passes the state and the context set in copy_file, which outlive the call.
    let context = unsafe {
        copyfile_state_get(state, COPYFILE_STATE_COPIED, (&raw mut copied).cast());
        &mut *context.cast::<Context>()
    };
    if (context.progress)(copied as u64) { COPYFILE_CONTINUE } else { COPYFILE_QUIT }
}

fn cstr(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(io::Error::from)
}

fn check(result: c_int) -> io::Result<()> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn set_flags(path: &Path, flags: u32) -> io::Result<()> {
    let path = cstr(path)?;
    // SAFETY: the path is a valid C string.
    check(unsafe { libc::lchflags(path.as_ptr(), flags) })
}

fn flags(path: &Path) -> u32 {
    path.symlink_metadata().map_or(0, |m| m.st_flags())
}

/// The startup volume is mounted at "/", and its name is that of a link in /Volumes.
fn startup_volume_name() -> Option<String> {
    let links = std::fs::read_dir("/Volumes").ok()?.flatten();
    let mut links = links.filter(|l| std::fs::read_link(l.path()).is_ok_and(|t| t == *"/"));
    Some(links.next()?.file_name().to_string_lossy().into_owned())
}

impl Platform for MacOs {
    fn volumes(&self) -> io::Result<Vec<Volume>> {
        // MNT_NOWAIT returns what the system already knows, without asking any file server.
        // SAFETY: a null buffer only asks for the number of volumes.
        let count = unsafe { libc::getfsstat(ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        // Some room for volumes mounted in the meantime.
        let room = count as usize + 8;
        let mut list: Vec<libc::statfs> = Vec::with_capacity(room);
        let bytes = room * size_of::<libc::statfs>();
        // SAFETY: the buffer has room for `bytes`, and the system fills in the `count` first ones.
        unsafe {
            let count = libc::getfsstat(list.as_mut_ptr(), bytes as c_int, libc::MNT_NOWAIT);
            if count < 0 {
                return Err(io::Error::last_os_error());
            }
            list.set_len((count as usize).min(room));
        }
        let mut volumes: Vec<Volume> = list
            .iter()
            // Finder hides these as well.
            .filter(|v| v.f_flags & libc::MNT_DONTBROWSE as u32 == 0)
            .map(|v| {
                // SAFETY: the system ends the path with a zero.
                let path = unsafe { CStr::from_ptr(v.f_mntonname.as_ptr()) };
                let path = PathBuf::from(OsStr::from_bytes(path.to_bytes()));
                let name = match path.file_name() {
                    Some(name) => name.to_string_lossy().into_owned(),
                    None => startup_volume_name().unwrap_or_else(|| "/".into()),
                };
                let block = u64::from(v.f_bsize);
                let space = (v.f_blocks > 0).then(|| (v.f_bavail * block, v.f_blocks * block));
                Volume { name, path, space }
            })
            .collect();
        volumes.sort_by_key(|v| (v.path.parent().is_some(), v.name.to_lowercase()));
        Ok(volumes)
    }

    fn copy_file(&self, src: &Path, dst: &Path, progress: &mut CopyProgress) -> io::Result<()> {
        let (src, dst) = (cstr(src)?, cstr(dst)?);
        let mut context = Context { progress };
        // SAFETY: the strings, the state and the context all outlive the copyfile call, and the
        // callback has the signature <copyfile.h> asks for.
        unsafe {
            let state = State(copyfile_state_alloc());
            if state.0.is_null() {
                return Err(io::Error::last_os_error());
            }
            let callback: CopyCallback = on_progress;
            check(copyfile_state_set(
                state.0,
                COPYFILE_STATE_STATUS_CB,
                callback as *const c_void,
            ))?;
            check(copyfile_state_set(
                state.0,
                COPYFILE_STATE_STATUS_CTX,
                (&raw mut context).cast(),
            ))?;
            // CLONE falls back to a full copy, and implies "don't replace" and "don't follow links".
            check(copyfile(src.as_ptr(), dst.as_ptr(), state.0, COPYFILE_CLONE))
        }
    }

    fn copy_dir_metadata(&self, src: &Path, dst: &Path) -> io::Result<()> {
        let (src, dst) = (cstr(src)?, cstr(dst)?);
        // SAFETY: both paths are valid C strings, and a null state is allowed.
        check(unsafe {
            copyfile(
                src.as_ptr(),
                dst.as_ptr(),
                ptr::null_mut(),
                COPYFILE_METADATA | COPYFILE_NOFOLLOW,
            )
        })
    }

    fn keep_metadata(&self, old: &Path, new: &Path) -> io::Result<()> {
        self.copy_dir_metadata(old, new)?;
        // `copyfile` changes this one.
        self.mark_origin(old, new)?;
        let now = std::time::SystemTime::now();
        std::fs::File::options().write(true).open(new)?.set_modified(now)
    }

    fn attributes(&self, path: &Path) -> io::Result<Attributes> {
        let path = cstr(path)?;
        let names = read_sized(|buf, len| {
            // SAFETY: the path is a valid C string, and the buffer has the given size.
            unsafe { libc::listxattr(path.as_ptr(), buf.cast(), len, libc::XATTR_NOFOLLOW) }
        });
        let names = match names {
            Err(e) if e.raw_os_error() == Some(libc::ENOTSUP) => return Ok(Attributes::new()),
            names => names?,
        };
        let mut found = Attributes::new();
        let mut size = 0;
        for name in names.split(|b| *b == 0) {
            let Ok(name) = std::str::from_utf8(name) else { continue };
            if !apple_double::is_kept(name) {
                continue;
            }
            let c_name = CString::new(name)?;
            let get = |buf: *mut u8, len| {
                // SAFETY: as above, and the name is a valid C string.
                unsafe {
                    let (path, name) = (path.as_ptr(), c_name.as_ptr());
                    libc::getxattr(path, name, buf.cast(), len, 0, libc::XATTR_NOFOLLOW)
                }
            };
            let len = u64::try_from(get(ptr::null_mut(), 0)).unwrap_or(0);
            // Half, because the names and the list need room as well.
            if size + len > apple_double::MAX_SIZE / 2 {
                continue;
            }
            size += len;
            match read_sized(get) {
                Ok(value) => found.push((name.into(), value)),
                // Removed in the meantime.
                Err(e) if e.raw_os_error() == Some(libc::ENOATTR) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(found)
    }

    fn set_attributes(&self, copy: &Path, attributes: &Attributes) {
        let Ok(copy) = cstr(copy) else { return };
        for (name, value) in attributes {
            let Ok(name) = CString::new(&**name) else { continue };
            // SAFETY: the path and the name are valid C strings, and the value has the given size.
            // One that can't be stored is no reason to refuse the file.
            unsafe {
                let (path, name) = (copy.as_ptr(), name.as_ptr());
                let options = libc::XATTR_NOFOLLOW;
                libc::setxattr(path, name, value.as_ptr().cast(), value.len(), 0, options);
            }
        }
    }

    fn mark_origin(&self, archive: &Path, copy: &Path) -> io::Result<()> {
        const NAME: &CStr = c"com.apple.quarantine";
        let (archive, copy) = (cstr(archive)?, cstr(copy)?);
        let mut value = [0u8; 1024];
        // SAFETY: the paths and the name are valid C strings, and the buffer has the given size.
        let len = unsafe {
            libc::getxattr(
                archive.as_ptr(),
                NAME.as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
                0,
                0,
            )
        };
        // Usually there is no such mark.
        let Ok(len) = usize::try_from(len) else { return Ok(()) };
        // SAFETY: as above, and `len` bytes of the buffer are filled in.
        check(unsafe {
            libc::setxattr(
                copy.as_ptr(),
                NAME.as_ptr(),
                value.as_ptr().cast(),
                len,
                0,
                libc::XATTR_NOFOLLOW,
            )
        })
    }

    fn rename(&self, src: &Path, dst: &Path, replace: bool) -> io::Result<()> {
        if replace {
            return std::fs::rename(src, dst);
        }
        let (from, to) = (cstr(src)?, cstr(dst)?);
        // SAFETY: both paths are valid C strings.
        let result =
            check(unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) });
        match result {
            // FAT and some network volumes don't support an exclusive rename.
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL)) => {
                if dst.symlink_metadata().is_ok() {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                std::fs::rename(src, dst)
            }
            other => other,
        }
    }

    fn publish(&self, tmp: &Path, dst: &Path, replace: bool) -> io::Result<()> {
        let flags = flags(tmp);
        if flags & LOCKED == 0 {
            return self.rename(tmp, dst, replace);
        }
        // A locked file can't be renamed: unlock the copy, and lock it again in place.
        set_flags(tmp, flags & !LOCKED)?;
        self.rename(tmp, dst, replace)?;
        set_flags(dst, flags)
    }

    fn discard(&self, tmp: &Path) {
        let flags = flags(tmp);
        if flags & LOCKED != 0 {
            let _ = set_flags(tmp, flags & !LOCKED);
        }
        let _ = std::fs::remove_file(tmp);
    }

    fn trash(&self, path: &Path) -> io::Result<()> {
        let url = NSURL::from_file_path(path)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a valid file path"))?;
        NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error(&url, None).map_err(
            |e| {
                const NO_PERMISSION: isize = 513;
                const UNSUPPORTED: isize = 3328;
                let text = e.localizedDescription().to_string();
                match e.code() {
                    NO_PERMISSION => io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("{text} {FULL_DISK_ACCESS}"),
                    ),
                    UNSUPPORTED => io::Error::new(
                        io::ErrorKind::Unsupported,
                        "This volume has no Trash. Use Shift+F8 (or Ctrl+W) to delete permanently.",
                    ),
                    _ => io::Error::other(text),
                }
            },
        )
    }

    fn is_offline(&self, meta: &Metadata) -> bool {
        const SF_DATALESS: u32 = 0x4000_0000;
        meta.st_flags() & SF_DATALESS != 0
    }

    fn is_hidden(&self, name: &OsStr, meta: &Metadata) -> bool {
        name.as_bytes().starts_with(b".") || meta.st_flags() & libc::UF_HIDDEN != 0
    }

    fn same_file(&self, a: &Path, b: &Path) -> bool {
        unix::same_file(a, b)
    }

    fn is_program(&self, path: &Path) -> bool {
        unix::is_program(path)
    }

    fn is_executable(&self, _name: &OsStr, meta: &Metadata) -> bool {
        unix::is_executable(meta)
    }

    fn marks_executables(&self, folder: &Path) -> bool {
        let Ok(folder) = cstr(folder) else { return true };
        let mut about = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: the path is a valid C string, and the buffer has the size of the structure.
        if unsafe { libc::statfs(folder.as_ptr(), about.as_mut_ptr()) } != 0 {
            return true;
        }
        // SAFETY: after success the structure is filled in, and the system ends the name with a zero.
        let kind = unsafe { CStr::from_ptr((*about.as_ptr()).f_fstypename.as_ptr()) };
        !["msdos", "exfat", "ntfs", "smbfs", "webdav"]
            .iter()
            .any(|k| k.as_bytes() == kind.to_bytes())
    }

    fn explain_error(&self, path: &Path, error: &io::Error) -> String {
        const SF_RESTRICTED: u32 = 0x0008_0000;
        match error.raw_os_error() {
            // EPERM is macOS refusing by policy; ordinary permission problems are EACCES.
            Some(libc::EPERM) => {
                let parent = path.parent().map_or(0, flags);
                let all = flags(path) | parent;
                if all & SF_RESTRICTED != 0 {
                    "This item is protected by macOS (System Integrity Protection) \
                     and can't be changed."
                        .into()
                } else if all & LOCKED != 0 {
                    "The item or its folder is locked. Clear \"Locked\" in Finder's Get Info, \
                     or run: chflags nouchg <name>"
                        .into()
                } else {
                    format!("macOS didn't allow this. {FULL_DISK_ACCESS}")
                }
            }
            Some(libc::EACCES) => "You don't have permission for this item.".into(),
            Some(libc::ENOSPC) => "There isn't enough free space on the disk.".into(),
            Some(libc::EROFS) => "The volume is read-only.".into(),
            _ => error.to_string(),
        }
    }

    fn shell_command(&self, command: &str) -> Command {
        unix::shell_command(command)
    }

    fn editor_command(&self, file: &Path) -> Command {
        unix::editor_command(file)
    }

    fn open_command(&self, file: &Path) -> Command {
        let mut c = Command::new("/usr/bin/open");
        c.arg(file);
        c
    }

    /// Finder's Get Info window. Finder's service needs no permission, while asking Finder with
    /// AppleScript would need one for the terminal app.
    fn show_properties(&self, path: &Path) -> io::Result<()> {
        // Finder says nothing about a missing file.
        path.symlink_metadata()?;
        // Finder reads the pasteboard after this returns, so it has to stay. Using the same one
        // each time leaves only one behind.
        let name = NSString::from_str(&format!("tfm-properties-{}", std::process::id()));
        let pasteboard = NSPasteboard::pasteboardWithName(&name);
        pasteboard.clearContents();
        let url = NSURL::from_file_path(path)
            .and_then(|url| url.absoluteString())
            .ok_or_else(|| io::Error::other("Finder can't use this path."))?;
        // SAFETY: the type is a constant of AppKit.
        let written = pasteboard.setString_forType(&url, unsafe { NSPasteboardTypeFileURL });
        let service = NSString::from_str("Finder/Show Info");
        if written && NSPerformService(&service, Some(&pasteboard)) {
            Ok(())
        } else {
            Err(io::Error::other(
                "Finder didn't respond. This needs tfm to run in the session of the user \
                 logged in on the Mac's screen.",
            ))
        }
    }

    fn shift_held(&self) -> bool {
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            // Needs no permission, unlike reading other keys.
            safe fn CGEventSourceFlagsState(state: i32) -> u64;
        }
        const COMBINED_SESSION_STATE: i32 = 0;
        const SHIFT: u64 = 0x0002_0000;
        CGEventSourceFlagsState(COMBINED_SESSION_STATE) & SHIFT != 0
    }

    fn quote(&self, name: &str) -> String {
        unix::quote(name)
    }
}

const FULL_DISK_ACCESS: &str = "Your terminal app may need Full Disk Access: open System Settings > \
     Privacy & Security > Full Disk Access, turn it on for the terminal app, and restart that app.";

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn xattr(path: &Path, args: &[&str]) -> String {
        let out = Command::new("/usr/bin/xattr").args(args).arg(path).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn copy_keeps_tags_and_dates() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::write(&a, "data").unwrap();
        let tag = "com.apple.metadata:_kMDItemUserTags";
        let ok = Command::new("/usr/bin/xattr").args(["-w", tag, "Red"]).arg(&a).status();
        assert!(ok.unwrap().success());
        MacOs.copy_file(&a, &b, &mut |_| true).unwrap();
        assert_eq!(fs::read(&b).unwrap(), b"data");
        assert_eq!(xattr(&b, &["-p", tag]).trim(), "Red");
        assert_eq!(
            a.metadata().unwrap().modified().unwrap(),
            b.metadata().unwrap().modified().unwrap()
        );
    }

    #[test]
    fn locked_copy_is_published_locked() {
        let dir = tempfile::tempdir().unwrap();
        let [a, tmp, b] = ["a", "tmp", "b"].map(|n| dir.path().join(n));
        fs::write(&a, "data").unwrap();
        set_flags(&a, libc::UF_IMMUTABLE).unwrap();
        MacOs.copy_file(&a, &tmp, &mut |_| true).unwrap();
        set_flags(&tmp, libc::UF_IMMUTABLE).unwrap();
        let published = MacOs.publish(&tmp, &b, false);
        let locked = flags(&b);
        for p in [&a, &tmp, &b] {
            let _ = set_flags(p, 0);
        }
        published.unwrap();
        assert_ne!(locked & libc::UF_IMMUTABLE, 0);
    }

    #[test]
    fn exclusive_rename_refuses_to_replace() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        let e = MacOs.rename(&a, &b, false).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&b).unwrap(), b"b");
    }

    #[test]
    fn explains_full_disk_access() {
        let e = io::Error::from_raw_os_error(libc::EPERM);
        let text = MacOs.explain_error(Path::new("/nonexistent/x"), &e);
        assert!(text.contains("Full Disk Access"));
    }

    #[test]
    fn quotes_only_when_needed() {
        assert_eq!(MacOs.quote("a-b.txt"), "a-b.txt");
        assert_eq!(MacOs.quote("it's a"), r"'it'\''s a'");
    }

    #[test]
    fn lists_the_startup_volume_first_and_no_hidden_ones() {
        let volumes = MacOs.volumes().unwrap();
        assert_eq!(volumes[0].path, Path::new("/"));
        let (free, total) = volumes[0].space.unwrap();
        assert!(0 < free && free < total);
        assert!(
            volumes.iter().all(|v| !v.path.starts_with("/System/Volumes") && !v.name.is_empty())
        );
    }
}
