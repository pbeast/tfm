//! Connecting, with this program itself as ssh and as the program that ssh asks. The name of the
//! server says what the fake ssh does, and the key file where it leaves its notes.

use std::io::{self, Read, Write, stdin, stdout};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tfm_core::ops::Secret;
use tfm_core::sftp::Connection;
use tfm_core::sftp::askpass;
use tfm_core::sftp::prompt::Prompt;
use tfm_core::sftp::ssh::{Ask, Programs, Target, connect};

const HOST_QUESTION: &str = "The authenticity of host 'web (127.0.0.1)' can't be established.\n\
    ED25519 key fingerprint is: SHA256:abc\n\
    Are you sure you want to continue connecting (yes/no/[fingerprint])? ";
const PASSWORD_QUESTION: &str = "pavel@127.0.0.1's password: ";
const PASSWORD: &str = "correct horse";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-G" || a == "-s") {
        return fake_ssh(&args);
    }
    if let Some(code) = askpass::answer_if_asked() {
        return code;
    }
    let cases: &[(&str, fn())] = &[
        ("asks_and_connects", asks_and_connects),
        ("asks_again_after_a_wrong_password", asks_again_after_a_wrong_password),
        ("cancelling_ends_ssh", cancelling_ends_ssh),
        ("the_cancel_flag_works_while_ssh_is_silent", the_cancel_flag_works_while_ssh_is_silent),
        ("a_changed_key_is_explained", a_changed_key_is_explained),
        ("other_errors_are_shown_as_ssh_wrote_them", other_errors_are_shown_as_ssh_wrote_them),
        ("a_wrong_token_gets_no_answer", a_wrong_token_gets_no_answer),
        ("secrets_are_not_in_arguments_or_environment", secrets_stay_out_of_sight),
        ("an_interrupt_for_our_group_does_not_reach_ssh", ssh_has_its_own_group),
        ("a_missing_ssh_is_explained", a_missing_ssh_is_explained),
        ("ssh_stays_in_the_foreground", ssh_stays_in_the_foreground),
    ];
    let threads: Vec<_> =
        cases.iter().map(|(name, case)| (name, std::thread::spawn(*case))).collect();
    let mut failed = 0;
    for (name, thread) in threads {
        let ok = thread.join().is_ok();
        println!("test {name} ... {}", if ok { "ok" } else { "FAILED" });
        failed += usize::from(!ok);
    }
    let result = if failed == 0 { "ok" } else { "FAILED" };
    println!("\ntest result: {result}. {} passed; {failed} failed;", cases.len() - failed);
    ExitCode::from(u8::from(failed > 0))
}

// --- The fake ssh ---

/// Asks as ssh does. `None` if the program that is asked gives no answer.
fn ask(question: &str) -> Option<String> {
    ask_with(question, &std::env::var("TFM_ASKPASS").unwrap())
}

fn ask_with(question: &str, channel: &str) -> Option<String> {
    let program = std::env::var_os("SSH_ASKPASS").unwrap();
    assert_eq!(std::env::var("SSH_ASKPASS_REQUIRE").unwrap(), "force");
    let mut command = Command::new(program);
    command.arg(question).env("TFM_ASKPASS", channel).stderr(Stdio::inherit());
    let out = command.output().unwrap();
    out.status.success().then(|| String::from_utf8(out.stdout).unwrap().trim_end().to_string())
}

