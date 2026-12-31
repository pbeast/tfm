//! New versions of TFM: the regular check, and the command that installs one. GitHub is asked on a
//! thread, so that a slow network never holds up the user.

use crate::app::{App, Effect};
use crate::dialog::{Choice, Dialog, Reply, button};
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use tfm_core::update::{self, Installed, State, Version};

const TITLE: &str = "Update TFM";
const SCOOP: &str = "To update TFM, run:\n  scoop update\n  scoop update tfm";

pub type Fetch = fn() -> Result<Version, String>;

/// Seconds since 1970.
pub type Clock = fn() -> u64;

pub struct Updates {
    pub installed: Installed,
    /// Asks for the latest version.
    pub fetch: Fetch,
    pub clock: Clock,
    /// Whether to check regularly, if the user wants that. Not in tests of other things.
    regular: bool,
    /// Where the state is kept.
    path: Option<PathBuf>,
    state: State,
    check: Option<Receiver<Result<Version, String>>>,
    /// A new version that the user doesn't know about yet.
    announce: Option<Version>,
    /// The last one that the user was told about.
    told: Option<Version>,
}

impl Default for Updates {
    fn default() -> Updates {
        Updates {
            installed: Installed::Other,
            fetch: update::fetch_latest,
            clock: update::now,
            regular: false,
            path: None,
            state: State::default(),
            check: None,
            announce: None,
            told: None,
        }
    }
}

impl Updates {
    pub fn is_checking(&self) -> bool {
        self.check.is_some()
    }

    fn begin(&mut self) {
        let (sender, result) = mpsc::channel();
        let fetch = self.fetch;
        thread::spawn(move || {
            // Nobody listens any more if tfm quits.
            let _ = sender.send(fetch());
        });
        self.check = Some(result);
        self.state.checked = Some((self.clock)());
        self.state.answered = false;
        // Already now, because the user may quit before the answer.
        self.save();
    }

    fn save(&self) {
        if let Some(path) = &self.path {
            // Without the file, tfm only asks again at the next start.
            let _ = self.state.save(path);
        }
    }

    /// Forgets a new version that the user wasn't told about yet.
    pub fn stop_announcing(&mut self) {
        self.announce = None;
    }

    fn newer(&self) -> Option<Version> {
        let new = |v: &Version| *v > update::current() && Some(*v) != self.told;
        self.state.latest.filter(new)
    }

    /// Checks if it is time to. Another tfm may have done that already.
    fn check_if_due(&mut self) {
        let now = (self.clock)();
        if self.is_checking() || !self.state.is_due(now) {
            return;
        }
        if let Some(path) = &self.path {
            self.state = State::load(path);
        }
        if self.state.is_due(now) {
            self.begin();
        } else {
            self.announce = self.newer();
        }
    }
}

impl App {
    /// Looks for a new version now and then regularly, unless the user doesn't want that. Called once,
    /// after `configure`.
    pub fn start_updates(&mut self, state: Option<PathBuf>, clock: Clock, fetch: Fetch) {
        // Now, because an update can remove the folder of the running program.
        if let Ok(exe) = std::env::current_exe().and_then(std::fs::canonicalize) {
            self.updates.installed = update::installed(&exe);
        }
        self.updates.fetch = fetch;
        self.updates.clock = clock;
        self.updates.regular = true;
        self.updates.state = state.as_deref().map(State::load).unwrap_or_default();
        self.updates.path = state;
        if self.check_for_updates {
            // At every start, however long ago the last check was. If there is no answer, the version
            // that is already known counts.
            self.updates.announce = self.updates.newer();
            self.updates.begin();
        }
    }

