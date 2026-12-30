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

// --- The panel ---

use crate::git::{GitButton, Row};
use tfm_core::git::Section::{Changes, Conflicts, Staged};

impl Test {
    fn with_shift(&mut self, code: KeyCode) -> Option<Effect> {
        self.app.key(KeyEvent::new(code, KeyModifiers::SHIFT))
    }

    fn cursor(&self) -> Row {
        self.app.git_view.as_ref().unwrap().cursor.clone()
    }

    fn put(&mut self, row: Row) {
        self.app.git_view.as_mut().unwrap().cursor = row;
    }

    fn section_names(&self, section: tfm_core::git::Section) -> Vec<String> {
        let files = self.app.git.status().unwrap().section(section).iter();
        files.map(|f| f.path.to_str().unwrap().replace('\\', "/")).collect()
    }

    fn notice(&self) -> &str {
        self.app.notice.as_deref().unwrap_or_default()
    }
}

fn file(section: tfm_core::git::Section, name: &str) -> Row {
    Row::File(section, name.into())
}

/// The panel is open. `one.txt` is staged; `two.rs` is changed, and `sub/new.txt` is new.
fn panel() -> Test {
    let mut t = repository();
    let left = t.path("left");
    fs::write(left.join("one.txt"), "staged\n").unwrap();
    git(&left, &["add", "one.txt"]);
    fs::write(left.join("two.rs"), "changed\n").unwrap();
    fs::write(left.join("sub/new.txt"), "new\n").unwrap();
    t.app.git.flat = true;
    t.ctrl('g');
    wait_for_git(&mut t);
    t
}

/// `one.txt` has a conflict.
fn conflict() -> Test {
    let mut t = repository();
    let left = t.path("left");
    git(&left, &["checkout", "--quiet", "-b", "other"]);
    for (branch, text) in [("other", "theirs\n"), ("main", "ours\n")] {
        git(&left, &["checkout", "--quiet", branch]);
        fs::write(left.join("one.txt"), text).unwrap();
        git(&left, &["commit", "--quiet", "--all", "--message", text]);
    }
    let merge = Command::new("git").current_dir(&left).args(["merge", "other"]).output();
    assert!(!merge.unwrap().status.success());
    t.ctrl('g');
    wait_for_git(&mut t);
    t
}

#[test]
fn opens_and_closes() {
    let mut t = repository();
    for open in [true, false] {
        t.with_shift(KeyCode::F(2));
        assert_eq!(t.app.git_view.is_some(), open);
    }
    t.ctrl('g');
    wait_for_git(&mut t);
    assert!(t.app.git_view.as_ref().unwrap().focused);
    assert_eq!(t.cursor(), Row::Message);
    assert!(t.screen(100, 24).contains(" Git: main "));
    // The preview has the same place.
    t.ctrl('q');
    assert!(t.app.git_view.is_none() && t.app.preview.is_some());
    t.ctrl('g');
    assert!(t.app.git_view.is_some() && t.app.preview.is_none());
    // The other folder isn't in a repository.
    t.press(KeyCode::Tab);
    t.app.open_dir(&t.path("right"));
    t.app.tick();
    assert!(t.screen(100, 24).contains("Not in a Git repository"));
}

#[test]
fn sections_have_titled_lines() {
    let mut t = panel();
    let screen = t.screen(100, 24);
    for text in
        ["├─ Staged 1 ─", "├─ Changes 2 ─", "[ Commit ]", "[ Pull ]", "[ Push ]", "Message:"]
    {
        assert!(screen.contains(text), "{text}\n{screen}");
    }
    assert!(!screen.contains("Conflicts"));
    let row = screen.lines().find(|l| l.contains("new.txt")).unwrap();
    assert!(row.contains("new.txt  sub ") && row.trim_end_matches('"').ends_with("U │"), "{row}");
    let mut t = repository();
    t.ctrl('g');
    wait_for_git(&mut t);
    assert!(t.screen(100, 24).contains("No changes"));
    assert!(conflict().screen(100, 24).contains("├─ Conflicts 1 ─"));
}

