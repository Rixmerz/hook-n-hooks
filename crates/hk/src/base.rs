//! What changed since a session began.
//!
//! `git diff HEAD` is not "what Claude changed": work Claude commits drops out
//! of it, and what the person left uncommitted before the session is in it. So
//! the first hook of a session records where the project stood (the commit and
//! the files that already differed from it) and the Stop check compares with
//! that.
//!
//! Commits that arrive by `git pull` or by switching branch are not the
//! session's work: only those the reflog says were made here count.

use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The empty tree, to compare with in a repository without commits.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Changed files as absolute paths: those that exist and those that are gone.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Changes {
    pub files: Vec<PathBuf>,
    pub deleted: Vec<PathBuf>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.deleted.is_empty()
    }

    /// Both kinds, for a fingerprint.
    pub fn all(&self) -> Vec<PathBuf> {
        self.files.iter().chain(&self.deleted).cloned().collect()
    }

    fn of(root: &Path, names: impl IntoIterator<Item = String>) -> Changes {
        let mut c = Changes::default();
        for n in names {
            let p = root.join(n);
            if p.is_file() {
                c.files.push(p);
            } else if !p.exists() {
                c.deleted.push(p);
            }
        }
        c
    }
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    // quotePath: a name with an accent would come back quoted and escaped.
    let o = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

