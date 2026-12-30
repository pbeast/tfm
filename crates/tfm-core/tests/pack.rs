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

// --- Keeping entries of another archive ---

/// How an entry is stored, without unpacking it.
#[derive(Debug, PartialEq)]
struct Raw {
    name: Vec<u8>,
    content: Vec<u8>,
    crc: u32,
    size: u64,
    date: Option<zip::DateTime>,
    exact: Option<u32>,
    mode: Option<u32>,
    comment: String,
    encrypted: bool,
    utf8: bool,
}

fn raw(path: &Path) -> Vec<Raw> {
    let mut zip = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
    (0..zip.len())
        .map(|i| {
            let mut f = zip.by_index_raw(i).unwrap();
            let mut content = Vec::new();
            f.read_to_end(&mut content).unwrap();
            let exact = f.extra_data_fields().find_map(|field| match field {
                zip::ExtraField::ExtendedTimestamp(t) => t.mod_time(),
                _ => None,
            });
            Raw {
                name: f.name_raw().to_vec(),
                content,
                crc: f.crc32(),
                size: f.size(),
                date: f.last_modified(),
                exact,
                mode: f.unix_mode(),
                comment: f.comment().to_string(),
                encrypted: f.encrypted(),
                utf8: f.name_raw().is_ascii() || std::str::from_utf8(f.name_raw()).is_ok(),
            }
        })
        .collect()
}

impl Test {
    /// Copies every entry of old.zip to a.zip, under the name that `rename` gives.
    fn keep_all(&self, rename: impl Fn(usize) -> Option<&'static str>) -> io::Result<()> {
        let old = self.files.peek(&self.path("old.zip")).unwrap();
        let mut p = self.packer(None);
        for stored in old.stored().unwrap() {
            p.keep(&old, stored.index, rename(stored.index), Box::new(|_| true))?;
        }
        p.finish()
    }

    fn old(&self, write: impl FnOnce(&mut Packer)) {
        let mut p = self.packer(None);
        write(&mut p);
        p.finish().unwrap();
        fs::rename(self.path("a.zip"), self.path("old.zip")).unwrap();
    }
}

fn protect(p: &mut Packer, method: Encryption) {
    p.set_protection(Some(Protection { method, password: "x".into() }));
}

#[test]
fn keeps_entries_as_stored() {
    let t = Test::new();
    t.old(|p| {
        p.add_dir("d", &meta(FileKind::Dir, 0, 0o750)).unwrap();
        add(p, "d/plain", &b"hello ".repeat(100));
        p.add_link("d/link", Path::new("plain"), &meta(FileKind::Link, 0, 0o755)).unwrap();
        protect(p, Encryption::Aes256);
        add(p, "aes", b"secret");
        protect(p, Encryption::Legacy);
        add(p, "legacy", b"secret");
        p.add_link("legacy link", Path::new("d"), &meta(FileKind::Link, 0, 0o755)).unwrap();
    });
    t.keep_all(|_| None).unwrap();
    assert_eq!(raw(&t.path("a.zip")), raw(&t.path("old.zip")));
    t.files.enter(&t.path("a.zip"), Some("x".into())).unwrap();
    assert_eq!(t.read("a.zip/aes"), b"secret");
    assert_eq!(t.read("a.zip/legacy"), b"secret");
    assert_eq!(t.read("a.zip/d/link"), b"hello ".repeat(100));
}

#[test]
fn keeps_entries_of_other_programs() {
    let t = Test::new();
    fs::write(t.path("old.zip"), include_bytes!("archives/zipcrypto.zip")).unwrap();
    t.keep_all(|_| None).unwrap();
    assert_eq!(raw(&t.path("a.zip")), raw(&t.path("old.zip")));

    // Stored without compression, with comments and without permissions.
    let t = Test::new();
    let mut w = zip::ZipWriter::new(File::create(t.path("old.zip")).unwrap());
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .into_full_options()
        .with_file_comment("a remark");
    w.start_file("stored", options).unwrap();
    io::Write::write_all(&mut w, b"as it is").unwrap();
    w.finish().unwrap();
    t.keep_all(|_| None).unwrap();
    let kept = raw(&t.path("a.zip"));
    assert_eq!(kept, raw(&t.path("old.zip")));
    assert_eq!(
        (kept[0].comment.as_str(), kept[0].content.as_slice()),
        ("a remark", &b"as it is"[..])
    );
}

#[test]
fn keeps_under_a_new_name() {
    let t = Test::new();
    t.old(|p| {
        add(p, "plain", b"hello");
        protect(p, Encryption::Aes256);
        add(p, "aes", b"secret");
        protect(p, Encryption::Legacy);
        add(p, "legacy", b"secret");
    });
    t.keep_all(|i| Some(["é日/1", "é日/2", "é日/3"][i])).unwrap();
    t.files.enter(&t.path("a.zip"), Some("x".into())).unwrap();
    assert_eq!(t.read("a.zip/é日/1"), b"hello");
    assert_eq!(t.read("a.zip/é日/2"), b"secret");
    assert_eq!(t.read("a.zip/é日/3"), b"secret");
}

/// Replaces bytes in old.zip.
fn patch(t: &Test, f: impl FnOnce(&mut Vec<u8>)) {
    let mut bytes = fs::read(t.path("old.zip")).unwrap();
    f(&mut bytes);
    fs::write(t.path("old.zip"), bytes).unwrap();
}

