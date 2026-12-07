//! Which changed lines no test executes (`verify.coverage`, opt-in).
//!
//! After the Stop-time tests pass, hk can say exactly which lines of this
//! turn's changes were never executed by any test, so the missing test can
//! be written. It only measures; it never decides a test is wrong.
//!
//! The pieces are small and language-neutral where they can be: reading the
//! changed lines from `git diff -U0` and printing line numbers as ranges.
//! What is language-specific is [`prepare`] (turn the test command into one
//! that also writes a coverage report) and [`uncovered`] (read that report).
//! Python with pytest-cov is the only language so far; another one adds a
//! branch to each of those two functions.
//!
//! Every problem (no pytest-cov, no report, git failing) yields `None`, and
//! the caller then behaves exactly as without coverage. Nothing is written
//! inside the project: the coverage data file and the report live in hk's
//! data folder and are deleted afterwards.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The test commands rewritten to measure coverage, and where it ends up.
#[derive(Debug)]
pub struct Prepared {
    pub cmds: Vec<String>,
    /// The JSON report the measuring command writes.
    pub report: PathBuf,
    /// coverage.py's data file, kept out of the project (`COVERAGE_FILE`).
    pub data_file: PathBuf,
}

impl Prepared {
    /// Environment the test commands must run with.
    pub fn env(&self) -> Vec<(String, String)> {
        vec![(
            "COVERAGE_FILE".to_string(),
            self.data_file.display().to_string(),
        )]
    }

    /// Delete what the run left behind.
    pub fn clean(&self) {
        let _ = std::fs::remove_file(&self.report);
        let _ = std::fs::remove_file(&self.data_file);
        let mut journal = self.data_file.clone().into_os_string();
        journal.push("-journal");
        let _ = std::fs::remove_file(journal);
    }
}

/// Changed lines grouped by file (relative to the root).
pub type Lines = BTreeMap<String, Vec<u32>>;

fn is_pytest(cmd: &str) -> bool {
    cmd == "pytest" || cmd.starts_with("pytest ")
}

fn has_pytest_cov(root: &Path) -> bool {
    Command::new("python3")
        .args(["-c", "import pytest_cov"])
        .current_dir(root)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Rewrite the pytest command of `cmds` to write a coverage report, or
/// `None` when there is none or measuring is not possible here. Coverage and
/// testmon do not mix: a `--testmon` run becomes a plain run of the
/// selected test files (the whole suite when nothing was selected).
pub fn prepare(root: &Path, cmds: &[String], files: &[PathBuf], session: &str) -> Option<Prepared> {
    let at = cmds.iter().position(|c| is_pytest(c))?;
    if !has_pytest_cov(root) {
        return None;
    }
    let dir = crate::paths::data_dir().join("verify");
    crate::paths::create_private_dir(&dir).ok()?;
    let report = dir.join(format!("{session}-cov.json"));
    let data_file = dir.join(format!("{session}-cov.data"));
    let base = if cmds[at] == "pytest --testmon" {
        let sel = crate::affected::pytest_selection(files, root);
        if sel.is_empty() {
            "pytest".to_string()
        } else {
            format!("pytest {}", crate::affected::quoted(&sel))
        }
    } else {
        cmds[at].clone()
    };
    let report_arg = crate::affected::quoted(&[format!("--cov-report=json:{}", report.display())]);
    let mut out = cmds.to_vec();
    out[at] = format!("{base} --cov {report_arg}");
    Some(Prepared {
        cmds: out,
        report,
        data_file,
    })
}

/// Line numbers added or changed by one file's `git diff -U0` output, read
/// from the hunk headers (`@@ -a,b +c,d @@`). A hunk with `d = 0` only
/// deleted lines.
pub fn changed_lines(diff: &str) -> BTreeSet<u32> {
    let mut out = BTreeSet::new();
    for l in diff.lines().filter(|l| l.starts_with("@@")) {
        let Some(new) = l.split_whitespace().find(|w| w.starts_with('+')) else {
            continue;
        };
        let (start, count) = match new[1..].split_once(',') {
            Some((s, c)) => (s.parse::<u32>(), c.parse::<u32>()),
            None => (new[1..].parse::<u32>(), Ok(1)),
        };
        if let (Ok(s), Ok(c)) = (start, count) {
            out.extend(s..s.saturating_add(c));
        }
    }
    out
}

/// `12-18, 40`: sorted line numbers as ranges.
pub fn ranges(lines: &[u32]) -> String {
    let mut sorted: Vec<u32> = lines.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < sorted.len() {
        let mut j = i;
        while j + 1 < sorted.len() && sorted[j + 1] == sorted[j] + 1 {
            j += 1;
        }
        parts.push(if j == i {
            sorted[i].to_string()
        } else {
            format!("{}-{}", sorted[i], sorted[j])
        });
        i = j + 1;
    }
    parts.join(", ")
}

/// `src/a.py:12-18, 40; src/b.py:3`
pub fn describe(lines: &Lines) -> String {
    lines
        .iter()
        .map(|(f, l)| format!("{f}:{}", ranges(l)))
        .collect::<Vec<_>>()
        .join("; ")
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&o.stdout).into_owned())
}

