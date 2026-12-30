use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};
use tfm_core::files::{Entered, Files};
use tfm_core::ops::*;
use tfm_core::panel::{Entry, Panel};
use tfm_core::platform::native;
use tfm_core::preview::{Content, Preview};
use zip::write::SimpleFileOptions;
use zip::{AesMode, ZipWriter};

struct Test {
    dir: tempfile::TempDir,
    files: Files,
}

impl Test {
    fn new() -> Test {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("out")).unwrap();
        Test { dir, files: native().into() }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    /// Writes a.zip. A name that ends with "/" is a folder.
    fn zip(&self, entries: &[(&str, &str)]) {
        self.write(|w| {
            for (name, body) in entries {
                add(w, name, body, SimpleFileOptions::default());
            }
        });
    }

    fn write(&self, f: impl FnOnce(&mut ZipWriter<File>)) {
        let mut w = ZipWriter::new(File::create(self.path("a.zip")).unwrap());
        f(&mut w);
        w.finish().unwrap();
    }

    fn names(&self, dir: &str) -> Vec<String> {
        let list = self.files.list(&self.path(dir)).unwrap();
        let mut names: Vec<_> = list.entries.iter().map(Entry::display_name).collect();
        names.sort();
        names
    }

    fn text(&self, path: &str) -> std::io::Result<String> {
        let mut text = String::new();
        self.files.read(&self.path(path), &mut |r| r.read_to_string(&mut text).map(drop))?;
        Ok(text)
    }

    /// Copies to out/, skipping everything that fails. Returns the error messages.
    fn copy(&self, sources: &[&str]) -> Vec<String> {
        let sources = sources.iter().map(|s| self.path(s)).collect();
        let destination = Some(Destination::Into(self.path("out")));
        let request = Request { kind: OpKind::Copy, sources, destination };
        let mut job = Job::start(self.files.clone(), request);
        let mut errors = Vec::new();
        let start = Instant::now();
        loop {
            match job.poll() {
                Some(Event::Finished(_)) => break,
                Some(Event::Question(Question::Error { message, .. })) => {
                    errors.push(message);
                    job.answer(Answer::Skip { all: false });
                }
                Some(Event::Question(q)) => panic!("unexpected {q:?}"),
                None => std::thread::sleep(Duration::from_millis(1)),
            }
            assert!(start.elapsed() < Duration::from_secs(20), "operation hangs");
        }
        for e in fs::read_dir(self.path("out")).unwrap() {
            assert!(!e.unwrap().file_name().to_string_lossy().contains(".partial"));
        }
        errors
    }

    fn enter(&self, password: Option<&str>) -> Entered {
        self.files.enter(&self.path("a.zip"), password.map(Into::into)).unwrap()
    }
}

fn add(w: &mut ZipWriter<File>, name: &str, body: &str, options: SimpleFileOptions) {
    if name.ends_with('/') {
        w.add_directory(name, options).unwrap();
    } else {
        w.start_file(name, options).unwrap();
        w.write_all(body.as_bytes()).unwrap();
    }
}

#[test]
fn folders_exist_even_if_only_names_mention_them() {
    let t = Test::new();
    t.zip(&[("top.txt", "top"), ("a/b/deep.txt", "deep"), ("empty/", "")]);
    assert_eq!(t.names("a.zip"), ["a", "empty", "top.txt"]);
    assert_eq!(t.names("a.zip/a"), ["b"]);
    assert_eq!(t.names("a.zip/empty"), Vec::<String>::new());
    assert_eq!(t.text("a.zip/a/b/deep.txt").unwrap(), "deep");
    assert!(t.files.list(&t.path("a.zip/none")).is_err());
    assert!(t.files.list(&t.path("a.zip/top.txt")).is_err());
}

#[test]
fn an_archive_is_a_file_and_a_folder_named_zip_stays_a_folder() {
    let t = Test::new();
    t.zip(&[]);
    fs::create_dir_all(t.path("dir.zip/sub")).unwrap();
    assert!(!t.files.metadata(&t.path("a.zip"), true).unwrap().is_dir());
    assert!(!t.files.is_inside(&t.path("a.zip")));
    assert!(t.files.is_inside(&t.path("a.zip/x")));
    assert!(!t.files.is_inside(&t.path("dir.zip/sub")));
    assert_eq!(t.names("dir.zip"), ["sub"]);
    assert_eq!(t.names("a.zip"), Vec::<String>::new());
}

