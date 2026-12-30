//! The names of servers in the user's ssh configuration, to choose from. What the settings there
//! mean is up to ssh; this only finds enough to show them.

use super::address::is_server_name;
use crate::mask::matches;
use std::fs;
use std::path::{Path, PathBuf};

/// A server that `~/.ssh/config` has a `Host` for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Host {
    pub name: String,
    pub hostname: Option<String>,
    pub user: Option<String>,
}

/// As in ssh itself.
const MAX_DEPTH: usize = 16;

/// Where the user's configuration is.
pub fn default_path() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    Some(PathBuf::from(home).join(".ssh").join("config"))
}

/// Reads a configuration and what it includes. Files that can't be read have no servers.
pub fn read(config: &Path) -> Vec<Host> {
    let mut hosts = Vec::new();
    read_into(config, config.parent().unwrap_or(Path::new("")), MAX_DEPTH, &mut hosts);
    let mut seen = std::collections::HashSet::new();
    // ssh uses what it finds first.
    hosts.retain(|h: &Host| seen.insert(h.name.clone()));
    hosts
}

fn read_into(config: &Path, base: &Path, depth: usize, hosts: &mut Vec<Host>) {
    let Ok(text) = fs::read(config) else { return };
    // Those of the current `Host` line.
    let mut current = 0..0;
    for line in String::from_utf8_lossy(&text).lines() {
        let mut words = words(line).into_iter();
        let Some(key) = words.next() else { continue };
        match key.to_ascii_lowercase().as_str() {
            "host" => {
                let start = hosts.len();
                let pattern = |name: &String| name.contains(['*', '?', '!']);
                let names = words.filter(|name| !pattern(name) && is_server_name(name));
                hosts.extend(names.map(|name| Host { name, ..Host::default() }));
                current = start..hosts.len();
            }
            "match" => current = 0..0,
            "include" if depth > 0 => {
                for file in words.flat_map(|pattern| files(&pattern, base)) {
                    read_into(&file, base, depth - 1, hosts);
                }
            }
            key @ ("hostname" | "user") => {
                let Some(value) = words.next() else { continue };
                for host in &mut hosts[current.clone()] {
                    let field = if key == "user" { &mut host.user } else { &mut host.hostname };
                    field.get_or_insert_with(|| value.clone());
                }
            }
            _ => {}
        }
    }
}

/// The words of a line, where the first may be followed by `=`, and quotes keep spaces together.
fn words(line: &str) -> Vec<String> {
    let line = line.trim();
    let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
    let (key, rest) = line.split_at(end);
    if key.is_empty() || key.starts_with('#') {
        return Vec::new();
    }
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest);
    let mut words = vec![key.to_string()];
    let (mut word, mut quoted, mut started) = (String::new(), false, false);
    for c in rest.chars() {
        match c {
            '"' => (quoted, started) = (!quoted, true),
            '#' if !quoted && !started => break,
            c if c.is_whitespace() && !quoted => {
                if std::mem::take(&mut started) {
                    words.push(std::mem::take(&mut word));
                }
            }
            c => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// The files that an `Include` means, with `*` and `?` in the last part of the path.
fn files(pattern: &str, base: &Path) -> Vec<PathBuf> {
    let path = match pattern.strip_prefix("~/") {
        // The configuration is in a folder of the user's own folder.
        Some(rest) => base.parent().unwrap_or(base).join(rest),
        None => base.join(pattern),
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if !name.contains(['*', '?']) {
        return vec![path];
    }
    let Some(items) = path.parent().and_then(|dir| fs::read_dir(dir).ok()) else {
        return Vec::new();
    };
    let fits = |path: &PathBuf| {
        let found = path.file_name().unwrap_or_default().to_string_lossy();
        matches(&name, &found) && (name.starts_with('.') || !found.starts_with('.'))
    };
    let mut files: Vec<_> = items.flatten().map(|item| item.path()).filter(fits).collect();
    files.sort();
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn names(hosts: &[Host]) -> Vec<&str> {
        hosts.iter().map(|h| &*h.name).collect()
    }

    #[test]
    fn finds_names_and_includes() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("conf.d")).unwrap();
        let text = "User everyone\n# Host no\nInclude conf.d/*.conf\n\
            Host web www\n  HostName web.example.com\n  user = deploy\n\
            hOST=\"my nas\"\n\tHostname \"10.0.0.1\"\n\
            Match host x\n  User matched\nHost last\nHost web\n  User second\n";
        fs::write(dir.path().join("config"), text).unwrap();
        fs::write(dir.path().join("conf.d/a.conf"), "Host included\n User inc\n").unwrap();
        fs::write(dir.path().join("conf.d/b.txt"), "Host not-this\n").unwrap();
        let hosts = read(&dir.path().join("config"));
        assert_eq!(names(&hosts), ["included", "web", "www", "my nas", "last"]);
        let about = |i: usize| (hosts[i].user.as_deref(), hosts[i].hostname.as_deref());
        assert_eq!(about(0), (Some("inc"), None));
        assert_eq!(about(1), (Some("deploy"), Some("web.example.com")));
        assert_eq!(about(2), about(1));
        assert_eq!(about(3), (None, Some("10.0.0.1")));
        assert_eq!(about(4), (None, None));
    }

    #[test]
    fn leaves_out_patterns() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        fs::write(&config, "Host * web? !not a/b -x real\n HostName h\nHost *\n User u\n").unwrap();
        assert_eq!(names(&read(&config)), ["real"]);
    }

    #[test]
    fn an_include_of_itself_ends() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        fs::write(&config, "Include config\nHost a\n").unwrap();
        assert_eq!(names(&read(&config)), ["a"]);
    }

    #[test]
    fn without_a_file_there_are_none() {
        assert!(read(Path::new("/none/config")).is_empty());
    }
}
