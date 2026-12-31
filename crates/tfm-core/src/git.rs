//! Git repositories, through the installed `git`, so that the user's settings, hooks and passwords
//! work as in the terminal.

pub mod history;
pub mod pulls;

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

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

impl Change {
    pub fn letter(self) -> char {
        match self {
            Change::Modified => 'M',
            Change::Added => 'A',
            Change::Deleted => 'D',
            Change::Renamed => 'R',
            Change::New => 'U',
            Change::Conflict => '!',
        }
    }
}

/// Which list of a [`Status`] a file is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
    Conflicts,
    Staged,
    Changes,
}

/// A changed file. Paths are relative to the root of the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    pub path: PathBuf,
    /// The name before renaming.
    pub old_path: Option<PathBuf>,
    pub change: Change,
    /// A submodule with changes that aren't committed in it, but with the commit that this
    /// repository expects. Staging it does nothing.
    pub only_inside: bool,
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
    /// The latest known commit of the upstream.
    pub upstream_oid: Option<String>,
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

    pub fn section(&self, section: Section) -> &[Changed] {
        match section {
            Section::Conflicts => &self.conflicts,
            Section::Staged => &self.staged,
            Section::Changes => &self.changes,
        }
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
        // In a clone without all objects, git would ask the server for them, with the programs that
        // the repository names for that.
        .env("GIT_NO_LAZY_FETCH", "1")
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
    let untracked = if hides_new_files(&root) { "no" } else { "all" };
    let mut command = query(&root)?;
    command.args(["status", "--porcelain=v2", "--branch", "-z"]);
    command.arg(format!("--untracked-files={untracked}"));
    let out = output(command)?;
    let mut status = parse(root, &out);
    if matches!(status.upstream, Upstream::At { .. }) {
        status.upstream_oid = upstream_oid(&status.root);
    }
    Ok(Some(status))
}

/// `git status` doesn't tell this.
fn upstream_oid(root: &Path) -> Option<String> {
    let mut command = query(root).ok()?;
    command.args(["rev-parse", "--quiet", "--verify", "@{upstream}"]);
    Some(String::from_utf8_lossy(&output(command).ok()?).trim().into())
}

/// Whether the user doesn't want to see files that git doesn't know, for example in a home folder.
fn hides_new_files(root: &Path) -> bool {
    let Ok(mut command) = query(root) else { return false };
    command.args(["config", "--get", "status.showUntrackedFiles"]);
    let value = output(command).unwrap_or_default();
    let value = String::from_utf8_lossy(&value).trim().to_ascii_lowercase();
    ["no", "false", "off", "0"].contains(&value.as_str())
}

/// Runs a command that takes the names of files from its input, because there can be more than fit
/// in a command line. Renaming a file concerns both of its names.
fn about(
    root: &Path,
    args: &[&str],
    files: &[Changed],
    cancel: &AtomicBool,
) -> Result<(), Problem> {
    // Without names, git would take everything.
    if files.is_empty() {
        return Ok(());
    }
    let mut names = Vec::new();
    for name in files.iter().flat_map(|f| f.old_path.iter().chain([&f.path])) {
        names.extend_from_slice(&bytes(name));
        names.push(0);
    }
    let mut command = query(root)?;
    command.args(args).args(["--pathspec-from-file=-", "--pathspec-file-nul"]);
    // However long it takes: the user can stop it.
    output_unless(command, Some(names), cancel, Duration::MAX).map(drop)
}

/// Puts changes into the next commit. For a conflict, this says that it is resolved.
pub fn stage(root: &Path, files: &[Changed], cancel: &AtomicBool) -> Result<(), Problem> {
    about(root, &["add", "--all"], files, cancel)
}

/// Takes changes out of the next commit. The files stay as they are.
pub fn unstage(root: &Path, files: &[Changed], cancel: &AtomicBool) -> Result<(), Problem> {
    // Unlike `git restore`, this also works before the first commit.
    about(root, &["reset", "--quiet"], files, cancel)
}

/// No programs that a repository may name in its settings, and no colours.
const PLAIN: [&str; 3] = ["--no-ext-diff", "--no-textconv", "--no-color"];