#[test]
fn space_stages_and_unstages() {
    let mut t = panel();
    t.put(file(Changes, "sub/new.txt"));
    t.press(KeyCode::Char(' '));
    // On to the next file of the section.
    assert_eq!(t.cursor(), file(Changes, "two.rs"));
    wait_for_git(&mut t);
    assert_eq!(t.section_names(Staged), ["one.txt", "sub/new.txt"]);
    t.put(file(Staged, "one.txt"));
    t.press(KeyCode::Insert);
    wait_for_git(&mut t);
    assert_eq!(t.section_names(Staged), ["sub/new.txt"]);
    // With text on the command line, Space belongs to it.
    t.text("a b");
    assert_eq!(t.app.command.text(), "a b");
    assert_eq!(t.section_names(Staged), ["sub/new.txt"]);
}

#[test]
fn keys_go_where_the_cursor_is() {
    let mut t = panel();
    t.text("Fix it");
    t.app.paste("!\n");
    assert_eq!((t.app.git.message().text(), t.app.command.text()), ("Fix it!", ""));
    t.press(KeyCode::Down);
    assert_eq!(t.cursor(), Row::Buttons);
    t.press(KeyCode::Right);
    t.press(KeyCode::Right);
    t.press(KeyCode::Right);
    assert!(t.app.git_view.as_ref().unwrap().button == GitButton::Push);
    t.press(KeyCode::Down);
    assert_eq!(t.cursor(), file(Staged, "one.txt"));
    t.press(KeyCode::Right);
    assert_eq!(t.cursor(), file(Changes, "sub/new.txt"));
    t.press(KeyCode::Left);
    assert_eq!(t.cursor(), file(Staged, "one.txt"));
    t.press(KeyCode::Left);
    assert_eq!(t.cursor(), Row::Buttons);
    t.press(KeyCode::End);
    assert_eq!(t.cursor(), file(Changes, "two.rs"));
    t.press(KeyCode::Home);
    assert_eq!(t.cursor(), Row::Message);
    // Tab goes to the files and back.
    t.press(KeyCode::Tab);
    t.text("ls");
    assert_eq!((t.app.git.message().text(), t.app.command.text()), ("Fix it!", "ls"));
    t.press(KeyCode::Tab);
    t.press(KeyCode::Down);
    t.text("x");
    assert_eq!(t.app.command.text(), "lsx");
    assert!(matches!(t.press(KeyCode::Enter), Some(Effect::Run { title, .. }) if title == "lsx"));
    // Other commands still work, and closing the panel keeps the message.
    t.press(KeyCode::F(1));
    assert!(matches!(t.app.dialog, Some(Dialog::Palette(_))));
    t.press(KeyCode::Esc);
    t.ctrl('g');
    t.ctrl('g');
    assert_eq!(t.app.git.message().text(), "Fix it!");
}

#[test]
fn file_keys_dont_touch_the_file_panel() {
    let mut t = panel();
    t.on("one.txt");
    let mut keys: Vec<KeyEvent> = [5, 6, 7, 8].map(|n| KeyCode::F(n).into()).into();
    keys.extend([6, 8].map(|n| KeyEvent::new(KeyCode::F(n), KeyModifiers::SHIFT)));
    keys.extend(
        "cxkdrwasif".chars().map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)),
    );
    keys.push(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT));
    for row in [Row::Message, file(Changes, "two.rs")] {
        for &key in &keys {
            t.put(row.clone());
            assert!(t.app.key(key).is_none());
            assert!(t.app.dialog.is_none() && t.app.jobs.is_empty(), "{key:?}");
            assert!(t.app.quick_find.is_none() && t.app.command.is_empty(), "{key:?}");
            assert_eq!(t.notice(), "This works in the file panels. Tab goes there", "{key:?}");
        }
    }
    // Neither do the palette, a click, or selecting with Shift.
    t.ctrl('p');
    t.text("make");
    t.press(KeyCode::Enter);
    assert!(t.app.dialog.is_none());
    t.click_text("Copy");
    assert!(t.app.dialog.is_none());
    t.with_shift(KeyCode::Down);
    assert_eq!(t.app.panel().selection_summary().0, 0);
    // In the file panel they work again.
    t.press(KeyCode::Tab);
    t.press(KeyCode::F(5));
    assert!(matches!(t.app.dialog, Some(Dialog::Transfer(_))));
}

