//! Panels on servers. Nothing here waits for the network: connecting and reading folders happen on
//! threads, and `poll_remote` collects the results.

use crate::app::{App, expand_home, normalize};
use crate::dialog::{Choice, Dialog, InputFocus, JobId, Reply, SecretDialog, button};
use crate::input::TextInput;
use crate::servers::{self, FormAction, Group, ServerForm, Servers, ServersAction};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};
use tfm_core::config::{self, Config, Server};
use tfm_core::files::{Files, Listing};
use tfm_core::ops::{Answer, Question, Secret};
use tfm_core::panel::display;
use tfm_core::secrets::{Answers, SecretKey, SystemStore, Vault};
use tfm_core::sftp::prompt::Prompt;
use tfm_core::sftp::ssh::{self, Ask, Programs, Resolved, Target};
use tfm_core::sftp::{Connection, address, disconnected_server, hosts};

/// How often a folder on a server is read again. No server tells about changes.
const REFRESH: Duration = Duration::from_secs(10);

/// Asks ssh what its configuration says about a server. Tests replace it.
pub type Resolve = Arc<dyn Fn(&Target, &AtomicBool) -> io::Result<Resolved> + Send + Sync>;

type AskUser<'a> = dyn FnMut(Ask) -> Option<Secret> + 'a;
/// Connects to a server. Tests replace it.
pub type Connect =
    Arc<dyn Fn(&Target, &mut AskUser, &AtomicBool) -> io::Result<Connection> + Send + Sync>;

/// What to do once there is a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AfterConnecting {
    Open(PathBuf),
    /// Show the start folder of the server with this name, or else the user's folder there.
    Start {
        server: String,
        folder: Option<String>,
    },
    /// Tell a job to try again.
    Retry(JobId),
}

enum News {
    /// Also whether the answer can be saved, and whether an earlier one was wrong.
    Question { ask: Ask, can_save: bool, wrong: bool, answer: Sender<(Secret, bool)> },
    Arrived {
        result: io::Result<Option<(PathBuf, Listing)>>,
        /// Why a password couldn't be saved.
        unsaved: Option<String>,
    },
}

/// The one thing that the user is waiting for. Dropping it stops it.
struct Trip {
    server: String,
    then: AfterConnecting,
    cancel: Arc<AtomicBool>,
    news: Receiver<News>,
    /// Where the answer to the question on the screen goes.
    answer: Option<Sender<(Secret, bool)>>,
    /// Whether the user wants to save what they type.
    save: bool,
}

impl Drop for Trip {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// A folder that is being read again, without the user waiting for it.
struct Reading {
    path: PathBuf,
    started: Instant,
    result: Receiver<io::Result<(PathBuf, Listing)>>,
    /// Something changed after it began.
    again: bool,
}

pub struct Remote {
    pub connect: Connect,
    pub vault: Vault,
    pub resolve: Resolve,
    /// Where the names of the user's servers are.
    pub ssh_config: Option<PathBuf>,
    /// Secrets that are being deleted.
    forgetting: Vec<Receiver<Result<(), String>>>,
    trip: Option<Trip>,
    readings: [Option<Reading>; 2],
    /// A new folder, to move to once the active panel shows it.
    pub created: Option<PathBuf>,
    /// When to read each panel again.
    due: [Instant; 2],
}

impl Default for Remote {
    fn default() -> Remote {
        let programs = Programs::default();
        let same = programs.clone();
        Remote {
            resolve: Arc::new(move |target, cancel| ssh::resolve(&same, target, cancel)),
            ssh_config: hosts::default_path(),
            forgetting: Vec::new(),
            connect: Arc::new(move |target, ask, cancel| {
                ssh::connect(&programs, target, ask, cancel)
            }),
            vault: Vault::new(Arc::new(SystemStore)),
            trip: None,
            readings: [None, None],
            created: None,
            due: [Instant::now(); 2],
        }
    }
}

impl Remote {
    /// Whether something is on its way.
    pub fn is_busy(&self) -> bool {
        self.trip.is_some()
            || !self.forgetting.is_empty()
            || self.readings.iter().any(Option::is_some)
    }

