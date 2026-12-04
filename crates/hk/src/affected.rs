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
//!   `jest --findRelatedTests <files>`. Both follow the import graph.
//! - Python: `pytest --testmon` when pytest-testmon is installed; otherwise
//!   `pytest` on the changed test files plus the test files that import a
//!   changed module (by name).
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
        Some(format!("npx jest --findRelatedTests {list}"))
    } else {
        None
    }
}

fn is_test_file(p: &Path) -> bool {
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

fn python(files: &[PathBuf], root: &Path) -> Option<String> {
    if !files.iter().any(|f| ext(f) == "py") {
        return None;
    }
    if has_testmon(root) {
        return Some("pytest --testmon".to_string());
    }
    let tests = tests_by_name(files, root, &["py"]);
    (!tests.is_empty()).then(|| {
        format!(
            "pytest {}",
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

/// The test commands for the changes under `root`, narrowest first.
pub fn commands(root: &Path) -> Vec<String> {
    let files = changed_files(root);
    if files.is_empty() {
        return Vec::new();
    }
    let js_cmd = if crate::check::deno_root(root).is_some() {
        deno(&files, root)
    } else {
        js(&files, root)
    };
    [
        rust(&files, root),
        go(&files, root),
        js_cmd,
        python(&files, root),
    ]
    .into_iter()
    .flatten()
    .collect()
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
}
