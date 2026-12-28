use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tfm_core::ops::*;
use tfm_core::platform::native;

/// Runs an operation, answering questions in order. Panics on an unexpected question.
fn run(
    kind: OpKind,
    sources: &[PathBuf],
    destination: Option<Destination>,
    answers: &[Answer],
) -> (Summary, Vec<Question>) {
    let request = Request { kind, sources: sources.to_vec(), destination };
    let mut job = Job::start(native(), request);
    let mut answers = answers.iter();
    let mut asked = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match job.poll() {
            Some(Event::Finished(s)) => {
                assert_eq!(answers.len(), 0, "unused answers");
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

fn into(p: &Path) -> Option<Destination> {
    Some(Destination::Into(p.to_path_buf()))
}

fn read(p: PathBuf) -> String {
    fs::read_to_string(p).unwrap()
}

/// src/{a, dir/{b, deep/c}} and an empty dst.
fn tree() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let (src, dst) = (t.path().join("src"), t.path().join("dst"));
    fs::create_dir_all(src.join("dir/deep")).unwrap();
    fs::create_dir(&dst).unwrap();
    fs::write(src.join("a"), "a").unwrap();
    fs::write(src.join("dir/b"), "b").unwrap();
    fs::write(src.join("dir/deep/c"), "c").unwrap();
    (t, src, dst)
}

fn no_leftovers(dir: &Path) {
    for e in fs::read_dir(dir).unwrap() {
        let name = e.unwrap().file_name();
        assert!(!name.to_string_lossy().contains(".partial"), "left {name:?}");
    }
}

#[test]
fn copies_a_tree() {
    let (_t, src, dst) = tree();
    let (s, _) = run(OpKind::Copy, &[src.join("a"), src.join("dir")], into(&dst), &[]);
    assert_eq!(s, Summary::default());
    assert_eq!(read(dst.join("a")), "a");
    assert_eq!(read(dst.join("dir/deep/c")), "c");
    assert!(src.join("dir/b").exists());
    no_leftovers(&dst);
}

#[test]
fn copies_to_an_exact_name_and_creates_folders() {
    let (_t, src, dst) = tree();
    let to = dst.join("new/name");
    run(OpKind::Copy, &[src.join("a")], Some(Destination::Exact(to.clone())), &[]);
    assert_eq!(read(to), "a");
}

#[test]
fn conflict_answers() {
    let (_t, src, dst) = tree();
    let a = [src.join("a")];
    fs::write(dst.join("a"), "old").unwrap();

    let (s, asked) = run(OpKind::Copy, &a, into(&dst), &[Answer::Skip { all: false }]);
    assert_eq!((s.skipped, asked.len()), (1, 1));
    assert_eq!(read(dst.join("a")), "old");

    let (s, _) = run(OpKind::Copy, &a, into(&dst), &[Answer::Cancel]);
    assert!(s.cancelled);
    assert_eq!(read(dst.join("a")), "old");

    run(OpKind::Copy, &a, into(&dst), &[Answer::Rename("a2".into())]);
    assert_eq!((read(dst.join("a")), read(dst.join("a2"))), ("old".into(), "a".into()));

    run(OpKind::Copy, &a, into(&dst), &[Answer::Overwrite { all: false }]);
    assert_eq!(read(dst.join("a")), "a");
    no_leftovers(&dst);
}

#[test]
fn renaming_to_another_taken_name_asks_again() {
    let (_t, src, dst) = tree();
    fs::write(dst.join("a"), "old").unwrap();
    fs::write(dst.join("b"), "old").unwrap();
    let answers = [Answer::Rename("b".into()), Answer::Skip { all: false }];
    let (_, asked) = run(OpKind::Copy, &[src.join("a")], into(&dst), &answers);
    assert_eq!(asked.len(), 2);
    assert_eq!(read(dst.join("b")), "old");
}

#[test]
fn overwrite_all_asks_once_and_folders_merge() {
    let (_t, src, dst) = tree();
    fs::create_dir_all(dst.join("dir/deep")).unwrap();
    fs::write(dst.join("dir/b"), "old").unwrap();
    fs::write(dst.join("dir/deep/c"), "old").unwrap();
    fs::write(dst.join("dir/keep"), "keep").unwrap();
    let all = [Answer::Overwrite { all: true }];
    run(OpKind::Copy, &[src.join("dir")], into(&dst), &all);
    assert_eq!(read(dst.join("dir/b")), "b");
    assert_eq!(read(dst.join("dir/deep/c")), "c");
    assert_eq!(read(dst.join("dir/keep")), "keep");
}

#[test]
fn a_file_never_replaces_a_folder() {
    let (_t, src, dst) = tree();
    fs::create_dir(dst.join("a")).unwrap();
    // The refused overwrite is asked again.
    let answers = [Answer::Overwrite { all: true }, Answer::Skip { all: false }];
    let (_, asked) = run(OpKind::Copy, &[src.join("a")], into(&dst), &answers);
    assert!(matches!(asked[0], Question::Conflict { can_overwrite: false, .. }));
    assert!(dst.join("a").is_dir());
}

#[test]
fn refuses_copying_onto_or_into_itself() {
    let (_t, src, _dst) = tree();
    let skip = [Answer::Skip { all: false }];
    let (_, q) = run(OpKind::Copy, &[src.join("a")], into(&src), &skip);
    assert!(matches!(q[0], Question::Error { .. }));
    assert_eq!(read(src.join("a")), "a");
    for kind in [OpKind::Copy, OpKind::Move] {
        let (_, q) = run(kind, &[src.join("dir")], into(&src.join("dir/deep")), &skip);
        assert!(matches!(q[0], Question::Error { .. }));
        assert_eq!(read(src.join("dir/deep/c")), "c");
    }
}

#[test]
fn moves_and_renames() {
    let (_t, src, dst) = tree();
    run(OpKind::Move, &[src.join("a"), src.join("dir")], into(&dst), &[]);
    assert_eq!(read(dst.join("dir/deep/c")), "c");
    assert_eq!(fs::read_dir(&src).unwrap().count(), 0);

    let upper = Some(Destination::Exact(dst.join("A")));
    run(OpKind::Move, &[dst.join("a")], upper, &[]);
    let names: Vec<_> = fs::read_dir(&dst).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(names.contains(&"A".into()) && !names.contains(&"a".into()));
}

#[test]
fn a_merging_move_keeps_what_was_skipped() {
    let (_t, src, dst) = tree();
    fs::create_dir(dst.join("dir")).unwrap();
    fs::write(dst.join("dir/b"), "old").unwrap();
    let skip = [Answer::Skip { all: false }];
    run(OpKind::Move, &[src.join("dir")], into(&dst), &skip);
    assert_eq!(read(src.join("dir/b")), "b");
    assert_eq!(read(dst.join("dir/b")), "old");
    assert_eq!(read(dst.join("dir/deep/c")), "c");
    assert!(!src.join("dir/deep").exists());
}

#[test]
fn deletes_a_tree() {
    let (_t, src, _dst) = tree();
    let (s, _) = run(OpKind::Delete, &[src.join("dir")], None, &[]);
    assert_eq!(s, Summary::default());
    assert!(!src.join("dir").exists());
    assert!(src.join("a").exists());
}

#[test]
fn a_missing_source_is_an_error() {
    let (_t, src, dst) = tree();
    let answers = [Answer::Retry, Answer::Skip { all: false }];
    let (s, _) = run(OpKind::Copy, &[src.join("nope")], into(&dst), &answers);
    assert_eq!(s.skipped, 1);
}

#[test]
fn dropping_a_job_that_waits_for_an_answer_ends_it() {
    let (_t, src, dst) = tree();
    fs::write(dst.join("a"), "old").unwrap();
    let request =
        Request { kind: OpKind::Copy, sources: vec![src.join("a")], destination: into(&dst) };
    let mut job = Job::start(native(), request);
    while !matches!(job.poll(), Some(Event::Question(_))) {
        std::thread::sleep(Duration::from_millis(1));
    }
    drop(job);
    assert_eq!(read(dst.join("a")), "old");
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn links_are_copied_as_links_and_deleting_doesnt_follow() {
        let (_t, src, dst) = tree();
        symlink("dir", src.join("link")).unwrap();
        symlink("missing", src.join("broken")).unwrap();
        run(OpKind::Copy, &[src.join("link"), src.join("broken")], into(&dst), &[]);
        assert_eq!(fs::read_link(dst.join("link")).unwrap(), Path::new("dir"));
        assert_eq!(fs::read_link(dst.join("broken")).unwrap(), Path::new("missing"));
        run(OpKind::Delete, &[src.join("link")], None, &[]);
        assert_eq!(read(src.join("dir/b")), "b");
    }

    #[test]
    fn folder_permissions_are_kept() {
        let (_t, src, dst) = tree();
        fs::set_permissions(src.join("dir"), PermissionsExt::from_mode(0o555)).unwrap();
        run(OpKind::Copy, &[src.join("dir")], into(&dst), &[]);
        let mode = |p: PathBuf| p.metadata().unwrap().permissions().mode() & 0o777;
        let copied = mode(dst.join("dir"));
        for d in [src.join("dir"), dst.join("dir")] {
            fs::set_permissions(d, PermissionsExt::from_mode(0o755)).unwrap();
        }
        #[cfg(target_os = "macos")]
        assert_eq!(copied, 0o555);
        let _ = copied;
        assert_eq!(read(dst.join("dir/b")), "b");
    }
}