    /// The server that the user is waiting for.
    pub fn waiting_for(&self) -> Option<&str> {
        self.trip.as_ref().map(|t| &*t.server)
    }
}

/// Connects if necessary, and reads the folder. Runs on a thread.
struct Traveller {
    files: Files,
    connect: Connect,
    vault: Vault,
    target: Target,
    then: AfterConnecting,
    cancel: Arc<AtomicBool>,
    news: Sender<News>,
}

impl Traveller {
    fn go(self) {
        let mut unsaved = None;
        let result = self.travel(&mut unsaved);
        // Nobody listens any more if the user gave up.
        let _ = self.news.send(News::Arrived { result, unsaved });
    }

    fn travel(&self, unsaved: &mut Option<String>) -> io::Result<Option<(PathBuf, Listing)>> {
        let was_connected = self.files.remotes().is_connected(&self.target.name);
        if !was_connected {
            self.sign_in(unsaved)?;
        }
        match self.look() {
            // The connection was dead, but nothing had noticed.
            Err(e) if was_connected && disconnected_server(&e).is_some() => {
                self.sign_in(unsaved)?;
                self.look()
            }
            result => result,
        }
    }

    fn look(&self) -> io::Result<Option<(PathBuf, Listing)>> {
        let path = match &self.then {
            AfterConnecting::Retry(_) => return Ok(None),
            AfterConnecting::Open(path) => path.clone(),
            AfterConnecting::Start { server, folder } => {
                let folder = folder.as_deref().unwrap_or("~");
                let mut there = Vec::new();
                let below = match folder.strip_prefix('~') {
                    Some(rest) => {
                        there = self.files.remotes().home(server)?;
                        rest
                    }
                    None => folder,
                };
                there.push(b'/');
                there.extend(below.as_bytes());
                let path = address::join(server, &there).ok_or_else(|| {
                    io::Error::other("The start folder's name isn't possible on this computer.")
                })?;
                address::normalize(&path)
            }
        };
        match self.files.list(&path) {
            Ok(listing) => Ok(Some((path, listing))),
            // Nobody typed this path just now, so say which one it is.
            Err(e)
                if matches!(self.then, AfterConnecting::Start { .. })
                    && disconnected_server(&e).is_none() =>
            {
                Err(io::Error::other(format!("{}: {e}", address::show(&path))))
            }
            Err(e) => Err(e),
        }
    }

    fn sign_in(&self, unsaved: &mut Option<String>) -> io::Result<()> {
        let mut answers = Answers::new(self.vault.clone());
        let mut ask = |ask: Ask| {
            if let Some(secret) = answers.saved(&ask) {
                return Some(secret);
            }
            let (answer, typed) = mpsc::channel();
            let (can_save, wrong) = (answers.can_save(&ask), answers.was_wrong(&ask));
            let question = News::Question { ask: ask.clone(), can_save, wrong, answer };
            self.news.send(question).ok()?;
            let (secret, save) = typed.recv().ok()?;
            answers.given(&ask, secret.clone(), save);
            Some(secret)
        };
        let connection = (self.connect)(&self.target, &mut ask, &self.cancel)?;
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.files.remotes().insert(&self.target.name, connection);
        *unsaved = answers.signed_in().err();
        Ok(())
    }
}

fn target(server: &Server) -> Target {
    Target {
        name: server.address().into(),
        host: server.host.clone(),
        user: server.user.clone(),
        port: server.port,
        key: server.key.as_ref().map(|k| expand_home(k)),
    }
}

/// Reads a folder, or the nearest one above it that still exists.
fn read_nearest(files: &Files, path: &Path) -> io::Result<(PathBuf, Listing)> {
    let mut result = files.list(path).map(|l| (path.to_path_buf(), l));
    for dir in path.ancestors().skip(1).take_while(|p| address::is_remote(p)) {
        match result {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                result = files.list(dir).map(|l| (dir.to_path_buf(), l));
            }
            _ => break,
        }
    }
    result
}

impl App {
    /// The place that a typed path means. One that begins with "/" or "~" is always on this
    /// computer, also when the panel shows a server.
    pub fn resolve(&self, text: &str) -> PathBuf {
        let path = self.place(text);
        if address::is_remote(&path) { path } else { normalize(&path) }
    }

    /// The same, but a ".." stays where the system knows better what it means.
    pub fn place(&self, text: &str) -> PathBuf {
        let mut typed = expand_home(text);
        if address::is_remote(&typed) {
            return address::normalize(&typed);
        }
        let base = self.panel().path();
        if address::is_remote(base) && typed.has_root() {
            // On Windows this adds the drive.
            typed = std::path::absolute(&typed).unwrap_or(typed);
        }
        let path = base.join(typed);
        if address::is_remote(&path) { address::normalize(&path) } else { path }
    }

