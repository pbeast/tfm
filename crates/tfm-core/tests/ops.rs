use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tfm_core::files::Files;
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

// --- Into a new ZIP file ---

fn zip(p: &Path) -> Option<Destination> {
    Some(Destination::Zip { path: p.to_path_buf(), protection: None })
}

/// Every file and folder in a ZIP file, with the content of the files.
fn packed(zip: &Path) -> Vec<(String, String)> {
    let files = Files::from(native());
    let mut found = Vec::new();
    let mut folders = vec![zip.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for path in files.children(&folder).unwrap() {
            let mut text = String::new();
            if files.metadata(&path, false).unwrap().is_dir() {
                folders.push(path.clone());
            } else {
                files.read(&path, &mut |r| r.read_to_string(&mut text).map(drop)).unwrap();
            }
            let name = path.strip_prefix(zip).unwrap().to_str().unwrap();
            found.push((name.replace(std::path::MAIN_SEPARATOR, "/"), text));
        }
    }
    found.sort();
    found
}

fn names(zip: &Path) -> Vec<String> {
    packed(zip).into_iter().map(|(name, _)| name).collect()
}

#[cfg(unix)]
const SKIP: Answer = Answer::Skip { all: false };
const OVERWRITE: Answer = Answer::Overwrite { all: false };

#[test]
fn packs_files_and_folders() {
    let (_t, src, dst) = tree();
    fs::create_dir(src.join("dir/empty")).unwrap();
    let to = dst.join("new/x.zip");
    let (s, _) = run(OpKind::Copy, &[src.join("a"), src.join("dir")], zip(&to), &[]);
    assert_eq!(s, Summary::default());
    let text = |n: &str, t: &str| (n.to_string(), t.to_string());
    let expected = [
        text("a", "a"),
        text("dir", ""),
        text("dir/b", "b"),
        text("dir/deep", ""),
        text("dir/deep/c", "c"),
        text("dir/empty", ""),
    ];
    assert_eq!(packed(&to), expected);
    assert!(src.join("a").exists() && src.join("dir/deep/c").exists());
    no_leftovers(to.parent().unwrap());
}

