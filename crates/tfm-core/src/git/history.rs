//! The latest commits of a branch, with the lines that connect them.

use super::{PATIENCE, PLAIN, Problem, Status, Upstream};
use super::{allow_network, output, output_unless, query};
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// How many commits are read.
const COUNT: usize = 200;

/// A name that points to a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Label {
    /// The current branch, or `HEAD` without one.
    Head(String),
    Branch(String),
    /// A branch of a remote, with the remote's name.
    Remote(String),
    Tag(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub id: String,
    pub parents: Vec<String>,
    pub labels: Vec<Label>,
    pub author: String,
    /// The first line of its message.
    pub title: String,
    /// The characters before it, and the lane that each belongs to, for its colour. A lane is two
    /// columns wide.
    pub graph: Vec<(char, usize)>,
}

/// The latest commits of the current branch and its upstream.
pub fn history(status: &Status) -> Result<Vec<Commit>, Problem> {
    if status.unborn() {
        return Ok(Vec::new());
    }
    let mut command = query(&status.root)?;
    command
        .args(["log", "-z", "--topo-order", "--no-show-signature", "--decorate=full"])
        .args(["--no-color", "--encoding=UTF-8", "--format=%H%x1f%P%x1f%D%x1f%an%x1f%s"])
        .arg(format!("--max-count={COUNT}"))
        .arg("HEAD");
    if matches!(status.upstream, Upstream::At { .. }) {
        command.arg("@{upstream}");
    }
    command.arg("--");
    let out = String::from_utf8_lossy(&output(command)?).into_owned();
    let mut commits: Vec<Commit> = out.split('\0').filter_map(commit).collect();
    let links: Vec<(&str, Vec<&str>)> = commits
        .iter()
        .map(|c| (c.id.as_str(), c.parents.iter().map(String::as_str).collect()))
        .collect();
    let links: Vec<(&str, &[&str])> = links.iter().map(|(id, p)| (*id, p.as_slice())).collect();
    let rows = graph(&links);
    for (commit, row) in commits.iter_mut().zip(rows) {
        commit.graph = row;
    }
    Ok(commits)
}

/// A commit with its message and changes, as a patch.
pub fn show(root: &Path, id: &str, cancel: &AtomicBool) -> Result<Vec<u8>, Problem> {
    let mut command = query(root)?;
    allow_network(&mut command, root);
    command
        .args(["-c", "core.quotePath=false", "show", "--no-show-signature", "--pretty=medium"])
        .args(["--encoding=UTF-8", "--stat", "--patch"])
        .args(PLAIN)
        .args(["--end-of-options", id, "--"]);
    output_unless(command, None, cancel, PATIENCE)
}

fn commit(record: &str) -> Option<Commit> {
    let mut fields = record.splitn(5, '\x1f');
    let id = fields.next().filter(|id| !id.is_empty())?.to_string();
    let parents = fields.next()?.split_whitespace().map(String::from).collect();
    let labels = labels(fields.next()?);
    let author = fields.next()?.to_string();
    Some(Commit { id, parents, labels, author, title: fields.next()?.into(), graph: Vec::new() })
}

/// Reads what `%D` writes with full names. Names can't contain spaces.
fn labels(text: &str) -> Vec<Label> {
    let label = |name: &str| {
        if name == "HEAD" {
            return Some(Label::Head(name.into()));
        }
        let (current, name) = match name.strip_prefix("HEAD -> ") {
            Some(name) => (true, name),
            None => (false, name.strip_prefix("tag: ").unwrap_or(name)),
        };
        if let Some(branch) = name.strip_prefix("refs/heads/") {
            let kind = if current { Label::Head } else { Label::Branch };
            Some(kind(branch.into()))
        } else if let Some(branch) = name.strip_prefix("refs/remotes/") {
            // The remote's main branch, which has its own label.
            (!branch.ends_with("/HEAD")).then(|| Label::Remote(branch.into()))
        } else {
            name.strip_prefix("refs/tags/").map(|tag| Label::Tag(tag.into()))
        }
    };
    text.split(", ").filter_map(label).collect()
}

