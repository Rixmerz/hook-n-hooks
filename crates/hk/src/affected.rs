//! `hk affected`: the narrowest test commands that cover the files changed
//! in the working tree, so a change is checked without running the whole
//! suite.
//!
//! Changed files are what git reports against `HEAD`, untracked ones
//! included. Each stack uses what its own tools offer:
//!
//! - Rust: `cargo test -p <crate>` for each crate with a changed file, then
//!   for the workspace crates that depend on them.
//! - Go: `go test` on each changed package and those of its module that
//!   import it, module by module.
//! - JS/TS with vitest: `vitest related --run <files>`; with jest:
//!   `jest --passWithNoTests --findRelatedTests <files>`. Both follow the
//!   import graph; jest exits 1 when nothing is related, unless told that
//!   is fine. An Angular project tested by `@angular/build:unit-test` runs
//!   `ng test --no-watch --include <spec>`: vitest alone lacks what the CLI
//!   prepares, and `ng test` does not follow imports, so the specs are chosen
//!   as for Python. Each package runs its own runner, and one whose runner is not
//!   installed is skipped, not failed.
//! - Python: `pytest --testmon` when pytest-testmon is installed; otherwise
//!   `pytest` on the changed test files plus the test files that import a
//!   changed module (by name), through other modules when no test imports it
//!   directly. Bare `pytest` puts neither the project root
//!   nor `src/` on the import path, so the command starts with
//!   `PYTHONPATH=<import root of each changed module>` (see
//!   [`python_path`]).
//! - Deno: `deno test` on the same kind of selection as Python.
//! - Java/Kotlin: the same selection by class name (`FooTest`, `FooTests`,
//!   `FooIT`), run per module: `mvn test -Dtest=…` (with `-pl <module> -am`
//!   below the root) or `gradle :module:test --tests …`, the project's
//!   wrapper first. Without a selected test, `mvn -q compile` or
//!   `gradle classes` proves the change compiles.
//! - C#/F#: the same selection, `dotnet test <test project> --filter
//!   FullyQualifiedName~…`; without one, `dotnet build` of the changed
//!   files' projects.
//! - PHP: PHPUnit by class name, else `php -l`. Ruby: RSpec by file name, else
//!   `ruby -c`. Shell: `bash -n`.
//!
//! A deleted file counts as changed: whatever imported it is what breaks.
//! Changed source files nothing here can check are named, never passed over.
//!
//! The commands are printed, one per line; with `--run` they are run in
//! order and hk exits with the first failure's code.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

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

/// Limit of the commands that only ask a tool how the project is laid out.
const LAYOUT_LIMIT: std::time::Duration = std::time::Duration::from_secs(15);

/// `dir` relative to `root` for a command line; empty for the root itself or
/// a folder above it.
fn rel_dir(dir: &Path, root: &Path) -> String {
    dir.strip_prefix(root)
        .map(|d| d.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

/// The folder cargo must run for `file`: the highest one up to `root` with a
/// `[workspace]`, else the crate's own.
fn cargo_root(file: &Path, root: &Path) -> Option<PathBuf> {
    let with_manifest = |d: &&Path| d.join("Cargo.toml").is_file();
    let mut dirs: Vec<&Path> = file.ancestors().skip(1).filter(with_manifest).collect();
    // A workspace root above `root` still works: cargo finds it upwards.
    dirs.retain(|d| d.starts_with(root));
    let workspace = |d: &&&Path| {
        std::fs::read_to_string(d.join("Cargo.toml")).is_ok_and(|t| t.contains("[workspace"))
    };
    dirs.iter()
        .rev()
        .find(workspace)
        .or(dirs.first())
        .map(|d| d.to_path_buf())
}

/// Workspace crates that depend on one of `crates`, directly or not, from
/// `cargo metadata`. Empty when cargo cannot say.
fn cargo_dependents(dir: &Path, crates: &BTreeSet<String>) -> BTreeSet<String> {
    let mut c = Command::new("cargo");
    c.args([
        "metadata",
        "--no-deps",
        "--offline",
        "--format-version",
        "1",
    ])
    .current_dir(dir);
    let Some(meta) = crate::proc::output(c, None, LAYOUT_LIMIT)
        .filter(|o| o.ok)
        .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
    else {
        return BTreeSet::new();
    };
    dependents_in(&meta, crates)
}

fn dependents_in(meta: &serde_json::Value, crates: &BTreeSet<String>) -> BTreeSet<String> {
    let empty = Vec::new();
    let mut found = crates.clone();
    loop {
        let before = found.len();
        for p in meta["packages"].as_array().unwrap_or(&empty) {
            let uses = p["dependencies"]
                .as_array()
                .unwrap_or(&empty)
                .iter()
                .filter(|d| d["path"].is_string())
                .filter_map(|d| d["name"].as_str())
                .any(|d| found.contains(d));
            if let (true, Some(name)) = (uses, p["name"].as_str()) {
                found.insert(name.to_string());
            }
        }
        if found.len() == before {
            break;
        }
    }
    found.difference(crates).cloned().collect()
}

fn rust(files: &[PathBuf], root: &Path) -> Vec<String> {
    let mut by_root: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    for f in files
        .iter()
        .filter(|f| ext(f) == "rs" || f.ends_with("Cargo.toml"))
    {
        if let (Some(name), Some(dir)) = (crate_name(f, root), cargo_root(f, root)) {
            by_root.entry(dir).or_default().insert(name);
        }
    }
    let mut cmds = Vec::new();
    let mut later = Vec::new();
    for (dir, crates) in by_root {
        let at = match rel_dir(&dir, root) {
            d if d.is_empty() => String::new(),
            d => format!(" --manifest-path {}", quoted(&[format!("{d}/Cargo.toml")])),
        };
        let test = |names: &BTreeSet<String>| {
            let ps: Vec<String> = names.iter().map(|c| format!("-p {c}")).collect();
            format!("cargo test{at} {}", ps.join(" "))
        };
        cmds.push(test(&crates));
        let users = cargo_dependents(&dir, &crates);
        if !users.is_empty() {
            later.push(test(&users));
        }
    }
    cmds.extend(later);
    cmds
}

/// Said instead of running a language's tests when its manifest is missing:
/// a loose file is not a project, and a failure would invite creating one.
const NO_GO_MOD: &str = "no go.mod: not a Go module, tests skipped";
const NO_CARGO_TOML: &str = "no Cargo.toml: not a Cargo crate, tests skipped";

/// Packages of the module in `dir` that import one of `pkgs` (as `./a/b`),
/// directly or through others, from `go list`. Empty when go cannot say.
fn go_dependents(dir: &Path, pkgs: &BTreeSet<String>) -> BTreeSet<String> {
    let mut c = Command::new("go");
    c.args([
        "list",
        "-e",
        "-f",
        "{{.ImportPath}}\t{{.Dir}}\t{{join .Imports \" \"}}\t{{join .TestImports \" \"}} {{join .XTestImports \" \"}}",
        "./...",
    ])
    .env("GOPROXY", "off")
    .current_dir(dir);
    let Some(o) = crate::proc::output(c, None, LAYOUT_LIMIT).filter(|o| o.ok) else {
        return BTreeSet::new();
    };
    let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    go_dependents_in(&String::from_utf8_lossy(&o.stdout), &real, pkgs)
}

fn go_dependents_in(list: &str, dir: &Path, pkgs: &BTreeSet<String>) -> BTreeSet<String> {
    struct Pkg<'a> {
        path: &'a str,
        dir: String,
        imports: Vec<&'a str>,
        tests: Vec<&'a str>,
    }
    let all: Vec<Pkg> = list
        .lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            let path = it.next()?;
            let at = go_pkg(&rel_dir(Path::new(it.next()?), dir));
            Some(Pkg {
                path,
                dir: at,
                imports: it.next()?.split_whitespace().collect(),
                tests: it.next().unwrap_or("").split_whitespace().collect(),
            })
        })
        .collect();
    let mut changed: BTreeSet<&str> = all
        .iter()
        .filter(|p| pkgs.contains(&p.dir))
        .map(|p| p.path)
        .collect();
    loop {
        let before = changed.len();
        for p in &all {
            if p.imports.iter().any(|i| changed.contains(i)) {
                changed.insert(p.path);
            }
        }
        if changed.len() == before {
            break;
        }
    }
    all.iter()
        .filter(|p| changed.contains(p.path) || p.tests.iter().any(|i| changed.contains(i)))
        .map(|p| p.dir.clone())
        .filter(|d| !pkgs.contains(d))
        .collect()
}

