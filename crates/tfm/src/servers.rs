//! The list of SFTP servers and the form to edit one. Drawing is in `draw`, and what the choices do
//! is in `remote`.

use crate::app::expand_home;
use crate::input::TextInput;
use crate::places::{click_key, clicked_row};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tfm_core::config::Server;
use tfm_core::sftp::address::is_server_name;
use tfm_core::sftp::hosts::Host;

/// Where a server in the list comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    /// A `Host` of the user's ssh configuration.
    SshConfig,
    Saved,
    /// Only in a path that was opened, for as long as there is a connection.
    Connected,
}

pub struct Row {
    pub server: Server,
    pub group: Group,
    /// What is known about its address without asking ssh.
    pub detail: String,
    pub connected: bool,
}

pub struct Servers {
    /// Where the chosen server is shown (0 is the left one).
    pub panel: usize,
    /// In the order of the groups.
    pub rows: Vec<Row>,
    pub focus: usize,
    /// Whether Esc leads back to the menu of places.
    pub from_places: bool,
    /// Why something is missing from the list.
    pub problems: Vec<String>,
}

pub enum ServersAction {
    Open(Server),
    New,
    Edit(Server, Group),
    Remove(Server, Group),
    Disconnect(String),
    Close,
}

/// The list, from the ssh configuration, tfm's settings and the names of the connected servers.
pub fn rows(hosts: Vec<Host>, saved: Vec<Server>, connected: &[String]) -> Vec<Row> {
    let mut saved = saved;
    let mut rows = Vec::new();
    for host in hosts {
        let known = saved.iter().position(|s| s.id.is_none() && s.host == host.name);
        let server = match known {
            Some(i) => saved.remove(i),
            None => Server { host: host.name.clone(), ..Server::default() },
        };
        let detail =
            detail(server.user.as_ref().or(host.user.as_ref()), host.hostname, server.port);
        rows.push((server, Group::SshConfig, detail));
    }
    for server in saved {
        let detail = detail(server.user.as_ref(), Some(server.host.clone()), server.port);
        rows.push((server, Group::Saved, detail));
    }
    for name in connected {
        if rows.iter().any(|(server, ..)| server.address() == name) {
            continue;
        }
        // Saving it must not change its name in paths, because favorites may have it.
        let (user, host) = match name.rsplit_once('@') {
            Some((user, host)) if !user.is_empty() && !host.is_empty() => (Some(user), host),
            _ => (None, &**name),
        };
        let (id, user) = (Some(name.clone()), user.map(Into::into));
        let server = Server { id, host: host.into(), user, ..Server::default() };
        rows.push((server, Group::Connected, String::new()));
    }
    rows.into_iter()
        .map(|(server, group, detail)| {
            let connected = connected.iter().any(|name| name == server.address());
            Row { server, group, detail, connected }
        })
        .collect()
}

fn detail(user: Option<&String>, host: Option<String>, port: Option<u16>) -> String {
    let user = user.map(|u| if host.is_some() { format!("{u}@") } else { u.clone() });
    let port = port.map(|p| format!(":{p}"));
    [user, host, port].into_iter().flatten().collect()
}

impl Row {
    pub fn title(&self) -> String {
        let (title, host) = (self.server.title(), &self.server.host);
        if self.group == Group::SshConfig && title != host {
            format!("{title} ({host})")
        } else {
            title.into()
        }
    }
}

impl Servers {
    pub fn hotkey(row: usize) -> Option<char> {
        ('1'..='9').chain('a'..='z').nth(row)
    }

    /// Moves the focus, or returns what else the key does.
    pub fn key(&mut self, key: KeyEvent) -> Option<ServersAction> {
        let n = self.rows.len().max(1);
        let row = self.rows.get(self.focus);
        let chosen = row.map(|r| (r.server.clone(), r.group));
        let edit = |(server, group)| ServersAction::Edit(server, group);
        let remove = |(server, group)| ServersAction::Remove(server, group);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('e' | 'E') if ctrl => return chosen.map(edit),
            KeyCode::Char('d' | 'D') if ctrl => return chosen.map(remove),
            // A shortcut pressed twice must not choose anything.
            _ if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {}
            KeyCode::F(4) => return chosen.map(edit),
            KeyCode::F(8) => return chosen.map(remove),
            KeyCode::Up | KeyCode::Left | KeyCode::BackTab => self.focus = (self.focus + n - 1) % n,
            KeyCode::Down | KeyCode::Right | KeyCode::Tab => self.focus = (self.focus + 1) % n,
            KeyCode::Enter => return chosen.map(|c| ServersAction::Open(c.0)),
            KeyCode::Esc => return Some(ServersAction::Close),
            KeyCode::Char('+') => return Some(ServersAction::New),
            KeyCode::Char('-') => {
                let connected = row.filter(|r| r.connected);
                return connected.map(|r| ServersAction::Disconnect(r.server.address().into()));
            }
            KeyCode::Char(c) => {
                let typed = Some(c.to_ascii_lowercase());
                let i = clicked_row(c).or((0..n).find(|&i| Servers::hotkey(i) == typed))?;
                return self.rows.get(i).map(|r| ServersAction::Open(r.server.clone()));
            }
            _ => {}
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    Host,
    Port,
    User,
    Key,
    Start,
    Forget,
    Save,
    Connect,
    Cancel,
}

pub const TEXT_FIELDS: [Field; 6] =
    [Field::Name, Field::Host, Field::Port, Field::User, Field::Key, Field::Start];

pub enum FormAction {
    Save { server: Server, connect: bool },
    Cancel,
}

pub struct ServerForm {
    pub panel: usize,
    pub from_places: bool,
    /// The server to edit. `None` for a new one.
    pub before: Option<Server>,
    /// Then the host can't be changed, because it is a name there.
    pub from_ssh_config: bool,
    /// Whether tfm only knows the server from a path.
    pub unsaved: bool,
    /// In the order of [`TEXT_FIELDS`].
    texts: [TextInput; 6],
    /// Whether to delete the saved password.
    pub forget: bool,
    pub focus: Field,
    /// Why it can't be saved.
    pub problem: Option<String>,
}

impl ServerForm {
    pub fn new(
        panel: usize,
        from_places: bool,
        before: Option<Server>,
        from_ssh_config: bool,
    ) -> ServerForm {
        let server = before.clone().unwrap_or_default();
        let port = server.port.map(|p| p.to_string());
        let host = Some(server.host);
        let texts = [server.name, host, port, server.user, server.key, server.start].map(|text| {
            let mut input = TextInput::default();
            input.set(text.unwrap_or_default());
            input
        });
        ServerForm {
            panel,
            from_places,
            before,
            from_ssh_config,
            unsaved: false,
            texts,
            forget: false,
            focus: Field::Name,
            problem: None,
        }
    }

