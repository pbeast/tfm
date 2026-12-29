//! The configuration file. tfm changes only its own settings in it, and leaves alone a file that
//! it can't read.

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
    /// In the user's order.
    pub favorites: Vec<Favorite>,
}

impl Default for Config {
    fn default() -> Config {
        Config { theme: None, favorites: vec![Favorite::new("~".into())] }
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

/// Where the file is, unless the system doesn't say where the user's folder is.
pub fn default_path() -> Option<PathBuf> {
    let folder = |name: &str| {
        std::env::var_os(name).map(PathBuf::from).filter(|p: &PathBuf| p.is_absolute())
    };
    let base = if cfg!(windows) {
        folder("APPDATA")
    } else {
        folder("XDG_CONFIG_HOME").or_else(|| Some(folder("HOME")?.join(".config")))
    };
    Some(base?.join("tfm").join("config.toml"))
}

/// Reads the settings. Without a file, all have their defaults.
pub fn load(path: &Path) -> Result<Config, String> {
    let file = read(path)?;
    let mut config = Config { theme: theme(&file)?, ..Config::default() };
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
    let mut value = Value::from(name);
    if let Some(old) = file.get("theme").and_then(Item::as_value) {
        // Spaces and a comment around the old value.
        *value.decor_mut() = old.decor().clone();
    }
    file["theme"] = Item::Value(value);
    write(path, &file.to_string()).map_err(|e| e.to_string())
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
    let path = path.ok_or("favorites must have a path in quotes")?;
    let below_home = path.strip_prefix('~');
    let in_home =
        below_home.is_some_and(|p| p.is_empty() || p.starts_with(std::path::is_separator));
    if !in_home && !Path::new(path).is_absolute() {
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
fn write(path: &Path, text: &str) -> io::Result<()> {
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
    let tmp = folder.join(format!(".config.toml.{}.tmp", std::process::id()));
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
}