#[test]
fn a_panel_goes_in_and_out() {
    let t = Test::new();
    t.zip(&[("sub/x", "1"), ("y", "22")]);
    let mut p = Panel::new(t.files.clone(), &t.path("a.zip")).unwrap();
    let names = |p: &Panel| p.entries().map(Entry::display_name).collect::<Vec<_>>();
    assert_eq!(names(&p), ["..", "sub", "y"]);
    p.open(&t.path("a.zip/sub")).unwrap();
    assert_eq!(names(&p), ["..", "x"]);
    p.open(&t.path("a.zip")).unwrap();
    assert_eq!(p.current().unwrap().display_name(), "sub");
    p.open(t.dir.path()).unwrap();
    assert_eq!(p.current().unwrap().display_name(), "a.zip");
}

#[test]
fn a_panel_notices_when_the_archive_changes_or_goes() {
    let t = Test::new();
    t.zip(&[("sub/x", "1")]);
    let mut p = Panel::new(t.files.clone(), &t.path("a.zip/sub")).unwrap();
    assert!(!p.is_stale());
    t.zip(&[("other", "1"), ("another", "2")]);
    assert!(p.is_stale());
    p.reload().unwrap();
    assert_eq!((p.path(), p.len()), (t.path("a.zip").as_path(), 3));
    // Half written: say so once, and keep what was there.
    fs::write(t.path("a.zip"), "PK").unwrap();
    assert!(p.is_stale() && p.reload().is_err() && !p.is_stale());
    fs::remove_file(t.path("a.zip")).unwrap();
    assert!(p.is_stale());
    p.reload().unwrap();
    assert_eq!(p.path(), t.dir.path());
}

#[test]
fn unsafe_names_are_left_out() {
    let t = Test::new();
    t.zip(&[
        ("../evil", "x"),
        ("a/../../evil", "x"),
        ("/abs/file", "abs"),
        ("win\\dir\\file", "win"),
        ("both", "file"),
        ("both/inside", "x"),
        ("./dot", "x"),
    ]);
    assert_eq!(t.enter(None), Entered::Ready { refused: 3 });
    assert_eq!(t.names("a.zip"), ["abs", "both", "dot", "win"]);
    assert_eq!(t.names("a.zip/both"), ["inside"]);
    assert_eq!(t.text("a.zip/win/dir/file").unwrap(), "win");
    assert!(t.copy(&["a.zip/abs", "a.zip/both", "a.zip/dot", "a.zip/win"]).is_empty());
    assert_eq!(fs::read_to_string(t.path("out/abs/file")).unwrap(), "abs");
    assert!(!t.path("evil").exists());
}

#[test]
fn copies_with_dates() {
    let t = Test::new();
    let time = zip::DateTime::from_date_and_time(2020, 5, 17, 13, 14, 16).unwrap();
    let big = "0123456789".repeat(100_000);
    t.write(|w| {
        let options = SimpleFileOptions::default().last_modified_time(time);
        add(w, "d/", "", options);
        add(w, "d/big", &big, options);
    });
    assert!(t.copy(&["a.zip/d"]).is_empty());
    assert_eq!(fs::read_to_string(t.path("out/d/big")).unwrap(), big);
    let listed = t.files.metadata(&t.path("a.zip/d/big"), true).unwrap().modified.unwrap();
    let copied = t.path("out/d/big").metadata().unwrap().modified().unwrap();
    assert_eq!(listed, copied);
    let age = SystemTime::now().duration_since(copied).unwrap();
    assert!(age > Duration::from_secs(5 * 365 * 24 * 3600));
    if cfg!(unix) {
        assert_eq!(t.path("out/d").metadata().unwrap().modified().unwrap(), listed);
    }
}