    /// Whether the panel shows a server.
    pub fn in_remote(&self) -> bool {
        address::is_remote(self.panel().path())
    }

    /// Says why something isn't possible on a server. Returns whether that is so.
    pub fn refuse_in_remote(&mut self, text: &str) -> bool {
        let refuse = self.in_remote();
        if refuse {
            self.notice = Some(text.into());
        }
        refuse
    }

    /// Shows a folder of a server in the active panel, connecting first if necessary.
    pub fn open_remote(&mut self, path: &Path) {
        if let Some((server, _)) = address::split(path) {
            self.connect_then(&server, AfterConnecting::Open(path.to_path_buf()));
        }
    }

    /// What tfm's settings say about a server. For others, ssh knows.
    fn target(&self, server: &str) -> Target {
        let saved = self.config.as_ref().and_then(|path| config::load(path).ok());
        let found = saved.and_then(|c| c.servers.into_iter().find(|s| s.address() == server));
        target(&found.unwrap_or(Server { host: server.into(), ..Server::default() }))
    }

    pub fn connect_then(&mut self, server: &str, then: AfterConnecting) {
        let (news, received) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let traveller = Traveller {
            files: self.files.clone(),
            connect: self.remote.connect.clone(),
            vault: self.remote.vault.clone(),
            target: self.target(server),
            then: then.clone(),
            cancel: cancel.clone(),
            news,
        };
        thread::spawn(move || traveller.go());
        self.remote.trip = Some(Trip {
            server: server.into(),
            then,
            cancel,
            news: received,
            answer: None,
            save: false,
        });
        self.wait_for_server();
    }

