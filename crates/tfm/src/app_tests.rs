use super::*;
use crate::transfer::TransferFocus;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::fs;
use tfm_core::pack::Encryption;

#[path = "git_tests.rs"]
mod git;
#[cfg(unix)]
#[path = "remote_tests.rs"]
mod remote;
#[path = "updates_tests.rs"]
mod updates;

struct Test {
    dir: tempfile::TempDir,
    app: App,
}

impl Test {
    /// left/{one.txt, two.rs, sub/} and an empty right.
    fn new() -> Test {
        let dir = tempfile::tempdir().unwrap();
        let (l, r) = (dir.path().join("left"), dir.path().join("right"));
        fs::create_dir_all(l.join("sub")).unwrap();
        fs::create_dir(&r).unwrap();
        fs::write(l.join("one.txt"), "one").unwrap();
        fs::write(l.join("two.rs"), "two").unwrap();
        let app = App::new(tfm_core::platform::native(), &l, &r).unwrap();
        Test { dir, app }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    fn press(&mut self, code: KeyCode) -> Option<Effect> {
        self.app.key(code.into())
    }

    fn ctrl(&mut self, c: char) -> Option<Effect> {
        self.app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
    }

    fn text(&mut self, text: &str) {
        for c in text.chars() {
            self.press(KeyCode::Char(c));
        }
    }

    fn on(&mut self, name: &str) {
        assert!(self.app.panel_mut().move_to_name(name.as_ref()), "no {name}");
    }

    fn finish_jobs(&mut self) {
        let start = Instant::now();
        while !self.app.jobs.is_empty() {
            assert!(start.elapsed() < Duration::from_secs(20), "job hangs");
            self.app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn screen(&mut self, width: u16, height: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(width, height)).unwrap();
        t.draw(|f| crate::draw::draw(f, &mut self.app)).unwrap();
        t.backend().to_string()
    }

    fn buffer(&mut self, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let mut t = Terminal::new(TestBackend::new(width, height)).unwrap();
        t.draw(|f| crate::draw::draw(f, &mut self.app)).unwrap();
        t.backend().buffer().clone()
    }

    fn choice(&self) -> &Choice {
        match &self.app.dialog {
            Some(Dialog::Choice(c)) => c,
            _ => panic!("no choice dialog"),
        }
    }
}

#[test]
fn typing_goes_to_the_command_line() {
    let mut t = Test::new();
    t.text("ls -l *+");
    assert_eq!(t.app.command.text(), "ls -l *+");
    match t.press(KeyCode::Enter) {
        Some(Effect::Run { title, command }) => {
            assert_eq!(title, "ls -l *+");
            assert_eq!(command.get_current_dir(), Some(t.path("left").as_path()));
        }
        _ => panic!("not run"),
    }
    assert!(t.app.command.is_empty());
    t.app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert_eq!(t.app.command.text(), "ls -l *+");
    t.press(KeyCode::Esc);
    assert!(t.app.command.is_empty());
}

#[test]
fn every_f_key_action_has_a_ctrl_letter() {
    let plain = KeyModifiers::NONE;
    let shift = KeyModifiers::SHIFT;
    let keys = [
        (1, plain, 'p'),
        (2, plain, 'z'),
        (3, plain, 'v'),
        (4, plain, 'e'),
        (5, plain, 'c'),
        (6, plain, 'x'),
        (7, plain, 'k'),
        (8, plain, 'd'),
        (9, plain, 'l'),
        (6, shift, 'r'),
        (8, shift, 'w'),
    ];
    for (n, mods, letter) in keys {
        let shown = |ctrl: bool| {
            let mut t = Test::new();
            t.on("one.txt");
            let effect =
                if ctrl { t.ctrl(letter) } else { t.app.key(KeyEvent::new(KeyCode::F(n), mods)) };
            let effect = effect.map(|e| std::mem::discriminant(&e));
            let dialog = t.app.dialog.as_ref().map(|d| match d {
                Dialog::Input(d) => d.title.clone(),
                Dialog::Transfer(d) => d.title().into(),
                Dialog::Link(_) => "link".into(),
                Dialog::Choice(c) => c.title.clone(),
                Dialog::Progress(..) => "progress".into(),
                Dialog::Opening => "opening".into(),
                Dialog::Connecting => "connecting".into(),
                Dialog::CheckingUpdates => "checking".into(),
                Dialog::Secret(d) => d.title.clone(),
                Dialog::Palette(_) => "palette".into(),
                Dialog::Settings(_) => "settings".into(),
                Dialog::Places(_) => "places".into(),
                Dialog::Servers(_) => "servers".into(),
                Dialog::ServerForm(_) => "server".into(),
            });
            let viewer = t.app.viewer.is_some();
            assert!(effect.is_some() || dialog.is_some() || viewer, "F{n} does nothing");
            (effect, dialog, viewer)
        };
        assert_eq!(shown(false), shown(true), "F{n}");
    }
}

#[test]
fn copies_to_the_other_panel() {
    let mut t = Test::new();
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(fs::read(t.path("right/one.txt")).unwrap(), b"one");
    assert!(t.app.panels[1].panel.entries().any(|e| e.name == "one.txt"));
}

#[test]
fn conflict_can_be_renamed() {
    let mut t = Test::new();
    fs::write(t.path("right/one.txt"), "old").unwrap();
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.press(KeyCode::Enter);
    let start = Instant::now();
    while !matches!(t.app.dialog, Some(Dialog::Choice(_))) {
        assert!(start.elapsed() < Duration::from_secs(20));
        t.app.tick();
    }
    assert!(t.screen(100, 30).contains("Already exists"));
    t.press(KeyCode::Char('r'));
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(fs::read(t.path("right/one.txt")).unwrap(), b"old");
    assert_eq!(fs::read(t.path("right/one (2).txt")).unwrap(), b"one");
}

#[test]
fn a_background_question_doesnt_take_the_keyboard() {
    let mut t = Test::new();
    fs::write(t.path("right/one.txt"), "old").unwrap();
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.press(KeyCode::Enter);
    let start = Instant::now();
    while t.app.jobs[0].question.is_none() {
        assert!(start.elapsed() < Duration::from_secs(20));
        t.app.tick();
    }
    t.press(KeyCode::Esc); // later
    t.app.tick();
    assert!(t.app.dialog.is_none());
    t.text("o");
    assert_eq!(t.app.command.text(), "o");
    assert!(t.screen(100, 30).contains("needs an answer"));
    t.ctrl('b');
    t.press(KeyCode::Char('o'));
    t.finish_jobs();
    assert_eq!(fs::read(t.path("right/one.txt")).unwrap(), b"one");
}

#[test]
fn renames_in_place_even_only_by_case() {
    let mut t = Test::new();
    t.on("sub");
    t.ctrl('r');
    t.text("SUB");
    t.press(KeyCode::Enter);
    t.finish_jobs();
    let names: Vec<_> =
        t.app.panel().entries().map(|e| e.name.to_string_lossy().into_owned()).collect();
    assert_eq!(names, ["..", "SUB", "one.txt", "two.rs"]);
}

#[test]
fn enter_alone_never_deletes_permanently() {
    let mut t = Test::new();
    t.on("one.txt");
    t.app.key(KeyEvent::new(KeyCode::F(8), KeyModifiers::SHIFT));
    assert_eq!(t.choice().title, "Delete permanently");
    t.press(KeyCode::Enter);
    assert!(t.path("left/one.txt").exists());

    // Pressing the shortcut twice doesn't confirm either.
    t.ctrl('w');
    t.ctrl('d');
    assert!(t.app.dialog.is_some());
    t.press(KeyCode::Char('d'));
    t.finish_jobs();
    assert!(!t.path("left/one.txt").exists());
}

#[test]
fn makes_nested_folders() {
    let mut t = Test::new();
    t.press(KeyCode::F(7));
    t.text("new/deep");
    t.press(KeyCode::Enter);
    assert!(t.path("left/new/deep").is_dir());
    assert_eq!(t.app.panel().current().unwrap().name, "new");
}

#[test]
fn selects_by_mask() {
    let mut t = Test::new();
    t.ctrl('a');
    t.text("*.rs");
    t.press(KeyCode::Enter);
    assert_eq!(t.app.panel().targets(), [t.path("left/two.rs")]);

    t.ctrl('a');
    t.press(KeyCode::Tab);
    assert!(t.screen(100, 30).contains("Mode: < Select >"));
    t.press(KeyCode::Left);
    let screen = t.screen(100, 30);
    assert!(screen.contains("Mode: < Invert >") && screen.contains("Invert selection"), "{screen}");
    t.press(KeyCode::Enter);
    assert_eq!(t.app.panel().targets(), [t.path("left/one.txt")]);
}

#[test]
fn space_selects_when_the_command_line_is_empty() {
    let mut t = Test::new();
    fs::write(t.path("left/two words"), "").unwrap();
    t.app.reload();
    let count = |t: &Test| t.app.panel().selection_summary().0;
    t.on("one.txt");
    t.text(" ");
    assert_eq!((count(&t), t.current().as_str()), (1, "two words"));
    assert!(t.app.command.is_empty());
    // Again: deselects.
    t.on("one.txt");
    t.text(" ");
    assert_eq!(count(&t), 0);
    // In a command it is typed.
    t.on("one.txt");
    t.text("ls ");
    assert_eq!((t.app.command.text(), count(&t)), ("ls ", 0));
    t.press(KeyCode::Esc);
    // In quick find it is part of the name.
    t.ctrl('s');
    t.text("two ");
    assert_eq!(t.app.quick_find.as_deref(), Some("two "));
    assert_eq!((count(&t), t.current().as_str()), (0, "two words"));
}

#[test]
fn quick_find_moves_and_ignores_misses() {
    let mut t = Test::new();
    t.ctrl('s');
    t.text("tx");
    assert_eq!(t.app.quick_find.as_deref(), Some("t"));
    assert_eq!(t.app.panel().current().unwrap().name, "two.rs");
    t.press(KeyCode::Up);
    assert!(t.app.quick_find.is_none());
    assert_eq!(t.app.panel().current().unwrap().name, "one.txt");
}

#[test]
fn cd_changes_the_panel() {
    let mut t = Test::new();
    for (line, dir) in [("cd sub", "left/sub"), ("cd ../../right", "right"), ("cd -", "left/sub")] {
        t.text(line);
        assert!(t.press(KeyCode::Enter).is_none());
        assert_eq!(t.app.panel().path(), t.path(dir), "{line}");
    }
}

#[test]
fn cd_with_shell_syntax_goes_to_the_shell() {
    assert_eq!(parse_cd("cd"), Some("~".into()));
    assert_eq!(parse_cd("cd 'a b'"), Some("a b".into()));
    assert_eq!(parse_cd("cd a && ls"), None);
    assert_eq!(parse_cd("cdrecord"), None);
    #[cfg(unix)]
    assert_eq!(parse_cd(r"cd a\ b"), Some("a b".into()));
}

#[test]
fn views_a_file() {
    let mut t = Test::new();
    t.on("one.txt");
    t.press(KeyCode::F(3));
    let s = t.screen(80, 10);
    assert!(s.contains("one.txt") && s.contains("100%") || s.contains("0%"), "{s}");
    t.press(KeyCode::F(4));
    assert!(t.screen(80, 10).contains("6F 6E 65"));
    t.press(KeyCode::Esc);
    assert!(t.app.viewer.is_none());
}

#[test]
fn draws_at_any_size() {
    let mut t = Test::new();
    t.on("one.txt");
    for key in [None, Some(1), Some(3), Some(5), Some(8), Some(9)] {
        t.app.dialog = None;
        t.app.viewer = None;
        if let Some(n) = key {
            t.press(KeyCode::F(n));
        }
        for (w, h) in [(1, 1), (5, 3), (20, 6), (40, 10), (80, 24), (250, 80)] {
            t.screen(w, h);
        }
    }
}

impl Test {
    /// Clicks an entry where it was last drawn.
    fn click(&mut self, button: MouseButton, panel: usize, name: &str) -> Option<Effect> {
        self.screen(80, 20);
        let v = &self.app.panels[panel];
        let row = v.panel.entries().position(|e| e.name == name).expect(name) - v.top;
        self.mouse(MouseEventKind::Down(button), v.list.x + 3, v.list.y + row as u16)
    }

    fn mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) -> Option<Effect> {
        self.app.mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE })
    }

    fn current(&self) -> String {
        self.app.panel().current().unwrap().display_name()
    }
}

#[test]
fn right_click_selects_and_deselects() {
    let mut t = Test::new();
    t.click(MouseButton::Right, 0, "one.txt");
    t.click(MouseButton::Right, 0, "two.rs");
    assert_eq!(t.app.panel().targets(), [t.path("left/one.txt"), t.path("left/two.rs")]);
    t.click(MouseButton::Right, 0, "one.txt");
    assert_eq!(t.app.panel().targets(), [t.path("left/two.rs")]);
    t.click(MouseButton::Right, 0, "..");
    assert_eq!(t.app.panel().selection_summary().0, 1);
}

