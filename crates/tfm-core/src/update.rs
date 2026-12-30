//! New versions of tfm: which is the latest, when to ask, and how this one was installed.

use crate::config;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::time::SystemTime;
use toml_edit::{DocumentMut, value};

/// GitHub redirects this to the page of the latest release.
const LATEST: &str = "https://github.com/pbeast/tfm/releases/latest";
const RELEASE: &str = "https://github.com/pbeast/tfm/releases/tag/v";
/// How long to wait after an answer, and after a check without one, in seconds.
const INTERVAL: u64 = 4 * 60 * 60;
const RETRY: u64 = 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u64, pub u64, pub u64);

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

impl FromStr for Version {
    type Err = ();

    /// Exactly three numbers.
    fn from_str(text: &str) -> Result<Version, ()> {
        let number = |part: &str| {
            // `parse` also takes a plus sign.
            let digits = part.bytes().all(|b| b.is_ascii_digit());
            part.parse().ok().filter(|_| digits).ok_or(())
        };
        match text.split('.').collect::<Vec<_>>()[..] {
            [major, minor, patch] => Ok(Version(number(major)?, number(minor)?, number(patch)?)),
            _ => Err(()),
        }
    }
}

/// The version of this program.
pub fn current() -> Version {
    env!("CARGO_PKG_VERSION").parse().unwrap_or(Version(0, 0, 0))
}

/// The page that says what is new in a version.
pub fn release_page(version: Version) -> String {
    format!("{RELEASE}{version}")
}

/// Asks GitHub for the latest version. Takes up to 10 seconds.
///
/// Uses the system's curl, which spares tfm a library for HTTPS.
pub fn fetch_latest() -> Result<Version, String> {
    let (curl, nowhere) = if cfg!(windows) {
        // Not just "curl", which could be a program in the current folder.
        let system = std::env::var_os("SystemRoot").unwrap_or(r"C:\Windows".into());
        (Path::new(&system).join(r"System32\curl.exe"), "NUL")
    } else {
        ("/usr/bin/curl".into(), "/dev/null")
    };
    let output = Command::new(curl)
        .args(["--silent", "--show-error", "--head", "--no-location", "--proto", "=https"])
        .args(["--max-time", "10", "--output", nowhere, "--write-out", "%{redirect_url}", LATEST])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Can't start curl: {e}"))?;
    if !output.status.success() {
        return Err("GitHub can't be reached".into());
    }
    let redirect = String::from_utf8_lossy(&output.stdout);
    latest_from(&redirect).ok_or("GitHub's answer has no version".into())
}

/// The version in the address of a release's page.
fn latest_from(redirect: &str) -> Option<Version> {
    redirect.strip_prefix(RELEASE)?.parse().ok()
}

/// The version of an installed tfm.
pub fn version_of(program: &Path) -> Option<Version> {
    let output = Command::new(program).arg("--version").stdin(Stdio::null()).output().ok()?;
    String::from_utf8_lossy(&output.stdout).trim().strip_prefix("tfm ")?.parse().ok()
}

/// Seconds since 1970.
pub fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// What tfm remembers about new versions until the next start.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct State {
    /// When GitHub was last asked, in seconds since 1970.
    pub checked: Option<u64>,
    /// Whether it answered.
    pub answered: bool,
    /// The latest version, as far as tfm knows.
    pub latest: Option<Version>,
}

