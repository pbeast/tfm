//! Files on a server, with the system's own `sftp-server` started directly.
#![cfg(unix)]

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tfm_core::files::Files;
use tfm_core::ops::*;
use tfm_core::platform::{TRASH, native};
use tfm_core::sftp::address;
use tfm_core::sftp::client::Client;

#[path = "common/server.rs"]
mod server;
use server::*;

fn bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

#[test]
fn writes_and_reads_a_large_file() {
    let (dir, client) = (tempfile::tempdir().unwrap(), client());
    let path = dir.path().join("large");
    let content: Vec<u8> = (0..20_000_001u32).map(|i| (i % 251) as u8).collect();
    let mut file = client.create_new(bytes(&path), 0o600).unwrap();
    file.write_all(&content).unwrap();
    assert_eq!(file.finish().unwrap(), content.len() as u64);
    assert!(fs::read(&path).unwrap() == content);
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let mut got = Vec::new();
    client.open(bytes(&path)).unwrap().read_to_end(&mut got).unwrap();
    assert!(got == content);
}

#[test]
fn create_new_refuses_an_existing_file() {
    let (dir, client) = (tempfile::tempdir().unwrap(), client());
    let path = dir.path().join("a");
    fs::write(&path, "old").unwrap();
    assert!(client.create_new(bytes(&path), 0o600).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "old");
}

#[test]
fn rename_refuses_and_posix_rename_replaces() {
    let (dir, client) = (tempfile::tempdir().unwrap(), client());
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    fs::write(&a, "a").unwrap();
    fs::write(&b, "b").unwrap();
    assert!(client.rename(bytes(&a), bytes(&b)).is_err());
    assert_eq!(fs::read_to_string(&b).unwrap(), "b");
    assert!(client.has("posix-rename@openssh.com"));
    client.posix_rename(bytes(&a), bytes(&b)).unwrap();
    assert_eq!(fs::read_to_string(&b).unwrap(), "a");
    assert!(!a.exists());
}

#[test]
fn lists_a_folder_with_attributes() {
    let (dir, client) = (tempfile::tempdir().unwrap(), client());
    let name = "e\u{301} \n x";
    fs::write(dir.path().join(name), "123").unwrap();
    for i in 0..500 {
        fs::write(dir.path().join(format!("{i}")), "").unwrap();
    }
    let list = client.list(bytes(dir.path())).unwrap();
    assert_eq!(list.len(), 501);
    let entry = list.iter().find(|e| e.name == name.as_bytes()).unwrap();
    assert_eq!(entry.attrs.size, Some(3));
    assert_eq!(entry.attrs.mode.unwrap() & 0o170_000, 0o100_000);
    let error = client.list(bytes(&dir.path().join("none"))).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}

#[test]
fn links_lead_where_they_should() {
    let (dir, client) = (tempfile::tempdir().unwrap(), client());
    let link = dir.path().join("link");
    client.symlink(b"target", bytes(&link)).unwrap();
    assert_eq!(fs::read_link(&link).unwrap(), Path::new("target"));
    assert_eq!(client.read_link(bytes(&link)).unwrap(), b"target");
    assert_eq!(client.lstat(bytes(&link)).unwrap().mode.unwrap() & 0o170_000, 0o120_000);
    assert_eq!(client.stat(bytes(&link)).unwrap_err().kind(), io::ErrorKind::NotFound);
}

#[test]
fn makes_changes_and_removes() {
    let (dir, client) = (tempfile::tempdir().unwrap(), client());
    let (sub, file) = (dir.path().join("sub"), dir.path().join("f"));
    client.make_dir(bytes(&sub), 0o700).unwrap();
    assert_eq!(sub.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    fs::write(&file, "x").unwrap();
    let attrs = tfm_core::sftp::client::Attrs {
        size: None,
        mode: Some(0o640),
        modified: Some(1_000_000_000),
    };
    client.set_attrs(bytes(&file), &attrs).unwrap();
    let meta = file.metadata().unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o640);
    let since = meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap();
    assert_eq!(since.as_secs(), 1_000_000_000);
    let found = client.stat_all(&[bytes(&file).to_vec(), b"/none/x".to_vec()]);
    assert_eq!(found[0].as_ref().unwrap().size, Some(1));
    assert!(found[1].is_err());
    client.remove(bytes(&file)).unwrap();
    client.remove_dir(bytes(&sub)).unwrap();
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    let real = dir.path().canonicalize().unwrap();
    assert_eq!(client.real_path(bytes(dir.path())).unwrap(), bytes(&real));
}

// --- Operations ---

/// left/ on this computer, and there/ that the server `web` shows.
struct Setup {
    dir: tempfile::TempDir,
    files: Files,
}