#[test]
fn f3_f4_and_enter() {
    let mut t = panel();
    t.put(file(Changes, "two.rs"));
    match t.press(KeyCode::F(4)) {
        Some(Effect::Edit(command)) => {
            assert!(command.get_args().any(|a| a.to_string_lossy().ends_with("two.rs")));
        }
        _ => panic!("no editor"),
    }
    t.press(KeyCode::F(3));
    assert!(t.app.viewer.as_ref().unwrap().path.ends_with("two.rs"));
    t.press(KeyCode::Esc);
    t.press(KeyCode::Enter);
    let screen = t.screen(100, 24);
    assert!(screen.contains("two.rs.diff") && screen.contains("+changed"), "{screen}");
    t.press(KeyCode::Esc);
    // A new file has nothing to compare with.
    t.put(file(Changes, "sub/new.txt"));
    t.press(KeyCode::Enter);
    assert!(t.app.viewer.as_ref().unwrap().path.ends_with("new.txt"));
    t.press(KeyCode::Esc);

    fs::remove_file(t.path("left/two.rs")).unwrap();
    wait_for_git(&mut t);
    t.put(file(Changes, "two.rs"));
    for key in [3, 4] {
        assert!(t.press(KeyCode::F(key)).is_none());
        assert_eq!(t.notice(), "The file is deleted");
    }
    t.press(KeyCode::Enter);
    assert!(t.screen(100, 24).contains("-two"));
    t.press(KeyCode::Esc);
    t.put(Row::Buttons);
    t.press(KeyCode::F(3));
    assert_eq!(t.notice(), "Choose a changed file first");
}

#[test]
fn the_cursor_survives_changes() {
    let mut t = panel();
    t.put(file(Changes, "two.rs"));
    // More files above: it stays on its file.
    fs::write(t.path("left/a.txt"), "").unwrap();
    wait_for_git(&mut t);
    assert_eq!(t.cursor(), file(Changes, "two.rs"));
    // Its file is gone: the last one that is left.
    git(&t.path("left"), &["checkout", "--quiet", "two.rs"]);
    wait_for_git(&mut t);
    assert_eq!(t.cursor(), file(Changes, "sub/new.txt"));
    git(&t.path("left"), &["add", "--all"]);
    git(&t.path("left"), &["commit", "--quiet", "--message", "all"]);
    wait_for_git(&mut t);
    assert_eq!(t.cursor(), Row::Buttons);
    t.press(KeyCode::Down);
    t.press(KeyCode::Char(' '));
    assert_eq!(t.cursor(), Row::Buttons);
}

#[test]
fn resolving_asks_if_markers_are_left() {
    let mut t = conflict();
    t.put(file(Conflicts, "one.txt"));
    t.press(KeyCode::Enter);
    assert!(t.screen(100, 24).contains("theirs"));
    t.press(KeyCode::Esc);
    t.press(KeyCode::Char(' '));
    assert_eq!(t.choice().title, "Conflict markers");
    t.press(KeyCode::Esc);
    wait_for_git(&mut t);
    assert_eq!(t.section_names(Conflicts), ["one.txt"]);
    t.press(KeyCode::Char(' '));
    t.click_text("Stage anyway");
    wait_for_git(&mut t);
    assert_eq!(
        (t.section_names(Conflicts).len(), t.section_names(Staged)),
        (0, vec!["one.txt".to_string()])
    );
}

#[test]
fn works_with_little_room_and_the_mouse() {
    let mut t = panel();
    for i in 0..40 {
        fs::write(t.path("left").join(format!("many{i:02}")), "").unwrap();
    }
    wait_for_git(&mut t);
    t.press(KeyCode::Down);
    t.press(KeyCode::End);
    for (width, height) in [(80, 24), (30, 8), (10, 3), (1, 1)] {
        t.screen(width, height);
    }
    let screen = t.screen(100, 20);
    let last = screen.lines().rfind(|l| l.contains("U │") || l.contains("M │")).unwrap();
    assert!(last.contains("two.rs") && last.contains("M │"), "{screen}");
    t.press(KeyCode::PageUp);
    assert_ne!(t.cursor(), Row::Message);

    let mut t = panel();
    t.click_text("new.txt  sub");
    assert_eq!(t.cursor(), file(Changes, "sub/new.txt"));
    t.click_text("new.txt  sub");
    assert!(t.app.viewer.is_some());
    t.press(KeyCode::Esc);
    t.screen(100, 20);
    let area = t.app.git_view.as_ref().unwrap().area;
    t.mouse(MouseEventKind::ScrollDown, area.x + 2, area.y + 2);
    assert_eq!(t.cursor(), file(Changes, "two.rs"));
    // On the files, the wheel moves the files' cursor.
    let before = t.current();
    t.mouse(MouseEventKind::ScrollDown, 2, 2);
    assert_ne!(t.current(), before);
    assert!(!t.app.git_view.as_ref().unwrap().focused);
}

