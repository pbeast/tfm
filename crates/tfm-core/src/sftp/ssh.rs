//! Starting the system's ssh, so that a server works in tfm as it does in the terminal: with the
//! user's own configuration, agent and known servers.

use super::Connection;
use super::address::is_server_name;
use super::askpass::{self, Channel};
use super::client::Client;
use super::prompt::{self, Prompt};
use crate::ops::Secret;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

const WINDOWS_HELP: &str = "https://github.com/pbeast/tfm/blob/master/docs/windows-sftp.md";

#[derive(Debug, Clone)]
pub struct Programs {
    pub ssh: PathBuf,
    /// What ssh starts to ask something: tfm itself.
    pub askpass: PathBuf,
}

impl Default for Programs {
    fn default() -> Programs {
        Programs { ssh: "ssh".into(), askpass: std::env::current_exe().unwrap_or("tfm".into()) }
    }
}

/// A server to connect to. What is `None` is up to the user's ssh configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The name in tfm's paths.
    pub name: String,
    /// What ssh gets: a name from its configuration, or an address.
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub key: Option<PathBuf>,
}

/// What ssh makes of a [`Target`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub user: String,
    pub host: String,
    pub port: u16,
    /// Whether the user's configuration refuses unknown servers without asking.
    pub strict: bool,
    /// The key files that ssh may use.
    pub keys: Vec<String>,
    /// The name of the server in ssh's questions, if that isn't `host`.
    pub alias: Option<String>,
    /// How often ssh asks for a password or a passphrase before it tries something else.
    pub attempts: usize,
    /// Whether the user's configuration sends ssh to the background, away from tfm.
    pub detaches: bool,
}

/// A question of ssh for the user.
#[derive(Debug, Clone)]
pub struct Ask {
    pub text: String,
    pub prompt: Prompt,
    pub resolved: Resolved,
}

/// The options for ssh before the server's name.
pub fn options(target: &Target, strict: bool) -> Vec<OsString> {
    // The user's configuration is for the terminal, and some of it would break this or do things
    // that nobody expects from a file manager.
    let mut settings = vec![
        "BatchMode=no",
        "RemoteCommand=none",
        "RequestTTY=no",
        "ClearAllForwardings=yes",
        "ForwardAgent=no",
        "PermitLocalCommand=no",
        "ControlMaster=no",
        // Not a connection of the terminal either, which would end with it.
        "ControlPath=none",
        "LogLevel=ERROR",
        "ConnectTimeout=15",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
    ];
    if !strict {
        // Also if the user has turned the question off for the terminal.
        settings.push("StrictHostKeyChecking=ask");
    }
    let mut options: Vec<OsString> = Vec::new();
    for setting in settings {
        options.extend(["-o".into(), setting.into()]);
    }
    if let Some(user) = &target.user {
        options.extend(["-l".into(), user.into()]);
    }
    if let Some(port) = target.port {
        options.extend(["-p".into(), port.to_string().into()]);
    }
    if let Some(key) = &target.key {
        options.extend(["-i".into(), key.into(), "-o".into(), "IdentitiesOnly=yes".into()]);
    }
    options
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Cancelled.")
}

fn start(command: &mut Command) -> io::Result<Child> {
    // In a group of its own, because Ctrl+C for a command that the user runs isn't meant for it.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let flags = CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
        std::os::windows::process::CommandExt::creation_flags(command, flags);
    }
    command.spawn().map_err(|e| match e.kind() {
        io::ErrorKind::NotFound if cfg!(windows) => {
            io::Error::new(e.kind(), format!("tfm needs the OpenSSH client. See {WINDOWS_HELP}"))
        }
        io::ErrorKind::NotFound => {
            io::Error::new(e.kind(), "tfm needs the program ssh (OpenSSH), but it wasn't found.")
        }
        _ => e,
    })
}

/// Ends a process when dropped.
pub(super) struct Running(Child);