#[cfg(unix)]
#[test]
fn copies_permissions_and_marks_programs() {
    use std::os::unix::fs::PermissionsExt;
    let t = Test::new();
    t.write(|w| {
        let mode = |m| SimpleFileOptions::default().unix_permissions(m);
        add(w, "run", "x", mode(0o755));
        add(w, "private", "x", mode(0o600));
        add(w, "locked", "x", mode(0o444));
    });
    let list = t.files.list(&t.path("a.zip")).unwrap().entries;
    let programs: Vec<_> = list.iter().filter(|e| e.executable).map(|e| &e.name).collect();
    assert_eq!(programs, ["run"]);
    assert!(t.copy(&["a.zip/run", "a.zip/private", "a.zip/locked"]).is_empty());
    for (name, mode) in [("run", 0o755), ("private", 0o600), ("locked", 0o444)] {
        let meta = t.path("out").join(name).metadata().unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, mode, "{name}");
    }
}

#[cfg(unix)]
#[test]
fn links_are_followed_inside_but_never_lead_out() {
    use std::path::Path;
    use tfm_core::panel::Kind;
    let t = Test::new();
    t.write(|w| {
        let o = SimpleFileOptions::default();
        add(w, "d/sub/file", "x", o);
        for (name, target) in [
            ("d/good", "sub/file"),
            ("d/sub/up", "../good"),
            ("d/dir", "sub"),
            ("d/loop", "loop"),
            ("d/abs", "/etc/passwd"),
            ("d/out", "../../x"),
            ("d/sly", "dir/../../x"),
        ] {
            w.add_symlink(name, target, o).unwrap();
        }
    });
    let list = t.files.list(&t.path("a.zip/d")).unwrap().entries;
    let kind = |n: &str| list.iter().find(|e| e.name == n).unwrap().kind;
    assert_eq!((kind("good"), kind("dir")), (Kind::LinkToFile, Kind::LinkToDir));
    assert_eq!((kind("loop"), kind("abs")), (Kind::BrokenLink, Kind::BrokenLink));
    assert_eq!(t.names("a.zip/d/dir"), ["file", "up"]);
    assert_eq!(t.text("a.zip/d/dir/up").unwrap(), "x");
    // Three lead out, and are reported.
    let errors = t.copy(&["a.zip/d"]);
    assert_eq!(errors.len(), 3, "{errors:?}");
    assert_eq!(fs::read_link(t.path("out/d/good")).unwrap(), Path::new("sub/file"));
    assert_eq!(fs::read_to_string(t.path("out/d/sub/up")).unwrap(), "x");
    assert!(t.path("out/d/abs").symlink_metadata().is_err());
    // On its own, the same link would lead out of the destination.
    assert_eq!(t.copy(&["a.zip/d/sub/up"]).len(), 1);
}

#[test]
fn a_password_is_checked_and_remembered() {
    let t = Test::new();
    let write = |extra: &str| {
        t.write(|w| {
            let o = SimpleFileOptions::default();
            add(w, "open", "open", o);
            add(w, extra, "closed", o.with_aes_encryption(AesMode::Aes256, "right"));
        });
    };
    write("closed");
    // Names and unprotected files can be read without it.
    assert_eq!(t.names("a.zip"), ["closed", "open"]);
    assert_eq!(t.text("a.zip/open").unwrap(), "open");
    assert!(t.text("a.zip/closed").unwrap_err().to_string().contains("password"));
    assert_eq!(t.enter(None), Entered::NeedsPassword { wrong: false });
    assert_eq!(t.enter(Some("wrong")), Entered::NeedsPassword { wrong: true });
    assert!(!t.files.is_ready(&t.path("a.zip")));
    assert_eq!(t.enter(Some("right")), Entered::Ready { refused: 0 });
    assert!(t.files.is_ready(&t.path("a.zip")));
    assert_eq!(t.text("a.zip/closed").unwrap(), "closed");
    assert!(t.copy(&["a.zip/closed"]).is_empty());
    // Also after it was closed, and when the archive changed.
    t.files.close_unused(&[]);
    assert_eq!(t.enter(None), Entered::Ready { refused: 0 });
    write("changed");
    assert_eq!(t.text("a.zip/changed").unwrap(), "closed");
}

#[test]
fn the_old_encryption_accepts_no_wrong_password() {
    let t = Test::new();
    fs::write(t.path("a.zip"), include_bytes!("archives/zipcrypto.zip")).unwrap();
    // Its own check lets one in 256 through.
    for i in 0..2000 {
        let password = i.to_string();
        assert_eq!(t.enter(Some(&password)), Entered::NeedsPassword { wrong: true }, "{i}");
    }
    assert_eq!(t.enter(Some("right")), Entered::Ready { refused: 0 });
    assert_eq!(t.text("a.zip/a.txt").unwrap(), "secret text\n");
}