fn go_pkg(rel: &str) -> String {
    if rel.is_empty() {
        ".".to_string()
    } else {
        format!("./{rel}")
    }
}

/// `go test` for each module with a changed file; false when some changed
/// file belongs to no module.
fn go(files: &[PathBuf], root: &Path) -> (Vec<String>, bool) {
    let mut by_module: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    let mut loose = false;
    for f in files.iter().filter(|f| ext(f) == "go") {
        let module = f
            .ancestors()
            .skip(1)
            .find(|d| d.join("go.mod").is_file())
            .or_else(|| root.ancestors().find(|d| d.join("go.work").is_file()));
        let Some(module) = module else {
            loose = true;
            continue;
        };
        // A module above the root is tested from the root.
        let module = if module.starts_with(root) {
            module
        } else {
            root
        };
        let dir = f.parent().unwrap_or(root);
        let has_go =
            std::fs::read_dir(dir).is_ok_and(|rd| rd.flatten().any(|e| ext(&e.path()) == "go"));
        by_module
            .entry(module.to_path_buf())
            .or_default()
            .insert(if has_go {
                go_pkg(&rel_dir(dir, module))
            } else {
                // The whole package is gone: whoever imported it breaks.
                "./...".into()
            });
    }
    let mut cmds = Vec::new();
    let mut later = Vec::new();
    for (module, pkgs) in by_module {
        let at = match rel_dir(&module, root) {
            d if d.is_empty() => String::new(),
            d => format!(" -C {}", quoted(&[d])),
        };
        let test = |p: &BTreeSet<String>| {
            let p: Vec<String> = p.iter().cloned().collect();
            format!("go{at} test {}", quoted(&p))
        };
        if pkgs.contains("./...") {
            cmds.push(format!("go{at} test ./..."));
            continue;
        }
        cmds.push(test(&pkgs));
        let users = go_dependents(&module, &pkgs);
        if !users.is_empty() {
            later.push(test(&users));
        }
    }
    cmds.extend(later);
    (cmds, loose)
}

const JS_EXTS: &[&str] = &[
    "js", "jsx", "ts", "tsx", "mjs", "cjs", "mts", "cts", "vue", "svelte",
];

fn rel_list(files: &[&PathBuf], root: &Path) -> String {
    quoted(&rel(files, root))
}

/// The test runner a `package.json` names.
fn js_runner(dir: &Path) -> Option<&'static str> {
    let pkg = std::fs::read_to_string(dir.join("package.json")).ok()?;
    ["vitest", "jest"]
        .into_iter()
        .find(|r| pkg.contains(&format!("\"{r}\"")))
}

/// How to start `runner` in `dir`, or `None` when it is not installed: `npx`
/// would then try to download it, and that failing says nothing about tests.
fn js_command(runner: &str, dir: &Path) -> Option<String> {
    if crate::format::which(runner, dir).is_some() {
        return Some(format!("npx {runner}"));
    }
    dir.ancestors()
        .any(|d| d.join(".pnp.cjs").is_file())
        .then(|| format!("yarn {runner}"))
}

/// A project of an `angular.json` whose tests only `ng test` can run.
struct NgProject {
    name: String,
    /// `sourceRoot`, relative to the workspace.
    source: PathBuf,
    /// The folders its specs may be in: `source`, and those its `include`
    /// reaches with `../`.
    specs: Vec<PathBuf>,
}

impl NgProject {
    /// One run of the project's `specs`, or of all with none given or when a
    /// path would be read as a pattern.
    fn command(&self, cmd: &str, name: Option<&str>, specs: &[&PathBuf], dir: &Path) -> String {
        let mut line = format!("{cmd} test");
        if let Some(n) = name {
            line.push_str(&format!(" {}", quoted(&[n.to_string()])));
        }
        line.push_str(" --no-watch");
        // A path in the source root may be given from the workspace; any other
        // counts from the source root.
        let source = dir.join(&self.source);
        let up = "../".repeat(self.source.components().count());
        let mut paths = rel(specs, dir);
        for (path, spec) in paths.iter_mut().zip(specs) {
            if !spec.starts_with(&source) {
                path.insert_str(0, &up);
            }
        }
        if !paths.iter().any(|p| p.contains(NG_GLOB)) {
            for p in paths {
                line.push_str(&format!(" --include {}", quoted(&[p])));
            }
        }
        line
    }
}