#[test]
fn moving_into_a_zip_deletes_the_sources() {
    let (_t, src, dst) = tree();
    let to = dst.join("x.zip");
    let (s, _) = run(OpKind::Move, &[src.join("a"), src.join("dir")], zip(&to), &[]);
    assert_eq!(s, Summary::default());
    assert_eq!(names(&to), ["a", "dir", "dir/b", "dir/deep", "dir/deep/c"]);
    assert_eq!(fs::read_dir(&src).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn moving_a_link_into_a_zip_leaves_what_it_leads_to() {
    let (_t, src, dst) = tree();
    std::os::unix::fs::symlink("dir", src.join("link")).unwrap();
    let to = dst.join("x.zip");
    run(OpKind::Move, &[src.join("link")], zip(&to), &[]);
    assert!(src.join("link").symlink_metadata().is_err());
    assert_eq!(read(src.join("dir/deep/c")), "c");
    let files = Files::from(native());
    assert_eq!(files.link_target(&to.join("link")).unwrap(), Path::new("dir"));
}

#[cfg(unix)]
fn lock(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
}

#[cfg(unix)]
#[test]
fn moving_keeps_what_was_skipped() {
    let (_t, src, dst) = tree();
    lock(&src.join("dir/b"));
    let to = dst.join("x.zip");
    let (s, asked) = run(OpKind::Move, &[src.join("a"), src.join("dir")], zip(&to), &[SKIP]);
    // The folder that stays because of the file isn't another problem.
    assert_eq!((s.skipped, asked.len()), (1, 1));
    assert_eq!(names(&to), ["a", "dir", "dir/deep", "dir/deep/c"]);
    assert!(src.join("dir/b").exists());
    assert!(!src.join("a").exists() && !src.join("dir/deep").exists());
}

#[cfg(unix)]
#[test]
fn moving_keeps_a_file_that_changed() {
    let (_t, src, dst) = tree();
    lock(&src.join("dir/b"));
    let to = dst.join("x.zip");
    let sources = vec![src.join("a"), src.join("dir")];
    let request = Request { kind: OpKind::Move, sources, destination: zip(&to) };
    let mut job = Job::start(native(), request);
    let mut messages = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match job.poll() {
            Some(Event::Finished(s)) => {
                assert_eq!(s.skipped, 2);
                break;
            }
            Some(Event::Question(Question::Error { message, .. })) => {
                // By now, "a" is packed.
                fs::write(src.join("a"), "changed").unwrap();
                messages.push(message);
                job.answer(SKIP);
            }
            Some(Event::Question(q)) => panic!("unexpected {q:?}"),
            None => std::thread::sleep(Duration::from_millis(1)),
        }
        assert!(Instant::now() < deadline, "operation hangs");
    }
    assert!(messages[1].contains("changed"), "{messages:?}");
    assert_eq!(read(src.join("a")), "changed");
    assert_eq!(packed(&to)[0], ("a".to_string(), "a".to_string()));
}

#[test]
fn asks_before_replacing_a_zip() {
    let (_t, src, dst) = tree();
    let (a, to) = ([src.join("a")], dst.join("x.zip"));
    fs::write(&to, "old").unwrap();

    let (s, asked) = run(OpKind::Move, &a, zip(&to), &[Answer::Cancel]);
    assert!(s.cancelled && a[0].exists());
    assert!(
        matches!(&asked[0], Question::ArchiveExists { path, can_overwrite: true, .. } if *path == to)
    );
    assert_eq!(read(to.clone()), "old");

    // Another taken name asks again.
    fs::create_dir(dst.join("y.zip")).unwrap();
    let answers = [Answer::Rename("y.zip".into()), Answer::Rename("z.zip".into())];
    let (_, asked) = run(OpKind::Copy, &a, zip(&to), &answers);
    assert!(matches!(asked[1], Question::ArchiveExists { can_overwrite: false, .. }));
    assert_eq!(read(to.clone()), "old");
    assert_eq!(names(&dst.join("z.zip")), ["a"]);

    run(OpKind::Copy, &a, zip(&to), &[OVERWRITE]);
    assert_eq!(names(&to), ["a"]);
    no_leftovers(&dst);
}

#[test]
fn refuses_a_zip_inside_its_source() {
    let (_t, src, _dst) = tree();
    for to in [src.join("dir/x.zip"), src.join("dir/deep/x.zip")] {
        let (s, asked) =
            run(OpKind::Move, &[src.join("a"), src.join("dir")], zip(&to), &[Answer::Cancel]);
        assert!(s.cancelled);
        assert!(
            matches!(&asked[0], Question::Error { message, choices: Choices::Stop, .. } if message.contains("inside a folder"))
        );
        assert!(!to.exists() && src.join("a").exists() && src.join("dir/deep/c").exists());
    }
}

#[test]
fn refuses_replacing_a_source() {
    let (_t, src, dst) = tree();
    let old = dst.join("x.zip");
    run(OpKind::Copy, &[src.join("a")], zip(&old), &[]);
    let before = fs::read(&old).unwrap();
    // The ZIP file itself, and something in it.
    for source in [old.clone(), old.join("a")] {
        let (s, asked) =
            run(OpKind::Copy, &[src.join("dir"), source], zip(&old), &[Answer::Cancel]);
        assert!(s.cancelled);
        assert!(
            matches!(&asked[0], Question::Error { message, choices: Choices::Stop, .. } if message.contains("replace"))
        );
        assert_eq!(fs::read(&old).unwrap(), before);
    }
}

#[cfg(unix)]
#[test]
fn cancelling_leaves_the_old_zip() {
    let (_t, src, dst) = tree();
    lock(&src.join("dir/b"));
    let to = dst.join("x.zip");
    fs::write(&to, "old").unwrap();
    let sources = [src.join("a"), src.join("dir")];
    let (s, _) = run(OpKind::Move, &sources, zip(&to), &[OVERWRITE, Answer::Cancel]);
    assert!(s.cancelled);
    assert_eq!(read(to), "old");
    assert!(src.join("a").exists());
    no_leftovers(&dst);
}

#[cfg(unix)]
#[test]
fn creates_nothing_when_everything_is_skipped() {
    let (_t, src, dst) = tree();
    lock(&src.join("a"));
    let to = dst.join("x.zip");
    fs::write(&to, "old").unwrap();
    let (s, _) = run(OpKind::Copy, &[src.join("a")], zip(&to), &[OVERWRITE, SKIP]);
    assert!(s.nothing_packed && s.skipped == 1);
    assert_eq!(read(to), "old");
    no_leftovers(&dst);
}

#[test]
fn packs_from_inside_a_zip() {
    let (_t, src, dst) = tree();
    let (first, second) = (dst.join("1.zip"), dst.join("2.zip"));
    run(OpKind::Copy, &[src.join("a"), src.join("dir")], zip(&first), &[]);
    let (s, _) = run(OpKind::Copy, &[first.join("a"), first.join("dir")], zip(&second), &[]);
    assert_eq!(s, Summary::default());
    assert_eq!(packed(&first), packed(&second));
}

#[cfg(target_os = "macos")]
#[test]
fn a_zip_from_a_downloaded_one_counts_as_downloaded() {
    let (_t, src, dst) = tree();
    let (first, second) = (dst.join("1.zip"), dst.join("2.zip"));
    run(OpKind::Copy, &[src.join("a")], zip(&first), &[]);
    let xattr = |args: &[&str], path: &Path| {
        let out = std::process::Command::new("xattr").args(args).arg(path).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let mark = "0081;00000000;Test;";
    let set = ["-w", "com.apple.quarantine", mark];
    let out = std::process::Command::new("xattr").args(set).arg(&first).status().unwrap();
    assert!(out.success());
    run(OpKind::Copy, &[first.join("a")], zip(&second), &[]);
    assert!(xattr(&["-p", "com.apple.quarantine"], &second).contains("Test"));
}

#[cfg(unix)]
#[test]
fn moving_deletes_nothing_if_the_zip_cant_get_its_name() {
    let (_t, src, dst) = tree();
    lock(&src.join("dir/b"));
    let sources = vec![src.join("a"), src.join("dir")];
    let destination = zip(&dst.join("x.zip"));
    let mut job = Job::start(native(), Request { kind: OpKind::Move, sources, destination });
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut errors = 0;
    loop {
        match job.poll() {
            Some(Event::Finished(_)) => break,
            Some(Event::Question(_)) => {
                errors += 1;
                // Something else removes the unfinished file.
                for e in fs::read_dir(&dst).unwrap() {
                    fs::remove_file(e.unwrap().path()).unwrap();
                }
                job.answer(SKIP);
            }
            None => std::thread::sleep(Duration::from_millis(1)),
        }
        assert!(Instant::now() < deadline, "operation hangs");
    }
    assert_eq!(errors, 2);
    assert!(src.join("a").exists() && src.join("dir/deep/c").exists());
}

#[cfg(unix)]
#[test]
fn a_zip_that_cant_be_created_is_reported_after_skip_all() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
    let (_t, src, dst) = tree();
    lock(&src.join("dir/b"));
    let sources = vec![src.join("a"), src.join("dir")];
    let destination = zip(&dst.join("x.zip"));
    let mut job = Job::start(native(), Request { kind: OpKind::Copy, sources, destination });
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut paths = Vec::new();
    let summary = loop {
        match job.poll() {
            Some(Event::Finished(s)) => break s,
            Some(Event::Question(Question::Error { path, .. })) => {
                paths.push(path);
                if paths.len() == 1 {
                    mode(&dst, 0o555);
                    job.answer(Answer::Skip { all: true });
                } else {
                    mode(&dst, 0o755);
                    job.answer(Answer::Retry);
                }
            }
            Some(Event::Question(q)) => panic!("unexpected {q:?}"),
            None => std::thread::sleep(Duration::from_millis(1)),
        }
        assert!(Instant::now() < deadline, "operation hangs");
    };
    mode(&dst, 0o755);
    assert_eq!(paths, [src.join("dir/b"), dst.join("x.zip")]);
    assert_eq!(summary.skipped, 1);
    assert_eq!(names(&dst.join("x.zip")), ["a", "dir", "dir/deep", "dir/deep/c"]);
}

#[test]
fn cancelling_at_the_very_end_leaves_the_old_zip() {
    let (_t, src, dst) = tree();
    // Something that doesn't get smaller, so that writing it to the disk takes a moment.
    let mut x = 1_u32;
    let noise = std::iter::repeat_with(|| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as u8
    });
    fs::write(src.join("a"), noise.take(24_000_000).collect::<Vec<_>>()).unwrap();
    let to = dst.join("x.zip");
    fs::write(&to, "old").unwrap();
    let request =
        Request { kind: OpKind::Move, sources: vec![src.join("a")], destination: zip(&to) };
    let mut job = Job::start(native(), request);
    let deadline = Instant::now() + Duration::from_secs(20);
    let summary = loop {
        match job.poll() {
            Some(Event::Finished(s)) => break s,
            Some(Event::Question(_)) => job.answer(OVERWRITE),
            None => {}
        }
        // The archive is being completed.
        if job.progress().current == to {
            job.cancel();
        }
        // Without a pause this loop keeps taking the lock that the operation needs for its progress.
        std::thread::sleep(Duration::from_millis(1));
        assert!(Instant::now() < deadline, "operation hangs");
    };
    if summary.cancelled {
        assert!(fs::read(&to).unwrap() == b"old", "the old one is gone");
        assert!(src.join("a").exists());
    }
    no_leftovers(&dst);
}