impl Running {
    fn status(&mut self) -> Option<ExitStatus> {
        self.0.try_wait().ok().flatten()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The end of what ssh writes about errors.
struct Messages {
    text: Arc<Mutex<Vec<u8>>>,
    ended: Receiver<()>,
}

impl Messages {
    const KEPT: usize = 4096;

    fn read(mut from: ChildStderr) -> Messages {
        let text = Arc::new(Mutex::new(Vec::new()));
        let (sender, ended) = mpsc::channel();
        let kept = text.clone();
        thread::spawn(move || {
            let mut buf = [0; 1024];
            while let Ok(n @ 1..) = from.read(&mut buf) {
                let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                kept.extend(&buf[..n]);
                let extra = kept.len().saturating_sub(Messages::KEPT);
                kept.drain(..extra);
            }
            let _ = sender.send(());
        });
        Messages { text, ended }
    }

    /// Everything until now. Waits only shortly for more, because a program that ssh has started
    /// may still have it open.
    fn text(&self) -> String {
        let _ = self.ended.recv_timeout(Duration::from_millis(200));
        String::from_utf8_lossy(&self.text.lock().unwrap_or_else(PoisonError::into_inner)).into()
    }
}

/// What the user's ssh configuration makes of a server. Doesn't connect.
pub fn resolve(programs: &Programs, target: &Target, cancel: &AtomicBool) -> io::Result<Resolved> {
    let mut command = Command::new(&programs.ssh);
    // With the command, or else ssh refuses a configuration that sends it to the background.
    command.arg("-G").args(options(target, true)).args(["-s", "--", &target.host, "sftp"]);
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = start(&mut command)?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let mut ssh = Running(child);
    let messages = stderr.map(Messages::read);
    let (sender, output) = mpsc::channel();
    thread::spawn(move || {
        let mut text = Vec::new();
        let read = stdout.map(|mut s| s.read_to_end(&mut text));
        let _ = sender.send(read.is_some_and(|r| r.is_ok()).then_some(text));
    });
    // The configuration may run commands, which can take any time.
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        if ssh.status().is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let text = output.recv_timeout(Duration::from_secs(1)).ok().flatten().unwrap_or_default();
    parse_resolved(&String::from_utf8_lossy(&text)).ok_or_else(|| {
        let text = messages.map(|m| m.text()).unwrap_or_default();
        io::Error::other(explain(&text))
    })
}

fn parse_resolved(text: &str) -> Option<Resolved> {
    let value = |key: &str| {
        text.lines().find_map(|line| line.split_once(' ').filter(|(k, _)| *k == key)).map(|x| x.1)
    };
    let set = |key| matches!(value(key), Some("yes" | "true"));
    // A server on the way may have the same alias. Its question would look the same, so it would get
    // the saved password of this one.
    let direct =
        ["proxyjump", "proxycommand"].iter().all(|k| matches!(value(k), None | Some("none")));
    let alias = value("hostkeyalias").filter(|alias| !matches!(*alias, "" | "none"));
    Some(Resolved {
        user: value("user")?.into(),
        host: value("hostname")?.into(),
        port: value("port")?.parse().ok()?,
        strict: set("stricthostkeychecking"),
        alias: alias.map(|alias| if direct { alias.into() } else { String::new() }),
        attempts: value("numberofpasswordprompts").and_then(|n| n.parse().ok()).unwrap_or(3),
        detaches: set("forkafterauthentication") || set("stdinnull"),
        keys: text
            .lines()
            .filter_map(|l| l.strip_prefix("identityfile "))
            .map(Into::into)
            .collect(),
    })
}

/// Connects and signs in. `ask` answers ssh's questions, and gives up with `None`.
pub fn connect(
    programs: &Programs,
    target: &Target,
    ask: &mut dyn FnMut(Ask) -> Option<Secret>,
    cancel: &AtomicBool,
) -> io::Result<Connection> {
    if !is_server_name(&target.host) {
        let text = "This can't be the name of a server.";
        return Err(io::Error::new(io::ErrorKind::InvalidInput, text));
    }
    let resolved = resolve(programs, target, cancel)?;
    let channel = Channel::new()?;
    let mut command = Command::new(&programs.ssh);
    command.args(options(target, resolved.strict));
    if resolved.detaches {
        // Only then, because OpenSSH before 8.7 doesn't know these settings.
        command.args(["-o", "ForkAfterAuthentication=no", "-o", "StdinNull=no"]);
    }
    command.args(["-s", "--", &target.host, "sftp"]);
    command.env("SSH_ASKPASS", &programs.askpass).env("SSH_ASKPASS_REQUIRE", "force");
    command.env(askpass::VARIABLE, channel.variable()?);
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = start(&mut command)?;
    let streams = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let ssh = Running(child);
    let (Some(output), Some(input), Some(errors)) = streams else {
        return Err(io::Error::other("ssh has no input or output."));
    };
    let messages = Messages::read(errors);
    let (sender, greeted) = mpsc::channel();
    thread::spawn(move || sender.send(Client::start(Box::new(input), Box::new(output))));
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        if let Some(question) = channel.poll() {
            let text = question.text.clone();
            let host = resolved.alias.as_deref().unwrap_or(&resolved.host);
            let prompt = prompt::parse(&text, &resolved.user, host);
            match ask(Ask { text, prompt, resolved: resolved.clone() }) {
                Some(answer) => question.answer(&answer),
                None => return Err(cancelled()),
            }
            continue;
        }
        match greeted.try_recv() {
            Ok(Ok(client)) => return Ok(Connection::new(client, resolved, Some(ssh))),
            Ok(Err(e)) => {
                let text = messages.text();
                let known = e.kind() == io::ErrorKind::ConnectionAborted && !text.trim().is_empty();
                return Err(if known { io::Error::other(explain(&text)) } else { e });
            }
            Err(TryRecvError::Disconnected) => return Err(io::Error::other("Connecting failed.")),
            Err(TryRecvError::Empty) => thread::sleep(Duration::from_millis(5)),
        }
    }
}

/// Turns what ssh writes into an error message.
fn explain(text: &str) -> String {
    let safe = |c: char| if c.is_control() && c != '\n' { '\u{fffd}' } else { c };
    let text = text.replace("\r\n", "\n");
    if !text.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        let text: String = text.trim().chars().map(safe).collect();
        return if text.is_empty() { "ssh ended without saying why.".into() } else { text };
    }
    let mut message = "The server's key has changed. This can mean that someone intercepts the \
        connection, or that the server was set up again."
        .to_string();
    let fingerprint =
        text.lines().find(|l| l.starts_with("SHA256:")).map(|l| l.trim_end_matches('.'));
    if let Some(fingerprint) = fingerprint {
        message.push_str("\n\nNew fingerprint: ");
        message.extend(fingerprint.chars().map(safe));
    }
    let host =
        text.lines().find_map(|l| l.strip_prefix("Host key for ")?.split_once(" has changed"));
    // It goes into a command, so only what can be in a server's address.
    let plain = |c: char| c.is_ascii_alphanumeric() || "[]:.-_".contains(c);
    if let Some((host, _)) = host
        && host.chars().all(plain)
    {
        message.push_str("\n\nIf you trust it, remove the old key with:\n");
        message.push_str(&format!("ssh-keygen -R \"{host}\""));
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target {
        Target {
            name: "web".into(),
            host: "example".into(),
            user: Some("deploy".into()),
            port: Some(2222),
            key: Some("/k/id".into()),
        }
    }

    #[test]
    fn options_override_what_would_break_sftp() {
        let always = "-o BatchMode=no -o RemoteCommand=none -o RequestTTY=no \
            -o ClearAllForwardings=yes -o ForwardAgent=no -o PermitLocalCommand=no \
            -o ControlMaster=no -o ControlPath=none -o LogLevel=ERROR -o ConnectTimeout=15 \
            -o ServerAliveInterval=15 \
            -o ServerAliveCountMax=3";
        let own = "-l deploy -p 2222 -i /k/id -o IdentitiesOnly=yes";
        let text = |strict| {
            let all = options(&target(), strict);
            all.iter().map(|o| o.to_str().unwrap()).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(text(true), format!("{always} {own}"));
        assert_eq!(text(false), format!("{always} -o StrictHostKeyChecking=ask {own}"));
    }

    #[cfg(unix)]
    #[test]
    fn the_real_ssh_lets_them_win_over_the_users_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let text = "Host *\n RemoteCommand top\n LocalForward 8080 localhost:80\n BatchMode yes\n \
            StrictHostKeyChecking no\n ControlMaster auto\n ControlPath /tmp/x-%C\n ForwardAgent yes\n LogLevel QUIET\n";
        std::fs::write(&config, text).unwrap();
        // ssh ignores a key file that doesn't exist.
        let key = config.clone();
        let target = Target { key: Some(key.clone()), ..target() };
        let mut ssh = Command::new("ssh");
        ssh.arg("-G").arg("-F").arg(&config).args(options(&target, false)).args(["--", "example"]);
        let out = String::from_utf8(ssh.output().unwrap().stdout).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        let key = format!("identityfile {}", key.display());
        for wanted in ["batchmode no", "user deploy", "port 2222", &key] {
            assert!(lines.contains(&wanted), "{wanted}");
        }
        let is = |key: &str, values: &[&str]| {
            let line = lines.iter().find_map(|l| l.strip_prefix(key)).unwrap_or(" ");
            assert!(values.contains(&&line[1..]), "{key}{line}");
        };
        is("stricthostkeychecking", &["ask"]);
        is("controlmaster", &["no", "false"]);
        is("controlpath", &["none", ""]);
        is("forwardagent", &["no"]);
        is("loglevel", &["ERROR"]);
        is("remotecommand", &["none", ""]);
        is("clearallforwardings", &["yes"]);
    }

    #[test]
    fn reads_what_ssh_would_do() {
        let text = "host x\nuser a b\nhostname Web.example\nport 22\nidentityfile ~/a b\nstricthostkeychecking true\n";
        let resolved = parse_resolved(text).unwrap();
        let expected = Resolved {
            user: "a b".into(),
            host: "Web.example".into(),
            port: 22,
            strict: true,
            keys: vec!["~/a b".into()],
            alias: None,
            attempts: 3,
            detaches: false,
        };
        assert_eq!(resolved, expected);
        assert!(!parse_resolved("user a\nhostname b\nport 1\n").unwrap().strict);
        assert!(parse_resolved("user a\n").is_none());
    }

    #[test]
    fn an_alias_is_in_the_questions() {
        let alias = |more: &str| {
            let text = format!("user a\nhostname b\nport 1\nhostkeyalias web\n{more}");
            parse_resolved(&text).unwrap().alias
        };
        assert_eq!(alias("").as_deref(), Some("web"));
        assert_eq!(alias("proxyjump none\n").as_deref(), Some("web"));
        // No question is taken for this server's.
        for on_the_way in ["proxyjump j\n", "proxycommand ssh j -W %h:%p\n"] {
            assert_eq!(alias(on_the_way).as_deref(), Some(""));
        }
        let ask = |host| prompt::parse("a@web's password: ", "a", host);
        assert_eq!((ask("web"), ask("")), (Prompt::Password, Prompt::Other));
    }

    #[cfg(unix)]
    #[test]
    fn the_real_ssh_stays_in_the_foreground() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let about = |text: &str| {
            std::fs::write(&config, format!("Host *\n{text}")).unwrap();
            // A program that is `ssh` with this configuration.
            let ssh = dir.path().join("ssh");
            let script = format!("#!/bin/sh\nexec ssh -F '{}' \"$@\"\n", config.display());
            std::fs::write(&ssh, script).unwrap();
            Command::new("chmod").arg("700").arg(&ssh).status().unwrap();
            let programs = Programs { ssh, ..Programs::default() };
            resolve(&programs, &target(), &AtomicBool::new(false)).unwrap()
        };
        let plain = about(" NumberOfPasswordPrompts 2\n HostKeyAlias web\n");
        assert_eq!((plain.detaches, plain.attempts, plain.alias), (false, 2, Some("web".into())));
        assert!(about(" ForkAfterAuthentication yes\n").detaches);
        assert!(about(" StdinNull yes\n").detaches);
    }

    #[test]
    fn a_strange_name_does_not_get_into_a_command() {
        let text = "REMOTE HOST IDENTIFICATION HAS CHANGED!\nSHA256:x.\n\
            Host key for $(rm -rf ~) has changed and you have";
        let shown = explain(text);
        assert!(shown.contains("SHA256:x") && !shown.contains("ssh-keygen"), "{shown}");
    }

    #[test]
    fn hosts_that_look_like_options_are_refused() {
        let target = Target { host: "-oProxyCommand=x".into(), ..target() };
        let programs = Programs::default();
        let e = connect(&programs, &target, &mut |_| None, &AtomicBool::new(false)).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
    }
}