impl Setup {
    fn new() -> Setup {
        Setup::with(client())
    }

    fn with(client: Client) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("here")).unwrap();
        fs::create_dir(dir.path().join("there")).unwrap();
        let files = Files::from(native());
        files.remotes().insert("web", connection("web.example", client));
        Setup { dir, files }
    }

    fn path(&self, path: &str) -> PathBuf {
        // On macOS, the folder for temporary files is behind a link.
        self.dir.path().canonicalize().unwrap().join(path)
    }

    fn on(&self, server: &str, path: &str) -> PathBuf {
        address::join(server, bytes(&self.path(path))).unwrap()
    }

    fn web(&self, path: &str) -> PathBuf {
        self.on("web", path)
    }

    fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap()
    }

    fn start(&self, kind: OpKind, sources: &[PathBuf], destination: Option<Destination>) -> Job {
        let request = Request { kind, sources: sources.to_vec(), destination };
        Job::start(self.files.clone(), request)
    }

    /// Runs an operation, answering questions in order.
    fn run(
        &self,
        kind: OpKind,
        sources: &[PathBuf],
        destination: Option<Destination>,
        answers: &[Answer],
    ) -> (Summary, Vec<Question>) {
        let mut job = self.start(kind, sources, destination);
        let mut answers = answers.iter();
        let mut asked = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match job.poll() {
                Some(Event::Finished(s)) => {
                    assert_eq!(answers.len(), 0, "unused answers, asked {asked:?}");
                    return (s, asked);
                }
                Some(Event::Question(q)) => {
                    let answer = answers.next().unwrap_or_else(|| panic!("unexpected {q:?}"));
                    asked.push(q);
                    job.answer(answer.clone());
                }
                None => std::thread::sleep(Duration::from_millis(1)),
            }
            assert!(Instant::now() < deadline, "operation hangs");
        }
    }

    /// Runs one that has nothing to ask and skips nothing.
    fn does(&self, kind: OpKind, sources: &[PathBuf], destination: Option<Destination>) {
        assert_eq!(self.run(kind, sources, destination, &[]).0, Summary::default());
    }

    fn no_leftovers(&self) {
        let mut folders = vec![self.path("")];
        while let Some(folder) = folders.pop() {
            for item in fs::read_dir(folder).unwrap() {
                let item = item.unwrap();
                assert!(!item.file_name().to_string_lossy().contains(".partial"), "{item:?}");
                if item.file_type().unwrap().is_dir() {
                    folders.push(item.path());
                }
            }
        }
    }
}

fn into(p: PathBuf) -> Option<Destination> {
    Some(Destination::Into(p))
}

const SKIP: Answer = Answer::Skip { all: false };
const OVERWRITE: Answer = Answer::Overwrite { all: false };

fn message(q: &Question) -> &str {
    match q {
        Question::Error { message, .. } => message,
        _ => panic!("{q:?}"),
    }
}

#[test]
fn copies_a_tree_to_a_server_and_back() {
    let t = Setup::new();
    t.write("here/dir/deep/a", "a");
    t.write("here/dir/empty", "");
    let mode = |path: &str| t.path(path).metadata().unwrap().permissions().mode() & 0o777;
    let time = |path: &str| {
        let time = t.path(path).metadata().unwrap().modified().unwrap();
        time.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
    };
    std::os::unix::fs::symlink("deep/a", t.path("here/dir/link")).unwrap();
    fs::set_permissions(t.path("here/dir/deep/a"), fs::Permissions::from_mode(0o640)).unwrap();
    let old = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::open(t.path("here/dir/deep/a")).unwrap().set_modified(old).unwrap();
    fs::File::open(t.path("here/dir/deep")).unwrap().set_modified(old).unwrap();
    fs::set_permissions(t.path("here/dir/deep"), fs::Permissions::from_mode(0o750)).unwrap();

    t.does(OpKind::Copy, &[t.path("here/dir")], into(t.web("there")));
    t.does(OpKind::Copy, &[t.web("there/dir")], into(t.path("back/new")));
    for copy in ["there/dir", "back/new/dir"] {
        assert_eq!(t.read(&format!("{copy}/deep/a")), "a");
        assert_eq!(t.read(&format!("{copy}/empty")), "");
        let link = fs::read_link(t.path(&format!("{copy}/link"))).unwrap();
        assert_eq!(link, Path::new("deep/a"));
        assert_eq!(
            (mode(&format!("{copy}/deep/a")), mode(&format!("{copy}/deep"))),
            (0o640, 0o750)
        );
        assert_eq!(time(&format!("{copy}/deep/a")), 1_000_000_000);
        assert_eq!(time(&format!("{copy}/deep")), 1_000_000_000);
    }
    t.no_leftovers();
}

