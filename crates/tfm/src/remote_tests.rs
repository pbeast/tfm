//! Panels on a server. The server is the system's `sftp-server`, started directly.

use super::*;
use crate::remote::Connect;
use crate::servers::Field;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tfm_core::secrets::{MemoryStore, SecretKey, SecretStore, Vault};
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
        let resolved = Resolved {
            user: "pavel".into(),
            host: target.host.clone(),
            port: 22,
            strict: false,
            keys: Vec::new(),
            alias: None,
            attempts: 3,
            detaches: false,
        };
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
    let (host, key_type) = ("web".into(), "ED25519".into());
    Prompt::HostKey { host, key_type, fingerprint: "SHA256:abc".into() }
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
fn the_address_can_be_typed_in_capitals() {
    let mut t = Test::with_server(client());
    let folder = t.web("left").to_str().unwrap().replace("sftp:", "SFTP:");
    t.go(Path::new(&folder));
    assert_eq!(t.app.panel().path(), t.web("left"));
}

#[test]
fn programs_on_a_server_dont_run() {
    use std::os::unix::fs::PermissionsExt;
    let mut t = Test::with_server(client());
    let folder = t.path("left/share");
    fs::create_dir(&folder).unwrap();
    let write = |name: &str, mode| {
        fs::write(folder.join(name), "#!/bin/sh\n").unwrap();
        fs::set_permissions(folder.join(name), fs::Permissions::from_mode(mode)).unwrap();
    };
    // Every file is marked, so it has to be downloaded to know that this is a program.
    write("run", 0o755);
    t.go(&t.web("left/share"));
    t.on("run");
    assert!(t.press(KeyCode::Enter).is_none());
    t.finish_jobs();
    assert_eq!(t.app.notice.as_deref().map(|n| n.contains("Copy this program")), Some(true));
    assert!(t.app.opened.is_empty() && t.app.dialog.is_none());
    // Where others aren't marked, the mark is enough.
    write("text", 0o644);
    t.app.notice = None;
    t.go(&t.web("left"));
    t.go(&t.web("left/share"));
    t.on("run");
    assert!(t.press(KeyCode::Enter).is_none());
    assert!(t.app.jobs.is_empty());
    assert_eq!(t.app.notice.as_deref().map(|n| n.contains("Copy this program")), Some(true));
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
    assert!(t.screen(80, 20).contains("Cancel [Esc]"));
    // Pressed once too often.
    t.press(KeyCode::Enter);
    assert!(matches!(t.app.dialog, Some(Dialog::Connecting)));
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

// --- The list of servers ---

const SSH_CONFIG: &str = "Host web\n  HostName web.example.com\n  User deploy\nHost nas\nHost *\n";
const SERVERS: &str = "# mine\n[[servers]]\nid = \"customer\"\nhost = \"203.0.113.7\"\nport = 2222\nuser = \"ftpuser\"\n";

impl Test {
    /// Also returns tfm's configuration file and that of ssh.
    fn with_servers() -> (Test, PathBuf, PathBuf) {
        let mut t = Test::with_server(client());
        let (config, ssh) = (t.path("config.toml"), t.path("ssh_config"));
        fs::write(&config, SERVERS).unwrap();
        fs::write(&ssh, SSH_CONFIG).unwrap();
        t.app.configure(Some(config.clone()));
        t.app.remote.ssh_config = Some(ssh.clone());
        t.app.remote.resolve = Arc::new(|target, _| {
            Ok(Resolved {
                user: target.user.clone().unwrap_or("deploy".into()),
                host: target.host.clone(),
                port: target.port.unwrap_or(22),
                strict: false,
                keys: vec!["/k".into()],
                alias: None,
                attempts: 3,
                detaches: false,
            })
        });
        (t, config, ssh)
    }

    fn servers(&mut self) {
        self.press(KeyCode::F(2));
        self.press(KeyCode::Char('0'));
        assert!(matches!(self.app.dialog, Some(Dialog::Servers(_))));
    }

    fn field(&mut self, field: Field, text: &str) {
        for _ in 0..12 {
            let Some(Dialog::ServerForm(form)) = &self.app.dialog else { panic!("no form") };
            if form.focus == field {
                self.ctrl('y');
                return self.text(text);
            }
            self.press(KeyCode::Tab);
        }
        panic!("no field {field:?}");
    }

    fn problem(&self) -> String {
        let Some(Dialog::ServerForm(form)) = &self.app.dialog else { panic!("no form") };
        form.problem.clone().unwrap_or_default()
    }
}

fn password_key(user: &str, host: &str, port: u16) -> SecretKey {
    SecretKey::Password { user: user.into(), host: host.into(), port }
}

#[test]
fn places_lead_to_the_servers() {
    let (mut t, ..) = Test::with_servers();
    t.press(KeyCode::F(2));
    assert!(t.screen(80, 24).contains("0  SFTP servers"));
    let last = t.places().favorites.len() + t.places().volumes.len();
    t.focus(last);
    t.press(KeyCode::Enter);
    assert!(matches!(t.app.dialog, Some(Dialog::Servers(_))));
    // Back to where it came from.
    t.press(KeyCode::Esc);
    assert_eq!(t.places().focus, last);
    t.press(KeyCode::Esc);
    t.app.act(Action::Servers);
    t.press(KeyCode::Esc);
    assert!(t.app.dialog.is_none());
}

#[test]
fn lists_hosts_and_saved_servers() {
    let (mut t, ..) = Test::with_servers();
    t.servers();
    let screen = t.screen(90, 24);
    let line =
        |text: &str| screen.lines().find(|l| l.contains(text)).unwrap_or(&screen).to_string();
    assert!(screen.find("From ~/.ssh/config") < screen.find("Saved in tfm"), "{screen}");
    assert!(line("1  web").contains("deploy@web.example.com") && line("1  web").contains('●'));
    assert!(!line("2  nas").contains('●'), "{screen}");
    assert!(line("3  customer").contains("ftpuser@203.0.113.7:2222"), "{screen}");
}

#[test]
fn an_empty_list_says_so() {
    let (mut t, config, ssh) = Test::with_servers();
    fs::write(config, "").unwrap();
    fs::write(ssh, "").unwrap();
    t.app.files.remotes().disconnect("web");
    t.servers();
    assert!(t.screen(90, 24).contains("│ There are no servers yet."));
    t.press(KeyCode::Enter);
    t.press(KeyCode::F(4));
    assert!(matches!(t.app.dialog, Some(Dialog::Servers(_))));
}

#[test]
fn edits_a_host_without_touching_ssh_config() {
    let (mut t, config, ssh) = Test::with_servers();
    t.servers();
    t.press(KeyCode::Down);
    t.press(KeyCode::F(4));
    assert!(t.screen(90, 24).contains("from ~/.ssh/config"));
    t.field(Field::Name, "Backup");
    t.field(Field::Start, "/volume1/photos");
    t.press(KeyCode::Enter);
    let text = fs::read_to_string(&config).unwrap();
    let new = "\n[[servers]]\nhost = \"nas\"\nname = \"Backup\"\nstart = \"/volume1/photos\"\n";
    assert_eq!(text, format!("{SERVERS}{new}"));
    assert_eq!(fs::read_to_string(ssh).unwrap(), SSH_CONFIG);
    assert!(t.screen(90, 24).contains("2  Backup (nas)"));
    // Without settings, there is nothing to keep.
    t.ctrl('e');
    t.field(Field::Name, "");
    t.field(Field::Start, "");
    t.press(KeyCode::Enter);
    assert_eq!(fs::read_to_string(&config).unwrap(), SERVERS);
}

#[test]
fn the_start_folder_is_opened() {
    let (mut t, config, _) = Test::with_servers();
    let start = t.real("left");
    config::change_servers(&config, |all| {
        let start = Some(start.to_str().unwrap().into());
        all.push(config::Server { host: "web".into(), start, ..Default::default() });
    })
    .unwrap();
    t.app.key(KeyEvent::new(KeyCode::F(2), KeyModifiers::ALT));
    t.press(KeyCode::Char('0'));
    t.press(KeyCode::Char('1'));
    t.settle();
    assert_eq!((t.app.active, t.app.panel().path()), (1, t.web("left").as_path()));
    // Without one, it is the home folder, which for a program started here is this folder.
    config::change_servers(&config, |all| all.retain(|s| s.host != "web")).unwrap();
    let here = std::env::current_dir().unwrap().canonicalize().unwrap();
    let here = address::join("web", here.as_os_str().as_encoded_bytes()).unwrap();
    t.servers();
    t.press(KeyCode::Char('1'));
    t.settle();
    assert_eq!(t.app.panel().path(), here);
    // From the home folder.
    config::change_servers(&config, |all| {
        let start = Some("~/src".into());
        all.push(config::Server { host: "web".into(), start, ..Default::default() });
    })
    .unwrap();
    t.servers();
    t.press(KeyCode::Char('1'));
    t.settle();
    assert_eq!(t.app.panel().path(), here.join("src"));
}

#[test]
fn a_missing_start_folder_is_named() {
    let (mut t, config, _) = Test::with_servers();
    config::change_servers(&config, |all| {
        let start = Some("/no/such".into());
        all.push(config::Server { host: "web".into(), start, ..Default::default() });
    })
    .unwrap();
    t.servers();
    t.press(KeyCode::Char('1'));
    t.settle();
    let screen = t.screen(90, 24);
    assert!(screen.contains("sftp://web/no/such"), "{screen}");
}

#[test]
fn wrong_fields_are_reported() {
    let (mut t, config, _) = Test::with_servers();
    t.servers();
    t.press(KeyCode::Char('+'));
    t.press(KeyCode::Enter);
    assert!(t.problem().contains("host"));
    t.field(Field::Host, "example.com");
    for (field, wrong, right) in [
        (Field::Host, "-oProxyCommand=x", "example.com"),
        (Field::Host, "a b", "example.com"),
        (Field::Port, "0", ""),
        (Field::Port, "70000", ""),
        (Field::Port, "ssh", "22"),
        (Field::Start, "www", "/www"),
        (Field::Key, "/no/such/key", ""),
    ] {
        t.field(field, wrong);
        t.press(KeyCode::Enter);
        assert!(!t.problem().is_empty(), "{wrong}");
        t.field(field, right);
        assert!(t.problem().is_empty());
    }
    assert_eq!(fs::read_to_string(&config).unwrap(), SERVERS);
    t.press(KeyCode::Enter);
    assert!(matches!(t.app.dialog, Some(Dialog::Servers(_))));
}

#[test]
fn removing_a_server_removes_its_secrets() {
    let (mut t, config, _) = Test::with_servers();
    let store = Arc::new(MemoryStore::default());
    t.app.remote.vault = Vault::new(store.clone());
    let secret = Secret("x".into());
    store.set(&password_key("ftpuser", "203.0.113.7", 2222), &secret).unwrap();
    store.set(&password_key("other", "203.0.113.7", 2222), &secret).unwrap();
    store.set(&SecretKey::Passphrase { key: "/k".into() }, &secret).unwrap();
    t.servers();
    t.press(KeyCode::Up);
    t.press(KeyCode::F(8));
    assert!(t.screen(90, 24).contains("Remove customer and its saved password?"));
    // Enter alone removes nothing.
    t.press(KeyCode::Enter);
    assert_eq!(config::load(&config).unwrap().servers.len(), 1);
    t.ctrl('d');
    t.press(KeyCode::Char('r'));
    t.settle();
    assert!(config::load(&config).unwrap().servers.is_empty());
    assert_eq!(store.len(), 1);
    assert!(store.get(&password_key("other", "203.0.113.7", 2222)).unwrap().is_some());
}

#[test]
fn forgetting_and_changing_the_user_delete_the_password() {
    let (mut t, ..) = Test::with_servers();
    let store = Arc::new(MemoryStore::default());
    t.app.remote.vault = Vault::new(store.clone());
    let secret = Secret("x".into());
    store.set(&password_key("deploy", "web", 22), &secret).unwrap();
    store.set(&password_key("ftpuser", "203.0.113.7", 2222), &secret).unwrap();
    t.servers();
    t.press(KeyCode::F(4));
    while !matches!(&t.app.dialog, Some(Dialog::ServerForm(f)) if f.focus == Field::Forget) {
        t.press(KeyCode::Tab);
    }
    t.press(KeyCode::Char(' '));
    assert_eq!(store.len(), 2);
    t.press(KeyCode::Tab);
    t.press(KeyCode::Enter);
    t.settle();
    assert_eq!(store.len(), 1);
    t.press(KeyCode::Up);
    t.press(KeyCode::F(4));
    t.field(Field::User, "me");
    t.press(KeyCode::Enter);
    t.settle();
    assert_eq!(store.len(), 0);
}

#[test]
fn a_new_server_connects() {
    let (mut t, config, _) = Test::with_servers();
    let seen = Arc::new(Mutex::new(None));
    let target = seen.clone();
    t.app.remote.connect = Arc::new(move |to, _, _| {
        *target.lock().unwrap() = Some(to.clone());
        Ok(connection("example.com", client()))
    });
    t.servers();
    t.press(KeyCode::Char('+'));
    t.field(Field::Name, "My server");
    t.field(Field::Host, "example.com");
    t.field(Field::Port, "2022");
    t.field(Field::User, "me");
    let start = t.real("left");
    t.field(Field::Start, start.to_str().unwrap());
    t.screen(90, 24);
    t.click_text("Connect");
    t.settle();
    assert_eq!(
        t.app.panel().path(),
        address::join("my-server", start.as_os_str().as_encoded_bytes()).unwrap()
    );
    let seen = seen.lock().unwrap().clone().unwrap();
    assert_eq!((&*seen.name, &*seen.host, seen.port), ("my-server", "example.com", Some(2022)));
    assert_eq!(seen.user.as_deref(), Some("me"));
    assert_eq!(config::load(&config).unwrap().servers[1].id.as_deref(), Some("my-server"));
}

#[test]
fn disconnecting_keeps_the_panel() {
    let (mut t, ..) = Test::with_servers();
    t.go(&t.web("left"));
    t.servers();
    // It starts on the panel's server.
    t.press(KeyCode::Char('-'));
    assert!(!t.screen(90, 24).contains('●'));
    t.press(KeyCode::Esc);
    t.press(KeyCode::Esc);
    assert_eq!(t.names(), ["..", "sub", "one.txt", "two.rs"]);
    assert!(t.screen(300, 12).contains("(disconnected)"));
}

#[test]
fn a_server_from_cd_can_be_disconnected_and_saved() {
    let (mut t, config, _) = Test::with_servers();
    let name = "me@192.0.2.1";
    t.app.files.remotes().insert(name, connection("192.0.2.1", client()));
    let folder = address::join(name, t.real("left").as_os_str().as_encoded_bytes()).unwrap();
    t.go(&folder);
    t.servers();
    let screen = t.screen(90, 24);
    assert!(screen.contains("├─ Connected ─") && screen.contains("4  me@192.0.2.1"), "{screen}");
    // The list starts there. Disconnecting removes the row, but not the panel's list.
    t.press(KeyCode::Char('-'));
    assert!(!t.screen(90, 24).contains("├─ Connected ─"));
    assert!(!t.app.files.remotes().is_connected(name));
    t.press(KeyCode::Esc);
    t.press(KeyCode::Esc);
    assert!(t.screen(300, 12).contains("(disconnected)"));

    // Saved, it keeps its name in paths, so that favorites still work.
    t.app.files.remotes().insert(name, connection("192.0.2.1", client()));
    t.servers();
    t.press(KeyCode::F(4));
    t.field(Field::Name, "Mine");
    t.press(KeyCode::Enter);
    let screen = t.screen(90, 24);
    assert!(!screen.contains("├─ Connected ─") && screen.contains("4  Mine"), "{screen}");
    let saved = config::load(&config).unwrap().servers.pop().unwrap();
    assert_eq!(
        (saved.address(), &*saved.host, saved.user.as_deref()),
        (name, "192.0.2.1", Some("me"))
    );
}

#[test]
fn a_server_from_cd_can_be_forgotten() {
    let (mut t, config, _) = Test::with_servers();
    let store = Arc::new(MemoryStore::default());
    t.app.remote.vault = Vault::new(store.clone());
    store.set(&password_key("me", "192.0.2.1", 22), &Secret("x".into())).unwrap();
    t.app.files.remotes().insert("me@192.0.2.1", connection("192.0.2.1", client()));
    t.servers();
    t.press(KeyCode::Up);
    t.press(KeyCode::F(8));
    assert!(
        t.screen(90, 24).contains("Disconnect from me@192.0.2.1 and forget its saved password?")
    );
    t.press(KeyCode::Char('f'));
    t.settle();
    assert_eq!(store.len(), 0);
    assert!(!t.app.files.remotes().is_connected("me@192.0.2.1"));
    assert_eq!(fs::read_to_string(config).unwrap(), SERVERS);
}

#[test]
fn the_disconnect_command() {
    let mut t = Test::with_server(client());
    t.app.act(Action::Disconnect);
    assert!(t.app.notice.as_ref().unwrap().contains("doesn't show a server"));
    t.go(&t.web("left"));
    t.app.act(Action::Disconnect);
    assert_eq!(t.app.notice.as_deref(), Some("Disconnected from web"));
    assert!(!t.app.files.remotes().is_connected("web"));
    assert_eq!(t.names(), ["..", "sub", "one.txt", "two.rs"]);
    t.app.act(Action::Disconnect);
    assert_eq!(t.app.notice.as_deref(), Some("Not connected to web"));
}

#[test]
fn a_connected_server_offers_to_be_saved() {
    let (mut t, config, _) = Test::with_servers();
    let name = "me@192.0.2.1";
    t.app.files.remotes().insert(name, connection("192.0.2.1", client()));
    t.servers();
    assert!(t.screen(100, 20).contains("F4 Edit"));
    t.press(KeyCode::Up);
    let screen = t.screen(100, 20);
    assert!(screen.contains("F4 Save in tfm") && screen.contains("F8 Forget"), "{screen}");
    t.click_text("F4 Save in tfm");
    let screen = t.screen(100, 20);
    assert!(screen.contains("Save server") && screen.contains("192.0.2.1"), "{screen}");
    // Nothing has to be filled in.
    t.press(KeyCode::Enter);
    assert_eq!(t.app.notice.as_deref(), Some("Saved me@192.0.2.1 in tfm"));
    assert_eq!(config::load(&config).unwrap().servers[1].address(), name);
    let screen = t.screen(100, 20);
    assert!(!screen.contains("├─ Connected ─") && screen.contains("F4 Edit"), "{screen}");
    assert!(t.app.files.remotes().is_connected(name));
}

#[test]
fn the_key_of_a_server_on_the_way_has_its_name() {
    let text = "The authenticity of host 'jump.example (192.0.2.7)' can't be established.\n\
        ED25519 key fingerprint is: SHA256:abc\n\
        Are you sure you want to continue connecting (yes/no/[fingerprint])? ";
    let prompt = tfm_core::sftp::prompt::parse(text, "pavel", "web");
    let mut t = Test::with_server(client());
    t.app.files.remotes().disconnect("web");
    t.app.remote.connect = asking(vec![(prompt, text, "yes")]);
    t.text("cd sftp://web/");
    t.press(KeyCode::Enter);
    t.settle();
    let screen = t.screen(100, 24);
    assert!(screen.contains("jump.example") && screen.contains("on the way to web"), "{screen}");
}

#[test]
fn quitting_does_not_wait_for_a_silent_server() {
    let (sender, reading) = std::sync::mpsc::channel();
    let mut t = Test::with_server(client_through(true, move |kind, _| {
        if kind == READ {
            let _ = sender.send(());
            std::thread::sleep(Duration::from_secs(4));
        }
        Fate::Pass
    }));
    let (sources, to) = (vec![t.web("left/one.txt")], Destination::Into(t.path("right")));
    t.app.start_job(Request { kind: OpKind::Copy, sources, destination: Some(to) }, None);
    reading.recv().unwrap();
    let start = Instant::now();
    t.app.finish(Duration::from_millis(200));
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
}

#[test]
fn keeping_a_server_goes_back_to_the_list() {
    let (mut t, config, _) = Test::with_servers();
    for key in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char('c')] {
        t.servers();
        t.press(KeyCode::Up);
        t.press(KeyCode::F(8));
        assert!(t.screen(90, 24).contains("Remove customer"), "{key:?}");
        t.press(key);
        // On the same server, and Esc still leads to Places from there.
        match &t.app.dialog {
            Some(Dialog::Servers(s)) => {
                assert_eq!(s.rows[s.focus].server.title(), "customer", "{key:?}");
            }
            _ => panic!("{key:?}: the list is closed"),
        }
        t.press(KeyCode::Esc);
        assert!(matches!(t.app.dialog, Some(Dialog::Places(_))), "{key:?}");
        t.press(KeyCode::Esc);
    }
    assert_eq!(config::load(&config).unwrap().servers.len(), 1);
}

#[test]
fn shift_f5_creates_links_on_one_server_only() {
    let mut t = Test::on_server(client());
    t.on("one.txt");
    // The other panel is on this computer.
    t.shift_f(5);
    assert!(t.link().problem.as_ref().unwrap().contains("same computer"));
    t.press(KeyCode::Enter);
    assert!(t.link().problem.is_some() && t.app.jobs.is_empty());
    t.press(KeyCode::Esc);

    t.press(KeyCode::Tab);
    t.go(&t.web("right"));
    t.press(KeyCode::Tab);
    t.shift_f(5);
    assert_eq!(t.link().place.text(), address::show(&t.web("right/one.txt")));
    assert!(t.link().problem.is_none());
    t.press(KeyCode::Enter);
    t.finish();
    assert_eq!(fs::read_link(t.path("right/one.txt")).unwrap(), t.real("left/one.txt"));
    assert!(t.app.panels[1].panel.entries().any(|e| e.name == "one.txt"));
}