#[test]
fn keeps_names_that_arent_utf8() {
    let t = Test::new();
    t.old(|p| add(p, "caf~.txt", b"hello"));
    patch(&t, |b| b.iter_mut().filter(|b| **b == b'~').for_each(|b| *b = 0x82));
    assert_eq!(t.read("old.zip/café.txt"), b"hello");
    t.keep_all(|_| None).unwrap();
    assert_eq!(raw(&t.path("a.zip")), raw(&t.path("old.zip")));
    assert_eq!(t.read("a.zip/café.txt"), b"hello");
}

#[test]
fn keeps_what_it_cant_unpack() {
    let t = Test::new();
    t.old(|p| add(p, "odd", b"hello"));
    patch(&t, |b| {
        let at = |b: &[u8], magic: &[u8]| b.windows(4).position(|w| w == magic).unwrap();
        let (local, central) = (at(b, b"PK\x03\x04"), at(b, b"PK\x01\x02"));
        (b[local + 8], b[central + 10]) = (97, 97);
    });
    t.keep_all(|_| None).unwrap();
    assert_eq!(raw(&t.path("a.zip")), raw(&t.path("old.zip")));
}

#[test]
fn giving_up_while_keeping_fails() {
    let t = Test::new();
    t.old(|p| add(p, "big", &noise(500_000)));
    let old = t.files.peek(&t.path("old.zip")).unwrap();
    let mut p = t.packer(None);
    let last = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = last.clone();
    let progress = Box::new(move |n| {
        seen.set(n);
        n < 100_000
    });
    assert!(p.keep(&old, 0, None, progress).is_err());
    assert!((100_000..400_000).contains(&last.get()), "{}", last.get());
    assert!(p.finish().is_err());
}

#[test]
fn tells_how_an_archive_is_protected() {
    let t = Test::new();
    t.old(|p| add(p, "a", b"hello"));
    assert_eq!(t.files.peek(&t.path("old.zip")).unwrap().encryption(), None);
    for method in [Encryption::Legacy, Encryption::Aes256] {
        let t = Test::new();
        let zip = t.path("old.zip");
        t.old(|p| {
            add(p, "a", b"hello");
            protect(p, method);
            add(p, "b", b"hello");
        });
        let old = t.files.peek(&zip).unwrap();
        assert_eq!((old.encryption(), old.protection()), (Some(method), None));
        t.files.enter(&zip, Some("x".into())).unwrap();
        let known = t.files.peek(&zip).unwrap().protection();
        assert_eq!(known, Some(Protection { method, password: "x".into() }));
    }
}

#[test]
fn lists_every_entry_and_follows_links() {
    let t = Test::new();
    t.old(|p| {
        add(p, "d//a", b"1");
        add(p, "d/a", b"22");
        add(p, "../out", b"3");
        p.add_dir("e", &meta(FileKind::Dir, 0, 0o755)).unwrap();
        p.add_link("l", Path::new("e"), &meta(FileKind::Link, 0, 0o755)).unwrap();
    });
    let old = t.files.peek(&t.path("old.zip")).unwrap();
    let stored = old.stored().unwrap();
    let paths: Vec<_> = stored.iter().map(|s| (s.path.as_deref(), s.is_dir)).collect();
    let p = |p| Some(Path::new(p));
    let expected =
        [(p("d/a"), false), (p("d/a"), false), (None, false), (p("e"), true), (p("l"), false)];
    assert_eq!(paths, expected);
    assert_eq!(old.resolve(Path::new("l")).unwrap(), Path::new("e"));
    assert_eq!(old.resolve(Path::new("")).unwrap(), Path::new(""));
    assert!(old.resolve(Path::new("none")).is_err());
    assert!(!old.has_prefix().unwrap());
    patch(&t, |b| drop(b.splice(0..0, *b"#!/bin/sh")));
    assert!(t.files.peek(&t.path("old.zip")).unwrap().has_prefix().unwrap());
}

/// Old compression methods need them to be unpacked, for example.
#[test]
fn keeps_flags_that_the_crate_doesnt_know() {
    const KNOWN: u16 = 0x809;
    let t = Test::new();
    t.old(|p| {
        add(p, "odd", b"hello");
        add(p, "plain", b"hello");
        protect(p, Encryption::Legacy);
        add(p, "legacy", b"secret");
    });
    patch(&t, |b| {
        let at = |b: &[u8], magic: &[u8]| b.windows(4).position(|w| w == magic).unwrap();
        let (local, central) = (at(b, b"PK\x03\x04"), at(b, b"PK\x01\x02"));
        for at in [local + 6, central + 8] {
            b[at] |= 0x46;
        }
    });
    let flags = |zip: &str| {
        let bytes = fs::read(t.path(zip)).unwrap();
        let zip = zip::ZipArchive::new(File::open(t.path(zip)).unwrap()).unwrap();
        let read = |at: u64| u16::from_le_bytes([bytes[at as usize], bytes[at as usize + 1]]);
        (0..zip.len())
            .map(|i| {
                let e = zip.by_index_data(i).unwrap();
                (read(e.header_start() + 6), read(e.central_header_start() + 8))
            })
            .collect::<Vec<_>>()
    };
    t.keep_all(|_| None).unwrap();
    assert_eq!(flags("a.zip"), flags("old.zip"));
    assert_eq!(flags("a.zip")[0].0 & !KNOWN, 0x46);
    t.files.enter(&t.path("a.zip"), Some("x".into())).unwrap();
    assert_eq!(t.read("a.zip/legacy"), b"secret");
}
