//! Every command with its name and keys. The keys and the palette both come from this table, so
//! the palette can't show a key that does something else.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tfm_core::panel::SortKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Palette,
    View,
    Edit,
    Copy,
    Move,
    Rename,
    /// Create symbolic links.
    Link,
    MakeDir,
    Trash,
    Delete,
    SortMenu,
    Settings,
    /// Look for a new version and install it.
    Update,
    Quit,
    Sort(SortKey),
    /// Select the current entry and go to the next one.
    Select,
    Mask,
    Hidden,
    /// The system's own window about a file or folder.
    Properties,
    /// Choose a favorite folder or a volume for a panel, or for the active one.
    Places(Option<usize>),
    /// Choose or edit an SFTP server.
    Servers,
    /// End the connection to the panel's server.
    Disconnect,
    Preview,
    /// The Git panel instead of the other panel.
    Git,
    /// Changed files in the Git panel as a tree, or as a flat list.
    GitLayout,
    GitRefresh,
    /// Source or rendered view of Markdown and SVG.
    Rendered,
    SwapPanels,
    QuickFind,
    ParentFolder,
    RootFolder,
    Jobs,
    Output,
    EarlierCommand,
    LaterCommand,
    InsertName,
    InsertPath,
    ClearCommandLine,
}

type Key = (KeyCode, KeyModifiers);

pub struct UserCommand {
    pub name: &'static str,
    pub action: Action,
    pub main_key: Option<Key>,
    pub second_key: Option<Key>,
}

const fn f(n: u8) -> Option<Key> {
    Some((KeyCode::F(n), KeyModifiers::NONE))
}

const fn shift_f(n: u8) -> Option<Key> {
    Some((KeyCode::F(n), KeyModifiers::SHIFT))
}

const fn ctrl_f(n: u8) -> Option<Key> {
    Some((KeyCode::F(n), KeyModifiers::CONTROL))
}

const fn alt(code: KeyCode) -> Option<Key> {
    Some((code, KeyModifiers::ALT))
}

const fn ctrl(c: char) -> Option<Key> {
    Some((KeyCode::Char(c), KeyModifiers::CONTROL))
}

const fn command(
    name: &'static str,
    action: Action,
    main_key: Option<Key>,
    second_key: Option<Key>,
) -> UserCommand {
    UserCommand { name, action, main_key, second_key }
}

pub const MOVE_TO_TRASH: &str = if cfg!(windows) { "Move to Recycle Bin" } else { "Move to Trash" };

/// In the order of the palette.
pub static COMMANDS: &[UserCommand] = &[
    command("Command palette", Action::Palette, f(1), ctrl('p')),
    command("Places", Action::Places(None), f(2), ctrl('z')),
    command("View", Action::View, f(3), ctrl('v')),
    command("Edit", Action::Edit, f(4), ctrl('e')),
    command("Copy", Action::Copy, f(5), ctrl('c')),
    command("Move/Rename", Action::Move, f(6), ctrl('x')),
    command("Make folder", Action::MakeDir, f(7), ctrl('k')),
    command(MOVE_TO_TRASH, Action::Trash, f(8), ctrl('d')),
    command("Sort menu", Action::SortMenu, f(9), ctrl('l')),
    command("Quit", Action::Quit, f(10), None),
    command("Create link", Action::Link, shift_f(5), None),
    command("Rename in place", Action::Rename, shift_f(6), ctrl('r')),
    command("Delete permanently", Action::Delete, shift_f(8), ctrl('w')),
    command("Settings", Action::Settings, shift_f(9), None),
    command("Update TFM", Action::Update, None, None),
    command("Places for the left panel", Action::Places(Some(0)), alt(KeyCode::F(1)), None),
    command("Places for the right panel", Action::Places(Some(1)), alt(KeyCode::F(2)), None),
    command("SFTP servers", Action::Servers, None, None),
    command("Disconnect from server", Action::Disconnect, None, None),
    command("Sort by name", Action::Sort(SortKey::Name), ctrl_f(3), None),
    command("Sort by extension", Action::Sort(SortKey::Extension), ctrl_f(4), None),
    command("Sort by time modified", Action::Sort(SortKey::Modified), ctrl_f(5), None),
    command("Sort by size", Action::Sort(SortKey::Size), ctrl_f(6), None),
    command("Unsorted", Action::Sort(SortKey::Unsorted), ctrl_f(7), None),
    command(
        "Select or deselect",
        Action::Select,
        Some((KeyCode::Insert, KeyModifiers::NONE)),
        ctrl('t'),
    ),
    command("Select by mask", Action::Mask, None, ctrl('a')),
    command("Quick find", Action::QuickFind, None, ctrl('s')),
    command("Toggle hidden files", Action::Hidden, None, ctrl('h')),
    command("Toggle preview", Action::Preview, None, ctrl('q')),
    command("Git panel", Action::Git, shift_f(2), ctrl('g')),
    command("Git: tree or list", Action::GitLayout, None, None),
    // In the panel, Ctrl+R does it.
    command("Git: refresh", Action::GitRefresh, None, None),
    command("Toggle rendered Markdown or SVG", Action::Rendered, None, ctrl(']')),
    command("Properties", Action::Properties, alt(KeyCode::Enter), ctrl('i')),
    command("Swap panels", Action::SwapPanels, None, ctrl('u')),
    command(
        "Parent folder",
        Action::ParentFolder,
        Some((KeyCode::PageUp, KeyModifiers::CONTROL)),
        None,
    ),
    command("Root folder", Action::RootFolder, None, ctrl('\\')),
    command("Background operations", Action::Jobs, None, ctrl('b')),
    command("Show command output", Action::Output, None, ctrl('o')),
    command("Earlier command", Action::EarlierCommand, alt(KeyCode::Up), None),
    command("Later command", Action::LaterCommand, alt(KeyCode::Down), ctrl('n')),
    command(
        "Insert file name",
        Action::InsertName,
        Some((KeyCode::Enter, KeyModifiers::CONTROL)),
        ctrl('j'),
    ),
    command(
        "Insert full path",
        Action::InsertPath,
        Some((KeyCode::Enter, KeyModifiers::CONTROL.union(KeyModifiers::SHIFT))),
        ctrl('f'),
    ),
    command(
        "Clear command line",
        Action::ClearCommandLine,
        Some((KeyCode::Esc, KeyModifiers::NONE)),
        ctrl('y'),
    ),
];