fn git_lines(root: &Path, args: &[&str]) -> BTreeSet<String> {
    git(root, args)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

fn commit(root: &Path, rev: &str) -> Option<String> {
    let rev = format!("{rev}^{{commit}}");
    let s = git(root, &["rev-parse", "--verify", "--quiet", &rev])?;
    Some(s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Names that differ from `rev` in the working tree, untracked ones included.
fn differs(root: &Path, rev: &str) -> BTreeSet<String> {
    let mut names = git_lines(root, &["diff", "--name-only", "--no-renames", rev, "--"]);
    names.extend(git_lines(
        root,
        &["ls-files", "--others", "--exclude-standard"],
    ));
    names
}

fn uncommitted(root: &Path) -> BTreeSet<String> {
    let head = commit(root, "HEAD");
    differs(root, head.as_deref().unwrap_or(EMPTY_TREE))
}

/// Files and folders under `root` that git ignores. A folder with nothing
/// tracked in it comes as one name.
pub fn ignored(root: &Path) -> HashSet<PathBuf> {
    let args = [
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
        "-z",
    ];
    git(root, &args)
        .unwrap_or_default()
        .split('\0')
        .filter(|n| !n.is_empty())
        .map(|n| root.join(n.trim_end_matches('/')))
        .collect()
}

/// Work of this session that no commit holds.
pub struct Pile {
    pub files: usize,
    /// Seconds since the last commit, or since the session began if later.
    pub age: u64,
    pub head: String,
}

/// The uncommitted work under `root`, without what was there before the
/// session. `None` when the session has no record of how it began.
pub fn pile(root: &Path, session: &str, now: u64) -> Option<Pile> {
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(file(root, session)).ok()?).ok()?;
    let began = v["at"].as_u64()?;
    let head = commit(root, "HEAD").unwrap_or_default();
    let landed = git(root, &["log", "-1", "--format=%ct"])
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let mut names = uncommitted(root);
    names.retain(|n| !untouched(root, &v, n));
    Some(Pile {
        files: names.len(),
        age: now.saturating_sub(began.max(landed)),
        head,
    })
}

/// Whether `n` is as it was when the record `v` of the session was made.
fn untouched(root: &Path, v: &Value, n: &str) -> bool {
    v["dirty"]
        .get(n)
        .is_some_and(|s| *s == json!(stamp(&root.join(n))))
}

/// Size and modification time; `None` for a file that is gone.
fn stamp(p: &Path) -> Option<(u64, u64)> {
    let m = std::fs::metadata(p).ok()?;
    let t = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some((m.len(), t.as_nanos() as u64))
}

/// Everything uncommitted under `root`.
pub fn working_tree(root: &Path) -> Changes {
    Changes::of(root, uncommitted(root))
}

fn file(root: &Path, session: &str) -> PathBuf {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(root, &mut h);
    crate::session::file(
        session,
        &format!("{:016x}.base", std::hash::Hasher::finish(&h)),
    )
}

/// Record where `root` stands, unless this session already did.
pub fn remember(root: &Path, session: &str) {
    let f = file(root, session);
    if session == "unknown" || f.is_file() || !root.join(".git").exists() {
        return;
    }
    save(root, session, &uncommitted(root));
}

fn save(root: &Path, session: &str, dirty: &BTreeSet<String>) {
    let stamps: BTreeMap<&String, Value> = dirty
        .iter()
        .map(|n| (n, json!(stamp(&root.join(n)))))
        .collect();
    let v = json!({
        "commit": commit(root, "HEAD"), "dirty": stamps, "moves": moves(root).len(),
        "at": crate::paths::now(),
    });
    crate::session::write(&file(root, session), &v.to_string());
}

/// What changed under `root` since [`remember`]; everything uncommitted when
/// this session has no record of it.
pub fn since(root: &Path, session: &str) -> Changes {
    let now = uncommitted(root);
    let Some(v) = std::fs::read_to_string(file(root, session))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    else {
        return Changes::of(root, now);
    };
    let mut names = now;
    names.extend(committed_since(root, &v));
    names.retain(|n| !untouched(root, &v, n));
    Changes::of(root, names)
}

/// The committed part of the session's work was checked and passed: from here
/// on only later commits count. What was dirty before the session stays out.
pub fn passed(root: &Path, session: &str) {
    let f = file(root, session);
    let Some(mut v) = std::fs::read_to_string(&f)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    else {
        return;
    };
    v["commit"] = json!(commit(root, "HEAD"));
    crate::session::write(&f, &v.to_string());
}

fn seen_file(root: &Path, session: &str) -> PathBuf {
    file(root, session).with_extension("seen")
}

/// The uncommitted files under `root` that changed since the last call in
/// this session (or since it began), other than through [`saw`]: what a shell
/// command just wrote. With nothing to compare to, none.
pub fn touched(root: &Path, session: &str) -> Vec<PathBuf> {
    let now: BTreeMap<String, Value> = uncommitted(root)
        .into_iter()
        .map(|n| {
            let s = json!(stamp(&root.join(&n)));
            (n, s)
        })
        .collect();
    let f = seen_file(root, session);
    let read = |p: &Path| serde_json::from_str::<Value>(&std::fs::read_to_string(p).ok()?).ok();
    let before = read(&f).or_else(|| Some(read(&file(root, session))?["dirty"].take()));
    crate::session::write(&f, &json!(now).to_string());
    let Some(before) = before else {
        return Vec::new();
    };
    now.iter()
        .filter(|(n, s)| before.get(n) != Some(s))
        .map(|(n, _)| root.join(n))
        .filter(|p| p.is_file())
        .collect()
}

/// `path` was just edited by a tool hk already handled.
pub fn saw(root: &Path, session: &str, path: &Path) {
    let Ok(name) = path.strip_prefix(root) else {
        return;
    };
    let f = seen_file(root, session);
    let mut v = std::fs::read_to_string(&f)
        .or_else(|_| std::fs::read_to_string(file(root, session)))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or_else(|| json!({}));
    if v.get("dirty").is_some_and(Value::is_object) {
        v = v["dirty"].take();
    }
    v[name.to_string_lossy().replace('\\', "/")] = json!(stamp(path));
    crate::session::write(&f, &v.to_string());
}

/// Whether `path` is new to git.
pub fn untracked(root: &Path, path: &Path) -> bool {
    let p = path.to_string_lossy();
    git(root, &["ls-files", "--error-unmatch", "--", &p]).is_none()
}

/// The reflog of `HEAD`, newest first: `<commit> <what moved it there>`.
fn moves(root: &Path) -> Vec<String> {
    git(root, &["reflog", "show", "--format=%H %gs", "HEAD"])
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

/// Files of the commits made here after `base` (from the start of history
/// when there was no commit yet).
fn committed_since(root: &Path, record: &Value) -> BTreeSet<String> {
    let mut range = vec!["rev-list", "--no-merges", "HEAD"];
    let not = record["commit"].as_str().map(|b| format!("^{b}"));
    range.extend(not.as_deref());
    let new = git_lines(root, &range);
    if new.is_empty() {
        return BTreeSet::new();
    }
    // `git commit`, `--amend`, `cherry-pick`, `revert`, `rebase` and `am` make
    // commits here; `pull`, `merge`, `checkout` and `reset` bring others' ones.
    // Only the moves since the record: a branch from last week was made here too.
    let moves = moves(root);
    let before = record["moves"].as_u64().unwrap_or(0) as usize;
    let made: BTreeSet<String> = moves[..moves.len().saturating_sub(before)]
        .iter()
        .filter_map(|l| {
            let (hash, what) = l.split_once(' ')?;
            ["commit", "cherry-pick", "revert", "rebase", "am"]
                .iter()
                .any(|w| what.starts_with(w))
                .then(|| hash.to_string())
        })
        .collect();
    let mut names = BTreeSet::new();
    for c in new.intersection(&made) {
        names.extend(git_lines(
            root,
            &[
                "diff-tree",
                "--root",
                "--no-commit-id",
                "--name-only",
                "--no-renames",
                "-r",
                c,
            ],
        ));
    }
    names
}

/// What `hk verify` run by hand looks at, and how to say it: the commits that
/// are not on the upstream branch (or on the default one) plus whatever is
/// uncommitted. With neither, the last commit, so that work just committed is
/// not taken for "nothing to check".
pub fn by_hand(root: &Path, base: Option<&str>) -> Result<(Changes, String), String> {
    let at = |rev: &str| Changes::of(root, differs(root, rev));
    if let Some(b) = base {
        let c = commit(root, b).ok_or_else(|| format!("no commit `{b}` here"))?;
        return Ok((at(&c), format!("changes since {b}")));
    }
    let Some(head) = commit(root, "HEAD") else {
        return Ok((working_tree(root), "uncommitted changes".into()));
    };
    for up in ["@{upstream}", "origin/HEAD", "main", "master"] {
        let fork = commit(root, up)
            .and_then(|u| git(root, &["merge-base", "HEAD", &u]))
            .map(|s| s.trim().to_string());
        if let Some(fork) = fork.filter(|f| !f.is_empty()) {
            if fork != head {
                let name = up.trim_matches(['@', '{', '}']);
                return Ok((at(&fork), format!("changes since {name}")));
            }
            // On or behind it: the later names would say no more.
            break;
        }
    }
    let dirty = working_tree(root);
    if dirty.is_empty() {
        if let Some(parent) = commit(root, "HEAD~1") {
            return Ok((at(&parent), "the last commit".into()));
        }
        return Ok((at(EMPTY_TREE), "the last commit".into()));
    }
    Ok((dirty, "uncommitted changes".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hk-base-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let d = std::fs::canonicalize(&d).unwrap();
        run(&d, &["init", "-q", "-b", "main"]);
        d
    }

    fn run(d: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(d)
            .output()
            .unwrap();
        assert!(ok.status.success(), "{args:?} {ok:?}");
    }

    fn put(d: &Path, f: &str, text: &str) {
        std::fs::write(d.join(f), text).unwrap();
    }

    fn all(d: &Path) {
        run(d, &["add", "-A"]);
        run(d, &["commit", "-q", "-m", "x"]);
    }

    fn names(c: &[PathBuf]) -> Vec<String> {
        c.iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_session_sees_its_commits_and_deletions_not_what_was_there() {
        let d = repo("session");
        let s = format!("base-{}", std::process::id());
        for f in ["a.txt", "gone.txt", "mine.txt"] {
            put(&d, f, "1");
        }
        all(&d);
        put(&d, "mine.txt", "left by the person");
        remember(&d, &s);
        assert!(since(&d, &s).is_empty());

        put(&d, "a.txt", "22");
        put(&d, "ñu.txt", "new");
        run(&d, &["add", "a.txt", "ñu.txt"]);
        run(&d, &["commit", "-q", "-m", "work"]);
        std::fs::remove_file(d.join("gone.txt")).unwrap();
        let c = since(&d, &s);
        assert_eq!(names(&c.files), ["a.txt", "ñu.txt"]);
        assert_eq!(names(&c.deleted), ["gone.txt"]);

        // A second call does not move the base; a pass moves past the commits.
        remember(&d, &s);
        assert_eq!(since(&d, &s), c);
        passed(&d, &s);
        let c = since(&d, &s);
        assert_eq!(
            (c.files.len(), names(&c.deleted)),
            (0, vec!["gone.txt".into()])
        );
        // The person's file counts once the session touches it.
        put(&d, "mine.txt", "touched by the session too");
        assert_eq!(names(&since(&d, &s).files), ["mine.txt"]);
        let _ = std::fs::remove_file(file(&d, &s));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_pile_is_the_uncommitted_work_of_the_session() {
        let d = repo("pile");
        let s = format!("pile-{}", std::process::id());
        put(&d, "a.txt", "1");
        all(&d);
        put(&d, "old.txt", "there before");
        assert!(pile(&d, &s, 0).is_none(), "nothing is known of the session");
        remember(&d, &s);
        put(&d, "a.txt", "22");
        put(&d, "new.txt", "1");
        let later = crate::paths::now() + 7_200;
        let p = pile(&d, &s, later).unwrap();
        assert_eq!(p.files, 2);
        assert!((7_190..=7_210).contains(&p.age), "{}", p.age);
        all(&d);
        let landed = pile(&d, &s, later).unwrap();
        assert_eq!(landed.files, 0);
        assert_ne!(landed.head, p.head);
        let _ = std::fs::remove_file(file(&d, &s));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn only_what_the_shell_wrote_is_touched() {
        let d = repo("touched");
        let s = format!("touched-{}", std::process::id());
        put(&d, "a.txt", "1");
        all(&d);
        put(&d, "old.txt", "there before");
        remember(&d, &s);
        put(&d, "new.txt", "1");
        assert_eq!(names(&touched(&d, &s)), ["new.txt"]);
        assert!(touched(&d, &s).is_empty());
        // Edited by a tool hk saw, and by the shell.
        put(&d, "a.txt", "by the Edit tool");
        saw(&d, &s, &d.join("a.txt"));
        put(&d, "new.txt", "by the shell");
        assert_eq!(names(&touched(&d, &s)), ["new.txt"]);
        assert!(untracked(&d, &d.join("new.txt")) && !untracked(&d, &d.join("a.txt")));
        let _ = std::fs::remove_file(file(&d, &s));
        let _ = std::fs::remove_file(seen_file(&d, &s));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn commits_that_arrive_by_merge_are_not_the_sessions() {
        let d = repo("merge");
        let s = format!("merge-{}", std::process::id());
        put(&d, "a.txt", "1");
        all(&d);
        run(&d, &["checkout", "-q", "-b", "other"]);
        put(&d, "theirs.txt", "1");
        all(&d);
        run(&d, &["checkout", "-q", "main"]);
        remember(&d, &s);
        run(&d, &["merge", "-q", "--ff-only", "other"]);
        assert!(since(&d, &s).is_empty());
        let _ = std::fs::remove_file(file(&d, &s));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn by_hand_never_calls_committed_work_nothing() {
        let d = repo("hand");
        put(&d, "a.txt", "1");
        all(&d);
        let get = |d: &Path| {
            let (c, what) = by_hand(d, None).unwrap();
            (names(&c.files), what)
        };
        // One commit and a clean tree: that commit.
        assert_eq!(get(&d), (vec!["a.txt".into()], "the last commit".into()));
        put(&d, "b.txt", "1");
        assert_eq!(
            get(&d),
            (vec!["b.txt".into()], "uncommitted changes".into())
        );
        // On a branch: everything since it left main.
        run(&d, &["checkout", "-q", "-b", "work"]);
        all(&d);
        put(&d, "c.txt", "1");
        assert_eq!(
            get(&d),
            (
                vec!["b.txt".into(), "c.txt".into()],
                "changes since main".into()
            )
        );
        assert!(by_hand(&d, Some("nope")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