/// macOS shows the same folder in two places, which looks like two different folders.
#[cfg(target_os = "macos")]
#[test]
fn the_unfinished_zip_never_goes_into_itself() {
    let (_t, src, _dst) = tree();
    let real = src.canonicalize().unwrap();
    let other = Path::new("/System/Volumes/Data").join(real.strip_prefix("/").unwrap());
    if !other.exists() {
        return;
    }
    let to = other.join("dir/x.zip");
    let request =
        Request { kind: OpKind::Copy, sources: vec![src.join("dir")], destination: zip(&to) };
    let mut job = Job::start(native(), request);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match job.poll() {
            Some(Event::Finished(_)) => break,
            Some(Event::Question(_)) => job.answer(Answer::Cancel),
            None => std::thread::sleep(Duration::from_millis(1)),
        }
        assert!(Instant::now() < deadline, "it packs itself");
    }
    assert!(!to.exists() || !names(&to).iter().any(|n| n.contains(".partial")));
}

#[cfg(windows)]
#[test]
fn a_name_that_windows_cannot_store_is_an_error() {
    let (_t, src, dst) = tree();
    fs::write(dst.join("bc"), "old").unwrap();
    // Not "b:c", which would be a file on the drive B.
    for name in ["bc:d", "bc."] {
        for kind in [OpKind::Copy, OpKind::Move] {
            let to = Some(Destination::Exact(dst.join(name)));
            let (s, asked) = run(kind, &[src.join("a")], to, &[Answer::Skip { all: false }]);
            assert_eq!(s.skipped, 1);
            assert!(format!("{asked:?}").contains("Windows can't store"), "{asked:?}");
        }
    }
    assert_eq!((read(src.join("a")), read(dst.join("bc"))), ("a".into(), "old".into()));
    assert_eq!(fs::read_dir(&dst).unwrap().count(), 1);
}