fn fake_ssh(args: &[String]) -> ExitCode {
    let after = |option: &str| args.iter().position(|a| a == option).map(|i| args[i + 1].as_str());
    let host = after("--").unwrap();
    if args.iter().any(|a| a == "-G") {
        println!("host {host}\nuser pavel\nhostname 127.0.0.1\nport 4504");
        println!("stricthostkeychecking ask\nidentityfile ~/.ssh/id_rsa");
        if host == "background" {
            println!("forkafterauthentication yes\nstdinnull no");
        }
        return ExitCode::SUCCESS;
    }
    let mut notes = format!("pid {}\n", std::process::id());
    #[cfg(unix)]
    // SAFETY: only reads the number of the group.
    notes.push_str(&format!("group {}\n", unsafe { libc::getpgid(0) }));
    notes.push_str(&format!("{args:?}\n{:?}\n", std::env::vars_os().collect::<Vec<_>>()));
    std::fs::write(after("-i").unwrap(), notes).unwrap();

    match host {
        "silent" => std::thread::sleep(Duration::from_secs(60)),
        "changed" => {
            eprint!(
                "@@@@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n\
                 The fingerprint for the ED25519 key sent by the remote host is\nSHA256:new+key.\n\
                 Host key for [127.0.0.1]:4504 has changed and you have requested strict checking.\n\
                 Host key verification failed.\n"
            );
            return ExitCode::from(255);
        }
        "refused" => {
            eprintln!("ssh: connect to host 127.0.0.1 port 4504: Connection\x1b[2J refused");
            return ExitCode::from(255);
        }
        "wrong-token" => {
            let channel = std::env::var("TFM_ASKPASS").unwrap();
            let last = if channel.ends_with('0') { "1" } else { "0" };
            let wrong = format!("{}{last}", &channel[..channel.len() - 1]);
            if ask_with("wrong", &wrong).is_some() {
                return ExitCode::from(1);
            }
        }
        _ => {
            if ask(HOST_QUESTION).as_deref() != Some("yes") {
                return ExitCode::from(255);
            }
        }
    }
    if !(0..3).any(|_| ask(PASSWORD_QUESTION).as_deref() == Some(PASSWORD)) {
        eprintln!("Permission denied (password).");
        return ExitCode::from(255);
    }
    let mut hello = [0; 9];
    stdin().read_exact(&mut hello).unwrap();
    stdout().write_all(&[0, 0, 0, 5, 2, 0, 0, 0, 3]).unwrap();
    stdout().flush().unwrap();
    let _ = io::copy(&mut stdin(), &mut io::sink());
    ExitCode::SUCCESS
}

// --- The tests ---

struct Try {
    dir: tempfile::TempDir,
    asked: Vec<Ask>,
    result: io::Result<Connection>,
}

impl Try {
    /// Connects, answering ssh's questions in order. Without an answer left, it cancels.
    fn new(server: &str, answers: &[&str]) -> Try {
        let dir = tempfile::tempdir().unwrap();
        let mut answers = answers.iter();
        let mut asked = Vec::new();
        let result = connect(
            &programs(),
            &target(server, dir.path().join("notes")),
            &mut |ask| {
                asked.push(ask);
                answers.next().map(|a| Secret(a.to_string()))
            },
            &AtomicBool::new(false),
        );
        Try { dir, asked, result }
    }

    fn notes(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("notes")).unwrap()
    }

    fn error(&self) -> String {
        self.result.as_ref().err().expect("connected").to_string()
    }
}

fn programs() -> Programs {
    let me = std::env::current_exe().unwrap();
    Programs { ssh: me.clone(), askpass: me }
}

fn target(server: &str, key: PathBuf) -> Target {
    Target { name: server.into(), host: server.into(), user: None, port: None, key: Some(key) }
}

fn asks_and_connects() {
    let t = Try::new("web", &["yes", PASSWORD]);
    let connection = t.result.as_ref().unwrap();
    assert!(!connection.client().is_closed());
    let resolved = connection.resolved();
    assert_eq!((&*resolved.user, &*resolved.host, resolved.port), ("pavel", "127.0.0.1", 4504));
    assert_eq!(t.asked.len(), 2);
    assert_eq!(t.asked[0].text, HOST_QUESTION);
    assert!(
        matches!(&t.asked[0].prompt, Prompt::HostKey { fingerprint, .. } if fingerprint == "SHA256:abc")
    );
    assert_eq!((&*t.asked[1].text, &t.asked[1].prompt), (PASSWORD_QUESTION, &Prompt::Password));
}

fn asks_again_after_a_wrong_password() {
    let t = Try::new("web", &["yes", "wrong", PASSWORD]);
    assert!(t.result.is_ok());
    assert_eq!(t.asked.len(), 3);
    let t = Try::new("web", &["yes", "a", "b", "c"]);
    assert_eq!(t.error(), "Permission denied (password).");
}