    /// The fields that can have the focus, in order.
    pub fn fields(&self) -> Vec<Field> {
        let mut fields = TEXT_FIELDS.to_vec();
        if self.from_ssh_config {
            fields.retain(|f| *f != Field::Host);
        }
        fields.push(if self.before.is_some() { Field::Forget } else { Field::Connect });
        fields.extend([Field::Save, Field::Cancel]);
        fields
    }

    pub fn text(&self, field: Field) -> &TextInput {
        &self.texts[TEXT_FIELDS.iter().position(|f| *f == field).unwrap_or(0)]
    }

    /// The text field that has the focus.
    pub fn input(&mut self) -> Option<&mut TextInput> {
        self.problem = None;
        TEXT_FIELDS.iter().position(|f| *f == self.focus).map(|i| &mut self.texts[i])
    }

    /// What clicking a field sends.
    pub fn click_key(&self, field: Field) -> KeyCode {
        click_key(self.fields().iter().position(|f| *f == field).unwrap_or(0))
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<FormAction> {
        let fields = self.fields();
        let at = fields.iter().position(|f| *f == self.focus).unwrap_or(0);
        let n = fields.len();
        let is_text = TEXT_FIELDS.contains(&self.focus);
        match key.code {
            KeyCode::Esc => return Some(FormAction::Cancel),
            KeyCode::Tab | KeyCode::Down => self.focus = fields[(at + 1) % n],
            KeyCode::BackTab | KeyCode::Up => self.focus = fields[(at + n - 1) % n],
            KeyCode::Right if !is_text => self.focus = fields[(at + 1) % n],
            KeyCode::Left if !is_text => self.focus = fields[(at + n - 1) % n],
            KeyCode::Enter => return self.press(self.focus),
            KeyCode::Char(' ') if !is_text => return self.press(self.focus),
            KeyCode::Char(c) if clicked_row(c).is_some() => {
                self.focus = *fields.get(clicked_row(c)?)?;
                if !TEXT_FIELDS.contains(&self.focus) {
                    return self.press(self.focus);
                }
            }
            _ => {
                if let Some(input) = self.input() {
                    input.key(key);
                }
            }
        }
        None
    }

    fn press(&mut self, field: Field) -> Option<FormAction> {
        match field {
            Field::Cancel => return Some(FormAction::Cancel),
            Field::Forget => self.forget = !self.forget,
            _ => match self.server() {
                Ok(server) => {
                    return Some(FormAction::Save { server, connect: field == Field::Connect });
                }
                Err((field, problem)) => {
                    self.focus = field;
                    self.problem = Some(problem.into());
                }
            },
        }
        None
    }

    /// What was typed, or the field with a problem.
    fn server(&self) -> Result<Server, (Field, &'static str)> {
        let text = |field| {
            let text = self.text(field).text().trim();
            Some(text.to_string()).filter(|t| !t.is_empty())
        };
        let host = text(Field::Host).ok_or((Field::Host, "Type the server's host name."))?;
        if !is_server_name(&host) || host.contains(char::is_whitespace) {
            return Err((Field::Host, "This can't be a host name."));
        }
        let port = match text(Field::Port).map(|t| t.parse::<u16>()) {
            None => None,
            Some(Ok(port)) if port > 0 => Some(port),
            Some(_) => return Err((Field::Port, "The port must be a number from 1 to 65535.")),
        };
        let key = text(Field::Key);
        // ssh would leave it out without a word.
        if key.as_ref().map(|k| expand_home(k)).is_some_and(|k| !k.is_absolute() || !k.is_file()) {
            return Err((Field::Key, "There is no such key file. Type its full path."));
        }
        let start = text(Field::Start);
        if start.as_ref().is_some_and(|s| !s.starts_with('/') && s != "~" && !s.starts_with("~/")) {
            return Err((Field::Start, "The start folder must begin with / or ~/."));
        }
        let id = self.before.as_ref().and_then(|s| s.id.clone());
        Ok(Server { id, host, name: text(Field::Name), user: text(Field::User), port, key, start })
    }
}