    /// Usually it takes no time, so don't show a dialog before.
    fn wait_for_server(&mut self) {
        self.dialog = None;
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(150) {
            self.poll_trip();
            if self.remote.trip.as_ref().is_none_or(|t| t.answer.is_some()) {
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
        self.dialog = Some(Dialog::Connecting);
    }

    /// Whether ssh waits for an answer from the user.
    pub fn server_asks(&self) -> bool {
        self.remote.trip.as_ref().is_some_and(|t| t.answer.is_some())
    }

    pub fn answer_server(&mut self, secret: Secret, save: Option<bool>) {
        let Some(trip) = &mut self.remote.trip else { return };
        trip.save = save.unwrap_or(trip.save);
        if let Some(answer) = trip.answer.take() {
            let _ = answer.send((secret, save == Some(true)));
        }
        self.wait_for_server();
    }

    pub fn stop_trip(&mut self) {
        self.dialog = None;
        let then = self.remote.trip.take().map(|t| t.then.clone());
        if let Some(AfterConnecting::Retry(id)) = then {
            self.show_job(id);
        }
    }

    /// Reads a panel's folder on a server again.
    pub fn refresh_remote(&mut self, panel: usize) {
        let path = self.panels[panel].panel.path().to_path_buf();
        if let Some(reading) = &mut self.remote.readings[panel]
            && reading.path == path
        {
            reading.again = true;
            return;
        }
        let (sender, result) = mpsc::channel();
        let (files, folder) = (self.files.clone(), path.clone());
        thread::spawn(move || sender.send(read_nearest(&files, &folder)));
        let started = Instant::now();
        self.remote.readings[panel] = Some(Reading { path, started, result, again: false });
    }

    pub fn poll_remote(&mut self) {
        self.poll_trip();
        let mut problems = Vec::new();
        self.remote.forgetting.retain(|result| match result.try_recv() {
            Ok(result) => {
                problems.extend(result.err());
                false
            }
            Err(e) => e == TryRecvError::Empty,
        });
        if let Some(e) = problems.pop() {
            self.notice = Some(format!("The saved password couldn't be removed: {e}"));
        }
        for panel in 0..2 {
            self.poll_reading(panel);
            let path = self.panels[panel].panel.path();
            let connected = address::split(path)
                .is_some_and(|(server, _)| self.files.remotes().is_connected(&server));
            let free = self.remote.readings[panel].is_none();
            if connected && free && Instant::now() >= self.remote.due[panel] {
                self.refresh_remote(panel);
            }
        }
    }

    fn poll_reading(&mut self, panel: usize) {
        let Some(reading) = &self.remote.readings[panel] else { return };
        let result = match reading.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(io::Error::other("Reading it failed.")),
        };
        let Some(reading) = self.remote.readings[panel].take() else { return };
        // Slow folders are read less often.
        let pause = REFRESH.max(reading.started.elapsed() * 20);
        self.remote.due[panel] = Instant::now() + pause;
        let view = &mut self.panels[panel].panel;
        if view.path() != reading.path {
            // The panel has gone somewhere else.
            return;
        }
        match result {
            Ok((path, listing)) if path == reading.path => view.refresh(listing),
            Ok((path, listing)) => view.show(&path, listing),
            // The title says it, and the list stays.
            Err(e) if disconnected_server(&e).is_some() => {}
            Err(e) => self.notice = Some(self.platform.explain_error(&reading.path, &e)),
        }
        if reading.again {
            self.refresh_remote(panel);
        } else if panel == self.active
            && let Some(path) = self.remote.created.take()
        {
            self.move_to_new(&path);
        }
    }

    // --- The list of servers ---

    fn ssh_hosts(&self) -> Vec<hosts::Host> {
        self.remote.ssh_config.as_deref().map(hosts::read).unwrap_or_default()
    }

    /// Shows the servers, with the focus on the one with this name, or else on the panel's.
    pub fn open_servers(&mut self, panel: usize, from_places: bool, focus: Option<&str>) {
        let mut problems = Vec::new();
        let settings = self.config.as_ref().map(|path| {
            config::load(path).unwrap_or_else(|e| {
                problems.push(format!("Settings not used: {}", display(e.as_ref())));
                Config::default()
            })
        });
        let saved = settings.unwrap_or_default().servers;
        let connected = self.files.remotes().names();
        let rows = servers::rows(self.ssh_hosts(), saved, &connected);
        let here = address::split(self.panels[panel].panel.path()).map(|(server, _)| server);
        let focus = focus.or(here.as_deref());
        let focus = rows.iter().position(|r| Some(r.server.address()) == focus).unwrap_or(0);
        self.dialog = Some(Dialog::Servers(Servers { panel, rows, focus, from_places, problems }));
    }

    pub fn servers_action(&mut self, panel: usize, from_places: bool, action: ServersAction) {
        match action {
            ServersAction::Close if from_places => {
                self.open_places(panel, Some(usize::MAX));
            }
            ServersAction::Close => self.dialog = None,
            ServersAction::Open(server) => self.open_server(panel, &server),
            ServersAction::New => {
                let form = ServerForm::new(panel, from_places, None, false);
                self.dialog = Some(Dialog::ServerForm(Box::new(form)));
            }
            ServersAction::Edit(server, group) => {
                let from_ssh_config = group == Group::SshConfig;
                let mut form = ServerForm::new(panel, from_places, Some(server), from_ssh_config);
                form.unsaved = group == Group::Connected;
                self.dialog = Some(Dialog::ServerForm(Box::new(form)));
            }
            ServersAction::Remove(server, group) => {
                let name = display(server.title().as_ref());
                let (text, label, key) = match group {
                    Group::SshConfig => (
                        format!(
                            "Forget tfm's settings and saved password for {name}? \
                         It stays in ~/.ssh/config."
                        ),
                        "Forget",
                        'f',
                    ),
                    Group::Saved => {
                        (format!("Remove {name} and its saved password?"), "Remove", 'r')
                    }
                    Group::Connected => {
                        let text = format!("Disconnect from {name} and forget its saved password?");
                        (text, "Forget", 'f')
                    }
                };
                let back =
                    Reply::Servers { panel, from_places, name: server.address().to_string() };
                self.dialog = Some(Dialog::Choice(Choice {
                    title: format!("{label} server"),
                    lines: vec![text],
                    buttons: vec![
                        button(label, key, Reply::RemoveServer(Box::new(server))),
                        button("Cancel", 'c', back),
                    ],
                    focus: 1,
                    vertical: false,
                    danger: true,
                }));
            }
            ServersAction::Disconnect(name) => {
                self.files.remotes().disconnect(&name);
                self.open_servers(panel, from_places, Some(&name));
            }
        }
    }

    /// Ends the connection to the server that the active panel shows.
    pub fn disconnect(&mut self) {
        let Some((server, _)) = address::split(self.panel().path()) else {
            self.notice = Some("This panel doesn't show a server".into());
            return;
        };
        let connected = self.files.remotes().is_connected(&server);
        self.files.remotes().disconnect(&server);
        let what = if connected { "Disconnected from" } else { "Not connected to" };
        self.notice = Some(format!("{what} {}", display(server.as_ref())));
    }

    fn open_server(&mut self, panel: usize, server: &Server) {
        self.active = panel;
        let name = server.address().to_string();
        let folder = server.start.clone();
        self.connect_then(&name, AfterConnecting::Start { server: name.clone(), folder });
    }

    pub fn remove_server(&mut self, server: &Server) {
        let change = |all: &mut Vec<Server>| all.retain(|s| s.address() != server.address());
        if let Err(e) = self.save(|path| config::change_servers(path, change)) {
            return self.message("Error", e);
        }
        if server.id.is_some() {
            // Its name means nothing any more.
            self.files.remotes().disconnect(server.address());
        }
        self.forget(server, true);
    }

    /// Deletes the saved password for a server, and the passphrases of its keys.
    fn forget(&mut self, server: &Server, passphrases: bool) {
        let (sender, result) = mpsc::channel();
        let (resolve, vault) = (self.remote.resolve.clone(), self.remote.vault.clone());
        let target = target(server);
        thread::spawn(move || {
            // Only ssh knows the user and the address that the password is saved for.
            let never = AtomicBool::new(false);
            let result = resolve(&target, &never).map_err(|e| e.to_string()).and_then(|resolved| {
                let mut result = vault.forget(&SecretKey::password(&resolved));
                if passphrases {
                    for key in &resolved.keys {
                        let key = SecretKey::Passphrase { key: expand_home(key) };
                        result = result.and(vault.forget(&key));
                    }
                }
                result
            });
            let _ = sender.send(result);
        });
        self.remote.forgetting.push(result);
    }

    pub fn form_action(&mut self, action: FormAction) {
        let Some(Dialog::ServerForm(form)) = &self.dialog else { return };
        let (panel, from_places) = (form.panel, form.from_places);
        let (from_ssh_config, forget) = (form.from_ssh_config, form.forget);
        let unsaved = form.unsaved;
        let before = form.before.clone();
        let old = before.as_ref().map(|s| s.address().to_string());
        let FormAction::Save { mut server, connect } = action else {
            return self.open_servers(panel, from_places, old.as_deref());
        };
        if !from_ssh_config && server.id.is_none() {
            // An edited server keeps its name in paths, also if it gets another host.
            server.id = Some(old.clone().unwrap_or_else(|| self.free_id(server.title())));
        }
        let empty = Server { host: server.host.clone(), ..Server::default() };
        let keep = server != empty;
        let change = |all: &mut Vec<Server>| {
            let there = all.iter().position(|s| Some(s.address()) == old.as_deref());
            match there {
                Some(i) if keep => all[i] = server.clone(),
                Some(i) => drop(all.remove(i)),
                None if keep => all.push(server.clone()),
                None => {}
            }
        };
        if let Err(e) = self.save(|path| config::change_servers(path, change)) {
            // It stays open, so that nothing has to be typed again.
            if let Some(Dialog::ServerForm(form)) = &mut self.dialog {
                form.problem = Some(display(e.as_ref()));
            }
            return;
        }
        if unsaved {
            self.notice = Some(format!("Saved {} in tfm", display(server.title().as_ref())));
        }
        if let Some(before) = &before {
            let account = |s: &Server| (s.user.clone(), s.host.clone(), s.port);
            let moved = account(before) != account(&server);
            if forget || moved {
                self.forget(before, forget);
            }
            let connected = self.files.remotes().is_connected(server.address());
            if connected && (moved || before.key != server.key) {
                let text = "The changes take effect the next time tfm connects to this server";
                self.notice = Some(text.into());
            }
        }
        if connect {
            self.open_server(panel, &server);
        } else {
            self.open_servers(panel, from_places, Some(server.address()));
        }
    }

    /// A name for the paths of a new server.
    fn free_id(&self, title: &str) -> String {
        let saved = self.config.as_ref().and_then(|path| config::load(path).ok());
        let mut taken: Vec<String> = self.ssh_hosts().into_iter().map(|h| h.name).collect();
        taken.extend(saved.unwrap_or_default().servers.iter().map(|s| s.address().into()));
        config::new_id(title, &taken.iter().map(|t| &**t).collect::<Vec<_>>())
    }

    fn poll_trip(&mut self) {
        let Some(trip) = &mut self.remote.trip else { return };
        let news = match trip.news.try_recv() {
            Ok(news) => news,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                News::Arrived { result: Err(io::Error::other("Connecting failed.")), unsaved: None }
            }
        };
        match news {
            News::Question { ask, can_save, wrong, answer } => {
                trip.answer = Some(answer);
                let save = can_save.then_some(trip.save);
                self.dialog = Some(question(&ask, save, wrong));
            }
            News::Arrived { result, unsaved } => {
                let then = trip.then.clone();
                self.remote.trip = None;
                self.dialog = None;
                self.arrived(then, result);
                if let Some(e) = unsaved {
                    self.notice = Some(format!("The password couldn't be saved: {e}"));
                }
            }
        }
    }