/// What changed in a file, as a patch.
pub fn diff(
    root: &Path,
    file: &Changed,
    section: Section,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, Problem> {
    let mut command = query(root)?;
    allow_network(&mut command, root);
    command.args(["-c", "core.quotePath=false", "diff"]).args(PLAIN);
    if section == Section::Staged {
        command.arg("--cached");
    }
    command.arg("--").args(&file.old_path).arg(&file.path);
    output_unless(command, None, cancel, PATIENCE)
}

/// A git command that the user watches in the terminal, so git can ask questions there and
/// everything works as if they had typed it.
fn command(root: &Path) -> Result<Command, Problem> {
    let mut command = Command::new(program().ok_or(Problem::NoGit)?);
    command.current_dir(root);
    Ok(command)
}

/// What commits the staged changes, or all of them. Without a message, git opens the editor.
pub fn commit_commands(root: &Path, message: &str, all: bool) -> Result<Vec<Command>, Problem> {
    let mut commands = Vec::new();
    if all {
        let mut add = command(root)?;
        // Not files that the status doesn't show.
        add.args(["add", if hides_new_files(root) { "--update" } else { "--all" }]);
        commands.push(add);
    }
    let mut commit = command(root)?;
    commit.arg("commit");
    if !message.trim().is_empty() {
        commit.arg(format!("--message={message}"));
    }
    commands.push(commit);
    Ok(commands)
}

/// Merges or rebases, whichever the user has set.
pub fn pull_command(root: &Path) -> Result<Command, Problem> {
    let mut pull = command(root)?;
    pull.arg("pull");
    Ok(pull)
}

/// Pushes the branch, to a remote that doesn't have it yet if `publish_to` is given.
pub fn push_command(root: &Path, publish_to: Option<&str>) -> Result<Command, Problem> {
    let mut push = command(root)?;
    push.arg("push");
    if let Some(remote) = publish_to {
        push.args(["--set-upstream", remote, "HEAD"]);
    }
    Ok(push)
}

pub fn remotes(root: &Path) -> Result<Vec<String>, Problem> {
    let mut command = query(root)?;
    command.arg("remote");
    let out = output(command)?;
    Ok(String::from_utf8_lossy(&out).lines().map(String::from).collect())
}

/// Whether a merge is waiting for its commit.
pub fn is_merging(root: &Path) -> bool {
    let Ok(mut command) = query(root) else { return false };
    command.args(["rev-parse", "--quiet", "--verify", "MERGE_HEAD"]);
    output(command).is_ok()
}

/// Asks the remote what is new, without changing any files or branches. It never asks for a
/// password, and gives up after a minute, or when `cancel` is set.
pub fn fetch(root: &Path, cancel: &AtomicBool) -> Result<(), Problem> {
    if remotes(root)?.is_empty() {
        return Ok(());
    }
    let mut command = query(root)?;
    allow_network(&mut command, root);
    command.args(["fetch", "--quiet", "--no-write-fetch-head"]);
    run_quietly(command, cancel)
}

/// For a command that the user wants to use the server if it must. It can't ask for passwords,
/// because tfm is on the screen.
fn allow_network(command: &mut Command, root: &Path) {
    command
        .env_remove("GIT_NO_LAZY_FETCH")
        .env("GIT_TERMINAL_PROMPT", "0")
        // Empty, so that git doesn't look for another program that asks.
        .env("GIT_ASKPASS", "")
        .env("GCM_INTERACTIVE", "never");
    if let Some(ssh) = silent_ssh(root) {
        command.env("GIT_SSH_COMMAND", ssh);
    }
}

/// The user's ssh command for git, told not to ask. None: leave it alone.
fn silent_ssh(root: &Path) -> Option<OsString> {
    let own = std::env::var_os("GIT_SSH_COMMAND").or_else(|| {
        let mut command = query(root).ok()?;
        command.args(["config", "--get", "core.sshCommand"]);
        let text = String::from_utf8(output(command).ok()?).ok()?;
        Some(text.trim_end_matches('\n').into())
    });
    if own.is_none() && std::env::var_os("GIT_SSH").is_some() {
        return None;
    }
    let mut ssh = own.unwrap_or_else(|| "ssh".into());
    // PuTTY's program doesn't know the option.
    if ssh.to_string_lossy().to_ascii_lowercase().contains("plink") {
        return None;
    }
    ssh.push(" -o BatchMode=yes");
    Some(ssh)
}

/// Runs a command whose output nobody needs, for a minute at most.
fn run_quietly(mut command: Command, cancel: &AtomicBool) -> Result<(), Problem> {
    let failed = |e: io::Error| Problem::Failed(format!("Can't start git: {e}"));
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = command.spawn().map_err(failed)?;
    match wait(&mut child, cancel, PATIENCE).map_err(failed)? {
        Some(status) if status.success() => Ok(()),
        Some(status) => Err(Problem::Failed(format!("Git ended with {status}"))),
        None => Err(Problem::Failed("Git was stopped".into())),
    }
}

/// What a command writes, unless it takes too long or `cancel` is set.
fn output_unless(
    command: Command,
    input: Option<Vec<u8>>,
    cancel: &AtomicBool,
    patience: Duration,
) -> Result<Vec<u8>, Problem> {
    match run(command, input, cancel, patience) {
        Ok(Some(out)) if out.status.success() => Ok(out.stdout),
        Ok(Some(out)) => {
            Err(Problem::Failed(String::from_utf8_lossy(&out.stderr).trim().to_string()))
        }
        Ok(None) => Err(Problem::Failed("Git was stopped".into())),
        Err(e) => Err(Problem::Failed(format!("Can't start git: {e}"))),
    }
}

/// Runs a command to its end. None: it was stopped.
fn run(
    mut command: Command,
    input: Option<Vec<u8>>,
    cancel: &AtomicBool,
    patience: Duration,
) -> io::Result<Option<Output>> {
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    if let (Some(input), Some(mut pipe)) = (input, child.stdin.take()) {
        // If the command ends early, it says why itself.
        thread::spawn(move || pipe.write_all(&input));
    }
    // Read while it runs, or it would wait for room in the pipes.
    let (out, errors) = (reader(child.stdout.take()), reader(child.stderr.take()));
    let Some(status) = wait(&mut child, cancel, patience)? else { return Ok(None) };
    let text = |reader: thread::JoinHandle<Vec<u8>>| reader.join().unwrap_or_default();
    Ok(Some(Output { status, stdout: text(out), stderr: text(errors) }))
}

fn reader(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut text);
        }
        text
    })
}