// --- Links ---

const FULL: OpKind = OpKind::Link { relative: false };
const RELATIVE: OpKind = OpKind::Link { relative: true };

fn message(q: &Question) -> &str {
    match q {
        Question::Error { message, .. } => message,
        _ => panic!("not an error: {q:?}"),
    }
}

/// Whether this system lets the user create links. On Windows, not everyone may.
fn can_link(dir: &Path) -> bool {
    #[cfg(windows)]
    {
        let probe = dir.join("probe");
        let made = std::os::windows::fs::symlink_file("x", &probe);
        if made.is_err() {
            eprintln!("skipped, because creating links isn't allowed here");
            return false;
        }
        fs::remove_file(probe).unwrap();
    }
    let _ = dir;
    true
}

#[test]
fn creates_links_with_full_paths() {
    let (t, src, dst) = tree();
    if !can_link(t.path()) {
        return;
    }
    let (s, _) = run(FULL, &[src.join("a"), src.join("dir")], into(&dst), &[]);
    assert_eq!(s, Summary::default());
    assert_eq!(fs::read_link(dst.join("a")).unwrap(), src.join("a"));
    assert_eq!(read(dst.join("a")), "a");
    // On Windows, a link to a folder is of another kind.
    assert_eq!(read(dst.join("dir/deep/c")), "c");
}