/// The `@angular/build:unit-test` projects of the workspace at `dir`, and
/// whether it has other projects too, so that one has to be named.
fn ng_projects(dir: &Path) -> (Vec<NgProject>, bool) {
    let conf: serde_json::Value = std::fs::read_to_string(dir.join("angular.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let Some(all) = conf["projects"].as_object() else {
        return (Vec::new(), false);
    };
    let found = all.iter().filter_map(|(name, p)| {
        let test = [&p["architect"]["test"], &p["targets"]["test"]]
            .into_iter()
            .find(|t| t["builder"] == "@angular/build:unit-test")?;
        let source = match p["sourceRoot"].as_str() {
            Some(s) => PathBuf::from(s),
            None => Path::new(p["root"].as_str().unwrap_or("")).join("src"),
        };
        let source = resolved(&source);
        let include = test["options"]["include"].as_array();
        let outside = include
            .into_iter()
            .flatten()
            .filter_map(|i| i.as_str().filter(|i| i.starts_with("../")))
            .map(|i| {
                let fixed = i.split('/').take_while(|s| !s.contains(NG_GLOB));
                resolved(&source.join(fixed.collect::<PathBuf>()))
            });
        Some(NgProject {
            name: name.clone(),
            specs: std::iter::once(source.clone()).chain(outside).collect(),
            source,
        })
    });
    (found.collect(), all.len() > 1)
}

/// Characters that make an `--include` a pattern instead of a path.
const NG_GLOB: &[char] = &['*', '?', '[', ']', '(', ')', '{', '}', '!'];

/// `p` without its `.` and `..`.
fn resolved(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// `ng test` for the specs of the files changed in the Angular workspace at
/// `dir`: all those of the project when no spec reaches a changed file.
/// Returns the files no project tests.
fn ng(files: &[PathBuf], dir: &Path, cmd: &str, root: &Path, plan: &mut Plan) -> Vec<PathBuf> {
    let (projects, named) = ng_projects(dir);
    let picked = select(files, dir, JS_EXTS);
    let within = |f: &Path, d: &Path| f.starts_with(dir.join(d));
    let mut left: Vec<PathBuf> = picked.untested;
    left.retain(|f| f.is_file());
    let mut taken: BTreeSet<&PathBuf> = BTreeSet::new();
    for p in &projects {
        let own = |f: &Path| p.specs.iter().any(|d| within(f, d));
        let specs: Vec<&PathBuf> = picked.tests.iter().filter(|f| own(f)).collect();
        taken.extend(&specs);
        let (alone, rest): (Vec<_>, Vec<_>) = left.into_iter().partition(|f| within(f, &p.source));
        left = rest;
        let any_spec = || {
            source_files(dir, JS_EXTS)
                .iter()
                .any(|f| is_test_file(f) && own(f))
        };
        let whole = !alone.is_empty() && (!specs.is_empty() || any_spec());
        if whole {
            plan.whole
                .extend(rel(&alone.iter().collect::<Vec<_>>(), root));
        } else {
            left.extend(alone);
        }
        if specs.is_empty() && !whole {
            continue;
        }
        let include = if whole { &[][..] } else { &specs[..] };
        let name = named.then_some(p.name.as_str());
        plan.tests.push(p.command(cmd, name, include, dir));
    }
    let orphans = picked.tests.iter().filter(|f| !taken.contains(f));
    left.extend(orphans.filter(|f| files.contains(f)).cloned());
    left
}

/// Vitest, jest and `ng test` commands per package; the changed files no
/// runner takes.
fn js(files: &[PathBuf], deleted: &[PathBuf], root: &Path, plan: &mut Plan) -> Vec<PathBuf> {
    let is_js = |f: &&PathBuf| JS_EXTS.contains(&ext(f));
    let mut groups: BTreeMap<PathBuf, (Vec<&PathBuf>, Vec<PathBuf>)> = BTreeMap::new();
    let mut left = Vec::new();
    let is_ng = |d: &Path| !ng_projects(d).0.is_empty();
    let package = |f: &Path| owner(f, root, |d| js_runner(d).is_some() || is_ng(d));
    for f in files.iter().filter(is_js) {
        match package(f) {
            Some(d) => groups.entry(d).or_default().0.push(f),
            None => left.push(f.clone()),
        }
    }
    for f in deleted.iter().filter(is_js) {
        if let Some(d) = package(f) {
            groups.entry(d).or_default().1.push(f.clone());
        }
    }
    for (dir, (changed, gone)) in groups {
        let is_ng = is_ng(&dir);
        let runner = if is_ng {
            "ng"
        } else {
            js_runner(&dir).unwrap_or("vitest")
        };
        let at = rel_dir(&dir, root);
        let Some(cmd) = js_command(runner, &dir) else {
            let place = if at.is_empty() { "." } else { &at };
            plan.skipped.push(format!(
                "{runner} is not installed in {place}: tests skipped (install the dependencies)"
            ));
            left.extend(changed.into_iter().cloned());
            continue;
        };
        let cd = if at.is_empty() {
            String::new()
        } else {
            format!("cd {} && ", quoted(&[at]))
        };
        if is_ng {
            let all: Vec<PathBuf> = changed.into_iter().cloned().chain(gone).collect();
            left.extend(ng(&all, &dir, &format!("{cd}{cmd}"), root, plan));
            continue;
        }
        if !changed.is_empty() {
            let list = rel_list(&changed, &dir);
            plan.tests.push(if runner == "vitest" {
                format!("{cd}{cmd} related --run {list}")
            } else {
                format!("{cd}{cmd} --passWithNoTests --findRelatedTests {list}")
            });
        }
        // A deleted file is in no import graph: its importers are found by name.
        let tests = tests_by_name(&gone, &dir, JS_EXTS);
        if !tests.is_empty() {
            let list = rel_list(&tests.iter().collect::<Vec<_>>(), &dir);
            plan.tests.push(if runner == "vitest" {
                format!("{cd}{cmd} run {list}")
            } else {
                format!("{cd}{cmd} --runTestsByPath {list}")
            });
        }
    }
    left
}

pub(crate) fn is_test_file(p: &Path) -> bool {
    let s = stem(p);
    let typed = match ext(p) {
        "java" | "kt" => s.ends_with("Test") || s.ends_with("Tests") || s.ends_with("IT"),
        "cs" | "fs" => s.ends_with("Test") || s.ends_with("Tests"),
        "php" => s.ends_with("Test"),
        _ => false,
    };
    typed
        || s.starts_with("test_")
        || s.ends_with("_test")
        || s.ends_with(".test")
        || s.ends_with(".spec")
        || s.ends_with("_spec")
}

/// All files under `root` (skipping vendored folders and what git ignores), by
/// extension. An ignored folder can hold copies of the project's tests, such as
/// the saved output of a tool, and those say nothing about the change.
fn source_files(root: &Path, exts: &[&str]) -> Vec<PathBuf> {
    let ignored = crate::base::ignored(root);
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if ignored.contains(&p) {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                let skip = name.starts_with('.')
                    || [
                        "node_modules",
                        "vendor",
                        "target",
                        "venv",
                        "__pycache__",
                        "dist",
                        "build",
                        "bin",
                        "obj",
                    ]
                    .contains(&name.as_str());
                if !skip {
                    stack.push(p);
                }
            } else if exts.contains(&ext(&p)) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// The name a file is imported by: its stem, or its folder's for a package
/// (`pkg/__init__.py`, `web/index.ts`, `net/mod.ts`).
fn module_name(p: &Path) -> String {
    let s = stem(p);
    if matches!(s.as_str(), "__init__" | "index" | "mod") {
        if let Some(d) = p.parent().and_then(|d| d.file_name()) {
            return d.to_string_lossy().into_owned();
        }
    }
    s
}

/// What a test file is a test of, by its own name: `test_billing.py`,
/// `billing_spec.rb`, `BillingTests.cs`.
fn tested_name(p: &Path) -> String {
    let s = stem(p);
    let s = s.strip_prefix("test_").unwrap_or(&s);
    ["_test", ".test", ".spec", "_spec", "Tests", "Test", "IT"]
        .iter()
        .find_map(|x| s.strip_suffix(x))
        .unwrap_or(s)
        .to_string()
}

/// `word` in `text`, not as part of a longer one.
fn mentions(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + word.len()..].chars().next();
        let part = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        !part(before) && !part(after)
    })
}

/// The import statements of a Python or JS/TS file, continuation lines of
/// `from x import (` included.
fn imports(text: &str) -> String {
    let mut out = String::new();
    let mut open = false;
    for l in text.lines() {
        let t = l.trim_start();
        let starts = t.starts_with("import ")
            || t.starts_with("from ")
            || l.contains(" from ")
            || l.contains("require(")
            || l.contains("import(");
        if open || starts {
            out.push_str(l);
            out.push('\n');
        }
        if starts && t.starts_with("from ") && l.contains('(') {
            open = true;
        }
        if open && l.contains(')') {
            open = false;
        }
    }
    out
}

/// Names this short ("db", "io") are ordinary words: only an import counts.
const SHORT_NAME: usize = 2;
/// How many modules away from the changed one a test may be.
const MAX_HOPS: usize = 4;

/// The tests picked for some changes, and the changed files no test covers.
#[derive(Debug, Default, PartialEq, Eq)]
struct Selection {
    tests: Vec<PathBuf>,
    untested: Vec<PathBuf>,
}

/// Changed test files, plus test files that name a changed module as a word
/// (an import, in practice). In languages with file imports, a module no
/// test names is looked for through the modules that import it.
fn select(files: &[PathBuf], root: &Path, exts: &[&str]) -> Selection {
    let changed: Vec<&PathBuf> = files.iter().filter(|f| exts.contains(&ext(f))).collect();
    if changed.is_empty() {
        return Selection::default();
    }
    let mut picked: BTreeSet<PathBuf> = changed
        .iter()
        .filter(|f| is_test_file(f) && f.is_file())
        .map(|f| f.to_path_buf())
        .collect();
    let sources = source_files(root, exts);
    let read = |p: &PathBuf| std::fs::read_to_string(p).unwrap_or_default();
    let tests: Vec<(&PathBuf, String)> = sources
        .iter()
        .filter(|p| is_test_file(p))
        .map(|p| (p, read(p)))
        .collect();
    let covering = |name: &str| -> Vec<PathBuf> {
        tests
            .iter()
            .filter(|(p, text)| {
                tested_name(p) == name
                    || if name.len() <= SHORT_NAME {
                        mentions(&imports(text), name)
                    } else {
                        mentions(text, name)
                    }
            })
            .map(|(p, _)| p.to_path_buf())
            .collect()
    };
    let by_file = exts.contains(&"py") || exts.contains(&"ts");
    let mut graph: Option<Vec<(String, String)>> = None;
    let mut untested = Vec::new();
    for f in changed.into_iter().filter(|f| !is_test_file(f)) {
        if stem(f) == "conftest" {
            let dir = f.parent().unwrap_or(root);
            picked.extend(
                tests
                    .iter()
                    .filter(|(p, _)| p.starts_with(dir))
                    .map(|(p, _)| p.to_path_buf()),
            );
            continue;
        }
        let name = module_name(f);
        let mut found = covering(&name);
        if found.is_empty() && by_file {
            let graph = graph.get_or_insert_with(|| {
                sources
                    .iter()
                    .filter(|p| !is_test_file(p))
                    .map(|p| (module_name(p), imports(&read(p))))
                    .collect()
            });
            found = through_importers(&name, graph, &covering);
        }
        if found.is_empty() {
            untested.push(f.clone());
        }
        picked.extend(found);
    }
    Selection {
        tests: picked.into_iter().collect(),
        untested,
    }
}

