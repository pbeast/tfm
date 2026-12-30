//! Git repositories, through the installed `git`, so that the user's settings, hooks and passwords
//! work as in the terminal.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// Why there is no answer from git.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// Git isn't installed.
    NoGit,
    /// What git said.
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Modified,
    Added,
    Deleted,
    Renamed,
    /// Not known to git yet.
    New,
    Conflict,
}

/// A changed file. Paths are relative to the root of the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    pub path: PathBuf,
    /// The name before renaming.
    pub old_path: Option<PathBuf>,
    pub change: Change,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Head {
    Branch(String),
    /// No branch, but a commit: the start of its id.
    Detached(String),
}

/// The branch that this one is pulled from and pushed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upstream {
    None,
    /// It is set, but doesn't exist (any more).
    Gone,
    At {
        ahead: usize,
        behind: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub root: PathBuf,
    pub head: Head,
    /// The current commit. None before the first one.
    pub oid: Option<String>,
    pub upstream: Upstream,
    pub conflicts: Vec<Changed>,
    pub staged: Vec<Changed>,
    /// Changes that aren't staged, and new files.
    pub changes: Vec<Changed>,
}

impl Status {
    /// Whether the branch has no commits yet.
    pub fn unborn(&self) -> bool {
        self.oid.is_none()
    }

    /// How many files have changes. One with staged and other changes counts once.
    pub fn changed_files(&self) -> usize {
        let all = self.conflicts.iter().chain(&self.staged).chain(&self.changes);
        all.map(|f| &f.path).collect::<HashSet<_>>().len()
    }
}

/// Where git is. None if it isn't installed.
fn program() -> Option<&'static Path> {
    static PROGRAM: OnceLock<Option<PathBuf>> = OnceLock::new();
    PROGRAM.get_or_init(|| find("git").filter(|p| works(p))).as_deref()
}

/// Looks for a program in `PATH`, but never in the current folder.
fn find(name: &str) -> Option<PathBuf> {
    let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let folders = std::env::var_os("PATH")?;
    let mut places =
        std::env::split_paths(&folders).filter(|f| f.is_absolute()).map(|f| f.join(&name));
    places.find(|p| p.is_file())
}

/// Without Apple's command line tools, `/usr/bin/git` only opens a window that offers them.
fn works(git: &Path) -> bool {
    if !cfg!(target_os = "macos") || git != Path::new("/usr/bin/git") {
        return true;
    }
    let mut tools = Command::new("/usr/bin/xcode-select");
    tools.arg("-p").stdin(Stdio::null()).output().is_ok_and(|out| out.status.success())
}

/// A git command that only reads. It takes no locks, so it can't disturb another git, and it
/// doesn't start the file watcher that a repository may name in its settings.
pub(crate) fn query(folder: &Path) -> Result<Command, Problem> {
    let mut command = Command::new(program().ok_or(Problem::NoGit)?);
    command
        .args(["--no-optional-locks", "--literal-pathspecs", "-c", "core.fsmonitor=false"])
        .current_dir(folder)
        // Messages in English, to recognize them.
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    Ok(command)
}

pub(crate) fn output(mut command: Command) -> Result<Vec<u8>, Problem> {
    let out = command.output().map_err(|e| Problem::Failed(format!("Can't start git: {e}")))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    Err(Problem::Failed(String::from_utf8_lossy(&out.stderr).trim().to_string()))
}

/// The nearest folder that looks like the root of a repository. Runs nothing.
pub fn find_repository(folder: &Path) -> Option<&Path> {
    folder.ancestors().find(|f| f.join(".git").exists())
}

/// The state of the repository that the folder is in, if it is in one.
pub fn status(folder: &Path) -> Result<Option<Status>, Problem> {
    let mut command = query(folder)?;
    command.args(["rev-parse", "--show-toplevel"]);
    let root = match output(command) {
        Ok(root) => root,
        // The second is what it says inside the folder `.git`.
        Err(Problem::Failed(e))
            if e.contains("not a git repository") || e.contains("must be run in a work tree") =>
        {
            return Ok(None);
        }
        // For example, the repository belongs to another user.
        Err(e) => return Err(e),
    };
    let root = path(root.strip_suffix(b"\n").unwrap_or(&root));
    let mut command = query(&root)?;
    command.args(["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"]);
    let out = output(command)?;
    Ok(Some(parse(root, &out)))
}

/// A path as git writes it.
fn path(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    let text: OsString = std::os::unix::ffi::OsStringExt::from_vec(bytes.to_vec());
    #[cfg(not(unix))]
    let text: OsString = String::from_utf8_lossy(bytes).into_owned().into();
    text.into()
}

