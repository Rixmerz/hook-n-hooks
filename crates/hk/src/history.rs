//! Compare a test run with the previous run of the same command in the same
//! project: which failures are new and which were fixed. Iterating on a fix
//! then shows the delta instead of the same summary again.
//!
//! One small file per (project, command) under `<data>/history/`, holding the
//! `FAIL ...` headers of the last run, after a `#tree <hash>` line: a
//! fingerprint of the working tree (HEAD, the diff against it and the
//! untracked files). A test that changes result while the fingerprint stays
//! the same changed without a code change: it is flaky, or depends on
//! something outside the tree. Those flips are counted per project, and a
//! failing test that flipped [`FLAKY_AT`] times before is named as known
//! flaky, so the agent does not chase it as a regression.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

fn file_for(project: &Path, argv: &[String]) -> PathBuf {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    project.hash(&mut h);
    argv.hash(&mut h);
    crate::paths::data_dir()
        .join("history")
        .join(format!("{:016x}.txt", h.finish()))
}

/// Failure names in a compacted test summary (`FAIL <name>` lines).
pub fn failures(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|l| l.strip_prefix("FAIL "))
        .map(|n| n.trim().to_string())
        .collect()
}

fn is_test_summary(text: &str) -> bool {
    let first = text.lines().next().unwrap_or("");
    first.starts_with('✓') || first.starts_with('✗')
}

/// Flips without a code change after which a failing test is called flaky.
pub const FLAKY_AT: u32 = 2;

/// Record this run and describe how it differs from the previous one. `None`
/// for non-test output, a first run, or no change in the failure set.
pub fn compare(project: &Path, argv: &[String], text: &str, filter: &str) -> Option<String> {
    if !is_test_summary(text) || filter == crate::filters::generic::NAME {
        return None;
    }
    let path = file_for(project, argv);
    let now = failures(text);
    let tree = tree_fingerprint(project);
    let prev = std::fs::read_to_string(&path).ok().map(|s| parse(&s));
    if let Some(dir) = path.parent() {
        let _ = crate::paths::create_private_dir(dir);
    }
    let _ = std::fs::write(&path, render(tree.as_deref(), &now));
    let (prev_tree, before) = prev?;
    let flips_file = flaky_file(project);
    let mut flips = load_flips(&flips_file);
    let mut notes = Vec::new();
    // Known flaky before this run's flips are counted.
    let known: Vec<String> = now
        .iter()
        .filter(|n| flips.get(*n).copied().unwrap_or(0) >= FLAKY_AT)
        .map(|n| format!("{n} ({}x)", flips[n]))
        .collect();
    if tree.is_some() && tree == prev_tree {
        let changed: Vec<&String> = now.symmetric_difference(&before).collect();
        if !changed.is_empty() {
            for n in &changed {
                *flips.entry((*n).clone()).or_default() += 1;
            }
            save_flips(&flips_file, &flips);
            notes.push(format!(
                "[hk] same code as last run: {} test(s) changed result without a code change (flaky?)",
                changed.len()
            ));
        }
    }
    if !known.is_empty() {
        notes.push(format!(
            "[hk] known flaky (changed result without a code change before): {}",
            known.join(", ")
        ));
    }
    let delta = describe(&before, &now);
    let all: Vec<String> = delta.into_iter().chain(notes).collect();
    (!all.is_empty()).then(|| all.join("\n"))
}

fn parse(s: &str) -> (Option<String>, BTreeSet<String>) {
    let mut tree = None;
    let mut set = BTreeSet::new();
    for l in s.lines() {
        if let Some(t) = l.strip_prefix("#tree ") {
            tree = Some(t.to_string());
        } else if !l.is_empty() {
            set.insert(l.to_string());
        }
    }
    (tree, set)
}

fn render(tree: Option<&str>, now: &BTreeSet<String>) -> String {
    let mut lines: Vec<String> = tree.map(|t| format!("#tree {t}")).into_iter().collect();
    lines.extend(now.iter().cloned());
    lines.join("\n")
}

fn flaky_file(project: &Path) -> PathBuf {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    project.hash(&mut h);
    crate::paths::data_dir()
        .join("history")
        .join(format!("flaky-{:016x}.txt", h.finish()))
}

fn load_flips(path: &Path) -> BTreeMap<String, u32> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (n, name) = l.split_once('\t')?;
            Some((name.to_string(), n.parse().ok()?))
        })
        .collect()
}

fn save_flips(path: &Path, flips: &BTreeMap<String, u32>) {
    let body: Vec<String> = flips.iter().map(|(k, v)| format!("{v}\t{k}")).collect();
    let _ = std::fs::write(path, body.join("\n"));
}

/// A hash of HEAD, the diff against it and the untracked files; `None`
/// outside git or when git fails. Runs only after a test command, which
/// takes far longer than these two git calls.
fn tree_fingerprint(project: &Path) -> Option<String> {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(project)
            .args(args)
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| o.stdout)
    };
    let head = git(&["rev-parse", "HEAD"])?;
    let diff = git(&["diff", "HEAD", "--no-ext-diff", "--no-color"])?;
    let untracked = git(&["status", "--porcelain=v1", "--untracked-files=all"])?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (head, diff, untracked).hash(&mut h);
    Some(format!("{:016x}", h.finish()))
}

pub fn describe(before: &BTreeSet<String>, now: &BTreeSet<String>) -> Option<String> {
    let new: Vec<&String> = now.difference(before).collect();
    let fixed: Vec<&String> = before.difference(now).collect();
    if new.is_empty() && fixed.is_empty() {
        return (!now.is_empty()).then(|| "[hk] vs last run: same failures".to_string());
    }
    let mut parts = Vec::new();
    if !new.is_empty() {
        parts.push(format!("{} new", new.len()));
    }
    if !fixed.is_empty() {
        parts.push(format!("{} fixed", fixed.len()));
    }
    let mut out = format!("[hk] vs last run: {}", parts.join(", "));
    for n in new.iter().take(10) {
        out.push_str(&format!("\n  + {n}"));
    }
    for f in fixed.iter().take(10) {
        out.push_str(&format!("\n  - {f}"));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_delta() {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        let d = describe(&set(&["a", "b"]), &set(&["b", "c"])).unwrap();
        assert!(d.starts_with("[hk] vs last run: 1 new, 1 fixed"));
        assert!(d.contains("+ c") && d.contains("- a"));
        assert_eq!(describe(&set(&[]), &set(&[])), None);
        assert_eq!(
            failures("✗ 1 failed\nFAIL a > b\n  expected"),
            set(&["a > b"])
        );
    }

    #[test]
    fn history_file_keeps_the_tree_line_apart() {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        let body = render(Some("abc"), &set(&["t1", "t2"]));
        assert_eq!(parse(&body), (Some("abc".into()), set(&["t1", "t2"])));
        // Files written before the tree line existed still read.
        assert_eq!(parse("t1\nt2"), (None, set(&["t1", "t2"])));
    }

    #[test]
    fn flips_round_trip() {
        let dir = std::env::temp_dir().join(format!("hk-flaky-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("f.txt");
        let mut m = BTreeMap::new();
        m.insert("a > b".to_string(), 3u32);
        save_flips(&p, &m);
        assert_eq!(load_flips(&p), m);
        let _ = std::fs::remove_dir_all(dir);
    }
}
