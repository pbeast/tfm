use super::*;
use crate::draw_git::prompt_line;
use tfm_core::git::{Change, Changed, Head, Status, Upstream};

pub fn git(folder: &Path, args: &[&str]) {
    let out = Command::new("git").current_dir(folder).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn init(folder: &Path) {
    git(folder, &["init", "--quiet", "--initial-branch=main"]);
    for (name, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        git(folder, &["config", name, value]);
    }
}

/// The left folder is a repository with one commit of its files.
fn repository() -> Test {
    let t = Test::new();
    let left = t.path("left");
    init(&left);
    git(&left, &["add", "--all"]);
    git(&left, &["commit", "--quiet", "--message", "first"]);
    t
}

fn wait_until(t: &mut Test, done: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !done(&t.app) {
        assert!(start.elapsed() < Duration::from_secs(20), "no answer from git");
        t.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Waits for an answer that knows about everything done so far.
fn wait_for_git(t: &mut Test) {
    t.app.git.refresh();
    t.app.tick();
    wait_until(t, |app| !app.git.is_busy());
}

fn status(branch: &str, upstream: Upstream, changes: usize, conflicts: usize) -> Status {
    let files = |n: usize, change| {
        (0..n)
            .map(|i| Changed { path: format!("{change:?}{i}").into(), old_path: None, change })
            .collect()
    };
    Status {
        root: "/r".into(),
        head: Head::Branch(branch.into()),
        oid: Some("1234567890".into()),
        upstream,
        conflicts: files(conflicts, Change::Conflict),
        staged: Vec::new(),
        changes: files(changes, Change::Modified),
    }
}

#[test]
fn describes_the_status_in_a_few_columns() {
    let line = |s: &Status, room| prompt_line(s, room).to_string();
    let some = status("development", Upstream::At { ahead: 1, behind: 2 }, 8, 0);
    assert_eq!(line(&some, 80), "development ↑1 ↓2 ●8");
    let none = status("development", Upstream::At { ahead: 0, behind: 0 }, 0, 0);
    assert_eq!(line(&none, 80), "development");
    assert_eq!(line(&status("development", Upstream::None, 0, 1), 80), "development ●1 !1");
    let long = status("feature/a-very-long-name", Upstream::None, 3, 0);
    let short = prompt_line(&long, 12);
    assert!(short.width() <= 12 && short.to_string().contains("●3"), "{short}");
    for room in 0..5 {
        assert!(prompt_line(&some, room).width() <= room);
    }
}

#[test]
fn the_command_line_shows_the_branch() {
    let mut t = repository();
    fs::write(t.path("left/new.txt"), "").unwrap();
    wait_for_git(&mut t);
    assert!(t.screen(100, 24).contains(" (main ●1)> "), "{}", t.screen(100, 24));
}

#[test]
fn the_status_follows_changes_and_new_repositories() {
    let mut t = Test::new();
    t.app.tick();
    assert!(!t.screen(100, 24).contains("main"));
    init(&t.path("left"));
    wait_until(&mut t, |app| app.git.status().is_some());
    assert!(t.screen(100, 24).contains(" (main ●2)> "));
}

#[test]
fn another_folder_never_shows_the_old_status() {
    let mut t = repository();
    wait_for_git(&mut t);
    // An answer is on its way when the user leaves.
    t.app.git.refresh();
    t.app.tick();
    t.press(KeyCode::Tab);
    for _ in 0..100 {
        t.app.tick();
        assert!(t.app.git.status().is_none());
        std::thread::sleep(Duration::from_millis(2));
    }
    // A repository inside the other one is on its own.
    t.press(KeyCode::Tab);
    wait_for_git(&mut t);
    init(&t.path("left/sub"));
    t.app.open_dir(&t.path("left/sub"));
    t.app.tick();
    assert!(t.app.git.status().is_none_or(|s| s.unborn()));
    wait_for_git(&mut t);
    assert!(t.app.git.status().unwrap().unborn());
}

#[test]
fn moving_inside_a_repository_keeps_the_status() {
    let mut t = repository();
    wait_for_git(&mut t);
    t.app.open_dir(&t.path("left/sub"));
    t.app.tick();
    assert!(t.app.git.status().is_some());
}

#[test]
fn servers_and_archives_have_no_status() {
    let mut t = repository();
    let zip = t.path("left/a.zip");
    let mut w = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
    w.start_file("x.txt", zip::write::SimpleFileOptions::default()).unwrap();
    w.finish().unwrap();
    wait_for_git(&mut t);
    t.app.enter_archive(zip.clone(), zip.clone(), None);
    wait_until(&mut t, |app| app.in_archive());
    t.app.tick();
    assert!(t.app.git.status().is_none() && !t.app.git.is_busy());
}

#[test]
fn typing_keeps_half_of_the_line() {
    let mut t = repository();
    git(&t.path("left"), &["checkout", "--quiet", "-b", "feature/a-very-long-name"]);
    wait_for_git(&mut t);
    t.text("0123456789012345678");
    for width in [40, 60, 100] {
        let screen = t.screen(width, 24);
        assert!(screen.contains("> 0123456789012345678"), "{screen}");
        assert!(screen.contains("feat"), "{screen}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_into_a_repository_shows_its_status() {
    let mut t = repository();
    std::os::unix::fs::symlink(t.path("left/sub"), t.path("right/link")).unwrap();
    t.press(KeyCode::Tab);
    t.app.open_dir(&t.path("right/link"));
    wait_for_git(&mut t);
    assert!(t.app.git.status().is_some());
}
