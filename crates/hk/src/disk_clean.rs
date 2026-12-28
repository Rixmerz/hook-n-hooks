//! `hk disk clean`: delete the build output and installed dependencies of
//! projects nobody opened for a while, and name the active ones whose caches
//! grew past a limit.
//!
//! Off by default (`[disk_clean] enabled`), and read from the user's own
//! config only: a cloned repository must not decide what is deleted
//! elsewhere on the machine. When it is on, SessionStart starts one detached
//! run a day; what that run did is said at the next SessionStart.
//!
//! Every doubt keeps the folder. A cache is deleted only when:
//! - it is one of [`KINDS`], next to the files that can rebuild it;
//! - git, where there is a repository, tracks nothing inside it;
//! - no source file, commit, Claude session or cache entry of the project
//!   changed within `idle_days`, and the whole project could be read;
//! - no process works in the project (Linux), no program on `PATH` links
//!   into the cache, and no service, launcher, shell or Claude Code setting
//!   names the project.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};

use crate::config::DiskClean;
use crate::disk::{is_tagged, size};
use crate::tmpguard::human;

const DAY: u64 = 24 * 3600;
/// Time between two automatic runs.
const EVERY_S: u64 = DAY;
/// An active project over the limit is named again after this long.
const WARN_AGAIN_S: u64 = 7 * DAY;
/// Deepest folder level searched under the home directory.
const MAX_DEPTH: usize = 9;
/// Time allowed to look at every project.
const BUDGET: Duration = Duration::from_secs(300);
const GIT_LIMIT: Duration = Duration::from_secs(20);
const WORKERS: usize = 4;

/// The cache folders this deletes. `.venv` is not one: it may hold packages
/// installed by hand that no file lists.
const KINDS: [&str; 3] = ["target", "node_modules", ".next"];
/// Folders never entered, neither to look for caches nor to date a project.
const SKIP: [&str; 9] = [
    "target",
    "node_modules",
    ".next",
    ".git",
    ".venv",
    "venv",
    "__pycache__",
    ".gradle",
    ".turbo",
];
/// Folders of the home directory that hold programs, not projects. Hidden
/// ones are left out too.
const NOT_PROJECTS: [&str; 7] = [
    "Library",
    "Applications",
    "AppData",
    "snap",
    "go",
    "Android",
    "Trash",
];
const LOCKFILES: [&str; 6] = [
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
];

/// Why a project's caches stay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Nobody opened it for this many days: its caches go.
    Idle(u64),
    /// Used this many days ago.
    Active(u64),
    /// Idle, but something may still need the caches.
    Kept(&'static str),
}

/// A project and the caches in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub root: PathBuf,
    pub caches: Vec<PathBuf>,
    pub bytes: u64,
    pub verdict: Verdict,
}

/// What to look at, and what to leave alone.
#[derive(Debug, Clone)]
pub struct Opts {
    pub home: PathBuf,
    pub idle_days: u64,
    pub exclude: Vec<PathBuf>,
    /// The folder a session was just opened in: always in use.
    pub current: Option<PathBuf>,
    pub now: SystemTime,
}

impl Opts {
    pub fn new(cfg: &DiskClean, home: PathBuf, current: Option<PathBuf>) -> Opts {
        let exclude = cfg
            .exclude
            .iter()
            .map(|e| match e.strip_prefix("~/") {
                Some(rest) => home.join(rest),
                None => PathBuf::from(e),
            })
            .collect();
        Opts {
            home,
            // Zero would make every project idle.
            idle_days: cfg.idle_days.max(1),
            exclude,
            current,
            now: SystemTime::now(),
        }
    }
}

/// Whether `dir`, a folder called one of [`KINDS`], can be rebuilt from what
/// is next to it.
fn rebuildable(dir: &Path, home: &Path) -> bool {
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name().and_then(|n| n.to_str()))
    else {
        return false;
    };
    match name {
        "target" => is_tagged(dir) && parent.join("Cargo.toml").is_file(),
        // Without a lockfile an install may bring other versions.
        "node_modules" => {
            parent.join("package.json").is_file()
                && parent
                    .ancestors()
                    .take_while(|d| d.starts_with(home) && *d != home)
                    .any(|d| LOCKFILES.iter().any(|l| d.join(l).is_file()))
        }
        ".next" => {
            parent.join("package.json").is_file()
                && ["js", "mjs", "cjs", "ts", "mts"]
                    .iter()
                    .any(|x| parent.join(format!("next.config.{x}")).is_file())
        }
        _ => false,
    }
}