/// What a key does in the panels, except for moving around and typing.
pub fn find(key: KeyEvent) -> Option<Action> {
    let has = |m| key.modifiers.contains(m);
    let ctrl = has(KeyModifiers::CONTROL) && !has(KeyModifiers::ALT);
    let key = match key.code {
        // Many terminals send Ctrl+] as Ctrl+5, and Ctrl+\ as Ctrl+4.
        KeyCode::Char('5') if ctrl => (KeyCode::Char(']'), KeyModifiers::CONTROL),
        KeyCode::Char('4') if ctrl => (KeyCode::Char('\\'), KeyModifiers::CONTROL),
        // With Ctrl, terminals differ in how they report capitals.
        KeyCode::Char(c) if ctrl => (KeyCode::Char(c.to_ascii_lowercase()), KeyModifiers::CONTROL),
        KeyCode::F(12) if key.modifiers == KeyModifiers::CONTROL => {
            (KeyCode::F(9), KeyModifiers::NONE)
        }
        KeyCode::PageUp if has(KeyModifiers::CONTROL) => (key.code, KeyModifiers::CONTROL),
        KeyCode::Enter if has(KeyModifiers::ALT) => (key.code, KeyModifiers::ALT),
        KeyCode::Esc | KeyCode::Insert => (key.code, KeyModifiers::NONE),
        code => (code, key.modifiers),
    };
    let key = Some(key);
    COMMANDS.iter().find(|c| c.main_key == key || c.second_key == key).map(|c| c.action)
}

/// How the palette shows a key, for example `Ctrl-C`.
pub fn key_name((code, modifiers): Key) -> String {
    let code = match code {
        KeyCode::Char(c) => c.to_ascii_uppercase().to_string(),
        KeyCode::F(n) => format!("F{n}"),
        KeyCode::Up => "↑".into(),
        KeyCode::Down => "↓".into(),
        KeyCode::PageUp => "PgUp".into(),
        KeyCode::Insert => "Ins".into(),
        code => format!("{code:?}"),
    };
    let names = [
        (KeyModifiers::CONTROL, "Ctrl-"),
        (KeyModifiers::ALT, "Alt-"),
        (KeyModifiers::SHIFT, "Shift-"),
    ];
    let pressed = names.into_iter().filter(|(m, _)| modifiers.contains(*m));
    pressed.map(|(_, name)| name).chain([code.as_str()]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_does_what_the_table_says() {
        // Also fails if two commands have the same key.
        for c in COMMANDS {
            for (code, modifiers) in c.main_key.into_iter().chain(c.second_key) {
                assert_eq!(find(KeyEvent::new(code, modifiers)), Some(c.action), "{}", c.name);
            }
        }
    }

    #[test]
    fn finds_what_terminals_send_differently() {
        let ctrl = |code| find(KeyEvent::new(code, KeyModifiers::CONTROL));
        assert_eq!(ctrl(KeyCode::Char('5')), Some(Action::Rendered));
        assert_eq!(ctrl(KeyCode::Char('4')), Some(Action::RootFolder));
        assert_eq!(ctrl(KeyCode::Char('C')), Some(Action::Copy));
        assert_eq!(ctrl(KeyCode::F(12)), Some(Action::SortMenu));
        assert_eq!(find(KeyCode::Char('c').into()), None);
    }

    #[test]
    fn names_keys() {
        let names = |action| {
            let c = COMMANDS.iter().find(|c| c.action == action).unwrap();
            [c.main_key, c.second_key].map(|k| k.map(key_name).unwrap_or_default())
        };
        assert_eq!(names(Action::Move), ["F6", "Ctrl-X"]);
        assert_eq!(names(Action::Link), ["Shift-F5", ""]);
        assert_eq!(names(Action::Hidden), ["", "Ctrl-H"]);
        assert_eq!(names(Action::Properties), ["Alt-Enter", "Ctrl-I"]);
        assert_eq!(names(Action::Select), ["Ins", "Ctrl-T"]);
        assert_eq!(names(Action::InsertName), ["Ctrl-Enter", "Ctrl-J"]);
        assert_eq!(names(Action::InsertPath), ["Ctrl-Shift-Enter", "Ctrl-F"]);
        assert_eq!(names(Action::ClearCommandLine), ["Esc", "Ctrl-Y"]);
    }
}
