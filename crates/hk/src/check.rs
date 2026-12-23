//! PostToolUse type check of one touched file (`[check]`).
//!
//! Formatting only fixes layout; a type error still reaches Claude at the next
//! build. This runs the project's checker on the touched file right after the
//! edit and reports only the errors, capped. A checker that is not installed,
//! fails to start or runs past `check.timeout_secs` is skipped silently: the
//! edit hook must never block or slow Claude by more than that.
//!
//! - Deno projects (`deno.json`/`deno.jsonc` nearer than any `package.json`):
//!   `deno check`, plus `deno lint` when `format.fix` is off (with fix on,
//!   `deno lint --fix` already runs in the format step and reports).
//! - Python: `pyright`.
//! - Rust: `cargo clippy` on the touched file's crate, reporting only the
//!   diagnostics in that file.
//!
//! - TypeScript outside Deno: `tsc --noEmit` on the project of the nearest
//!   `tsconfig.json`, reporting only the errors in the touched file. `tsc` on
//!   one file would ignore `tsconfig.json`, so the whole project is checked,
//!   incrementally: the build info is kept in hk's data folder, which makes
//!   every run after the first a matter of the files that changed. A first
//!   run slower than the limit is skipped like any other.

use crate::config::Config;
use crate::text::{clean, push_capped};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// File extensions `deno check` and `deno lint` understand.
pub const DENO_EXTS: &[&str] = &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"];

/// Type check one touched file. Returns the note for Claude, if any.
pub fn process(path: &Path, cfg: &Config) -> Option<String> {
    process_within(path, cfg, Duration::from_secs(cfg.check.timeout_secs))
}

