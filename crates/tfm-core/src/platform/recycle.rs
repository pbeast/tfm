//! The Recycle Bin of Windows.
//!
//! Windows deletes for good what it can't recycle, such as files on network drives. So tfm asks it
//! about each item just before the deletion, and stops it if the item wouldn't be recycled.
//!
//! Windows doesn't say so about an item that is too big, so tfm compares the sizes first. In case
//! that misses something, Windows is told to ask before it deletes for good. It does that in a
//! window of its own, which is still better than a lost file.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use windows::Win32::Foundation::{E_ABORT, E_NOTIMPL};
use windows::Win32::Storage::FileSystem::{GetVolumeNameForVolumeMountPointW, GetVolumePathNameW};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Shell::{
    COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_RECYCLE_BIN_NOT_FOUND,
    COPYENGINE_E_RECYCLE_FORCE_NUKE, COPYENGINE_E_RECYCLE_PATH_TOO_LONG,
    COPYENGINE_E_RECYCLE_SIZE_TOO_BIG, COPYENGINE_E_RECYCLE_UNKNOWN_ERROR,
    COPYENGINE_E_REQUIRES_ELEVATION, COPYENGINE_E_SHARING_VIOLATION_SRC,
    COPYENGINE_E_USER_CANCELLED, FOF_NO_CONNECTED_ELEMENTS, FOF_NO_UI, FOF_WANTNUKEWARNING,
    FOFX_ADDUNDORECORD, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation,
    IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows_core::{Error, HRESULT, HSTRING, PCWSTR, Result, implement};

/// Returns where the item is now, if Windows says it.
pub fn recycle(path: &Path) -> io::Result<Option<PathBuf>> {
    // For a missing item, the usual error.
    path.symlink_metadata()?;
    // Windows drops a dot or space at the end of a name, and would recycle the item without it.
    if std::path::absolute(path)? != path {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows can't move an item with this name to the Recycle Bin. Use Shift+F8 (or Ctrl+W) to delete permanently.",
        ));
    }
    if capacity(path).is_some_and(|c| size(path) > c) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This is too big for the Recycle Bin. Use Shift+F8 (or Ctrl+W) to delete permanently.",
        ));
    }
    let outcome = Arc::new(Mutex::new(Outcome::default()));
    let performed = perform(path, outcome.clone());
    let outcome = std::mem::take(&mut *outcome.lock().unwrap_or_else(PoisonError::into_inner));
    if outcome.refused {
        return Err(cannot_recycle());
    }
    // It says more than the result of the whole operation.
    if let Some(e) = outcome.error {
        return Err(explain(e));
    }
    performed.map_err(|e| explain(e.code()))?;
    if path.symlink_metadata().is_ok() {
        return Err(io::Error::other("Windows didn't move this to the Recycle Bin."));
    }
    Ok(outcome.place)
}

/// How much the Recycle Bin of the item's volume holds, if the user's settings say it.
fn capacity(path: &Path) -> Option<u64> {
    // The longest path Windows has, and the length of "\\?\Volume{...}\", both with the final zero.
    let mut mount = vec![0; 32768];
    let mut volume = [0; 50];
    let mut megabytes = 0u32;
    let mut length = size_of::<u32>() as u32;
    // SAFETY: the strings end with a zero, and the lengths are those of the buffers.
    unsafe {
        GetVolumePathNameW(&HSTRING::from(path), &mut mount).ok()?;
        GetVolumeNameForVolumeMountPointW(PCWSTR(mount.as_ptr()), &mut volume).ok()?;
        let volume = String::from_utf16_lossy(&volume);
        let id = &volume[volume.find('{')?..=volume.find('}')?];
        let key =
            format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{id}");
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            windows_core::w!("MaxCapacity"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut megabytes).cast()),
            Some(&mut length),
        )
        .ok()
        .ok()?;
    }
    Some(u64::from(megabytes) << 20)
}

/// The size of a file, or of everything in a folder. Doesn't follow links.
fn size(path: &Path) -> u64 {
    let Ok(meta) = path.symlink_metadata() else { return 0 };
    if !meta.is_dir() {
        return if meta.is_file() { meta.len() } else { 0 };
    }
    let Ok(entries) = path.read_dir() else { return 0 };
    entries.flatten().map(|e| size(&e.path())).sum()
}

