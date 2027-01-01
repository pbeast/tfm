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
    let mut t = Test::new();
    // Also on a busy computer, short commands are done at once.
    t.app.git.tools.patience = Duration::from_secs(20);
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
            .map(|i| Changed {
                path: format!("{change:?}{i}").into(),
                old_path: None,
                change,
                only_inside: false,
            })
            .collect()
    };
    Status {
        root: "/r".into(),
        head: Head::Branch(branch.into()),
        oid: Some("1234567890".into()),
        upstream,
        upstream_oid: None,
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

/// The commit in this line of the history.
fn commit_row(t: &Test, n: usize) -> Row {
    Row::Commit(t.app.git.history().unwrap()[n].id.clone())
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
    assert!(matches!(t.cursor(), Row::Commit(_)));
    t.press(KeyCode::Left);
    assert_eq!(t.cursor(), file(Changes, "sub/new.txt"));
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
    keys.extend([5, 6, 8].map(|n| KeyEvent::new(KeyCode::F(n), KeyModifiers::SHIFT)));
    keys.extend(
        "cxkdwasif".chars().map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)),
    );
    keys.push(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT));
    keys.extend([3, 4, 5, 6, 7].map(|n| KeyEvent::new(KeyCode::F(n), KeyModifiers::CONTROL)));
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
    // Without files, it goes to what comes after them.
    assert!(matches!(t.cursor(), Row::Commit(_)));
    t.press(KeyCode::Char(' '));
    assert!(matches!(t.cursor(), Row::Commit(_)));
    t.press(KeyCode::Left);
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
fn stage_anyway_is_about_the_file_in_the_question() {
    let mut t = conflict();
    fs::write(t.path("left/two.rs"), "<<<<<<< ours\n").unwrap();
    wait_for_git(&mut t);
    t.put(file(Conflicts, "one.txt"));
    t.press(KeyCode::Char(' '));
    // Meanwhile, it is resolved elsewhere, and the cursor goes to the other file.
    fs::write(t.path("left/one.txt"), "resolved\n").unwrap();
    git(&t.path("left"), &["add", "one.txt"]);
    wait_for_git(&mut t);
    assert_eq!(t.cursor(), file(Staged, "one.txt"));
    t.put(file(Changes, "two.rs"));
    t.press(KeyCode::Char('s'));
    wait_for_git(&mut t);
    assert_eq!(t.section_names(Changes), ["two.rs"]);
}

/// Adding `new.slow` to the next commit takes long.
#[cfg(unix)]
fn slow_staging() -> Test {
    let mut t = repository();
    let left = t.path("left");
    git(&left, &["config", "filter.slow.clean", "sleep 5; cat"]);
    fs::write(left.join(".git/info/attributes"), "*.slow filter=slow\n").unwrap();
    fs::write(left.join("new.slow"), "x").unwrap();
    t.app.git.tools.patience = Duration::ZERO;
    t.ctrl('g');
    wait_for_git(&mut t);
    t.put(file(Changes, "new.slow"));
    let start = Instant::now();
    t.press(KeyCode::Char(' '));
    assert!(start.elapsed() < Duration::from_secs(2), "it holds up the user");
    assert_eq!(t.notice(), "Git is working. Esc stops it");
    t
}

#[cfg(unix)]
#[test]
fn slow_staging_can_be_stopped() {
    let mut t = slow_staging();
    // Nothing else may get in its way.
    assert!(t.press_git(GitButton::Commit).is_none() && t.app.dialog.is_none());
    assert_eq!(t.notice(), "Git is still working. Esc stops it");
    t.press(KeyCode::Esc);
    wait_until(&mut t, |app| app.notice.as_deref() == Some("Stopped"));
    wait_for_git(&mut t);
    assert_eq!((t.section_names(Staged).len(), t.app.dialog.is_none()), (0, true));
    assert!(!t.path("left/.git/index.lock").exists());
}

#[cfg(unix)]
#[test]
fn slow_staging_ends_by_itself() {
    let mut t = slow_staging();
    wait_until(&mut t, |app| app.git.status().is_some_and(|s| s.staged.len() == 1));
}

#[test]
fn a_late_answer_doesnt_cover_what_the_user_does() {
    let mut t = panel();
    t.app.git.tools.patience = Duration::ZERO;
    for busy in [false, true] {
        t.put(file(Changes, "two.rs"));
        t.press(KeyCode::Enter);
        if busy {
            t.press(KeyCode::F(1));
        }
        wait_until(&mut t, |app| !app.git.is_busy());
        assert_eq!(t.app.viewer.is_some(), !busy);
        t.app.viewer = None;
    }
}

