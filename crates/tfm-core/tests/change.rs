//! Changing ZIP files.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use tfm_core::apple_double;
use tfm_core::files::{Entered, FileKind, Files, Meta};
use tfm_core::ops::*;
use tfm_core::pack::{Encryption, Packer, Protection};
use tfm_core::platform::{TRASH, native};

struct Test {
    dir: tempfile::TempDir,
    files: Files,
}

fn meta(kind: FileKind) -> Meta {
    let modified = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000));
    Meta { kind, size: 1, modified, offline: false, mode: Some(0o644) }
}

fn legacy() -> Option<Protection> {
    Some(Protection { method: Encryption::Legacy, password: "x".into() })
}

fn aes() -> Option<Protection> {
    Some(Protection { method: Encryption::Aes256, password: "x".into() })
}

const OVERWRITE: Answer = Answer::Overwrite { all: false };
const SKIP: Answer = Answer::Skip { all: false };

impl Test {
    /// a.zip with {top, d/one, d/two}, and the folder src/{new, dir/{b, deep/c}} on the disk.
    fn new() -> Test {
        let t = Test::empty();
        t.zip(None, &["top", "d/one", "d/two"]);
        fs::create_dir_all(t.path("src/dir/deep")).unwrap();
        fs::write(t.path("src/new"), "new").unwrap();
        fs::write(t.path("src/dir/b"), "b").unwrap();
        fs::write(t.path("src/dir/deep/c"), "c").unwrap();
        t
    }

    fn empty() -> Test {
        Test { dir: tempfile::tempdir().unwrap(), files: native().into() }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    /// Writes a.zip with files that contain their own names. A name ending in "/" is a folder.
    fn zip(&self, protection: Option<Protection>, names: &[&str]) {
        self.zip_as("a.zip", protection, names);
    }

    fn zip_as(&self, zip: &str, protection: Option<Protection>, names: &[&str]) {
        let _ = fs::remove_file(self.path(zip));
        let file = File::options().read(true).write(true).create_new(true).open(self.path(zip));
        let mut p = Packer::new(file.unwrap(), protection, Box::new(|e| panic!("{e}")));
        for name in names {
            match name.strip_suffix('/') {
                Some(name) => p.add_dir(name, &meta(FileKind::Dir)).unwrap(),
                None => {
                    let mut body = name.as_bytes();
                    p.add_file(name, &meta(FileKind::File), &mut body, &mut |_| true).unwrap();
                }
            }
        }
        p.finish().unwrap();
    }

    fn run(
        &self,
        kind: OpKind,
        sources: &[&str],
        destination: Option<Destination>,
        answers: &[Answer],
    ) -> (Summary, Vec<Question>) {
        self.run_with(kind, sources, destination, answers, |_| {})
    }

    /// Runs an operation, answering questions in order. Calls `f` before every answer.
    fn run_with(
        &self,
        kind: OpKind,
        sources: &[&str],
        destination: Option<Destination>,
        answers: &[Answer],
        mut f: impl FnMut(&Question),
    ) -> (Summary, Vec<Question>) {
        let sources = sources.iter().map(|s| self.path(s)).collect();
        let mut job = Job::start(self.files.clone(), Request { kind, sources, destination });
        let mut answers = answers.iter();
        let mut asked = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match job.poll() {
                Some(Event::Finished(s)) => {
                    assert_eq!(answers.len(), 0, "unused answers");
                    for e in fs::read_dir(self.dir.path()).unwrap() {
                        let name = e.unwrap().file_name();
                        assert!(!name.to_string_lossy().contains(".partial"), "left {name:?}");
                    }
                    return (s, asked);
                }
                Some(Event::Question(q)) => {
                    f(&q);
                    let answer = answers.next().unwrap_or_else(|| panic!("unexpected {q:?}"));
                    asked.push(q);
                    job.answer(answer.clone());
                }
                None => std::thread::sleep(Duration::from_millis(1)),
            }
            assert!(Instant::now() < deadline, "operation hangs");
        }
    }

    /// Runs an operation that needs no answers and skips nothing.
    fn just(&self, kind: OpKind, sources: &[&str], destination: Option<Destination>) {
        assert_eq!(self.run(kind, sources, destination, &[]).0, Summary::default());
    }

    fn to(&self, p: &str) -> Option<Destination> {
        Some(Destination::Into(self.path(p)))
    }

    fn exact(&self, p: &str) -> Option<Destination> {
        Some(Destination::Exact(self.path(p)))
    }

    /// Everything in an archive, sorted; folders end in "/".
    fn tree(&self, zip: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut todo = vec![self.path(zip)];
        while let Some(dir) = todo.pop() {
            for child in self.files.children(&dir).unwrap() {
                let is_dir = self.files.metadata(&child, false).unwrap().is_dir();
                let name = child.strip_prefix(self.path(zip)).unwrap().to_str().unwrap();
                let name = name.replace(std::path::MAIN_SEPARATOR, "/");
                found.push(format!("{name}{}", if is_dir { "/" } else { "" }));
                if is_dir {
                    todo.push(child);
                }
            }
        }
        found.sort();
        found
    }

    fn read(&self, p: &str) -> String {
        let mut text = String::new();
        let read = self.files.read(&self.path(p), &mut |r| r.read_to_string(&mut text).map(drop));
        read.unwrap_or_else(|e| panic!("{p}: {e}"));
        text
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(self.path("a.zip")).unwrap()
    }

