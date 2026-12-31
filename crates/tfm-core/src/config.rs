//! The configuration file. tfm changes only its own settings in it, and leaves alone a file that
//! it can't read.

use crate::sftp::address;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use toml_edit::{
    Array, ArrayOfTables, Decor, DocumentMut, Item, RawString, Table, TableLike, Value,
};

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    /// The name of the theme.
    pub theme: Option<String>,
    /// Whether to ask GitHub regularly for a new version.
    pub check_for_updates: bool,
    /// Whether the Git panel shows changed files as a tree.
    pub git_tree: bool,
    /// In the user's order.
    pub favorites: Vec<Favorite>,
    pub servers: Vec<Server>,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            theme: None,
            check_for_updates: true,
            git_tree: true,
            favorites: vec![Favorite::new("~".into())],
            servers: Vec::new(),
        }
    }
}

/// A folder that the user wants to reach quickly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Favorite {
    pub name: String,
    /// As in the file, where `~` is the user's folder.
    pub path: String,
}

impl Favorite {
    /// With the default name: that of the last folder.
    pub fn new(path: String) -> Favorite {
        let name = match Path::new(&path).file_name() {
            Some(name) if name == "~" => "Home".into(),
            Some(name) => name.to_string_lossy().into_owned(),
            None => path.clone(),
        };
        Favorite { name, path }
    }
}

/// A server for SFTP, or tfm's own settings for one of the user's ssh configuration. What is `None`
/// is up to ssh.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Server {
    /// The name in paths. `None` for a server of the ssh configuration, which has one there.
    pub id: Option<String>,
    pub host: String,
    /// What the user sees.
    pub name: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub key: Option<String>,
    /// The folder to begin in.
    pub start: Option<String>,
}

impl Server {
    /// The name in paths.
    pub fn address(&self) -> &str {
        self.id.as_deref().unwrap_or(&self.host)
    }

    pub fn title(&self) -> &str {
        self.name.as_deref().unwrap_or(self.address())
    }
}

/// The folder in an environment variable.
pub(crate) fn folder_from(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// Where the file is, unless the system doesn't say where the user's folder is.
pub fn default_path() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        folder_from("APPDATA")
    } else {
        folder_from("XDG_CONFIG_HOME").or_else(|| Some(folder_from("HOME")?.join(".config")))
    };
    Some(base?.join("tfm").join("config.toml"))
}

/// Reads the settings. Without a file, all have their defaults.
pub fn load(path: &Path) -> Result<Config, String> {
    let file = read(path)?;
    let mut config = Config { theme: theme(&file)?, servers: servers(&file)?, ..Config::default() };
    if let Some(check) = on_or_off(&file, UPDATES)? {
        config.check_for_updates = check;
    }
    if let Some(tree) = on_or_off(&file, GIT_TREE)? {
        config.git_tree = tree;
    }
    if let Some(favorites) = favorites(&file)? {
        config.favorites = favorites;
    }
    Ok(config)
}

fn theme(file: &DocumentMut) -> Result<Option<String>, String> {
    let Some(item) = file.get("theme") else { return Ok(None) };
    let name = item.as_str().ok_or("theme must be a name in quotes")?;
    Ok(Some(name.into()))
}

/// Saves the theme's name. Reads the file again first, because another tfm may have changed it.
pub fn save_theme(path: &Path, name: &str) -> Result<(), String> {
    let mut file = read(path)?;
    // Something else under this name may be the user's work as well.
    theme(&file)?;
    set(&mut file, "theme", name.into());
    write(path, &file.to_string()).map_err(|e| e.to_string())
}

const UPDATES: &str = "check_for_updates";
const GIT_TREE: &str = "git_tree";

fn on_or_off(file: &DocumentMut, key: &str) -> Result<Option<bool>, String> {
    let Some(item) = file.get(key) else { return Ok(None) };
    item.as_bool().map(Some).ok_or(format!("{key} must be true or false"))
}

