//! `git diff`, `git show` and unbounded `git log`.
//!
//! Short output passes through untouched, and so does a diff of up to
//! `limits.diff_lines`: a review needs all of it. A longer diff becomes a stat
//! summary (computed from the diff text itself, git is not run twice) plus the
//! start of every file's diff, and a long log its first commits. Everything
//! else is in the full log, whose path `hk run` prints first.
//!
//! Output that a script may parse is never wrapped: `--porcelain`, `-z`,
//! `--format`, `--pretty=format:`, `--stat`/`--numstat`/`--name-only` and
//! friends, `--quiet`/`--exit-code`, and `git log -n N`.

use super::{Cmd, Filter};
use crate::config::Limits;
use crate::text::push_capped;

pub struct Git;

impl Filter for Git {
    fn name(&self) -> &'static str {
        "git"
    }

    fn detect(&self, cmd: &Cmd) -> bool {
        if cmd.program != "git" {
            return false;
        }
        let Some((sub, rest)) = subcommand(&cmd.args) else {
            return false;
        };
        if !matches!(sub, "diff" | "log" | "show") {
            return false;
        }
        let scripted = rest.iter().any(|a| {
            let a = a.as_str();
            matches!(
                a,
                "-z" | "--porcelain"
                    | "--stat"
                    | "--numstat"
                    | "--shortstat"
                    | "--dirstat"
                    | "--name-only"
                    | "--name-status"
                    | "--raw"
                    | "--quiet"
                    | "--exit-code"
                    | "--check"
                    | "--summary"
                    | "--no-patch"
                    | "-s"
                    | "--graph"
            ) || a.starts_with("--format")
                || a.starts_with("--pretty=format:")
                || a.starts_with("--pretty=tformat:")
                || a.starts_with("--stat=")
                || a.starts_with("--output")
                || a.starts_with("--ext-diff")
        });
        if scripted {
            return false;
        }
        match sub {
            "log" => !rest.iter().any(|a| {
                a == "-n"
                    || a.starts_with("--max-count")
                    || (a.starts_with("-n") && a[2..].chars().all(|c| c.is_ascii_digit()))
                    || (a.len() > 1
                        && a.starts_with('-')
                        && a[1..].chars().all(|c| c.is_ascii_digit()))
            }),
            // `git show rev:path` prints a file, not a commit.
            "show" => !rest.iter().any(|a| !a.starts_with('-') && a.contains(':')),
            _ => true,
        }
    }

    fn filter(&self, output: &str, _exit: i32, limits: &Limits) -> Option<String> {
        let lines: Vec<&str> = output.lines().collect();
        if lines.len() <= limits.generic_max_lines {
            return None; // short: the generic filter passes it through as is
        }
        if lines.iter().any(|l| l.starts_with("diff --git ")) {
            Some(diff_summary(output.trim_end(), &lines, limits))
        } else if lines.first().is_some_and(|l| l.starts_with("commit ")) {
            Some(log_summary(&lines, limits))
        } else {
            None
        }
    }
}

/// Skip git's global options (`-C dir`, `-c k=v`, `--no-pager`...) and return
/// the subcommand and its arguments.
pub(crate) fn subcommand(args: &[String]) -> Option<(&str, &[String])> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" => i += 2,
            _ if a.starts_with('-') => i += 1,
            _ => return Some((a, &args[i + 1..])),
        }
    }
    None
}

struct FileStat {
    path: String,
    added: usize,
    removed: usize,
    /// Lines of its diff, from the `diff --git` line on.
    lines: usize,
}

/// Fewer lines than this of a file show little more than its diff header.
const MIN_FILE_LINES: usize = 12;

/// Split `budget` lines among files whose diffs have `sizes` lines: a short
/// diff is shown whole and what it leaves goes to the longer ones, so one big
/// file cannot hide the others. With too many files for [`MIN_FILE_LINES`]
/// each, the first ones share the budget and the rest get 0.
fn shares(sizes: &[usize], budget: usize) -> Vec<usize> {
    let shown = sizes.len().min((budget / MIN_FILE_LINES).max(1));
    let mut out = vec![0; sizes.len()];
    let mut order: Vec<usize> = (0..shown).collect();
    order.sort_by_key(|&i| sizes[i]);
    let mut left = budget;
    for (k, &i) in order.iter().enumerate() {
        out[i] = sizes[i].min(left / (shown - k));
        left -= out[i];
    }
    out
}

