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
//! Python (pytest-cov), TypeScript/JavaScript (vitest and jest, through
//! their Istanbul JSON report), Java/Kotlin (JaCoCo) and C#/F# (coverlet's
//! Cobertura report) are supported; another language adds a branch to each
//! of those two functions. A project with several is measured for all.
//!
//! JaCoCo needs no project setup: Maven gets the plugin's goals on the
//! command line, Gradle an init script that applies it. Its XML reports are
//! build output, so they stay where the build writes them (`target/`,
//! `build/`) and only those written by this run are read. JaCoCo measures
//! each module's own tests, so a line run only by another module's tests
//! counts as not run. .NET is measured only when the test project already
//! references `coverlet.collector`, as `dotnet new xunit` does.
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
    /// When the commands were prepared: JaCoCo reports older than this
    /// are from an earlier build.
    pub started: Option<std::time::SystemTime>,
    /// The Gradle init script that applies JaCoCo, in hk's data folder.
    pub init_script: Option<PathBuf>,
    /// Where `dotnet test` writes its Cobertura reports.
    pub cobertura: Option<PathBuf>,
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
        if let Some(f) = &self.init_script {
            let _ = std::fs::remove_file(f);
        }
        if let Some(d) = &self.cobertura {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// Changed lines grouped by file (relative to the root).
pub type Lines = BTreeMap<String, Vec<u32>>;

fn runner(cmd: &str) -> Option<&str> {
    crate::affected::pytest_runner(crate::affected::split_env(cmd).1)
}

fn is_pytest(cmd: &str) -> bool {
    runner(cmd).is_some()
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

const JACOCO: &str = "org.jacoco:jacoco-maven-plugin:0.8.12";

/// `mvn`/`./mvnw` running the `test` phase: the program and what follows `test`.
fn maven_test(cmd: &str) -> Option<(&str, &str)> {
    let (prog, rest) = cmd.split_once(' ')?;
    let rest = rest.strip_prefix("test")?;
    (matches!(prog, "mvn" | "./mvnw") && (rest.is_empty() || rest.starts_with(' ')))
        .then_some((prog, rest))
}

fn gradle_test(cmd: &str) -> Option<(&str, &str)> {
    let (prog, rest) = cmd.split_once(' ')?;
    let task = rest.split_whitespace().next()?;
    (matches!(prog, "gradle" | "./gradlew") && (task == "test" || task.ends_with(":test")))
        .then_some((prog, rest))
}

/// Applies JaCoCo to every Java (and Kotlin, which applies `java`) project
/// and writes its XML report after each test task.
const GRADLE_INIT: &str = "allprojects {
    plugins.withId('java') {
        apply plugin: 'jacoco'
        tasks.named('jacocoTestReport') { reports { xml.required = true } }
        tasks.withType(Test).configureEach { finalizedBy tasks.named('jacocoTestReport') }
    }
}
";

/// `dotnet test <project>` whose project references coverlet's collector.
fn dotnet_measurable(root: &Path, cmd: &str) -> bool {
    let Some(rest) = cmd.strip_prefix("dotnet test ") else {
        return false;
    };
    let project = rest
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches('\'');
    std::fs::read_to_string(root.join(project)).is_ok_and(|t| t.contains("coverlet.collector"))
}

/// Rewrite the pytest and the vitest/jest commands of `cmds` to write a
/// coverage report, or `None` when there is none or measuring is not
/// possible here. Coverage and testmon do not mix: a `--testmon` run becomes
/// a plain run of the selected test files (the whole suite when nothing was
/// selected). Thresholds configured in the project are set to zero, so
/// measuring cannot fail a run that passes without it.
pub fn prepare(root: &Path, cmds: &[String], files: &[PathBuf], session: &str) -> Option<Prepared> {
    let py = cmds.iter().position(|c| is_pytest(c)).filter(|&at| {
        runner(&cmds[at]).is_some_and(|r| crate::affected::python_has(root, r, "pytest_cov"))
    });
    let js = cmds.iter().position(|c| can_measure_js(root, c));
    let mvn: Vec<usize> = (0..cmds.len())
        .filter(|&i| maven_test(&cmds[i]).is_some())
        .collect();
    let gradle: Vec<usize> = (0..cmds.len())
        .filter(|&i| gradle_test(&cmds[i]).is_some())
        .collect();
    let net: Vec<usize> = (0..cmds.len())
        .filter(|&i| dotnet_measurable(root, &cmds[i]))
        .collect();
    if py.is_none() && js.is_none() && mvn.is_empty() && gradle.is_empty() && net.is_empty() {
        return None;
    }
    let dir = crate::paths::data_dir().join("verify");
    crate::paths::create_private_dir(&dir).ok()?;
    let mut out = Prepared {
        cmds: cmds.to_vec(),
        report: None,
        data_file: None,
        istanbul: None,
        started: Some(std::time::SystemTime::now()),
        init_script: None,
        cobertura: None,
    };
    for &at in &mvn {
        let (prog, rest) = maven_test(&cmds[at])?;
        out.cmds[at] = format!("{prog} {JACOCO}:prepare-agent test {JACOCO}:report{rest}");
    }
    if !gradle.is_empty() {
        let script = dir.join(format!("{session}-jacoco.gradle"));
        std::fs::write(&script, GRADLE_INIT).ok()?;
        let arg = crate::affected::quoted(&[script.display().to_string()]);
        for &at in &gradle {
            let (prog, rest) = gradle_test(&cmds[at])?;
            out.cmds[at] = format!("{prog} --init-script {arg} {rest}");
        }
        out.init_script = Some(script);
    }
    if !net.is_empty() {
        let results = dir.join(format!("{session}-cov-net"));
        crate::paths::create_private_dir(&results).ok()?;
        let arg = crate::affected::quoted(&[results.display().to_string()]);
        for &at in &net {
            out.cmds[at] = format!(
                "{} --collect 'XPlat Code Coverage' --results-directory {arg}",
                cmds[at]
            );
        }
        out.cobertura = Some(results);
    }
    if let Some(at) = py {
        let report = dir.join(format!("{session}-cov.json"));
        let (env, bare) = crate::affected::split_env(&cmds[at]);
        let runner = crate::affected::pytest_runner(bare)?;
        let base = if bare[runner.len()..] == *" --testmon" {
            let sel = crate::affected::pytest_selection(files, root);
            if sel.is_empty() {
                format!("{env}{runner}")
            } else {
                format!("{env}{runner} {}", crate::affected::quoted(&sel))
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

/// The value of `name="…"` in one XML tag.
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
    let len = tag[at..].find('"')?;
    Some(&tag[at..at + len])
}

/// The XML tags of `xml`, without `<` and `>`. Enough for the flat,
/// machine-written reports read here.
fn tags(xml: &str) -> impl Iterator<Item = &str> {
    xml.split('<')
        .filter_map(|t| t.split_once('>').map(|(t, _)| t))
}

/// Lines with missed and no covered instructions, per `package/File.java`
/// of a JaCoCo XML report.
fn jacoco_missing_lines(xml: &str) -> BTreeMap<String, BTreeSet<u32>> {
    let (mut pkg, mut file) = (String::new(), None::<String>);
    let mut out: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for t in tags(xml) {
        if t.starts_with("package ") {
            pkg = attr(t, "name").unwrap_or("").to_string();
        } else if t.starts_with("sourcefile ") {
            let name = attr(t, "name").unwrap_or("");
            let f = if pkg.is_empty() {
                name.to_string()
            } else {
                format!("{pkg}/{name}")
            };
            out.entry(f.clone()).or_default();
            file = Some(f);
        } else if t.starts_with("/sourcefile") {
            file = None;
        } else if let (true, Some(f)) = (t.starts_with("line "), &file) {
            let n = |k| attr(t, k).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
            if n("ci") == 0 && n("mi") > 0 {
                out.entry(f.clone()).or_default().insert(n("nr"));
            }
        }
    }
    out
}

/// Lines hit zero times per file of a Cobertura report, by the path it
/// gives and by that path under each `<source>`.
fn cobertura_missing_lines(xml: &str) -> BTreeMap<String, BTreeSet<u32>> {
    let sources: Vec<String> = xml
        .split("<source>")
        .skip(1)
        .filter_map(|s| {
            s.split_once("</source>")
                .map(|(s, _)| s.trim().replace('\\', "/"))
        })
        .collect();
    let mut file = None::<String>;
    let mut by_file: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for t in tags(xml) {
        if t.starts_with("class ") {
            file = attr(t, "filename").map(|f| f.replace('\\', "/"));
            if let Some(f) = &file {
                by_file.entry(f.clone()).or_default();
            }
        } else if let (true, Some(f)) = (t.starts_with("line "), &file) {
            if attr(t, "hits") == Some("0") {
                if let Some(n) = attr(t, "number").and_then(|v| v.parse().ok()) {
                    by_file.entry(f.clone()).or_default().insert(n);
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    for (f, lines) in by_file {
        for s in &sources {
            out.insert(format!("{}/{f}", s.trim_end_matches('/')), lines.clone());
        }
        out.insert(f, lines);
    }
    out
}

/// Files under `dir` (not in hidden or dependency folders) that `want`
/// accepts by path.
fn find_files(dir: &Path, want: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name();
            let name = name.to_string_lossy();
            if p.is_dir() {
                if !name.starts_with('.') && name != "node_modules" {
                    stack.push(p);
                }
            } else if want(&p) {
                out.push(p);
            }
        }
    }
    out
}

fn is_jacoco_report(p: &Path) -> bool {
    let s = p.to_string_lossy().replace('\\', "/");
    s.ends_with("/target/site/jacoco/jacoco.xml")
        || s.ends_with("/build/reports/jacoco/test/jacocoTestReport.xml")
}

fn has_ext(rel: &str, exts: &[&str]) -> bool {
    Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.contains(&e))
}

/// JaCoCo names a file by package (`com/a/B.java`): key each changed file
/// by its own path when it ends with one of those.
fn by_package(
    changed: &Lines,
    missing: BTreeMap<String, BTreeSet<u32>>,
) -> BTreeMap<String, BTreeSet<u32>> {
    changed
        .keys()
        .filter_map(|rel| {
            let (_, v) = missing
                .iter()
                .find(|(k, _)| rel.ends_with(&format!("/{k}")))?;
            Some((rel.clone(), v.clone()))
        })
        .collect()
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
    if let Some(started) = prep.started {
        let fresh = |p: &Path| {
            is_jacoco_report(p)
                && std::fs::metadata(p)
                    .and_then(|m| m.modified())
                    .is_ok_and(|m| m >= started)
        };
        let mut missing = BTreeMap::new();
        for r in find_files(root, &fresh) {
            missing.extend(jacoco_missing_lines(&std::fs::read_to_string(r).ok()?));
        }
        if !missing.is_empty() {
            let changed = changed_source_lines(root, files, |r| has_ext(r, &["java", "kt"]))?;
            let missing = by_package(&changed, missing);
            out.extend(intersect(root, changed, &missing));
        }
    }
    if let Some(dir) = &prep.cobertura {
        let mut missing = BTreeMap::new();
        for r in find_files(dir, &|p| p.ends_with("coverage.cobertura.xml")) {
            missing.extend(cobertura_missing_lines(&std::fs::read_to_string(r).ok()?));
        }
        let changed = changed_source_lines(root, files, |r| has_ext(r, &["cs", "fs"]))?;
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
        assert!(is_pytest("PYTHONPATH=/p .venv/bin/pytest tests/a.py"));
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

    #[test]
    fn jvm_and_dotnet_commands_measure() {
        let p = prepare(
            Path::new("/nonexistent-hk"),
            &[
                "./mvnw test -pl core -am -Dtest=ATest".to_string(),
                "gradle :libs:pay:test --tests PayTest".to_string(),
                "cargo test".to_string(),
            ],
            &[],
            "t-jvm",
        )
        .unwrap();
        assert_eq!(
            p.cmds[0],
            format!("./mvnw {JACOCO}:prepare-agent test {JACOCO}:report -pl core -am -Dtest=ATest")
        );
        assert!(p.cmds[1].starts_with("gradle --init-script "));
        assert!(p.cmds[1].ends_with(" :libs:pay:test --tests PayTest"));
        assert_eq!(p.cmds[2], "cargo test");
        p.clean();
        assert!(maven_test("mvn testx").is_none() && maven_test("mvn -q compile").is_none());
        assert!(gradle_test("./gradlew classes").is_none());
    }

    #[test]
    fn reads_jacoco_xml() {
        let x = r#"<?xml version="1.0"?><report name="r"><package name="com/a"><class name="com/a/B"/><sourcefile name="B.java"><line nr="3" mi="0" ci="2" mb="0" cb="0"/><line nr="5" mi="4" ci="0" mb="0" cb="0"/><line nr="6" mi="1" ci="1" mb="0" cb="0"/></sourcefile></package><package name="com/c"><sourcefile name="D.kt"></sourcefile></package></report>"#;
        let m = jacoco_missing_lines(x);
        assert_eq!(m["com/a/B.java"], BTreeSet::from([5]));
        assert!(m["com/c/D.kt"].is_empty());
        let mut changed = Lines::new();
        changed.insert("core/src/main/java/com/a/B.java".into(), vec![3, 5]);
        let m = by_package(&changed, m);
        let got = intersect(Path::new("/p"), changed, &m);
        assert_eq!(describe(&got), "core/src/main/java/com/a/B.java:5");
    }

    #[test]
    fn reads_cobertura_xml() {
        let x = r#"<coverage><sources><source>/p/App/</source></sources><packages><package name="App"><classes><class name="App.Billing" filename="Billing.cs"><methods/><lines><line number="4" hits="1"/><line number="7" hits="0"/></lines></class></classes></package></packages></coverage>"#;
        let m = cobertura_missing_lines(x);
        assert_eq!(m["/p/App/Billing.cs"], BTreeSet::from([7]));
        let mut changed = Lines::new();
        changed.insert("App/Billing.cs".into(), vec![4, 7]);
        assert_eq!(
            describe(&intersect(Path::new("/p"), changed, &m)),
            "App/Billing.cs:7"
        );
    }
}