    fn arrived(&mut self, then: AfterConnecting, result: io::Result<Option<(PathBuf, Listing)>>) {
        match (then, result) {
            (_, Ok(Some((path, listing)))) => {
                let refused = listing.refused;
                self.remote.due[self.active] = Instant::now() + REFRESH;
                self.show_listing(&path, listing);
                if refused > 0 {
                    let text = "names that aren't possible on this computer aren't shown";
                    self.notice = Some(format!("{refused} {text}"));
                }
            }
            (AfterConnecting::Retry(id), Ok(None)) => self.answer(id, Answer::Retry),
            // The question comes back, and says why.
            (AfterConnecting::Retry(id), Err(e)) => {
                let job = self.jobs.iter_mut().find(|r| r.id == id);
                if let Some(Question::Error { message, .. }) = job.and_then(|r| r.question.as_mut())
                {
                    *message = e.to_string();
                }
                self.show_job(id);
            }
            // The user gave up.
            (_, Err(e)) if e.kind() == io::ErrorKind::Interrupted => {}
            (AfterConnecting::Open(path), Err(e)) => self.error(&path, &e),
            (AfterConnecting::Start { server, .. }, Err(e)) => {
                self.message("Error", format!("{}\n{e}", display(server.as_ref())));
            }
            (_, Ok(None)) => {}
        }
    }
}