fn save_on_or_off(path: &Path, key: &str, on: bool) -> Result<(), String> {
    let mut file = read(path)?;
    on_or_off(&file, key)?;
    set(&mut file, key, on.into());
    write(path, &file.to_string()).map_err(|e| e.to_string())
}

/// Saves whether to look for new versions, as `save_theme` does the theme.
pub fn save_check_for_updates(path: &Path, on: bool) -> Result<(), String> {
    save_on_or_off(path, UPDATES, on)
}

/// Saves whether the Git panel shows a tree.
pub fn save_git_tree(path: &Path, on: bool) -> Result<(), String> {
    save_on_or_off(path, GIT_TREE, on)
}

/// Sets a value, and keeps the spaces and the comment around the old one.
fn set(file: &mut DocumentMut, key: &str, mut value: Value) {
    if let Some(old) = file.get(key).and_then(Item::as_value) {
        *value.decor_mut() = old.decor().clone();
    }
    file[key] = Item::Value(value);
}

/// The favorites, or `None` if the user never changed them.
fn favorites(file: &DocumentMut) -> Result<Option<Vec<Favorite>>, String> {
    let entries: Vec<&dyn TableLike> = match file.get("favorites") {
        None => return Ok(None),
        Some(Item::Value(Value::Array(list))) => {
            let table = |v| Value::as_inline_table(v).map(|t| t as &dyn TableLike);
            list.iter().map(table).collect::<Option<_>>().ok_or("favorites must have a path")?
        }
        // Written as [[favorites]].
        Some(Item::ArrayOfTables(tables)) => tables.iter().map(|t| t as &dyn TableLike).collect(),
        Some(_) => return Err("favorites must be a list".into()),
    };
    entries.into_iter().map(favorite).collect::<Result<_, _>>().map(Some)
}

fn favorite(entry: &dyn TableLike) -> Result<Favorite, String> {
    let path = entry.get("path").and_then(Item::as_str);
    let path = &*address::typed(path.ok_or("favorites must have a path in quotes")?);
    let below_home = path.strip_prefix('~');
    let in_home =
        below_home.is_some_and(|p| p.is_empty() || p.starts_with(std::path::is_separator));
    if !in_home && !Path::new(path).is_absolute() && !address::is_remote(Path::new(path)) {
        return Err(format!("the favorite \"{path}\" must be a full path"));
    }
    let mut favorite = Favorite::new(path.into());
    if let Some(name) = entry.get("name") {
        let name = name.as_str().ok_or("a favorite's name must be in quotes")?;
        if !name.is_empty() {
            favorite.name = name.into();
        }
    }
    Ok(favorite)
}

/// Changes the favorites. Reads the file again first, because another tfm may have changed them.
/// What else the file has for a favorite, such as comments, stays with it.
pub fn change_favorites(
    path: &Path,
    change: impl FnOnce(&mut Vec<Favorite>),
) -> Result<(), String> {
    let mut file = read(path)?;
    let in_file = favorites(&file)?;
    let old = in_file.clone().unwrap_or_else(|| Config::default().favorites);
    let mut list = old.clone();
    change(&mut list);
    if list == old {
        return Ok(());
    }
    let sources = sources(&in_file.unwrap_or_default(), &list);
    match file.get_mut("favorites") {
        Some(Item::ArrayOfTables(tables)) if !list.is_empty() => {
            *tables = changed_tables(tables, &list, &sources);
        }
        Some(Item::Value(Value::Array(array))) => {
            let decor = array.decor().clone();
            *array = changed_array(array, &list, &sources);
            *array.decor_mut() = decor;
        }
        _ => {
            file.remove("favorites");
            file["favorites"] = Item::from(changed_array(&Array::new(), &list, &sources));
        }
    }
    write(path, &file.to_string()).map_err(|e| e.to_string())
}