#[test]
fn creates_links_with_relative_paths() {
    let (t, src, dst) = tree();
    if !can_link(t.path()) {
        return;
    }
    let link = dst.join("new/x");
    let (s, _) = run(RELATIVE, &[src.join("dir/b")], Some(Destination::Exact(link.clone())), &[]);
    assert_eq!(s, Summary::default());
    assert_eq!(
        fs::read_link(&link).unwrap(),
        Path::new("../../src/dir/b").components().collect::<PathBuf>()
    );
    assert_eq!(read(link), "b");
    run(RELATIVE, &[src.join("dir")], Some(Destination::Exact(src.join("d"))), &[]);
    assert_eq!(fs::read_link(src.join("d")).unwrap(), Path::new("dir"));
    // They stay right when everything is moved.
    let moved = t.path().join("moved");
    fs::create_dir(&moved).unwrap();
    fs::rename(&src, moved.join("src")).unwrap();
    fs::rename(&dst, moved.join("dst")).unwrap();
    assert_eq!(read(moved.join("dst/new/x")), "b");
    assert_eq!(read(moved.join("src/d/deep/c")), "c");
}

#[test]
fn relative_links_work_below_a_linked_folder() {
    let (t, src, dst) = tree();
    if !can_link(t.path()) {
        return;
    }
    fs::create_dir_all(dst.join("one/two")).unwrap();
    run(FULL, &[dst.join("one/two")], Some(Destination::Exact(t.path().join("short"))), &[]);
    run(RELATIVE, &[src.join("a")], into(&t.path().join("short")), &[]);
    assert_eq!(read(dst.join("one/two/a")), "a");
}

#[test]
fn a_link_never_replaces_anything() {
    let (t, src, dst) = tree();
    fs::write(dst.join("a"), "old").unwrap();
    let skip = [Answer::Skip { all: false }];
    let (s, asked) = run(FULL, &[src.join("a")], into(&dst), &skip);
    assert_eq!((s.skipped, message(&asked[0])), (1, "This name already exists."));
    assert_eq!(read(dst.join("a")), "old");
    // Also not the item itself, or a link that leads nowhere.
    let (s, _) = run(FULL, &[src.join("a")], into(&src), &skip);
    assert_eq!((s.skipped, read(src.join("a"))), (1, "a".into()));
    if !can_link(t.path()) {
        return;
    }
    run(FULL, &[src.join("gone")], into(&dst), &[]);
    let (s, _) = run(FULL, &[src.join("dir/gone")], into(&dst), &skip);
    assert_eq!(s.skipped, 1);
    assert_eq!(fs::read_link(dst.join("gone")).unwrap(), src.join("gone"));
}

/// Without Developer Mode or administrator rights.
#[cfg(windows)]
#[test]
fn says_what_links_need_on_windows() {
    let (t, src, dst) = tree();
    if can_link(t.path()) {
        return;
    }
    let skip = [Answer::Skip { all: false }];
    let (s, asked) = run(FULL, &[src.join("a")], into(&dst), &skip);
    assert_eq!(s.skipped, 1);
    assert!(message(&asked[0]).contains("Turn on Developer Mode"), "{asked:?}");
    assert!(fs::symlink_metadata(dst.join("a")).is_err());
}

#[test]
fn links_and_zip_files_dont_mix() {
    let (_t, src, dst) = tree();
    let zip = dst.join("x.zip");
    let new = Destination::Zip { path: zip.clone(), protection: None };
    run(OpKind::Copy, &[src.join("a")], Some(new), &[]);
    let before = fs::read(&zip).unwrap();
    let skip = [Answer::Skip { all: false }];
    for (source, folder) in [(src.join("a"), &zip), (zip.join("a"), &src)] {
        let (s, asked) = run(FULL, &[source], into(folder), &skip);
        assert_eq!(s.skipped, 1);
        assert!(message(&asked[0]).contains("ZIP"), "{asked:?}");
    }
    assert_eq!(fs::read(&zip).unwrap(), before);
}