    /// The names of all entries as they are stored.
    fn stored(&self) -> Vec<String> {
        let zip = zip::ZipArchive::new(File::open(self.path("a.zip")).unwrap()).unwrap();
        let mut names: Vec<_> = zip.file_names().map(|n| n.unwrap().into_owned()).collect();
        names.sort();
        names
    }
}

fn message(q: &Question) -> &str {
    match q {
        Question::Error { message, .. } => message,
        q => panic!("{q:?}"),
    }
}

// --- Copying in ---

#[test]
fn copies_into_an_archive() {
    let t = Test::new();
    t.just(OpKind::Copy, &["src/new", "src/dir"], t.to("a.zip"));
    t.just(OpKind::Copy, &["src/new"], t.to("a.zip/d"));
    t.just(OpKind::Copy, &["src/new"], t.to("a.zip/x/y"));
    t.just(OpKind::Copy, &["src/new"], t.exact("a.zip/d/other"));
    let expected = [
        "d/",
        "d/new",
        "d/one",
        "d/other",
        "d/two",
        "dir/",
        "dir/b",
        "dir/deep/",
        "dir/deep/c",
        "new",
        "top",
        "x/",
        "x/y/",
        "x/y/new",
    ];
    assert_eq!(t.tree("a.zip"), expected);
    assert_eq!((t.read("a.zip/dir/deep/c"), t.read("a.zip/d/other")), ("c".into(), "new".into()));
    assert_eq!((t.read("a.zip/top"), t.read("a.zip/d/one")), ("top".into(), "d/one".into()));
    assert!(t.path("src/new").exists());
}

#[test]
fn copies_from_an_archive_into_another() {
    let t = Test::new();
    t.zip_as("b.zip", None, &["top"]);
    t.just(OpKind::Copy, &["a.zip/d"], t.to("b.zip"));
    assert_eq!(t.tree("b.zip"), ["d/", "d/one", "d/two", "top"]);
}

#[test]
fn copies_through_a_link_in_the_archive() {
    let t = Test::new();
    let file = File::options().read(true).write(true).create_new(true).open(t.path("l.zip"));
    let mut p = Packer::new(file.unwrap(), None, Box::new(|e| panic!("{e}")));
    p.add_dir("real", &meta(FileKind::Dir)).unwrap();
    p.add_link("link", Path::new("real"), &meta(FileKind::Link)).unwrap();
    p.finish().unwrap();
    t.just(OpKind::Copy, &["src/new"], t.to("l.zip/link"));
    assert_eq!(t.tree("l.zip"), ["link", "real/", "real/new"]);
}

#[test]
fn a_file_is_no_folder() {
    let t = Test::new();
    let before = t.bytes();
    let (s, asked) = t.run(OpKind::Copy, &["src/new"], t.to("a.zip/top"), &[Answer::Cancel]);
    assert!(s.cancelled && asked.len() == 1);
    assert_eq!(t.bytes(), before);
}

#[test]
fn conflicts_in_an_archive() {
    let t = Test::new();
    fs::create_dir(t.path("src/d")).unwrap();
    for name in ["one", "two", "three"] {
        fs::write(t.path("src/d").join(name), "changed").unwrap();
    }
    // Folders merge.
    let (s, asked) = t.run(OpKind::Copy, &["src/d"], t.to("a.zip"), &[OVERWRITE, SKIP]);
    assert_eq!((s.skipped, asked.len()), (1, 2));
    let Question::Conflict { destination, can_overwrite: true, .. } = &asked[0] else { panic!() };
    assert!(destination.starts_with(t.path("a.zip/d")));
    let mut contents = [t.read("a.zip/d/one"), t.read("a.zip/d/two")];
    contents.sort();
    assert!(contents[0] == "changed" && contents[1].starts_with("d/"), "{contents:?}");
    assert_eq!(t.read("a.zip/d/three"), "changed");
    assert_eq!(t.tree("a.zip"), ["d/", "d/one", "d/three", "d/two", "top"]);

    let rename = [Answer::Rename("two".into()), Answer::Rename("free".into())];
    let (_, asked) = t.run(OpKind::Copy, &["src/new"], t.exact("a.zip/d/one"), &rename);
    assert_eq!((asked.len(), t.read("a.zip/d/free")), (2, "new".into()));

    // A file can't replace a folder, or the other way round.
    fs::write(t.path("d"), "file").unwrap();
    let (_, asked) = t.run(OpKind::Copy, &["d"], t.to("a.zip"), &[SKIP]);
    assert!(matches!(asked[0], Question::Conflict { can_overwrite: false, .. }));
    let (_, asked) = t.run(OpKind::Copy, &["src/d"], t.exact("a.zip/top"), &[SKIP]);
    assert!(matches!(asked[0], Question::Conflict { can_overwrite: false, .. }));
}

#[test]
#[cfg(unix)]
fn a_failed_replacement_keeps_the_old_file() {
    use std::os::unix::fs::PermissionsExt;
    let t = Test::new();
    fs::write(t.path("top"), "unreadable").unwrap();
    fs::set_permissions(t.path("top"), fs::Permissions::from_mode(0o000)).unwrap();
    let sources = ["top", "src/new"];
    let (s, asked) = t.run(OpKind::Copy, &sources, t.to("a.zip"), &[OVERWRITE, SKIP]);
    assert_eq!((s.skipped, asked.len()), (1, 2));
    assert_eq!((t.read("a.zip/top"), t.read("a.zip/new")), ("top".into(), "new".into()));
}

