use super::*;
use crate::updates::Fetch;
use tfm_core::update::{self, Installed, State, Version};

const NEW: Version = Version(99, 0, 0);

impl Test {
    fn with_settings(text: &str) -> Test {
        let mut t = Test::new();
        fs::write(t.path("config.toml"), text).unwrap();
        t.app.configure(Some(t.path("config.toml")));
        t.app.notice = None;
        t
    }

    fn wait_for_updates(&mut self) {
        let start = Instant::now();
        while self.app.updates.is_checking() {
            assert!(start.elapsed() < Duration::from_secs(20), "check hangs");
            self.app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        self.app.tick();
    }

    /// Runs the command as the user does.
    fn check_now(&mut self, installed: Installed, fetch: Fetch) {
        self.app.updates.installed = installed;
        self.app.updates.fetch = fetch;
        self.ctrl('p');
        self.text("update tfm");
        self.press(KeyCode::Enter);
        assert!(self.screen(80, 24).contains("Checking for a new version…"));
    }

    fn update_with(&mut self, installed: Installed, fetch: Fetch) {
        self.check_now(installed, fetch);
        self.wait_for_updates();
        assert_eq!(self.choice().title, "Update TFM");
    }

    /// Starts a copy that asks whether to overwrite, and waits.
    fn ask_about_a_copy(&mut self) {
        fs::write(self.path("right/one.txt"), "old").unwrap();
        self.on("one.txt");
        self.press(KeyCode::F(5));
        self.press(KeyCode::Enter);
        let start = Instant::now();
        while !self.app.jobs.iter().any(|j| j.question.is_some()) {
            assert!(start.elapsed() < Duration::from_secs(20), "no question");
            self.app.tick();
        }
    }

    fn labels(&self) -> Vec<&str> {
        self.choice().buttons.iter().map(|b| b.label.as_str()).collect()
    }
}

fn homebrew() -> Installed {
    Installed::Homebrew { prefix: "/opt/homebrew".into() }
}

#[test]
fn a_new_version_is_announced_once() {
    let mut t = Test::with_settings("");
    let state = t.path("state/update.toml");
    t.app.start_updates(Some(state.clone()), || 1000, || Ok(NEW));
    t.wait_for_updates();
    let text = "TFM 99.0.0 is available · F1, \"Update TFM\"";
    assert_eq!(t.app.notice.as_deref(), Some(text));
    assert!(t.screen(80, 24).contains(text));
    t.press(KeyCode::Down);
    t.app.tick();
    assert_eq!(t.app.notice, None);
    assert_eq!(
        State::load(&state),
        State { checked: Some(1000), answered: true, latest: Some(NEW) }
    );

    // The next start tells it again, also without an answer.
    let mut t = Test::with_settings("");
    t.app.start_updates(Some(state), || 2000, || Err("offline".into()));
    t.wait_for_updates();
    assert_eq!(t.app.notice.as_deref(), Some(text));
}

#[test]
fn every_start_checks() {
    // The last check was a moment ago, before the new version came out.
    let mut t = Test::with_settings("");
    let path = t.path("update.toml");
    let before = State { checked: Some(999), answered: true, latest: Some(update::current()) };
    before.save(&path).unwrap();
    t.app.start_updates(Some(path.clone()), || 1000, || Ok(NEW));
    assert!(t.app.updates.is_checking());
    t.wait_for_updates();
    assert!(t.app.notice.as_ref().unwrap().contains("99.0.0"));
    // While it stays open, the next check is due later.
    assert!(!t.app.updates.is_checking());
    assert_eq!(State::load(&path).checked, Some(1000));
}

#[test]
fn nothing_is_said_without_a_new_version() {
    let fetches: [Fetch; 3] =
        [|| Ok(update::current()), || Err("offline".into()), || Ok(Version(0, 0, 1))];
    for fetch in fetches {
        let mut t = Test::with_settings("");
        let state = t.path("update.toml");
        t.app.start_updates(Some(state.clone()), || 1000, fetch);
        assert!(t.app.updates.is_checking());
        t.wait_for_updates();
        assert!(t.app.notice.is_none() && t.app.dialog.is_none());
        assert_eq!(State::load(&state).checked, Some(1000));
    }
}

#[test]
fn a_failed_check_keeps_the_version_it_knew() {
    let mut t = Test::with_settings("");
    let path = t.path("update.toml");
    State { checked: Some(0), answered: true, latest: Some(NEW) }.save(&path).unwrap();
    t.app.start_updates(Some(path.clone()), || 1_000_000, || Err("offline".into()));
    assert!(t.app.updates.is_checking());
    t.wait_for_updates();
    assert!(t.app.notice.as_ref().unwrap().contains("99.0.0"));
    assert_eq!(
        State::load(&path),
        State { checked: Some(1_000_000), answered: false, latest: Some(NEW) }
    );
}

#[test]
fn github_is_not_asked_when_the_user_said_no() {
    // Also with a mistake in the file, because it may say no.
    for settings in ["check_for_updates = false\n", "check_for_updates = false\ntheme = \n"] {
        let mut t = Test::with_settings(settings);
        let path = t.path("update.toml");
        State { checked: None, answered: false, latest: Some(NEW) }.save(&path).unwrap();
        t.app.start_updates(Some(path), || 1000, || Ok(NEW));
        assert!(!t.app.updates.is_checking());
        t.app.tick();
        assert_eq!(t.app.notice, None);
    }
}

#[test]
fn the_announcement_waits_until_nothing_is_in_the_way() {
    // What is in the way, each alone, and how it goes away.
    type Change = fn(&mut Test);
    let cases: [(&str, Change, Change); 5] = [
        (
            "dialog",
            |t| t.app.dialog = Some(Dialog::Palette(Palette::default())),
            |t| t.app.dialog = None,
        ),
        (
            "viewer",
            |t| {
                t.on("one.txt");
                t.press(KeyCode::F(3));
                assert!(t.app.viewer.is_some());
            },
            |t| t.app.viewer = None,
        ),
        ("quick find", |t| t.app.quick_find = Some("on".into()), |t| t.app.quick_find = None),
        ("notice", |t| t.app.notice = Some("Mine".into()), |t| t.app.notice = None),
        (
            "question",
            |t| {
                t.ask_about_a_copy();
                t.app.dialog = None;
            },
            |t| t.app.jobs.clear(),
        ),
    ];
    let announced = |t: &Test| t.app.notice.as_ref().is_some_and(|n| n.contains("99.0.0"));
    for (name, appear, go) in cases {
        let mut t = Test::with_settings("");
        appear(&mut t);
        t.app.start_updates(None, || 1000, || Ok(NEW));
        t.wait_for_updates();
        assert!(!announced(&t), "{name}");
        go(&mut t);
        t.app.tick();
        assert!(announced(&t), "{name}");
    }
}

#[test]
fn quitting_at_once_still_counts_as_a_check() {
    let mut t = Test::with_settings("");
    let path = t.path("update.toml");
    State { checked: None, answered: false, latest: Some(NEW) }.save(&path).unwrap();
    t.app.start_updates(Some(path.clone()), || 1000, || Err("offline".into()));
    // Without a tick, as nothing collects the answer.
    assert_eq!(
        State::load(&path),
        State { checked: Some(1000), answered: false, latest: Some(NEW) }
    );
}

#[test]
fn turning_the_check_off_also_stops_a_waiting_announcement() {
    let mut t = Test::with_settings("");
    t.app.notice = Some("Mine".into());
    t.app.start_updates(None, || 1000, || Ok(NEW));
    t.wait_for_updates();
    t.app.key(KeyEvent::new(KeyCode::F(9), KeyModifiers::SHIFT));
    t.press(KeyCode::Char('n'));
    t.press(KeyCode::Enter);
    t.app.tick();
    assert!(!t.app.check_for_updates);
    assert_eq!(t.app.notice, None);
}

#[test]
fn the_update_shows_both_versions() {
    let mut t = Test::new();
    t.update_with(homebrew(), || Ok(NEW));
    let text = t.choice().lines.join("\n");
    for part in [
        "99.0.0".to_string(),
        update::current().to_string(),
        "https://github.com/pbeast/tfm/releases/tag/v99.0.0".into(),
    ] {
        assert!(text.contains(&part), "{text}");
    }
    assert_eq!(t.labels(), ["Update", "Later"]);
    assert_eq!(t.choice().focus, 0);
    t.press(KeyCode::Esc);
    t.app.tick();
    assert!(t.app.dialog.is_none() && t.app.notice.is_none());
}

#[test]
fn another_way_of_installing_gets_the_link() {
    let mut t = Test::new();
    t.update_with(Installed::Other, || Ok(NEW));
    assert!(t.choice().lines.join("\n").contains("/releases/tag/v99.0.0"));
    assert_eq!(t.labels(), ["OK"]);
    assert!(!t.choice().danger);
}

#[test]
fn the_latest_version_needs_no_update() {
    for fetch in [(|| Ok(update::current())) as Fetch, || Ok(Version(0, 0, 1))] {
        let mut t = Test::new();
        t.update_with(homebrew(), fetch);
        let text = format!("TFM {} is the latest version.", update::current());
        assert_eq!(t.choice().lines, [text]);
        assert_eq!(t.labels(), ["OK"]);
        assert!(!t.choice().danger);
    }
}

#[test]
fn a_failed_check_says_why() {
    let mut t = Test::new();
    t.update_with(homebrew(), || Err("GitHub can't be reached".into()));
    assert_eq!(t.choice().lines, ["GitHub can't be reached"]);
    assert_eq!(t.labels(), ["OK"]);
}

#[test]
fn the_check_can_be_cancelled() {
    let mut t = Test::new();
    t.check_now(homebrew(), || Ok(NEW));
    t.press(KeyCode::Char('x'));
    assert!(matches!(t.app.dialog, Some(Dialog::CheckingUpdates)));
    t.press(KeyCode::Esc);
    t.wait_for_updates();
    assert!(t.app.dialog.is_none());
}

#[test]
fn the_command_works_without_the_regular_check_and_remembers_the_version() {
    let mut t = Test::with_settings("check_for_updates = false\n");
    let path = t.path("update.toml");
    t.app.start_updates(Some(path.clone()), || 1000, || Ok(NEW));
    t.update_with(Installed::Other, || Ok(NEW));
    assert_eq!(State::load(&path).latest, Some(NEW));
}

#[test]
fn homebrew_updates_tfm() {
    let mut t = Test::new();
    t.update_with(homebrew(), || Ok(NEW));
    match t.press(KeyCode::Enter) {
        Some(Effect::Update { title, command, program, version }) => {
            assert_eq!(title, "brew update; brew upgrade pbeast/tap/tfm");
            assert_eq!(program, Path::new("/opt/homebrew/bin/tfm"));
            assert_eq!(version, NEW);
            assert_eq!(command.get_program(), "/bin/sh");
            // Not pasted into the script, where a space would split it.
            let args: Vec<_> = command.get_args().collect();
            // One tap that can't be updated must not stop the upgrade.
            assert!(!args[1].to_str().unwrap().contains("&&"));
            assert!(!args[1].to_str().unwrap().contains("/opt/homebrew"));
            assert_eq!(*args.last().unwrap(), "/opt/homebrew");
        }
        _ => panic!("no update"),
    }
}

#[test]
fn scoop_updates_after_quitting() {
    let mut t = Test::new();
    t.update_with(Installed::Scoop, || Ok(NEW));
    assert_eq!(t.labels(), ["Quit and show how", "Later"]);
    let text = t.choice().lines.join("\n");
    assert!(text.contains("Windows can't replace TFM while it is open."), "{text}");
    match t.press(KeyCode::Enter) {
        Some(Effect::QuitWith(text)) => {
            assert_eq!(text, "To update TFM, run:\n  scoop update\n  scoop update tfm");
        }
        _ => panic!("no commands"),
    }
}

#[test]
fn no_update_while_files_are_copied() {
    for installed in [homebrew(), Installed::Scoop] {
        let mut t = Test::new();
        t.ask_about_a_copy();
        t.app.dialog = None;
        t.update_with(installed, || Ok(NEW));
        assert!(t.press(KeyCode::Enter).is_none());
        let text = "Operations are still running. Update TFM when they are done.";
        assert_eq!(t.choice().lines, [text]);
    }
}

#[test]
fn after_an_update_tfm_wants_a_restart() {
    let mut t = Test::new();
    t.app.update_finished(NEW, Some(NEW));
    assert_eq!(t.choice().lines, ["TFM 99.0.0 is installed. Start TFM again to use it."]);
    assert_eq!(t.labels(), ["Quit TFM", "Later"]);
    assert!(matches!(t.press(KeyCode::Enter), Some(Effect::Quit)));
    // Something even newer came out in the meantime.
    t.app.update_finished(NEW, Some(Version(99, 0, 1)));
    assert!(t.choice().lines[0].starts_with("TFM 99.0.1 is installed."));
}

#[test]
fn an_update_that_did_nothing_is_reported() {
    for installed in [Some(update::current()), None] {
        let mut t = Test::new();
        t.app.update_finished(NEW, installed);
        let text = "TFM wasn't updated. If Homebrew showed no problem, the new version hasn't \
                    reached it yet. Try again in a few minutes.";
        assert_eq!(t.choice().lines, [text]);
        assert_eq!(t.labels(), ["OK"]);
    }
}

#[test]
fn an_update_to_a_version_between_wants_a_restart_too() {
    let mut t = Test::new();
    t.app.update_finished(NEW, Some(Version(98, 0, 0)));
    let text = "TFM 98.0.0 is installed. Start TFM again to use it. 99.0.0 hasn't reached \
                Homebrew yet.";
    assert_eq!(t.choice().lines, [text]);
    assert_eq!(t.labels(), ["Quit TFM", "Later"]);
}

#[test]
fn checks_again_while_tfm_stays_open() {
    let mut t = Test::with_settings("");
    let path = t.path("update.toml");
    let checked = |path: &Path| State::load(path).checked;
    t.app.start_updates(Some(path.clone()), || 0, || Err("offline".into()));
    t.wait_for_updates();
    t.app.updates.clock = || 3599;
    t.app.tick();
    assert_eq!(checked(&path), Some(0));
    t.app.updates.clock = || 3600;
    t.app.updates.fetch = || Ok(NEW);
    t.app.tick();
    assert_eq!(checked(&path), Some(3600), "an hour after a failure");
    t.wait_for_updates();
    assert!(t.app.notice.take().unwrap().contains("99.0.0"));

    t.app.updates.clock = || 3600 + 4 * 3600 - 1;
    t.app.tick();
    assert_eq!(checked(&path), Some(3600));
    t.app.updates.clock = || 3600 + 4 * 3600;
    t.app.tick();
    assert_eq!(checked(&path), Some(5 * 3600), "four hours after an answer");
    t.wait_for_updates();
    assert_eq!(t.app.notice, None, "the user knows about this one");

    t.app.updates.clock = || 100_000;
    t.app.updates.fetch = || Ok(Version(99, 0, 1));
    t.app.tick();
    t.wait_for_updates();
    assert!(t.app.notice.take().unwrap().contains("99.0.1"));

    // Another TFM has just asked, so this one only reads what it learned.
    t.app.updates.clock = || 200_000;
    let other = State { checked: Some(199_999), answered: true, latest: Some(Version(99, 0, 2)) };
    other.save(&path).unwrap();
    t.app.tick();
    assert_eq!(checked(&path), Some(199_999));
    assert!(t.app.notice.take().unwrap().contains("99.0.2"));

    t.app.check_for_updates = false;
    t.app.updates.clock = || 300_000;
    t.app.tick();
    assert_eq!(checked(&path), Some(199_999), "turned off");
}

#[test]
fn a_version_seen_in_the_dialog_is_not_announced() {
    let mut t = Test::with_settings("");
    let path = t.path("update.toml");
    t.app.start_updates(Some(path.clone()), || 0, || Err("offline".into()));
    t.wait_for_updates();
    t.update_with(Installed::Other, || Ok(NEW));
    t.press(KeyCode::Enter);
    t.app.updates.clock = || 4 * 3600;
    t.app.tick();
    assert_eq!(State::load(&path).checked, Some(4 * 3600));
    t.wait_for_updates();
    assert_eq!(t.app.notice, None);
}
