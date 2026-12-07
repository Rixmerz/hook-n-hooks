//! `hk why FILE[:A[-B]]`: the commits behind a file or a range of its lines,
//! with what their messages say. The code shows what a line does; the commit
//! that last wrote it is where the reason was written down, so reading it
//! tells a deliberate choice from an accident before the line is changed.
//!
//! Only git is asked (`git blame`, `git log`); nothing is indexed or stored.

use std::path::Path;
use std::process::{Command, Stdio};

/// One commit, as far as its intent goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub hash: String,
    pub date: String,
    pub subject: String,
    /// The message body without trailers (`Co-Authored-By:` and the like).
    pub body: String,
}

impl Commit {
    /// The body on one line, cut at `max` characters.
    pub fn body_line(&self, max: usize) -> String {
        let one: String = self.body.split_whitespace().collect::<Vec<_>>().join(" ");
        if one.chars().count() <= max {
            one
        } else {
            let cut: String = one.chars().take(max).collect();
            format!("{cut}…")
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// `Key: value` lines that end a message: attribution, not intent.
fn is_trailer(line: &str) -> bool {
    let Some((key, value)) = line.split_once(": ") else {
        return false;
    };
    !value.is_empty()
        && key.len() <= 40
        && key.contains('-')
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Drop the trailer lines and the blank lines around what is left.
pub fn strip_trailers(body: &str) -> String {
    let kept: Vec<&str> = body.lines().filter(|l| !is_trailer(l.trim())).collect();
    kept.join("\n").trim().to_string()
}

const FORMAT: &str = "--format=%h%x1f%ad%x1f%s%x1f%b%x1e";

fn parse(log: &str) -> Vec<Commit> {
    log.split('\x1e')
        .filter_map(|rec| {
            let mut f = rec.trim_start_matches('\n').splitn(4, '\x1f');
            Some(Commit {
                hash: f.next().filter(|h| !h.is_empty())?.to_string(),
                date: f.next()?.to_string(),
                subject: f.next()?.to_string(),
                body: strip_trailers(f.next().unwrap_or("")),
            })
        })
        .collect()
}

/// The newest `n` commits of the repository at `dir`.
pub fn recent(dir: &Path, n: usize) -> Vec<Commit> {
    git(dir, &["log", &format!("-{n}"), "--date=short", FORMAT])
        .map(|l| parse(&l))
        .unwrap_or_default()
}

/// `FILE`, `FILE:12` or `FILE:12-30`.
pub fn parse_target(arg: &str) -> (String, Option<(u32, u32)>) {
    if let Some((file, range)) = arg.rsplit_once(':') {
        let (a, b) = range.split_once('-').unwrap_or((range, range));
        if let (Ok(a), Ok(b)) = (a.parse::<u32>(), b.parse::<u32>()) {
            if a >= 1 && b >= a {
                return (file.to_string(), Some((a, b)));
            }
        }
    }
    (arg.to_string(), None)
}

/// Commit hashes of `git blame --porcelain`, with the lines each one wrote,
/// most lines first.
pub fn blame_counts(porcelain: &str) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for line in porcelain.lines() {
        // Header lines: `<40 hex> <orig> <final> [<count>]`.
        let mut it = line.split(' ');
        let (Some(hash), Some(_), Some(_)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        if hash.len() != 40 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        match counts.iter_mut().find(|(h, _)| h == hash) {
            Some((_, n)) => *n += 1,
            None => counts.push((hash.to_string(), 1)),
        }
    }
    counts.sort_by_key(|c| std::cmp::Reverse(c.1));
    counts
}

/// The report for `hk why TARGET`, run from `cwd`.
pub fn report(cwd: &Path, target: &str, max: usize) -> Result<String, String> {
    let (file, range) = parse_target(target);
    let path = cwd.join(&file);
    if !path.is_file() {
        return Err(format!("{file}: no such file"));
    }
    let dir = path.parent().unwrap_or(cwd);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("{file}: not a file name git can take"))?;
    let mut out = Vec::new();
    match range {
        Some((a, b)) => {
            let blame = git(
                dir,
                &[
                    "blame",
                    "--porcelain",
                    "-w",
                    "-L",
                    &format!("{a},{b}"),
                    "--",
                    name,
                ],
            )
            .ok_or_else(|| format!("git blame failed for {file}:{a}-{b}"))?;
            let counts = blame_counts(&blame);
            let uncommitted = "0".repeat(40);
            for (hash, lines) in counts.iter().take(max) {
                if *hash == uncommitted {
                    out.push(format!("{lines} line(s): not committed yet"));
                    continue;
                }
                let log = git(dir, &["log", "-1", "--date=short", FORMAT, hash]);
                if let Some(c) = log.and_then(|l| parse(&l).into_iter().next()) {
                    out.push(entry(&c, Some(*lines)));
                }
            }
            if counts.len() > max {
                out.push(format!("+{} more commit(s)", counts.len() - max));
            }
        }
        None => {
            let log = git(
                dir,
                &[
                    "log",
                    &format!("-{max}"),
                    "--follow",
                    "--date=short",
                    FORMAT,
                    "--",
                    name,
                ],
            )
            .ok_or_else(|| format!("git log failed for {file}"))?;
            out.extend(parse(&log).iter().map(|c| entry(c, None)));
        }
    }
    if out.is_empty() {
        return Err(format!("{file}: no commits found (is it tracked?)"));
    }
    Ok(out.join("\n"))
}

fn entry(c: &Commit, lines: Option<usize>) -> String {
    let mut s = format!("{} {} {}", c.hash, c.date, c.subject);
    if let Some(n) = lines {
        s.push_str(&format!("  [{n} line(s)]"));
    }
    let body: Vec<&str> = c.body.lines().filter(|l| !l.trim().is_empty()).collect();
    for l in body.iter().take(12) {
        s.push_str(&format!("\n    {l}"));
    }
    if body.len() > 12 {
        s.push_str("\n    …");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_targets() {
        assert_eq!(parse_target("src/a.rs"), ("src/a.rs".into(), None));
        assert_eq!(
            parse_target("src/a.rs:12"),
            ("src/a.rs".into(), Some((12, 12)))
        );
        assert_eq!(parse_target("a.rs:3-9"), ("a.rs".into(), Some((3, 9))));
        // Not a range: the whole argument is the file name.
        assert_eq!(parse_target("C:x"), ("C:x".into(), None));
        assert_eq!(parse_target("a.rs:9-3"), ("a.rs:9-3".into(), None));
    }

    #[test]
    fn drops_trailers_keeps_intent() {
        let body = "The user asked for retries because the API drops calls.\n\n\
                    Co-Authored-By: X <x@y>\nClaude-Session: https://example.test/s\n\
                    Signed-off-by: Y <y@z>\n";
        assert_eq!(
            strip_trailers(body),
            "The user asked for retries because the API drops calls."
        );
        // A sentence with a colon is not a trailer.
        assert_eq!(
            strip_trailers("Note: keep the order"),
            "Note: keep the order"
        );
    }

    #[test]
    fn parses_log_records_and_cuts_bodies() {
        let log = "abc1234\x1f2026-12-01\x1ffix: retry\x1fwhy it\nmatters\n\x1e\n\
                   def5678\x1f2026-11-30\x1finit\x1f\x1e\n";
        let got = parse(log);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].subject, "fix: retry");
        assert_eq!(got[0].body_line(100), "why it matters");
        assert_eq!(got[0].body_line(3), "why…");
        assert_eq!(got[1].body, "");
    }

    #[test]
    fn counts_blame_lines_per_commit() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let out =
            format!("{a} 1 1 2\nauthor x\n\tline\n{a} 2 2\n\tline\n{b} 5 3 1\nsummary s\n\tline\n");
        assert_eq!(blame_counts(&out), vec![(a, 2), (b, 1)]);
    }
}