/// How long to wait for a command that may use the network.
const PATIENCE: Duration = Duration::from_secs(60);

/// Waits until the end, or until `cancel` is set. None: it was stopped.
fn wait(
    child: &mut Child,
    cancel: &AtomicBool,
    patience: Duration,
) -> io::Result<Option<ExitStatus>> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if cancel.load(Ordering::Relaxed) || start.elapsed() > patience {
            stop(child);
            let _ = child.wait();
            return Ok(None);
        }
        // Staging and showing usually take only a few milliseconds.
        thread::sleep(Duration::from_millis(if start.elapsed().as_millis() < 100 {
            2
        } else {
            20
        }));
    }
}

/// Ends git so that it can still remove its locks.
#[cfg(unix)]
fn stop(child: &mut Child) {
    // SAFETY: the child wasn't waited for yet, so its number can't belong to another process.
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
}

#[cfg(not(unix))]
fn stop(child: &mut Child) {
    let _ = child.kill();
}

/// Whether git's marks of a conflict are still in the file, as far as its first 4 MB show.
pub fn has_conflict_markers(file: &Path) -> bool {
    let mut text = Vec::new();
    let read = File::open(file).and_then(|f| f.take(4_000_000).read_to_end(&mut text));
    read.is_ok() && text.split(|b| *b == b'\n').any(|line| line.starts_with(b"<<<<<<< "))
}

/// A path as git writes it.
fn path(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    let text: OsString = std::os::unix::ffi::OsStringExt::from_vec(bytes.to_vec());
    #[cfg(not(unix))]
    let text: OsString = String::from_utf8_lossy(bytes).into_owned().into();
    text.into()
}

/// A path as git reads it.
fn bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    return std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).to_vec();
    #[cfg(not(unix))]
    path.to_string_lossy().into_owned().into_bytes()
}

/// Reads the output of `git status --porcelain=v2 --branch -z`.
fn parse(root: PathBuf, out: &[u8]) -> Status {
    let mut status = Status {
        root,
        head: Head::Detached(String::new()),
        oid: None,
        upstream: Upstream::None,
        upstream_oid: None,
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
            Some(b'1') => add(&mut status, field(1), field(2), path(field(8)), None),
            Some(b'2') => {
                let old = records.next().map(path);
                add(&mut status, field(1), field(2), path(field(9)), old);
            }
            Some(b'u') => status.conflicts.push(Changed {
                path: path(field(10)),
                old_path: None,
                change: Change::Conflict,
                only_inside: false,
            }),
            Some(b'?') => status.changes.push(Changed {
                path: path(field(1)),
                old_path: None,
                change: Change::New,
                only_inside: false,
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

/// Adds a file by git's two letters for it: what is staged, and what isn't. `submodule` is `N...`
/// for a file, or else `S` and what changed: the commit (`C`), files (`M`), new files (`U`).
fn add(status: &mut Status, letters: &[u8], submodule: &[u8], path: PathBuf, old: Option<PathBuf>) {
    let change = |letter: Option<&u8>| {
        Some(match letter? {
            b'.' => return None,
            // A copy is a new file: what happens to it doesn't concern the original.
            b'A' | b'C' => Change::Added,
            b'D' => Change::Deleted,
            b'R' => Change::Renamed,
            _ => Change::Modified,
        })
    };
    let file = |change: Change| {
        let old_path = old.clone().filter(|_| change == Change::Renamed);
        Changed { path: path.clone(), old_path, change, only_inside: false }
    };
    status.staged.extend(change(letters.first()).map(file));
    let only_inside = letters.get(1) == Some(&b'M') && submodule.starts_with(b"S.");
    status.changes.extend(change(letters.get(1)).map(|c| Changed { only_inside, ..file(c) }));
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
