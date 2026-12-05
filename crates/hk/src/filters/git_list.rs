//! `git status`, `git ls-files` and `git grep`: the git commands that list
//! many paths or matches.
//!
//! Short output passes through. Long output keeps its shape but groups the
//! repetition: status entries by state and directory (a rebuilt asset folder
//! is one line, not 120), file lists by top-level directory, and grep matches
//! by file, each followed by the first lines as printed. The full output is
//! in the log, whose path `hk run` prints first.
//!
//! Scripted forms are never wrapped: `-z`, `--porcelain`, `--null`, `-q`.

use super::{Cmd, Filter};
use crate::config::Limits;
use std::collections::BTreeMap;

pub struct GitList;

pub const NAME: &str = "git_list";

impl Filter for GitList {
    fn name(&self) -> &'static str {
        NAME
    }

    fn detect(&self, cmd: &Cmd) -> bool {
        if cmd.program != "git" {
            return false;
        }
        let Some((sub, rest)) = super::git::subcommand(&cmd.args) else {
            return false;
        };
        matches!(sub, "status" | "ls-files" | "grep")
            && !rest.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "-z" | "--porcelain" | "--null" | "-q" | "--quiet"
                ) || a.starts_with("--porcelain=")
            })
    }

    fn filter(&self, output: &str, _exit: i32, limits: &Limits) -> Option<String> {
        let lines: Vec<&str> = output.lines().collect();
        if lines.len() <= limits.generic_max_lines {
            return None;
        }
        if lines.iter().any(|l| short_status(l).is_some()) && is_status(&lines) {
            return Some(status(&lines, limits));
        }
        if lines.iter().take(20).all(|l| grep_file(l).is_some()) {
            return Some(grep(&lines, limits));
        }
        Some(super::listing::paths(&lines, limits))
    }
}

/// `XY path` of `git status --short`, or the `\tmodified:   path` lines of
/// the long format: (state, path).
fn short_status(l: &str) -> Option<(String, &str)> {
    if let Some(rest) = l.strip_prefix('\t') {
        return match rest.split_once(":   ") {
            Some((state, path)) => Some((state.trim().to_string(), path.trim())),
            None => Some(("untracked".to_string(), rest.trim())),
        };
    }
    let b = l.as_bytes();
    let code = |c: u8| b" MADRCU?!".contains(&c);
    (b.len() > 3 && code(b[0]) && code(b[1]) && b[2] == b' ')
        .then(|| (l[..2].trim().to_string(), &l[3..]))
}

fn is_status(lines: &[&str]) -> bool {
    let entries = lines.iter().filter(|l| short_status(l).is_some()).count();
    entries * 2 >= lines.len()
}

fn parent(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit_once('/')
        .map_or(".", |(d, _)| d)
}

fn status(lines: &[&str], limits: &Limits) -> String {
    // (state, directory) -> files; header lines ("On branch ...") kept as is.
    let mut groups: BTreeMap<(String, String), Vec<&str>> = BTreeMap::new();
    let mut header = Vec::new();
    let mut total = 0;
    for l in lines {
        match short_status(l) {
            Some((state, path)) => {
                total += 1;
                groups
                    .entry((state, parent(path).to_string()))
                    .or_default()
                    .push(path);
            }
            None if !l.trim().is_empty() && !l.trim_start().starts_with("(use ") => {
                header.push(*l);
            }
            None => {}
        }
    }
    let mut out: Vec<String> = header.iter().take(6).map(|s| s.to_string()).collect();
    out.push(format!(
        "[hk] {total} changed paths in {} groups (state, directory):",
        groups.len()
    ));
    let mut v: Vec<_> = groups.into_iter().collect();
    v.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    let cap = limits.head.max(limits.max_errors);
    for ((state, dir), files) in v.iter().take(cap) {
        if files.len() <= 3 {
            for f in files {
                out.push(format!("  {state:>9} {f}"));
            }
        } else {
            out.push(format!("  {state:>9} {dir}/ ({} files)", files.len()));
        }
    }
    if v.len() > cap {
        out.push(format!("  +{} more groups", v.len() - cap));
    }
    out.join("\n")
}

/// The file of a `git grep` line (`path:line:text` or `path:text`).
fn grep_file(l: &str) -> Option<&str> {
    let (file, rest) = l.split_once(':')?;
    (!file.is_empty() && !file.contains(' ') && !rest.is_empty()).then_some(file)
}

fn grep(lines: &[&str], limits: &Limits) -> String {
    let mut per_file: BTreeMap<&str, usize> = BTreeMap::new();
    for l in lines {
        if let Some(f) = grep_file(l) {
            *per_file.entry(f).or_insert(0) += 1;
        }
    }
    let mut out = vec![format!(
        "[hk] {} matches in {} files",
        lines.len(),
        per_file.len()
    )];
    let mut v: Vec<_> = per_file.iter().collect();
    v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    out.push("matches per file:".to_string());
    for (f, n) in v.iter().take(limits.max_errors) {
        out.push(format!("  {f}: {n}"));
    }
    if v.len() > limits.max_errors {
        out.push(format!("  +{} more files", v.len() - limits.max_errors));
    }
    let head = limits.head.min(lines.len());
    out.push(format!("first {head} matches:"));
    out.extend(
        lines[..head]
            .iter()
            .map(|l| l.chars().take(200).collect::<String>()),
    );
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(s: &str) -> Cmd {
        let argv: Vec<String> = s.split_whitespace().map(String::from).collect();
        Cmd::from_argv(&argv).unwrap()
    }

    #[test]
    fn detects_listing_subcommands_but_not_scripted_ones() {
        assert!(GitList.detect(&cmd("git status")));
        assert!(GitList.detect(&cmd("git -C repo ls-files")));
        assert!(GitList.detect(&cmd("git grep -n foo")));
        assert!(!GitList.detect(&cmd("git status --porcelain")));
        assert!(!GitList.detect(&cmd("git ls-files -z")));
        assert!(!GitList.detect(&cmd("git commit -m x")));
    }

    #[test]
    fn groups_status_entries_by_state_and_directory() {
        let mut s = String::from("On branch main\n");
        for i in 0..120 {
            s.push_str(&format!(" D dist/assets/a{i}.js\n"));
        }
        s.push_str(" M src/main.rs\n?? notes.md\n");
        let out = GitList.filter(&s, 0, &Limits::default()).unwrap();
        assert!(out.contains("On branch main"));
        assert!(out.contains("[hk] 122 changed paths"));
        assert!(out.contains("D dist/assets/ (120 files)"));
        assert!(out.contains("M src/main.rs"));
        assert!(out.contains("?? notes.md"));
        assert!(out.lines().count() < 10);
    }

    #[test]
    fn counts_grep_matches_per_file() {
        let mut s = String::new();
        for i in 0..90 {
            s.push_str(&format!("src/a.rs:{i}:let x = {i};\n"));
        }
        s.push_str("src/b.rs:1:x\n");
        let out = GitList.filter(&s, 0, &Limits::default()).unwrap();
        assert!(out.starts_with("[hk] 91 matches in 2 files"));
        assert!(out.contains("  src/a.rs: 90"));
        assert!(out.contains("src/a.rs:0:let x = 0;"));
    }

    #[test]
    fn short_output_passes_through() {
        assert!(GitList.filter(" M a.rs\n", 0, &Limits::default()).is_none());
    }
}