/// Which old favorite each new one was. A folder can be in the list twice, so those that are still
/// the same come first, and then those with a new name.
fn sources(old: &[Favorite], new: &[Favorite]) -> Vec<Option<usize>> {
    let mut used = vec![false; old.len()];
    let mut sources = vec![None; new.len()];
    let same: [fn(&Favorite, &Favorite) -> bool; 2] = [|a, b| a == b, |a, b| a.path == b.path];
    for same in same {
        for (source, favorite) in sources.iter_mut().zip(new).filter(|(s, _)| s.is_none()) {
            *source = (0..old.len()).find(|&i| !used[i] && same(&old[i], favorite));
            if let Some(i) = *source {
                used[i] = true;
            }
        }
    }
    sources
}

/// Spaces and comments between values.
fn text_of(raw: Option<&RawString>) -> &str {
    raw.and_then(RawString::as_str).unwrap_or_default()
}

/// Writes what is different into a favorite's entry.
fn update(entry: &mut dyn TableLike, favorite: &Favorite) {
    if self::favorite(entry).as_ref() == Ok(favorite) {
        return;
    }
    for (key, text) in [("name", &favorite.name), ("path", &favorite.path)] {
        let mut value = Value::from(text);
        match entry.get(key).and_then(Item::as_value) {
            Some(old) if old.as_str() == Some(text) => continue,
            Some(old) => *value.decor_mut() = old.decor().clone(),
            None => {
                // The space before the closing brace would end up before a comma.
                if let Some((_, Item::Value(last))) = entry.iter_mut().last()
                    && text_of(last.decor().suffix()).trim().is_empty()
                {
                    last.decor_mut().set_suffix("");
                }
            }
        }
        entry.insert(key, Item::Value(value));
    }
}

/// Reorders the tables of `[[favorites]]`.
fn changed_tables(
    old: &ArrayOfTables,
    list: &[Favorite],
    sources: &[Option<usize>],
) -> ArrayOfTables {
    /// Without a position, a table follows the one before it.
    fn forget_positions(table: &mut Table) {
        table.set_position(None);
        for (_, item) in table.iter_mut() {
            match item {
                Item::Table(t) => forget_positions(t),
                Item::ArrayOfTables(tables) => tables.iter_mut().for_each(forget_positions),
                _ => {}
            }
        }
    }
    let above = |t: &Table| text_of(t.decor().prefix()).to_string();
    let first = old.get(0);
    let mut tables = ArrayOfTables::new();
    for (favorite, source) in list.iter().zip(sources) {
        let mut table = source.and_then(|i| old.get(i)).cloned().unwrap_or_default();
        forget_positions(&mut table);
        update(&mut table, favorite);
        let text = above(&table);
        let text = text.trim_start_matches(['\r', '\n']);
        // An empty line between them, and before the first one if it had one.
        let gap = !tables.is_empty() || first.is_some_and(|t| above(t).starts_with(['\r', '\n']));
        table.decor_mut().set_prefix(format!("{}{text}", if gap { "\n" } else { "" }));
        if tables.is_empty() {
            table.set_position(first.and_then(Table::position));
        }
        tables.push(table);
    }
    tables
}

