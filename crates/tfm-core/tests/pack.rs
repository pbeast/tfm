use std::fs::{self, File, FileTimes};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tfm_core::files::{Entered, FileKind, Files, Meta};
use tfm_core::pack::{Encryption, Packer, Protection, entry_name};
use tfm_core::platform::native;

struct Test {
    dir: tempfile::TempDir,
    files: Files,
}

impl Test {
    fn new() -> Test {
        Test { dir: tempfile::tempdir().unwrap(), files: native().into() }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    fn packer(&self, protection: Option<Protection>) -> Packer {
        let mut options = File::options();
        let file = options.read(true).write(true).create_new(true).open(self.path("a.zip"));
        Packer::new(file.unwrap(), protection, Box::new(|e| panic!("{e}")))
    }

    fn read(&self, path: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        self.files.read(&self.path(path), &mut |r| r.read_to_end(&mut bytes).map(drop)).unwrap();
        bytes
    }
}

fn meta(kind: FileKind, size: usize, mode: u32) -> Meta {
    let modified = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_001));
    Meta { kind, size: size as u64, modified, offline: false, mode: Some(mode) }
}

fn add(p: &mut Packer, name: &str, body: &[u8]) {
    let meta = meta(FileKind::File, body.len(), 0o640);
    p.add_file(name, &meta, &mut &body[..], &mut |_| true).unwrap();
}

/// Bytes that don't get smaller.
fn noise(len: usize) -> Vec<u8> {
    let mut x = 1_u32;
    let next = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as u8
    };
    std::iter::repeat_with(next).take(len).collect()
}

struct Failing<'a>(&'a [u8]);

impl Read for Failing<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf)? {
            0 => Err(io::Error::other("broken disk")),
            n => Ok(n),
        }
    }
}

#[test]
fn keeps_content_dates_permissions_and_links() {
    let t = Test::new();
    let mut p = t.packer(None);
    p.add_dir("dir", &meta(FileKind::Dir, 0, 0o750)).unwrap();
    add(&mut p, "dir/é日.txt", b"hello");
    p.add_link("dir/link", Path::new("é日.txt"), &meta(FileKind::Link, 0, 0o755)).unwrap();
    p.finish().unwrap();

    assert_eq!(t.read("a.zip/dir/é日.txt"), b"hello");
    let link = t.path("a.zip/dir/link");
    assert_eq!(t.files.metadata(&link, false).unwrap().kind, FileKind::Link);
    assert_eq!(t.files.link_target(&link).unwrap(), Path::new("é日.txt"));

    // The date is exact in the copy, although the ZIP format's own one has only even seconds.
    let copy = t.path("copy");
    t.files
        .copy_file(&t.path("a.zip/dir/é日.txt"), &t.path("a.zip"), &copy, &mut |_| true)
        .unwrap();
    assert_eq!(
        copy.metadata().unwrap().modified().unwrap(),
        meta(FileKind::File, 0, 0).modified.unwrap()
    );
    #[cfg(unix)]
    {
        let mode = |p: &str| t.files.metadata(&t.path(p), false).unwrap().mode;
        assert_eq!(mode("a.zip/dir"), Some(0o750));
        assert_eq!(mode("a.zip/dir/é日.txt"), Some(0o640));
    }
}

#[test]
fn protects_with_both_methods() {
    for method in [Encryption::Aes256, Encryption::Legacy] {
        let t = Test::new();
        let mut p = t.packer(Some(Protection { method, password: "sécret".into() }));
        add(&mut p, "a.txt", b"hello hello hello");
        p.add_link("link", Path::new("a.txt"), &meta(FileKind::Link, 0, 0o755)).unwrap();
        p.finish().unwrap();
        let enter = |password: Option<&str>| {
            t.files.enter(&t.path("a.zip"), password.map(Into::into)).unwrap()
        };
        assert_eq!(enter(None), Entered::NeedsPassword { wrong: false }, "{method:?}");
        assert_eq!(enter(Some("other")), Entered::NeedsPassword { wrong: true }, "{method:?}");
        assert_eq!(enter(Some("sécret")), Entered::Ready { refused: 0 }, "{method:?}");
        assert_eq!(t.read("a.zip/a.txt"), b"hello hello hello");
        assert_eq!(t.files.link_target(&t.path("a.zip/link")).unwrap(), Path::new("a.txt"));
    }
}