#[test]
fn refuses_the_archive_and_what_it_is_in() {
    let t = Test::new();
    fs::create_dir(t.path("box")).unwrap();
    fs::rename(t.path("a.zip"), t.path("box/a.zip")).unwrap();
    for source in ["box", "box/a.zip"] {
        let (s, asked) = t.run(OpKind::Copy, &[source], t.to("box/a.zip"), &[Answer::Cancel]);
        assert!(s.cancelled, "{source}");
        assert!(matches!(asked[0], Question::Error { choices: Choices::Stop, .. }), "{source}");
    }
}

// --- Adding to an existing ZIP file ---

fn zip_to(t: &Test, protection: Option<Protection>) -> Option<Destination> {
    Some(Destination::Zip { path: t.path("a.zip"), protection })
}

#[test]
fn adds_to_an_existing_zip() {
    let t = Test::new();
    let (s, asked) = t.run(OpKind::Copy, &["src/new"], zip_to(&t, None), &[Answer::Add]);
    assert_eq!(s, Summary::default());
    assert!(matches!(asked[0], Question::ArchiveExists { can_add: true, .. }));
    assert_eq!(t.tree("a.zip"), ["d/", "d/one", "d/two", "new", "top"]);

    fs::write(t.path("a.zip"), "nothing").unwrap();
    let (_, asked) = t.run(OpKind::Copy, &["src/new"], zip_to(&t, None), &[Answer::Cancel]);
    assert!(matches!(asked[0], Question::ArchiveExists { can_add: false, .. }));
}

#[test]
fn added_files_get_the_archives_password_and_method() {
    for (protection, is_aes) in [(aes(), true), (legacy(), false)] {
        let t = Test::new();
        t.zip(protection, &["top"]);
        let password = |p: &str| Answer::Password(Secret(p.into()));
        let answers = [password("wrong"), password("x")];
        let (s, asked) = t.run(OpKind::Copy, &["src/new"], t.to("a.zip"), &answers);
        assert_eq!(s, Summary::default());
        assert!(matches!(asked[0], Question::Password { wrong: false, .. }));
        assert!(matches!(asked[1], Question::Password { wrong: true, .. }));
        // Now it is known.
        t.just(OpKind::Copy, &["src/dir"], t.to("a.zip"));
        assert_eq!((t.read("a.zip/new"), t.read("a.zip/top")), ("new".into(), "top".into()));
        let mut zip = zip::ZipArchive::new(File::open(t.path("a.zip")).unwrap()).unwrap();
        for i in 0..zip.len() {
            let entry = zip.by_index_data(i).unwrap();
            if !entry.is_dir() {
                assert!(entry.encrypted());
                let aes = zip.get_aes_verification_key_and_salt(i).unwrap().is_some();
                assert_eq!(aes, is_aes);
            }
        }
    }
}

#[test]
fn a_typed_password_is_tried_before_asking() {
    let t = Test::new();
    t.zip(legacy(), &["top"]);
    let (s, asked) = t.run(OpKind::Copy, &["src/new"], zip_to(&t, aes()), &[Answer::Add]);
    assert_eq!((s, asked.len()), (Summary::default(), 1));
    assert_eq!(t.read("a.zip/new"), "new");
}

#[test]
fn a_typed_password_protects_only_added_files() {
    let t = Test::new();
    t.run(OpKind::Copy, &["src/new"], zip_to(&t, aes()), &[Answer::Add]);
    assert_eq!(t.read("a.zip/top"), "top");
    let fresh = Files::from(native());
    let zip = t.path("a.zip");
    assert_eq!(fresh.enter(&zip, None).unwrap(), Entered::NeedsPassword { wrong: false });
    assert_eq!(fresh.enter(&zip, Some("x".into())).unwrap(), Entered::Ready { refused: 0 });
}

#[test]
fn debug_hides_a_typed_password() {
    assert!(!format!("{:?}", Answer::Password(Secret("sécret".into()))).contains("cret"));
}

// --- Deleting and making folders ---

#[test]
fn deletes_files_and_folders() {
    let t = Test::new();
    t.zip(None, &["top", "d/one", "d/sub/two", "dd", "e/", "e/x"]);
    t.just(OpKind::Delete, &["a.zip/d", "a.zip/e/x", "a.zip/top"], None);
    assert_eq!(t.tree("a.zip"), ["dd", "e/"]);
    t.just(OpKind::Delete, &["a.zip/e", "a.zip/dd"], None);
    assert_eq!(t.tree("a.zip"), Vec::<String>::new());

    let (_, asked) = t.run(OpKind::Delete, &["a.zip/none"], None, &[SKIP]);
    assert_eq!(asked.len(), 1);
}

#[test]
fn an_emptied_folder_stays() {
    let t = Test::new();
    t.zip(None, &["d/sub/one", "top"]);
    t.just(OpKind::Delete, &["a.zip/d/sub/one"], None);
    assert_eq!(t.tree("a.zip"), ["d/", "d/sub/", "top"]);
}

#[test]
fn deletes_every_entry_of_a_path() {
    let t = Test::new();
    t.zip(None, &["d//one", "d/one", "d\\one", "keep"]);
    t.just(OpKind::Delete, &["a.zip/d/one"], None);
    assert_eq!(t.stored(), ["d/", "keep"]);
}

#[test]
fn deletes_and_makes_folders_without_the_password() {
    let t = Test::new();
    t.zip(aes(), &["top", "other"]);
    t.just(OpKind::Delete, &["a.zip/other"], None);
    t.just(OpKind::MakeDir, &["a.zip/new"], None);
    assert_eq!(t.tree("a.zip"), ["new/", "top"]);
    t.files.enter(&t.path("a.zip"), Some("x".into())).unwrap();
    assert_eq!(t.read("a.zip/top"), "top");
}