/// Writes the list with one favorite per line. A comment behind a favorite belongs to it, and so do
/// those on the lines above; for TOML both are just something between two values.
fn changed_array(old: &Array, list: &[Favorite], sources: &[Option<usize>]) -> Array {
    // What is before each value, and after the last one.
    let mut between = vec![String::new()];
    for value in old {
        if let Some(gap) = between.last_mut() {
            gap.push_str(text_of(value.decor().prefix()));
        }
        between.push(text_of(value.decor().suffix()).into());
    }
    if let Some(gap) = between.last_mut() {
        gap.push_str(text_of(Some(old.trailing())));
    }
    // The comment that belongs to what is before, and the lines that belong to what follows.
    let split = |gap: &String| {
        let (behind, above) = gap.split_once('\n').unwrap_or((gap, ""));
        let behind = match behind.trim() {
            "" => String::new(),
            comment => format!(" {comment}"),
        };
        // The last line is only the space before what follows.
        let above = above.rsplit_once('\n').map_or("", |(lines, _)| lines);
        let line =
            |l: &str| if l.trim().is_empty() { "\n".into() } else { format!("  {}\n", l.trim()) };
        let above: String =
            if above.is_empty() { String::new() } else { above.split('\n').map(line).collect() };
        (behind, above)
    };
    let between: Vec<(String, String)> = between.iter().map(split).collect();

    let mut array = Array::new();
    let mut behind = between[0].0.clone();
    for (favorite, source) in list.iter().zip(sources) {
        let entry = source.and_then(|i| Some((i, old.get(i)?.as_inline_table()?)));
        let mut table = entry.map(|(_, table)| table.clone()).unwrap_or_default();
        update(&mut table, favorite);
        let above = entry.map_or("", |(i, _)| &between[i].1);
        *table.decor_mut() = Decor::new(format!("{behind}\n{above}  "), "");
        array.push_formatted(table.into());
        behind = entry.map(|(i, _)| between[i + 1].0.clone()).unwrap_or_default();
    }
    let end = if old.is_empty() { &between[0].1 } else { &between[old.len()].1 };
    if !array.is_empty() || !behind.is_empty() || !end.is_empty() {
        array.set_trailing(format!("{behind}\n{end}"));
    }
    array.set_trailing_comma(!array.is_empty());
    array
}

fn servers(file: &DocumentMut) -> Result<Vec<Server>, String> {
    match file.get("servers") {
        None => Ok(Vec::new()),
        Some(Item::ArrayOfTables(tables)) => tables.iter().map(server).collect(),
        Some(_) => Err("servers must be written as [[servers]]".into()),
    }
}

fn server(table: &Table) -> Result<Server, String> {
    let text = |key: &str| match table.get(key) {
        None => Ok(None),
        Some(item) => match item.as_str() {
            Some(text) => Ok(Some(text.to_string()).filter(|t| !t.is_empty())),
            None => Err(format!("a server's {key} must be in quotes")),
        },
    };
    let host = text("host")?.ok_or("servers must have a host")?;
    let id = text("id")?;
    for name in [Some(&host), id.as_ref()].into_iter().flatten() {
        if !address::is_server_name(name) {
            return Err(format!("\"{}\" can't be a server", name.escape_debug()));
        }
    }
    let port = match table.get("port") {
        None => None,
        Some(item) => {
            let port = item.as_integer().and_then(|n| u16::try_from(n).ok()).filter(|n| *n > 0);
            Some(port.ok_or("a server's port must be a number from 1 to 65535")?)
        }
    };
    let (name, user, key, start) = (text("name")?, text("user")?, text("key")?, text("start")?);
    Ok(Server { id, host, name, user, port, key, start })
}

/// Changes the servers. Reads the file again first, because another tfm may have changed them. What
/// else the file has for a server stays with it.
pub fn change_servers(path: &Path, change: impl FnOnce(&mut Vec<Server>)) -> Result<(), String> {
    let mut file = read(path)?;
    let old = servers(&file)?;
    let mut list = old.clone();
    change(&mut list);
    if list == old {
        return Ok(());
    }
    let mut tables = match file.get_mut("servers") {
        Some(Item::ArrayOfTables(tables)) => std::mem::take(tables),
        _ => ArrayOfTables::new(),
    };
    // Those that are gone, from the end so that the others keep their numbers.
    for i in (0..old.len()).rev() {
        if !list.iter().any(|s| s.address() == old[i].address()) {
            tables.remove(i);
        }
    }
    for new in &list {
        let there = |t: &Table| server(t).is_ok_and(|s| s.address() == new.address());
        if let Some(table) = tables.iter_mut().find(|t| there(t)) {
            update_server(table, new);
        } else {
            let mut table = Table::new();
            // Right behind the last one, and not at the end of the file.
            let last = tables.iter().last().and_then(Table::position);
            table.set_position(last);
            table.decor_mut().set_prefix(if last.is_some() || !file.is_empty() {
                "\n"
            } else {
                ""
            });
            update_server(&mut table, new);
            tables.push(table);
        }
    }
    if tables.is_empty() {
        file.remove("servers");
    } else {
        file["servers"] = Item::ArrayOfTables(tables);
    }
    write(path, &file.to_string()).map_err(|e| e.to_string())
}

