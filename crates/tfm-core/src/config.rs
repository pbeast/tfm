//! The configuration file. tfm changes only its own settings in it, and leaves alone a file that
//! it can't read.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, Value};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// The name of the theme.
    pub theme: Option<String>,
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
    Ok(Config { theme: theme(&read(path)?)? })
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
}