// --- Commit, pull and push ---

impl Test {
    /// Presses a button of the panel.
    fn press_git(&mut self, button: GitButton) -> Option<Effect> {
        self.put(Row::Buttons);
        self.app.git_view.as_mut().unwrap().button = button;
        self.press(KeyCode::Enter)
    }

    /// Does what the program does with an effect, without the terminal.
    fn run_git(&mut self, effect: Option<Effect>) -> bool {
        let Some(Effect::Git { commands, button, .. }) = effect else { panic!("nothing to run") };
        let ok = commands.into_iter().all(|mut c| c.output().unwrap().status.success());
        self.app.reload();
        self.app.git_finished(button, ok);
        wait_for_git(self);
        ok
    }

    /// Adds an empty remote.
    fn remote(&mut self, name: &str) {
        let place = self.path(name);
        fs::create_dir(&place).unwrap();
        git(&place, &["init", "--quiet", "--bare", "--initial-branch=main"]);
        git(&self.path("left"), &["remote", "add", name, place.to_str().unwrap()]);
    }
}

fn title(effect: Option<Effect>) -> String {
    match effect {
        Some(Effect::Git { title, .. }) => title,
        _ => panic!("nothing to run"),
    }
}

#[test]
fn commits_what_is_staged() {
    let mut t = panel();
    t.text("Fix it");
    let effect = t.press(KeyCode::Enter);
    assert!(t.run_git(effect));
    assert_eq!(t.notice(), "Committed");
    assert_eq!(t.app.git.message().text(), "");
    assert_eq!((t.section_names(Staged).len(), t.section_names(Changes).len()), (0, 2));
    // A commit that fails keeps the message.
    t.put(Row::Message);
    t.text("Again");
    t.app.git_finished(GitButton::Commit, false);
    assert_eq!(t.app.git.message().text(), "Again");
    // Staged only now, which the panel doesn't know yet.
    t.put(file(Changes, "two.rs"));
    t.press(KeyCode::Char(' '));
    assert_eq!(title(t.press_git(GitButton::Commit)), "git commit");
}

#[test]
fn offers_to_commit_everything() {
    let mut t = panel();
    git(&t.path("left"), &["reset", "--quiet"]);
    wait_for_git(&mut t);
    t.text("All");
    assert!(t.press(KeyCode::Enter).is_none());
    assert_eq!(t.choice().lines, ["Nothing is staged. Commit all 3 changes?"]);
    assert!(t.press(KeyCode::Esc).is_none() && t.app.dialog.is_none());
    t.press(KeyCode::Enter);
    let effect = t.press(KeyCode::Enter);
    assert!(t.run_git(effect));
    assert_eq!(t.app.git.status().unwrap().changed_files(), 0);
    t.press(KeyCode::Enter);
    assert_eq!(t.notice(), "Nothing to commit");
    let mut t = conflict();
    assert!(t.press_git(GitButton::Commit).is_none());
    assert_eq!(t.notice(), "Resolve the conflicts first");
    // Resolved so that nothing changes, the merge still needs its commit.
    fs::write(t.path("left/one.txt"), "ours\n").unwrap();
    t.put(file(Conflicts, "one.txt"));
    t.press(KeyCode::Char(' '));
    wait_for_git(&mut t);
    assert_eq!(t.app.git.status().unwrap().changed_files(), 0);
    t.put(Row::Message);
    t.text("Merge");
    let effect = t.press(KeyCode::Enter);
    assert!(t.run_git(effect));
}