/// Every rebuildable cache under `opts.home`, by project. Symlinks are never
/// followed.
fn find(opts: &Opts, deadline: Instant) -> BTreeMap<PathBuf, Vec<PathBuf>> {
    let mut out: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    let mut stack = vec![(opts.home.clone(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if Instant::now() > deadline {
            break;
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let (path, name) = (e.path(), e.file_name());
            let name = name.to_string_lossy();
            if opts.exclude.iter().any(|x| path.starts_with(x)) {
                continue;
            }
            if depth == 0 && (name.starts_with('.') || NOT_PROJECTS.contains(&&*name)) {
                continue;
            }
            if depth > 0 && KINDS.contains(&&*name) && rebuildable(&path, &opts.home) {
                out.entry(crate::paths::project_root(&dir))
                    .or_default()
                    .push(path);
            } else if depth < MAX_DEPTH && !SKIP.contains(&&*name) {
                stack.push((path, depth + 1));
            }
        }
    }
    out
}

/// The newest of two times, `None` (unreadable) winning over both.
fn newest(a: Option<SystemTime>, b: std::io::Result<SystemTime>) -> Option<SystemTime> {
    Some(a?.max(b.ok()?))
}

/// When the project was last used: its files and folders, its git HEAD, the
/// Claude sessions opened in it, and its caches' own first level (an install
/// or a build). `None` when part of it could not be read.
fn last_used(root: &Path, caches: &[PathBuf], deadline: Instant) -> Option<SystemTime> {
    let modified = |p: &Path| fs::symlink_metadata(p).and_then(|m| m.modified());
    let mut last = modified(root).ok();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if Instant::now() > deadline {
            return None;
        }
        for e in fs::read_dir(&dir).ok()? {
            let e = e.ok()?;
            let is_dir = e.file_type().ok()?.is_dir();
            if is_dir && SKIP.contains(&&*e.file_name().to_string_lossy()) {
                continue;
            }
            last = newest(last, modified(&e.path()));
            if is_dir {
                stack.push(e.path());
            }
        }
    }
    let git = git_dir(root);
    for f in ["HEAD", "logs/HEAD"] {
        if let Ok(t) = modified(&git.join(f)) {
            last = newest(last, Ok(t));
        }
    }
    for c in caches {
        last = newest(last, modified(c));
        for e in fs::read_dir(c).ok()?.flatten() {
            last = newest(last, modified(&e.path()));
        }
    }
    // Sessions opened in the project or in a folder of it: Claude Code names
    // a session folder after the path, so a sibling called `<root>-x` counts
    // too, which only keeps more.
    let key = crate::prune_sources::transcripts_dir(&crate::prune_sources::project_key(root));
    if let (Some(all), Some(key)) = (key.parent(), key.file_name()) {
        let key = key.to_string_lossy();
        for d in fs::read_dir(all).into_iter().flatten().flatten() {
            if !d.file_name().to_string_lossy().starts_with(&*key) {
                continue;
            }
            for f in fs::read_dir(d.path()).into_iter().flatten().flatten() {
                last = newest(last, modified(&f.path()));
            }
        }
    }
    last
}

/// The git folder of `root`; a worktree's `.git` is a file that names it.
fn git_dir(root: &Path) -> PathBuf {
    let dot = root.join(".git");
    match fs::read_to_string(&dot) {
        Ok(s) => match s.trim().strip_prefix("gitdir:") {
            Some(p) => root.join(p.trim()),
            None => dot,
        },
        Err(_) => dot,
    }
}

/// Whether git keeps a file inside one of `caches`; true when it cannot say.
fn tracked(root: &Path, caches: &[PathBuf]) -> bool {
    if !root.join(".git").exists() {
        return false;
    }
    let mut c = Command::new("git");
    c.arg("--literal-pathspecs")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--"])
        // Relative: git may know the folder by another name (a link, a short
        // Windows name) and call an absolute path one outside the repository.
        .args(caches.iter().map(|c| c.strip_prefix(root).unwrap_or(c)));
    crate::proc::output(c, None, GIT_LIMIT).is_none_or(|o| !o.ok || !o.stdout.is_empty())
}

/// What on this machine may be using a project without changing it.
#[derive(Debug, Default)]
struct Users {
    /// Working folders and programs of the running processes.
    running: Vec<PathBuf>,
    /// Where the links in the `PATH` folders lead.
    links: Vec<PathBuf>,
    /// The text of service, launcher, shell and Claude Code settings.
    settings: Vec<String>,
}

impl Users {
    fn read(home: &Path) -> Users {
        let mut u = Users::default();
        for p in fs::read_dir("/proc").into_iter().flatten().flatten() {
            if p.file_name().to_string_lossy().parse::<u32>().is_err() {
                continue;
            }
            for l in ["cwd", "exe"] {
                u.running.extend(fs::read_link(p.path().join(l)).ok());
            }
        }
        let mut bins: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        bins.extend([".local/bin", "bin", ".cargo/bin"].map(|d| home.join(d)));
        for e in bins
            .iter()
            .flat_map(fs::read_dir)
            .flat_map(|rd| rd.flatten())
        {
            if e.file_type().is_ok_and(|t| t.is_symlink()) {
                u.links.extend(fs::canonicalize(e.path()).ok());
            } else if e
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() < 64 * 1024)
            {
                // A wrapper script (`exec ~/project/target/release/x`).
                u.settings.extend(fs::read_to_string(e.path()).ok());
            }
        }
        for d in [
            ".config/systemd/user",
            ".config/autostart",
            ".local/share/applications",
            "Library/LaunchAgents",
        ] {
            for e in fs::read_dir(home.join(d)).into_iter().flatten().flatten() {
                u.settings.extend(fs::read_to_string(e.path()).ok());
            }
        }
        for f in [
            ".bashrc",
            ".bash_profile",
            ".profile",
            ".zshrc",
            ".zprofile",
            ".config/fish/config.fish",
        ] {
            u.settings.extend(fs::read_to_string(home.join(f)).ok());
        }
        let claude = crate::prune_sources::claude_dir().join("settings.json");
        u.settings.extend(fs::read_to_string(claude).ok());
        // `.claude.json` lists every folder Claude was opened in; only its
        // servers start programs.
        let servers = fs::read_to_string(crate::prune_sources::claude_json())
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        if let Some(v) = servers {
            u.settings.push(v["mcpServers"].to_string());
            for p in v["projects"].as_object().into_iter().flatten() {
                u.settings.push(p.1["mcpServers"].to_string());
            }
        }
        u
    }

    fn need(&self, home: &Path, root: &Path, caches: &[PathBuf]) -> Option<&'static str> {
        let real = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        if self.running.iter().any(|p| p.starts_with(&real)) {
            return Some("a program is running in it");
        }
        let in_cache = |l: &PathBuf| {
            caches
                .iter()
                .any(|c| fs::canonicalize(c).is_ok_and(|c| l.starts_with(c)))
        };
        if self.links.iter().any(in_cache) {
            return Some("a command on PATH links into it");
        }
        let mut names = vec![root.display().to_string()];
        // On Windows a path is also written with `/`, and in JSON with `\\`.
        names.push(names[0].replace('\\', "/"));
        names.push(names[0].replace('\\', r"\\"));
        if let Ok(rel) = root.strip_prefix(home) {
            let rel = rel.display().to_string().replace('\\', "/");
            for h in ["~", "$HOME", "${HOME}", "%h"] {
                names.push(format!("{h}/{rel}"));
            }
        }
        self.settings
            .iter()
            .any(|s| names.iter().any(|n| names_path(s, n)))
            .then_some("a service, launcher, script or setting names it")
    }
}

