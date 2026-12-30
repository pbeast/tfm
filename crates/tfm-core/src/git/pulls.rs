//! Open pull requests on GitHub, through the installed `gh`, which has the user's sign-in.

use super::{find, output, query, wait};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::AtomicBool;
use std::thread;

/// How the automatic checks of a pull request are doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checks {
    None,
    Running,
    Passed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub draft: bool,
    pub checks: Checks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pulls {
    /// No remote is on GitHub.
    NotGitHub,
    NoGh,
    SignedOut,
    /// What `gh` said, in one line.
    Failed(String),
    Open(Vec<PullRequest>),
}

/// One line for each pull request. Only the latest run of a check counts.
const FILTER: &str = r#"
.[] | [(.number|tostring), .url, (.isDraft|tostring), ([.statusCheckRollup[]?]
| group_by([.workflowName, .name, .context])
| map(max_by(.startedAt) | if .__typename=="StatusContext" then .state
      elif .status=="COMPLETED" then .conclusion else "PENDING" end)
| if length==0 then "none"
  elif any(.[]; IN("FAILURE","ERROR","TIMED_OUT","CANCELLED","ACTION_REQUIRED","STARTUP_FAILURE")) then "failed"
  elif any(.[]; IN("PENDING","EXPECTED")) then "running" else "passed" end), .title] | @tsv"#;

/// The open pull requests of the repository. This uses the network.
pub fn pulls(root: &Path) -> Pulls {
    ask_gh(find("gh"), root)
}

fn ask_gh(gh: Option<PathBuf>, root: &Path) -> Pulls {
    if !has_github_remote(root) {
        return Pulls::NotGitHub;
    }
    let Some(gh) = gh else { return Pulls::NoGh };
    let mut command = Command::new(gh);
    command
        .args(["pr", "list", "--state", "open", "--limit", "30"])
        .args(["--json", "number,title,url,isDraft,statusCheckRollup", "--jq", FILTER])
        .current_dir(root)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        // These would make it answer about another repository, or for a terminal.
        .env_remove("GH_REPO")
        .env_remove("GH_FORCE_TTY");
    let answer = match run(command) {
        Ok(Some(answer)) => answer,
        Ok(None) => return Pulls::Failed("gh gave no answer".into()),
        Err(e) => return Pulls::Failed(format!("Can't start gh: {e}")),
    };
    if answer.status.success() {
        return Pulls::Open(parse(&String::from_utf8_lossy(&answer.stdout)));
    }
    let errors = String::from_utf8_lossy(&answer.stderr);
    // The text comes with a sign-in that isn't valid any more.
    if answer.status.code() == Some(4) || errors.contains("gh auth login") {
        return Pulls::SignedOut;
    }
    let reason = errors.lines().map(str::trim).find(|l| !l.is_empty());
    Pulls::Failed(reason.unwrap_or("gh failed").into())
}

/// None: it took too long.
fn run(mut command: Command) -> io::Result<Option<Output>> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    // Read while it runs, or it would wait for room in the pipes.
    let (out, errors) = (reader(child.stdout.take()), reader(child.stderr.take()));
    let Some(status) = wait(&mut child, &AtomicBool::new(false))? else { return Ok(None) };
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

fn has_github_remote(root: &Path) -> bool {
    let Ok(mut command) = query(root) else { return false };
    command.args(["remote", "--verbose"]);
    let Ok(out) = output(command) else { return false };
    let out = String::from_utf8_lossy(&out);
    // The name, a tab, the address, and what it is for in brackets.
    let mut addresses =
        out.lines().filter_map(|l| Some(l.split_once('\t')?.1.rsplit_once(" (")?.0));
    addresses.any(is_github)
}

/// Whether the address of a remote is on github.com.
fn is_github(url: &str) -> bool {
    let host = match url.split_once("://") {
        Some((_, rest)) => {
            let host = rest.split('/').next().unwrap_or_default();
            let host = host.rsplit('@').next().unwrap_or_default();
            host.split(':').next().unwrap_or_default()
        }
        // As ssh writes it: `user@host:path`. A slash before the colon makes it a path.
        None => match url.split_once(':') {
            Some((host, _)) if !host.contains('/') => host.rsplit('@').next().unwrap_or_default(),
            _ => return false,
        },
    };
    ["github.com", "www.github.com", "ssh.github.com"].iter().any(|h| host.eq_ignore_ascii_case(h))
}