fn perform(path: &Path, outcome: Arc<Mutex<Outcome>>) -> Result<()> {
    // Declared first, so that everything else is released before it.
    let _com = Com::start();
    // SAFETY: COM is ready on this thread, and all pointers are to values that outlive the calls.
    unsafe {
        let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        // Without "connected elements", which would take the folder "page_files" with "page.html".
        operation.SetOperationFlags(
            FOF_NO_UI
                | FOF_NO_CONNECTED_ELEMENTS
                | FOF_WANTNUKEWARNING
                | FOFX_RECYCLEONDELETE
                | FOFX_ADDUNDORECORD
                | FOFX_EARLYFAILURE,
        )?;
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
        let sink: IFileOperationProgressSink = Sink(outcome).into();
        operation.DeleteItem(&item, &sink)?;
        operation.PerformOperations()?;
        if operation.GetAnyOperationsAborted()?.as_bool() {
            return Err(E_ABORT.into());
        }
    }
    Ok(())
}

/// COM on this thread, until dropped.
struct Com(bool);

impl Com {
    fn start() -> Com {
        // SAFETY: each success is paired with one CoUninitialize, on the same thread.
        // If the thread already uses COM in another way, that has to do.
        Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }
            .is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: see `start`.
            unsafe { CoUninitialize() }
        }
    }
}

#[derive(Default)]
struct Outcome {
    refused: bool,
    error: Option<HRESULT>,
    place: Option<PathBuf>,
}

/// What Windows tells about the operation, and asks before each item.
#[implement(IFileOperationProgressSink)]
struct Sink(Arc<Mutex<Outcome>>);

impl Sink {
    fn note(&self, change: impl FnOnce(&mut Outcome)) {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn PreDeleteItem(&self, flags: u32, _item: Option<&IShellItem>) -> Result<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            self.note(|o| o.refused = true);
            return Err(E_ABORT.into());
        }
        Ok(())
    }

    fn PostDeleteItem(
        &self,
        _flags: u32,
        _item: Option<&IShellItem>,
        result: HRESULT,
        recycled: Option<&IShellItem>,
    ) -> Result<()> {
        let place = recycled.and_then(file_path);
        self.note(|o| {
            if result.is_err() {
                o.error = Some(result);
            }
            o.place = place;
        });
        Ok(())
    }

    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }

    fn FinishOperations(&self, _result: HRESULT) -> Result<()> {
        Ok(())
    }

    fn UpdateProgress(&self, _total: u32, _done: u32) -> Result<()> {
        Ok(())
    }

    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }

    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }

    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }

    // Nothing is renamed, moved, copied or created.

    fn PreRenameItem(&self, _: u32, _: Option<&IShellItem>, _: &PCWSTR) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn PostRenameItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn PreMoveItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn PostMoveItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn PreCopyItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn PostCopyItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn PreNewItem(&self, _: u32, _: Option<&IShellItem>, _: &PCWSTR) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn PostNewItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

fn file_path(item: &IShellItem) -> Option<PathBuf> {
    // SAFETY: Windows returns a string that ends with a zero, and that the caller has to free.
    unsafe {
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_hstring().ok().map(|n| PathBuf::from(n.to_os_string()));
        CoTaskMemFree(Some(name.0.cast()));
        path
    }
}

fn cannot_recycle() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "Windows can't move this to the Recycle Bin. Use Shift+F8 (or Ctrl+W) to delete permanently.",
    )
}