    pub fn poll_updates(&mut self) {
        if self.updates.regular && self.check_for_updates {
            self.updates.check_if_due();
        }
        let result = self.updates.check.as_ref().map(|check| check.try_recv());
        let result = match result {
            None | Some(Err(TryRecvError::Empty)) => None,
            Some(Ok(result)) => Some(result),
            Some(Err(TryRecvError::Disconnected)) => Some(Err("The check failed".into())),
        };
        if let Some(result) = result {
            self.updates.check = None;
            if let Ok(latest) = result {
                self.updates.state.latest = Some(latest);
                self.updates.state.answered = true;
                self.updates.save();
            }
            if matches!(self.dialog, Some(Dialog::CheckingUpdates)) {
                self.updates.told = result.as_ref().ok().copied().or(self.updates.told);
                self.dialog = Some(Dialog::Choice(self.update_choice(result)));
            } else if self.check_for_updates {
                self.updates.announce = self.updates.newer();
            }
        }
        // Something else in the status line would hide it, and a key for a dialog would remove it.
        let free = self.dialog.is_none()
            && self.viewer.is_none()
            && self.quick_find.is_none()
            && self.notice.is_none()
            && self.jobs.iter().all(|j| j.question.is_none());
        // While a check runs, its answer may be even newer.
        if free
            && !self.updates.is_checking()
            && let Some(version) = self.updates.announce.take()
        {
            self.updates.told = Some(version);
            self.notice = Some(format!("TFM {version} is available · F1, \"{TITLE}\""));
        }
    }

    /// The command: checks at once, and shows the result in a dialog.
    pub fn check_for_update_now(&mut self) {
        if !self.updates.is_checking() {
            self.updates.begin();
        }
        self.updates.announce = None;
        self.dialog = Some(Dialog::CheckingUpdates);
    }

    fn update_choice(&self, result: Result<Version, String>) -> Choice {
        let current = update::current();
        let version = match result {
            Err(text) => return Choice::message(TITLE, text),
            Ok(latest) if latest <= current => {
                return Choice::info(TITLE, format!("TFM {current} is the latest version."));
            }
            Ok(latest) => latest,
        };
        let mut lines = vec![
            format!("TFM {version} is available. You have {current}."),
            String::new(),
            "What's new:".into(),
            update::release_page(version),
        ];
        let label = match self.updates.installed {
            Installed::Homebrew { .. } => ("Update", 'u'),
            Installed::Scoop => {
                let text = "Windows can't replace TFM while it is open.";
                lines.extend([String::new(), text.into()]);
                ("Quit and show how", 'q')
            }
            Installed::Other => {
                lines.extend([String::new(), "Update it the way you installed it.".into()]);
                return Choice { lines, ..Choice::info(TITLE, String::new()) };
            }
        };
        let buttons = vec![
            button(label.0, label.1, Reply::Update(version)),
            button("Later", 'l', Reply::Close),
        ];
        Choice { lines, buttons, ..Choice::info(TITLE, String::new()) }
    }

    pub fn install_update(&mut self, version: Version) -> Option<Effect> {
        if !self.jobs.is_empty() {
            let text = "Operations are still running. Update TFM when they are done.";
            self.dialog = Some(Dialog::Choice(Choice::info(TITLE, text.into())));
            return None;
        }
        match &self.updates.installed {
            Installed::Homebrew { prefix } => {
                // Not "&&": a tap of something else that can't be updated must not stop this.
                let script = r#""$1/bin/brew" update; "$1/bin/brew" upgrade pbeast/tap/tfm"#;
                let mut command = Command::new("/bin/sh");
                command.args(["-c", script, "sh"]).arg(prefix);
                // Homebrew refuses to work in a folder that is gone.
                command.current_dir("/");
                Some(Effect::Update {
                    title: "brew update; brew upgrade pbeast/tap/tfm".into(),
                    command,
                    program: prefix.join("bin/tfm"),
                    version,
                })
            }
            Installed::Scoop => Some(Effect::QuitWith(SCOOP.into())),
            Installed::Other => None,
        }
    }

    /// Says how an update ended, by the version that is installed now.
    pub fn update_finished(&mut self, version: Version, installed: Option<Version>) {
        let choice = match installed.filter(|installed| *installed > update::current()) {
            Some(installed) => {
                let mut text = format!("TFM {installed} is installed. Start TFM again to use it.");
                if installed < version {
                    text += &format!(" {version} hasn't reached Homebrew yet.");
                }
                let quit = button("Quit TFM", 'q', Reply::Quit);
                let buttons = vec![quit, button("Later", 'l', Reply::Close)];
                Choice { buttons, ..Choice::info(TITLE, text) }
            }
            None => {
                let text = "TFM wasn't updated. If Homebrew showed no problem, the new version \
                            hasn't reached it yet. Try again in a few minutes.";
                Choice::message(TITLE, text.into())
            }
        };
        self.dialog = Some(Dialog::Choice(choice));
    }
}