#[test]
fn a_file_larger_than_announced_is_stopped() {
    let t = Test::new();
    t.zip(&[("bomb", &"0".repeat(1_000_000))]);
    let mut bytes = fs::read(t.path("a.zip")).unwrap();
    // Both headers say how large it is.
    let size = 1_000_000u32.to_le_bytes();
    let places: Vec<usize> = (0..bytes.len() - 4).filter(|&i| bytes[i..i + 4] == size).collect();
    assert_eq!(places.len(), 2);
    for i in places {
        bytes[i..i + 4].copy_from_slice(&10u32.to_le_bytes());
    }
    fs::write(t.path("a.zip"), bytes).unwrap();
    assert_eq!(t.copy(&["a.zip/bomb"]).len(), 1);
    assert!(!t.path("out/bomb").exists());
}

#[test]
fn damaged_content_is_reported() {
    let t = Test::new();
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    t.write(|w| add(w, "a", "some content", stored));
    let mut bytes = fs::read(t.path("a.zip")).unwrap();
    let at = bytes.windows(4).position(|w| w == b"some").unwrap();
    bytes[at] = b'X';
    fs::write(t.path("a.zip"), bytes).unwrap();
    assert_eq!(t.copy(&["a.zip/a"]).len(), 1);
    assert!(!t.path("out/a").exists());
}

#[test]
fn nothing_inside_can_be_moved_or_deleted() {
    let t = Test::new();
    t.zip(&[("x", "1")]);
    let before = fs::read(t.path("a.zip")).unwrap();
    for kind in [OpKind::Move, OpKind::Delete, OpKind::Trash] {
        let destination = Some(Destination::Into(t.path("out")));
        let request = Request { kind, sources: vec![t.path("a.zip/x")], destination };
        let mut job = Job::start(t.files.clone(), request);
        let question = loop {
            match job.poll() {
                Some(Event::Question(q)) => break q,
                Some(Event::Finished(_)) => panic!("{kind:?} did something"),
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        };
        assert!(matches!(question, Question::Error { .. }));
    }
    assert_eq!(fs::read(t.path("a.zip")).unwrap(), before);
    assert!(!t.path("out/x").exists());
}

#[test]
fn previews_what_is_inside() {
    let t = Test::new();
    t.zip(&[("sub/a.txt", "hello"), ("sub/deep/b", "12"), ("c", "3")]);
    let preview = |path: &str| {
        let p = Preview::start(t.files.clone(), t.path(path), (0, None), None, false);
        let start = Instant::now();
        while !p.is_done() {
            assert!(start.elapsed() < Duration::from_secs(20), "preview hangs");
            std::thread::sleep(Duration::from_millis(2));
        }
        p.with(|c, _| c.clone())
    };
    match preview("a.zip/sub/a.txt") {
        Content::Text { lines, .. } => assert_eq!(lines[0][0].text, "hello"),
        c => panic!("{c:?}"),
    }
    for (path, numbers) in [("a.zip", (3, 2, 8)), ("a.zip/sub", (2, 1, 7))] {
        match preview(path) {
            Content::Folder(i) => assert_eq!((i.files, i.folders, i.bytes), numbers, "{path}"),
            c => panic!("{c:?}"),
        }
    }
    fs::write(t.path("a.zip"), "not really").unwrap();
    assert!(matches!(preview("a.zip"), Content::Text { .. }));
}

#[cfg(target_os = "macos")]
#[test]
fn copies_keep_the_mark_of_files_from_the_internet() {
    let t = Test::new();
    t.zip(&[("d/x", "1")]);
    let xattr = |args: &[&str], path: PathBuf| {
        let out = std::process::Command::new("/usr/bin/xattr").args(args).arg(path).output();
        String::from_utf8(out.unwrap().stdout).unwrap().trim().to_string()
    };
    let mark = "0081;00000000;Test;";
    xattr(&["-w", "com.apple.quarantine", mark], t.path("a.zip"));
    assert!(t.copy(&["a.zip/d"]).is_empty());
    for path in ["out/d", "out/d/x"] {
        assert_eq!(xattr(&["-p", "com.apple.quarantine"], t.path(path)), mark, "{path}");
    }
}