fn explain(code: HRESULT) -> io::Error {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    // Codes of the general Windows errors, as results of COM.
    const WIN32: u32 = 0x8007_0000;
    match code {
        // The user said no when Windows asked whether to delete permanently.
        E_ABORT
        | COPYENGINE_E_USER_CANCELLED
        | COPYENGINE_E_RECYCLE_BIN_NOT_FOUND
        | COPYENGINE_E_RECYCLE_FORCE_NUKE
        | COPYENGINE_E_RECYCLE_PATH_TOO_LONG
        | COPYENGINE_E_RECYCLE_SIZE_TOO_BIG
        | COPYENGINE_E_RECYCLE_UNKNOWN_ERROR => cannot_recycle(),
        COPYENGINE_E_ACCESS_DENIED_SRC | COPYENGINE_E_REQUIRES_ELEVATION => {
            io::Error::from_raw_os_error(ACCESS_DENIED)
        }
        COPYENGINE_E_SHARING_VIOLATION_SRC => io::Error::from_raw_os_error(SHARING_VIOLATION),
        HRESULT(c) if c as u32 & 0xffff_0000 == WIN32 => io::Error::from_raw_os_error(c & 0xffff),
        _ => {
            let text = Error::from(code).message();
            let text = if text.is_empty() { "Unknown error".into() } else { text };
            io::Error::other(format!("{text} (0x{:08X})", code.0))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt;

    /// Recycles it, and returns where it is in the Recycle Bin.
    fn recycled(path: &Path) -> PathBuf {
        let place = recycle(path).unwrap().expect("no place in the Recycle Bin");
        assert!(path.symlink_metadata().is_err());
        assert!(place.to_string_lossy().to_lowercase().contains("$recycle.bin"), "{place:?}");
        place
    }

    /// Removes a recycled item and what Windows noted about it, so that tests leave nothing behind.
    fn clean(place: &Path) {
        let name = place.file_name().unwrap().to_string_lossy().replacen("$R", "$I", 1);
        let _ = fs::remove_file(place.with_file_name(name));
        let _ = fs::remove_dir_all(place).or_else(|_| fs::remove_file(place));
    }

    #[test]
    fn a_file_goes_to_the_recycle_bin() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.txt", "żółw 日本 & %A%.txt", ".hidden"] {
            let file = dir.path().join(name);
            fs::write(&file, name).unwrap();
            let place = recycled(&file);
            assert_eq!(fs::read_to_string(&place).unwrap(), name);
            clean(&place);
        }
    }

    #[test]
    fn a_read_only_file_goes_there_without_a_question() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        fs::write(&file, "a").unwrap();
        let mut permissions = fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&file, permissions).unwrap();
        clean(&recycled(&file));
    }

    #[test]
    fn a_folder_goes_there_with_its_content() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        fs::create_dir_all(folder.join("sub")).unwrap();
        fs::write(folder.join("sub").join("a.txt"), "a").unwrap();
        let place = recycled(&folder);
        assert_eq!(fs::read_to_string(place.join("sub").join("a.txt")).unwrap(), "a");
        clean(&place);
    }

    /// Windows treats a saved web page and its folder as one, but the user chose only the page.
    #[test]
    fn a_web_page_leaves_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let page = dir.path().join("page.html");
        let folder = dir.path().join("page_files");
        fs::write(&page, "").unwrap();
        fs::create_dir(&folder).unwrap();
        clean(&recycled(&page));
        assert!(folder.is_dir());
    }

    #[test]
    fn a_link_goes_there_without_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("a.txt"), "a").unwrap();
        let link = dir.path().join("link");
        // Unlike symbolic links, junctions need no special rights.
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&link, &target])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        recycle(&link).unwrap();
        assert!(link.symlink_metadata().is_err());
        assert_eq!(fs::read_to_string(target.join("a.txt")).unwrap(), "a");
    }

    #[test]
    fn a_name_with_a_dot_at_the_end_never_means_another_file() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("a");
        fs::write(&other, "other").unwrap();
        let verbatim = PathBuf::from(format!(r"\\?\{}", dir.path().join("a.").display()));
        fs::write(&verbatim, "a.").unwrap();
        recycle(&dir.path().join("a.")).unwrap_err();
        assert_eq!(fs::read_to_string(&other).unwrap(), "other");
        assert_eq!(fs::read_to_string(&verbatim).unwrap(), "a.");
        // Otherwise the folder can't be removed.
        fs::remove_file(&verbatim).unwrap();
    }

    #[test]
    fn errors_are_the_usual_ones() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        assert_eq!(recycle(&file).unwrap_err().kind(), io::ErrorKind::NotFound);
        fs::write(&file, "a").unwrap();
        let open = fs::OpenOptions::new().read(true).share_mode(1).open(&file).unwrap();
        let e = recycle(&file).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(32), "{e}");
        drop(open);
        assert_eq!(fs::read_to_string(&file).unwrap(), "a");
    }
}