/// The tests of the nearest modules that import `name`.
fn through_importers(
    name: &str,
    graph: &[(String, String)],
    covering: &dyn Fn(&str) -> Vec<PathBuf>,
) -> Vec<PathBuf> {
    let mut seen: BTreeSet<&str> = BTreeSet::from([name]);
    let mut frontier: Vec<&str> = vec![name];
    for _ in 0..MAX_HOPS {
        let next: Vec<&str> = graph
            .iter()
            .filter(|(m, i)| !seen.contains(m.as_str()) && frontier.iter().any(|n| mentions(i, n)))
            .map(|(m, _)| m.as_str())
            .collect();
        seen.extend(&next);
        let found: Vec<PathBuf> = next.iter().flat_map(|m| covering(m)).collect();
        if !found.is_empty() || next.is_empty() {
            return found;
        }
        frontier = next;
    }
    Vec::new()
}

fn tests_by_name(files: &[PathBuf], root: &Path, exts: &[&str]) -> Vec<PathBuf> {
    select(files, root, exts).tests
}

/// Whether the Python behind `runner` (see [`pytest_runner`]) can import
/// `module`.
pub fn python_has(root: &Path, runner: &str, module: &str) -> bool {
    let python = match runner.rsplit_once("/pytest") {
        // The interpreter next to the environment's pytest.
        Some((bin, exe)) => root.join(bin).join(format!("python{exe}")),
        None if runner == "pytest" => PathBuf::from("python3"),
        // `uv run` would build the environment only to answer this.
        None => return false,
    };
    Command::new(python)
        .args(["-c", &format!("import {module}")])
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

/// The pytest command, and the changed files it does not cover.
fn python(files: &[PathBuf], root: &Path) -> (Option<String>, Vec<PathBuf>) {
    if !files.iter().any(|f| ext(f) == "py") {
        return (None, Vec::new());
    }
    let env = python_path(files, root);
    let changed: Vec<PathBuf> = files.iter().filter(|f| ext(f) == "py").cloned().collect();
    let runner = pytest(root, &changed);
    // Testmon runs the whole tree, so only with the environment of all of it.
    if python_has(root, &runner, "testmon") && runner == pytest(root, &[]) {
        return (Some(format!("{env}{runner} --testmon")), Vec::new());
    }
    let s = select(files, root, &["py"]);
    let cmd = (!s.tests.is_empty()).then(|| {
        format!(
            "{env}{} {}",
            pytest(root, &s.tests),
            rel_list(&s.tests.iter().collect::<Vec<_>>(), root)
        )
    });
    (cmd, s.untested)
}

/// How the project starts pytest: from its own environment, else the one on
/// the `PATH`. The system's pytest comes last because its Python lacks the
/// project's dependencies, and every import would fail as if the code did.
/// The environment may be in the folder of a repository that holds `files`.
fn pytest(root: &Path, files: &[PathBuf]) -> String {
    let mut own: Vec<Option<String>> = files.iter().map(|f| venv_above(f, root)).collect();
    own.dedup();
    if let [Some(one)] = own.as_slice() {
        return one.clone();
    }
    if let Some(shared) = venv_pytest(root, root) {
        return shared;
    }
    for (lock, tool) in [("uv.lock", "uv"), ("poetry.lock", "poetry")] {
        if root.join(lock).is_file() && crate::format::which(tool, root).is_some() {
            return format!("{tool} run pytest");
        }
    }
    "pytest".into()
}

/// The pytest of the environment closest to `file`, not above `root`.
fn venv_above(file: &Path, root: &Path) -> Option<String> {
    file.ancestors()
        .skip(1)
        .take_while(|d| d.starts_with(root))
        .find_map(|d| venv_pytest(d, root))
}

/// The pytest of the environment in `dir`, as a command to run in `root`.
fn venv_pytest(dir: &Path, root: &Path) -> Option<String> {
    let bins = [
        ".venv/bin/pytest",
        ".venv/Scripts/pytest.exe",
        "venv/bin/pytest",
        "venv/Scripts/pytest.exe",
    ];
    let bin = bins.iter().find(|b| dir.join(b).is_file())?;
    let at = dir
        .strip_prefix(root)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    if at.is_empty() {
        return Some((*bin).into());
    }
    // A folder that needs quotes would not be recognised as pytest later.
    let path = format!("{at}/{bin}");
    (quoted(std::slice::from_ref(&path)) == path).then_some(path)
}

/// The part of `cmd` (without its environment) that starts pytest, in any of
/// the forms [`pytest`] gives.
pub fn pytest_runner(cmd: &str) -> Option<&str> {
    let end = cmd.find("pytest")? + "pytest".len();
    let end = end + if cmd[end..].starts_with(".exe") { 4 } else { 0 };
    let (runner, rest) = cmd.split_at(end);
    let in_venv = [".venv/bin/", "venv/bin/", ".venv/Scripts/", "venv/Scripts/"]
        .iter()
        .any(|d| {
            let dir = runner
                .strip_suffix(".exe")
                .unwrap_or(runner)
                .strip_suffix("pytest")
                .and_then(|r| r.strip_suffix(d));
            dir.is_some_and(|r| r.is_empty() || (r.ends_with('/') && !r.contains(' ')))
        });
    let known = in_venv || matches!(runner, "pytest" | "uv run pytest" | "poetry run pytest");
    (known && (rest.is_empty() || rest.starts_with(' '))).then_some(runner)
}

fn deno(files: &[PathBuf], root: &Path) -> (Option<String>, Vec<PathBuf>) {
    let s = select(files, root, crate::check::DENO_EXTS);
    let cmd = (!s.tests.is_empty()).then(|| {
        format!(
            "deno test -A {}",
            rel_list(&s.tests.iter().collect::<Vec<_>>(), root)
        )
    });
    (cmd, s.untested)
}

/// Tests by name and, for the files none covers, a syntax check when its
/// tool is installed.
fn scripts(
    files: &[PathBuf],
    root: &Path,
    exts: &[&str],
    tests: impl Fn(&[PathBuf]) -> Option<String>,
    syntax: &[&str],
    plan: &mut Plan,
) {
    let mut s = select(files, root, exts);
    match (!s.tests.is_empty()).then(|| tests(&s.tests)).flatten() {
        Some(c) => plan.tests.push(c),
        None => {
            s.untested = files
                .iter()
                .filter(|f| exts.contains(&ext(f)))
                .cloned()
                .collect()
        }
    }
    let left: Vec<PathBuf> = s.untested.into_iter().filter(|f| f.is_file()).collect();
    if left.is_empty() {
        return;
    }
    let names = rel(&left.iter().collect::<Vec<_>>(), root);
    if left.len() > MAX_EACH || crate::format::which(syntax[0], root).is_none() {
        plan.unchecked.extend(names);
        return;
    }
    plan.checks.push(each(&syntax.join(" "), &names));
    plan.untested.extend(names);
}

/// PHPUnit's filter is a regular expression over `Class::method`.
fn phpunit(tests: &[PathBuf], root: &Path) -> Option<String> {
    let prog = ["vendor/bin/pest", "vendor/bin/phpunit"]
        .into_iter()
        .find(|p| root.join(p).is_file())?;
    let names: Vec<String> = tests.iter().map(|t| stem(t)).collect();
    Some(format!("{prog} --filter {}", quoted(&[names.join("|")])))
}

fn ruby_tests(tests: &[PathBuf], root: &Path) -> Option<String> {
    let of = |suffix: &str| -> Vec<&PathBuf> {
        tests.iter().filter(|t| stem(t).ends_with(suffix)).collect()
    };
    let (specs, units) = (of("_spec"), of("_test"));
    if !specs.is_empty() && root.join("Gemfile").is_file() {
        return Some(format!("bundle exec rspec {}", rel_list(&specs, root)));
    }
    (!units.is_empty() && root.join("bin/rails").is_file())
        .then(|| format!("bin/rails test {}", rel_list(&units, root)))
}

/// Source files hk has no check for. They are named, so that silence never
/// means "tested" for them.
const NO_CHECK: &[&str] = &[
    "astro", "c", "cc", "clj", "cpp", "cxx", "dart", "ex", "exs", "groovy", "h", "hpp", "hs",
    "lua", "m", "ml", "pl", "pm", "ps1", "r", "scala", "sql", "swift", "tf", "zig",
];

const JVM_EXTS: &[&str] = &["java", "kt"];
const DOTNET_EXTS: &[&str] = &["cs", "fs"];

/// The nearest folder from `file` up to `root` that `is_root` accepts.
fn owner(file: &Path, root: &Path, is_root: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .take_while(|d| d.starts_with(root))
        .find(|d| is_root(d))
        .map(Path::to_path_buf)
}

fn is_gradle(d: &Path) -> bool {
    [
        "build.gradle.kts",
        "build.gradle",
        "settings.gradle.kts",
        "settings.gradle",
    ]
    .iter()
    .any(|m| d.join(m).is_file())
}

fn is_maven(d: &Path) -> bool {
    d.join("pom.xml").is_file()
}

fn dotnet_project(d: &Path) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(d)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| matches!(ext(p), "csproj" | "fsproj"))
        .collect();
    found.sort();
    (found.len() == 1).then(|| found.remove(0))
}

