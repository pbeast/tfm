//! Panels on a server. The server is the system's `sftp-server`, started directly.

use super::*;
use crate::remote::Connect;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tfm_core::secrets::{MemoryStore, Vault};
use tfm_core::sftp::address;
use tfm_core::sftp::client::Client;
use tfm_core::sftp::prompt::Prompt;
use tfm_core::sftp::ssh::{Ask, Resolved};

#[path = "../../tfm-core/tests/common/server.rs"]
mod server;
use server::*;

/// What a server asks before it lets someone in, and the right answer.
type Questions = Vec<(Prompt, &'static str, &'static str)>;

/// Connects to a new `sftp-server`, if the questions are answered. A wrong answer is asked again.
fn asking(questions: Questions) -> Connect {
    Arc::new(move |target, ask, _cancel| {
        let resolved =
            Resolved { user: "pavel".into(), host: target.host.clone(), port: 22, strict: false };
        for (prompt, text, right) in &questions {
            loop {
                let ask_now = Ask {
                    text: text.to_string(),
                    prompt: prompt.clone(),
                    resolved: resolved.clone(),
                };
                match ask(ask_now) {
                    Some(answer) if answer.0 == *right => break,
                    Some(_) => {}
                    None => return Err(io::ErrorKind::Interrupted.into()),
                }
            }
        }
        Ok(connection(&target.host, client()))
    })
}

fn host_key() -> Prompt {
    Prompt::HostKey { key_type: "ED25519".into(), fingerprint: "SHA256:abc".into() }
}

const PASSWORD: &str = "pavel@web's password: ";

impl Test {
    /// The same folders, also as the server `web`, to which tfm is connected already.
    fn with_server(client: Client) -> Test {
        let mut t = Test::new();
        t.app.remote.connect = Arc::new(|_, _, _| Err(io::Error::other("refused")));
        t.app.remote.vault = Vault::new(Arc::new(MemoryStore::default()));
        t.app.files.remotes().insert("web", connection("web", client));
        t
    }

    fn real(&self, p: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(p)
    }

    fn web(&self, p: &str) -> PathBuf {
        address::join("web", self.real(p).as_os_str().as_encoded_bytes()).unwrap()
    }

    fn go(&mut self, to: &Path) {
        self.text(&format!("cd {}", to.display()));
        self.press(KeyCode::Enter);
        self.settle();
    }