#[test]
fn works_with_little_room_and_the_mouse() {
    let mut t = panel();
    for i in 0..40 {
        fs::write(t.path("left").join(format!("many{i:02}")), "").unwrap();
    }
    wait_for_git(&mut t);
    t.put(file(Changes, "two.rs"));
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

/// Settings of a repository can name programs that a fetch runs.
#[cfg(unix)]
#[test]
fn only_looking_at_a_folder_doesnt_fetch() {
    let mut t = repository();
    let (right, mark) = (t.path("right"), t.path("mark"));
    init(&right);
    git(&right, &["remote", "add", "origin", "ssh://example.invalid/x"]);
    let program = format!("touch '{}'; false", mark.display());
    git(&right, &["config", "core.sshCommand", &program]);
    t.ctrl('g');
    wait_for_git(&mut t);
    t.press(KeyCode::Tab);
    t.app.open_dir(&right);
    for _ in 0..3 {
        wait_for_git(&mut t);
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!mark.exists());
    // Going to the panel says that the user wants to work with it.
    t.press(KeyCode::Tab);
    wait_until(&mut t, |_| mark.exists());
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

/// The lines of the panel's changed files.
fn lines(t: &mut Test) -> Vec<String> {
    let screen = t.screen(100, 24);
    let rows = screen.lines().skip(3).map(|l| l.chars().skip(53).take(46).collect::<String>());
    rows.map(|l| l.trim_end().to_string()).take_while(|l| !l.contains(" History ─")).collect()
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

// --- Pull requests ---

use tfm_core::git::pulls::{Checks, PullRequest, Pulls};

fn two_pulls(_: &Path) -> Pulls {
    let pull = |number, title: &str, draft, checks| PullRequest {
        number,
        title: title.into(),
        url: format!("https://github.com/a/b/pull/{number}"),
        draft,
        checks,
    };
    Pulls::Open(vec![
        pull(12, "Add Git support", false, Checks::Passed),
        pull(9, "Broken\u{1b}[31m", true, Checks::Failed),
        pull(8, "Slow", false, Checks::Running),
        pull(7, "Unchecked", false, Checks::None),
    ])
}

/// The panel of a repository with these pull requests.
fn with_pulls(read: fn(&Path) -> Pulls) -> Test {
    let mut t = repository();
    t.app.git.tools.pulls = read;
    t.app.git.tools.open = |app, url| app.notice = Some(format!("opened {url}"));
    t.ctrl('g');
    wait_until(&mut t, |app| app.git.pulls().is_some());
    wait_for_git(&mut t);
    t
}

fn line_with(t: &mut Test, text: &str) -> String {
    let screen = t.screen(100, 24);
    let line = screen.lines().find(|l| l.contains(text)).unwrap_or_else(|| panic!("{screen}"));
    line.trim_end_matches('"').to_string()
}

#[test]
fn lists_pull_requests() {
    let mut t = with_pulls(two_pulls);
    assert!(t.screen(100, 24).contains("├─ Pull requests 4 ─"));
    assert!(line_with(&mut t, "#12 Add Git support").ends_with(" ✓ │"));
    let broken = line_with(&mut t, "#9 Broken");
    assert!(broken.ends_with(" draft ✗ │") && !broken.contains('\u{1b}'), "{broken}");
    assert!(line_with(&mut t, "#8 Slow").ends_with(" ● │"));
    assert!(line_with(&mut t, "#7 Unchecked").ends_with("    │"));
    t.put(Row::Pull(9));
    assert!(t.press(KeyCode::Enter).is_none());
    assert_eq!(t.notice(), "opened https://github.com/a/b/pull/9");
    // Between the files and the history.
    t.press(KeyCode::Right);
    assert_eq!(t.cursor(), commit_row(&t, 0));
    t.press(KeyCode::Left);
    assert_eq!(t.cursor(), Row::Pull(12));
    t.click_text("#8 Slow");
    t.click_text("#8 Slow");
    assert_eq!(t.notice(), "opened https://github.com/a/b/pull/8");
}

#[test]
fn says_why_there_are_no_pull_requests() {
    type Read = fn(&Path) -> Pulls;
    let cases: [(Read, &str); 4] = [
        (|_| Pulls::NoGh, "Install gh to see pull requests"),
        (|_| Pulls::SignedOut, "Run gh auth login to see pull requests"),
        (|_| Pulls::Failed("no\u{1b} network".into()), "no\u{fffd} network"),
        (|_| Pulls::Open(Vec::new()), "None are open"),
    ];
    for (read, text) in cases {
        let screen = with_pulls(read).screen(100, 24);
        assert!(screen.contains(text) && screen.contains("├─ Pull requests ─"), "{screen}");
    }
    assert!(!with_pulls(|_| Pulls::NotGitHub).screen(100, 24).contains("Pull requests"));
}

#[test]
fn reads_pull_requests_only_when_needed() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static READ: AtomicUsize = AtomicUsize::new(0);
    fn count(_: &Path) -> Pulls {
        READ.fetch_add(1, Ordering::Relaxed);
        Pulls::Open(Vec::new())
    }
    let mut t = repository();
    t.app.git.tools.pulls = count;
    wait_for_git(&mut t);
    assert_eq!(READ.load(Ordering::Relaxed), 0, "the panel is closed");
    t.ctrl('g');
    wait_until(&mut t, |app| app.git.pulls().is_some());
    t.ctrl('g');
    t.ctrl('g');
    wait_for_git(&mut t);
    assert_eq!(READ.load(Ordering::Relaxed), 1, "it was read a moment ago");
    t.app.git_finished(GitButton::Push, true);
    wait_until(&mut t, |_| READ.load(Ordering::Relaxed) == 2);
    // Another repository has others.
    init(&t.path("right"));
    t.press(KeyCode::Tab);
    t.press(KeyCode::Tab);
    t.app.open_dir(&t.path("right"));
    t.app.tick();
    assert!(t.app.git.pulls().is_none());
    wait_until(&mut t, |_| READ.load(Ordering::Relaxed) == 3);
}

/// A panel that counts how often its pull requests are read.
macro_rules! counted {
    ($t:ident, $count:ident) => {
        static READ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let $count = || READ.load(std::sync::atomic::Ordering::Relaxed);
        let mut $t = with_pulls(|_| {
            READ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Pulls::Open(Vec::new())
        });
    };
}

#[test]
fn reads_pull_requests_every_minute() {
    counted!(t, count);
    t.app.git.age_pulls(Duration::from_secs(50));
    wait_for_git(&mut t);
    assert_eq!(count(), 1);
    t.app.git.age_pulls(Duration::from_secs(11));
    wait_until(&mut t, |_| count() == 2);
}

#[test]
fn reads_pull_requests_when_the_branch_changes() {
    counted!(t, count);
    git(&t.path("left"), &["commit", "--quiet", "--allow-empty", "--message", "elsewhere"]);
    wait_for_git(&mut t);
    wait_until(&mut t, |_| count() == 2);
    // Changed files make no difference.
    fs::write(t.path("left/new.txt"), "").unwrap();
    wait_for_git(&mut t);
    assert_eq!(count(), 2);
}

#[test]
fn ctrl_r_reads_everything_again() {
    counted!(t, count);
    git(&t.path("left"), &["tag", "v3"]);
    wait_for_git(&mut t);
    assert!(!t.screen(100, 24).contains("[v3]"));
    // Also while a message is typed, which stays.
    t.text("Fix");
    t.ctrl('r');
    assert_eq!(t.notice(), "Refreshing");
    assert_eq!(t.app.git.message().text(), "Fix");
    wait_until(&mut t, |_| count() == 2);
    wait_for_git(&mut t);
    assert!(t.screen(100, 24).contains("[v3]"));
    // The palette has it, too.
    t.ctrl('p');
    t.text("git: refresh");
    t.press(KeyCode::Enter);
    wait_until(&mut t, |_| count() == 3);
    // In the file panel, the key still renames.
    t.press(KeyCode::Tab);
    t.on("one.txt");
    t.ctrl('r');
    assert!(t.app.dialog.is_some());
}

// --- History ---

#[test]
fn shows_the_history() {
    let mut t = repository();
    let left = t.path("left");
    git(&left, &["checkout", "--quiet", "-b", "side"]);
    git(&left, &["commit", "--quiet", "--allow-empty", "--message", "on the side"]);
    git(&left, &["checkout", "--quiet", "main"]);
    git(&left, &["merge", "--quiet", "--no-ff", "--message", "merged", "side"]);
    git(&left, &["tag", "v1"]);
    t.ctrl('g');
    wait_for_git(&mut t);
    let screen = t.screen(100, 24);
    assert!(screen.contains("├─ History ─"), "{screen}");
    assert!(line_with(&mut t, "merged").contains("│ ●─╮ [main] [v1] merged "), "{screen}");
    assert!(line_with(&mut t, "on the side").contains("│ │ ● [side] on the side "), "{screen}");
    let first = line_with(&mut t, " first ");
    assert!(first.contains("│ ●─╯ first ") && first.ends_with(" Test │"), "{first}");
    // The author gives way first.
    let narrow = t.screen(60, 24);
    let line = narrow.lines().find(|l| l.contains("on the side")).unwrap();
    assert!(!line.contains("Test"), "{narrow}");
    for (width, height) in [(30, 8), (10, 3), (1, 1)] {
        t.screen(width, height);
    }
    t.put(commit_row(&t, 2));
    t.press(KeyCode::Enter);
    let Row::Commit(id) = commit_row(&t, 2) else { unreachable!() };
    let shown = t.screen(100, 24);
    assert!(shown.contains(&format!("{}.diff", &id[..7])) && shown.contains("+one"), "{shown}");
}

#[test]
fn the_history_follows_new_commits() {
    let mut t = Test::new();
    init(&t.path("left"));
    t.ctrl('g');
    wait_for_git(&mut t);
    assert!(t.screen(100, 24).contains("No commits yet"));
    git(&t.path("left"), &["add", "--all"]);
    git(&t.path("left"), &["commit", "--quiet", "--message", "begin"]);
    wait_for_git(&mut t);
    assert!(line_with(&mut t, "[main] begin").contains('●'));
    // A branch with the same commit.
    git(&t.path("left"), &["checkout", "--quiet", "-b", "next"]);
    wait_for_git(&mut t);
    assert!(t.screen(100, 24).contains("[next] [main] begin"));
    // What the status doesn't tell is read when the panel is opened.
    git(&t.path("left"), &["tag", "v2"]);
    t.ctrl('g');
    t.ctrl('g');
    wait_for_git(&mut t);
    assert!(t.screen(100, 24).contains("[v2]"));
}

#[test]
fn a_wide_graph_leaves_room_for_the_titles() {
    let mut t = repository();
    let left = t.path("left");
    for i in 0..12 {
        git(&left, &["checkout", "--quiet", "-b", &format!("b{i}"), "main"]);
        git(&left, &["commit", "--quiet", "--allow-empty", "--message", &format!("side {i}")]);
    }
    git(&left, &["checkout", "--quiet", "main"]);
    let names: Vec<String> = (0..12).map(|i| format!("b{i}")).collect();
    let mut merge = vec!["merge", "--quiet", "--no-ff", "--message", "octopus"];
    merge.extend(names.iter().map(String::as_str));
    git(&left, &merge);
    t.ctrl('g');
    wait_for_git(&mut t);
    let line = line_with(&mut t, "octopus");
    let graph = line.split("[main]").next().unwrap().rsplit("│ ").next().unwrap();
    // Eight lanes, with a column between them.
    assert_eq!(graph.trim_end().chars().count(), 15, "{line}");
}

#[test]
fn returning_to_a_repository_doesnt_ask_again() {
    counted!(t, count);
    let right = t.path("right");
    init(&right);
    t.press(KeyCode::Tab);
    t.app.open_dir(&right);
    wait_until(&mut t, |_| count() == 2);
    wait_until(&mut t, |app| app.git.pulls().is_some());
    let left = t.path("left");
    t.app.open_dir(&left);
    wait_for_git(&mut t);
    assert!(t.app.git.pulls().is_some(), "still known");
    t.app.tick();
    assert_eq!(count(), 2);
    // After a minute, it does.
    t.app.git.age_pulls(Duration::from_secs(61));
    wait_until(&mut t, |_| count() == 3);
}

#[test]
fn the_history_notices_a_rewritten_upstream() {
    let mut t = panel();
    t.remote("origin");
    let left = t.path("left");
    git(&left, &["push", "--quiet", "--set-upstream", "origin", "main"]);
    // The same numbers each time: one commit ahead, one behind.
    let rewrite = |message: &str| {
        git(&left, &["commit", "--quiet", "--allow-empty", "--message", message]);
        git(&left, &["push", "--quiet", "--force"]);
        git(&left, &["reset", "--quiet", "--soft", "HEAD~1"]);
    };
    for message in ["their first", "their second"] {
        rewrite(message);
        wait_for_git(&mut t);
        wait_for_git(&mut t);
        assert!(t.app.git.history().unwrap().iter().any(|c| c.title == message), "{message}");
    }
}

#[test]
fn explains_changes_inside_a_submodule() {
    let mut t = panel();
    let left = t.path("left");
    let source = t.path("source");
    fs::create_dir(&source).unwrap();
    init(&source);
    fs::write(source.join("inside.txt"), "a\n").unwrap();
    git(&source, &["add", "--all"]);
    git(&source, &["commit", "--quiet", "--message", "source"]);
    let from = source.to_str().unwrap();
    let add = ["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", from, "module"];
    git(&left, &add);
    git(&left, &["commit", "--quiet", "--message", "module"]);
    fs::write(left.join("module/inside.txt"), "b\n").unwrap();
    wait_for_git(&mut t);
    t.put(file(Changes, "module"));
    t.press(KeyCode::Char(' '));
    assert_eq!(t.notice(), "Commit the changes inside the submodule first");
}