fn diff_summary(whole: &str, lines: &[&str], limits: &Limits) -> String {
    if lines.len() <= limits.diff_lines {
        return whole.to_string();
    }
    let first_diff = lines
        .iter()
        .position(|l| l.starts_with("diff --git "))
        .unwrap_or(0);
    let mut files: Vec<FileStat> = Vec::new();
    for l in &lines[first_diff..] {
        if let Some(rest) = l.strip_prefix("diff --git ") {
            // `a/x b/x`: keep the `b/` side.
            let path = rest
                .rsplit_once(" b/")
                .map(|(_, p)| p.to_string())
                .unwrap_or_else(|| rest.to_string());
            files.push(FileStat {
                path,
                added: 0,
                removed: 0,
                lines: 1,
            });
        } else if let Some(f) = files.last_mut() {
            f.lines += 1;
            if l.starts_with('+') && !l.starts_with("+++ ") {
                f.added += 1;
            } else if l.starts_with('-') && !l.starts_with("--- ") {
                f.removed += 1;
            }
        }
    }
    let (add, del) = files
        .iter()
        .fold((0, 0), |(a, d), f| (a + f.added, d + f.removed));
    let mut out: Vec<String> = Vec::new();
    // `git show`: keep the commit header (hash, author, date, subject).
    let header: Vec<&str> = lines[..first_diff]
        .iter()
        .copied()
        .filter(|l| !l.trim().is_empty())
        .collect();
    let keep = header.len().min(limits.head / 3).max(1);
    if !header.is_empty() {
        out.extend(
            header[..keep.min(header.len())]
                .iter()
                .map(|s| s.to_string()),
        );
        if header.len() > keep {
            out.push(format!(
                "[hk] ... {} more header lines",
                header.len() - keep
            ));
        }
    }
    out.push(format!("{} file(s) changed, +{add} -{del}", files.len()));
    let stats = files
        .iter()
        .map(|f| format!(" {} | +{} -{}", f.path, f.added, f.removed))
        .collect();
    push_capped(&mut out, stats, limits.max_errors);
    let diff = &lines[first_diff..];
    let sizes: Vec<usize> = files.iter().map(|f| f.lines).collect();
    let shares = shares(&sizes, limits.diff_lines);
    out.push(format!(
        "--- {} of {} diff lines",
        shares.iter().sum::<usize>(),
        diff.len()
    ));
    let mut at = 0;
    let mut hidden = (0, 0);
    for (f, &n) in files.iter().zip(&shares) {
        out.extend(diff[at..at + n].iter().map(|s| s.to_string()));
        at += f.lines;
        if n == 0 {
            hidden = (hidden.0 + 1, hidden.1 + f.lines);
        } else if n < f.lines {
            out.push(format!(
                "[hk] ... {} more diff lines of {} in the full log",
                f.lines - n,
                f.path
            ));
        }
    }
    if hidden.0 > 0 {
        out.push(format!(
            "[hk] ... {} more file(s), {} diff lines, in the full log",
            hidden.0, hidden.1
        ));
    }
    let text = out.join("\n");
    // Just over the limit, the stat lines can cost more than what they hide.
    if text.chars().count() >= whole.chars().count() {
        return whole.to_string();
    }
    text
}