#[test]
fn publishes_and_pushes() {
    let mut t = panel();
    assert!(t.press_git(GitButton::Push).is_none());
    assert_eq!(t.notice(), "This repository has no remote");
    t.remote("fork");
    assert!(t.press_git(GitButton::Push).is_none());
    assert_eq!(t.choice().lines, ["Publish the branch main to fork?"]);
    t.press(KeyCode::Esc);
    t.remote("backup");
    t.press_git(GitButton::Push);
    assert_eq!(t.notice(), "Push from the command line: there is no remote named origin");
    t.remote("origin");
    t.press_git(GitButton::Push);
    assert_eq!(t.choice().lines, ["Publish the branch main to origin?"]);
    let effect = t.press(KeyCode::Char('p'));
    assert!(t.run_git(effect));
    assert_eq!(t.notice(), "Pushed");
    git(&t.path("left"), &["commit", "--quiet", "--message", "second"]);
    wait_for_git(&mut t);
    let screen = t.screen(100, 24);
    assert!(screen.contains("[ Pull ] [ Push ↑1 ]") && screen.contains("Git: main ↑1"), "{screen}");
    let effect = t.press_git(GitButton::Push);
    assert!(t.run_git(effect));
    assert_eq!(title(t.press_git(GitButton::Pull)), "git pull");
}

#[test]
fn explains_why_it_cant_pull_or_push() {
    let mut t = panel();
    t.press_git(GitButton::Pull);
    assert_eq!(t.notice(), "The branch has no upstream to pull from");
    git(&t.path("left"), &["checkout", "--quiet", "--detach"]);
    wait_for_git(&mut t);
    for button in [GitButton::Pull, GitButton::Push] {
        assert!(t.press_git(button).is_none());
        assert_eq!(t.notice(), "You are not on a branch");
    }
    let mut t = Test::new();
    init(&t.path("left"));
    t.ctrl('g');
    wait_for_git(&mut t);
    t.press_git(GitButton::Push);
    assert_eq!(t.notice(), "There is no commit to push yet");
}

#[test]
fn a_click_presses_a_button_once() {
    let mut t = panel();
    git(&t.path("left"), &["reset", "--quiet"]);
    wait_for_git(&mut t);
    t.click_text("[ Commit ]");
    assert!(t.app.dialog.is_some());
    t.app.dialog = None;
    t.click_text("[ Commit ]");
    assert!(t.app.dialog.is_none());
}

#[test]
fn the_open_panel_fetches() {
    let mut t = panel();
    t.remote("origin");
    let effect = {
        t.press_git(GitButton::Push);
        t.press(KeyCode::Char('p'))
    };
    assert!(t.run_git(effect));
    // Someone else pushes.
    let other = t.path("other");
    git(t.dir.path(), &["clone", "--quiet", "origin", "other"]);
    git(
        &other,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "--allow-empty",
            "--message",
            "theirs",
        ],
    );
    git(&other, &["push", "--quiet"]);
    t.ctrl('g');
    t.app.git.fetch_soon();
    for _ in 0..50 {
        t.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!t.screen(100, 24).contains("↓1"), "closed, it doesn't fetch");
    t.ctrl('g');
    wait_until(&mut t, |app| {
        app.git.status().is_some_and(|s| matches!(s.upstream, Upstream::At { behind: 1, .. }))
    });
    assert!(t.screen(100, 24).contains("[ Pull ↓1 ]"));
    assert!(!t.screen(100, 24).contains("not fetched"));
    // Without the remote.
    fs::remove_dir_all(t.path("origin")).unwrap();
    t.app.git.fetch_soon();
    let start = Instant::now();
    while !t.screen(100, 24).contains("Git: main ↓1 · not fetched") {
        assert!(start.elapsed() < Duration::from_secs(20));
        t.app.tick();
    }
}

// --- The tree ---

fn folder(section: tfm_core::git::Section, name: &str) -> Row {
    Row::Folder(section, name.into())
}

/// The panel with new files in several folders, as a tree.
fn tree() -> Test {
    let mut t = repository();
    for name in ["a/b/c/1.txt", "a/b/c/2.txt", "a/b/d.txt", "sub/new.txt", "z.txt"] {
        let path = t.path("left").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }
    t.ctrl('g');
    wait_for_git(&mut t);
    t
}

/// The lines of the panel's lists.
fn lines(t: &mut Test) -> Vec<String> {
    let screen = t.screen(100, 24);
    let rows = screen.lines().skip(3).map(|l| l.chars().skip(53).take(46).collect::<String>());
    rows.map(|l| l.trim_end().to_string()).take_while(|l| !l.is_empty()).collect()
}

