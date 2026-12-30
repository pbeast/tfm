//! What Windows can't recycle must stay. These tests change settings of the Recycle Bin and need an
//! administrator, so they do nothing outside of GitHub's machines.
#![cfg(windows)]

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use tfm_core::platform::native;

const FILE: &str = "TFM_TEST_RECYCLE";
const SETTINGS: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";

fn on_github() -> bool {
    std::env::var_os("GITHUB_ACTIONS").is_some()
}

fn run(program: &str, args: &[&str]) -> String {
    let output = Command::new(program).args(args).output().unwrap();
    assert!(output.status.success(), "{program} {args:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn refuses(file: &Path) {
    let e = native().trash(file).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert!(e.to_string().contains("Shift+F8"), "{e}");
    assert!(file.symlink_metadata().is_ok());
}

/// In a process of its own, because Windows may remember the settings.
#[test]
#[ignore = "started by the test of the settings"]
fn child() {
    refuses(&PathBuf::from(std::env::var_os(FILE).unwrap()));
}

#[test]
fn a_file_stays_if_the_settings_keep_it_out_of_the_recycle_bin() {
    if !on_github() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    let file = folder.join("big.bin");
    fs::write(&file, vec![1; 5 << 20]).unwrap();
    let drive = dir.path().to_string_lossy()[..3].to_string();
    let volume = run("mountvol", &[&drive, "/L"]);
    let id = &volume[volume.find('{').unwrap()..=volume.find('}').unwrap()];
    let key = format!(r"{SETTINGS}\{id}");
    let set = |name, value| {
        run("reg", &["add", &key, "/v", name, "/t", "REG_DWORD", "/d", value, "/f"]);
    };
    // The size is in megabytes.
    for (what, size, never) in [("too big", "1", "0"), ("turned off", "1000", "1")] {
        set("MaxCapacity", size);
        set("NukeOnDelete", never);
        for item in [&file, &folder] {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "child"])
                .env(FILE, item)
                .output()
                .unwrap();
            assert!(output.status.success(), "{what}: {output:?}");
            assert!(file.is_file(), "{what}");
        }
    }
    run("reg", &["delete", &key, "/f"]);
}

#[test]
fn a_file_on_a_network_drive_stays() {
    if !on_github() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.txt"), "a").unwrap();
    let local = dir.path().to_string_lossy().replacen(':', "$", 1);
    refuses(&PathBuf::from(format!(r"\\localhost\{local}")).join("a.txt"));
}