fn log_summary(lines: &[&str], limits: &Limits) -> String {
    // Split into commits at `commit <hash>` lines.
    let mut commits: Vec<&[&str]> = Vec::new();
    let mut start = 0;
    for (i, l) in lines.iter().enumerate() {
        if i > 0 && l.starts_with("commit ") {
            commits.push(&lines[start..i]);
            start = i;
        }
    }
    commits.push(&lines[start..]);
    let budget = limits.generic_max_lines / 2;
    let mut out: Vec<String> = Vec::new();
    let mut shown = 0;
    for c in &commits {
        if shown > 0 && out.len() + c.len() > budget {
            break;
        }
        let take = c.len().min(budget);
        out.extend(c[..take].iter().map(|s| s.to_string()));
        if take < c.len() {
            out.push(format!(
                "[hk] ... {} more lines in this commit",
                c.len() - take
            ));
        }
        shown += 1;
    }
    if shown < commits.len() {
        out.push(format!(
            "[hk] ... {} more commit(s) not shown ({} total); the full log has them all",
            commits.len() - shown,
            commits.len()
        ));
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(s: &str) -> bool {
        let v: Vec<String> = s.split_whitespace().map(String::from).collect();
        Git.detect(&Cmd::from_argv(&v).unwrap())
    }

    #[test]
    fn leaves_scripted_git_alone() {
        assert!(detect("git diff"));
        assert!(detect("git -C repo --no-pager diff --cached"));
        assert!(detect("git log"));
        assert!(detect("git log -p src/"));
        assert!(detect("git show HEAD"));
        for c in [
            "git diff --stat",
            "git diff --name-only",
            "git diff --quiet",
            "git diff -z",
            "git log -n 5",
            "git log -5",
            "git log -n5",
            "git log --max-count=3",
            "git log --format=%H",
            "git log --pretty=format:%s",
            "git show HEAD:src/main.rs",
            "git status --porcelain",
            "git status",
            "git -C diff status",
        ] {
            assert!(!detect(c), "{c}");
        }
    }

    fn diff(files: &[(&str, usize)]) -> String {
        files
            .iter()
            .map(|(f, n)| {
                let body: String = (0..n - 1).map(|i| format!("+{f} line {i}\n")).collect();
                format!("diff --git a/{f} b/{f}\n{body}")
            })
            .collect()
    }

    fn filter(text: &str) -> String {
        Git.filter(text, 0, &Limits::default()).unwrap()
    }

    #[test]
    fn a_medium_diff_is_shown_whole() {
        let d = diff(&[("a.rs", 150), ("b.rs", 150)]);
        assert_eq!(filter(&d), d.trim_end());
        let c = crate::run::compact(Some(&Git), &d, 0, &crate::config::Config::default());
        assert_eq!((c.filter, c.changed), ("git", false));
    }

    #[test]
    fn a_long_diff_shows_every_file() {
        let t = filter(&diff(&[
            ("big.lock", 2000),
            ("auth.rs", 20),
            ("api.rs", 400),
        ]));
        assert!(t.contains("--- 300 of 2420 diff lines"), "{t}");
        assert!(t.contains("+auth.rs line 18"), "the short file is whole");
        assert!(t.contains("+api.rs line 100"), "{t}");
        assert!(t.contains("[hk] ... 1860 more diff lines of big.lock in the full log"));
        assert!(t.contains("[hk] ... 260 more diff lines of api.rs in the full log"));
    }

    #[test]
    fn too_many_files_are_counted_not_dropped() {
        let names: Vec<String> = (0..60).map(|i| format!("f{i}.rs")).collect();
        let files: Vec<(&str, usize)> = names.iter().map(|n| (n.as_str(), 50)).collect();
        let t = filter(&diff(&files));
        assert!(t.contains("+f24.rs line 0") && !t.contains("+f25.rs line 0"));
        assert!(
            t.contains("[hk] ... 35 more file(s), 1750 diff lines, in the full log"),
            "{t}"
        );
    }

    #[test]
    fn a_summary_never_costs_more_than_the_diff() {
        let d = diff(&[("a.rs", 301)]);
        assert_eq!(filter(&d), d.trim_end());
    }

    #[test]
    fn shares_spend_the_budget_and_no_more() {
        assert_eq!(shares(&[10, 500, 500], 110), vec![10, 50, 50]);
        assert_eq!(shares(&[5, 5], 100), vec![5, 5]);
        assert_eq!(shares(&[90], 1), vec![1]);
        assert_eq!(shares(&[], 100), Vec::<usize>::new());
    }
}