/// Whether `text` holds `path` itself or something under it, not a longer
/// name that starts the same (`/p/app` in `/p/app-two`).
fn names_path(text: &str, path: &str) -> bool {
    text.match_indices(path).any(|(i, _)| {
        !text[i + path.len()..]
            .starts_with(|c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
    })
}

fn judge(
    root: &Path,
    caches: &[PathBuf],
    users: &Users,
    opts: &Opts,
    deadline: Instant,
) -> Verdict {
    if opts.current.as_ref().is_some_and(|c| c.starts_with(root)) {
        return Verdict::Active(0);
    }
    let Some(last) = last_used(root, caches, deadline) else {
        return Verdict::Kept("not all of it could be read");
    };
    // A time in the future counts as now.
    let days = opts
        .now
        .duration_since(last)
        .map_or(0, |d| d.as_secs() / DAY);
    if days < opts.idle_days {
        return Verdict::Active(days);
    }
    if let Some(why) = users.need(&opts.home, root, caches) {
        return Verdict::Kept(why);
    }
    if tracked(root, caches) {
        return Verdict::Kept("git tracks files in its caches, or did not answer");
    }
    Verdict::Idle(days)
}

/// Every project with caches, largest first. Deletes nothing.
pub fn survey(opts: &Opts) -> Vec<Project> {
    let deadline = Instant::now() + BUDGET;
    let found: Vec<_> = find(opts, deadline).into_iter().collect();
    let users = Users::read(&opts.home);
    let (next, out) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|s| {
        for _ in 0..WORKERS {
            s.spawn(|| {
                while let Some((root, caches)) = found.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let p = Project {
                        bytes: caches.iter().map(|c| size(c)).sum(),
                        verdict: judge(root, caches, &users, opts, deadline),
                        root: root.clone(),
                        caches: caches.clone(),
                    };
                    if let Ok(mut v) = out.lock() {
                        v.push(p);
                    }
                }
            });
        }
    });
    let mut v = out.into_inner().unwrap_or_default();
    v.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.root.cmp(&b.root)));
    v
}