#[test]
fn copies_and_moves_between_two_servers() {
    let t = Setup::new();
    t.files.remotes().insert("nas", connection("nas.example", client()));
    t.write("there/dir/a", "a");
    t.does(OpKind::Copy, &[t.web("there/dir")], into(t.on("nas", "copy")));
    assert_eq!((t.read("copy/dir/a"), t.read("there/dir/a")), ("a".into(), "a".into()));
    t.does(OpKind::Move, &[t.web("there/dir")], into(t.on("nas", "moved")));
    assert_eq!(t.read("moved/dir/a"), "a");
    assert!(!t.path("there/dir").exists());
}

#[test]
fn moving_deletes_the_source_only_when_complete() {
    let t = Setup::new();
    t.write("here/dir/good", "1");
    t.write("here/dir/bad", "2");
    fs::set_permissions(t.path("here/dir/bad"), fs::Permissions::from_mode(0o0)).unwrap();
    let sources = [t.path("here/dir")];
    let (s, _) = t.run(OpKind::Move, &sources, into(t.web("there")), &[SKIP]);
    assert_eq!(s.skipped, 1);
    assert!(t.path("here/dir/bad").exists() && !t.path("here/dir/good").exists());
    assert_eq!(t.read("there/dir/good"), "1");
}

#[test]
fn moving_on_one_server_renames() {
    use std::os::unix::fs::MetadataExt;
    let t = Setup::new();
    t.write("there/dir/a", "a");
    let inode = |p: &str| t.path(p).metadata().unwrap().ino();
    let before = inode("there/dir/a");
    t.does(OpKind::Move, &[t.web("there/dir")], into(t.web("there/new")));
    assert_eq!(inode("there/new/dir/a"), before);
}

#[test]
fn conflicts_ask_and_skip_leaves_the_file() {
    let t = Setup::new();
    t.write("here/a", "new");
    t.write("there/a", "old");
    let a = [t.path("here/a")];
    let (s, asked) = t.run(OpKind::Copy, &a, into(t.web("there")), &[SKIP]);
    assert_eq!((s.skipped, t.read("there/a")), (1, "old".into()));
    assert!(
        matches!(&asked[0], Question::Conflict { destination_info, .. } if destination_info.size == 3)
    );
    t.run(OpKind::Copy, &a, into(t.web("there")), &[OVERWRITE]);
    assert_eq!(t.read("there/a"), "new");
    t.write("there/b", "b");
    // Also when the server only has to rename.
    let (_, asked) = t.run(
        OpKind::Move,
        &[t.web("there/b")],
        Some(Destination::Exact(t.web("there/a"))),
        &[SKIP],
    );
    assert_eq!((asked.len(), t.read("there/a")), (1, "new".into()));
    t.no_leftovers();
}

#[test]
fn overwriting_works_without_posix_rename() {
    let t = Setup::with(client_through(false, |_, _| Fate::Pass));
    t.write("here/a", "new");
    t.write("there/a", "old");
    t.run(OpKind::Copy, &[t.path("here/a")], into(t.web("there")), &[OVERWRITE]);
    assert_eq!(t.read("there/a"), "new");
    t.no_leftovers();
}

#[test]
fn a_failed_overwrite_puts_the_old_file_back() {
    let mut renames = 0;
    let t = Setup::with(client_through(false, move |kind, _| {
        renames += usize::from(kind == RENAME);
        // The first one puts the old file aside.
        if kind == RENAME && renames == 2 { status(4, "Failure") } else { Fate::Pass }
    }));
    t.write("here/a", "new");
    t.write("there/a", "old");
    let (s, _) = t.run(OpKind::Copy, &[t.path("here/a")], into(t.web("there")), &[OVERWRITE, SKIP]);
    assert_eq!((s.skipped, t.read("there/a")), (1, "old".into()));
    t.no_leftovers();
}

#[test]
fn moving_onto_itself_under_two_names_is_refused() {
    let t = Setup::new();
    t.files.remotes().insert("nas", connection("nas.example", client()));
    t.files.remotes().insert("again", connection("WEB.example", client()));
    t.write("there/a", "precious");
    for (from, to) in [("web", "nas"), ("web", "again"), ("web", "web")] {
        let from = [t.on(from, "there/a")];
        let answers: &[Answer] = if to == "nas" { &[OVERWRITE, SKIP] } else { &[SKIP] };
        let (s, asked) = t.run(OpKind::Move, &from, into(t.on(to, "there")), answers);
        assert_eq!(s.skipped, 1);
        assert!(message(asked.last().unwrap()).contains("same file"), "{asked:?}");
        assert_eq!(t.read("there/a"), "precious", "{to}");
    }
    // The same through this computer's own disk.
    let (_, asked) =
        t.run(OpKind::Move, &[t.path("there/a")], into(t.web("there")), &[OVERWRITE, SKIP]);
    assert!(message(asked.last().unwrap()).contains("same file"), "{asked:?}");
    assert_eq!(t.read("there/a"), "precious");
    t.no_leftovers();
}