/// The lines for commits that are given with their parents, children first. Each character comes
/// with its lane.
fn graph(commits: &[(&str, &[&str])]) -> Vec<Vec<(char, usize)>> {
    // The commit that each lane leads to. None: the lane is free.
    let mut lanes: Vec<Option<&str>> = Vec::new();
    commits.iter().map(|(id, parents)| row(&mut lanes, id, parents)).collect()
}

fn row<'a>(lanes: &mut Vec<Option<&'a str>>, id: &str, parents: &[&'a str]) -> Vec<(char, usize)> {
    let before = lanes.clone();
    let mut waiting = (0..before.len()).filter(|i| before[*i] == Some(id));
    let own = waiting.next().unwrap_or_else(|| free_lane(lanes, &before));
    // Lanes that a line leads to from the commit, and whether they go on above and below.
    let mut ends: Vec<(usize, bool, bool)> = waiting.map(|i| (i, true, false)).collect();
    for (i, ..) in &ends {
        lanes[*i] = None;
    }
    lanes[own] = parents.first().copied();
    for (n, parent) in parents.iter().enumerate().skip(1) {
        if parents[..n].contains(parent) {
            continue;
        }
        let joined = (0..lanes.len()).find(|i| *i != own && lanes[*i] == Some(*parent));
        let lane = joined.unwrap_or_else(|| free_lane(lanes, &before));
        lanes[lane] = Some(*parent);
        ends.push((lane, joined.is_some(), true));
    }

    let first = ends.iter().map(|e| e.0).chain([own]).min().unwrap_or(own);
    let last = ends.iter().map(|e| e.0).chain([own]).max().unwrap_or(own);
    // The line in a column belongs to the nearest end that it leads to.
    let line = |after: usize| {
        let ends = ends.iter().map(|e| e.0);
        let nearest = if after < own {
            ends.filter(|e| *e <= after).max()
        } else {
            ends.filter(|e| *e > after).min()
        };
        ('─', nearest.unwrap_or(own))
    };
    let mut row = Vec::new();
    for lane in 0..lanes.len() {
        let inside = first < lane && lane < last;
        let passes = before.get(lane).copied().flatten().is_some();
        row.push(match ends.iter().find(|e| e.0 == lane) {
            _ if lane == own => ('●', lane),
            Some((_, above, below)) => {
                let sign = match (above, below, inside) {
                    (true, true, true) => '┼',
                    (true, true, false) if lane < own => '├',
                    (true, true, false) => '┤',
                    (true, false, true) => '┴',
                    // The commit takes the first of the lanes that wait for it.
                    (true, false, false) => '╯',
                    (false, _, true) => '┬',
                    (false, _, false) if lane < own => '╭',
                    (false, _, false) => '╮',
                };
                (sign, lane)
            }
            None if passes && inside => ('┼', lane),
            None if passes => ('│', lane),
            None if inside => line(lane),
            None => (' ', lane),
        });
        // Between this lane and the next.
        row.push(if first <= lane && lane < last { line(lane) } else { (' ', lane) });
    }
    while row.last().is_some_and(|(c, _)| *c == ' ') {
        row.pop();
    }
    while lanes.last().is_some_and(Option::is_none) {
        lanes.pop();
    }
    row
}