/// What a clean did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Cleaned {
    pub projects: Vec<(PathBuf, u64)>,
    pub failed: Vec<String>,
}

impl Cleaned {
    fn bytes(&self) -> u64 {
        self.projects.iter().map(|p| p.1).sum()
    }
}

/// Delete the caches of the idle projects in `projects`. Each is judged again
/// first: someone may have opened it since the survey.
pub fn clean(projects: &[Project], opts: &Opts) -> Cleaned {
    let mut done = Cleaned::default();
    for p in projects {
        if !matches!(p.verdict, Verdict::Idle(_)) {
            continue;
        }
        let users = Users::read(&opts.home);
        let deadline = Instant::now() + BUDGET;
        let again = judge(&p.root, &p.caches, &users, opts, deadline);
        if !matches!(again, Verdict::Idle(_)) {
            continue;
        }
        let mut whole = true;
        for c in &p.caches {
            // `remove_dir_all` does not follow links, but the folder itself
            // may have become one.
            let real = fs::symlink_metadata(c).is_ok_and(|m| m.is_dir());
            if !real || !rebuildable(c, &opts.home) {
                whole = false;
                continue;
            }
            if let Err(e) = fs::remove_dir_all(c) {
                whole = false;
                done.failed.push(format!("{}: {e}", c.display()));
            }
        }
        let left: u64 = if whole {
            0
        } else {
            p.caches.iter().map(|c| size(c)).sum()
        };
        if left < p.bytes {
            done.projects.push((p.root.clone(), p.bytes - left));
        }
    }
    done
}

/// The caches of `p`, relative to it; the first few when there are many.
fn places(p: &Project) -> String {
    const SHOWN: usize = 3;
    let mut v: Vec<_> = p
        .caches
        .iter()
        .map(|c| c.strip_prefix(&p.root).unwrap_or(c).display().to_string())
        .collect();
    v.sort();
    let more = v.len().saturating_sub(SHOWN);
    v.truncate(SHOWN);
    if more > 0 {
        v.push(format!("+{more} more"));
    }
    v.join(", ")
}

