//! `hk affected`: the narrowest test commands that cover the files changed
//! in the working tree, so a change is checked without running the whole
//! suite.
//!
//! Changed files are what git reports against `HEAD`, untracked ones
//! included. Each stack uses what its own tools offer:
//!
//! - Rust: `cargo test -p <crate>` for each crate with a changed file.
//! - Go: `go test` on each changed package.
//! - JS/TS with vitest: `vitest related --run <files>`; with jest:
//!   `jest --passWithNoTests --findRelatedTests <files>`. Both follow the
//!   import graph; jest exits 1 when nothing is related, unless told that
//!   is fine.
//! - Python: `pytest --testmon` when pytest-testmon is installed; otherwise
//!   `pytest` on the changed test files plus the test files that import a
//!   changed module (by name). Bare `pytest` puts neither the project root
//!   nor `src/` on the import path, so the command starts with
//!   `PYTHONPATH=<import root of each changed module>` (see
//!   [`python_path`]).
//! - Deno: `deno test` on the same kind of selection as Python.
//!
//! The commands are printed, one per line; with `--run` they are run in
//! order and hk exits with the first failure's code.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

fn git_lines(root: &Path, args: &[&str]) -> Vec<String> {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Files changed against HEAD, untracked included, as absolute paths that
/// still exist.
pub fn changed_files(root: &Path) -> Vec<PathBuf> {
    let mut rel: BTreeSet<String> = git_lines(root, &["diff", "--name-only", "HEAD"])
        .into_iter()
        .collect();
    rel.extend(git_lines(
        root,
        &["ls-files", "--others", "--exclude-standard"],
    ));
    rel.into_iter()
        .map(|r| root.join(r))
        .filter(|p| p.is_file())
        .collect()
}

fn ext(p: &Path) -> &str {
    p.extension().and_then(|e| e.to_str()).unwrap_or("")
}

fn stem(p: &Path) -> String {
    p.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

/// The `[package] name` of the nearest Cargo.toml above `file`.
fn crate_name(file: &Path, root: &Path) -> Option<String> {
    for dir in file.ancestors().skip(1) {
        let manifest = dir.join("Cargo.toml");
        if let Ok(text) = std::fs::read_to_string(&manifest) {
            let table: toml::Table = text.parse().ok()?;
            if let Some(name) = table
                .get("package")
                .and_then(|p| p.get("name"))
                .and_then(|n| n.as_str())
            {
                return Some(name.to_string());
            }
        }
        if dir == root {
            break;
        }
    }
    None
}

fn rust(files: &[PathBuf], root: &Path) -> Option<String> {
    let crates: BTreeSet<String> = files
        .iter()
        .filter(|f| ext(f) == "rs" || f.ends_with("Cargo.toml"))
        .filter_map(|f| crate_name(f, root))
        .collect();
    (!crates.is_empty()).then(|| {
        let ps: Vec<String> = crates.iter().map(|c| format!("-p {c}")).collect();
        format!("cargo test {}", ps.join(" "))
    })
}

fn go(files: &[PathBuf], root: &Path) -> Option<String> {
    let pkgs: BTreeSet<String> = files
        .iter()
        .filter(|f| ext(f) == "go")
        .filter_map(|f| f.parent()?.strip_prefix(root).ok().map(Path::to_path_buf))
        .map(|d| {
            if d.as_os_str().is_empty() {
                ".".to_string()
            } else {
                format!("./{}", d.display())
            }
        })
        .collect();
    (!pkgs.is_empty())
        .then(|| format!("go test {}", pkgs.into_iter().collect::<Vec<_>>().join(" ")))
}

const JS_EXTS: &[&str] = &[
    "js", "jsx", "ts", "tsx", "mjs", "cjs", "mts", "cts", "vue", "svelte",
];

fn rel_list(files: &[&PathBuf], root: &Path) -> String {
    files
        .iter()
        .filter_map(|f| f.strip_prefix(root).ok())
        .map(|f| f.display().to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn js(files: &[PathBuf], root: &Path) -> Option<String> {
    let pkg = std::fs::read_to_string(root.join("package.json")).ok()?;
    let changed: Vec<&PathBuf> = files.iter().filter(|f| JS_EXTS.contains(&ext(f))).collect();
    if changed.is_empty() {
        return None;
    }
    let list = rel_list(&changed, root);
    if pkg.contains("\"vitest\"") {
        Some(format!("npx vitest related --run {list}"))
    } else if pkg.contains("\"jest\"") {
        Some(format!(
            "npx jest --passWithNoTests --findRelatedTests {list}"
        ))
    } else {
        None
    }
}

pub(crate) fn is_test_file(p: &Path) -> bool {
    let s = stem(p);
    s.starts_with("test_")
        || s.ends_with("_test")
        || s.ends_with(".test")
        || s.ends_with(".spec")
        || s.ends_with("_spec")
}

/// All test files under `root` (skipping vendored folders), by extension.
fn test_files(root: &Path, exts: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                let skip = name.starts_with('.')
                    || [
                        "node_modules",
                        "target",
                        "venv",
                        "__pycache__",
                        "dist",
                        "build",
                    ]
                    .contains(&name.as_str());
                if !skip {
                    stack.push(p);
                }
            } else if exts.contains(&ext(&p)) && is_test_file(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// Changed test files, plus test files that mention a changed module's name
/// as a word (an import, in practice).
fn tests_by_name(files: &[PathBuf], root: &Path, exts: &[&str]) -> Vec<PathBuf> {
    let changed: Vec<&PathBuf> = files.iter().filter(|f| exts.contains(&ext(f))).collect();
    let mut picked: BTreeSet<PathBuf> = changed
        .iter()
        .filter(|f| is_test_file(f))
        .map(|f| f.to_path_buf())
        .collect();
    let modules: Vec<String> = changed
        .iter()
        .filter(|f| !is_test_file(f))
        .map(|f| stem(f))
        .filter(|s| s.len() > 2 && s != "__init__" && s != "mod")
        .collect();
    if !modules.is_empty() {
        for t in test_files(root, exts) {
            let text = std::fs::read_to_string(&t).unwrap_or_default();
            let mentions = |m: &String| {
                text.match_indices(m.as_str()).any(|(i, _)| {
                    let before = text[..i].chars().next_back();
                    let after = text[i + m.len()..].chars().next();
                    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
                    !word(before) && !word(after)
                })
            };
            if modules.iter().any(mentions) {
                picked.insert(t);
            }
        }
    }
    picked.into_iter().collect()
}

fn has_testmon(root: &Path) -> bool {
    Command::new("python3")
        .args(["-c", "import testmon"])
        .current_dir(root)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The pytest files `hk affected` would run for the changes: the changed
/// test files and those that import a changed module, relative to `root`.
pub fn pytest_selection(files: &[PathBuf], root: &Path) -> Vec<String> {
    rel(
        &tests_by_name(files, root, &["py"])
            .iter()
            .collect::<Vec<_>>(),
        root,
    )
}

/// The directory a module is imported from: the first one above `file`
/// that is not itself a package (`src/` for `src/tally/rules/base.py`, the
/// root for `billing.py`), never above `root`.
fn import_root(file: &Path, root: &Path) -> PathBuf {
    let mut dir = file.parent().unwrap_or(root);
    while dir != root && dir.starts_with(root) && dir.join("__init__.py").is_file() {
        dir = dir.parent().unwrap_or(root);
    }
    (if dir.starts_with(root) { dir } else { root }).to_path_buf()
}

/// The `PYTHONPATH=... ` prefix of a pytest command, or empty. A bare
/// `pytest` imports test modules by putting their own folder on the path,
/// not the project root nor `src/`, so a test of a module under a `src/`
/// layout (or of a root module, with tests in `tests/` and no `conftest.py`)
/// cannot import it unless the project installed the package or sets
/// `pythonpath`. Collection then fails with an `ImportError` that says
/// nothing about the tests. Each changed module's import root goes on the
/// path (absolute: the tests may change directory), ahead of whatever
/// `PYTHONPATH` the session already had.
fn python_path(files: &[PathBuf], root: &Path) -> String {
    let dirs: BTreeSet<PathBuf> = files
        .iter()
        .filter(|f| ext(f) == "py" && !is_test_file(f))
        .map(|f| import_root(f, root))
        .collect();
    if dirs.is_empty() {
        return String::new();
    }
    let given = std::env::var_os("PYTHONPATH").unwrap_or_default();
    let mut all: Vec<PathBuf> = dirs.into_iter().collect();
    all.extend(std::env::split_paths(&given).filter(|p| !p.as_os_str().is_empty()));
    match std::env::join_paths(all) {
        Ok(v) => format!(
            "PYTHONPATH={} ",
            quoted(&[v.to_string_lossy().into_owned()])
        ),
        Err(_) => String::new(),
    }
}

/// A command line split into its leading `NAME=value ` assignments (with
/// the trailing space) and the command itself.
pub(crate) fn split_env(cmd: &str) -> (&str, &str) {
    match crate::shell::parse(cmd) {
        Some(s) if s.prefix.is_empty() => (s.env, s.rest),
        _ => ("", cmd),
    }
}

fn python(files: &[PathBuf], root: &Path) -> Option<String> {
    if !files.iter().any(|f| ext(f) == "py") {
        return None;
    }
    let env = python_path(files, root);
    if has_testmon(root) {
        return Some(format!("{env}pytest --testmon"));
    }
    let tests = tests_by_name(files, root, &["py"]);
    (!tests.is_empty()).then(|| {
        format!(
            "{env}pytest {}",
            rel_list(&tests.iter().collect::<Vec<_>>(), root)
        )
    })
}

fn deno(files: &[PathBuf], root: &Path) -> Option<String> {
    crate::check::deno_root(root)?;
    let tests = tests_by_name(files, root, crate::check::DENO_EXTS);
    (!tests.is_empty()).then(|| {
        format!(
            "deno test -A {}",
            rel_list(&tests.iter().collect::<Vec<_>>(), root)
        )
    })
}

/// What can be run for the changes under a root.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Test commands, narrowest first.
    pub tests: Vec<String>,
    /// For the languages no test command covers: commands that at least
    /// prove the changed files compile.
    pub checks: Vec<String>,
    /// Changed source files, relative to the root, that no test command
    /// covers.
    pub untested: Vec<String>,
}

const TS_ONLY: &[&str] = &["ts", "tsx", "mts", "cts"];
const NODE_JS: &[&str] = &["js", "mjs", "cjs"];
const PY_PARSE: &str =
    "python3 -c 'import ast, sys; [ast.parse(open(f, \"rb\").read(), f) for f in sys.argv[1:]]'";
/// `node --check` takes one file; more than this many are left unchecked.
const MAX_NODE_FILES: usize = 20;

fn rel(files: &[&PathBuf], root: &Path) -> Vec<String> {
    files
        .iter()
        .filter_map(|f| f.strip_prefix(root).ok())
        .map(|f| f.display().to_string())
        .collect()
}

/// Paths go into a shell line: quote the ones that need it.
pub(crate) fn quoted(paths: &[String]) -> String {
    paths
        .iter()
        .map(|p| {
            let plain = p
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "/._-+@".contains(c));
            if plain {
                p.clone()
            } else {
                format!("'{}'", p.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Tests for the changes under `root` and, where no test covers a changed
/// file, the cheapest command that proves it compiles.
pub fn plan(root: &Path) -> Plan {
    let files = changed_files(root);
    let mut plan = Plan::default();
    if files.is_empty() {
        return plan;
    }
    plan.tests.extend(rust(&files, root));
    plan.tests.extend(go(&files, root));

    let is_deno = crate::check::deno_root(root).is_some();
    let js_files: Vec<&PathBuf> = files.iter().filter(|f| JS_EXTS.contains(&ext(f))).collect();
    let js_cmd = if is_deno {
        deno(&files, root)
    } else {
        js(&files, root)
    };
    match js_cmd {
        Some(c) => plan.tests.push(c),
        None if !js_files.is_empty() => {
            plan.untested.extend(rel(&js_files, root));
            let ts: Vec<&PathBuf> = js_files
                .iter()
                .copied()
                .filter(|f| TS_ONLY.contains(&ext(f)))
                .collect();
            let node: Vec<&PathBuf> = js_files
                .iter()
                .copied()
                .filter(|f| NODE_JS.contains(&ext(f)))
                .collect();
            if is_deno {
                plan.checks
                    .push(format!("deno check {}", quoted(&rel(&js_files, root))));
            } else {
                if !ts.is_empty()
                    && root.join("tsconfig.json").is_file()
                    && crate::format::which("tsc", root).is_some()
                {
                    plan.checks.push("npx tsc --noEmit".to_string());
                }
                if !node.is_empty() && node.len() <= MAX_NODE_FILES {
                    let each: Vec<String> = rel(&node, root)
                        .iter()
                        .map(|f| format!("node --check {}", quoted(std::slice::from_ref(f))))
                        .collect();
                    plan.checks.push(each.join(" && "));
                }
            }
        }
        None => {}
    }

    let py_files: Vec<&PathBuf> = files.iter().filter(|f| ext(f) == "py").collect();
    match python(&files, root) {
        Some(c) => plan.tests.push(c),
        None if !py_files.is_empty() => {
            let names = rel(&py_files, root);
            // Parsed, not `py_compile`d: that would leave `__pycache__`
            // folders in the project.
            plan.checks.push(format!("{PY_PARSE} {}", quoted(&names)));
            plan.untested.extend(names);
        }
        None => {}
    }
    plan
}

/// The test commands for the changes under `root`, narrowest first.
pub fn commands(root: &Path) -> Vec<String> {
    plan(root).tests
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_file_names() {
        for t in [
            "test_x.py",
            "x_test.go",
            "a.test.ts",
            "a.spec.tsx",
            "x_spec.rb",
        ] {
            assert!(is_test_file(Path::new(t)), "{t}");
        }
        assert!(!is_test_file(Path::new("testing.py")));
    }

    #[test]
    fn quotes_only_what_needs_it() {
        let v = vec!["src/a.py".to_string(), "my file's.py".to_string()];
        assert_eq!(quoted(&v), "src/a.py 'my file'\\''s.py'");
    }

    #[test]
    fn picks_tests_that_import_a_changed_module() {
        let dir = std::env::temp_dir().join(format!("hk-affected-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(dir.join("billing.py"), "").unwrap();
        std::fs::write(dir.join("tests/test_billing.py"), "from billing import x").unwrap();
        std::fs::write(dir.join("tests/test_other.py"), "import billing_v2").unwrap();
        let got = tests_by_name(&[dir.join("billing.py")], &dir, &["py"]);
        assert_eq!(got, vec![dir.join("tests/test_billing.py")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn project(name: &str, files: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hk-affected-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for f in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "").unwrap();
        }
        dir
    }

    #[test]
    fn import_root_is_the_first_folder_that_is_not_a_package() {
        let d = project(
            "root",
            &[
                "src/tally/__init__.py",
                "src/tally/rules/__init__.py",
                "src/tally/rules/base.py",
                "billing.py",
                "pkg/__init__.py",
                "pkg/a.py",
            ],
        );
        assert_eq!(
            import_root(&d.join("src/tally/rules/base.py"), &d),
            d.join("src")
        );
        assert_eq!(import_root(&d.join("billing.py"), &d), d);
        // The root itself being a package does not lift the root above itself.
        std::fs::write(d.join("__init__.py"), "").unwrap();
        assert_eq!(import_root(&d.join("pkg/a.py"), &d), d);
        assert_eq!(import_root(&d.join("billing.py"), &d), d);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn pytest_gets_the_import_root_of_the_changed_modules() {
        let d = project(
            "env",
            &[
                "src/tally/__init__.py",
                "src/tally/checkout.py",
                "tests/test_checkout.py",
            ],
        );
        std::fs::write(
            d.join("tests/test_checkout.py"),
            "from tally.checkout import price\n",
        )
        .unwrap();
        let files = vec![d.join("src/tally/checkout.py")];
        let want = format!(
            "PYTHONPATH={} ",
            quoted(&[d.join("src").display().to_string()])
        );
        // No `PYTHONPATH` of the session: just the import root.
        if std::env::var_os("PYTHONPATH").is_none() {
            assert_eq!(python_path(&files, &d), want);
            let cmd = python(&files, &d).unwrap();
            assert!(cmd.starts_with(&want), "{cmd}");
            assert!(cmd[want.len()..].starts_with("pytest "), "{cmd}");
        }
        // Changed tests alone, or non-Python files, add nothing.
        assert_eq!(python_path(&[d.join("tests/test_checkout.py")], &d), "");
        assert_eq!(python_path(&[d.join("README.md")], &d), "");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn splits_the_environment_off_a_command() {
        assert_eq!(
            split_env("PYTHONPATH=/a pytest x"),
            ("PYTHONPATH=/a ", "pytest x")
        );
        assert_eq!(split_env("A=1 B='x y' pytest"), ("A=1 B='x y' ", "pytest"));
        assert_eq!(split_env("pytest x"), ("", "pytest x"));
        assert_eq!(split_env("A=1 pytest | tail"), ("", "A=1 pytest | tail"));
    }

    #[test]
    fn jest_passes_when_nothing_is_related() {
        let d = project("jest", &["package.json", "a.js"]);
        std::fs::write(
            d.join("package.json"),
            r#"{"devDependencies":{"jest":"29"}}"#,
        )
        .unwrap();
        let cmd = js(&[d.join("a.js")], &d).unwrap();
        assert_eq!(cmd, "npx jest --passWithNoTests --findRelatedTests a.js");
        let _ = std::fs::remove_dir_all(&d);
    }
}