#[test]
fn a_folder_cannot_go_into_itself() {
    let t = Setup::new();
    t.files.remotes().insert("nas", connection("nas.example", client()));
    t.write("there/dir/sub/a", "a");
    let cases = [
        (t.web("there/dir"), t.web("there/dir/sub")),
        (t.web("there/dir"), t.on("nas", "there/dir/sub")),
        (t.path("there/dir"), t.web("there/dir/sub")),
        (t.web("there/dir"), t.path("there/dir/sub")),
    ];
    for (from, to) in cases {
        let (_, asked) = t.run(OpKind::Copy, std::slice::from_ref(&from), into(to), &[SKIP]);
        assert!(message(&asked[0]).contains("into itself"), "{from:?}: {asked:?}");
    }
    assert_eq!(fs::read_dir(t.path("there/dir/sub")).unwrap().count(), 1);
    // A folder with the same path on another computer is no problem. Here they only look the same.
    t.does(OpKind::Copy, &[t.web("there/dir")], into(t.path("here")));
}

#[test]
fn deleting_does_not_follow_links() {
    let t = Setup::new();
    t.write("there/dir/a", "a");
    t.write("there/kept/b", "b");
    std::os::unix::fs::symlink(t.path("there/kept"), t.path("there/dir/link")).unwrap();
    t.does(OpKind::Delete, &[t.web("there/dir")], None);
    assert!(!t.path("there/dir").exists());
    assert_eq!(t.read("there/kept/b"), "b");
}

#[test]
fn a_server_has_no_trash() {
    let t = Setup::new();
    t.write("there/a", "a");
    let (_, asked) = t.run(OpKind::Trash, &[t.web("there/a")], None, &[SKIP]);
    assert_eq!(message(&asked[0]), format!("A server has no {TRASH}."));
    assert!(t.path("there/a").exists());
}

/// Cuts the connection after this many bytes of writing.
fn cut_after(bytes: usize) -> Client {
    let mut written = 0;
    client_through(true, move |kind, body| {
        written += if kind == WRITE { body.len() } else { 0 };
        if written > bytes { Fate::Cut } else { Fate::Pass }
    })
}

#[test]
fn a_cut_connection_keeps_the_old_file() {
    let t = Setup::with(cut_after(1_000_000));
    t.write("here/a", vec![1; 5_000_000]);
    t.write("there/a", "old");
    let (s, asked) =
        t.run(OpKind::Copy, &[t.path("here/a")], into(t.web("there")), &[OVERWRITE, SKIP]);
    assert_eq!((s.skipped, t.read("there/a")), (1, "old".into()));
    match &asked[1] {
        Question::Error { disconnected, message, .. } => {
            assert_eq!(disconnected.as_deref(), Some("web"));
            assert!(message.contains("An unfinished copy is left: .tfm-"), "{message}");
        }
        q => panic!("{q:?}"),
    }
}

#[test]
fn retrying_on_a_new_connection_completes_the_copy() {
    let t = Setup::with(cut_after(1_000_000));
    let content: Vec<u8> = (0..5_000_000u32).map(|i| (i % 251) as u8).collect();
    t.write("here/a", &content);
    let mut job = t.start(OpKind::Copy, &[t.path("here/a")], into(t.web("there")));
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut asked = 0;
    let summary = loop {
        match job.poll() {
            Some(Event::Finished(s)) => break s,
            Some(Event::Question(_)) => {
                asked += 1;
                t.files.remotes().insert("web", connection("web.example", client()));
                job.answer(Answer::Retry);
            }
            None => std::thread::sleep(Duration::from_millis(1)),
        }
        assert!(Instant::now() < deadline, "operation hangs");
    };
    assert_eq!((summary, asked), (Summary::default(), 1));
    assert!(fs::read(t.path("there/a")).unwrap() == content);
    // What the lost connection left behind is gone as well.
    t.no_leftovers();
}