/// Active or kept projects at or over `gib` GiB; none when `gib` is 0.
fn heavy(projects: &[Project], gib: u64) -> impl Iterator<Item = &Project> {
    projects.iter().filter(move |p| {
        gib > 0 && p.bytes >= gib.saturating_mul(1 << 30) && !matches!(p.verdict, Verdict::Idle(_))
    })
}

/// `hk disk clean` without `--apply`.
fn preview(projects: &[Project], idle_days: u64, warn_gib: u64) -> String {
    let mut out = String::new();
    let idle: Vec<_> = projects
        .iter()
        .filter_map(|p| match p.verdict {
            Verdict::Idle(d) => Some((p, d)),
            _ => None,
        })
        .collect();
    if idle.is_empty() {
        out.push_str(&format!(
            "no caches of projects idle for {idle_days} days or more\n"
        ));
    } else {
        let total = human(idle.iter().map(|(p, _)| p.bytes).sum());
        out.push_str(&format!(
            "would delete the caches of {} project(s) idle for {idle_days} days or more, up to {total} (nothing was deleted; `hk disk clean --apply` does it):\n",
            idle.len()
        ));
        for (p, d) in idle {
            out.push_str(&format!(
                "  {:>10}  {d} days  {}  ({})\n",
                human(p.bytes),
                p.root.display(),
                places(p)
            ));
        }
    }
    let kept: Vec<_> = projects
        .iter()
        .filter_map(|p| match p.verdict {
            Verdict::Kept(why) => Some((p, why)),
            _ => None,
        })
        .collect();
    if !kept.is_empty() {
        out.push_str("idle or unreadable, but kept:\n");
        for (p, why) in kept {
            out.push_str(&format!(
                "  {:>10}  {}: {why}\n",
                human(p.bytes),
                p.root.display()
            ));
        }
    }
    let heavy: Vec<_> = heavy(projects, warn_gib).collect();
    if !heavy.is_empty() {
        out.push_str(&format!(
            "in use, with {warn_gib} GiB of caches or more (never deleted here):\n"
        ));
        for p in heavy {
            out.push_str(&format!("  {}\n", heavy_line(p)));
        }
    }
    out
}

fn heavy_line(p: &Project) -> String {
    let mut s = format!("{} in {} ({})", human(p.bytes), p.root.display(), places(p));
    let cargo = p
        .caches
        .iter()
        .filter(|c| c.ends_with("target"))
        .max_by_key(|c| size(c))
        .and_then(|c| c.parent());
    if let Some(dir) = cargo {
        s.push_str(&format!(
            ": `cargo clean --manifest-path \"{}\"` empties its target",
            dir.join("Cargo.toml").display()
        ));
    }
    s
}

fn summary(c: &Cleaned) -> String {
    let mut out = format!(
        "deleted the caches of {} idle project(s), up to {} freed\n",
        c.projects.len(),
        human(c.bytes())
    );
    for (root, bytes) in &c.projects {
        out.push_str(&format!("  {:>10}  {}\n", human(*bytes), root.display()));
    }
    for f in &c.failed {
        out.push_str(&format!("could not delete {f}\n"));
    }
    out
}

/// `hk disk clean [--apply] [--days N]`, and `--auto CWD` for the daily run.
pub fn cli(args: &[String], cfg: &DiskClean, cwd: &Path) -> (i32, String) {
    const USAGE: &str = "usage: hk disk clean [--apply] [--days N]\n";
    let (mut cfg, mut apply, mut auto) = (cfg.clone(), false, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--apply" => apply = true,
            "--days" => match it.next().and_then(|n| n.parse::<u64>().ok()) {
                Some(n) if n > 0 => cfg.idle_days = n,
                _ => {
                    return (
                        2,
                        "hk disk clean: --days takes a whole number from 1\n".into(),
                    )
                }
            },
            "--auto" => auto = it.next().map(PathBuf::from),
            _ => return (2, USAGE.into()),
        }
    }
    let Some(home) = crate::disk::home() else {
        return (1, "HOME is not set\n".into());
    };
    let current = auto.clone().unwrap_or_else(|| cwd.to_path_buf());
    let opts = Opts::new(&cfg, home, Some(current));
    let projects = survey(&opts);
    if auto.is_some() {
        if cfg.enabled {
            finish_auto(&projects, &clean(&projects, &opts), cfg.warn_gib);
        }
        return (0, String::new());
    }
    if !apply {
        return (0, preview(&projects, opts.idle_days, cfg.warn_gib));
    }
    let done = clean(&projects, &opts);
    (i32::from(!done.failed.is_empty()), summary(&done))
}