fn is_running(notes: &str) -> bool {
    let pid = notes.lines().find_map(|l| l.strip_prefix("pid ")).unwrap();
    #[cfg(unix)]
    // SAFETY: signal 0 only asks whether the process exists.
    return unsafe { libc::kill(pid.parse().unwrap(), 0) } == 0;
    #[cfg(windows)]
    {
        let filter = format!("PID eq {pid}");
        let out = Command::new("tasklist").args(["/NH", "/FI", &filter]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(pid)
    }
}

fn cancelling_ends_ssh() {
    let start = Instant::now();
    let t = Try::new("web", &["yes"]);
    assert_eq!(t.result.as_ref().err().unwrap().kind(), io::ErrorKind::Interrupted);
    assert!(start.elapsed() < Duration::from_secs(10));
    assert!(!is_running(&t.notes()));

    let t = Try::new("web", &["yes", PASSWORD]);
    assert!(is_running(&t.notes()));
    let notes = t.notes();
    drop(t);
    assert!(!is_running(&notes));
}

fn the_cancel_flag_works_while_ssh_is_silent() {
    let dir = tempfile::tempdir().unwrap();
    let notes = dir.path().join("notes");
    let cancel = Arc::new(AtomicBool::new(false));
    let done = Arc::new(Mutex::new(None));
    let thread = {
        let (cancel, done, notes) = (cancel.clone(), done.clone(), notes.clone());
        std::thread::spawn(move || {
            let kind = connect(&programs(), &target("silent", notes), &mut |_| None, &cancel)
                .err()
                .map(|e| e.kind());
            *done.lock().unwrap() = Some(Instant::now());
            kind
        })
    };
    let start = Instant::now();
    while !std::fs::read_to_string(&notes).is_ok_and(|n| n.ends_with('\n')) {
        assert!(start.elapsed() < Duration::from_secs(20), "ssh doesn't start");
        std::thread::sleep(Duration::from_millis(5));
    }
    let cancelled = Instant::now();
    cancel.store(true, Ordering::Relaxed);
    assert_eq!(thread.join().unwrap(), Some(io::ErrorKind::Interrupted));
    assert!(done.lock().unwrap().unwrap() - cancelled < Duration::from_secs(2));
}

fn a_changed_key_is_explained() {
    let t = Try::new("changed", &[]);
    let error = t.error();
    assert!(error.contains("The server's key has changed."), "{error}");
    assert!(error.contains("SHA256:new+key\n"), "{error}");
    assert!(error.contains("ssh-keygen -R \"[127.0.0.1]:4504\""), "{error}");
    assert!(t.asked.is_empty());
}

fn other_errors_are_shown_as_ssh_wrote_them() {
    let error = Try::new("refused", &[]).error();
    let expected = "ssh: connect to host 127.0.0.1 port 4504: Connection\u{fffd}[2J refused";
    assert_eq!(error, expected);
}

fn a_wrong_token_gets_no_answer() {
    let t = Try::new("wrong-token", &[PASSWORD]);
    assert!(t.result.is_ok());
    assert_eq!(t.asked.len(), 1);
}

fn secrets_stay_out_of_sight() {
    let t = Try::new("web", &["yes", PASSWORD]);
    assert!(t.result.is_ok() && !t.notes().contains(PASSWORD));
    assert!(!format!("{:?}", Secret(PASSWORD.into())).contains(PASSWORD));
}

fn ssh_has_its_own_group() {
    #[cfg(unix)]
    {
        let t = Try::new("web", &["yes", PASSWORD]);
        // SAFETY: only reads the number of the group.
        let ours = format!("group {}\n", unsafe { libc::getpgid(0) });
        assert!(t.notes().contains("group ") && !t.notes().contains(&ours));
    }
}

fn ssh_stays_in_the_foreground() {
    let setting = "ForkAfterAuthentication=no";
    let t = Try::new("background", &["yes", PASSWORD]);
    assert!(t.result.is_ok() && t.notes().contains(setting));
    // Older versions don't know the setting, so they must not get it.
    let t = Try::new("web", &["yes", PASSWORD]);
    assert!(t.result.is_ok() && !t.notes().contains(setting));
}

fn a_missing_ssh_is_explained() {
    let programs = Programs { ssh: "/none/ssh".into(), ..programs() };
    let target = target("web", "x".into());
    let e = connect(&programs, &target, &mut |_| None, &AtomicBool::new(false)).err().unwrap();
    assert!(e.to_string().contains("OpenSSH"), "{e}");
}