#[test]
fn double_click_opens_folders_even_with_a_command_typed() {
    let mut t = Test::new();
    t.text("ls");
    t.click(MouseButton::Left, 0, "sub");
    assert_eq!((t.current().as_str(), t.app.panel().path()), ("sub", &*t.path("left")));
    assert!(t.click(MouseButton::Left, 0, "sub").is_none());
    assert_eq!(t.app.panel().path(), t.path("left/sub"));
    assert_eq!(t.app.command.text(), "ls");
    t.click(MouseButton::Left, 0, "..");
    t.click(MouseButton::Left, 0, "..");
    assert_eq!(t.app.panel().path(), t.path("left"));
}

#[cfg(unix)]
#[test]
fn double_click_opens_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let mut t = Test::new();
    fs::write(t.path("left/one.txt"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(t.path("left/one.txt"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(t.click(MouseButton::Left, 0, "one.txt").is_none());
    // A program is run, so that the test doesn't open a window.
    match t.click(MouseButton::Left, 0, "one.txt") {
        Some(Effect::Run { command, .. }) => {
            assert_eq!(command.get_program(), t.path("left/one.txt").as_os_str());
        }
        _ => panic!("not opened"),
    }
}

#[test]
fn slow_or_separate_clicks_open_nothing() {
    let mut t = Test::new();
    t.click(MouseButton::Left, 0, "sub");
    t.app.last_click.as_mut().unwrap().0 -= DOUBLE_CLICK;
    t.click(MouseButton::Left, 0, "sub");
    t.click(MouseButton::Left, 0, "one.txt");
    t.click(MouseButton::Left, 0, "sub");
    t.click(MouseButton::Right, 0, "sub");
    t.click(MouseButton::Left, 0, "sub");
    assert_eq!(t.app.panel().path(), t.path("left"));
}

#[test]
fn clicks_reach_the_right_entry_in_the_right_panel() {
    let mut t = Test::new();
    for i in 10..60 {
        fs::write(t.path(&format!("right/f{i}")), "").unwrap();
    }
    t.app.reload();
    t.app.panels[1].panel.move_to(usize::MAX);
    t.click(MouseButton::Left, 1, "f55");
    assert_eq!((t.app.active, t.current().as_str()), (1, "f55"));
    // Below the last entry: only activates the panel.
    let list = t.app.panels[0].list;
    t.mouse(MouseEventKind::Down(MouseButton::Left), list.x, list.bottom() - 1);
    assert_eq!((t.app.active, t.current().as_str()), (0, ".."));
    // On the border: nothing.
    let list = t.app.panels[1].list;
    t.mouse(MouseEventKind::Down(MouseButton::Left), list.x, list.y - 1);
    assert_eq!(t.app.active, 0);
}

#[test]
fn wheel_scrolls_and_dialogs_ignore_clicks() {
    let mut t = Test::new();
    t.mouse(MouseEventKind::ScrollDown, 1, 1);
    assert_eq!(t.current(), "sub");
    t.on("one.txt");
    t.ctrl('w');
    let focus = t.choice().focus;
    t.mouse(MouseEventKind::ScrollUp, 1, 1);
    t.click(MouseButton::Left, 0, "sub");
    assert_eq!(t.choice().focus, focus);
    assert_eq!(t.current(), "one.txt");
}

impl Test {
    /// Clicks a text where it is on the screen.
    fn click_text(&mut self, text: &str) -> Option<Effect> {
        let screen = self.screen(100, 20);
        let (row, line) = screen.lines().enumerate().find(|(_, l)| l.contains(text)).expect(text);
        // The test backend puts a quote before every line.
        let column = line.split(text).next().unwrap().chars().count() - 1;
        self.mouse(MouseEventKind::Down(MouseButton::Left), column as u16, row as u16)
    }
}

#[test]
fn footer_keys_can_be_clicked() {
    let mut t = Test::new();
    t.on("one.txt");
    assert!(matches!(t.click_text("Edit"), Some(Effect::Edit(_))));
    t.click_text(if cfg!(windows) { "Recycle" } else { "Trash" });
    assert_eq!(t.choice().title, TRASH);
    // The footer is still visible under the dialog, but doesn't react.
    assert!(t.click_text("Quit").is_none());
    assert_eq!(t.choice().title, TRASH);
    t.press(KeyCode::Esc);
    t.click_text("View");
    assert!(t.app.viewer.is_some());
    t.click_text("Hex");
    assert!(t.app.viewer.as_ref().unwrap().viewer.hex);
    t.click_text("Close");
    assert!(t.app.viewer.is_none());
    assert!(matches!(t.click_text("F10"), Some(Effect::Quit)));
}

#[test]
fn clicking_the_sort_order_opens_the_sort_menu() {
    let mut t = Test::new();
    t.app.panels[1].panel.sort_by(SortKey::Size);
    // In the inactive panel: activates it, so that the menu sorts that one.
    t.click_text("size ↓");
    assert_eq!((t.app.active, t.choice().title.as_str()), (1, "Sort by"));
    t.press(KeyCode::Char('e'));
    let sorts = |t: &Test| [t.app.panels[0].panel.sort, t.app.panels[1].panel.sort];
    assert_eq!(sorts(&t), [SortKey::Name, SortKey::Extension]);
    t.click_text("name ↓");
    t.press(KeyCode::Char('m'));
    assert_eq!((t.app.active, sorts(&t)), (0, [SortKey::Modified, SortKey::Extension]));
    // The text after the sort order isn't part of it, but moves it.
    t.app.panel_mut().set_show_hidden(true);
    t.click_text("hidden shown");
    assert!(t.app.dialog.is_none());
    t.click_text("modified ↓");
    assert_eq!(t.choice().title, "Sort by");
    t.press(KeyCode::Esc);
    // Covered by the preview.
    t.screen(100, 20);
    let covered = t.app.panels[1].sort_label;
    t.ctrl('q');
    t.screen(100, 20);
    t.mouse(MouseEventKind::Down(MouseButton::Left), covered.x, covered.y);
    assert!(t.app.dialog.is_none());
}

#[test]
fn mask_dialog_can_include_folders() {
    let mut t = Test::new();
    let count = |t: &Test| t.app.panel().selection_summary().0;
    t.ctrl('a');
    t.press(KeyCode::Enter);
    assert_eq!(count(&t), 2);
    t.ctrl('a');
    t.click_text("[ ] Include folders");
    assert!(t.screen(100, 20).contains("[x] Include folders"));
    t.press(KeyCode::Enter);
    assert_eq!(count(&t), 3);
    // The same from the keyboard, deselecting.
    t.ctrl('a');
    t.click_text("< Select >");
    t.press(KeyCode::Tab);
    t.press(KeyCode::Char(' '));
    let screen = t.screen(100, 20);
    assert!(screen.contains("< Deselect >") && screen.contains("[x] Include folders"), "{screen}");
    t.press(KeyCode::Enter);
    assert_eq!(count(&t), 0);
}

#[test]
fn right_drag_selects_and_deselects() {
    let mut t = Test::new();
    for i in 10..60 {
        fs::write(t.path(&format!("right/f{i}")), "").unwrap();
    }
    t.app.reload();
    let count = |t: &Test| t.app.panels[1].panel.selection_summary().0;
    let drag = MouseEventKind::Drag(MouseButton::Right);

    t.click(MouseButton::Right, 1, "f10");
    let list = t.app.panels[1].list;
    // Skipping rows, and over the other panel.
    t.mouse(drag, 2, list.y + 5);
    assert_eq!((count(&t), t.current().as_str(), t.app.active), (5, "f14", 1));
    // Past the bottom edge it scrolls, one entry for each movement.
    let shown = usize::from(list.height);
    for _ in 0..3 {
        t.mouse(drag, list.x, list.bottom() + 1);
        t.screen(80, 20);
    }
    assert_eq!(count(&t), shown + 2);
    assert_eq!(t.app.panels[1].top, 3);
    // After the button is up, movement does nothing.
    t.mouse(MouseEventKind::Up(MouseButton::Right), list.x, list.y);
    t.mouse(drag, list.x, list.y);
    assert_eq!(count(&t), shown + 2);

    // Starting on a selected entry deselects; dragging up to ".." is harmless.
    t.app.panels[1].panel.move_to(0);
    t.click(MouseButton::Right, 1, "f12");
    t.mouse(drag, list.x, list.y);
    assert_eq!((count(&t), t.current().as_str()), (shown - 1, ".."));

    // Dragging with the left button selects nothing.
    t.click(MouseButton::Left, 1, "f10");
    t.mouse(MouseEventKind::Drag(MouseButton::Left), list.x, list.y + 6);
    assert_eq!(count(&t), shown - 1);
}

#[test]
fn dialog_buttons_can_be_clicked() {
    let mut t = Test::new();
    // A question with buttons.
    t.on("one.txt");
    t.ctrl('w');
    t.click_text("Cancel [C]");
    assert!(t.app.dialog.is_none() && t.path("left/one.txt").exists());
    t.ctrl('w');
    t.click_text("Delete permanently [D]");
    t.finish_jobs();
    assert!(!t.path("left/one.txt").exists());
    // A vertical menu.
    t.ctrl('l');
    t.click_text("Size [S]");
    assert_eq!(t.app.panel().sort, SortKey::Size);
    // The keys named in a text dialog.
    t.ctrl('k');
    t.click_text("Cancel [Esc]");
    assert!(t.app.dialog.is_none());
    t.ctrl('k');
    t.text("new");
    // Wherever the focus is.
    t.press(KeyCode::BackTab);
    t.click_text("OK [Enter]");
    assert!(t.path("left/new").is_dir());
}

#[test]
fn tab_goes_to_the_buttons_of_text_dialogs() {
    let mut t = Test::new();
    t.on("one.txt");
    for open in ['k', 'c', 'a', 'r'] {
        // Back from the field, and with the arrows between the buttons.
        for keys in [&[KeyCode::BackTab][..], &[KeyCode::BackTab, KeyCode::Left, KeyCode::Right]] {
            for press in [KeyCode::Enter, KeyCode::Char(' ')] {
                t.ctrl(open);
                for key in keys {
                    t.press(*key);
                }
                // Only the field takes text.
                t.text("x");
                t.app.paste("y");
                t.press(press);
                assert!(t.app.dialog.is_none() && t.app.jobs.is_empty(), "{open} {press:?}");
            }
        }
    }
    assert!(!t.path("left/x").exists() && t.path("left/one.txt").exists());
    // Forwards to OK.
    t.ctrl('k');
    t.text("new");
    t.press(KeyCode::Tab);
    t.press(KeyCode::Char(' '));
    assert!(t.path("left/new").is_dir());
}

#[test]
fn buttons_look_like_buttons() {
    use ratatui::style::Color;
    let mut t = Test::new();
    let colours = |t: &mut Test, text: &str| {
        let buffer = t.buffer(100, 20);
        let screen = t.screen(100, 20);
        let (y, line) = screen.lines().enumerate().find(|(_, l)| l.contains(text)).expect(text);
        let x = line.split(text).next().unwrap().chars().count() - 1;
        let cell = &buffer[(x as u16, y as u16)];
        (cell.fg, cell.bg)
    };
    let (normal, focused) = ((Color::White, Color::DarkGray), (Color::Black, Color::Cyan));
    t.ctrl('k');
    assert_eq!(colours(&mut t, "OK [Enter]"), normal);
    t.press(KeyCode::Tab);
    assert_eq!(colours(&mut t, "OK [Enter]"), focused);
    assert_eq!(colours(&mut t, "Cancel [Esc]"), normal);
    t.press(KeyCode::Esc);
    t.on("one.txt");
    t.ctrl('w');
    assert_eq!(colours(&mut t, "Delete permanently [D]"), normal);
    assert_eq!(colours(&mut t, "Cancel [C]"), (Color::White, Color::Red));
    // Without room for the shortcuts, only the labels.
    t.press(KeyCode::Esc);
    t.ctrl('k');
    let screen = t.screen(30, 20);
    assert!(screen.contains(" OK    Cancel ") && !screen.contains("Esc"), "{screen}");
}

#[test]
fn progress_buttons() {
    use ProgressFocus::{Background, Cancel, Next};
    let press = |focus: &mut ProgressFocus, buttons, key: KeyCode| focus.key(buttons, key.into());
    let one = ProgressFocus::buttons(false, 1);
    let two = ProgressFocus::buttons(false, 2);
    let unpacking = ProgressFocus::buttons(true, 2);
    let mut focus = Background;
    assert_eq!(press(&mut focus, two, KeyCode::Tab), None);
    assert_eq!(press(&mut focus, two, KeyCode::Enter), Some(Next));
    assert_eq!(press(&mut focus, two, KeyCode::Tab), None);
    assert_eq!(press(&mut focus, two, KeyCode::Char(' ')), Some(Cancel));
    assert_eq!(press(&mut focus, two, KeyCode::Esc), Some(Background));
    assert_eq!(press(&mut focus, two, KeyCode::Char('n')), Some(Next));
    // The other operation has finished.
    focus = Next;
    assert_eq!(press(&mut focus, one, KeyCode::Char('n')), None);
    assert_eq!(press(&mut focus, one, KeyCode::Enter), Some(Background));
    // Unpacking can only be cancelled.
    assert_eq!(press(&mut focus, unpacking, KeyCode::Char('b')), None);
    assert_eq!(press(&mut focus, unpacking, KeyCode::Enter), None);
    assert_eq!(press(&mut focus, unpacking, KeyCode::Char(' ')), Some(Cancel));
    assert_eq!(press(&mut focus, unpacking, KeyCode::Esc), Some(Cancel));
}

#[test]
fn a_double_click_answers_only_one_question() {
    let mut t = Test::new();
    for name in ["one.txt", "two.rs"] {
        fs::write(t.path("right").join(name), "old").unwrap();
    }
    t.ctrl('a');
    t.press(KeyCode::Enter);
    t.press(KeyCode::F(5));
    t.press(KeyCode::Enter);
    let old = |t: &Test| {
        let names = ["one.txt", "two.rs"].iter();
        names.filter(|n| fs::read(t.path("right").join(n)).unwrap() == b"old").count()
    };
    t.click_text("Overwrite [O]");
    t.click_text("Overwrite [O]");
    assert_eq!((t.choice().title.as_str(), old(&t)), ("Already exists", 1));
    t.app.last_press.as_mut().unwrap().0 -= DOUBLE_CLICK;
    t.click_text("Overwrite [O]");
    t.finish_jobs();
    assert_eq!(old(&t), 0);
}

impl Test {
    /// With a configuration file, which is returned.
    fn with_config(text: &str) -> (Test, PathBuf) {
        let mut t = Test::new();
        let config = t.path("config.toml");
        fs::write(&config, text).unwrap();
        t.app.configure(Some(config.clone()));
        (t, config)
    }

    fn places(&self) -> &Places {
        match &self.app.dialog {
            Some(Dialog::Places(p)) => p,
            _ => panic!("no places dialog"),
        }
    }

    /// The name of the favorite that has the focus.
    fn focused(&self) -> &str {
        let p = self.places();
        p.favorites.get(p.focus).map_or("(a volume)", |f| &f.name)
    }

    fn focus(&mut self, row: usize) {
        while self.places().focus != row {
            self.press(KeyCode::Up);
        }
    }

    fn shift(&mut self, code: KeyCode) {
        self.app.key(KeyEvent::new(code, KeyModifiers::SHIFT));
    }
}

fn favorites(config: &Path) -> Vec<String> {
    config::load(config).unwrap().favorites.into_iter().map(|f| f.name).collect()
}

const ABC: &str =
    "favorites = [{ path = \"~/tfm-a\" }, { path = \"~/tfm-b\" }, { path = \"~/tfm-c\" }]\n";

#[test]
fn places_open_a_volume_in_the_chosen_panel() {
    let mut t = Test::new();
    let left = t.path("left");
    t.app.key(KeyEvent::new(KeyCode::F(2), KeyModifiers::ALT));
    // The menu starts on the volume the panel is on.
    let p = t.places();
    assert_eq!(p.panel, 1);
    let path = p.volumes[p.focus - p.favorites.len()].path.clone();
    assert!(t.path("right").starts_with(&path));
    t.press(KeyCode::Enter);
    assert_eq!((t.app.active, t.app.panel().path()), (1, path.as_path()));
    assert_eq!(t.app.panels[0].panel.path(), left);
    // By its letter.
    t.press(KeyCode::F(2));
    let letter = t.places().hotkey(t.places().favorites.len()).unwrap();
    assert!(letter.is_ascii_lowercase());
    let first = t.places().volumes[0].path.clone();
    t.press(KeyCode::Char(letter));
    assert_eq!(t.app.panel().path(), first);
}

#[test]
fn places_start_with_home() {
    let mut t = Test::new();
    t.press(KeyCode::F(2));
    let screen = t.screen(80, 24);
    let at = |text| screen.find(text).unwrap_or_else(|| panic!("no {text} in\n{screen}"));
    assert!(at("Places for the left panel") < at("Favorites"));
    assert!(at("Favorites") < at("Home") && at("Home") < at("Volumes"));
    t.press(KeyCode::Char('1'));
    assert_eq!(t.app.panel().path(), home().unwrap());
    t.press(KeyCode::F(2));
    assert_eq!(t.focused(), "Home");
}

#[test]
fn places_have_lines_between_their_parts() {
    let mut t = Test::new();
    t.press(KeyCode::F(2));
    let screen = t.screen(80, 24);
    let lines: Vec<_> = screen.lines().collect();
    let at = |text: &str| {
        lines.iter().position(|l| l.contains(text)).unwrap_or_else(|| panic!("{screen}"))
    };
    let rule = "─".repeat(20);
    assert!(lines[at("Favorites")].contains(&format!("├─ Favorites {rule}")), "{screen}");
    assert!(lines[at("Volumes")].contains(&format!("├─ Volumes {rule}")), "{screen}");
    assert!(lines[at("Volumes")].contains("─┤"), "{screen}");
    // The servers have a line without a title.
    let above = lines[at("SFTP servers") - 1];
    assert!(above.contains(&rule) && !above.contains(char::is_alphabetic), "{screen}");
}

#[test]
fn adds_a_favorite_once() {
    let (mut t, config) = Test::with_config("");
    for _ in 0..2 {
        t.press(KeyCode::F(2));
        t.press(KeyCode::Char('+'));
        assert_eq!(favorites(&config), ["Home", "left"]);
        assert_eq!(t.focused(), "left");
        t.press(KeyCode::Esc);
    }
    t.app.key(KeyEvent::new(KeyCode::F(2), KeyModifiers::ALT));
    t.click_text("+ Add this folder");
    assert_eq!(favorites(&config), ["Home", "left", "right"]);
    t.press(KeyCode::Char('2'));
    assert_eq!((t.app.active, t.app.panel().path()), (1, t.path("left").as_path()));
}

#[test]
fn paths_in_the_home_folder_start_with_a_tilde() {
    let home = home().unwrap();
    assert_eq!(shorten_home(&home).unwrap(), "~");
    let path = home.join("a").join("b");
    let short = shorten_home(&path).unwrap();
    assert!(short.starts_with('~') && expand_home(&short) == path);
    let outside = home.with_file_name("tfm-somebody-else");
    assert_eq!(Path::new(&shorten_home(&outside).unwrap()), outside);
}

#[test]
fn renames_favorites() {
    let (mut t, config) = Test::with_config(ABC);
    t.press(KeyCode::F(2));
    t.focus(1);
    t.press(KeyCode::F(6));
    t.text("Bee");
    t.press(KeyCode::Enter);
    assert_eq!(favorites(&config), ["tfm-a", "Bee", "tfm-c"]);
    assert_eq!(t.focused(), "Bee");
    t.ctrl('x');
    t.text("other");
    t.press(KeyCode::Esc);
    assert_eq!(t.focused(), "Bee");
    // Without a name it gets the default one.
    t.ctrl('x');
    t.press(KeyCode::Backspace);
    t.press(KeyCode::Enter);
    assert_eq!(favorites(&config), ["tfm-a", "tfm-b", "tfm-c"]);
    assert_eq!(t.focused(), "tfm-b");
}

#[test]
fn moves_and_removes_favorites() {
    let (mut t, config) = Test::with_config(ABC);
    t.press(KeyCode::F(2));
    t.focus(0);
    t.shift(KeyCode::Up);
    assert_eq!(favorites(&config), ["tfm-a", "tfm-b", "tfm-c"]);
    t.shift(KeyCode::Down);
    assert_eq!(favorites(&config), ["tfm-b", "tfm-a", "tfm-c"]);
    t.shift(KeyCode::Down);
    t.shift(KeyCode::Down);
    assert_eq!(favorites(&config), ["tfm-b", "tfm-c", "tfm-a"]);
    t.shift(KeyCode::Up);
    assert_eq!(favorites(&config), ["tfm-b", "tfm-a", "tfm-c"]);
    assert_eq!(t.focused(), "tfm-a");
    t.press(KeyCode::F(8));
    assert_eq!((favorites(&config), t.focused()), (vec!["tfm-b".into(), "tfm-c".into()], "tfm-c"));
    t.ctrl('d');
    assert_eq!(favorites(&config), ["tfm-b"]);
}

#[test]
fn removed_home_stays_removed() {
    let (mut t, config) = Test::with_config("");
    t.press(KeyCode::F(2));
    t.focus(0);
    t.press(KeyCode::F(8));
    assert!(favorites(&config).is_empty());
    t.press(KeyCode::Esc);
    t.press(KeyCode::F(2));
    let screen = t.screen(80, 24);
    assert!(screen.contains("Volumes") && !screen.contains("Favorites"), "{screen}");
}

#[test]
fn a_missing_favorite_is_explained_and_kept() {
    let (mut t, config) = Test::with_config(ABC);
    t.press(KeyCode::F(2));
    t.press(KeyCode::Char('2'));
    assert_eq!(t.choice().title, "Error");
    assert_eq!(t.app.panel().path(), t.path("left"));
    assert_eq!(favorites(&config).len(), 3);
}

#[test]
fn favorites_are_not_saved_over_a_broken_file() {
    let (mut t, config) = Test::with_config("favorites = 5\n");
    t.press(KeyCode::F(2));
    t.press(KeyCode::Char('+'));
    assert!(t.choice().lines[0].contains("Not saved"));
    assert_eq!(fs::read_to_string(&config).unwrap(), "favorites = 5\n");
    // Nor without a place for the file.
    t.app.configure(None);
    t.press(KeyCode::Esc);
    t.press(KeyCode::F(2));
    t.press(KeyCode::Char('+'));
    assert!(t.choice().lines[0].contains("Not saved"));
}

#[test]
fn a_mistake_made_while_running_is_shown_in_the_menu() {
    let (mut t, config) = Test::with_config(ABC);
    fs::write(&config, "favorites = [{ path = \"Work\" }]\n").unwrap();
    t.press(KeyCode::F(2));
    let screen = t.screen(80, 24);
    assert!(screen.contains("Settings not used") && screen.contains("\"Work\""), "{screen}");
    // Gone once it is corrected.
    fs::write(&config, ABC).unwrap();
    t.press(KeyCode::Esc);
    t.press(KeyCode::F(2));
    assert!(!t.screen(80, 24).contains("Settings not used"));
}

#[test]
fn favorite_shortcuts_ignore_capitals() {
    let (mut t, config) = Test::with_config(ABC);
    t.press(KeyCode::F(2));
    t.focus(0);
    t.ctrl('X');
    assert!(matches!(&t.app.dialog, Some(Dialog::Input(_))));
    t.press(KeyCode::Esc);
    t.ctrl('D');
    assert_eq!(favorites(&config), ["tfm-b", "tfm-c"]);
}

#[test]
fn many_favorites() {
    let (mut t, config) = Test::with_config("favorites = []\n");
    let folder = t.path("left/sub").to_str().unwrap().to_string();
    config::change_favorites(&config, |f| {
        f.extend((1..12).map(|i| Favorite::new(format!("~/tfm-{i}"))));
        f.push(Favorite { name: "日本語 twelfth".repeat(5), path: folder });
    })
    .unwrap();
    t.press(KeyCode::F(2));
    t.focus(11);
    assert_eq!((t.places().hotkey(8), t.places().hotkey(9)), (Some('9'), None));
    let screen = t.screen(80, 12);
    // Wide characters take two cells, and the second is shown as a space.
    assert!(screen.contains("日") && screen.contains("F8 Remove"), "{screen}");
    t.click_text("日");
    assert_eq!(t.app.panel().path(), t.path("left/sub"));
}

#[test]
fn volume_keys_do_not_change_favorites() {
    let (mut t, config) = Test::with_config(ABC);
    t.press(KeyCode::F(2));
    assert_eq!(t.focused(), "(a volume)");
    assert!(!t.screen(80, 24).contains("F8 Remove"));
    t.press(KeyCode::F(6));
    t.press(KeyCode::F(8));
    t.shift(KeyCode::Down);
    t.shift(KeyCode::Up);
    assert_eq!(t.focused(), "(a volume)");
    assert_eq!(fs::read_to_string(&config).unwrap(), ABC);
}

#[test]
fn a_long_menu_scrolls_to_its_focus() {
    let mut t = Test::new();
    let item = |i: u8| button(format!("item{i}"), char::from(b'a' + i), Reply::Close);
    t.app.dialog = Some(Dialog::Choice(Choice {
        title: "Menu".into(),
        lines: Vec::new(),
        buttons: (0..26).map(item).collect(),
        focus: 25,
        vertical: true,
        danger: false,
    }));
    let screen = t.screen(80, 12);
    assert!(screen.contains("item25") && !screen.contains("item0 "));
    t.click_text("item20");
    assert!(t.app.dialog.is_none());
}

#[test]
fn all_footer_keys_fit_in_80_columns() {
    let mut t = Test::new();
    let screen = t.screen(80, 20);
    assert!(screen.contains("F2Places") && screen.contains("F10Quit"));
    assert!(t.screen(100, 20).contains(" F10 Quit"));
}

impl Test {
    /// The screen once the preview is complete.
    fn preview(&mut self) -> String {
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < Duration::from_secs(20), "preview hangs");
            self.app.tick();
            let view = self.app.preview.as_ref().expect("no preview");
            if view.preview.as_ref().unwrap().is_done() {
                return self.screen(100, 12);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn preview_follows_the_cursor() {
    let mut t = Test::new();
    fs::write(t.path("left/sub/inside"), "12345").unwrap();
    fs::write(t.path("left/two.rs"), "fn two() {}\n").unwrap();
    t.on("sub");
    t.ctrl('q');
    let screen = t.preview();
    assert!(screen.contains("5 bytes") && screen.contains("Files     1"), "{screen}");
    t.on("two.rs");
    let screen = t.preview();
    assert!(screen.contains("fn two() {}") && screen.contains(" Rust "), "{screen}");
    // On ".." it is the panel's own folder.
    t.on("..");
    assert!(t.preview().contains("Folders   1"));
    // Copying still goes to the folder of the covered panel.
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert!(t.path("right/one.txt").exists());
    t.ctrl('q');
    assert!(t.app.preview.is_none());
}

#[test]
fn preview_scrolls_when_focused_and_updates() {
    let mut t = Test::new();
    let lines: String = (1..=50).map(|i| format!("line{i}\n")).collect();
    fs::write(t.path("left/one.txt"), &lines).unwrap();
    t.app.reload();
    t.on("one.txt");
    t.ctrl('q');
    assert!(t.preview().contains("line1 "));
    let top = |t: &Test| t.app.preview.as_ref().unwrap().top;
    t.press(KeyCode::Tab);
    assert_eq!(t.app.active, 0);
    t.press(KeyCode::Down);
    assert_eq!((top(&t), t.current().as_str()), (1, "one.txt"));
    t.press(KeyCode::End);
    let screen = t.preview();
    assert!(screen.contains("line50") && !screen.contains("line40 "), "{screen}");
    // A change keeps the place.
    let before = top(&t);
    fs::write(t.path("left/one.txt"), lines + "line51\n").unwrap();
    t.app.reload();
    t.preview();
    assert_eq!(top(&t), before);
    // The wheel scrolls what is under the pointer; the covered panel can't be clicked.
    t.mouse(MouseEventKind::ScrollUp, 80, 5);
    assert_eq!(top(&t), before - 1);
    t.mouse(MouseEventKind::ScrollUp, 5, 5);
    assert_eq!((top(&t), t.current().as_str()), (before - 1, "sub"));
    t.mouse(MouseEventKind::Down(MouseButton::Left), 80, 3);
    assert_eq!((t.app.active, t.app.preview.as_ref().unwrap().focused), (0, true));
}

#[test]
fn exit_quits() {
    let mut t = Test::new();
    t.text("exit");
    assert!(matches!(t.press(KeyCode::Enter), Some(Effect::Quit)));
}

impl Test {
    /// Ticks until the picture is ready to draw, and returns whether the screen was cleared.
    fn picture(&mut self) -> bool {
        self.screen(100, 12);
        self.preview();
        let mut cleared = self.app.update_images();
        while self.app.images.is_waiting() {
            std::thread::sleep(Duration::from_millis(5));
            cleared |= self.app.update_images();
        }
        cleared
    }

    fn picture_visible(&self) -> bool {
        self.app.images.visible(Rect::new(0, 0, 100, 100)).is_some()
    }
}

#[test]
fn pictures_come_and_go() {
    use ratatui_image::picker::ProtocolType;
    for protocol in [ProtocolType::Kitty, ProtocolType::Iterm2, ProtocolType::Sixel] {
        let mut t = Test::new();
        for (name, width) in [("a.png", 900), ("b.png", 30)] {
            image::DynamicImage::new_rgb8(width, 90).save(t.path("left").join(name)).unwrap();
        }
        t.app.reload();
        t.app.images.pretend(protocol);
        t.on("a.png");
        t.ctrl('q');
        assert!(!t.picture(), "nothing to clear yet");
        assert!(t.picture_visible());
        assert!(t.preview().contains("PNG, 900 × 90"));
        // A message in the status line doesn't change the picture.
        t.app.notice = Some("hello".into());
        assert!(!t.picture());
        // A dialog hides it, and it comes back.
        t.ctrl('p');
        assert!(t.app.update_images() && !t.picture_visible());
        t.press(KeyCode::Esc);
        assert!(!t.app.update_images() && t.picture_visible());
        // Another picture, then a text.
        t.on("b.png");
        assert!(t.picture() && t.picture_visible());
        t.on("one.txt");
        assert!(t.picture() && !t.picture_visible());
    }
}

#[test]
fn terminals_without_images_get_a_description() {
    let mut t = Test::new();
    image::DynamicImage::new_rgb8(20, 10).save(t.path("left/a.png")).unwrap();
    t.app.reload();
    t.on("a.png");
    t.ctrl('q');
    let screen = t.preview();
    assert!(screen.contains("PNG, 20 × 10") && screen.contains("can't show images"), "{screen}");
}

const SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='30' height='20'>\n\
    <path d='M0 0h9v9z'/>\n</svg>\n";

/// The cursor is on an SVG file, in a terminal that can show images.
fn svg() -> Test {
    let mut t = Test::new();
    fs::write(t.path("left/a.svg"), SVG).unwrap();
    t.app.reload();
    t.app.images.pretend(ratatui_image::picker::ProtocolType::Kitty);
    t.on("a.svg");
    t
}

#[test]
fn the_preview_draws_svg_files() {
    let mut t = svg();
    t.ctrl('q');
    t.picture();
    assert!(t.picture_visible());
    let screen = t.preview();
    assert!(screen.contains("SVG, 30 × 20 · rendered") && !screen.contains("<path"), "{screen}");
    // The source, and back with the mouse.
    t.ctrl(']');
    assert!(t.picture() && !t.picture_visible());
    let screen = t.preview();
    assert!(screen.contains("<path") && screen.contains("XML · source"), "{screen}");
    t.click_text("source");
    t.picture();
    assert!(t.picture_visible());
    // A damaged one shows its source.
    fs::write(t.path("left/a.svg"), "<svg damaged").unwrap();
    t.app.reload();
    let screen = t.preview();
    assert!(screen.contains("<svg damaged") && screen.contains("can't be drawn"), "{screen}");
    t.ctrl(']');
    assert!(t.app.notice.as_ref().unwrap().starts_with("Can't show it: "));
}

impl Test {
    /// Draws the viewer until its picture is ready.
    fn drawn_viewer(&mut self) -> String {
        let start = Instant::now();
        while !self.app.viewer.as_ref().unwrap().drawing.as_ref().unwrap().is_done() {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(2));
        }
        self.screen(100, 20);
        self.app.update_images();
        while self.app.images.is_waiting() {
            std::thread::sleep(Duration::from_millis(2));
            self.app.update_images();
        }
        self.screen(100, 20)
    }
}

#[test]
fn the_viewer_draws_svg_files() {
    let mut t = svg();
    t.press(KeyCode::F(3));
    let screen = t.drawn_viewer();
    assert!(t.picture_visible());
    assert!(screen.contains("rendered · 30 × 20") && screen.contains("F5 Source"), "{screen}");
    assert!(!screen.contains("<path") && !screen.contains("Search"), "{screen}");
    assert_eq!(t.app.refresh_interval(), Duration::from_millis(500), "nothing left to do");
    // Without a text, there is nothing to search or scroll.
    t.press(KeyCode::Down);
    t.press(KeyCode::Char('/'));
    assert!(t.app.dialog.is_none());
    assert!(t.screen(100, 20).contains("F5 goes there"));
    t.press(KeyCode::F(5));
    let screen = t.drawn_viewer();
    assert!(!t.picture_visible() && screen.contains("<path"), "{screen}");
    assert!(screen.contains("F5 Rendered") && screen.contains("Search"), "{screen}");
    // From the bytes to the picture.
    t.press(KeyCode::Char('h'));
    assert!(t.drawn_viewer().contains("hex"));
    t.press(KeyCode::Char('r'));
    t.drawn_viewer();
    assert!(t.picture_visible());
    t.press(KeyCode::Esc);
    assert!(t.app.viewer.is_none() && t.app.update_images() && !t.picture_visible());
}

#[test]
fn without_images_svg_files_show_their_source() {
    let mut t = Test::new();
    fs::write(t.path("left/a.svg"), SVG).unwrap();
    t.app.reload();
    t.on("a.svg");
    t.ctrl('q');
    let screen = t.preview();
    assert!(screen.contains("<path") && !screen.contains("rendered"), "{screen}");
    t.ctrl(']');
    assert_eq!(t.app.notice.as_deref(), Some("This terminal can't show images"));
    t.press(KeyCode::F(3));
    let screen = t.screen(100, 20);
    assert!(screen.contains("<path") && !screen.contains("F5"), "{screen}");
    t.press(KeyCode::F(5));
    assert!(t.screen(100, 20).contains("This terminal can't show images"));
}

#[test]
fn viewer_shows_syntax_and_search_matches() {
    use ratatui::style::Color;
    let mut t = Test::new();
    fs::write(t.path("left/two.rs"), "fn two() { return 22; }\n").unwrap();
    t.on("two.rs");
    t.press(KeyCode::F(3));
    while t.app.viewer.as_ref().unwrap().viewer.is_highlighting() {
        std::thread::sleep(Duration::from_millis(5));
    }
    let colours = |t: &mut Test| {
        let mut terminal = Terminal::new(TestBackend::new(60, 6)).unwrap();
        terminal.draw(|f| crate::draw::draw(f, &mut t.app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        // "fn", "return" and the space between "{" and "return".
        [0, 11, 10].map(|x| (buffer[(x, 1)].fg, buffer[(x, 1)].bg))
    };
    let [keyword, ret, space] = colours(&mut t);
    assert!(matches!(keyword.0, Color::Indexed(_)) && matches!(ret.0, Color::Indexed(_)));
    assert_eq!(space.0, Color::Reset);
    // A match is marked over the syntax colours.
    t.press(KeyCode::F(7));
    t.text("return");
    t.press(KeyCode::Enter);
    assert_eq!(colours(&mut t), [keyword, (Color::Black, Color::Yellow), space]);
}

#[test]
fn viewer_finds_next_and_previous() {
    let (shift, ctrl, alt) = (KeyModifiers::SHIFT, KeyModifiers::CONTROL, KeyModifiers::ALT);
    let mut t = Test::new();
    fs::write(t.path("left/two.rs"), "x1\nx2\nx3\n").unwrap();
    fs::write(t.path("left/a.md"), "x1\n\nx2\n\nx3\n").unwrap();
    t.app.reload();
    let keys = "Shift+F7/n Next  Alt+F7/N Previous";
    for (name, hex) in [("two.rs", false), ("two.rs", true), ("a.md", false)] {
        t.on(name);
        t.press(KeyCode::F(3));
        if hex {
            t.press(KeyCode::Char('h'));
        }
        assert!(!t.screen(100, 3).contains(keys));
        // Without a search yet, they ask what to find.
        t.app.key(KeyEvent::new(KeyCode::F(7), alt));
        t.text("x");
        t.press(KeyCode::Enter);
        let screen = t.screen(100, 3);
        assert!(screen.contains("Search") && screen.contains(keys), "{screen}");
        let place = |t: &Test| {
            let state = t.app.viewer.as_ref().unwrap();
            let notice = state.notice.clone().unwrap_or_default();
            (state.viewer.found.map(|f| f.0), state.page.top, notice)
        };
        let first = place(&t);
        let (n, back) = (KeyCode::Char('n'), KeyCode::Char('N'));
        let f7 = KeyCode::F(7);
        t.press(n);
        let second = place(&t);
        assert_ne!(first, second);
        t.app.key(KeyEvent::new(f7, shift));
        let third = place(&t);
        assert_ne!(second, third);
        for (key, expected) in [
            (KeyEvent::new(back, shift), &second),
            (KeyEvent::new(f7, alt), &first),
            (KeyEvent::new(f7, ctrl), &second),
            (KeyEvent::new(f7, ctrl | shift), &first),
        ] {
            t.app.key(key);
            assert_eq!(&place(&t), expected, "{name} {key:?}");
        }
        t.press(back);
        assert_eq!(place(&t), (third.0, third.1, "Continued from the end".into()));
        t.press(n);
        assert_eq!(place(&t), (first.0, first.1, "Continued from the top".into()));
        let screen = t.screen(100, 3);
        assert!(screen.contains("Continued from the top") && screen.contains(keys), "{screen}");
        t.click_text("n Next");
        assert_eq!(place(&t), second);
        t.screen(100, 3);
        t.click_text("N Previous");
        assert_eq!(place(&t), first);
        // With less room, only the letters.
        let screen = t.screen(70, 3);
        assert!(screen.contains(" n Next  N Previous") && !screen.contains("Alt"), "{screen}");
        assert!(!t.screen(50, 3).contains("Next"));
        // Nothing to go to.
        t.press(f7);
        t.text("yy");
        t.press(KeyCode::Enter);
        assert!(!t.screen(100, 3).contains(keys));
        t.press(KeyCode::Up);
        assert!(!t.screen(100, 3).contains(keys));
        t.press(KeyCode::Esc);
    }
}

#[test]
fn markdown_switches_between_source_and_rendered() {
    let mut t = Test::new();
    let filler = "word\n\n".repeat(30);
    let text = format!("# Top\n\n{filler}## The *middle*\n\n{filler}");
    fs::write(t.path("left/a.md"), &text).unwrap();
    t.app.reload();
    t.on("a.md");
    t.ctrl('q');
    let screen = t.preview();
    assert!(screen.contains("Top") && !screen.contains("# Top"), "{screen}");
    assert!(screen.contains("Markdown · rendered"), "{screen}");
    // Scrolled to the heading, switching stays there. Terminals send Ctrl+] in two ways.
    t.press(KeyCode::Tab);
    for _ in 0..62 {
        t.press(KeyCode::Down);
    }
    assert!(t.preview().contains("The middle"));
    t.ctrl(']');
    let screen = t.preview();
    assert!(screen.contains("## The *middle*") && screen.contains("· source"), "{screen}");
    t.ctrl('5');
    assert!(t.preview().contains("The middle"));
    t.click_text("rendered");
    assert!(!t.app.rendered);

    // The viewer shares the choice.
    t.press(KeyCode::F(3));
    assert!(t.screen(100, 20).contains("# Top"));
    t.press(KeyCode::F(5));
    let screen = t.screen(100, 20);
    assert!(!screen.contains("# Top") && screen.contains("F5 Source"), "{screen}");
    // Search looks through the text as shown.
    t.press(KeyCode::F(7));
    t.text("the middle");
    t.press(KeyCode::Enter);
    assert!(t.screen(100, 20).lines().nth(1).unwrap().contains("The middle"));
    t.press(KeyCode::Char('r'));
    assert!(t.screen(100, 20).lines().nth(1).unwrap().contains("## The *middle*"));
    // From the bytes to the rendered view, at the same place.
    t.press(KeyCode::Char('h'));
    t.press(KeyCode::Char('r'));
    let screen = t.screen(100, 20);
    assert!(screen.contains("The middle") && screen.contains("rendered"), "{screen}");
    t.press(KeyCode::Char('q'));

    // Other files have only their source.
    t.on("two.rs");
    t.press(KeyCode::F(3));
    t.press(KeyCode::Char('r'));
    assert!(t.app.rendered);
    assert!(t.screen(100, 20).contains("Only Markdown and SVG files"));
}

#[test]
fn huge_markdown_opens_as_source() {
    let mut t = Test::new();
    fs::write(t.path("left/a.md"), "# Title\n".repeat(600_000)).unwrap();
    t.app.reload();
    t.on("a.md");
    t.press(KeyCode::F(3));
    let screen = t.screen(100, 20);
    assert!(screen.contains("# Title") && screen.contains("over 4 MB"), "{screen}");
}

/// Rundll32 is a windowed program that ends at once when it isn't told what to do.
#[cfg(windows)]
#[test]
fn windowed_programs_are_not_waited_for() {
    let mut t = Test::new();
    let system = std::env::var("SystemRoot").unwrap();
    fs::copy(format!(r"{system}\System32\rundll32.exe"), t.path("left/app.exe")).unwrap();
    fs::copy(format!(r"{system}\System32\where.exe"), t.path("left/tool.exe")).unwrap();
    t.app.reload();
    for (name, windowed) in [("app.exe", true), ("tool.exe", false)] {
        t.on(name);
        assert_eq!(t.press(KeyCode::Enter).is_none(), windowed, "{name}");
        t.text(name);
        assert_eq!(t.press(KeyCode::Enter).is_none(), windowed, "{name} as a command");
        assert!(t.app.dialog.is_none());
    }
}

/// With a missing file, so that the test opens no window.
#[test]
fn properties_have_two_keys_and_tab_is_not_one() {
    let mut t = Test::new();
    t.on("one.txt");
    fs::remove_file(t.path("left/one.txt")).unwrap();
    for (code, mods) in
        [(KeyCode::Char('i'), KeyModifiers::CONTROL), (KeyCode::Enter, KeyModifiers::ALT)]
    {
        assert!(t.app.key(KeyEvent::new(code, mods)).is_none());
        assert!(t.app.dialog.is_some(), "no message for {code:?}");
        t.press(KeyCode::Esc);
        assert!(t.app.dialog.is_none());
        assert_eq!(t.app.active, 0);
    }
    t.press(KeyCode::Tab);
    assert!(t.app.dialog.is_none());
    assert_eq!(t.app.active, 1);
}

#[cfg(unix)]
#[test]
fn entries_have_colours() {
    use ratatui::style::Color;
    use std::os::unix::fs::PermissionsExt;
    let mut t = Test::new();
    for name in ["run", ".hid"] {
        fs::write(t.path("left").join(name), "").unwrap();
        fs::set_permissions(t.path("left").join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    t.app.reload();
    t.ctrl('h');
    let buffer = t.buffer(100, 20);
    let colour = |name: &str| {
        let row = |y| (2..49).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        let y = (1..19).find(|&y| row(y).starts_with(name)).unwrap();
        (buffer[(2, y)].fg, buffer[(2, y)].modifier.contains(ratatui::style::Modifier::BOLD))
    };
    assert_eq!(colour("sub"), (Color::Blue, true));
    assert_eq!(colour("run"), (Color::Green, false));
    assert_eq!(colour(".hid"), (Color::DarkGray, false));
    assert_eq!(colour("one.txt"), (Color::Reset, false));
}

fn theme_name(t: &Test) -> Option<&str> {
    t.app.theme.as_ref().map(|t| t.name.as_str())
}

#[test]
fn settings_show_a_theme_at_once_and_save_it() {
    let mut t = Test::new();
    let config = t.path("config/config.toml");
    t.app.configure(Some(config.clone()));
    let shift_f9 = KeyEvent::new(KeyCode::F(9), KeyModifiers::SHIFT);
    t.app.key(shift_f9);
    assert!(t.screen(100, 20).contains("Terminal"));
    t.press(KeyCode::Right);
    assert_eq!(theme_name(&t), Some("Ayu Dark"));
    assert!(t.screen(100, 20).contains("Ayu Dark"));
    t.press(KeyCode::Esc);
    assert!(t.app.dialog.is_none() && t.app.theme.is_none() && !config.exists());

    // Going back from the first theme leads to the last.
    t.app.key(shift_f9);
    t.press(KeyCode::Left);
    assert_eq!(theme_name(&t), Some("Tokyo Night"));
    // A shortcut pressed by mistake neither saves nor cancels.
    t.ctrl('c');
    assert!(t.app.dialog.is_some());
    t.press(KeyCode::Enter);
    assert!(t.app.dialog.is_none());
    let mut other = Test::new();
    other.app.configure(Some(config.clone()));
    assert_eq!(theme_name(&other), Some("Tokyo Night"));

    // Cancelling with the button goes back to the saved one.
    t.app.key(shift_f9);
    t.press(KeyCode::Left);
    t.press(KeyCode::BackTab);
    t.press(KeyCode::Enter);
    assert_eq!(theme_name(&t), Some("Tokyo Night"));
    // And back to the terminal's colours.
    t.app.key(shift_f9);
    t.press(KeyCode::Right);
    t.press(KeyCode::Enter);
    other.app.configure(Some(config));
    assert!(t.app.theme.is_none());
}

#[test]
fn the_check_for_updates_can_be_turned_off() {
    let mut t = Test::new();
    t.app.configure(Some(t.path("config.toml")));
    assert!(t.app.check_for_updates);
    let open = |t: &mut Test| t.app.key(KeyEvent::new(KeyCode::F(9), KeyModifiers::SHIFT));
    open(&mut t);
    assert!(t.screen(80, 24).contains("[x] Check for new versions"));
    t.press(KeyCode::Down);
    t.press(KeyCode::Char(' '));
    assert!(t.screen(80, 24).contains("[ ] Check for new versions"));
    t.press(KeyCode::Esc);
    assert!(t.app.check_for_updates, "cancelled");
    open(&mut t);
    t.click_text("Check for new versions");
    t.press(KeyCode::Enter);
    assert!(!t.app.check_for_updates);
    let saved = fs::read_to_string(t.path("config.toml")).unwrap();
    assert!(saved.contains("check_for_updates = false"), "{saved}");
}

#[test]
fn the_default_check_for_updates_is_not_written() {
    let mut t = Test::new();
    t.app.configure(Some(t.path("config.toml")));
    t.app.key(KeyEvent::new(KeyCode::F(9), KeyModifiers::SHIFT));
    t.press(KeyCode::Enter);
    let saved = fs::read_to_string(t.path("config.toml")).unwrap();
    assert!(!saved.contains("check_for_updates"), "{saved}");
}

#[test]
fn unusable_settings_are_explained_and_kept() {
    let mut t = Test::new();
    let config = t.path("config.toml");
    fs::write(&config, "theme = \"Gone\"\n").unwrap();
    t.app.configure(Some(config.clone()));
    assert!(t.app.theme.is_none() && t.app.notice.as_ref().unwrap().contains("Gone"));
    fs::write(&config, "theme = \n").unwrap();
    t.app.configure(Some(config.clone()));
    assert!(t.app.notice.as_ref().unwrap().contains("line 1"));
    t.app.key(KeyEvent::new(KeyCode::F(9), KeyModifiers::SHIFT));
    t.press(KeyCode::Right);
    t.press(KeyCode::Enter);
    assert!(t.choice().lines[0].contains("Not saved"));
    assert_eq!(fs::read_to_string(&config).unwrap(), "theme = \n");
}

#[test]
fn the_sort_menu_only_sorts() {
    let mut t = Test::new();
    t.ctrl('l');
    let labels: Vec<_> = t.choice().buttons.iter().map(|b| b.label.as_str()).collect();
    assert_eq!(labels, ["Name", "Extension", "Modified", "Size", "Unsorted"]);
    t.press(KeyCode::Char('t'));
    assert!(!matches!(t.app.dialog, Some(Dialog::Settings(_))));
}

#[test]
fn settings_with_the_mouse() {
    let mut t = Test::new();
    t.app.configure(Some(t.path("config.toml")));
    t.app.shift = true;
    t.click_text("Settings");
    t.click_text("›");
    // Quickly again, which isn't a double click on a button.
    t.click_text("›");
    assert_eq!(theme_name(&t), Some("Catppuccin Latte"));
    t.click_text("‹");
    t.click_text("Save");
    assert!(t.app.dialog.is_none() && t.path("config.toml").exists());

    // The second half of a double click doesn't press what appears under the mouse.
    t.app.shift = true;
    t.click_text("Settings");
    let at = t.app.last_press.unwrap().1;
    t.app.buttons = vec![(Rect::new(at.x, at.y, 1, 1), KeyCode::Char('s').into())];
    t.app.mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: at.x,
        row: at.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(matches!(t.app.dialog, Some(Dialog::Settings(_))));
}

#[test]
fn a_theme_colours_the_whole_screen() {
    use ratatui::style::{Color, Modifier};
    let mut t = Test::new();
    let plain = t.buffer(100, 20);
    let own = |c: Color| matches!(c, Color::Rgb(..) | Color::Indexed(16..));
    assert!(!plain.content.iter().any(|c| own(c.fg) || own(c.bg)));
    t.app.theme = tfm_core::theme::find("Norton Commander").cloned();
    for key in [None, Some(5), Some(1), Some(9)] {
        if let Some(n) = key {
            t.press(KeyCode::Esc);
            t.on("one.txt");
            t.press(KeyCode::F(n));
        }
        let all = t.buffer(100, 20);
        let rgb = |c: Color| matches!(c, Color::Rgb(..));
        assert!(all.content.iter().all(|c| rgb(c.fg) && rgb(c.bg)), "{key:?}");
        // The terminal's cursor may not be visible on the theme's background.
        let cursors = all.content.iter().filter(|c| c.modifier.contains(Modifier::REVERSED));
        assert_eq!(cursors.count(), 1, "{key:?}");
    }
}

#[test]
fn areas_have_their_own_colours() {
    use ratatui::style::Color;
    let mut t = Test::new();
    t.app.theme = tfm_core::theme::find("Norton Commander").cloned();
    t.app.notice = Some("Hello".into());
    let (blue, black) = (Color::Rgb(0, 0, 0xaa), Color::Rgb(0, 0, 0));
    let (grey, cyan) = (Color::Rgb(0xaa, 0xaa, 0xaa), Color::Rgb(0, 0xaa, 0xaa));
    let b = t.buffer(100, 20);
    // A panel, the message, the command line, a key's name and its label.
    let backs = [(5, 8), (2, 17), (60, 18), (1, 19), (5, 19)].map(|p| b[p].bg);
    assert_eq!(backs, [blue, black, black, black, cyan]);
    t.on("one.txt");
    t.press(KeyCode::F(5));
    let b = t.buffer(100, 20);
    assert_eq!((b[(50, 11)].bg, b[(5, 8)].bg), (grey, blue));
    t.press(KeyCode::Esc);
    t.press(KeyCode::F(3));
    let b = t.buffer(100, 20);
    assert_eq!((b[(50, 8)].bg, b[(5, 19)].bg), (blue, cyan));
}

#[test]
fn shift_changes_the_bottom_line() {
    let mut t = Test::new();
    t.on("one.txt");
    t.app.shift = true;
    for width in [80, 100, 120] {
        let screen = t.screen(width, 20);
        let keys: String = screen.lines().last().unwrap().split(' ').collect();
        for label in ["F5Link", "F6Rename", "F8Delete", "F9Settings", "F10"] {
            assert!(keys.contains(label), "{width}: {keys}");
        }
        assert!(
            !keys.contains("Trash") && !keys.contains("Recycle") && !keys.contains("Sort"),
            "{keys}"
        );
    }
    // Making a folder has nothing to do with Shift, so it stays, but can't be clicked.
    t.click_text("Folder");
    assert!(t.app.dialog.is_none());
    t.click_text("Settings");
    assert!(matches!(t.app.dialog, Some(Dialog::Settings(_))));
    t.press(KeyCode::Esc);
    t.click_text("Rename");
    assert!(matches!(&t.app.dialog, Some(Dialog::Input(d)) if d.title == "Rename"));
    // Without a dialog open, but in a remote session or without the focus, Shift isn't asked for.
    t.press(KeyCode::Esc);
    assert!(!t.app.watches_shift());
    assert!(t.app.update_shift() && !t.app.shift);
    t.app.watch_shift = true;
    assert!(t.app.watches_shift());
    t.app.focused = false;
    assert!(!t.app.watches_shift());
}

// --- Archives ---

impl Test {
    /// Adds left/a.zip with {in.txt, doc.md, sub/deep.txt}, and moves to it.
    fn with_zip(password: Option<&str>) -> Test {
        use std::io::Write;
        let mut t = Test::new();
        let mut w = zip::ZipWriter::new(fs::File::create(t.path("left/a.zip")).unwrap());
        for (name, body) in [("in.txt", "inside"), ("doc.md", "# Title"), ("sub/deep.txt", "deep")]
        {
            let mut options = zip::write::SimpleFileOptions::default();
            if let Some(password) = password {
                options = options.with_aes_encryption(zip::AesMode::Aes256, password);
            }
            w.start_file(name, options).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap();
        t.app.reload();
        t.on("a.zip");
        t
    }

    fn wait(&mut self) {
        let start = Instant::now();
        while self.app.opening.is_some() || !self.app.jobs.is_empty() {
            assert!(start.elapsed() < Duration::from_secs(20), "hangs");
            self.app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn here(&self) -> PathBuf {
        self.app.panel().path().to_path_buf()
    }
}

#[test]
fn enter_goes_into_a_zip_and_back() {
    let mut t = Test::with_zip(None);
    t.press(KeyCode::Enter);
    t.wait();
    assert_eq!(t.here(), t.path("left/a.zip"));
    t.on("sub");
    t.press(KeyCode::Enter);
    assert_eq!(t.here(), t.path("left/a.zip/sub"));
    t.app.panel_mut().move_to(0);
    t.press(KeyCode::Enter);
    assert_eq!(t.app.panel().current().unwrap().name, "sub");
    t.app.panel_mut().move_to(0);
    t.press(KeyCode::Enter);
    assert_eq!(t.here(), t.path("left"));
    assert_eq!(t.app.panel().current().unwrap().name, "a.zip");
    // Also from the command line, and out again.
    t.text("cd a.zip/sub");
    t.press(KeyCode::Enter);
    t.wait();
    assert_eq!(t.here(), t.path("left/a.zip/sub"));
    t.text("cd ../..");
    t.press(KeyCode::Enter);
    assert_eq!(t.here(), t.path("left"));
}

#[test]
fn copies_out_of_a_zip() {
    let mut t = Test::with_zip(None);
    t.press(KeyCode::Enter);
    t.wait();
    t.on("sub");
    t.press(KeyCode::F(5));
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(fs::read(t.path("right/sub/deep.txt")).unwrap(), b"deep");
}

#[test]
fn views_and_previews_inside_a_zip() {
    let mut t = Test::with_zip(None);
    t.press(KeyCode::Enter);
    t.wait();
    t.on("in.txt");
    t.press(KeyCode::F(3));
    t.wait();
    let screen = t.screen(120, 20);
    let shown = Path::new("a.zip").join("in.txt");
    assert!(screen.contains("inside") && screen.contains(shown.to_str().unwrap()), "{screen}");
    t.press(KeyCode::Esc);
    assert!(t.app.viewer.is_none());
    // The rendered view reads the file again.
    t.on("doc.md");
    t.press(KeyCode::F(3));
    t.wait();
    let screen = t.screen(120, 20);
    assert!(screen.contains("Title") && !screen.contains("# Title"), "{screen}");
    t.press(KeyCode::Esc);
    t.on("in.txt");
    t.ctrl('q');
    let start = Instant::now();
    while !t.screen(120, 20).contains("inside") {
        assert!(start.elapsed() < Duration::from_secs(20), "no preview");
        t.app.tick();
    }
}

#[test]
fn asks_for_the_password_before_entering() {
    let mut t = Test::with_zip(Some("right"));
    t.press(KeyCode::Enter);
    t.wait();
    assert_eq!(t.here(), t.path("left"));
    t.text("wrong");
    let screen = t.screen(100, 24);
    assert!(screen.contains("Password for \"a.zip\"") && screen.contains("•••••"), "{screen}");
    assert!(!screen.contains("wrong"));
    t.press(KeyCode::Enter);
    t.wait();
    assert!(t.screen(100, 24).contains("Wrong password"));
    assert_eq!(t.here(), t.path("left"));
    t.text("right");
    t.press(KeyCode::Enter);
    t.wait();
    assert_eq!(t.here(), t.path("left/a.zip"));
    t.on("in.txt");
    t.press(KeyCode::F(3));
    t.wait();
    assert!(t.screen(100, 24).contains("inside"));
    t.press(KeyCode::Esc);
    // It is remembered.
    t.text("cd ..");
    t.press(KeyCode::Enter);
    t.press(KeyCode::Enter);
    t.wait();
    assert_eq!(t.here(), t.path("left/a.zip"));
}

#[test]
fn giving_up_on_the_password_stays_outside() {
    let mut t = Test::with_zip(Some("right"));
    t.press(KeyCode::Enter);
    t.wait();
    t.press(KeyCode::Esc);
    assert!(t.app.dialog.is_none() && t.app.opening.is_none());
    assert_eq!(t.here(), t.path("left"));
}

#[test]
fn a_damaged_zip_is_reported() {
    let mut t = Test::with_zip(None);
    fs::write(t.path("left/a.zip"), "nothing").unwrap();
    t.press(KeyCode::Enter);
    t.wait();
    assert!(t.choice().lines[0].contains("damaged"));
    assert_eq!(t.here(), t.path("left"));
}

#[test]
fn f4_and_commands_are_refused_in_a_zip() {
    let mut t = Test::with_zip(None);
    let before = fs::read(t.path("left/a.zip")).unwrap();
    t.press(KeyCode::Enter);
    t.wait();
    t.on("in.txt");
    for key in [KeyCode::F(4).into(), KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)] {
        assert!(t.app.key(key).is_none());
        assert!(t.app.dialog.is_none() && t.app.notice.is_some(), "{key:?}");
    }
    // A command would run in another folder than the one shown.
    t.text("rm -rf *");
    assert!(t.press(KeyCode::Enter).is_none());
    assert_eq!(t.app.command.text(), "rm -rf *");
    assert_eq!(fs::read(t.path("left/a.zip")).unwrap(), before);
}

impl Test {
    /// Is in left/a.zip, with the file "new" in the right panel.
    fn in_zip(password: Option<&str>) -> Test {
        let mut t = Test::with_zip(password);
        fs::write(t.path("right/new"), "new").unwrap();
        t.press(KeyCode::Enter);
        t.wait();
        if let Some(password) = password {
            t.text(password);
            t.press(KeyCode::Enter);
            t.wait();
        }
        t.app.reload();
        assert_eq!(t.here(), t.path("left/a.zip"));
        t
    }

    /// The names that a panel shows, sorted.
    fn shown(&self, panel: usize) -> Vec<String> {
        let entries = self.app.panels[panel].panel.entries();
        let mut names: Vec<_> =
            entries.filter(|e| e.kind != Kind::Parent).map(|e| e.display_name()).collect();
        names.sort();
        names
    }

    fn shift_f(&mut self, n: u8) {
        self.app.key(KeyEvent::new(KeyCode::F(n), KeyModifiers::SHIFT));
    }
}

#[test]
fn f5_into_a_zip() {
    // Also into a protected one, whose password is known after entering it.
    for password in [None, Some("right")] {
        let mut t = Test::in_zip(password);
        t.press(KeyCode::Tab);
        t.on("new");
        t.press(KeyCode::F(5));
        t.press(KeyCode::Enter);
        t.finish_jobs();
        assert!(t.app.dialog.is_none());
        assert_eq!(t.shown(0), ["doc.md", "in.txt", "new", "sub"]);
        assert!(t.path("right/new").exists());
    }
}

#[test]
fn copies_to_a_new_name_or_a_folder_in_a_zip() {
    let mut t = Test::in_zip(None);
    t.on("in.txt");
    for typed in ["other", "sub", "deep/er/"] {
        t.press(KeyCode::F(5));
        t.ctrl('y');
        t.text(typed);
        t.press(KeyCode::Enter);
        t.finish_jobs();
        assert!(t.app.dialog.is_none(), "{typed}");
    }
    assert_eq!(t.shown(0), ["deep", "doc.md", "in.txt", "other", "sub"]);
    assert_eq!(t.zip_names("left/a.zip/sub"), ["deep.txt", "in.txt"]);
    assert_eq!(t.zip_names("left/a.zip/deep/er"), ["in.txt"]);
}

#[test]
fn f6_out_of_a_zip() {
    let mut t = Test::in_zip(None);
    t.on("sub");
    t.press(KeyCode::F(6));
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(fs::read(t.path("right/sub/deep.txt")).unwrap(), b"deep");
    assert_eq!(t.shown(0), ["doc.md", "in.txt"]);
    assert_eq!(t.shown(1), ["new", "sub"]);
}

#[test]
fn renames_in_a_zip() {
    let mut t = Test::in_zip(None);
    t.on("sub");
    t.shift_f(6);
    t.ctrl('y');
    t.text("renamed");
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(t.shown(0), ["doc.md", "in.txt", "renamed"]);
    assert_eq!(t.zip_names("left/a.zip/renamed"), ["deep.txt"]);
}

#[test]
fn a_free_name_is_suggested_in_a_zip() {
    let mut t = Test::in_zip(None);
    fs::write(t.path("right/in.txt"), "other").unwrap();
    t.app.reload();
    t.press(KeyCode::Tab);
    for expected in ["in (2).txt", "in (3).txt"] {
        t.on("in.txt");
        t.press(KeyCode::F(5));
        t.press(KeyCode::Enter);
        t.press(KeyCode::Char('r'));
        t.press(KeyCode::Enter);
        t.finish_jobs();
        assert!(t.shown(0).iter().any(|n| n == expected), "{expected}: {:?}", t.shown(0));
    }
}

#[test]
fn f7_in_a_zip_moves_to_the_folder() {
    let mut t = Test::in_zip(None);
    t.press(KeyCode::F(7));
    t.text("made/deeper");
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(t.app.panel().current().unwrap().name, "made");
    assert_eq!(t.zip_names("left/a.zip/made"), ["deeper"]);
    t.press(KeyCode::F(7));
    t.text("sub");
    t.press(KeyCode::Enter);
    assert!(t.screen(100, 30).contains("This name already exists"));
}

#[test]
fn f8_in_a_zip_deletes_permanently() {
    for shift in [false, true] {
        let mut t = Test::in_zip(None);
        t.on("in.txt");
        if shift {
            t.shift_f(8)
        } else {
            drop(t.press(KeyCode::F(8)))
        }
        let screen = t.screen(100, 30);
        assert!(
            screen.contains("Permanently delete") && screen.contains(&format!("has no {TRASH}")),
            "{screen}"
        );
        // Enter alone deletes nothing.
        assert_eq!(t.choice().focus, 1);
        t.press(KeyCode::Char('d'));
        t.finish_jobs();
        assert_eq!(t.shown(0), ["doc.md", "sub"]);
    }
}

#[test]
fn both_panels_show_the_change() {
    let mut t = Test::in_zip(None);
    let zip = t.path("left/a.zip");
    t.press(KeyCode::Tab);
    t.app.open_dir(&zip);
    t.wait();
    t.on("in.txt");
    t.press(KeyCode::F(8));
    t.press(KeyCode::Char('d'));
    t.finish_jobs();
    assert_eq!((t.shown(0), t.shown(1)), (t.shown(1), vec!["doc.md".into(), "sub".into()]));
}

#[test]
fn a_new_zip_cant_be_created_in_a_zip() {
    let mut t = Test::in_zip(None);
    t.press(KeyCode::Tab);
    t.on("new");
    t.press(KeyCode::F(5));
    t.ctrl('t');
    t.press(KeyCode::Enter);
    assert!(t.screen(100, 30).contains("tfm can't create a ZIP file inside another one."));
    assert!(t.app.jobs.is_empty());
}

#[test]
fn asks_for_the_password_when_adding() {
    let mut t = Test::with_zip(Some("right"));
    fs::write(t.path("right/new"), "new").unwrap();
    t.app.reload();
    let start = |t: &mut Test| {
        t.on("new");
        t.press(KeyCode::F(5));
        t.text("../left/a.zip/");
        t.press(KeyCode::Enter);
    };
    t.press(KeyCode::Tab);
    start(&mut t);
    let screen = t.screen(100, 30);
    assert!(screen.contains("Password for \"a.zip\""), "{screen}");
    // Nothing typed asks again, and so does a wrong one.
    t.press(KeyCode::Enter);
    t.text("wrong");
    let screen = t.screen(100, 30);
    assert!(screen.contains("•••••") && !screen.contains("wrong"), "{screen}");
    t.press(KeyCode::Enter);
    t.until("Wrong password");
    // Esc cancels the operation.
    t.press(KeyCode::Esc);
    t.finish_jobs();
    assert_eq!(t.zip_names("left/a.zip"), ["doc.md", "in.txt", "sub"]);

    start(&mut t);
    t.text("right");
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(t.zip_names("left/a.zip"), ["doc.md", "in.txt", "new", "sub"]);
}

impl Test {
    fn until(&mut self, text: &str) {
        let start = Instant::now();
        while !self.screen(100, 30).contains(text) {
            assert!(start.elapsed() < Duration::from_secs(20), "no {text:?}");
            self.app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn adds_to_an_existing_zip() {
    let mut t = Test::with_zip(None);
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.ctrl('y');
    t.text("a.zip");
    t.ctrl('t');
    t.press(KeyCode::Enter);
    let labels: Vec<_> = t.choice().buttons.iter().map(|b| b.label.as_str()).collect();
    assert_eq!(labels, ["Overwrite", "Add to it", "Rename", "Cancel"]);
    t.press(KeyCode::Char('a'));
    t.finish_jobs();
    assert_eq!(t.zip_names("left/a.zip"), ["doc.md", "in.txt", "one.txt", "sub"]);
}

#[test]
fn a_zip_file_itself_can_still_be_copied_and_renamed() {
    let mut t = Test::with_zip(None);
    t.press(KeyCode::F(5));
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert!(t.path("right/a.zip").is_file());
    t.on("a.zip");
    t.ctrl('r');
    t.text("b.zip");
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert!(t.path("left/b.zip").is_file() && !t.path("left/a.zip").exists());
}

// --- Creating ZIP files ---

impl Test {
    fn transfer(&self) -> &TransferDialog {
        match &self.app.dialog {
            Some(Dialog::Transfer(d)) => d,
            _ => panic!("no transfer dialog"),
        }
    }

    fn zip_names(&self, zip: &str) -> Vec<String> {
        let list = self.app.files.list(&self.path(zip)).unwrap();
        let mut names: Vec<_> = list.entries.iter().map(|e| e.display_name()).collect();
        names.sort();
        names
    }

    /// Enters a password twice, starting from any field.
    fn passwords(&mut self, first: &str, second: &str) {
        while self.transfer().focus != TransferFocus::Password {
            self.press(KeyCode::Tab);
        }
        self.text(first);
        self.press(KeyCode::Tab);
        self.text(second);
    }
}

#[test]
fn f5_creates_archive_zip() {
    let mut t = Test::new();
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.press(KeyCode::Tab);
    t.press(KeyCode::Char(' '));
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(t.zip_names("right/Archive.zip"), ["one.txt"]);
    assert!(t.path("left/one.txt").exists());
    assert!(t.app.panels[1].panel.entries().any(|e| e.name == "Archive.zip"));
}

#[test]
fn f6_packs_and_deletes() {
    let mut t = Test::new();
    fs::write(t.path("left/sub/deep"), "deep").unwrap();
    t.on("sub");
    t.press(KeyCode::F(6));
    t.ctrl('t');
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(t.zip_names("right/Archive.zip/sub"), ["deep"]);
    assert!(!t.path("left/sub").exists());
}

#[test]
fn a_name_ending_in_zip_is_used() {
    let mut t = Test::new();
    fs::create_dir(t.path("right/folder.zip")).unwrap();
    for (typed, created) in [
        ("../right/new.ZIP", "right/new.ZIP"),
        ("../right/folder.zip", "right/folder.zip/Archive.zip"),
        ("../right/other", "right/other/Archive.zip"),
        ("../right/slash.zip/", "right/slash.zip/Archive.zip"),
    ] {
        t.on("one.txt");
        t.press(KeyCode::F(5));
        t.text(typed);
        t.ctrl('t');
        t.press(KeyCode::Enter);
        t.finish_jobs();
        assert_eq!(t.zip_names(created), ["one.txt"], "{typed}");
    }
}

#[test]
fn encryption_starts_as_aes_and_can_be_legacy() {
    for (legacy, label) in [(false, "< AES-256 >"), (true, "< Legacy >")] {
        let mut t = Test::new();
        t.on("one.txt");
        t.press(KeyCode::F(5));
        t.ctrl('t');
        assert!(!t.screen(100, 30).contains("Encryption"));
        t.passwords("secret", "secret");
        if legacy {
            t.press(KeyCode::Tab);
            t.press(KeyCode::Right);
        }
        let screen = t.screen(100, 30);
        assert!(screen.contains(label) && !screen.contains("secret"), "{screen}");
        assert!(screen.contains("stay visible without the password."), "{screen}");
        t.press(KeyCode::Enter);
        t.finish_jobs();
        let zip = fs::File::open(t.path("right/Archive.zip")).unwrap();
        let mut zip = zip::ZipArchive::new(zip).unwrap();
        let aes = zip.get_aes_verification_key_and_salt(0).unwrap().is_some();
        assert_eq!(aes, !legacy);
        assert!(zip.by_index(0).is_err(), "it needs a password");
        assert_eq!(zip.by_index_decrypt(0, b"secret").unwrap().size(), 3);
    }
}

#[test]
fn different_passwords_dont_start() {
    let mut t = Test::new();
    t.on("one.txt");
    t.press(KeyCode::F(6));
    t.ctrl('t');
    t.passwords("secret", "sectre");
    t.press(KeyCode::Enter);
    assert!(t.app.jobs.is_empty() && t.path("left/one.txt").exists());
    assert_eq!((t.transfer().password.text(), t.transfer().repeat.text()), ("secret", "sectre"));
    assert!(t.screen(100, 30).contains("The passwords are different"));
    // Also when only the second field has something.
    let mut t = Test::new();
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.ctrl('t');
    t.passwords("", "secret");
    t.press(KeyCode::Enter);
    assert!(t.app.jobs.is_empty());
    t.press(KeyCode::Esc);
    assert!(t.app.dialog.is_none());
}

#[test]
fn a_refused_destination_keeps_what_was_typed() {
    let mut t = Test::with_zip(None);
    t.press(KeyCode::Enter);
    t.wait();
    t.press(KeyCode::Tab);
    fs::write(t.path("right/new"), "new").unwrap();
    t.app.reload();
    t.on("new");
    t.press(KeyCode::F(6));
    t.ctrl('t');
    t.passwords("secret", "secret");
    t.press(KeyCode::Enter);
    assert!(t.transfer().problem.is_some() && t.app.jobs.is_empty());
    assert_eq!(t.transfer().password.text(), "secret");
    // An empty one as well, and then it can be corrected.
    while t.transfer().focus != TransferFocus::Target {
        t.press(KeyCode::Tab);
    }
    t.ctrl('y');
    t.press(KeyCode::Enter);
    assert!(t.transfer().problem.is_some());
    t.text("../left/");
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert!(t.path("left/Archive.zip").is_file() && !t.path("right/new").exists());
}

#[test]
fn a_zip_inside_its_source_can_only_be_confirmed() {
    let mut t = Test::new();
    t.on("sub");
    t.press(KeyCode::F(6));
    t.text("sub/x.zip");
    t.ctrl('t');
    t.press(KeyCode::Enter);
    let labels: Vec<_> = t.choice().buttons.iter().map(|b| b.label.as_str()).collect();
    assert_eq!(labels, ["OK"]);
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert!(t.path("left/sub").exists() && !t.path("left/sub/x.zip").exists());
}

#[test]
fn the_box_is_off_and_plain_copying_is_unchanged() {
    let mut t = Test::new();
    t.on("one.txt");
    t.press(KeyCode::F(5));
    assert!(!t.transfer().zip);
    let screen = t.screen(100, 30);
    assert!(screen.contains("[ ] Create a ZIP file") && !screen.contains("Password"), "{screen}");
    // Tab goes around the two fields and the buttons. A space is a character in a name.
    for _ in 0..4 {
        t.press(KeyCode::Tab);
    }
    t.text("a b");
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(fs::read(t.path("left/a b")).unwrap(), b"one");
}

#[test]
fn the_password_dialog_adapts_to_the_screen() {
    let mut t = Test::new();
    t.app.dialog = Some(Dialog::Secret(crate::dialog::SecretDialog {
        title: "Password".into(),
        lines: vec!["Password for web:".into()],
        input: TextInput::prefilled("secret"),
        save: Some(false),
        focus: InputFocus::Field,
    }));
    let mut rows = |height| {
        let screen = t.screen(100, height);
        assert!(!screen.contains("secret"), "{screen}");
        let row = |text: &str| screen.lines().position(|l| l.contains(text)).expect(text);
        ["Password for web:", "••••••", "[ ] Save in", "OK [Enter]"].map(row)
    };
    let (roomy, tight) = (rows(24), rows(8));
    assert_eq!(roomy.map(|r| r - roomy[0]), [0, 1, 3, 5]);
    assert_eq!(tight.map(|r| r - tight[0]), [0, 1, 2, 4]);
}

#[test]
fn only_the_suggested_text_looks_selected() {
    use ratatui::style::Color;
    let mut t = Test::new();
    t.on("one.txt");
    t.press(KeyCode::F(5));
    let Some(Dialog::Transfer(d)) = &mut t.app.dialog else { panic!("no dialog") };
    d.target = TextInput::prefilled("/some/folder/");
    let backgrounds = |t: &mut Test| {
        let screen = t.screen(100, 24);
        let (y, line) =
            screen.lines().enumerate().find(|(_, l)| l.contains("/some/folder/")).unwrap();
        let x = line.split("/some/folder/").next().unwrap().chars().count() - 1;
        let buffer = t.buffer(100, 24);
        // Before the text, its first and last character, and after it.
        [x - 1, x, x + 12, x + 13].map(|x| buffer[(x as u16, y as u16)].bg)
    };
    let (field, selected) = (Color::Indexed(8), Color::Cyan);
    assert_eq!(backgrounds(&mut t), [field, selected, selected, field]);
    t.press(KeyCode::End);
    assert_eq!(backgrounds(&mut t), [field; 4]);
}

#[test]
fn the_copy_dialog_has_space_if_there_is_room() {
    let mut t = Test::new();
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.ctrl('t');
    t.passwords("secret", "other");
    t.press(KeyCode::Enter);
    // Lines of the dialog, without the borders beside it.
    let texts =
        ["Copy \"one.txt\"", "Create a ZIP", "Password", "Repeat", "Encryption", "different", "OK"];
    let mut rows = |height| {
        let screen = t.screen(100, height);
        let row = |text: &str| screen.lines().position(|l| l.contains(text)).expect(text);
        texts.map(row)
    };
    let (roomy, tight) = (rows(24), rows(13));
    assert!(roomy.windows(2).all(|w| w[1] - w[0] > 1), "{roomy:?}");
    assert_eq!(tight[6] - tight[0], 9, "{tight:?}");
}

#[test]
fn an_existing_zip_can_be_renamed() {
    let mut t = Test::new();
    fs::write(t.path("right/Archive.zip"), "old").unwrap();
    for (typed, created) in [(None, "right/Archive (2).zip"), (Some("other"), "right/other.zip")] {
        t.on("one.txt");
        t.press(KeyCode::F(5));
        t.ctrl('t');
        t.press(KeyCode::Enter);
        let labels: Vec<_> = t.choice().buttons.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(labels, ["Overwrite", "Rename", "Cancel"]);
        t.press(KeyCode::Char('r'));
        if let Some(name) = typed {
            t.text(name);
        }
        t.press(KeyCode::Enter);
        t.finish_jobs();
        assert_eq!(t.zip_names(created), ["one.txt"]);
    }
    assert_eq!(fs::read(t.path("right/Archive.zip")).unwrap(), b"old");
}

#[test]
fn paste_goes_to_the_focused_field() {
    let mut t = Test::new();
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.app.paste("x");
    assert_eq!(t.transfer().target.text(), "x");
    t.ctrl('t');
    t.passwords("", "");
    t.app.paste("y\n");
    assert_eq!((t.transfer().target.text(), t.transfer().repeat.text()), ("x", "y"));
}

#[test]
fn the_box_and_the_encryption_can_be_clicked() {
    let mut t = Test::new();
    t.on("one.txt");
    t.press(KeyCode::F(5));
    let click = |t: &mut Test, letter: char| {
        t.screen(100, 30);
        let key = KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL);
        let area = t.app.buttons.iter().find(|(_, k)| *k == key).unwrap().0;
        t.app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        });
    };
    click(&mut t, 't');
    assert!(t.transfer().zip);
    t.passwords("x", "x");
    click(&mut t, 'e');
    assert_eq!(t.transfer().encryption, Encryption::Legacy);
}

#[test]
fn everything_fits_on_small_screens() {
    let mut t = Test::new();
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.ctrl('t');
    t.passwords("secret", "other");
    t.press(KeyCode::Enter);
    for (w, h) in [(80, 24), (40, 12)] {
        let screen = t.screen(w, h);
        for text in ["[x] Create", "Password", "Repeat", "AES-256", "different", "OK [Enter]"] {
            assert!(screen.contains(text), "{text}\n{screen}");
        }
        assert!(!screen.contains("secret"));
    }
}

#[test]
fn two_dots_after_a_zip_lead_to_its_folder() {
    let mut t = Test::in_zip(None);
    t.press(KeyCode::Tab);
    t.on("new");
    t.press(KeyCode::F(6));
    t.press(KeyCode::End);
    t.text("../");
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(fs::read(t.path("left/new")).unwrap(), b"new");
    assert_eq!(t.shown(0), ["doc.md", "in.txt", "sub"]);
    // Making a folder as well.
    t.press(KeyCode::F(7));
    t.text("../left/a.zip/../made");
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert!(t.path("left/made").is_dir());
}

#[test]
fn the_palette_finds_and_runs_a_command() {
    let mut t = Test::new();
    assert!(t.screen(80, 20).contains("F1Palette"));
    t.press(KeyCode::F(1));
    let screen = t.screen(100, 50);
    let row = |name: &str| -> Vec<String> {
        let line = screen.lines().find(|l| l.contains(name)).expect(name);
        let line = &line[line.find(name).unwrap() + name.len()..];
        line.split('│').next().unwrap().split_whitespace().map(String::from).collect()
    };
    assert_eq!(row(" Copy "), ["F5", "Ctrl-C"]);
    assert_eq!(row("Move/Rename"), ["F6", "Ctrl-X"]);
    assert_eq!(row("Toggle hidden files"), ["Ctrl-H"]);
    let hidden = t.app.panel().show_hidden();
    t.text("HID");
    assert!(!t.screen(100, 50).contains("Move/Rename"));
    t.press(KeyCode::Enter);
    assert!(t.app.dialog.is_none() && t.app.command.is_empty());
    assert_ne!(t.app.panel().show_hidden(), hidden);

    // Opened again, it starts empty. Commands can open other dialogs and return effects.
    t.ctrl('p');
    t.app.paste("make");
    t.press(KeyCode::Enter);
    assert!(matches!(&t.app.dialog, Some(Dialog::Input(d)) if d.title == "Make folder"));
    t.press(KeyCode::Esc);
    t.ctrl('p');
    t.text("quit");
    assert!(matches!(t.press(KeyCode::Enter), Some(Effect::Quit)));
}

#[test]
fn the_palette_without_a_match_or_with_little_room() {
    let mut t = Test::new();
    t.press(KeyCode::F(1));
    t.text("nonsense");
    assert!(t.screen(80, 24).contains("No command has this name"));
    assert!(t.press(KeyCode::Enter).is_none());
    assert!(matches!(t.app.dialog, Some(Dialog::Palette(_))));
    t.ctrl('y');
    // The list scrolls to the focus.
    assert!(!t.screen(80, 24).contains("Clear command line"));
    for _ in 0..100 {
        t.press(KeyCode::Down);
    }
    assert!(t.screen(80, 24).contains("Clear command line"));
    for (width, height) in [(80, 24), (30, 8), (10, 3), (1, 1)] {
        t.screen(width, height);
    }
    t.press(KeyCode::Esc);
    assert!(t.app.dialog.is_none());
}

#[test]
fn the_palette_with_the_mouse() {
    let mut t = Test::new();
    t.on("one.txt");
    t.click_text("Palette");
    // The second half of a double click doesn't run what appears under the mouse.
    let at = t.app.last_press.unwrap().1;
    t.app.buttons = vec![(Rect::new(at.x, at.y, 1, 1), Palette::click_key(0).into())];
    t.mouse(MouseEventKind::Down(MouseButton::Left), at.x, at.y);
    assert!(matches!(t.app.dialog, Some(Dialog::Palette(_))));
    t.mouse(MouseEventKind::ScrollDown, 50, 10);
    assert!(matches!(&t.app.dialog, Some(Dialog::Palette(p)) if p.focus() == 1));
    t.click_text("Copy");
    assert!(matches!(t.app.dialog, Some(Dialog::Transfer(_))));
}

#[test]
fn quick_find_shows_its_keys() {
    let mut t = Test::new();
    let keys = "Ctrl+S next · Ctrl+P previous";
    assert!(!t.screen(80, 24).contains(keys));
    t.ctrl('s');
    t.text("t");
    assert!(t.screen(80, 24).contains(&format!("Find: t▏  {keys}")));
}

#[test]
fn quick_find_keeps_ctrl_p() {
    let mut t = Test::new();
    t.ctrl('s');
    t.text("o");
    t.ctrl('p');
    assert!(t.app.dialog.is_none() && t.app.quick_find.is_some());
}

#[test]
fn ctrl_enter_inserts_the_name_and_with_shift_the_path() {
    let ctrl = KeyModifiers::CONTROL;
    let mut t = Test::new();
    fs::write(t.path("left/two words.txt"), "").unwrap();
    t.app.reload();
    let path = t.app.panel().path().join("two words.txt");
    let quote = |t: &Test, text: &str| t.app.platform.quote(text);
    let keys = [
        (enter_with(ctrl), "two words.txt".to_string()),
        (enter_with(ctrl | KeyModifiers::SHIFT), path.display().to_string()),
    ];
    for (key, text) in keys {
        t.on("two words.txt");
        t.text("cat  -n");
        for _ in 0..3 {
            t.press(KeyCode::Left);
        }
        // At the cursor, in quotes, and without running anything.
        assert!(t.app.key(key).is_none());
        let quoted = quote(&t, &text);
        assert_ne!(quoted, text);
        assert_eq!(t.app.command.text(), format!("cat {quoted}  -n"));
        t.press(KeyCode::Esc);
    }
    // With an empty command line, it doesn't open the file either.
    t.on("one.txt");
    assert!(t.app.key(enter_with(ctrl)).is_none());
    assert_eq!(t.app.command.text(), "one.txt ");
    // Enter alone still runs the line.
    assert!(matches!(t.press(KeyCode::Enter), Some(Effect::Run { .. })));
}

fn enter_with(modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(KeyCode::Enter, modifiers)
}

/// It would be a hidden part of a file "ab".
#[cfg(windows)]
#[test]
fn a_zip_file_needs_a_name_that_windows_can_store() {
    let mut t = Test::new();
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.ctrl('t');
    t.text("ab:c.zip");
    t.press(KeyCode::Enter);
    assert!(t.transfer().problem.as_ref().unwrap().contains("Windows can't store"));
    assert!(t.app.jobs.is_empty() && !t.path("right/ab").exists());
}

// --- Links ---

impl Test {
    fn link(&self) -> &LinkDialog {
        match &self.app.dialog {
            Some(Dialog::Link(d)) => d,
            _ => panic!("no link dialog"),
        }
    }
}

#[test]
fn shift_f5_asks_where_to_create_a_link() {
    let mut t = Test::new();
    t.on("one.txt");
    t.shift_f(5);
    assert_eq!(Path::new(t.link().place.text()), t.path("right/one.txt"));
    for height in [24, 7] {
        let screen = t.screen(100, height);
        for text in
            ["Create link", "Link to \"one.txt\" as:", "Path: < Full >  Ctrl+T", "OK [Enter]"]
        {
            assert!(screen.contains(text), "no {text} in\n{screen}");
        }
    }
    t.ctrl('t');
    assert!(t.screen(100, 24).contains("< Relative >"));
    t.click_text("< Relative >");
    assert!(!t.link().relative);
    t.press(KeyCode::Tab);
    t.press(KeyCode::Right);
    assert!(t.link().relative);
    // Pasting goes to the field only while it has the focus.
    t.app.paste("x");
    assert!(t.link().place.text().ends_with("one.txt"));
    t.press(KeyCode::Esc);
    assert!(t.app.dialog.is_none());
    // There is nothing to link to at "..".
    t.press(KeyCode::Home);
    t.shift_f(5);
    assert!(t.app.dialog.is_none());
}

#[test]
fn a_link_needs_a_free_name() {
    let mut t = Test::new();
    fs::create_dir(t.path("right/sub")).unwrap();
    t.on("sub");
    t.shift_f(5);
    // Not a link inside the folder that has the name already.
    t.press(KeyCode::Enter);
    assert_eq!(t.link().problem.as_deref(), Some(NAME_EXISTS));
    assert!(t.screen(100, 24).contains(NAME_EXISTS));
    assert_eq!(fs::read_dir(t.path("right/sub")).unwrap().count(), 0);
    t.press(KeyCode::Tab);
    assert!(t.link().problem.is_none());
}

#[test]
fn links_into_a_zip_file_are_refused_at_once() {
    let mut t = Test::new();
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.ctrl('t');
    t.press(KeyCode::Enter);
    t.finish_jobs();
    let zip = t.path("right/Archive.zip");
    t.app.panels[1].panel.open(&zip).unwrap();
    t.shift_f(5);
    assert!(t.link().problem.as_ref().unwrap().contains("ZIP"));
    t.press(KeyCode::Enter);
    assert!(t.link().problem.is_some() && t.app.jobs.is_empty());
}

#[cfg(unix)]
#[test]
fn creates_links_in_the_other_panel() {
    let mut t = Test::new();
    t.on("one.txt");
    t.shift_f(5);
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(fs::read_link(t.path("right/one.txt")).unwrap(), t.path("left/one.txt"));
    assert!(t.app.panels[1].panel.entries().any(|e| e.kind == Kind::LinkToFile));
    assert_eq!(t.app.notice.as_deref(), Some("Create link: done"));

    // A new name in the same folder.
    t.shift_f(5);
    t.text("again");
    t.ctrl('t');
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(fs::read_link(t.path("left/again")).unwrap(), Path::new("one.txt"));

    // Several.
    t.on("sub");
    t.press(KeyCode::Insert);
    t.on("two.rs");
    t.press(KeyCode::Insert);
    t.shift_f(5);
    assert!(t.screen(100, 24).contains("Links to 2 items in:"));
    t.press(KeyCode::Enter);
    t.finish_jobs();
    assert_eq!(fs::read_link(t.path("right/sub")).unwrap(), t.path("left/sub"));
    assert_eq!(fs::read_link(t.path("right/two.rs")).unwrap(), t.path("left/two.rs"));
    assert_eq!(t.app.panel().selection_summary().0, 0);
}