#[test]
fn a_lost_connection_is_asked_about_even_after_skip_all() {
    let t = Setup::with(cut_after(1_000_000));
    t.write("here/1", "x");
    fs::set_permissions(t.path("here/1"), fs::Permissions::from_mode(0o0)).unwrap();
    t.write("here/2", vec![1; 5_000_000]);
    let sources = [t.path("here/1"), t.path("here/2")];
    let all = Answer::Skip { all: true };
    let (_, asked) = t.run(OpKind::Copy, &sources, into(t.web("there")), &[all, SKIP]);
    assert!(matches!(&asked[1], Question::Error { disconnected: Some(_), .. }), "{asked:?}");
}

#[test]
fn a_full_disk_is_reported() {
    let t = Setup::with(client_through(true, |kind, _| {
        if kind == WRITE { status(4, "No space left") } else { Fate::Pass }
    }));
    t.write("here/a", "a");
    let (_, asked) = t.run(OpKind::Copy, &[t.path("here/a")], into(t.web("there")), &[SKIP]);
    assert_eq!(message(&asked[0]), "No space left");
    assert_eq!(fs::read_dir(t.path("there")).unwrap().count(), 0);
}

#[test]
fn a_server_that_refuses_metadata_still_gets_files() {
    const SETSTAT: u8 = 9;
    let t = Setup::with(client_through(true, |kind, _| {
        if kind == SETSTAT { status(8, "not here") } else { Fate::Pass }
    }));
    t.write("here/dir/a", "a");
    t.does(OpKind::Copy, &[t.path("here/dir")], into(t.web("there")));
    assert_eq!(t.read("there/dir/a"), "a");
}

#[test]
fn unsafe_names_are_left_out() {
    let mut sent = false;
    let t = Setup::with(client_through(true, move |kind, _| {
        if kind != READDIR || std::mem::replace(&mut sent, kind == READDIR) {
            return Fate::Pass;
        }
        let mut body = 4u32.to_be_bytes().to_vec();
        for name in [&b"../x"[..], b"a/b", b"", b"good"] {
            // A name, the same for people, and attributes with only a type.
            body.extend([string(name), string(b""), 4u32.to_be_bytes().to_vec()].concat());
            body.extend(0o100_644u32.to_be_bytes());
        }
        Fate::Answer(NAME, body)
    }));
    let listing = t.files.list(&t.web("there")).unwrap();
    assert_eq!((listing.refused, listing.entries.len()), (3, 1));
    assert_eq!(listing.entries[0].name, "good");
}

#[test]
fn lists_kinds_and_links() {
    use tfm_core::panel::Kind;
    let t = Setup::new();
    t.write("there/dir/a", "");
    t.write("there/.run", "1234");
    fs::set_permissions(t.path("there/.run"), fs::Permissions::from_mode(0o755)).unwrap();
    for (target, link) in [("dir", "to-dir"), (".run", "to-file"), ("none", "broken")] {
        std::os::unix::fs::symlink(target, t.path("there").join(link)).unwrap();
    }
    let listing = t.files.list(&t.web("there")).unwrap();
    let entry = |name: &str| listing.entries.iter().find(|e| e.name == name).unwrap();
    assert_eq!((entry("dir").kind, entry("dir").size), (Kind::Dir, 0));
    let run = entry(".run");
    assert_eq!((run.kind, run.size, run.hidden, run.executable), (Kind::File, 4, true, true));
    assert_eq!(entry("to-dir").kind, Kind::LinkToDir);
    assert_eq!(entry("to-file").kind, Kind::LinkToFile);
    assert_eq!(entry("broken").kind, Kind::BrokenLink);
    assert!(!t.files.is_stale(&t.web("there"), &listing));
}

#[test]
fn packs_remote_files_into_a_local_zip() {
    let t = Setup::new();
    t.write("there/dir/a", "a");
    let zip = |path| Some(Destination::Zip { path, protection: None });
    t.does(OpKind::Move, &[t.web("there/dir")], zip(t.path("here/x.zip")));
    let mut text = String::new();
    let a = t.path("here/x.zip/dir/a");
    t.files.read(&a, &mut |r| r.read_to_string(&mut text).map(drop)).unwrap();
    assert_eq!(text, "a");
    assert!(!t.path("there/dir").exists());
    // And out of it, to the server.
    t.does(OpKind::Copy, &[t.path("here/x.zip/dir")], into(t.web("there")));
    assert_eq!(t.read("there/dir/a"), "a");

    let request = zip(t.web("there/y.zip"));
    let (s, asked) = t.run(OpKind::Copy, &[t.path("here/x.zip")], request, &[Answer::Cancel]);
    assert!(s.cancelled && message(&asked[0]).contains("can't be created on a server"));
}