/// [`process`] with a tighter limit: everything it runs ends within `limit`.
pub fn process_within(path: &Path, cfg: &Config, limit: Duration) -> Option<String> {
    if !cfg.check.enabled || !path.is_file() || crate::format::skipped(path, &cfg.format) {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let dir = path.parent().unwrap_or(Path::new("."));
    let limit = limit.min(Duration::from_secs(cfg.check.timeout_secs));
    let deadline = Instant::now() + limit;
    let mut elsewhere = Vec::new();
    let deno_project = DENO_EXTS
        .contains(&ext.as_str())
        .then(|| deno_root(dir))
        .flatten();
    let (tool, errors) = if let Some(root) = deno_project {
        let deno = crate::format::which("deno", dir)?;
        let mut errors = deno_check_errors(&run(&deno, &["check", "--quiet"], path, &root, limit)?);
        if !cfg.format.fix {
            errors.extend(deno_lint_issues(&run(
                &deno,
                &["lint", "--compact"],
                path,
                &root,
                // Two programs, one limit: together they must fit the hook's.
                deadline.saturating_duration_since(Instant::now()),
            )?));
        }
        ("deno", errors)
    } else if ext == "py" || ext == "pyi" {
        let pyright = crate::format::which("pyright", dir)?;
        let root = crate::paths::project_root(dir);
        (
            "pyright",
            pyright_errors(&run(&pyright, &[], path, &root, limit)?),
        )
    } else if ext == "rs" {
        ("clippy", clippy(path, dir, limit, &mut elsewhere)?)
    } else if TS_EXTS.contains(&ext.as_str()) {
        ("tsc", tsc(path, dir, limit, &mut elsewhere)?)
    } else {
        return None;
    };
    let mut out = Vec::new();
    if !errors.is_empty() {
        out.push(format!(
            "hk: {tool} found {} problem(s) in {}:",
            errors.len(),
            path.display()
        ));
        push_capped(&mut out, errors, cfg.limits.max_errors);
    }
    if !elsewhere.is_empty() {
        out.push(format!(
            "hk: {tool}: {} new error(s) in other files since the last check:",
            elsewhere.len()
        ));
        push_capped(&mut out, elsewhere, cfg.limits.max_errors);
    }
    (!out.is_empty()).then(|| out.join("\n"))
}

/// The errors of `now` that the last check of the same project did not have,
/// and remember `now` for the next one. An edit that breaks its callers shows
/// up there and nowhere in the edited file. The first check only remembers:
/// what was broken before is not this edit's doing.
fn new_since_last(store: &Path, now: Vec<String>) -> Vec<String> {
    // Without positions: an edit above an old error moves it.
    let key = |e: &str| {
        e.chars()
            .filter(|c| !c.is_ascii_digit())
            .collect::<String>()
    };
    let before = std::fs::read_to_string(store).ok();
    let keys: Vec<String> = now.iter().map(|e| key(e)).collect();
    let _ = crate::paths::write_private(store, &keys.join("\n"));
    let Some(before) = before else {
        return Vec::new();
    };
    let known: std::collections::HashSet<&str> = before.lines().collect();
    now.into_iter()
        .zip(keys)
        .filter(|(_, k)| !known.contains(k.as_str()))
        .map(|(e, _)| e)
        .collect()
}

/// `<data>/<folder>/<hash of project>.<ext>`.
fn cache_file(folder: &str, project: &Path, ext: &str) -> Option<PathBuf> {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(project, &mut h);
    let cache = crate::paths::data_dir().join(folder);
    crate::paths::create_private_dir(&cache).ok()?;
    Some(cache.join(format!("{:016x}.{ext}", std::hash::Hasher::finish(&h))))
}

/// Extensions `tsc` checks without `allowJs`.
const TS_EXTS: &[&str] = &["ts", "tsx", "mts", "cts"];

/// `tsc --noEmit` on the project of the nearest `tsconfig.json`, keeping
/// only the errors about `path`. Incremental, with the build info outside
/// the project so nothing is written into the repository.
fn tsc(
    path: &Path,
    dir: &Path,
    limit: Duration,
    elsewhere: &mut Vec<String>,
) -> Option<Vec<String>> {
    let project = dir
        .ancestors()
        .find(|d| d.join("tsconfig.json").is_file())?;
    let tsc = crate::format::which("tsc", dir)?;
    let info = cache_file("tsc", project, "tsbuildinfo")?;
    let args: Vec<&std::ffi::OsStr> = [
        "--noEmit".as_ref(),
        "--pretty".as_ref(),
        "false".as_ref(),
        "--incremental".as_ref(),
        "--tsBuildInfoFile".as_ref(),
        info.as_os_str(),
    ]
    .to_vec();
    let out = run_args(&tsc, &args, project, limit)?;
    let mine = tsc_errors(&out, project, path);
    // `src/a.ts(2,7): error ...`: the other files' lines as tsc prints them.
    let others = out
        .lines()
        .filter(|l| l.contains("): error TS"))
        .filter(|l| tsc_errors(l, project, path).is_empty())
        .map(String::from)
        .collect();
    if let Some(store) = cache_file("tsc", project, "errors") {
        elsewhere.extend(new_since_last(&store, others));
    }
    Some(mine)
}

/// `tsc --pretty false`: `src/a.ts(2,7): error TS2322: message`, with paths
/// relative to the directory tsc ran in. Errors about `file` become
/// `path:2:7: TS2322 message`.
pub fn tsc_errors(out: &str, project: &Path, file: &Path) -> Vec<String> {
    out.lines()
        .filter_map(|l| {
            let (loc, rest) = l.split_once("): error ")?;
            let (rel, pos) = loc.rsplit_once('(')?;
            let (line, col) = pos.split_once(',')?;
            let (code, msg) = rest.split_once(": ")?;
            let abs = project.join(rel);
            let same = abs == file
                || std::fs::canonicalize(&abs)
                    .ok()
                    .zip(std::fs::canonicalize(file).ok())
                    .is_some_and(|(a, b)| a == b);
            same.then(|| format!("{}:{line}:{col}: {code} {msg}", file.display()))
        })
        .collect()
}

/// `cargo clippy` on the crate that holds `path`, keeping only the
/// diagnostics about `path` itself. Cargo builds the whole crate, so a crate
/// that takes longer than the limit is skipped.
fn clippy(
    path: &Path,
    dir: &Path,
    limit: Duration,
    elsewhere: &mut Vec<String>,
) -> Option<Vec<String>> {
    let crate_dir = dir.ancestors().find(|d| d.join("Cargo.toml").is_file())?;
    let cargo = crate::format::which("cargo", dir)?;
    let args: Vec<&std::ffi::OsStr> = ["clippy", "--quiet", "--message-format=short"]
        .iter()
        .map(|a| a.as_ref())
        .collect();
    let out = run_args(&cargo, &args, crate_dir, limit)?;
    let others = out
        .lines()
        .filter(|l| l.contains(": error: ") || l.contains(": error["))
        .filter(|l| clippy_issues(l, path).is_empty())
        .map(String::from)
        .collect();
    if let Some(store) = cache_file("clippy", crate_dir, "errors") {
        elsewhere.extend(new_since_last(&store, others));
    }
    Some(clippy_issues(&out, path))
}

/// Lines of `cargo clippy --message-format=short` that point into `file`.
/// Paths are relative to the workspace root, so a suffix match is used.
pub fn clippy_issues(out: &str, file: &Path) -> Vec<String> {
    out.lines()
        .filter(|l| l.contains(": warning: ") || l.contains(": error: ") || l.contains(": error["))
        .filter(|l| {
            let rel = l.split(':').next().unwrap_or("");
            !rel.is_empty() && file.ends_with(rel)
        })
        .map(String::from)
        .collect()
}

/// The Deno project root: the nearest ancestor with `deno.json` or
/// `deno.jsonc`, unless a `package.json` is found first (a Node project).
pub fn deno_root(dir: &Path) -> Option<PathBuf> {
    for d in dir.ancestors() {
        if d.join("deno.json").is_file() || d.join("deno.jsonc").is_file() {
            return Some(d.to_path_buf());
        }
        if d.join("package.json").is_file() {
            return None;
        }
    }
    None
}

/// Run `prog args.. file` in `dir`, killed after `limit`. `None` when it could
/// not start or timed out; otherwise its cleaned stdout and stderr.
fn run(prog: &Path, args: &[&str], file: &Path, dir: &Path, limit: Duration) -> Option<String> {
    let mut all: Vec<&std::ffi::OsStr> = args.iter().map(|a| a.as_ref()).collect();
    all.push(file.as_os_str());
    run_args(prog, &all, dir, limit)
}

fn run_args(prog: &Path, args: &[&std::ffi::OsStr], dir: &Path, limit: Duration) -> Option<String> {
    let mut c = Command::new(prog);
    c.args(args).current_dir(dir).env("NO_COLOR", "1");
    Some(clean(&crate::proc::output(c, None, limit)?.text()))
}

/// `deno check` prints `TS2322 [ERROR]: message`, the source line, a caret
/// and `    at file:///path:line:col`. Each error becomes
/// `path:line:col: TS2322 message`.
pub fn deno_check_errors(out: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let mut pending: Option<String> = None;
    for line in out.lines() {
        let t = line.trim();
        if let Some((code, msg)) = t.split_once(" [ERROR]: ") {
            if let Some(p) = pending.take() {
                errors.push(p);
            }
            pending = Some(format!("{code} {msg}"));
        } else if let (Some(at), Some(p)) = (t.strip_prefix("at "), pending.as_ref()) {
            errors.push(format!("{}: {p}", strip_file_url(at)));
            pending = None;
        }
    }
    errors.extend(pending);
    errors
}

/// `deno lint --compact`: `file:///path: line 2, col 5 - message (rule)`.
pub fn deno_lint_issues(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter(|l| l.starts_with("file://") && l.contains(" - "))
        .map(strip_file_url)
        .collect()
}

/// pyright: `  /path/a.py:3:5 - error: message (rule)`. Warnings are dropped.
pub fn pyright_errors(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter(|l| l.contains(" - error: "))
        .map(|l| l.replacen(" - error: ", ": ", 1))
        .collect()
}

fn strip_file_url(s: &str) -> String {
    s.strip_prefix("file://").unwrap_or(s).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_deno_check() {
        let out = "TS2322 [ERROR]: Type 'string' is not assignable to type 'number'.\n\
                   const x: number = \"a\";\n      ^\n    at file:///p/a.ts:1:7\n\n\
                   error: Type checking failed.\n";
        assert_eq!(
            deno_check_errors(out),
            vec!["/p/a.ts:1:7: TS2322 Type 'string' is not assignable to type 'number'."]
        );
    }

    #[test]
    fn parses_deno_lint_compact() {
        let out = "file:///p/a.ts: line 2, col 5 - `y` is never reassigned (prefer-const)\n\
                   Found 1 problem\nChecked 1 file\n";
        assert_eq!(
            deno_lint_issues(out),
            vec!["/p/a.ts: line 2, col 5 - `y` is never reassigned (prefer-const)"]
        );
    }

    #[test]
    fn parses_pyright_errors_only() {
        let out =
            "/p/a.py\n  /p/a.py:3:5 - error: \"x\" is not defined (reportUndefinedVariable)\n  \
                   /p/a.py:4:1 - warning: unused (reportUnusedExpression)\n1 error, 1 warning\n";
        assert_eq!(
            pyright_errors(out),
            vec!["/p/a.py:3:5: \"x\" is not defined (reportUndefinedVariable)"]
        );
    }

    #[test]
    fn deno_root_stops_at_package_json() {
        let tmp = std::env::temp_dir().join(format!("hk-deno-root-{}", std::process::id()));
        let sub = tmp.join("web").join("src");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(tmp.join("deno.json"), "{}").unwrap();
        assert_eq!(deno_root(&sub), Some(tmp.clone()));
        std::fs::write(tmp.join("web").join("package.json"), "{}").unwrap();
        assert_eq!(deno_root(&sub), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn tsc_errors_keep_only_the_touched_file() {
        let out =
            "src/b.ts(2,7): error TS2322: Type 'number' is not assignable to type 'string'.\n\
                   src/c.ts(1,1): error TS2304: Cannot find name 'x'.\n";
        assert_eq!(
            tsc_errors(out, Path::new("/p"), Path::new("/p/src/b.ts")),
            vec!["/p/src/b.ts:2:7: TS2322 Type 'number' is not assignable to type 'string'."]
        );
    }

    #[test]
    fn errors_elsewhere_are_told_only_when_new() {
        let f = std::env::temp_dir().join(format!("hk-new-errors-{}", std::process::id()));
        let _ = std::fs::remove_file(&f);
        let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let old = "b.ts(2,7): error TS2322: old";
        // The first check has nothing to compare with.
        assert!(new_since_last(&f, v(&[old])).is_empty());
        // The old error moved; a new one appeared.
        let new = "c.ts(1,1): error TS2554: new";
        let got = new_since_last(&f, v(&["b.ts(9,7): error TS2322: old", new]));
        assert_eq!(got, [new]);
        assert!(new_since_last(&f, v(&[old, new])).is_empty());
        let _ = std::fs::remove_file(&f);
    }

    #[cfg(unix)]
    #[test]
    fn large_output_is_read_not_timed_out() {
        // 200 KB on stdout: more than a pipe holds.
        let args: Vec<&std::ffi::OsStr> = [
            "-c",
            "head -c 200000 /dev/zero | tr '\\0' x; echo; echo done",
        ]
        .iter()
        .map(|a| a.as_ref())
        .collect();
        let out = run_args(
            Path::new("/bin/sh"),
            &args,
            Path::new("/"),
            Duration::from_secs(10),
        );
        assert!(out.is_some_and(|o| o.trim_end().ends_with("done")));
    }

    #[test]
    fn clippy_issues_keep_only_the_touched_file() {
        let out = "crates/a/src/x.rs:3:5: warning: unused variable: `y`\ncrates/a/src/z.rs:1:1: error: nope\nwarning: 1 warning emitted";
        let got = clippy_issues(out, Path::new("/w/crates/a/src/x.rs"));
        assert_eq!(
            got,
            vec!["crates/a/src/x.rs:3:5: warning: unused variable: `y`"]
        );
    }
}
