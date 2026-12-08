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
//! Python (pytest-cov) and TypeScript/JavaScript (vitest and jest, through
//! their Istanbul JSON report) are supported; another language adds a branch
//! to each of those two functions. A project with both is measured for both.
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
    /// coverage.py's JSON report, when a pytest command measures.
    pub report: Option<PathBuf>,
    /// coverage.py's data file, kept out of the project (`COVERAGE_FILE`).
    pub data_file: Option<PathBuf>,
    /// The Istanbul `coverage-final.json`, when a vitest or jest command
    /// measures. It sits alone in a folder of hk's data folder.
    pub istanbul: Option<PathBuf>,
}

impl Prepared {
    /// Environment the test commands must run with.
    pub fn env(&self) -> Vec<(String, String)> {
        self.data_file
            .iter()
            .map(|f| ("COVERAGE_FILE".to_string(), f.display().to_string()))
            .collect()
    }

    /// Delete what the run left behind.
    pub fn clean(&self) {
        if let Some(r) = &self.report {
            let _ = std::fs::remove_file(r);
        }
        if let Some(d) = &self.data_file {
            let _ = std::fs::remove_file(d);
            let mut journal = d.clone().into_os_string();
            journal.push("-journal");
            let _ = std::fs::remove_file(journal);
        }
        if let Some(dir) = self.istanbul.as_ref().and_then(|i| i.parent()) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Changed lines grouped by file (relative to the root).
pub type Lines = BTreeMap<String, Vec<u32>>;

fn is_pytest(cmd: &str) -> bool {
    let cmd = crate::affected::split_env(cmd).1;
    cmd == "pytest" || cmd.starts_with("pytest ")
}

fn has_pytest_cov(root: &Path) -> bool {
    Command::new("python3")
        .args(["-c", "import pytest_cov"])
        .current_dir(root)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// A vitest needs a coverage provider it can resolve; jest has its own.
fn can_measure_js(root: &Path, cmd: &str) -> bool {
    if cmd.starts_with("npx vitest ") {
        // Node resolves upwards, so a monorepo may hoist it to a parent.
        root.ancestors().any(|d| {
            let nm = d.join("node_modules/@vitest");
            nm.join("coverage-v8").is_dir() || nm.join("coverage-istanbul").is_dir()
        })
    } else {
        cmd.starts_with("npx jest ")
    }
}

/// Rewrite the pytest and the vitest/jest commands of `cmds` to write a
/// coverage report, or `None` when there is none or measuring is not
/// possible here. Coverage and testmon do not mix: a `--testmon` run becomes
/// a plain run of the selected test files (the whole suite when nothing was
/// selected). Thresholds configured in the project are set to zero, so
/// measuring cannot fail a run that passes without it.
pub fn prepare(root: &Path, cmds: &[String], files: &[PathBuf], session: &str) -> Option<Prepared> {
    let py = cmds
        .iter()
        .position(|c| is_pytest(c))
        .filter(|_| has_pytest_cov(root));
    let js = cmds.iter().position(|c| can_measure_js(root, c));
    if py.is_none() && js.is_none() {
        return None;
    }
    let dir = crate::paths::data_dir().join("verify");
    crate::paths::create_private_dir(&dir).ok()?;
    let mut out = Prepared {
        cmds: cmds.to_vec(),
        report: None,
        data_file: None,
        istanbul: None,
    };
    if let Some(at) = py {
        let report = dir.join(format!("{session}-cov.json"));
        let (env, bare) = crate::affected::split_env(&cmds[at]);
        let base = if bare == "pytest --testmon" {
            let sel = crate::affected::pytest_selection(files, root);
            if sel.is_empty() {
                format!("{env}pytest")
            } else {
                format!("{env}pytest {}", crate::affected::quoted(&sel))
            }
        } else {
            cmds[at].clone()
        };
        let report_arg =
            crate::affected::quoted(&[format!("--cov-report=json:{}", report.display())]);
        out.cmds[at] = format!("{base} --cov {report_arg}");
        out.report = Some(report);
        out.data_file = Some(dir.join(format!("{session}-cov.data")));
    }
    if let Some(at) = js {
        let out_dir = dir.join(format!("{session}-cov-js"));
        crate::paths::create_private_dir(&out_dir).ok()?;
        let d = out_dir.display().to_string();
        let flags = if cmds[at].starts_with("npx vitest ") {
            vec![
                "--coverage.enabled".to_string(),
                "--coverage.all=false".to_string(),
                "--coverage.reporter=json".to_string(),
                format!("--coverage.reportsDirectory={d}"),
                "--coverage.thresholds.lines=0".to_string(),
                "--coverage.thresholds.functions=0".to_string(),
                "--coverage.thresholds.branches=0".to_string(),
                "--coverage.thresholds.statements=0".to_string(),
            ]
        } else {
            vec![
                "--coverage".to_string(),
                "--coverageReporters=json".to_string(),
                format!("--coverageDirectory={d}"),
                "--coverageThreshold={}".to_string(),
            ]
        };
        out.cmds[at] = format!("{} {}", cmds[at], crate::affected::quoted(&flags));
        out.istanbul = Some(out_dir.join("coverage-final.json"));
    }
    Some(out)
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
            .any(|c| matches!(c.as_os_str().to_str(), Some("tests" | "test" | "__tests__")))
}

const JS_EXTS: [&str; 7] = ["ts", "tsx", "js", "jsx", "mts", "cts", "mjs"];

fn is_js_source(rel: &str) -> bool {
    let ext = Path::new(rel).extension().and_then(|e| e.to_str());
    ext.is_some_and(|e| JS_EXTS.contains(&e) || e == "cjs")
}

/// The changed lines of each changed non-test file `keep` accepts: from the
/// diff against HEAD for tracked files, every line for untracked ones.
/// `None` when git fails.
fn changed_source_lines(root: &Path, files: &[PathBuf], keep: fn(&str) -> bool) -> Option<Lines> {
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
        if !keep(&rel) || is_test_path(&rel) {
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

/// The lines of each file of an Istanbul `coverage-final.json` that belong
/// to a statement run zero times. A statement counts as run on its first
/// line only: a hit `if` or function spans its whole body, which would hide
/// the unrun statements inside it.
fn istanbul_missing_lines(json: &str) -> Option<BTreeMap<String, BTreeSet<u32>>> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let mut out = BTreeMap::new();
    for (name, f) in v.as_object()? {
        let (Some(map), Some(counts)) = (
            f.get("statementMap").and_then(|m| m.as_object()),
            f.get("s").and_then(|m| m.as_object()),
        ) else {
            continue;
        };
        let line = |loc: &serde_json::Value, end: &str| {
            u32::try_from(loc.get(end)?.get("line")?.as_u64()?).ok()
        };
        let (mut zero, mut hit) = (BTreeSet::new(), BTreeSet::new());
        for (id, loc) in map {
            let Some(first) = line(loc, "start") else {
                continue;
            };
            if counts.get(id).and_then(|c| c.as_u64()).unwrap_or(0) > 0 {
                hit.insert(first);
            } else {
                zero.extend(first..=line(loc, "end").unwrap_or(first).max(first));
            }
        }
        out.insert(
            name.replace('\\', "/"),
            zero.difference(&hit).copied().collect(),
        );
    }
    Some(out)
}

/// The changed lines of `changed` that `missing` (per file, by relative or
/// absolute path) lists. A file it does not list is left out: hk does not
/// know whether it was omitted on purpose.
fn intersect(root: &Path, changed: Lines, missing: &BTreeMap<String, BTreeSet<u32>>) -> Lines {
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
    out
}

/// Changed lines of changed non-test files that the reports say no test
/// executed. `None` when anything cannot be read; an empty map when every
/// changed line ran.
pub fn uncovered(root: &Path, files: &[PathBuf], prep: &Prepared) -> Option<Lines> {
    let mut out = Lines::new();
    if let Some(report) = &prep.report {
        let missing = missing_lines(&std::fs::read_to_string(report).ok()?)?;
        let changed = changed_source_lines(root, files, |r| r.ends_with(".py"))?;
        out.extend(intersect(root, changed, &missing));
    }
    if let Some(report) = &prep.istanbul {
        let missing = istanbul_missing_lines(&std::fs::read_to_string(report).ok()?)?;
        let changed = changed_source_lines(root, files, is_js_source)?;
        out.extend(intersect(root, changed, &missing));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pytest_command_keeps_its_environment() {
        assert!(is_pytest("pytest --testmon"));
        assert!(is_pytest("PYTHONPATH='/p/src' pytest tests/a.py"));
        assert!(!is_pytest("PYTHONPATH=/p pytester"));
        assert!(!is_pytest("npx jest"));
    }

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
    fn reads_istanbul_json() {
        // Line 2 ran; 6-7 is one unrun statement; line 9 holds an unrun
        // statement inside a hit one (lines 8-12); line 12 is hit again.
        let j = r#"{"/p/a.ts":{
            "statementMap":{
              "0":{"start":{"line":2,"column":0},"end":{"line":2,"column":9}},
              "1":{"start":{"line":6,"column":0},"end":{"line":7,"column":9}},
              "2":{"start":{"line":8,"column":0},"end":{"line":12,"column":1}},
              "3":{"start":{"line":9,"column":2},"end":{"line":9,"column":9}},
              "4":{"start":{"line":12,"column":2},"end":{"line":12,"column":9}}},
            "s":{"0":3,"1":0,"2":1,"3":0,"4":2}},
            "/p/b.ts":{"statementMap":{}}}"#;
        let m = istanbul_missing_lines(j).unwrap();
        assert_eq!(m["/p/a.ts"], BTreeSet::from([6, 7, 9]));
        assert!(!m.contains_key("/p/b.ts"));
        assert!(istanbul_missing_lines("[").is_none());
    }

    #[test]
    fn missing_lines_meet_changed_lines_of_source_files_only() {
        let root = Path::new("/p");
        let mut changed = Lines::new();
        changed.insert("src/a.ts".into(), vec![2, 6, 7]);
        changed.insert("src/other.ts".into(), vec![1]);
        changed.insert("src/clean.ts".into(), vec![1]);
        let mut missing = BTreeMap::new();
        missing.insert("/p/src/a.ts".to_string(), BTreeSet::from([6, 7, 20]));
        missing.insert("/p/src/clean.ts".to_string(), BTreeSet::new());
        let got = intersect(root, changed, &missing);
        assert_eq!(describe(&got), "src/a.ts:6-7");
        for t in ["a.ts", "b.mjs", "c.cjs", "d.tsx", "e.jsx", "f.mts", "g.cts"] {
            assert!(is_js_source(t), "{t}");
        }
        assert!(!is_js_source("a.py") && !is_js_source("a.d"));
        for t in ["a.test.ts", "a.spec.js", "src/__tests__/a.ts", "test/a.js"] {
            assert!(is_test_path(t), "{t}");
        }
        assert!(!is_test_path("src/a.ts"));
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