#[test]
fn a_zip_file_on_a_server_is_an_ordinary_file() {
    let t = Setup::new();
    t.write("there/x.zip", "no zip");
    assert!(t.files.archive_of(&t.web("there/x.zip")).is_none());
    t.does(OpKind::Copy, &[t.web("there/x.zip")], into(t.path("here")));
    assert_eq!(t.read("here/x.zip"), "no zip");
}

#[test]
fn a_typed_place_is_a_folder_or_a_new_name() {
    let t = Setup::new();
    t.write("here/a", "a");
    let a = [t.path("here/a")];
    let typed = |path| Some(Destination::Typed(path));
    t.does(OpKind::Copy, &a, typed(t.web("there")));
    t.does(OpKind::Copy, &a, typed(t.web("there/b")));
    assert_eq!((t.read("there/a"), t.read("there/b")), ("a".into(), "a".into()));
}

#[test]
fn makes_folders() {
    let t = Setup::new();
    t.does(OpKind::MakeDir, &[t.web("there/x/y")], None);
    assert!(t.path("there/x/y").is_dir());
    let (_, asked) = t.run(OpKind::MakeDir, &[t.web("there/x")], None, &[SKIP]);
    assert_eq!(message(&asked[0]), "This name already exists.");
}

#[test]
fn cancelling_an_upload_leaves_nothing() {
    let t = Setup::with(client_through(true, |kind, _| {
        if kind == WRITE {
            std::thread::sleep(Duration::from_millis(5));
        }
        Fate::Pass
    }));
    t.write("here/a", vec![1; 20_000_000]);
    let mut job = t.start(OpKind::Copy, &[t.path("here/a")], into(t.web("there")));
    let deadline = Instant::now() + Duration::from_secs(20);
    while job.progress().bytes_done == 0 {
        assert!(Instant::now() < deadline, "nothing is copied");
        std::thread::sleep(Duration::from_millis(1));
    }
    job.cancel();
    let summary = loop {
        if let Some(Event::Finished(s)) = job.poll() {
            break s;
        }
        assert!(Instant::now() < deadline, "operation hangs");
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(summary.cancelled);
    assert_eq!(fs::read_dir(t.path("there")).unwrap().count(), 0);
}

/// A server can be this computer, so that both panels show one folder. Whatever the user answers,
/// no file may get lost.
#[test]
fn nothing_gets_lost_when_the_server_is_this_computer() {
    let names = ["a.txt", "b.txt", "c.txt"];
    for kind in [OpKind::Copy, OpKind::Move] {
        for (from_server, to_server) in [(false, true), (true, false), (true, true)] {
            // The folder itself, a link to it, and other capitals, which macOS ignores.
            for spelling in ["x", "link", "X"] {
                for overwrite in [true, false] {
                    let s = Setup::new();
                    for name in names {
                        s.write(&format!("x/{name}"), name);
                    }
                    std::os::unix::fs::symlink(s.path("x"), s.path("link")).unwrap();
                    if !s.path(spelling).exists() {
                        continue;
                    }
                    let place = |server: bool, p: &str| if server { s.web(p) } else { s.path(p) };
                    let sources = names.map(|n| place(from_server, &format!("x/{n}")));
                    let mut job = s.start(kind, &sources, into(place(to_server, spelling)));
                    let deadline = Instant::now() + Duration::from_secs(10);
                    loop {
                        match job.poll() {
                            Some(Event::Finished(_)) => break,
                            Some(Event::Question(Question::Conflict { can_overwrite, .. }))
                                if overwrite && can_overwrite =>
                            {
                                job.answer(Answer::Overwrite { all: true });
                            }
                            Some(Event::Question(_)) => job.answer(Answer::Skip { all: true }),
                            None => std::thread::sleep(Duration::from_millis(1)),
                        }
                        assert!(Instant::now() < deadline, "operation hangs");
                    }
                    for name in names {
                        let found = fs::read_to_string(s.path(&format!("x/{name}")));
                        assert_eq!(
                            found.as_deref().ok(),
                            Some(name),
                            "{kind:?}, server {from_server} -> {to_server}, {spelling}, {overwrite}"
                        );
                    }
                    assert_eq!(fs::read_dir(s.path("x")).unwrap().count(), 3);
                }
            }
        }
    }
}

// --- What the review of the branch found ---

impl Setup {
    /// Runs an operation, overwriting, and connecting again whenever a connection is lost.
    fn insist(&self, kind: OpKind, source: PathBuf, to: PathBuf) -> (Summary, usize) {
        let mut job = self.start(kind, &[source], into(to));
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut lost = 0;
        loop {
            match job.poll() {
                Some(Event::Finished(s)) => return (s, lost),
                Some(Event::Question(Question::Conflict { .. })) => job.answer(OVERWRITE),
                Some(Event::Question(Question::Error { disconnected: Some(server), .. })) => {
                    lost += 1;
                    let host = format!("{server}.example");
                    self.files.remotes().insert(&server, connection(&host, client()));
                    job.answer(Answer::Retry);
                }
                Some(Event::Question(_)) => job.answer(SKIP),
                None => std::thread::sleep(Duration::from_millis(1)),
            }
            assert!(Instant::now() < deadline, "operation hangs");
        }
    }
}

/// A server without `posix-rename`, whose connection ends at this rename.
fn cut_at_rename(n: usize) -> Client {
    let mut renames = 0;
    client_through(false, move |kind, _| {
        renames += usize::from(kind == RENAME);
        if kind == RENAME && renames == n { Fate::Cut } else { Fate::Pass }
    })
}

#[test]
fn a_connection_lost_while_replacing_says_where_the_old_file_is() {
    let t = Setup::with(cut_at_rename(2));
    t.write("here/a", "new");
    t.write("there/a", "old");
    let (_, asked) =
        t.run(OpKind::Copy, &[t.path("here/a")], into(t.web("there")), &[OVERWRITE, SKIP]);
    let shown = message(&asked[1]);
    let old = fs::read_dir(t.path("there")).unwrap().map(|e| e.unwrap());
    let old = old.filter(|e| fs::read(e.path()).unwrap() == b"old").map(|e| e.file_name());
    let old = old.last().unwrap().into_string().unwrap();
    assert!(shown.contains("old file") && shown.contains(&old), "{old}: {shown}");
    assert!(matches!(&asked[1], Question::Error { disconnected: Some(s), .. } if s == "web"));
}

/// Whether the folder for tests doesn't tell capitals apart, as usual on a Mac.
fn ignores_case(t: &Setup) -> bool {
    t.write("probe", "");
    t.path("PROBE").exists()
}

fn names(folder: PathBuf) -> Vec<String> {
    let items = fs::read_dir(folder).unwrap();
    let mut names: Vec<_> = items.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

#[test]
fn capitals_of_a_name_can_change() {
    for extensions in [true, false] {
        let t = Setup::with(client_through(extensions, |_, _| Fate::Pass));
        t.write("there/photos/a", "a");
        t.write("there/file", "b");
        fs::create_dir(t.path("there/empty")).unwrap();
        for (from, to) in [("photos", "Photos"), ("file", "File"), ("empty", "EMPTY")] {
            let to = Destination::Typed(t.web(&format!("there/{to}")));
            t.does(OpKind::Move, &[t.web(&format!("there/{from}"))], Some(to));
        }
        assert_eq!(names(t.path("there")), ["EMPTY", "File", "Photos"]);
        assert_eq!((t.read("there/Photos/a"), t.read("there/File")), ("a".into(), "b".into()));
        t.no_leftovers();
    }
}

#[test]
fn another_file_with_other_capitals_is_a_conflict() {
    // The server's list has both names, as on Linux.
    let t = Setup::new();
    if ignores_case(&t) {
        return;
    }
    t.write("there/a", "a");
    t.write("there/A", "other");
    let to = Some(Destination::Exact(t.web("there/A")));
    let (s, asked) = t.run(OpKind::Move, &[t.web("there/a")], to, &[SKIP]);
    assert!(s.skipped == 1 && matches!(asked[0], Question::Conflict { .. }));
    assert_eq!((t.read("there/a"), t.read("there/A")), ("a".into(), "other".into()));
}

#[test]
fn a_connection_lost_while_changing_capitals_says_where_the_folder_is() {
    let t = Setup::with(cut_at_rename(2));
    if !ignores_case(&t) {
        return;
    }
    t.write("there/photos/a", "a");
    let to = Some(Destination::Typed(t.web("there/Photos")));
    let (_, asked) = t.run(OpKind::Move, &[t.web("there/photos")], to, &[SKIP]);
    let [now] = &names(t.path("there"))[..] else { panic!("one folder") };
    assert!(now.ends_with(".partial") && message(&asked[0]).contains(now), "{asked:?}");
}

#[test]
fn replacing_goes_on_after_connecting_again() {
    for n in [1, 2] {
        let t = Setup::with(cut_at_rename(n));
        t.write("here/a", "new");
        t.write("there/a", "old");
        let done = t.insist(OpKind::Copy, t.path("here/a"), t.web("there"));
        assert_eq!(done, (Summary::default(), 1), "{n}");
        assert_eq!(t.read("there/a"), "new", "{n}");
        t.no_leftovers();
    }
}

#[test]
fn a_file_survives_when_the_check_for_itself_is_cut_off() {
    const CLOSE: u8 = 4;
    let t = Setup::with(client_through(
        true,
        |kind, _| {
            if kind == CLOSE { Fate::Cut } else { Fate::Pass }
        },
    ));
    t.files.remotes().insert("nas", connection("nas.example", client()));
    t.write("there/a", "precious");
    let (summary, lost) = t.insist(OpKind::Move, t.web("there/a"), t.on("nas", "there"));
    assert_eq!(t.read("there/a"), "precious");
    assert_eq!((summary.skipped, lost), (1, 1));
}

#[test]
fn a_folder_moved_onto_itself_under_two_names_stays() {
    let t = Setup::new();
    t.files.remotes().insert("nas", connection("nas.example", client()));
    fs::create_dir_all(t.path("there/d/sub")).unwrap();
    let places = [t.web("there"), t.on("nas", "there"), t.path("there")];
    for (from, to) in [(0, 1), (0, 2), (2, 0)] {
        let from = [places[from].join("d")];
        let (s, asked) = t.run(OpKind::Move, &from, into(places[to].clone()), &[SKIP]);
        assert_eq!(s.skipped, 1);
        assert!(message(&asked[0]).contains("same folder"), "{asked:?}");
        assert!(t.path("there/d/sub").exists(), "{from:?}");
    }
    // Really another folder with that name.
    fs::create_dir_all(t.path("here/d/more")).unwrap();
    t.does(OpKind::Move, &[t.path("here/d")], into(t.web("there")));
    assert!(t.path("there/d/more").exists() && !t.path("here/d").exists());
    t.no_leftovers();
}

#[test]
fn a_file_that_ends_too_early_is_not_complete() {
    let mut reads = 0;
    let t = Setup::with(client_through(true, move |kind, _| {
        reads += usize::from(kind == READ);
        if kind == READ && reads > 3 { status(1, "") } else { Fate::Pass }
    }));
    t.write("there/a", vec![1; 1_000_000]);
    let (s, asked) = t.run(OpKind::Move, &[t.web("there/a")], into(t.path("here")), &[SKIP]);
    assert!(message(&asked[0]).contains("too early"), "{asked:?}");
    assert_eq!((s.skipped, fs::read(t.path("there/a")).unwrap().len()), (1, 1_000_000));
    assert_eq!(fs::read_dir(t.path("here")).unwrap().count(), 0);
}

#[test]
fn disconnecting_frees_an_operation_from_a_silent_server() {
    let (sender, reading) = std::sync::mpsc::channel();
    let t = Setup::with(client_through(true, move |kind, _| {
        if kind == READ {
            let _ = sender.send(());
            std::thread::sleep(Duration::from_secs(4));
        }
        Fate::Pass
    }));
    t.write("there/a", "a");
    let mut job = t.start(OpKind::Copy, &[t.web("there/a")], into(t.path("here")));
    reading.recv().unwrap();
    let start = Instant::now();
    t.files.remotes().disconnect("web");
    job.cancel();
    drop(job);
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
}

#[test]
fn creates_links_on_a_server() {
    let t = Setup::new();
    t.write("there/dir/a", "a");
    fs::create_dir(t.path("there/sub")).unwrap();
    let full = OpKind::Link { relative: false };
    let relative = OpKind::Link { relative: true };
    let typed = |p| Some(Destination::Typed(t.web(p)));
    t.does(full, &[t.web("there/dir/a")], typed("there/sub"));
    // The path on the server, without tfm's name for the server.
    assert_eq!(fs::read_link(t.path("there/sub/a")).unwrap(), t.path("there/dir/a"));
    t.does(relative, &[t.web("there/dir/a")], typed("there/sub/b"));
    assert_eq!(fs::read_link(t.path("there/sub/b")).unwrap(), Path::new("../dir/a"));
    t.does(relative, &[t.web("there/dir")], typed("there/d"));
    assert_eq!(t.read("there/d/a"), "a");

    let skip = [Answer::Skip { all: false }];
    let (_, asked) = t.run(full, &[t.web("there/dir")], into(t.web("there")), &skip);
    assert_eq!(message(&asked[0]), "This name already exists.");
    // Not between computers.
    t.write("here/x", "x");
    for (source, folder) in
        [(t.path("here/x"), t.web("there")), (t.web("there/dir"), t.path("here"))]
    {
        let (s, asked) = t.run(full, &[source], into(folder), &skip);
        assert_eq!(s.skipped, 1);
        assert!(message(&asked[0]).contains("same computer"), "{asked:?}");
    }
    assert!(t.path("there/x").symlink_metadata().is_err());
    assert!(t.path("here/dir").symlink_metadata().is_err());
}