/// Writes what is different into a server's entry.
fn update_server(table: &mut Table, new: &Server) {
    let text = |value: &Option<String>| value.as_deref().map(Value::from);
    let port = new.port.map(|n| Value::from(i64::from(n)));
    for (key, value) in [
        ("id", text(&new.id)),
        ("host", Some(Value::from(&*new.host))),
        ("name", text(&new.name)),
        ("port", port),
        ("user", text(&new.user)),
        ("key", text(&new.key)),
        ("start", text(&new.start)),
    ] {
        let Some(mut value) = value else {
            table.remove(key);
            continue;
        };
        match table.get(key).and_then(Item::as_value) {
            Some(old) if old.as_str().is_some() && old.as_str() == value.as_str() => continue,
            Some(old) if old.as_integer().is_some() && old.as_integer() == value.as_integer() => {
                continue;
            }
            Some(old) => *value.decor_mut() = old.decor().clone(),
            None => {}
        }
        table.insert(key, Item::Value(value));
    }
}

/// A name for the paths of a new server, that none of the `taken` ones has.
pub fn new_id(name: &str, taken: &[&str]) -> String {
    let plain = |c: char| if c.is_ascii_alphanumeric() || c == '.' { c } else { '-' };
    let id: String = name.to_ascii_lowercase().chars().map(plain).collect();
    let parts: Vec<_> = id.split('-').filter(|p| !p.is_empty()).collect();
    let id = if parts.is_empty() { "server".into() } else { parts.join("-") };
    let numbered = (2u32..).map(|n| format!("{id}-{n}"));
    let free = |id: &String| address::is_server_name(id) && !taken.contains(&&**id);
    std::iter::once(id.clone()).chain(numbered).find(free).unwrap_or(id)
}