#[test]
fn makes_folders() {
    let t = Test::new();
    t.just(OpKind::MakeDir, &["a.zip/x/y", "a.zip/d/z"], None);
    assert_eq!(t.tree("a.zip"), ["d/", "d/one", "d/two", "d/z/", "top", "x/", "x/y/"]);
    let (_, asked) = t.run(OpKind::MakeDir, &["a.zip/d"], None, &[SKIP]);
    assert_eq!(message(&asked[0]), "This name already exists.");
}

#[test]
fn an_archive_has_no_trash() {
    let t = Test::new();
    let before = t.bytes();
    let (_, asked) = t.run(OpKind::Trash, &["a.zip/top"], None, &[SKIP]);
    assert_eq!(message(&asked[0]), format!("A ZIP file has no {TRASH}."));
    assert_eq!(t.bytes(), before);
}

// --- The file itself ---

#[test]
fn keeps_unsafe_and_unrelated_entries() {
    let t = Test::new();
    t.zip(None, &["../out", "a//b", "top"]);
    t.just(OpKind::Delete, &["a.zip/top"], None);
    assert_eq!(t.stored(), ["../out", "a//b"]);
}

#[test]
fn keeps_the_files_own_metadata() {
    let t = Test::new();
    let zip = t.path("a.zip");
    let mut w = zip::ZipWriter::new(File::create(&zip).unwrap());
    w.set_comment("a remark").unwrap();
    w.start_file("top", zip::write::SimpleFileOptions::default()).unwrap();
    w.write_all(b"top").unwrap();
    w.finish().unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    File::options().write(true).open(&zip).unwrap().set_modified(old).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&zip, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    #[cfg(target_os = "macos")]
    {
        let set = std::process::Command::new("/usr/bin/xattr")
            .args(["-w", "com.apple.quarantine", "0081;00000000;Test;"])
            .arg(&zip)
            .status();
        assert!(set.unwrap().success());
    }
    t.just(OpKind::Copy, &["src/new"], t.to("a.zip"));
    let read = zip::ZipArchive::new(File::open(&zip).unwrap()).unwrap();
    assert_eq!(read.comment(), b"a remark");
    let age = zip.metadata().unwrap().modified().unwrap().elapsed().unwrap_or_default();
    assert!(age < Duration::from_secs(60));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(zip.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    #[cfg(target_os = "macos")]
    {
        let mut c = std::process::Command::new("/usr/bin/xattr");
        let mark = c.args(["-p", "com.apple.quarantine"]).arg(&zip).output().unwrap();
        assert!(String::from_utf8_lossy(&mark.stdout).contains("Test"));
    }
}

#[test]
#[cfg(unix)]
fn changes_the_target_of_a_link() {
    let t = Test::new();
    fs::create_dir(t.path("real")).unwrap();
    fs::rename(t.path("a.zip"), t.path("real/b.zip")).unwrap();
    std::os::unix::fs::symlink("real/b.zip", t.path("a.zip")).unwrap();
    t.just(OpKind::Copy, &["src/new"], t.to("a.zip"));
    assert!(t.path("a.zip").symlink_metadata().unwrap().is_symlink());
    assert_eq!(t.tree("real/b.zip"), ["d/", "d/one", "d/two", "new", "top"]);
    assert_eq!(fs::read_dir(t.path("real")).unwrap().count(), 1);
}

#[test]
fn refuses_a_read_only_zip() {
    let t = Test::new();
    let mut permissions = t.path("a.zip").metadata().unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(t.path("a.zip"), permissions).unwrap();
    let before = t.bytes();
    let (s, asked) = t.run(OpKind::Delete, &["a.zip/top"], None, &[Answer::Cancel]);
    assert!(s.cancelled && asked.len() == 1);
    assert_eq!(t.bytes(), before);
}

#[test]
fn refuses_an_archive_with_something_before_it() {
    let t = Test::new();
    let before = [b"#!/bin/sh\n".to_vec(), t.bytes()].concat();
    fs::write(t.path("a.zip"), &before).unwrap();
    let (s, asked) = t.run(OpKind::Delete, &["a.zip/top"], None, &[Answer::Cancel]);
    assert!(s.cancelled && matches!(asked[0], Question::Error { choices: Choices::Stop, .. }));
    assert_eq!(t.bytes(), before);
}

#[test]
fn a_zip_changed_meanwhile_stays() {
    let t = Test::new();
    fs::write(t.path("top"), "changed").unwrap();
    let mut other = Vec::new();
    let answers = [OVERWRITE, Answer::Cancel];
    let (s, asked) = t.run_with(OpKind::Copy, &["top"], t.to("a.zip"), &answers, |q| {
        if matches!(q, Question::Conflict { .. }) {
            t.zip(None, &["from another program"]);
            other = t.bytes();
        }
    });
    assert!(s.cancelled && message(&asked[1]).contains("changed"), "{asked:?}");
    assert_eq!(t.bytes(), other);
}

#[test]
fn cancel_leaves_everything() {
    let t = Test::new();
    fs::write(t.path("top"), "changed").unwrap();
    let before = t.bytes();
    let sources = ["src/new", "src/dir", "top"];
    let (s, _) = t.run(OpKind::Copy, &sources, t.to("a.zip"), &[Answer::Cancel]);
    assert!(s.cancelled);
    assert_eq!(t.bytes(), before);
}

#[test]
fn nothing_to_do_doesnt_rewrite() {
    let t = Test::new();
    fs::write(t.path("top"), "changed").unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let file = File::options().write(true).open(t.path("a.zip")).unwrap();
    file.set_modified(old).unwrap();
    t.run(OpKind::Copy, &["top"], t.to("a.zip"), &[SKIP]);
    assert_eq!(t.path("a.zip").metadata().unwrap().modified().unwrap(), old);
}

#[test]
fn one_operation_at_a_time() {
    let t = Test::new();
    fs::write(t.path("top"), "changed").unwrap();
    let answers = [OVERWRITE];
    t.run_with(OpKind::Copy, &["top"], t.to("a.zip"), &answers, |_| {
        // The first one waits for its answer.
        let (s, asked) = t.run_second(&[Answer::Cancel]);
        assert!(s.cancelled);
        assert_eq!(message(&asked[0]), "Another operation is changing this ZIP file.");
    });
    assert_eq!(t.read("a.zip/top"), "changed");
    t.run_second(&[]);
    assert_eq!(t.tree("a.zip"), ["d/", "d/one", "d/two"]);
}

impl Test {
    fn run_second(&self, answers: &[Answer]) -> (Summary, Vec<Question>) {
        let request = Request {
            kind: OpKind::Delete,
            sources: vec![self.path("a.zip/top")],
            destination: None,
        };
        let mut job = Job::start(self.files.clone(), request);
        let mut asked = Vec::new();
        loop {
            match job.poll() {
                Some(Event::Finished(s)) => return (s, asked),
                Some(Event::Question(q)) => {
                    job.answer(answers[asked.len()].clone());
                    asked.push(q);
                }
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }
}

// --- Moving ---

#[test]
fn moves_out() {
    let t = Test::new();
    t.just(OpKind::Move, &["a.zip/d", "a.zip/top"], t.to("out"));
    assert_eq!((t.read("out/d/one"), t.read("out/top")), ("d/one".into(), "top".into()));
    assert_eq!(t.tree("a.zip"), Vec::<String>::new());
}

#[test]
fn moving_out_keeps_what_was_skipped() {
    let t = Test::new();
    fs::create_dir_all(t.path("out/d")).unwrap();
    fs::write(t.path("out/d/one"), "old").unwrap();
    let (s, _) = t.run(OpKind::Move, &["a.zip/d", "a.zip/top"], t.to("out"), &[SKIP]);
    assert_eq!(s.skipped, 1);
    assert_eq!(t.tree("a.zip"), ["d/", "d/one"]);
    assert_eq!((t.read("out/d/one"), t.read("out/d/two")), ("old".into(), "d/two".into()));
}

#[test]
fn cancelled_move_out_keeps_the_archive() {
    let t = Test::new();
    fs::create_dir(t.path("out")).unwrap();
    fs::write(t.path("out/top"), "old").unwrap();
    let before = t.bytes();
    let (s, _) = t.run(OpKind::Move, &["a.zip/d", "a.zip/top"], t.to("out"), &[Answer::Cancel]);
    assert!(s.cancelled);
    assert_eq!(t.bytes(), before);
}

#[test]
fn an_archive_changed_while_moving_out_stays() {
    let t = Test::new();
    fs::create_dir(t.path("out")).unwrap();
    fs::write(t.path("out/top"), "old").unwrap();
    let answers = [SKIP, Answer::Cancel];
    let mut other = Vec::new();
    let sources = ["a.zip/d", "a.zip/top"];
    let (s, _) = t.run_with(OpKind::Move, &sources, t.to("out"), &answers, |q| {
        if matches!(q, Question::Conflict { .. }) {
            t.zip(None, &["d/one", "d/unseen"]);
            other = t.bytes();
        }
    });
    assert!(s.cancelled);
    assert_eq!(t.bytes(), other);
}

#[test]
fn moves_in_and_deletes_the_sources() {
    let t = Test::new();
    fs::write(t.path("top"), "changed").unwrap();
    let (s, _) = t.run(OpKind::Move, &["src/new", "src/dir", "top"], t.to("a.zip"), &[SKIP]);
    assert_eq!(s.skipped, 1);
    let expected =
        ["d/", "d/one", "d/two", "dir/", "dir/b", "dir/deep/", "dir/deep/c", "new", "top"];
    assert_eq!(t.tree("a.zip"), expected);
    assert_eq!(fs::read_dir(t.path("src")).unwrap().count(), 0);
    assert_eq!(t.read("top"), "changed");
}

#[test]
fn moves_between_archives() {
    let t = Test::new();
    t.zip_as("b.zip", None, &["d/two"]);
    let (s, _) = t.run(OpKind::Move, &["a.zip/d", "a.zip/top"], t.to("b.zip"), &[SKIP]);
    assert_eq!(s.skipped, 1);
    assert_eq!(t.tree("b.zip"), ["d/", "d/one", "d/two", "top"]);
    assert_eq!(t.tree("a.zip"), ["d/", "d/two"]);
}

#[test]
fn moves_into_a_new_zip_from_an_archive() {
    let t = Test::new();
    let new = Some(Destination::Zip { path: t.path("b.zip"), protection: None });
    t.just(OpKind::Move, &["a.zip/d"], new);
    assert_eq!(t.tree("b.zip"), ["d/", "d/one", "d/two"]);
    assert_eq!(t.tree("a.zip"), ["top"]);
}

#[test]
fn renames_a_file_and_a_folder() {
    let t = Test::new();
    // No password is known, and none is needed.
    t.zip(aes(), &["top", "d/", "d//one", "d/one", "d/sub/two"]);
    t.just(OpKind::Move, &["a.zip/top"], t.exact("a.zip/töp"));
    t.just(OpKind::Move, &["a.zip/d"], t.exact("a.zip/e"));
    t.just(OpKind::Move, &["a.zip/e/sub/two"], t.to("a.zip"));
    assert_eq!(t.tree("a.zip"), ["e/", "e/one", "e/sub/", "two", "töp"]);
    t.files.enter(&t.path("a.zip"), Some("x".into())).unwrap();
    assert_eq!((t.read("a.zip/töp"), t.read("a.zip/e/one")), ("top".into(), "d/one".into()));
}

#[test]
fn renames_onto_a_taken_name() {
    let t = Test::new();
    let (_, asked) = t.run(OpKind::Move, &["a.zip/d/one"], t.exact("a.zip/top"), &[OVERWRITE]);
    assert_eq!((asked.len(), t.read("a.zip/top")), (1, "d/one".into()));
    let other = [Answer::Rename("free".into())];
    t.run(OpKind::Move, &["a.zip/d/two"], t.exact("a.zip/top"), &other);
    assert_eq!(t.tree("a.zip"), ["d/", "free", "top"]);
    assert_eq!((t.read("a.zip/top"), t.read("a.zip/free")), ("d/one".into(), "d/two".into()));
}

#[test]
fn folders_merge_when_moving_within_an_archive() {
    let t = Test::new();
    t.zip(None, &["x/d/one", "x/d/new", "x/d/sub/deep", "d/one", "d/two"]);
    let (s, _) = t.run(OpKind::Move, &["a.zip/x/d"], t.to("a.zip"), &[SKIP]);
    assert_eq!(s.skipped, 1);
    let expected =
        ["d/", "d/new", "d/one", "d/sub/", "d/sub/deep", "d/two", "x/", "x/d/", "x/d/one"];
    assert_eq!(t.tree("a.zip"), expected);
    assert_eq!(t.read("a.zip/d/one"), "d/one");
}

#[test]
fn two_folders_merge_in_one_move() {
    let t = Test::new();
    t.zip(None, &["x/d/one", "y/d/one", "y/d/two", "to/"]);
    let sources = ["a.zip/x/d", "a.zip/y/d"];
    t.run(OpKind::Move, &sources, t.to("a.zip/to"), &[OVERWRITE]);
    assert_eq!(t.tree("a.zip"), ["to/", "to/d/", "to/d/one", "to/d/two", "x/", "y/"]);
    assert_eq!(t.read("a.zip/to/d/one"), "y/d/one");
}

#[test]
fn refuses_a_folder_into_itself() {
    let t = Test::new();
    let before = t.bytes();
    for kind in [OpKind::Copy, OpKind::Move] {
        for to in [t.to("a.zip/d"), t.to("a.zip/d/x"), t.to("a.zip")] {
            let (s, asked) = t.run(kind, &["a.zip/d"], to, &[SKIP]);
            assert_eq!((s.skipped, asked.len()), (1, 1));
            assert!(message(&asked[0]).contains("itself") || message(&asked[0]).contains("same"));
        }
        let (s, _) = t.run(kind, &["a.zip/top"], t.to("a.zip"), &[SKIP]);
        assert_eq!(s.skipped, 1);
    }
    assert_eq!(t.bytes(), before);
}

#[test]
fn copies_within_an_archive() {
    let t = Test::new();
    t.just(OpKind::Copy, &["a.zip/d"], t.exact("a.zip/e"));
    t.just(OpKind::Copy, &["a.zip/top"], t.to("a.zip/d"));
    assert_eq!(t.tree("a.zip"), ["d/", "d/one", "d/top", "d/two", "e/", "e/one", "e/two", "top"]);
    assert_eq!(t.read("a.zip/e/one"), "d/one");
}

// --- Found in review ---

#[test]
fn refuses_to_lead_out_of_the_archive() {
    let t = Test::new();
    let before = t.bytes();
    for to in ["a.zip/..", "a.zip/x/../y"] {
        let (s, asked) = t.run(OpKind::Move, &["src/new"], t.to(to), &[SKIP]);
        assert_eq!((s.skipped, asked.len()), (1, 1), "{to}");
    }
    t.run(OpKind::Move, &["a.zip/top"], t.exact("a.zip/x/../y"), &[SKIP]);
    assert_eq!((t.bytes(), t.read("src/new")), (before, "new".into()));
}

#[test]
fn an_outdated_password_isnt_used() {
    let t = Test::new();
    t.zip(aes(), &["top"]);
    let zip = t.path("a.zip");
    t.files.enter(&zip, Some("x".into())).unwrap();
    // Another archive takes its place.
    t.zip(Some(Protection { method: Encryption::Aes256, password: "y".into() }), &["other"]);
    let answers = [Answer::Password(Secret("y".into()))];
    let (s, asked) = t.run(OpKind::Copy, &["src/new"], t.to("a.zip"), &answers);
    assert_eq!((s, asked.len()), (Summary::default(), 1));
    assert_eq!((t.read("a.zip/new"), t.read("a.zip/other")), ("new".into(), "other".into()));
}

#[test]
fn refuses_a_program_that_the_offsets_count() {
    let t = Test::new();
    let mut file = File::create(t.path("a.zip")).unwrap();
    file.write_all(b"#!/bin/sh\n").unwrap();
    let mut w = zip::ZipWriter::new(file);
    w.start_file("top", zip::write::SimpleFileOptions::default()).unwrap();
    w.finish().unwrap();
    let before = t.bytes();
    let (s, _) = t.run(OpKind::Delete, &["a.zip/top"], None, &[Answer::Cancel]);
    assert!(s.cancelled);
    assert_eq!(t.bytes(), before);
}

#[test]
fn moving_out_never_replaces_the_archive_itself() {
    let t = Test::new();
    t.zip(None, &["a.zip", "b", "c"]);
    fs::write(t.path("b"), "old").unwrap();
    let all = [Answer::Overwrite { all: true }, SKIP];
    // "b" comes first, so "all" is already given when the archive's turn comes.
    let sources = ["a.zip/b", "a.zip/a.zip", "a.zip/c"];
    let (s, asked) = t.run(OpKind::Move, &sources, t.to(""), &all);
    assert_eq!(s.skipped, 1);
    assert!(matches!(asked[1], Question::Conflict { can_overwrite: false, .. }));
    assert_eq!(t.tree("a.zip"), ["a.zip"]);
    assert_eq!((t.read("b"), t.read("c")), ("b".into(), "c".into()));
}

#[test]
#[cfg(unix)]
fn the_unfinished_archive_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let t = Test::new();
    fs::write(t.path("top"), "changed").unwrap();
    let mut seen = 0;
    let sources = ["src/new", "top"];
    t.run_with(OpKind::Copy, &sources, t.to("a.zip"), &[SKIP], |_| {
        for e in fs::read_dir(t.dir.path()).unwrap().map(Result::unwrap) {
            if e.file_name().to_string_lossy().contains(".partial") {
                assert_eq!(e.metadata().unwrap().permissions().mode() & 0o777, 0o600);
                seen += 1;
            }
        }
    });
    assert_eq!(seen, 1);
    // A new one gets the usual permissions in the end.
    let new = Some(Destination::Zip { path: t.path("new.zip"), protection: None });
    t.just(OpKind::Copy, &["src/new"], new);
    let mode = |p: &str| t.path(p).metadata().unwrap().permissions().mode();
    assert_eq!(mode("new.zip"), mode("src/new"));
}

// --- Extended attributes ---

/// The names of the attributes that an archive has for an item.
fn attributes(t: &Test, path: &str) -> Vec<String> {
    let found = t.files.attributes(&t.path(path)).unwrap();
    found.into_iter().map(|(name, _)| name).collect()
}

impl Test {
    /// Writes an archive as Archive Utility does. Every item has an attribute with its own name.
    fn mac_zip(&self, zip: &str, protection: Option<Protection>, names: &[&str]) {
        let _ = fs::remove_file(self.path(zip));
        let file = File::options().read(true).write(true).create_new(true).open(self.path(zip));
        let mut p = Packer::new(file.unwrap(), protection, Box::new(|e| panic!("{e}")));
        p.add_dir("__MACOSX", &meta(FileKind::Dir)).unwrap();
        for name in names {
            let item = Path::new(name.trim_end_matches('/'));
            if name.ends_with('/') {
                p.add_dir(item.to_str().unwrap(), &meta(FileKind::Dir)).unwrap();
                p.add_dir(&format!("__MACOSX/{}", item.display()), &meta(FileKind::Dir)).unwrap();
            } else {
                let mut body = name.as_bytes();
                p.add_file(name, &meta(FileKind::File), &mut body, &mut |_| true).unwrap();
            }
            let data = apple_double::write(&vec![(item.display().to_string(), vec![1])]);
            let place = apple_double::place(item).unwrap();
            let place = tfm_core::pack::entry_name(&place).unwrap();
            p.add_file(&place, &meta(FileKind::File), &mut &data[..], &mut |_| true).unwrap();
        }
        p.finish().unwrap();
    }
}

#[test]
fn attributes_follow_renamed_items() {
    let t = Test::empty();
    t.mac_zip("a.zip", None, &["d/", "d/one", "d/two", "x"]);
    t.just(OpKind::Move, &["a.zip/d"], t.exact("a.zip/new"));
    t.just(OpKind::Move, &["a.zip/new/one"], t.to("a.zip"));
    assert_eq!(attributes(&t, "a.zip/new"), ["d"]);
    assert_eq!(attributes(&t, "a.zip/new/two"), ["d/two"]);
    assert_eq!(attributes(&t, "a.zip/one"), ["d/one"]);
    // Replacing a file replaces its attributes.
    t.run(OpKind::Move, &["a.zip/one"], t.exact("a.zip/x"), &[OVERWRITE]);
    assert_eq!(attributes(&t, "a.zip/x"), ["d/one"]);
    let expected = [
        "__MACOSX/",
        "__MACOSX/._new",
        "__MACOSX/._x",
        "__MACOSX/new/",
        "__MACOSX/new/._two",
        "new/",
        "new/two",
        "x",
    ];
    assert_eq!(t.stored(), expected);
}

#[test]
fn attributes_go_with_deleted_items() {
    let t = Test::empty();
    t.mac_zip("a.zip", None, &["d/", "d/one", "x"]);
    t.just(OpKind::Delete, &["a.zip/d/one"], None);
    assert_eq!(t.stored(), ["__MACOSX/", "__MACOSX/._d", "__MACOSX/._x", "d/", "x"]);
    t.just(OpKind::Delete, &["a.zip/d", "a.zip/x"], None);
    assert!(t.stored().is_empty(), "{:?}", t.stored());
}

#[test]
fn a_replaced_file_loses_the_old_attributes() {
    let t = Test::empty();
    t.mac_zip("a.zip", None, &["d/", "d/new"]);
    fs::write(t.path("new"), "other").unwrap();
    t.run(OpKind::Copy, &["new"], t.to("a.zip/d"), &[OVERWRITE]);
    assert_eq!((t.read("a.zip/d/new"), attributes(&t, "a.zip/d/new")), ("other".into(), vec![]));
}

#[test]
fn attributes_go_into_other_archives() {
    let t = Test::empty();
    t.mac_zip("b.zip", None, &["d/", "d/one", "x"]);
    t.zip(aes(), &["top"]);
    t.files.enter(&t.path("a.zip"), Some("x".into())).unwrap();
    // Also if the folder with them is copied as well, in either order.
    let both = [["b.zip/d", "b.zip/__MACOSX"], ["b.zip/__MACOSX", "b.zip/d"]];
    for (sources, to) in both.iter().zip([t.to("a.zip/first"), t.to("a.zip")]) {
        t.just(OpKind::Copy, sources, to);
    }
    assert_eq!(attributes(&t, "a.zip/d/one"), ["d/one"]);
    assert_eq!(attributes(&t, "a.zip/first/d"), ["d"]);
    let mut zip = zip::ZipArchive::new(File::open(t.path("a.zip")).unwrap()).unwrap();
    let index = zip.index_for_name("__MACOSX/d/._one").unwrap();
    assert!(zip.by_index_raw(index).unwrap().encrypted());
    t.just(OpKind::Move, &["b.zip/d"], t.to("a.zip/moved"));
    assert_eq!(attributes(&t, "a.zip/moved/d/one"), ["d/one"]);
    assert_eq!(t.tree("b.zip"), ["__MACOSX/", "__MACOSX/._x", "x"]);
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::process::Command;

    const TAGS: &str = "com.apple.metadata:_kMDItemUserTags";

    fn does(program: &str, args: &[&str], path: &Path) -> String {
        let out = Command::new(program).args(args).arg(path).output().unwrap();
        assert!(out.status.success(), "{program} {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn xattr(args: &[&str], path: &Path) -> String {
        does("/usr/bin/xattr", args, path).trim().into()
    }

    /// The folder src from `Test::new`, with attributes.
    fn tagged() -> Test {
        let t = Test::new();
        xattr(&["-w", TAGS, "Red"], &t.path("src/new"));
        xattr(&["-w", "com.apple.metadata:kMDItemWhereFroms", "secret"], &t.path("src/new"));
        xattr(&["-w", "user.x", "deep"], &t.path("src/dir/deep/c"));
        xattr(&["-w", "com.apple.ResourceFork", "fork"], &t.path("src/dir/deep/c"));
        xattr(&["-w", TAGS, "Blue"], &t.path("src/dir"));
        fs::set_permissions(t.path("src/new"), std::os::unix::fs::PermissionsExt::from_mode(0o444))
            .unwrap();
        t
    }

    fn check(t: &Test, folder: &str) {
        let at = |p: &str| t.path(&format!("{folder}/{p}"));
        assert_eq!(xattr(&["-p", TAGS], &at("new")), "Red");
        assert_eq!(xattr(&["-p", TAGS], &at("dir")), "Blue");
        assert_eq!(xattr(&["-p", "user.x"], &at("dir/deep/c")), "deep");
        assert_eq!(xattr(&["-p", "com.apple.ResourceFork"], &at("dir/deep/c")), "fork");
        assert_eq!(fs::read_to_string(at("new")).unwrap(), "new");
    }

    /// Not for what `ditto` unpacks, whose dates are an hour off in the other half of the year.
    fn check_date(t: &Test, folder: &str) {
        let at = |p: &str| t.path(&format!("{folder}/{p}"));
        let modified = |p: PathBuf| {
            let time = p.metadata().unwrap().modified().unwrap();
            time.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs()
        };
        assert_eq!(modified(at("dir/deep/c")), modified(t.path("reference")));
    }

    fn with_date(t: &Test) {
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        fs::write(t.path("reference"), "").unwrap();
        for p in ["src/dir/deep/c", "reference"] {
            File::options().write(true).open(t.path(p)).unwrap().set_modified(old).unwrap();
        }
    }

    #[test]
    fn tags_survive_a_zip_file() {
        for protection in [None, aes()] {
            let t = tagged();
            with_date(&t);
            let to = Destination::Zip { path: t.path("n.zip"), protection };
            t.just(OpKind::Copy, &["src/new", "src/dir"], Some(to));
            t.files.enter(&t.path("n.zip"), Some("x".into())).unwrap();
            assert_eq!(attributes(&t, "n.zip/dir/b"), Vec::<String>::new());
            fs::create_dir(t.path("out")).unwrap();
            t.just(OpKind::Copy, &["n.zip/new", "n.zip/dir"], t.to("out"));
            check(&t, "out");
            check_date(&t, "out");
            assert!(!xattr(&[], &t.path("out/new")).contains("WhereFroms"));
        }
    }

    #[test]
    fn macos_reads_the_tags() {
        let t = tagged();
        let to = Destination::Zip { path: t.path("n.zip"), protection: None };
        t.just(OpKind::Move, &["src/new", "src/dir"], Some(to));
        let zip = t.path("n.zip");
        does("/usr/bin/ditto", &["-x", "-k", zip.to_str().unwrap()], &t.path("out"));
        check(&t, "out");
        assert!(!t.path("out/__MACOSX").exists());
    }

    #[test]
    fn reads_the_tags_from_macos() {
        let t = tagged();
        let src = t.path("src");
        let args = ["-c", "-k", "--sequesterRsrc", src.to_str().unwrap()];
        does("/usr/bin/ditto", &args, &t.path("n.zip"));
        fs::create_dir(t.path("out")).unwrap();
        t.just(OpKind::Copy, &["n.zip/new", "n.zip/dir"], t.to("out"));
        check(&t, "out");
    }
}