/// A lane that is free, and was before this row; its end would be drawn over otherwise.
fn free_lane(lanes: &mut Vec<Option<&str>>, before: &[Option<&str>]) -> usize {
    let is_free = |i: &usize| lanes[*i].is_none() && before.get(*i).is_none_or(Option::is_none);
    if let Some(free) = (0..lanes.len()).find(is_free) {
        return free;
    }
    lanes.push(None);
    lanes.len() - 1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The graph as text, and the lanes that give the characters their colours.
    fn drawn(commits: &[(&str, &[&str])]) -> (Vec<String>, Vec<Vec<usize>>) {
        let rows = graph(commits);
        let text = |row: &Vec<(char, usize)>| row.iter().map(|(c, _)| c).collect();
        let lanes = |row: &Vec<(char, usize)>| row.iter().map(|(_, lane)| *lane).collect();
        (rows.iter().map(text).collect(), rows.iter().map(lanes).collect())
    }

    #[test]
    fn draws_simple_graphs() {
        assert_eq!(drawn(&[("b", &["a"]), ("a", &[])]).0, ["●", "●"]);
        let merge = drawn(&[("m", &["a", "b"]), ("b", &["a"]), ("a", &[])]);
        assert_eq!(merge.0, ["●─╮", "│ ●", "●─╯"]);
        assert_eq!(merge.1, [vec![0, 1, 1], vec![0, 0, 1], vec![0, 1, 1]]);
        // Two branches, the second not merged.
        assert_eq!(drawn(&[("x", &["a"]), ("y", &["a"]), ("a", &[])]).0, ["●", "│ ●", "●─╯"]);
        assert!(graph(&[]).is_empty());
    }

    #[test]
    fn draws_graphs_with_several_lanes() {
        // One merge after another: the lane that became free is used again.
        let twice = drawn(&[
            ("n", &["m", "c"]),
            ("c", &["m"]),
            ("m", &["a", "b"]),
            ("b", &["a"]),
            ("a", &[]),
        ]);
        // `m` ends lane 1, so its second parent needs another one.
        assert_eq!(twice.0, ["●─╮", "│ ●", "●─┴─╮", "│   ●", "●───╯"]);
        // Three parents at once, which all start from the same commit.
        let octopus = drawn(&[
            ("m", &["a", "b", "c"]),
            ("b", &["r"]),
            ("c", &["r"]),
            ("a", &["r"]),
            ("r", &[]),
        ]);
        assert_eq!(octopus.0, ["●─┬─╮", "│ ● │", "│ │ ●", "● │ │", "●─┴─╯"]);
        // A line that crosses a lane that only passes.
        let crossing =
            drawn(&[("x", &["r"]), ("y", &["s"]), ("z", &["r"]), ("r", &["s"]), ("s", &[])]);
        assert_eq!(crossing.0, ["●", "│ ●", "│ │ ●", "●─┼─╯", "●─╯"]);
        assert_eq!(crossing.1[3], [0, 2, 1, 2, 2]);
        // A second parent that another lane is waiting for already, on either side.
        let right =
            drawn(&[("x", &["a"]), ("y", &["b"]), ("a", &["c", "b"]), ("b", &[]), ("c", &[])]);
        assert_eq!(right.0, ["●", "│ ●", "●─┤", "│ ●", "●"]);
        let left = drawn(&[("x", &["a"]), ("y", &["b", "a"]), ("a", &[]), ("b", &[])]);
        assert_eq!(left.0, ["●", "├─●", "● │", "  ●"]);
    }

    #[test]
    fn a_free_lane_on_the_left_is_used_again() {
        let rows = drawn(&[("x", &[]), ("y", &["b"]), ("z", &["c"]), ("b", &["d", "e"])]);
        assert_eq!(rows.0, ["●", "●", "│ ●", "●─┼─╮"]);
        let rows = drawn(&[("x", &["a"]), ("y", &["b"]), ("a", &[]), ("b", &["c", "d"])]);
        assert_eq!(rows.0, ["●", "│ ●", "● │", "╭─●"]);
    }

    #[test]
    fn a_parent_that_is_named_twice_counts_once() {
        assert_eq!(drawn(&[("m", &["a", "a"]), ("a", &[])]).0, ["●", "●"]);
    }

    #[test]
    fn reads_labels() {
        let text = "HEAD -> refs/heads/x, tag: refs/tags/v1, refs/remotes/origin/HEAD, \
            refs/remotes/origin/a/x, refs/heads/y, refs/stash";
        assert_eq!(
            labels(text),
            [
                Label::Head("x".into()),
                Label::Tag("v1".into()),
                Label::Remote("origin/a/x".into()),
                Label::Branch("y".into()),
            ]
        );
        assert_eq!(
            labels("HEAD, refs/heads/y"),
            [Label::Head("HEAD".into()), Label::Branch("y".into())]
        );
        assert!(labels("").is_empty());
    }
}