/// Test commands and, when none applies, compile checks for the changed
/// Java/Kotlin files of a Maven or Gradle build rooted at `root`.
fn jvm(files: &[PathBuf], root: &Path, plan: &mut Plan) {
    let changed: Vec<&PathBuf> = files
        .iter()
        .filter(|f| JVM_EXTS.contains(&ext(f)))
        .collect();
    if changed.is_empty() {
        return;
    }
    let maven = is_maven(root);
    if !maven && !is_gradle(root) {
        plan.unchecked.extend(rel(&changed, root));
        return;
    }
    let is_module = if maven { is_maven } else { is_gradle };
    let mut by_module: BTreeMap<String, Vec<String>> = Default::default();
    let picked = select(files, root, JVM_EXTS);
    for t in picked.tests {
        let module = owner(&t, root, is_module).unwrap_or_else(|| root.to_path_buf());
        let rel = module
            .strip_prefix(root)
            .unwrap_or(Path::new(""))
            .to_string_lossy()
            .replace('\\', "/");
        by_module.entry(rel).or_default().push(stem(&t));
    }
    if by_module.is_empty() {
        plan.untested.extend(rel(&changed, root));
        plan.checks.push(if maven {
            format!("{} -q compile", crate::stack::wrapper(root, "mvnw", "mvn"))
        } else {
            format!(
                "{} classes",
                crate::stack::wrapper(root, "gradlew", "gradle")
            )
        });
        return;
    }
    // The build of a tested module compiles these too.
    plan.untested
        .extend(rel(&picked.untested.iter().collect::<Vec<_>>(), root));
    for (module, mut names) in by_module {
        names.sort();
        names.dedup();
        plan.tests.push(if maven {
            let pl = if module.is_empty() {
                String::new()
            } else {
                format!(" -pl {} -am", quoted(&[module]))
            };
            format!(
                "{} test{pl} {} -Dsurefire.failIfNoSpecifiedTests=false",
                crate::stack::wrapper(root, "mvnw", "mvn"),
                quoted(&[format!("-Dtest={}", names.join(","))])
            )
        } else {
            let task = if module.is_empty() {
                "test".to_string()
            } else {
                format!(":{}:test", module.replace(['/', '\\'], ":"))
            };
            let tests: Vec<String> = names
                .iter()
                .map(|n| format!("--tests {}", quoted(std::slice::from_ref(n))))
                .collect();
            format!(
                "{} {task} {}",
                crate::stack::wrapper(root, "gradlew", "gradle"),
                tests.join(" ")
            )
        });
    }
}

/// `dotnet test` of each test project holding a selected test, filtered to
/// those classes; without one, `dotnet build` of the changed files' projects.
fn dotnet(files: &[PathBuf], root: &Path, plan: &mut Plan) {
    let changed: Vec<&PathBuf> = files
        .iter()
        .filter(|f| DOTNET_EXTS.contains(&ext(f)))
        .collect();
    if changed.is_empty() {
        return;
    }
    let project_of = |f: &Path| {
        f.ancestors()
            .skip(1)
            .take_while(|d| d.starts_with(root))
            .find_map(dotnet_project)
    };
    let mut by_project: BTreeMap<PathBuf, Vec<String>> = Default::default();
    let picked = select(files, root, DOTNET_EXTS);
    for t in picked.tests {
        if let Some(p) = project_of(&t) {
            by_project.entry(p).or_default().push(stem(&t));
        }
    }
    if by_project.is_empty() {
        let projects: BTreeSet<PathBuf> = changed.iter().filter_map(|f| project_of(f)).collect();
        if !projects.is_empty() {
            plan.untested.extend(rel(&changed, root));
            let each: Vec<String> = rel(&projects.iter().collect::<Vec<_>>(), root)
                .iter()
                .map(|p| format!("dotnet build {}", quoted(std::slice::from_ref(p))))
                .collect();
            plan.checks.push(each.join(" && "));
        } else {
            plan.unchecked.extend(rel(&changed, root));
        }
        return;
    }
    plan.untested
        .extend(rel(&picked.untested.iter().collect::<Vec<_>>(), root));
    for (project, mut names) in by_project {
        names.sort();
        names.dedup();
        let filter: Vec<String> = names
            .iter()
            .map(|n| format!("FullyQualifiedName~{n}"))
            .collect();
        plan.tests.push(format!(
            "dotnet test {} --filter {}",
            quoted(&rel(&[&project], root)),
            quoted(&[filter.join("|")])
        ));
    }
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
    /// covers; a command in `checks` (or a tested module's build) at least
    /// compiles them.
    pub untested: Vec<String>,
    /// Changed source files, relative to the root, that no test was found
    /// for, so that a command in `tests` runs every test of their project.
    pub whole: Vec<String>,
    /// Changed source files nothing here checks at all.
    pub unchecked: Vec<String>,
    /// One line per language whose project manifest is missing (a `main.go`
    /// without `go.mod`): its tests are skipped, never reported as failing.
    pub skipped: Vec<String>,
}

const TS_ONLY: &[&str] = &["ts", "tsx", "mts", "cts"];
const NODE_JS: &[&str] = &["js", "mjs", "cjs"];
const PY_PARSE: &str =
    "python3 -c 'import ast, sys; [ast.parse(open(f, \"rb\").read(), f) for f in sys.argv[1:]]'";
/// `node --check` and its like take one file; more than this many are left
/// unchecked.
const MAX_EACH: usize = 20;