fn is_test_path(rel: &str) -> bool {
    let p = Path::new(rel);
    crate::affected::is_test_file(p)
        || p.file_name().is_some_and(|n| n == "conftest.py")
        || p.components()
            .any(|c| matches!(c.as_os_str().to_str(), Some("tests" | "test")))
}

/// The changed lines of each changed non-test `.py` file: from the diff
/// against HEAD for tracked files, every line for untracked ones. `None` when
/// git fails.
fn changed_python_lines(root: &Path, files: &[PathBuf]) -> Option<Lines> {
    let untracked: BTreeSet<String> = git(root, &["ls-files", "--others", "--exclude-standard"])?
        .lines()
        .map(String::from)
        .collect();
    let mut out = Lines::new();
    for f in files {
        let rel = f
            .strip_prefix(root)
            .ok()?
            .to_string_lossy()
            .replace('\\', "/");
        if !rel.ends_with(".py") || is_test_path(&rel) {
            continue;
        }
        let lines: BTreeSet<u32> = if untracked.contains(&rel) {
            let n = std::fs::read_to_string(f).ok()?.lines().count();
            (1..=u32::try_from(n).ok()?).collect()
        } else {
            let diff = git(root, &["diff", "-U0", "--no-color", "HEAD", "--", &rel])?;
            changed_lines(&diff)
        };
        if !lines.is_empty() {
            out.insert(rel, lines.into_iter().collect());
        }
    }
    Some(out)
}

/// `missing_lines` per file of a coverage.py JSON report.
fn missing_lines(json: &str) -> Option<BTreeMap<String, BTreeSet<u32>>> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let files = v.get("files")?.as_object()?;
    Some(
        files
            .iter()
            .filter_map(|(name, f)| {
                let missing = f.get("missing_lines")?.as_array()?;
                let set = missing
                    .iter()
                    .filter_map(|n| u32::try_from(n.as_u64()?).ok())
                    .collect();
                Some((name.replace('\\', "/"), set))
            })
            .collect(),
    )
}

/// Changed lines of changed non-test files that the report says no test
/// executed. A file the report does not list is left out: hk does not know
/// whether it was omitted on purpose. `None` when anything cannot be read;
/// an empty map when every changed line ran.
pub fn uncovered(root: &Path, files: &[PathBuf], prep: &Prepared) -> Option<Lines> {
    let missing = missing_lines(&std::fs::read_to_string(&prep.report).ok()?)?;
    let changed = changed_python_lines(root, files)?;
    let root_abs = root.to_string_lossy().replace('\\', "/");
    let mut out = Lines::new();
    for (rel, lines) in changed {
        let abs = format!("{}/{rel}", root_abs.trim_end_matches('/'));
        let Some(miss) = missing.get(&rel).or_else(|| missing.get(&abs)) else {
            continue;
        };
        let hit: Vec<u32> = lines.into_iter().filter(|l| miss.contains(l)).collect();
        if !hit.is_empty() {
            out.insert(rel, hit);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunk_headers_give_the_new_side_lines() {
        let diff = "diff --git a/a.py b/a.py\n--- a/a.py\n+++ b/a.py\n\
@@ -3,0 +4,2 @@ def f():\n+x\n+y\n\
@@ -10 +12 @@\n-a\n+b\n\
@@ -20,3 +22,0 @@\n-gone\n\
@@ -30,2 +30,3 @@\n";
        let got: Vec<u32> = changed_lines(diff).into_iter().collect();
        assert_eq!(got, vec![4, 5, 12, 30, 31, 32]);
        assert!(changed_lines("").is_empty());
        assert!(changed_lines("@@ garbage @@").is_empty());
    }

    #[test]
    fn lines_become_ranges() {
        assert_eq!(ranges(&[12, 13, 14, 15, 16, 17, 18, 40]), "12-18, 40");
        assert_eq!(ranges(&[5, 3, 4, 4, 9]), "3-5, 9");
        assert_eq!(ranges(&[7]), "7");
        assert_eq!(ranges(&[]), "");
        let mut m = Lines::new();
        m.insert("src/a.py".into(), vec![12, 13, 40]);
        m.insert("b.py".into(), vec![3]);
        assert_eq!(describe(&m), "b.py:3; src/a.py:12-13, 40");
    }

    #[test]
    fn reads_coverage_json() {
        let j = r#"{"files":{"src/a.py":{"missing_lines":[1,2,9]},"b.py":{"executed_lines":[1]}}}"#;
        let m = missing_lines(j).unwrap();
        assert_eq!(m["src/a.py"], BTreeSet::from([1, 2, 9]));
        assert!(!m.contains_key("b.py"));
        assert!(missing_lines("not json").is_none());
    }

    #[test]
    fn test_files_are_not_measured() {
        for t in [
            "tests/helper.py",
            "test_a.py",
            "pkg/a_test.py",
            "conftest.py",
        ] {
            assert!(is_test_path(t), "{t}");
        }
        assert!(!is_test_path("src/a.py"));
    }
}