fn state_file() -> PathBuf {
    crate::paths::data_dir().join("disk-clean.json")
}

fn note_file() -> PathBuf {
    crate::paths::data_dir().join("disk-clean.note")
}

fn read_state() -> Value {
    fs::read_to_string(state_file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}))
}

fn write_state(v: &Value) -> std::io::Result<()> {
    crate::paths::create_private_dir(&crate::paths::data_dir())?;
    crate::paths::write_private(&state_file(), &v.to_string())
}

/// Leave what the daily run did for the next SessionStart.
fn finish_auto(projects: &[Project], done: &Cleaned, warn_gib: u64) {
    let now = crate::paths::now();
    let mut state = read_state();
    let mut note = String::new();
    if !done.projects.is_empty() || !done.failed.is_empty() {
        note.push_str("[hk] disk clean: ");
        note.push_str(&summary(done));
        note.push_str("The next build or install in them brings the caches back. Tell the user in one line.\n");
    }
    let mut warned = serde_json::Map::new();
    for p in heavy(projects, warn_gib) {
        let root = p.root.display().to_string();
        let before = state["warned"][&root].as_u64();
        if let Some(t) = before.filter(|t| now.saturating_sub(*t) < WARN_AGAIN_S) {
            warned.insert(root, json!(t));
            continue;
        }
        note.push_str(&format!(
            "[hk] disk clean: {}. The project is in use, so nothing was deleted. Tell the user in one line; delete nothing without asking.\n",
            heavy_line(p)
        ));
        warned.insert(root, json!(now));
    }
    state["warned"] = Value::Object(warned);
    if let Err(e) = write_state(&state) {
        crate::doctor::record_error("disk clean", &e.to_string());
    }
    if !note.is_empty() {
        // A note nobody read yet stays: what was deleted must be said.
        let old = fs::read_to_string(note_file()).unwrap_or_default();
        if let Err(e) = crate::paths::write_private(&note_file(), &(old + &note)) {
            crate::doctor::record_error("disk clean", &e.to_string());
        }
    }
}

/// SessionStart: what the last run did, once; and a new run in the background
/// when a day has passed.
pub fn session_note(cfg: &DiskClean, cwd: &Path, now: u64) -> Option<String> {
    if !cfg.enabled {
        return None;
    }
    let note = fs::read_to_string(note_file()).ok();
    if note.is_some() {
        if let Err(e) = fs::remove_file(note_file()) {
            crate::doctor::record_error("disk clean", &e.to_string());
        }
    }
    let mut state = read_state();
    let last = state["last_run"].as_u64().unwrap_or(0);
    // A clock set back must not stop the runs for good.
    if last > now || now - last >= EVERY_S {
        state["last_run"] = json!(now);
        // Without the mark every session would start a run.
        match write_state(&state) {
            Ok(()) => start_detached(cwd),
            Err(e) => crate::doctor::record_error("disk clean", &e.to_string()),
        }
    }
    note
}

