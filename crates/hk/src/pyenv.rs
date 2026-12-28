//! Tells a Python environment without the project's dependencies apart from
//! code that fails.
//!
//! In both, pytest stops at an import. It is the environment only when every
//! error is a missing module that the project itself declares: a module the
//! change made up, renamed or forgot to declare is still a failure.

use std::collections::BTreeSet;
use std::path::Path;

/// The declared dependencies `output` (of a failed pytest) misses, when there
/// is nothing else wrong in it.
pub fn missing(root: &Path, output: &str) -> Option<String> {
    // The summary may leave errors out; the full log has them all.
    let log = output
        .lines()
        .find_map(|l| l.strip_prefix("[hk] log: "))
        .and_then(|p| std::fs::read_to_string(p).ok());
    let modules = missing_modules(log.as_deref().unwrap_or(output))?;
    let declared = declared(root);
    let ours = |m: &str| {
        [root.to_path_buf(), root.join("src")]
            .iter()
            .any(|d| d.join(m).is_dir() || d.join(format!("{m}.py")).is_file())
    };
    modules
        .iter()
        .all(|m| declared.contains(&normal(m)) && !ours(m))
        .then(|| modules.into_iter().collect::<Vec<_>>().join("`, `"))
}

/// The modules pytest could not find, if that is all its error lines say and
/// no test ran.
fn missing_modules(log: &str) -> Option<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for l in log.lines() {
        if l.starts_with("FAILED ") {
            return None;
        }
        let Some(e) = l.strip_prefix("E  ") else {
            continue;
        };
        let name = e
            .trim()
            .strip_prefix("ModuleNotFoundError: No module named '")?
            .strip_suffix('\'')?;
        out.insert(name.to_string());
    }
    (!out.is_empty()).then_some(out)
}

/// Package names compare without case and with `-`, `_` and `.` alike.
fn normal(name: &str) -> String {
    name.to_ascii_lowercase().replace(['_', '.'], "-")
}

/// The name in front of a requirement: `uvicorn[standard]>=0.30 ; ...`.
fn requirement(line: &str) -> Option<String> {
    let line = line.trim();
    let end = line
        .find(|c: char| !(c.is_ascii_alphanumeric() || "-_.".contains(c)))
        .unwrap_or(line.len());
    (end > 0 && !line.starts_with('-')).then(|| normal(&line[..end]))
}

/// The dependencies named in the root's `pyproject.toml` and
/// `requirements*.txt`.
fn declared(root: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(t) = std::fs::read_to_string(root.join("pyproject.toml"))
        .ok()
        .and_then(|s| s.parse::<toml::Table>().ok())
    {
        from_pyproject(&toml::Value::Table(t), &mut out);
    }
    for e in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("requirements") && name.ends_with(".txt") {
            let text = std::fs::read_to_string(e.path()).unwrap_or_default();
            out.extend(text.lines().filter_map(requirement));
        }
    }
    out
}

fn from_pyproject(t: &toml::Value, out: &mut BTreeSet<String>) {
    let at = |path: &[&str]| path.iter().try_fold(t, |v, k| v.get(k));
    let mut lists: Vec<&toml::Value> = at(&["project", "dependencies"]).into_iter().collect();
    for groups in [
        &["project", "optional-dependencies"][..],
        &["dependency-groups"],
    ] {
        if let Some(g) = at(groups).and_then(|v| v.as_table()) {
            lists.extend(g.values());
        }
    }
    out.extend(
        lists
            .iter()
            .filter_map(|l| l.as_array())
            .flatten()
            .filter_map(|v| v.as_str())
            .filter_map(requirement),
    );
    let mut tables: Vec<&toml::Value> = ["dependencies", "dev-dependencies"]
        .iter()
        .filter_map(|k| at(&["tool", "poetry", k]))
        .collect();
    if let Some(g) = at(&["tool", "poetry", "group"]).and_then(|v| v.as_table()) {
        tables.extend(g.values().filter_map(|v| v.get("dependencies")));
    }
    out.extend(
        tables
            .iter()
            .filter_map(|v| v.as_table())
            .flat_map(|t| t.keys().map(|k| normal(k))),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_missing_modules_and_nothing_else() {
        let one = "a.py:1: in <module>\nE   ModuleNotFoundError: No module named 'fastapi'\n";
        assert_eq!(missing_modules(one).unwrap().len(), 1);
        assert_eq!(missing_modules("no error lines"), None);
        for more in [
            "E   SyntaxError: invalid syntax",
            "FAILED tests/a.py::b - assert 1 == 2",
            "E   ModuleNotFoundError: No module named 'a.b'; 'a' is not a package",
        ] {
            assert_eq!(missing_modules(&format!("{one}{more}\n")), None, "{more}");
        }
    }

    #[test]
    fn dependencies_are_read_from_every_kind_of_manifest() {
        let t: toml::Table = "[project]\nname = \"mine\"\ndependencies = [\"Rich_Text>=1\"]\n\
            [project.optional-dependencies]\nx = [\"uvicorn[standard]\"]\n\
            [dependency-groups]\ndev = [\"pytest\", {include-group = \"x\"}]\n\
            [tool.poetry.dependencies]\nhttpx = \"*\"\n\
            [tool.poetry.group.test.dependencies]\nrespx = \"*\"\n"
            .parse()
            .unwrap();
        let mut out = BTreeSet::new();
        from_pyproject(&toml::Value::Table(t), &mut out);
        let got: Vec<&str> = out.iter().map(String::as_str).collect();
        assert_eq!(got, ["httpx", "pytest", "respx", "rich-text", "uvicorn"]);
        assert_eq!(requirement("fastapi==0.1  # api"), Some("fastapi".into()));
        assert_eq!(requirement("-r base.txt"), None);
        assert_eq!(requirement("# note"), None);
    }
}