/// Reads the lines that [`FILTER`] makes. Those that make no sense are left out.
fn parse(text: &str) -> Vec<PullRequest> {
    let pull = |line: &str| {
        let mut fields = line.splitn(5, '\t');
        let number = fields.next()?.parse().ok()?;
        // It is opened later, so it must not be anything but a page.
        let url = fields.next().filter(|u| u.starts_with("https://"))?.to_string();
        let draft = fields.next()? == "true";
        let checks = match fields.next()? {
            "running" => Checks::Running,
            "passed" => Checks::Passed,
            "failed" => Checks::Failed,
            _ => Checks::None,
        };
        Some(PullRequest { number, title: unescape(fields.next()?), url, draft, checks })
    };
    text.lines().filter_map(pull).collect()
}

/// Undoes what jq does to a field in a line with tabs.
fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next() {
                Some('t') => '\t',
                Some('n') => '\n',
                Some('r') => '\r',
                Some(other) => other,
                None => '\\',
            },
            c => c,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_list() {
        let pull = |number: u64, title: &str, draft, checks| PullRequest {
            number,
            title: title.into(),
            url: format!("https://github.com/a/b/pull/{number}"),
            draft,
            checks,
        };
        let text = "12\thttps://github.com/a/b/pull/12\tfalse\tpassed\tAdd Git support\n\
            13\thttps://github.com/a/b/pull/13\ttrue\tfailed\ta\\tb \\\\n \\\\\n\
            14\thttps://github.com/a/b/pull/14\tfalse\trunning\t\n\
            15\thttps://github.com/a/b/pull/15\tfalse\tnone\tx\n\
            16\thttps://github.com/a/b/pull/16\tfalse\n\
            17\tfile:///etc/passwd\tfalse\tnone\tx\n\
            x\thttps://github.com/a/b/pull/18\tfalse\tnone\tx\n\n";
        assert_eq!(
            parse(text),
            [
                pull(12, "Add Git support", false, Checks::Passed),
                pull(13, "a\tb \\n \\", true, Checks::Failed),
                pull(14, "", false, Checks::Running),
                pull(15, "x", false, Checks::None),
            ]
        );
    }

    #[test]
    fn knows_addresses_on_github() {
        for url in [
            "git@github.com:a/b.git",
            "github.com:a/b",
            "https://github.com/a/b",
            "https://user:secret@GitHub.com/a/b.git",
            "ssh://git@github.com/a/b",
            "ssh://git@ssh.github.com:443/a/b",
        ] {
            assert!(is_github(url), "{url}");
        }
        for url in [
            "https://gitlab.com/github/b",
            "https://github.com.example.com/a/b",
            "https://example.com/@github.com/b",
            "/disk/github.com",
            "/disk/github.com:a/b",
            "../github.com",
            "C:\\github.com\\a",
            "",
        ] {
            assert!(!is_github(url), "{url}");
        }
    }

    /// Asks a script instead of `gh`, in a repository with this remote.
    #[cfg(unix)]
    fn ask(remote: &str, script: Option<&str>) -> Pulls {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        for args in [vec!["init", "--quiet"], vec!["remote", "add", "origin", remote]] {
            assert!(Command::new("git").current_dir(&dir).args(args).status().unwrap().success());
        }
        let gh = dir.path().join("gh");
        std::fs::write(&gh, format!("#!/bin/sh\n{}\n", script.unwrap_or_default())).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        ask_gh(script.map(|_| gh), dir.path())
    }

    #[cfg(unix)]
    #[test]
    fn asks_gh() {
        let hub = "git@github.com:a/b.git";
        // More than fits in a pipe, and an answer only without questions.
        let list = "[ -z \"$GH_PROMPT_DISABLED\" ] && exit 1; yes warning | head -n 50000 >&2
            i=0; while [ $i -lt 3000 ]; do i=$((i+1))
            printf '%d\\thttps://github.com/a/b/pull/1\\tfalse\\tnone\\tA title\\n' $i; done";
        assert!(matches!(ask(hub, Some(list)), Pulls::Open(list) if list.len() == 3000));
        assert_eq!(ask(hub, Some("exit 0")), Pulls::Open(Vec::new()));
        assert_eq!(ask(hub, None), Pulls::NoGh);
        assert_eq!(ask(hub, Some("exit 4")), Pulls::SignedOut);
        let expired = "echo 'HTTP 401: Bad credentials' >&2; echo 'Try authenticating with:  gh auth login' >&2; exit 1";
        assert_eq!(ask(hub, Some(expired)), Pulls::SignedOut);
        let failed = "echo 'error connecting to api.github.com' >&2; echo more >&2; exit 1";
        assert_eq!(
            ask(hub, Some(failed)),
            Pulls::Failed("error connecting to api.github.com".into())
        );
        assert_eq!(ask("https://gitlab.com/a/b", Some("exit 4")), Pulls::NotGitHub);
    }
}