/// `save` is `None` if the answer can't be saved.
fn question(ask: &Ask, save: Option<bool>, wrong: bool) -> Dialog {
    let server = &ask.resolved;
    let place = display(format!("{}@{}", server.user, server.host).as_ref());
    let title = match &ask.prompt {
        Prompt::HostKey { host, key_type, fingerprint } => {
            let key = display(format!("{key_type} key {fingerprint}").as_ref());
            // A port is written as in "[web]:2222".
            let name = host.strip_prefix('[').and_then(|h| h.rsplit_once("]:"));
            let name = name.map_or(&**host, |(name, _)| name);
            let mut who = display(host.as_ref());
            if !name.eq_ignore_ascii_case(&server.host) {
                who.push_str(&format!(", on the way to {}", display(server.host.as_ref())));
            }
            return Dialog::Choice(Choice {
                title: "Unknown server".into(),
                lines: vec![
                    who,
                    String::new(),
                    "This computer has never connected to this server. It identifies itself with:"
                        .into(),
                    key,
                    String::new(),
                    "Connect only if this is the right key. It is remembered in known_hosts."
                        .into(),
                ],
                buttons: vec![
                    button("Connect", 'o', Reply::TrustServer),
                    button("Cancel", 'c', Reply::Close),
                ],
                // Enter alone must not trust anyone.
                focus: 1,
                vertical: false,
                danger: false,
            });
        }
        Prompt::Password => "Password",
        Prompt::Passphrase { .. } => "Passphrase",
        Prompt::Other => "Sign in",
    };
    let mut lines = match &ask.prompt {
        Prompt::Password => vec![format!("Password for {place}:")],
        Prompt::Passphrase { key } => {
            vec![format!("Passphrase for the key {}:", display(key.as_ref()))]
        }
        // In the server's words, which can have several lines.
        _ => ask.text.trim().lines().take(10).map(|l| display(l.as_ref())).collect(),
    };
    if wrong {
        lines.insert(0, "That didn't work. Try again.".into());
    }
    let input = TextInput::default();
    Dialog::Secret(SecretDialog {
        title: title.into(),
        lines,
        input,
        save,
        focus: InputFocus::Field,
    })
}