    /// Waits until nothing is on its way from a server.
    fn settle(&mut self) {
        let start = Instant::now();
        while self.app.remote.is_busy() && !self.is_asking() {
            assert!(start.elapsed() < Duration::from_secs(8), "the server hangs");
            self.app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn is_asking(&self) -> bool {
        matches!(self.app.dialog, Some(Dialog::Secret(_) | Dialog::Choice(_)))
    }

    fn names(&self) -> Vec<String> {
        self.app.panel().entries().map(|e| e.display_name()).collect()
    }
}

#[test]
fn cd_opens_a_server_folder() {
    let mut t = Test::with_server(client());
    t.go(&t.web("left"));
    assert_eq!(t.app.panel().path(), t.web("left"));
    assert_eq!(t.names(), ["..", "sub", "one.txt", "two.rs"]);
    let screen = t.screen(300, 12);
    let shown = address::show(&t.web("left"));
    assert!(shown.starts_with("sftp://web/") && screen.contains(&shown), "{screen}");
    // Into a folder and out again, with the cursor where it was.
    t.on("sub");
    t.press(KeyCode::Enter);
    t.settle();
    assert_eq!(t.app.panel().path(), t.web("left/sub"));
    t.press(KeyCode::Enter);
    t.settle();
    assert_eq!(t.app.panel().current().unwrap().name, "sub");
    t.go(Path::new("-"));
    assert_eq!(t.app.panel().path(), t.web("left/sub"));
    t.go(Path::new("../../right"));
    assert_eq!(t.app.panel().path(), t.web("right"));
}

#[test]
fn a_slash_means_this_computer() {
    let mut t = Test::with_server(client());
    t.go(&t.web("left"));
    assert_eq!(t.app.resolve("/etc"), Path::new("/etc"));
    assert_eq!(t.app.resolve("~"), home().unwrap());
    assert_eq!(t.app.resolve("sub/../x"), t.web("left/x"));
    assert_eq!(t.app.resolve("sftp://nas/a/.."), Path::new("sftp://nas"));
    t.go(&t.path("right"));
    assert_eq!(t.app.panel().path(), t.path("right"));
    assert_eq!(t.app.resolve("sftp://nas/a"), Path::new("sftp://nas/a"));
}

#[test]
fn the_top_has_no_parent() {
    let mut t = Test::with_server(client());
    t.go(Path::new("sftp://web"));
    assert_eq!(t.app.panel().path(), Path::new("sftp://web"));
    assert!(!t.names().contains(&"..".into()) && !t.names().is_empty());
    t.app.act(Action::ParentFolder);
    t.settle();
    assert_eq!(t.app.panel().path(), Path::new("sftp://web"));
    t.go(&t.web("left"));
    t.app.act(Action::RootFolder);
    t.settle();
    assert_eq!(t.app.panel().path(), Path::new("sftp://web"));
}

#[test]
fn a_slow_server_does_not_block_keys() {
    let slow = client_through(true, |_, _| {
        std::thread::sleep(Duration::from_secs(1));
        Fate::Pass
    });
    let mut t = Test::with_server(slow);
    let start = Instant::now();
    t.text(&format!("cd {}", t.web("left").display()));
    t.press(KeyCode::Enter);
    assert!(start.elapsed() < Duration::from_millis(600), "{:?}", start.elapsed());
    assert!(matches!(t.app.dialog, Some(Dialog::Connecting)));
    std::thread::sleep(Duration::from_millis(500));
    assert!(t.screen(80, 20).contains("Esc cancel"));
    t.press(KeyCode::Esc);
    assert!(t.app.dialog.is_none() && !t.app.remote.is_busy());
    assert_eq!(t.app.panel().path(), t.path("left"));
}

#[test]
fn a_missing_folder_is_an_error() {
    let mut t = Test::with_server(client());
    t.go(&t.web("none"));
    assert!(matches!(&t.app.dialog, Some(Dialog::Choice(c)) if c.title == "Error"));
    assert_eq!(t.app.panel().path(), t.path("left"));
}

#[test]
fn a_lost_connection_keeps_the_list() {
    let cut = Arc::new(AtomicUsize::new(0));
    let when = cut.clone();
    let mut t = Test::with_server(client_through(true, move |_, _| {
        if when.load(Ordering::Relaxed) > 0 { Fate::Cut } else { Fate::Pass }
    }));
    t.go(&t.web("left"));
    assert!(!t.screen(300, 12).contains("(disconnected)"));
    cut.store(1, Ordering::Relaxed);
    t.app.reload();
    t.settle();
    assert_eq!(t.names(), ["..", "sub", "one.txt", "two.rs"]);
    assert!(t.screen(300, 12).contains("(disconnected)"));
    assert!(t.app.dialog.is_none());
    // Going somewhere connects again.
    t.app.remote.connect = asking(Vec::new());
    t.on("sub");
    t.press(KeyCode::Enter);
    t.settle();
    assert_eq!(t.app.panel().path(), t.web("left/sub"));
    assert!(!t.screen(300, 12).contains("(disconnected)"));
}

#[test]
fn changes_show_up_after_a_reload() {
    let mut t = Test::with_server(client());
    t.go(&t.web("left"));
    t.on("two.rs");
    fs::write(t.path("left/a new one"), "").unwrap();
    t.app.reload();
    t.settle();
    assert!(t.names().contains(&"a new one".into()));
    assert_eq!(t.app.panel().current().unwrap().name, "two.rs");
}

#[test]
fn a_folder_that_is_gone_leads_to_its_parent() {
    let mut t = Test::with_server(client());
    t.go(&t.web("left/sub"));
    fs::remove_dir(t.path("left/sub")).unwrap();
    t.app.reload();
    t.settle();
    assert_eq!(t.app.panel().path(), t.web("left"));
}

#[test]
fn an_unknown_key_needs_a_yes() {
    let mut t = Test::with_server(client());
    t.app.files.remotes().disconnect("web");
    t.app.remote.connect = asking(vec![(host_key(), "Really?", "yes")]);
    t.go(&t.web("left"));
    let screen = t.screen(100, 20);
    assert!(screen.contains("SHA256:abc") && screen.contains("web"), "{screen}");
    // Enter alone cancels, and so does Esc.
    for key in [KeyCode::Enter, KeyCode::Esc] {
        assert!(t.is_asking());
        t.press(key);
        t.settle();
        assert_eq!(t.app.panel().path(), t.path("left"));
        assert!(t.app.dialog.is_none());
        t.go(&t.web("left"));
    }
    t.press(KeyCode::Char('o'));
    t.settle();
    assert_eq!(t.app.panel().path(), t.web("left"));
}

#[test]
fn a_password_is_asked_and_saved_only_if_wanted() {
    let store = Arc::new(MemoryStore::default());
    let mut t = Test::with_server(client());
    t.app.files.remotes().disconnect("web");
    t.app.remote.vault = Vault::new(store.clone());
    t.app.remote.connect = asking(vec![(Prompt::Password, PASSWORD, "right")]);
    t.go(&t.web("left"));
    t.text("wrong");
    let screen = t.screen(100, 20);
    assert!(screen.contains("•••••") && !screen.contains("wrong"), "{screen}");
    assert!(screen.contains("[ ] Save in"), "{screen}");
    t.ctrl('s');
    assert!(t.screen(100, 20).contains("[x] Save in"));
    t.press(KeyCode::Enter);
    t.settle();
    assert_eq!(store.len(), 0);
    assert!(t.screen(100, 20).contains("didn't work"));
    // It is still ticked.
    t.app.paste("right");
    t.press(KeyCode::Enter);
    t.settle();
    assert_eq!(t.app.panel().path(), t.web("left"));
    assert_eq!(store.len(), 1);
    // The next time nobody asks.
    t.app.files.remotes().disconnect("web");
    t.go(&t.web("left/sub"));
    assert_eq!(t.app.panel().path(), t.web("left/sub"));
}

#[test]
fn a_code_cannot_be_saved() {
    let mut t = Test::with_server(client());
    t.app.files.remotes().disconnect("web");
    t.app.remote.connect = asking(vec![(Prompt::Other, "(pavel@web) Code\u{1b}: ", "123")]);
    t.go(&t.web("left"));
    let screen = t.screen(100, 20);
    assert!(
        screen.contains("(pavel@web) Code\u{fffd}:") && !screen.contains("Save in"),
        "{screen}"
    );
    t.press(KeyCode::Esc);
    t.settle();
    assert!(t.app.dialog.is_none());
}

#[test]
fn a_refused_connection_is_an_error() {
    let mut t = Test::with_server(client());
    t.app.files.remotes().disconnect("web");
    t.go(&t.web("left"));
    assert!(t.screen(100, 20).contains("refused"));
    assert_eq!(t.app.panel().path(), t.path("left"));
}

#[test]
fn view_downloads_a_copy() {
    let mut t = Test::with_server(client());
    t.go(&t.web("left"));
    t.on("one.txt");
    t.press(KeyCode::F(3));
    t.finish_jobs();
    assert_eq!(t.app.viewer.as_ref().unwrap().path, t.web("left/one.txt"));
    assert!(t.screen(80, 10).contains("one"));
}

#[test]
fn edit_commands_and_properties_say_why_not() {
    let mut t = Test::with_server(client());
    t.go(&t.web("left"));
    t.on("one.txt");
    assert!(t.press(KeyCode::F(4)).is_none());
    assert!(t.app.notice.as_ref().unwrap().contains("to edit it"));
    t.text("ls");
    assert!(t.press(KeyCode::Enter).is_none());
    assert!(t.app.notice.as_ref().unwrap().contains("Commands can't run on a server"));
    t.press(KeyCode::Esc);
    t.app.act(Action::Properties);
    assert!(t.app.notice.as_ref().unwrap().contains("on a server"));
    fs::write(t.path("left/x.zip"), "").unwrap();
    t.app.reload();
    t.settle();
    t.on("x.zip");
    t.press(KeyCode::Enter);
    assert!(t.app.notice.as_ref().unwrap().contains("to look inside it"));
}

#[test]
fn the_preview_reads_nothing() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let requests = seen.clone();
    let mut t = Test::with_server(client_through(true, move |kind, _| {
        requests.lock().unwrap().push(kind);
        Fate::Pass
    }));
    t.go(&t.web("left"));
    t.on("one.txt");
    t.ctrl('q');
    let start = Instant::now();
    loop {
        t.app.tick();
        let done = |v: &PreviewView| v.preview.as_ref().is_some_and(|p| p.is_done());
        if t.app.preview.as_ref().is_some_and(done) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(8), "no preview");
        std::thread::sleep(Duration::from_millis(5));
    }
    let screen = t.screen(120, 20);
    assert!(screen.contains("3 bytes") && screen.contains("Permissions"), "{screen}");
    let seen = seen.lock().unwrap();
    assert!(!seen.contains(&OPEN) && !seen.contains(&READ));
}

