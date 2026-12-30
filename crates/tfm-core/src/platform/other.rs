//! Windows and everything else. What needs functions of Windows is in the modules beside this one.

use super::{CopyProgress, Platform, Volume};
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io;
use std::path::Path;
use std::process::Command;
#[cfg(windows)]
use {
    super::{win, windowed},
    std::process::Stdio,
};

pub struct Other;

#[cfg(windows)]
fn is_program_name(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| ["exe", "bat", "cmd", "com"].iter().any(|p| e.eq_ignore_ascii_case(p)))
}

impl Platform for Other {
    fn volumes(&self) -> io::Result<Vec<Volume>> {
        #[cfg(windows)]
        return win::volumes();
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
        #[cfg(windows)]
        return win::copy_file(src, dst, progress);
        #[cfg(not(windows))]
        {
            let copied = fs::copy(src, dst)?;
            progress(copied);
            Ok(())
        }
    }

    #[cfg(windows)]
    fn copy_dir_metadata(&self, src: &Path, dst: &Path) -> io::Result<()> {
        win::copy_dir_metadata(src, dst)
    }

    #[cfg(not(windows))]
    fn copy_dir_metadata(&self, _src: &Path, _dst: &Path) -> io::Result<()> {
        Ok(())
    }

    #[cfg(windows)]
    fn keep_metadata(&self, old: &Path, new: &Path) -> io::Result<()> {
        win::keep_metadata(old, new)
    }

    #[cfg(windows)]
    fn mark_origin(&self, archive: &Path, copy: &Path) -> io::Result<()> {
        win::mark_origin(archive, copy)
    }

    #[cfg(windows)]
    fn is_offline(&self, meta: &Metadata) -> bool {
        win::is_offline(meta)
    }

    fn rename(&self, src: &Path, dst: &Path, replace: bool) -> io::Result<()> {
        if !replace && dst.symlink_metadata().is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(src, dst)
    }

    #[cfg(windows)]
    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        win::remove_dir(path)
    }

    #[cfg(windows)]
    fn trash(&self, path: &Path) -> io::Result<()> {
        super::recycle::recycle(path).map(drop)
    }

    #[cfg(not(windows))]
    fn trash(&self, _path: &Path) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The Trash isn't supported on this system yet. Use Shift+F8 (or Ctrl+W) to delete permanently.",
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
        #[cfg(windows)]
        if let Some(text) = win::explain(_path, error) {
            return text.into();
        }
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
    fn is_windowed(&self, program: &Path) -> bool {
        windowed::is_windowed(program)
    }

    #[cfg(windows)]
    fn starts_windowed(&self, command: &str, folder: &Path) -> bool {
        let mut folders = vec![folder.to_path_buf()];
        if let Some(path) = std::env::var_os("PATH") {
            folders.extend(std::env::split_paths(&path));
        }
        let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        windowed::program_of(command, &folders, &extensions)
            .is_some_and(|p| windowed::is_windowed(&p))
    }

    #[cfg(windows)]
    fn start(&self, command: &mut Command) -> io::Result<()> {
        use std::os::windows::process::CommandExt;
        // For the `cmd` of a command line, which waits in the background: away from tfm's console,
        // where Ctrl+C would reach it.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        command.creation_flags(CREATE_NO_WINDOW).spawn().map(drop)
    }

    #[cfg(windows)]
    fn show_properties(&self, path: &Path) -> io::Result<()> {
        properties::show(path)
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

#[cfg(windows)]
mod properties {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use std::sync::mpsc;
    use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows_sys::Win32::UI::Shell::{SHOP_FILEPATH, SHObjectProperties};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, TranslateMessage,
    };

    /// The window belongs to tfm's process, so it closes when tfm quits.
    pub fn show(path: &Path) -> io::Result<()> {
        // Explorer's own message for a missing file would be a window behind the terminal.
        path.symlink_metadata()?;
        let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let (send, receive) = mpsc::channel();
        // The shell needs a thread that handles window messages for as long as the window is open,
        // and doesn't say when it closes. So the thread stays until tfm quits; it uses no time.
        std::thread::Builder::new().name("properties".into()).spawn(move || {
            // SAFETY: the name ends with a zero and outlives the call, the other pointers may be
            // null, and the message is only read after GetMessageW has filled it in.
            unsafe {
                CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
                let shown =
                    SHObjectProperties(null_mut(), SHOP_FILEPATH as u32, name.as_ptr(), null());
                let _ = send.send(shown != 0);
                if shown == 0 {
                    return;
                }
                let mut message: MSG = std::mem::zeroed();
                while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        })?;
        match receive.recv() {
            Ok(true) => Ok(()),
            _ => Err(io::Error::other("Windows can't show the properties of this item.")),
        }
    }
}