fn read(path: &Path) -> Result<DocumentMut, String> {
    match fs::read_to_string(path) {
        Ok(text) => text.parse().map_err(|e: toml_edit::TomlError| {
            // Its whole text has several lines, with a drawing of the place.
            let line = e.span().map(|s| text[..s.start.min(text.len())].matches('\n').count() + 1);
            let line = line.map(|n| format!("line {n}: ")).unwrap_or_default();
            format!("{line}{}", e.message().lines().next().unwrap_or("not valid TOML"))
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(DocumentMut::new()),
        Err(e) => Err(e.to_string()),
    }
}

/// Replaces the file in one step, so that it is never half written.
pub(crate) fn write(path: &Path, text: &str) -> io::Result<()> {
    // The file may be a link, for example into a folder with all the user's settings.
    let path = match fs::canonicalize(path) {
        Ok(real) => real,
        Err(_) if path.is_symlink() => {
            return Err(io::Error::other("the file is a link to a file that doesn't exist"));
        }
        Err(_) => path.to_path_buf(),
    };
    let folder = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = folder.join(format!(".{name}.{}.tmp", std::process::id()));
    let written = fs::write(&tmp, text).and_then(|()| {
        if let Ok(old) = path.metadata() {
            fs::set_permissions(&tmp, old.permissions())?;
        }
        fs::rename(&tmp, &path)
    });
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_into_a_new_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/tfm/config.toml");
        assert_eq!(load(&path), Ok(Config::default()));
        save_theme(&path, "Nord").unwrap();
        assert_eq!(load(&path).unwrap().theme.as_deref(), Some("Nord"));
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn keeps_everything_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text = "# Mine\ntheme = \"Nord\"  # the best\n\n[later]\nx = [1,  2]\n";
        fs::write(&path, text).unwrap();
        save_theme(&path, "Dracula").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text.replace("Nord", "Dracula"));
        // Before the first table, or else it would belong to that.
        fs::write(&path, "[later]\nx = 1\n").unwrap();
        save_theme(&path, "Nord").unwrap();
        assert_eq!(load(&path).unwrap().theme.as_deref(), Some("Nord"));
    }

    #[test]
    fn checks_for_updates_unless_told_not_to() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert!(load(&path).unwrap().check_for_updates);
        fs::write(&path, "check_for_updates = true # mine\n").unwrap();
        save_check_for_updates(&path, false).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "check_for_updates = false # mine\n");
        assert!(!load(&path).unwrap().check_for_updates);
        fs::write(&path, "check_for_updates = \"no\"\n").unwrap();
        assert_eq!(load(&path).unwrap_err(), "check_for_updates must be true or false");
        assert!(save_check_for_updates(&path, false).is_err());
        fs::write(&path, "").unwrap();
        assert!(load(&path).unwrap().git_tree);
        save_git_tree(&path, false).unwrap();
        assert!(!load(&path).unwrap().git_tree);
    }

    #[test]
    fn leaves_a_broken_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "x = 1\ntheme = Nord\n").unwrap();
        assert!(load(&path).unwrap_err().starts_with("line 2: "));
        assert!(save_theme(&path, "Dracula").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "x = 1\ntheme = Nord\n");
        fs::write(&path, "theme = 5\n").unwrap();
        assert!(load(&path).is_err() && save_theme(&path, "Nord").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_stays_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let (real, link) = (dir.path().join("real.toml"), dir.path().join("config.toml"));
        fs::write(&real, "").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        save_theme(&link, "Nord").unwrap();
        assert!(link.is_symlink());
        assert!(fs::read_to_string(&real).unwrap().contains("Nord"));
    }

    fn config(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, text).unwrap();
        (dir, path)
    }

    fn names(path: &Path) -> Vec<String> {
        load(path).unwrap().favorites.into_iter().map(|f| f.name).collect()
    }

    #[test]
    fn home_is_the_default_favorite() {
        let (_dir, path) = config("");
        let home = Favorite { name: "Home".into(), path: "~".into() };
        assert_eq!(load(&path).unwrap().favorites, [home]);
        fs::write(&path, "favorites = []\n").unwrap();
        assert!(load(&path).unwrap().favorites.is_empty());
    }

    #[test]
    fn changes_favorites() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/config.toml");
        change_favorites(&path, |f| f.push(Favorite::new("~/Work/tfm".into()))).unwrap();
        assert_eq!(names(&path), ["Home", "tfm"]);
        let text = "favorites = [\n  { name = \"Home\", path = \"~\" },\n  \
                    { name = \"tfm\", path = \"~/Work/tfm\" },\n]\n";
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        // Again, so not a copy that is kept somewhere.
        change_favorites(&path, |f| f.push(Favorite::new("~/x".into()))).unwrap();
        assert_eq!(names(&path), ["Home", "tfm", "x"]);
        change_favorites(&path, Vec::clear).unwrap();
        assert!(names(&path).is_empty());
    }

    #[test]
    fn favorites_written_as_tables_stay_tables() {
        let a = "# Work\n[[favorites]] # one\n# inside\npath = \"~/a/b\"  # why\n[favorites.more]\ny = 1 # sub\n";
        let b = "# Play\n[[favorites]]\nname = \"C\" # two\npath = \"~/c\"\n";
        let later = "[later]\nx = 1\n";
        let (_dir, path) = config(&format!("{a}\n{b}\n{later}"));
        assert_eq!(names(&path), ["b", "C"]);
        change_favorites(&path, |f| f.swap(0, 1)).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{b}\n{a}\n{later}"));
        change_favorites(&path, |f| {
            f[0].name = "D".into();
            f.push(Favorite::new("~/new".into()));
        })
        .unwrap();
        let new = "[[favorites]]\nname = \"new\"\npath = \"~/new\"\n";
        let b = b.replace("\"C\"", "\"D\"");
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{b}\n{a}\n{new}\n{later}"));
        change_favorites(&path, Vec::clear).unwrap();
        assert!(names(&path).is_empty());
        assert!(fs::read_to_string(&path).unwrap().ends_with(later));
    }

    #[test]
    fn comments_stay_with_their_favorite() {
        let file =
            |entries: &[&str]| format!("favorites = [ # all\n{}  # end\n]\n", entries.concat());
        let [a, b, c] = [
            "  # above\n  { path = \"~/a\" }, # A\n",
            "  { path = \"~/b\" }, # B\n",
            "  { path = \"~/c\" }, # C\n",
        ];
        type Change = fn(&mut Vec<Favorite>);
        let new = "  { name = \"d\", path = \"~/d\" },\n";
        let changes: [(Change, &[&str]); 5] = [
            (|f| f.push(Favorite::new("~/d".into())), &[a, b, c, new]),
            (|f| f.swap(0, 1), &[b, a, c]),
            (|f| drop(f.remove(0)), &[b, c]),
            (|f| drop(f.remove(2)), &[a, b]),
            (|f| f[1].name = "x".into(), &[a, "  { path = \"~/b\", name = \"x\" }, # B\n", c]),
        ];
        for (change, expected) in changes {
            let (_dir, path) = config(&file(&[a, b, c]));
            change_favorites(&path, change).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), file(expected));
        }
        // Without a comma after the last one.
        let (_dir, path) = config("favorites = [\n  { path = \"~/a\" } # A\n]\n");
        change_favorites(&path, |f| f.push(Favorite::new("~/d".into()))).unwrap();
        let text = format!("favorites = [\n  {{ path = \"~/a\" }}, # A\n{new}]\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn without_a_change_nothing_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        change_favorites(&path, |_| {}).unwrap();
        assert!(!path.exists());
        let text = "favorites = [{path=\"~/a\"}]\n";
        fs::write(&path, text).unwrap();
        change_favorites(&path, |f| f.swap(0, 0)).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn a_folder_can_be_in_the_list_twice() {
        let one = "{ name = \"1\", path = \"~/a\", icon = 1 }";
        let two = "{ name = \"2\", path = \"~/a\", icon = 2 }";
        let (_dir, path) = config(&format!("favorites = [{one}, {two}]\n"));
        change_favorites(&path, |f| {
            f.swap(0, 1);
            f[0].name = "3".into();
        })
        .unwrap();
        let two = two.replace("\"2\"", "\"3\"");
        let text = format!("favorites = [\n  {two},\n  {one},\n]\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn changing_favorites_keeps_the_rest() {
        let (_dir, path) = config(
            "# Mine\ntheme = \"Nord\"  # the best\nfavorites = [\n  # First\n  { path = \"~/a\", icon = 5 },\n  { path = \"~/b\" },\n]\n\n[later]\nx = [1,  2]\n",
        );
        change_favorites(&path, |f| {
            f.swap(0, 1);
            f[1].name = "New".into();
        })
        .unwrap();
        assert_eq!(names(&path), ["b", "New"]);
        let text = fs::read_to_string(&path).unwrap();
        for part in ["# Mine\ntheme = \"Nord\"  # the best\n", "# First\n", "icon = 5"] {
            assert!(text.contains(part), "{text}");
        }
        assert!(text.ends_with("]\n\n[later]\nx = [1,  2]\n"), "{text}");
    }

    #[test]
    fn rejects_wrong_favorites() {
        for wrong in ["5", "[1]", "[{ name = \"x\" }]", "[{ path = \"x\" }]", "[{ path = 1 }]"] {
            let text = format!("favorites = {wrong}\n");
            let (_dir, path) = config(&text);
            assert!(load(&path).is_err(), "{wrong}");
            assert!(change_favorites(&path, Vec::clear).is_err(), "{wrong}");
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn names_favorites_after_their_folder() {
        let name = |path: &str| Favorite::new(path.into()).name;
        assert_eq!(["~", "~/", "/", "~/a/b/"].map(name), ["Home", "Home", "/", "b"]);
    }

    #[test]
    fn a_favorite_can_be_on_a_server() {
        let (_dir, path) = config("favorites = [{ path = \"sftp://web/var/www\" }]\n");
        assert_eq!(names(&path), ["www"]);
        assert_eq!(Favorite::new("sftp://web".into()).name, "web");
    }

    const SERVERS: &str = "\
# Mine
[[servers]]
host = \"nas\" # a Host
name = \"Backup\"
start = \"/volume1/photos\"
later = 1

[[servers]]
id = \"customer\"
host = \"203.0.113.7\"
port = 2222
user = \"ftpuser\"
key = \"~/.ssh/customer\"

[other]
x = 1
";

    #[test]
    fn servers_round_trip() {
        let (_dir, path) = config(SERVERS);
        let servers = load(&path).unwrap().servers;
        let some = |s: &str| Some(s.to_string());
        let nas = Server {
            host: "nas".into(),
            name: some("Backup"),
            start: some("/volume1/photos"),
            ..Server::default()
        };
        let customer = Server {
            id: some("customer"),
            host: "203.0.113.7".into(),
            port: Some(2222),
            user: some("ftpuser"),
            key: some("~/.ssh/customer"),
            ..Server::default()
        };
        assert_eq!(servers, [nas, customer]);
        assert_eq!((servers[0].address(), servers[0].title()), ("nas", "Backup"));
        assert_eq!((servers[1].address(), servers[1].title()), ("customer", "customer"));

        change_servers(&path, |_| {}).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), SERVERS);
        change_servers(&path, |all| {
            all[0].start = Some("/x".into());
            all[1].port = None;
            all.push(Server { host: "web".into(), user: Some("me".into()), ..Server::default() });
        })
        .unwrap();
        let changed = SERVERS
            .replace("/volume1/photos", "/x")
            .replace("port = 2222\n", "")
            .replace("\n[other]", "\n[[servers]]\nhost = \"web\"\nuser = \"me\"\n\n[other]");
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    }

    #[test]
    fn removing_servers() {
        let (_dir, path) = config(SERVERS);
        change_servers(&path, |all| drop(all.remove(0))).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("nas") && text.contains("[[servers]]\nid = \"customer\""), "{text}");
        change_servers(&path, Vec::clear).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("servers") && text.contains("[other]\nx = 1"), "{text}");
        assert!(load(&path).unwrap().servers.is_empty());
    }

    #[test]
    fn rejects_wrong_servers() {
        let long = "[[servers]]\nhost = \"a\"\n";
        for wrong in [
            "servers = 5\n".to_string(),
            "[[servers]]\nname = \"x\"\n".into(),
            "[[servers]]\nhost = \"-oProxyCommand=x\"\n".into(),
            format!("{long}id = \"a/b\"\n"),
            format!("{long}port = 0\n"),
            format!("{long}port = 70000\n"),
            format!("{long}user = 1\n"),
        ] {
            let (_dir, path) = config(&wrong);
            assert!(load(&path).is_err(), "{wrong}");
            assert!(change_servers(&path, Vec::clear).is_err(), "{wrong}");
            assert_eq!(fs::read_to_string(&path).unwrap(), wrong);
        }
    }

    #[test]
    fn ids_are_unique() {
        assert_eq!(new_id("My NAS", &[]), "my-nas");
        assert_eq!(new_id("My NAS", &["my-nas", "my-nas-2"]), "my-nas-3");
        assert_eq!(new_id("--\u{1f600}--", &[]), "server");
        assert_eq!(new_id("203.0.113.7", &[]), "203.0.113.7");
    }
}