// --- Changing files ---

impl Test {
    /// The server on the left, and this computer on the right.
    fn on_server(client: Client) -> Test {
        let mut t = Test::with_server(client);
        t.go(&t.web("left"));
        t
    }

    fn finish(&mut self) {
        self.finish_jobs();
        self.settle();
    }

    fn wait_for_question(&mut self) {
        let start = Instant::now();
        while !matches!(self.app.dialog, Some(Dialog::Choice(_))) {
            assert!(start.elapsed() < Duration::from_secs(8), "no question");
            self.app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn f5_copies_to_and_from_a_server() {
    let mut t = Test::on_server(client());
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.press(KeyCode::Enter);
    t.finish();
    assert_eq!(fs::read(t.path("right/one.txt")).unwrap(), b"one");

    fs::write(t.path("right/new.txt"), "new").unwrap();
    t.app.reload();
    t.press(KeyCode::Tab);
    t.on("new.txt");
    t.press(KeyCode::F(5));
    let Some(Dialog::Transfer(d)) = &t.app.dialog else { panic!("no dialog") };
    assert_eq!(d.target.text(), format!("{}/", address::show(&t.web("left"))));
    t.press(KeyCode::Enter);
    t.finish();
    assert_eq!(fs::read(t.path("left/new.txt")).unwrap(), b"new");
    assert!(t.app.panels[0].panel.entries().any(|e| e.name == "new.txt"));

    // Into a folder that only the server knows to be one.
    t.press(KeyCode::Tab);
    t.on("one.txt");
    t.press(KeyCode::F(6));
    t.text("sub");
    t.press(KeyCode::Enter);
    t.finish();
    assert_eq!(fs::read(t.path("left/sub/one.txt")).unwrap(), b"one");
    assert!(!t.names().contains(&"one.txt".into()));
}

#[test]
fn f7_makes_a_folder_on_a_server() {
    let mut t = Test::on_server(client());
    t.press(KeyCode::F(7));
    t.text("new/deep");
    t.press(KeyCode::Enter);
    t.finish();
    assert!(t.path("left/new/deep").is_dir());
    assert_eq!(t.app.panel().current().unwrap().name, "new");
    t.press(KeyCode::F(7));
    t.text("sub");
    t.press(KeyCode::Enter);
    t.wait_for_question();
    assert!(t.screen(100, 20).contains("already exists"));
}

#[test]
fn f8_says_that_it_is_permanent() {
    let mut t = Test::on_server(client());
    t.on("one.txt");
    t.press(KeyCode::F(8));
    assert_eq!((t.choice().title.as_str(), t.choice().focus), ("Delete permanently", 1));
    assert!(t.screen(100, 20).contains("Files on a server are deleted permanently."));
    t.press(KeyCode::Char('d'));
    t.finish();
    assert!(!t.path("left/one.txt").exists());
    assert_eq!(t.names(), ["..", "sub", "two.rs"]);
}

#[test]
fn renaming_on_a_server() {
    let mut t = Test::on_server(client());
    t.on("one.txt");
    t.ctrl('r');
    t.text("1.txt");
    t.press(KeyCode::Enter);
    t.finish();
    assert_eq!(fs::read(t.path("left/1.txt")).unwrap(), b"one");
    assert!(!t.path("left/one.txt").exists());
}

#[test]
fn a_free_name_comes_from_the_panel() {
    let mut t = Test::on_server(client());
    fs::write(t.path("left/one (2).txt"), "").unwrap();
    t.app.reload();
    t.settle();
    assert_eq!(t.app.free_name(&t.web("left/one.txt")), "one (3).txt");
    assert_eq!(t.app.free_name(&t.web("right/one.txt")), "one (2).txt");
}

#[test]
fn no_zip_file_on_a_server() {
    let mut t = Test::on_server(client());
    t.on("one.txt");
    t.press(KeyCode::F(5));
    t.text("x.zip");
    t.ctrl('t');
    t.press(KeyCode::Enter);
    assert!(t.screen(100, 20).contains("can't create a ZIP file on a server"));
}

#[test]
fn a_copy_to_a_server_that_is_not_connected_offers_to_connect() {
    let mut t = Test::with_server(client());
    t.app.files.remotes().disconnect("web");
    t.on("one.txt");
    t.press(KeyCode::F(5));
    let target = format!("{}/", t.web("right").display());
    t.text(&target);
    t.press(KeyCode::Enter);
    t.wait_for_question();
    assert_eq!(t.choice().buttons[0].label, "Reconnect");
    // The connection is refused: the question comes back and says why.
    t.press(KeyCode::Char('r'));
    t.settle();
    t.wait_for_question();
    assert!(t.screen(100, 20).contains("refused"));
    // The user gives up at the password: it comes back too.
    t.app.remote.connect = asking(vec![(Prompt::Password, PASSWORD, "right")]);
    t.press(KeyCode::Char('r'));
    assert!(matches!(t.app.dialog, Some(Dialog::Secret(_))));
    t.press(KeyCode::Esc);
    assert_eq!(t.choice().buttons[0].label, "Reconnect");
    t.press(KeyCode::Char('r'));
    t.text("right");
    t.press(KeyCode::Enter);
    t.finish();
    assert_eq!(fs::read(t.path("right/one.txt")).unwrap(), b"one");
}

#[test]
fn reconnecting_goes_on_with_the_copy() {
    let mut writes = 0;
    let mut t = Test::with_server(client_through(true, move |kind, _| {
        writes += u32::from(kind == WRITE);
        if writes > 20 { Fate::Cut } else { Fate::Pass }
    }));
    t.app.remote.connect = asking(Vec::new());
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(t.path("left/big"), &big).unwrap();
    t.app.reload();
    t.on("big");
    t.press(KeyCode::F(5));
    let target = format!("{}/", t.web("right").display());
    t.text(&target);
    t.press(KeyCode::Enter);
    t.wait_for_question();
    t.press(KeyCode::Char('r'));
    t.finish();
    assert!(fs::read(t.path("right/big")).unwrap() == big);
    assert_eq!(fs::read_dir(t.path("right")).unwrap().count(), 1);
}

#[test]
fn view_offers_to_connect() {
    let mut t = Test::on_server(client());
    t.app.files.remotes().disconnect("web");
    t.app.remote.connect = asking(Vec::new());
    t.on("one.txt");
    t.press(KeyCode::F(3));
    t.wait_for_question();
    t.press(KeyCode::Char('r'));
    t.finish();
    assert!(t.app.viewer.is_some());
}

#[test]
fn paths_as_text_begin_with_sftp() {
    let mut t = Test::on_server(client());
    let config = t.path("config.toml");
    t.app.configure(Some(config.clone()));
    let shown = address::show(&t.web("left"));
    t.on("one.txt");
    t.ctrl('f');
    assert!(t.app.command.text().contains(&format!("{shown}/one.txt")), "{}", t.app.command.text());
    t.press(KeyCode::Esc);
    t.ctrl('z');
    t.press(KeyCode::Char('+'));
    assert!(fs::read_to_string(config).unwrap().contains(&format!("\"{shown}\"")));
}