fn start_detached(cwd: &Path) {
    use std::process::Stdio;
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut c = Command::new(exe);
    // Null stdio: Claude Code waits for the hook's pipes to close.
    c.args(["disk", "clean", "--auto"])
        .arg(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::proc::own_group(&mut c);
    if let Err(e) = c.spawn() {
        crate::doctor::record_error("disk clean", &e.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55\n";

    struct Home(PathBuf);

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Home {
        fn new(name: &str) -> Home {
            let d = std::env::temp_dir().join(format!("hk-dclean-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Home(d)
        }

        fn file(&self, rel: &str, body: &[u8]) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, body).unwrap();
            p
        }

        fn rust(&self, rel: &str) {
            self.file(&format!("{rel}/Cargo.toml"), b"[package]");
            self.file(&format!("{rel}/target/CACHEDIR.TAG"), TAG);
            self.file(&format!("{rel}/target/debug/app"), b"12345");
        }

        /// Everything was just written, so time moves instead of the files.
        fn opts(&self, days_later: u64) -> Opts {
            Opts {
                home: self.0.clone(),
                idle_days: 30,
                exclude: Vec::new(),
                current: None,
                now: SystemTime::now() + Duration::from_secs(days_later * DAY + 60),
            }
        }

        fn verdict(&self, days_later: u64) -> Verdict {
            let v = survey(&self.opts(days_later));
            assert_eq!(v.len(), 1, "{v:?}");
            v[0].verdict.clone()
        }
    }

    #[test]
    fn deletes_the_caches_of_an_idle_project_and_nothing_else() {
        let h = Home::new("idle");
        h.rust("p/app");
        let src = h.file("p/app/src/main.rs", b"fn main() {}");
        let opts = h.opts(30);
        let found = survey(&opts);
        assert_eq!(found[0].verdict, Verdict::Idle(30));
        assert!(
            h.0.join("p/app/target").exists(),
            "a survey deletes nothing"
        );
        let done = clean(&found, &opts);
        assert_eq!(done.projects, [(h.0.join("p/app"), found[0].bytes)]);
        assert!(!h.0.join("p/app/target").exists());
        assert!(src.exists() && h.0.join("p/app/Cargo.toml").exists());
    }

    #[test]
    fn one_day_short_of_the_limit_is_active() {
        let h = Home::new("edge");
        h.rust("p/app");
        assert_eq!(h.verdict(29), Verdict::Active(29));
        let opts = h.opts(29);
        assert_eq!(clean(&survey(&opts), &opts), Cleaned::default());
        assert!(h.0.join("p/app/target").exists());
    }

    #[test]
    fn a_project_opened_after_the_survey_is_kept() {
        let h = Home::new("race");
        h.rust("p/app");
        let found = survey(&h.opts(40));
        assert!(matches!(found[0].verdict, Verdict::Idle(_)));
        assert_eq!(clean(&found, &h.opts(2)), Cleaned::default());
        let mut here = h.opts(40);
        here.current = Some(h.0.join("p/app/src"));
        assert_eq!(clean(&found, &here), Cleaned::default());
        assert!(h.0.join("p/app/target").exists());
    }

    #[test]
    fn folders_that_only_look_like_caches_are_not_found() {
        let h = Home::new("looks");
        // Not Cargo's: no tag, or no manifest.
        h.file("a/Cargo.toml", b"");
        h.file("a/target/notes.txt", b"mine");
        h.file("b/target/CACHEDIR.TAG", TAG);
        // Nothing says which versions to install again.
        h.file("c/package.json", b"{}");
        h.file("c/node_modules/x/index.js", b"");
        h.file("d/package.json", b"{}");
        h.file("d/.next/data", b"");
        // Python environments may hold packages no file lists.
        h.file("e/requirements.txt", b"");
        h.file("e/.venv/CACHEDIR.TAG", TAG);
        // Programs, not projects.
        h.rust(".tool");
        h.rust("snap/x");
        assert_eq!(survey(&h.opts(99)), []);
    }

    #[test]
    fn finds_node_caches_with_the_lockfile_of_the_workspace() {
        let h = Home::new("node");
        h.file("w/pnpm-lock.yaml", b"");
        h.file("w/package.json", b"{}");
        h.file("w/node_modules/x/index.js", b"");
        h.file("w/apps/web/package.json", b"{}");
        h.file("w/apps/web/node_modules/x/index.js", b"");
        h.file("w/apps/web/next.config.mjs", b"");
        h.file("w/apps/web/.next/BUILD_ID", b"");
        let caches: usize = survey(&h.opts(99)).iter().map(|p| p.caches.len()).sum();
        assert_eq!(caches, 3);
    }

    #[test]
    fn excluded_folders_are_not_looked_at() {
        let h = Home::new("exclude");
        h.rust("p/app");
        let cfg = DiskClean {
            exclude: vec!["~/p".into()],
            idle_days: 0,
            ..DiskClean::default()
        };
        let opts = Opts::new(&cfg, h.0.clone(), None);
        assert_eq!(survey(&opts), []);
        assert_eq!(opts.idle_days, 1);
    }

    #[test]
    fn a_setting_that_names_the_project_keeps_it() {
        let h = Home::new("service");
        h.rust("p/app");
        let unit = ".config/systemd/user/x.service";
        h.file(unit, b"ExecStart=%h/p/app-two/run\n");
        assert_eq!(h.verdict(40), Verdict::Idle(40));
        h.file(unit, b"ExecStart=%h/p/app/target/debug/app\n");
        assert!(matches!(h.verdict(40), Verdict::Kept(_)));
    }

    #[cfg(unix)]
    #[test]
    fn a_command_linked_into_the_cache_keeps_it() {
        let h = Home::new("link");
        h.rust("p/app");
        fs::create_dir_all(h.0.join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(
            h.0.join("p/app/target/debug/app"),
            h.0.join(".local/bin/app"),
        )
        .unwrap();
        assert!(matches!(h.verdict(40), Verdict::Kept(_)));
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed() {
        let h = Home::new("symlink");
        h.rust("p/app");
        let kept = h.file("data/keep.txt", b"keep");
        std::os::unix::fs::symlink(h.0.join("data"), h.0.join("p/app/target/out")).unwrap();
        h.file("q/Cargo.toml", b"");
        std::os::unix::fs::symlink(h.0.join("data"), h.0.join("q/target")).unwrap();
        let opts = h.opts(40);
        assert_eq!(clean(&survey(&opts), &opts).projects.len(), 1);
        assert!(kept.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_running_in_the_project_keeps_it() {
        let h = Home::new("proc");
        h.rust("p/app");
        let mut child = Command::new("sleep")
            .arg("30")
            .current_dir(h.0.join("p/app"))
            .spawn()
            .unwrap();
        let v = h.verdict(40);
        crate::proc::kill_group(&mut child);
        assert!(matches!(v, Verdict::Kept(_)), "{v:?}");
    }

    #[test]
    fn a_cache_git_tracks_is_kept() {
        let h = Home::new("git");
        h.rust("p/app");
        let git = |args: &[&str]| {
            let mut c = Command::new("git");
            c.arg("-C").arg(h.0.join("p/app")).args(args);
            assert!(c.output().unwrap().status.success());
        };
        git(&["init", "-q"]);
        assert_eq!(h.verdict(40), Verdict::Idle(40));
        git(&["add", "-f", "target/debug/app"]);
        assert!(matches!(h.verdict(40), Verdict::Kept(_)));
        // A repository git cannot read says nothing about what it tracks.
        fs::write(h.0.join("p/app/.git/config"), "[broken").unwrap();
        assert!(matches!(h.verdict(40), Verdict::Kept(_)));
    }

    #[test]
    fn names_only_active_projects_over_the_limit() {
        let p = |verdict, gib: u64| Project {
            root: "/h/p".into(),
            caches: vec!["/h/p/target".into()],
            bytes: gib << 30,
            verdict,
        };
        let all = [
            p(Verdict::Active(1), 10),
            p(Verdict::Active(1), 9),
            p(Verdict::Idle(40), 20),
        ];
        assert_eq!(heavy(&all, 10).collect::<Vec<_>>(), [&all[0]]);
        assert_eq!(heavy(&all, 0).count(), 0);
        let manifest = Path::new("/h/p").join("Cargo.toml");
        let command = format!("cargo clean --manifest-path \"{}\"", manifest.display());
        assert!(heavy_line(&all[0]).contains(&command));
        let mut many = all[0].clone();
        many.caches = ["d", "c", "b", "a"]
            .map(|x| format!("/h/p/{x}/target").into())
            .to_vec();
        assert_eq!(places(&many), "a/target, b/target, c/target, +1 more");
    }
}