impl State {
    /// Nothing, if the file is missing or damaged.
    pub fn load(path: &Path) -> State {
        let text = fs::read_to_string(path).unwrap_or_default();
        let file: DocumentMut = text.parse().unwrap_or_default();
        let checked = file.get("checked").and_then(|c| c.as_integer());
        State {
            checked: checked.and_then(|n| n.try_into().ok()),
            answered: file.get("answered").and_then(|a| a.as_bool()).unwrap_or(false),
            latest: file.get("latest").and_then(|l| l.as_str()?.parse().ok()),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut file = DocumentMut::new();
        if let Some(checked) = self.checked.and_then(|n| i64::try_from(n).ok()) {
            file["checked"] = value(checked);
            file["answered"] = value(self.answered);
        }
        if let Some(latest) = self.latest {
            file["latest"] = value(latest.to_string());
        }
        config::write(path, &file.to_string())
    }

    /// Whether to ask again. Also if the last time is in the future, because the clock was set back.
    pub fn is_due(&self, now: u64) -> bool {
        let wait = if self.answered { INTERVAL } else { RETRY };
        self.checked.is_none_or(|last| last > now || now - last >= wait)
    }
}

/// Where the state is, unless the system doesn't say where the user's folder is.
pub fn default_state_path() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        config::folder_from("LOCALAPPDATA")
    } else {
        config::folder_from("XDG_STATE_HOME")
            .or_else(|| Some(config::folder_from("HOME")?.join(".local/state")))
    };
    Some(base?.join("tfm").join("update.toml"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    Homebrew {
        /// Such as `/opt/homebrew`.
        prefix: PathBuf,
    },
    Scoop,
    Other,
}

/// How a program was installed, by its path without links.
pub fn installed(exe: &Path) -> Installed {
    let parts: Vec<_> = exe.components().map(|c| c.as_os_str()).collect();
    let find = |folder: &str| {
        parts.windows(2).position(|p| p[0].eq_ignore_ascii_case(folder) && p[1] == "tfm")
    };
    if cfg!(windows) {
        return if find("apps").is_some() { Installed::Scoop } else { Installed::Other };
    }
    match find("Cellar") {
        Some(i) => Installed::Homebrew { prefix: parts[..i].iter().collect() },
        None => Installed::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_as_numbers() {
        let v = |s: &str| s.parse::<Version>();
        assert!(v("0.10.0").unwrap() > v("0.9.9").unwrap());
        assert_eq!(v("1.2.3").unwrap().to_string(), "1.2.3");
        for bad in ["", "1.2", "1.2.3.4", "1.2.3-beta", "+1.2.3", "1.2.x", "v1.2.3"] {
            assert!(v(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_the_address_of_a_release_has_a_version() {
        let page = "https://github.com/pbeast/tfm/releases/tag/v";
        assert_eq!(latest_from(&format!("{page}0.3.0")), Some(Version(0, 3, 0)));
        for bad in [
            "",
            "https://login.hotel.example/",
            "https://evil.example/pbeast/tfm/releases/tag/v9.9.9",
            "https://github.com/pbeast/tfm/releases/tag/v1.0.0-beta",
            "https://github.com/pbeast/tfm/releases",
        ] {
            assert_eq!(latest_from(bad), None, "{bad}");
        }
    }

    #[test]
    fn checks_every_four_hours_and_an_hour_after_a_failure() {
        const HOUR: u64 = 60 * 60;
        let at = |checked, answered| State { checked, answered, latest: None };
        assert!(at(None, false).is_due(1000));
        assert!(!at(Some(1000), true).is_due(1000 + 4 * HOUR - 1));
        assert!(at(Some(1000), true).is_due(1000 + 4 * HOUR));
        assert!(!at(Some(1000), false).is_due(1000 + HOUR - 1));
        assert!(at(Some(1000), false).is_due(1000 + HOUR));
        assert!(at(Some(5000), true).is_due(1000), "the clock was set back");
    }

    #[test]
    fn the_state_survives_a_restart_but_not_damage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/update.toml");
        let state = State { checked: Some(1000), answered: true, latest: Some(Version(0, 3, 0)) };
        state.save(&path).unwrap();
        assert_eq!(State::load(&path), state);
        fs::write(&path, "checked = {").unwrap();
        assert_eq!(State::load(&path), State::default());
    }

    #[cfg(unix)]
    #[test]
    fn knows_how_it_was_installed() {
        let brew = |p: &str| Installed::Homebrew { prefix: p.into() };
        assert_eq!(
            installed("/opt/homebrew/Cellar/tfm/0.2.1/bin/tfm".as_ref()),
            brew("/opt/homebrew")
        );
        assert_eq!(installed("/usr/local/Cellar/tfm/0.2.1/bin/tfm".as_ref()), brew("/usr/local"));
        for other in [
            "/Users/me/.cargo/bin/tfm",
            "/Users/me/tfm/target/release/tfm",
            "/x/Cellar/other/1/bin/tfm",
        ] {
            assert_eq!(installed(other.as_ref()), Installed::Other, "{other}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn knows_scoop() {
        for path in
            [r"C:\Users\me\scoop\apps\tfm\current\tfm.exe", r"D:\Tools\Apps\tfm\0.2.1\tfm.exe"]
        {
            assert_eq!(installed(path.as_ref()), Installed::Scoop, "{path}");
        }
    }
}