#[test]
fn a_failed_file_leaves_a_valid_archive() {
    let bytes = noise(200_000);
    let protections = [
        None,
        Some(Protection { method: Encryption::Aes256, password: "x".into() }),
        Some(Protection { method: Encryption::Legacy, password: "x".into() }),
    ];
    for protection in protections {
        // The failed one comes first, in the middle, or last.
        for failed in 0..3 {
            let t = Test::new();
            let mut p = t.packer(protection.clone());
            for i in 0..3 {
                if i == failed {
                    let meta = meta(FileKind::File, 300_000, 0o644);
                    let e = p.add_file("bad", &meta, &mut Failing(&bytes), &mut |_| true);
                    assert_eq!(e.unwrap_err().to_string(), "broken disk");
                } else {
                    add(&mut p, &format!("good{i}"), b"good");
                }
            }
            p.finish().unwrap();
            if protection.is_some() {
                let entered = t.files.enter(&t.path("a.zip"), Some("x".into())).unwrap();
                assert_eq!(entered, Entered::Ready { refused: 0 });
            }
            let list = t.files.list(&t.path("a.zip")).unwrap();
            assert_eq!(list.entries.len(), 2);
            for e in list.entries {
                assert_eq!(t.read(&format!("a.zip/{}", e.display_name())), b"good");
            }
            assert!(t.path("a.zip").metadata().unwrap().len() < 2000, "the rest is cut off");
        }
    }
}

#[test]
fn stops_when_told() {
    let t = Test::new();
    let mut p = t.packer(None);
    let bytes = noise(500_000);
    let meta = meta(FileKind::File, bytes.len(), 0o644);
    assert!(p.add_file("a", &meta, &mut &bytes[..], &mut |_| false).is_err());
    p.finish().unwrap();
    assert!(t.files.list(&t.path("a.zip")).unwrap().entries.is_empty());
}

#[test]
fn refuses_unsafe_names() {
    assert_eq!(entry_name(Path::new("a/b c/é")).unwrap(), "a/b c/é");
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        assert!(entry_name(Path::new("a\\b")).is_err());
        assert!(entry_name(Path::new(std::ffi::OsStr::from_bytes(b"a\xff"))).is_err());
    }
}

#[test]
fn unusual_dates_dont_fail() {
    let t = Test::new();
    let mut p = t.packer(None);
    let epoch = SystemTime::UNIX_EPOCH;
    let dates = [
        None,
        Some(epoch),
        epoch.checked_sub(Duration::from_secs(1 << 33)),
        epoch.checked_add(Duration::from_secs(1 << 33)),
        epoch.checked_add(Duration::from_secs(1 << 50)),
    ];
    for (i, modified) in dates.into_iter().enumerate() {
        let meta = Meta { modified, ..meta(FileKind::File, 1, 0o644) };
        p.add_file(&i.to_string(), &meta, &mut &b"x"[..], &mut |_| true).unwrap();
    }
    p.finish().unwrap();
    assert_eq!(t.files.list(&t.path("a.zip")).unwrap().entries.len(), 5);
}

#[test]
fn debug_hides_the_password() {
    let p = Protection { method: Encryption::Legacy, password: "sécret".into() };
    assert!(!format!("{p:?}").contains("cret"));
    assert_eq!(Encryption::default(), Encryption::Aes256);
}

#[test]
fn the_disk_tells_link_targets_and_permissions() {
    let t = Test::new();
    let file = t.path("f");
    fs::write(&file, "x").unwrap();
    File::options().write(true).open(&file).unwrap().set_times(FileTimes::new()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o751)).unwrap();
        assert_eq!(t.files.metadata(&file, false).unwrap().mode, Some(0o751));
        std::os::unix::fs::symlink("f", t.path("l")).unwrap();
        assert_eq!(t.files.link_target(&t.path("l")).unwrap(), Path::new("f"));
    }
}

/// Archive Utility can't open an archive with a link that is encrypted with AES.
#[test]
fn links_are_only_encrypted_with_legacy() {
    for (method, encrypted) in [(Encryption::Aes256, false), (Encryption::Legacy, true)] {
        let t = Test::new();
        let mut p = t.packer(Some(Protection { method, password: "x".into() }));
        add(&mut p, "a.txt", b"hello");
        p.add_link("link", Path::new("a.txt"), &meta(FileKind::Link, 0, 0o755)).unwrap();
        p.finish().unwrap();
        let zip = zip::ZipArchive::new(File::open(t.path("a.zip")).unwrap()).unwrap();
        assert!(zip.by_index_data(0).unwrap().encrypted(), "{method:?}");
        assert_eq!(zip.by_index_data(1).unwrap().encrypted(), encrypted, "{method:?}");
    }
}