/// Reads the output of `git status --porcelain=v2 --branch -z`.
fn parse(root: PathBuf, out: &[u8]) -> Status {
    let mut status = Status {
        root,
        head: Head::Detached(String::new()),
        oid: None,
        upstream: Upstream::None,
        conflicts: Vec::new(),
        staged: Vec::new(),
        changes: Vec::new(),
    };
    let mut records = out.split(|b| *b == 0);
    while let Some(record) = records.next() {
        // The path is the last field, and can contain spaces.
        let field = |n: usize| record.splitn(n + 1, |b| *b == b' ').nth(n).unwrap_or_default();
        match record.first() {
            Some(b'#') => header(&mut status, &String::from_utf8_lossy(record)),
            Some(b'1') => add(&mut status, field(1), path(field(8)), None),
            Some(b'2') => {
                let old = records.next().map(path);
                add(&mut status, field(1), path(field(9)), old);
            }
            Some(b'u') => status.conflicts.push(Changed {
                path: path(field(10)),
                old_path: None,
                change: Change::Conflict,
            }),
            Some(b'?') => status.changes.push(Changed {
                path: path(field(1)),
                old_path: None,
                change: Change::New,
            }),
            _ => {}
        }
    }
    // Git lists new files last. By name, a folder's files stay together.
    status.changes.sort_by(|a, b| a.path.cmp(&b.path));
    status
}

fn header(status: &mut Status, line: &str) {
    let Some((name, value)) = line.trim_start_matches("# ").split_once(' ') else { return };
    match name {
        "branch.oid" if value != "(initial)" => status.oid = Some(value.into()),
        "branch.head" if value == "(detached)" => {
            let id = status.oid.as_deref().unwrap_or_default();
            status.head = Head::Detached(id.chars().take(7).collect());
        }
        "branch.head" => status.head = Head::Branch(value.into()),
        // `branch.ab` follows if there is something to compare.
        "branch.upstream" if status.oid.is_some() => status.upstream = Upstream::Gone,
        "branch.ab" => {
            let mut numbers =
                value.split(' ').map(|n| n.trim_start_matches(['+', '-']).parse().unwrap_or(0));
            let mut next = || numbers.next().unwrap_or(0);
            status.upstream = Upstream::At { ahead: next(), behind: next() };
        }
        _ => {}
    }
}

/// Adds a file by git's two letters for it: what is staged, and what isn't.
fn add(status: &mut Status, letters: &[u8], path: PathBuf, old: Option<PathBuf>) {
    let change = |letter: Option<&u8>| {
        Some(match letter? {
            b'.' => return None,
            b'A' => Change::Added,
            b'D' => Change::Deleted,
            b'R' | b'C' => Change::Renamed,
            _ => Change::Modified,
        })
    };
    let file = |change: Change| {
        let old_path = old.clone().filter(|_| change == Change::Renamed);
        Changed { path: path.clone(), old_path, change }
    };
    status.staged.extend(change(letters.first()).map(file));
    status.changes.extend(change(letters.get(1)).map(file));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(files: &[Changed]) -> Vec<&str> {
        files.iter().map(|f| f.path.to_str().unwrap()).collect()
    }

    #[test]
    fn parses_every_kind_of_record() {
        let out = b"# branch.oid 1234567890\0# branch.head dev\0# branch.upstream origin/dev\0\
            # branch.ab +1 -2\0\
            1 MM N... 100644 100644 100644 a a both.rs\0\
            2 R. N... 100644 100644 100644 a a R100 new name\0old name\0\
            u UU N... 100644 100644 100644 100644 a b c clash\0? -new\nfile\0";
        let s = parse("/r".into(), out);
        assert_eq!(s.head, Head::Branch("dev".into()));
        assert_eq!(s.oid.as_deref(), Some("1234567890"));
        assert_eq!(s.upstream, Upstream::At { ahead: 1, behind: 2 });
        assert_eq!(paths(&s.staged), ["both.rs", "new name"]);
        assert_eq!(s.staged[1].old_path.as_deref(), Some(Path::new("old name")));
        assert_eq!(s.staged[1].change, Change::Renamed);
        assert_eq!(paths(&s.changes), ["-new\nfile", "both.rs"]);
        assert_eq!(s.changes[0].change, Change::New);
        assert_eq!(paths(&s.conflicts), ["clash"]);
        assert_eq!(s.changed_files(), 4);
    }
}