#[test]
fn shows_a_tree() {
    let mut t = tree();
    let shown = lines(&mut t);
    let expected = [
        "▾ a/b",
        "├─▾ c",
        "│ ├── 1.txt",
        "│ └── 2.txt",
        "└── d.txt",
        "▾ sub",
        "└── new.txt",
        "  z.txt",
    ];
    assert_eq!(
        shown[1..].iter().map(|l| l.trim_end_matches([' ', 'U'])).collect::<Vec<_>>(),
        expected
    );
    assert!(shown[3].ends_with(" U"));
}

#[test]
fn folders_fold() {
    let mut t = tree();
    t.put(folder(Changes, "a/b"));
    t.press(KeyCode::Enter);
    let shown = lines(&mut t);
    assert!(shown[1].starts_with("▸ a/b") && shown[1].ends_with(" 3"), "{shown:?}");
    assert!(shown[2].starts_with("▾ sub"));
    // Reading the status again doesn't unfold it.
    wait_for_git(&mut t);
    assert_eq!(t.cursor(), folder(Changes, "a/b"));
    assert!(lines(&mut t)[2].starts_with("▾ sub"));
    t.press(KeyCode::Enter);
    assert_eq!(lines(&mut t).len(), 9);
    t.press(KeyCode::F(3));
    assert_eq!(t.notice(), "Choose a changed file first");
}

#[test]
fn a_folder_is_staged_with_everything_in_it() {
    let mut t = tree();
    t.put(folder(Changes, "a/b"));
    t.press(KeyCode::Char(' '));
    // On to a file outside of it, not to a folder.
    assert_eq!(t.cursor(), file(Changes, "sub/new.txt"));
    wait_for_git(&mut t);
    assert_eq!(t.section_names(Staged), ["a/b/c/1.txt", "a/b/c/2.txt", "a/b/d.txt"]);
    assert_eq!(t.section_names(Changes), ["sub/new.txt", "z.txt"]);
    t.put(folder(Staged, "a/b/c"));
    t.press(KeyCode::Char(' '));
    wait_for_git(&mut t);
    assert_eq!(t.section_names(Staged), ["a/b/d.txt"]);
}

#[test]
fn f9_switches_between_tree_and_list_and_remembers_it() {
    let mut t = tree();
    let config = t.path("config.toml");
    t.app.configure(Some(config.clone()));
    assert!(t.screen(100, 24).contains("F9 List"), "{}", t.screen(100, 24));
    t.put(folder(Changes, "a/b/c"));
    t.press(KeyCode::F(9));
    // The cursor stays near.
    assert_eq!(t.cursor(), file(Changes, "a/b/c/1.txt"));
    let screen = t.screen(100, 24);
    assert!(screen.contains("F9 Tree") && screen.contains("1.txt  a/b/c"), "{screen}");
    assert_eq!(fs::read_to_string(&config).unwrap().trim(), "git_tree = false");
    t.app.git.flat = false;
    t.app.configure(Some(config));
    assert!(t.app.git.flat);
    t.ctrl('l');
    assert!(!t.app.git.flat && t.app.dialog.is_none());
    // The name in the border switches, too.
    t.click_text(" tree ");
    assert!(t.app.git.flat);
    // In the file panel, the key is for sorting.
    t.press(KeyCode::Tab);
    assert!(t.screen(100, 24).contains("F9 Sort"));
    t.press(KeyCode::F(9));
    assert!(t.app.dialog.is_some());
}

#[test]
fn the_last_folder_ends_the_tree_line() {
    let mut t = repository();
    for name in ["a/b/1.txt", "a/c/2.txt"] {
        let path = t.path("left").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }
    t.ctrl('g');
    wait_for_git(&mut t);
    let shown = lines(&mut t);
    let shown: Vec<_> = shown[1..].iter().map(|l| l.trim_end_matches([' ', 'U'])).collect();
    assert_eq!(shown, ["▾ a", "├─▾ b", "│ └── 1.txt", "└─▾ c", "  └── 2.txt"]);
    // With little room, the name gets shorter, not the lines.
    t.put(file(Changes, "a/c/2.txt"));
    assert!(t.screen(30, 24).contains("  └── "));
}