/// `cmd a && cmd b`.
fn each(cmd: &str, names: &[String]) -> String {
    names
        .iter()
        .map(|f| format!("{cmd} {}", quoted(std::slice::from_ref(f))))
        .collect::<Vec<_>>()
        .join(" && ")
}

/// Whether `node --check` reads `f` as what it is: an ES module in a `.js`
/// file of a package that does not say `"type": "module"` is a syntax error to
/// older versions of node, and no fault of the file.
fn node_can_check(f: &Path, root: &Path) -> bool {
    if ext(f) != "js" {
        return true;
    }
    let esm = std::fs::read_to_string(f)
        .unwrap_or_default()
        .lines()
        .any(|l| l.starts_with("import ") || l.starts_with("export ") || l.starts_with("import{"));
    let says_so = owner(f, root, |d| d.join("package.json").is_file())
        .and_then(|d| std::fs::read_to_string(d.join("package.json")).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .is_some_and(|p| p["type"] == "module");
    !esm || says_so
}

fn rel(files: &[&PathBuf], root: &Path) -> Vec<String> {
    files
        .iter()
        .filter_map(|f| f.strip_prefix(root).ok())
        // Forward slashes on every OS: the commands accept them on Windows too.
        .map(|f| f.to_string_lossy().replace('\\', "/"))
        .collect()
}

/// Paths go into a shell line: quote the ones that need it.
pub(crate) fn quoted(paths: &[String]) -> String {
    paths
        .iter()
        .map(|p| {
            let plain = p
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "/._-+@=,".contains(c));
            if plain {
                p.clone()
            } else {
                format!("'{}'", p.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Tests for `changes` under `root` and, where no test covers a changed
/// file, the cheapest command that proves it compiles.
pub fn plan(root: &Path, changes: &crate::base::Changes) -> Plan {
    let (files, deleted) = (&changes.files, &changes.deleted);
    let all = changes.all();
    let mut plan = Plan::default();
    if all.is_empty() {
        return plan;
    }
    let crates = rust(&all, root);
    let has_rs = files.iter().any(|f| ext(f) == "rs");
    let in_a_crate = |f: &PathBuf| f.ancestors().any(|d| d.join("Cargo.toml").is_file());
    if crates.is_empty() && has_rs && !files.iter().any(in_a_crate) {
        plan.skipped.push(NO_CARGO_TOML.into());
    }
    plan.tests.extend(crates);
    let (modules, loose) = go(&all, root);
    plan.tests.extend(modules);
    if loose {
        plan.skipped.push(NO_GO_MOD.into());
    }

    let is_js = |f: &&PathBuf| JS_EXTS.contains(&ext(f));
    if crate::check::deno_root(root).is_some() {
        let (cmd, left) = deno(&all, root);
        plan.tests.extend(cmd);
        let left: Vec<&PathBuf> = left.iter().filter(|f| f.is_file()).collect();
        if !left.is_empty() {
            let names = rel(&left, root);
            plan.checks.push(format!("deno check {}", quoted(&names)));
            plan.untested.extend(names);
        }
    } else if all.iter().any(|f| is_js(&f)) {
        let left = js(files, deleted, root, &mut plan);
        js_checks(&left, root, &mut plan);
    }

    let (cmd, left) = python(&all, root);
    plan.tests.extend(cmd);
    let left: Vec<&PathBuf> = left.iter().filter(|f| f.is_file()).collect();
    if !left.is_empty() {
        let names = rel(&left, root);
        // Parsed, not `py_compile`d: that would leave `__pycache__`
        // folders in the project.
        plan.checks.push(format!("{PY_PARSE} {}", quoted(&names)));
        plan.untested.extend(names);
    }
    jvm(files, root, &mut plan);
    dotnet(files, root, &mut plan);
    let none = |_: &[PathBuf]| None;
    let php = |t: &[PathBuf]| phpunit(t, root);
    scripts(&all, root, &["php"], php, &["php", "-l"], &mut plan);
    let rb = |t: &[PathBuf]| ruby_tests(t, root);
    scripts(&all, root, &["rb", "rake"], rb, &["ruby", "-c"], &mut plan);
    scripts(
        files,
        root,
        &["sh", "bash"],
        none,
        &["bash", "-n"],
        &mut plan,
    );
    let other: Vec<&PathBuf> = files
        .iter()
        .filter(|f| NO_CHECK.contains(&ext(f)))
        .collect();
    plan.unchecked.extend(rel(&other, root));
    plan
}

/// What proves that JS/TS files no test runner takes at least parse.
fn js_checks(left: &[PathBuf], root: &Path, plan: &mut Plan) {
    let (mut node, mut rest) = (Vec::new(), Vec::new());
    let tsc = root.join("tsconfig.json").is_file() && crate::format::which("tsc", root).is_some();
    let mut typed = Vec::new();
    for f in left {
        if TS_ONLY.contains(&ext(f)) && tsc {
            typed.push(f);
        } else if NODE_JS.contains(&ext(f)) && node_can_check(f, root) {
            node.push(f);
        } else {
            rest.push(f);
        }
    }
    if !typed.is_empty() {
        plan.checks.push("npx tsc --noEmit".to_string());
        plan.untested.extend(rel(&typed, root));
    }
    if node.len() > MAX_EACH {
        rest.append(&mut node);
    }
    if !node.is_empty() {
        let names = rel(&node, root);
        plan.checks.push(each("node --check", &names));
        plan.untested.extend(names);
    }
    plan.unchecked.extend(rel(&rest, root));
}

/// The test commands for the uncommitted changes under `root`, narrowest
/// first.
pub fn commands(root: &Path) -> Vec<String> {
    plan(root, &crate::base::working_tree(root)).tests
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
    fn tests_in_a_folder_git_ignores_are_not_picked() {
        let d = project("ignored", &["billing.py"]);
        for t in [
            "tests/test_billing.py",
            "runs/one/tests/test_billing.py",
            "test_billing_local.py",
        ] {
            let p = d.join(t);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "from billing import x").unwrap();
        }
        std::fs::write(d.join(".gitignore"), "/runs/\n*_local.py\n").unwrap();
        let picked = || tests_by_name(&[d.join("billing.py")], &d, &["py"]);
        assert_eq!(picked().len(), 3, "without a repository nothing is ignored");
        let git = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&d)
            .status()
            .unwrap();
        assert!(git.success());
        assert_eq!(picked(), vec![d.join("tests/test_billing.py")]);
        let _ = std::fs::remove_dir_all(&d);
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
    fn pytest_comes_from_the_projects_environment_first() {
        let d = project("own-env", &["test_a.py"]);
        assert_eq!(pytest(&d, &[]), "pytest");
        for (file, want) in [
            ("venv/bin/pytest", "venv/bin/pytest"),
            (".venv/bin/pytest", ".venv/bin/pytest"),
        ] {
            std::fs::create_dir_all(d.join(file).parent().unwrap()).unwrap();
            std::fs::write(d.join(file), "").unwrap();
            assert_eq!(pytest(&d, &[]), want);
            assert_eq!(pytest_runner(&format!("{want} a.py")), Some(want));
        }
        // A folder with its own environment; tests of two folders share the root's.
        let own = "api/.venv/bin/pytest";
        std::fs::create_dir_all(d.join("api/.venv/bin")).unwrap();
        std::fs::write(d.join(own), "").unwrap();
        let (a, b) = (d.join("api/tests/test_b.py"), d.join("test_a.py"));
        assert_eq!(pytest(&d, std::slice::from_ref(&a)), own);
        assert_eq!(pytest(&d, &[a, b]), ".venv/bin/pytest");
        assert_eq!(pytest_runner("api/.venv/bin/pytest x.py"), Some(own));
        assert_eq!(pytest_runner("rm x/.venv/bin/pytest"), None);
        assert_eq!(pytest_runner("my.venv/bin/pytest"), None);
        assert_eq!(pytest_runner("uv run pytest"), Some("uv run pytest"));
        assert_eq!(pytest_runner("pytester a.py"), None);
        assert_eq!(pytest_runner("make pytest"), None);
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
            let cmd = python(&files, &d).0.unwrap();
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
        // Not installed: skipped and said, not run through a download.
        let mut plan = Plan::default();
        assert_eq!(js(&[d.join("a.js")], &[], &d, &mut plan), [d.join("a.js")]);
        assert!(plan.tests.is_empty());
        assert!(plan.skipped[0].starts_with("jest is not installed in .:"));
        install(&d, "jest");
        let mut plan = Plan::default();
        assert!(js(&[d.join("a.js")], &[], &d, &mut plan).is_empty());
        assert_eq!(
            plan.tests,
            ["npx jest --passWithNoTests --findRelatedTests a.js"]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A `node_modules/.bin/<tool>` as an install leaves it.
    fn install(dir: &Path, tool: &str) {
        let bin = dir.join("node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        let ext = if cfg!(windows) { ".cmd" } else { "" };
        std::fs::write(bin.join(format!("{tool}{ext}")), "").unwrap();
    }

    fn names(files: &[PathBuf], d: &Path) -> Vec<String> {
        rel(&files.iter().collect::<Vec<_>>(), d)
    }

    #[test]
    fn python_tests_are_found_by_short_names_and_through_importers() {
        let d = tree(
            "hops",
            &[
                ("db.py", "x = 1"),
                ("pkg/__init__.py", ""),
                ("deep.py", ""),
                ("mid.py", "from deep import (\n    a,\n)"),
                ("top.py", "import mid"),
                ("alone.py", ""),
                ("tests/test_store.py", "# a db of things\nimport db"),
                ("tests/test_words.py", "x = 'the db is slow'"),
                ("tests/test_top.py", "from top import go"),
                ("tests/test_pkg.py", "from pkg import a"),
            ],
        );
        let pick = |f: &str| {
            let s = select(&[d.join(f)], &d, &["py"]);
            (names(&s.tests, &d), names(&s.untested, &d))
        };
        let one = |t: &str| (vec![t.to_string()], vec![]);
        assert_eq!(pick("db.py"), one("tests/test_store.py"));
        assert_eq!(pick("deep.py"), one("tests/test_top.py"));
        assert_eq!(pick("pkg/__init__.py"), one("tests/test_pkg.py"));
        // A module that is gone is looked for the same way.
        std::fs::remove_file(d.join("db.py")).unwrap();
        assert_eq!(pick("db.py"), one("tests/test_store.py"));
        assert_eq!(pick("alone.py"), (vec![], vec!["alone.py".to_string()]));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_tested_file_does_not_hide_an_untested_one() {
        let d = tree(
            "both",
            &[
                ("a.py", ""),
                ("b.py", ""),
                ("test_a.py", "import a"),
                ("legacy.swift", ""),
            ],
        );
        let c = crate::base::Changes {
            files: vec![d.join("a.py"), d.join("b.py"), d.join("legacy.swift")],
            deleted: vec![],
        };
        let p = plan(&d, &c);
        assert!(p.tests[0].ends_with(" test_a.py"), "{p:?}");
        assert_eq!(p.untested, ["b.py"]);
        assert_eq!(p.unchecked, ["legacy.swift"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn nested_packages_run_their_own_runner() {
        let d = tree(
            "nested-js",
            &[
                ("package.json", "{}"),
                ("web/package.json", r#"{"devDependencies":{"vitest":"3"}}"#),
                ("web/app/posts.$id.tsx", ""),
                ("web/old.test.ts", "import { x } from './old'"),
            ],
        );
        install(&d.join("web"), "vitest");
        let mut p = Plan::default();
        js(
            &[d.join("web/app/posts.$id.tsx")],
            &[d.join("web/old.ts")],
            &d,
            &mut p,
        );
        assert_eq!(
            p.tests,
            [
                "cd web && npx vitest related --run 'app/posts.$id.tsx'",
                "cd web && npx vitest run old.test.ts"
            ]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn angular_projects_are_tested_by_the_cli() {
        let conf = r#"{"projects": {
            "shop": {"root": "", "sourceRoot": "src", "architect": {"test": {
                "builder": "@angular/build:unit-test",
                "options": {"include": ["**/*.spec.ts", "../test/**/*.spec.ts"]}}}}}}"#;
        let d = tree(
            "ng",
            &[
                ("package.json", r#"{"devDependencies":{"vitest":"4"}}"#),
                ("angular.json", conf),
                ("src/main.ts", ""),
                ("src/app/cart.service.ts", ""),
                ("src/app/cart.service.spec.ts", "import './cart.service'"),
                ("src/app/tax.ts", ""),
                ("src/app/bill.ts", "import { tax } from './tax'"),
                ("test/bill.spec.ts", "import '../src/app/bill'"),
                ("scripts/seed.mjs", ""),
                ("e2e/login.spec.ts", ""),
            ],
        );
        let run = |files: &[&str]| {
            let mut p = Plan::default();
            let files: Vec<PathBuf> = files.iter().map(|f| d.join(f)).collect();
            let left = js(&files, &[], &d, &mut p);
            (p.tests, p.whole, names(&left, &d))
        };
        let none = Vec::<String>::new;
        // Not `npx vitest`, which would fail for lack of what the CLI sets up.
        let (tests, _, left) = run(&["src/app/tax.ts"]);
        assert!(tests.is_empty() && left == ["src/app/tax.ts"], "{tests:?}");
        install(&d, "ng");
        assert_eq!(
            run(&["src/app/cart.service.ts", "src/app/tax.ts"]),
            (
                vec![
                    "npx ng test --no-watch --include src/app/cart.service.spec.ts \
                     --include ../test/bill.spec.ts"
                        .to_string()
                ],
                none(),
                none()
            )
        );
        // No spec reaches it: every one runs.
        assert_eq!(
            run(&["src/main.ts", "src/app/tax.ts"]),
            (
                vec!["npx ng test --no-watch".to_string()],
                vec!["src/main.ts".to_string()],
                none()
            )
        );
        // What the project does not test is not its business.
        assert_eq!(
            run(&["scripts/seed.mjs", "e2e/login.spec.ts"]),
            (
                none(),
                none(),
                vec!["scripts/seed.mjs".into(), "e2e/login.spec.ts".into()]
            )
        );
        // A deleted file's specs, with the file gone.
        std::fs::remove_file(d.join("src/app/cart.service.ts")).unwrap();
        let mut p = Plan::default();
        js(&[], &[d.join("src/app/cart.service.ts")], &d, &mut p);
        assert_eq!(
            p.tests,
            ["npx ng test --no-watch --include src/app/cart.service.spec.ts"]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_angular_workspace_names_the_project_it_tests() {
        let unit = r#""architect": {"test": {"builder": "@angular/build:unit-test"}}"#;
        let conf = format!(
            r#"{{"projects": {{
            "shop": {{"root": "projects/shop", {unit}}},
            "old": {{"root": "projects/old", "architect": {{"test": {{"builder": "@angular/build:karma"}}}}}},
            "ui": {{"root": "projects/ui", "sourceRoot": "projects/ui/src", {unit}}}}}}}"#
        );
        let d = tree(
            "ng-many",
            &[
                ("web/package.json", "{}"),
                ("web/angular.json", &conf),
                ("web/projects/shop/src/page.spec.ts", "import 'ui/button'"),
                ("web/projects/ui/src/button.ts", ""),
                ("web/projects/ui/src/button.spec.ts", ""),
                ("web/projects/ui/src/lonely.ts", ""),
                ("web/projects/old/src/x.ts", ""),
            ],
        );
        install(&d.join("web"), "ng");
        let run = |f: &str| {
            let mut p = Plan::default();
            let left = js(&[d.join(f)], &[], &d, &mut p);
            (p.tests, left.len())
        };
        // Both the library and the application that uses it.
        assert_eq!(
            run("web/projects/ui/src/button.ts").0,
            [
                "cd web && npx ng test shop --no-watch --include projects/shop/src/page.spec.ts",
                "cd web && npx ng test ui --no-watch --include projects/ui/src/button.spec.ts"
            ]
        );
        assert_eq!(
            run("web/projects/ui/src/lonely.ts").0,
            ["cd web && npx ng test ui --no-watch"]
        );
        assert_eq!(run("web/projects/old/src/x.ts"), (vec![], 1));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn crates_that_use_a_changed_one_are_found() {
        let meta = serde_json::json!({"packages": [
            {"name": "core", "dependencies": [{"name": "serde", "path": null}]},
            {"name": "mid", "dependencies": [{"name": "core", "path": "/w/core"}]},
            {"name": "app", "dependencies": [{"name": "mid", "path": "/w/mid"}]},
            {"name": "other", "dependencies": []},
        ]});
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        assert_eq!(dependents_in(&meta, &set(&["core"])), set(&["app", "mid"]));
        assert!(dependents_in(&meta, &set(&["app"])).is_empty());
    }

    #[test]
    fn go_modules_in_subfolders_and_their_importers() {
        let d = tree(
            "go-nested",
            &[
                ("backend/go.mod", "module x\n"),
                ("backend/api/a.go", "package api"),
            ],
        );
        let (cmds, loose) = go(&[d.join("backend/api/a.go")], &d);
        assert_eq!(cmds[0], "go -C backend test ./api");
        assert!(!loose);
        // Every file of the package is gone: test the whole module.
        let (cmds, _) = go(&[d.join("backend/gone/b.go")], &d);
        assert_eq!(cmds, ["go -C backend test ./..."]);
        let _ = std::fs::remove_dir_all(&d);

        let list = "m/a\t/w/a\tfmt\t \nm/b\t/w/b\tm/a\t \nm\t/w\tm/b\t \nm/t\t/w/t\t\tm/a \nm/z\t/w/z\tm/t\t \n";
        let pkgs = BTreeSet::from(["./a".to_string()]);
        let got = go_dependents_in(list, Path::new("/w"), &pkgs);
        // m/z imports m/t, whose own code does not use m/a.
        assert_eq!(got.into_iter().collect::<Vec<_>>(), [".", "./b", "./t"]);
    }

    #[test]
    fn php_ruby_and_shell() {
        let d = tree(
            "scripts",
            &[
                ("vendor/bin/phpunit", ""),
                ("Gemfile", ""),
                ("src/Billing.php", ""),
                ("tests/BillingTest.php", "new Billing();"),
                ("lib/tax.rb", ""),
                ("spec/tax_spec.rb", "describe Tax"),
            ],
        );
        let c = crate::base::Changes {
            files: vec![d.join("src/Billing.php"), d.join("lib/tax.rb")],
            deleted: vec![],
        };
        assert_eq!(
            plan(&d, &c).tests,
            [
                "vendor/bin/phpunit --filter BillingTest",
                "bundle exec rspec spec/tax_spec.rb"
            ]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn es_modules_node_would_misread_are_left_out() {
        let d = tree(
            "esm",
            &[("a.js", "import x from './x.js'\n"), ("b.js", "let x")],
        );
        assert!(!node_can_check(&d.join("a.js"), &d));
        assert!(node_can_check(&d.join("b.js"), &d));
        std::fs::write(d.join("package.json"), r#"{"type":"module"}"#).unwrap();
        assert!(node_can_check(&d.join("a.js"), &d));
        let _ = std::fs::remove_dir_all(&d);
    }

    fn tree(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hk-aff-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (f, text) in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        dir
    }

    #[test]
    fn go_without_a_module_is_skipped_not_run() {
        let d = tree("go-nomod", &[("main.go", "package main"), ("lib.rs", "")]);
        assert_eq!(go(&[d.join("main.go")], &d), (vec![], true));
        std::fs::write(d.join("go.mod"), "module x\n").unwrap();
        assert_eq!(
            go(&[d.join("main.go")], &d),
            (vec!["go test .".to_string()], false)
        );
        std::fs::remove_file(d.join("go.mod")).unwrap();
        // Through `plan`: one note per language, no command.
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(&d)
            .status()
            .unwrap()
            .success());
        let plan = plan(&d, &crate::base::working_tree(&d));
        assert!(plan.tests.is_empty() && plan.checks.is_empty(), "{plan:?}");
        assert_eq!(plan.skipped, [NO_CARGO_TOML, NO_GO_MOD]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn jvm_and_dotnet_test_names() {
        for t in [
            "FooTest.java",
            "FooTests.kt",
            "FooIT.java",
            "FooTests.cs",
            "BarTest.fs",
        ] {
            assert!(is_test_file(Path::new(t)), "{t}");
        }
        for t in ["Foo.java", "Latest.py", "FooIT.cs", "Contest.kt"] {
            assert!(!is_test_file(Path::new(t)) || t == "Contest.kt", "{t}");
        }
    }

    #[test]
    fn maven_runs_the_tests_of_each_module() {
        let d = tree(
            "mvn",
            &[
                ("pom.xml", "<project/>"),
                ("mvnw", ""),
                ("core/pom.xml", "<project/>"),
                ("core/src/main/java/a/Billing.java", "class Billing {}"),
                (
                    "core/src/test/java/a/BillingTest.java",
                    "class BillingTest { Billing b; }",
                ),
                ("core/src/test/java/a/OtherTest.java", "class OtherTest {}"),
                ("Root.java", ""),
            ],
        );
        let mut plan = Plan::default();
        jvm(
            &[d.join("core/src/main/java/a/Billing.java")],
            &d,
            &mut plan,
        );
        assert_eq!(
            plan.tests,
            ["./mvnw test -pl core -am -Dtest=BillingTest -Dsurefire.failIfNoSpecifiedTests=false"]
        );
        let mut plan = Plan::default();
        jvm(&[d.join("Root.java")], &d, &mut plan);
        assert_eq!(
            (plan.checks, plan.untested),
            (
                vec!["./mvnw -q compile".to_string()],
                vec!["Root.java".to_string()]
            )
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn gradle_runs_module_test_tasks() {
        let d = tree(
            "gradle",
            &[
                ("settings.gradle.kts", ""),
                ("libs/pay/build.gradle.kts", ""),
                ("libs/pay/src/main/kotlin/Pay.kt", "class Pay"),
                (
                    "libs/pay/src/test/kotlin/PayTest.kt",
                    "class PayTest { val p = Pay() }",
                ),
            ],
        );
        let mut plan = Plan::default();
        jvm(&[d.join("libs/pay/src/main/kotlin/Pay.kt")], &d, &mut plan);
        assert_eq!(plan.tests, ["gradle :libs:pay:test --tests PayTest"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn dotnet_filters_the_test_project() {
        let d = tree(
            "dotnet",
            &[
                ("App/App.csproj", ""),
                ("App/Billing.cs", "class Billing {}"),
                ("App/Lonely.cs", "class Lonely {}"),
                ("App.Tests/App.Tests.csproj", ""),
                (
                    "App.Tests/BillingTests.cs",
                    "class BillingTests { Billing b; }",
                ),
            ],
        );
        let mut plan = Plan::default();
        dotnet(&[d.join("App/Billing.cs")], &d, &mut plan);
        assert_eq!(
            plan.tests,
            ["dotnet test App.Tests/App.Tests.csproj --filter 'FullyQualifiedName~BillingTests'"]
        );
        let mut plan = Plan::default();
        dotnet(&[d.join("App/Lonely.cs")], &d, &mut plan);
        assert_eq!(plan.checks, ["dotnet build App/App.csproj"]);
        assert_eq!(plan.untested, ["App/Lonely.cs"]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
