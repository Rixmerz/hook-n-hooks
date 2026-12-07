//! Stack auto-detection from manifest files, and the build/test/lint
//! commands each stack resolves to.

use serde_json::Value;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stack {
    pub name: &'static str,
    pub manifest: &'static str,
    pub build: Option<String>,
    pub test: Option<String>,
    pub lint: Option<String>,
    /// What starts the app, only when the manifest makes it certain.
    pub run: Option<String>,
}

pub fn detect(dir: &Path) -> Vec<Stack> {
    let mut out = Vec::new();
    if dir.join("Cargo.toml").is_file() {
        out.push(Stack {
            name: "rust",
            manifest: "Cargo.toml",
            build: Some("cargo build".into()),
            test: Some("cargo test".into()),
            lint: Some("cargo clippy".into()),
            run: cargo_run(dir),
        });
    }
    if let Some(s) = node(dir) {
        out.push(s);
    }
    if let Some(s) = deno(dir) {
        out.push(s);
    }
    if dir.join("pyproject.toml").is_file() {
        let py = std::fs::read_to_string(dir.join("pyproject.toml")).unwrap_or_default();
        let runner = if dir.join("uv.lock").is_file() {
            "uv run "
        } else if dir.join("poetry.lock").is_file() {
            "poetry run "
        } else {
            ""
        };
        out.push(Stack {
            name: "python",
            manifest: "pyproject.toml",
            build: None,
            test: Some(format!("{runner}pytest")),
            lint: py
                .contains("[tool.ruff")
                .then(|| format!("{runner}ruff check")),
            run: dir
                .join("manage.py")
                .is_file()
                .then(|| format!("{runner}python manage.py runserver")),
        });
    }
    if dir.join("go.mod").is_file() {
        out.push(Stack {
            name: "go",
            manifest: "go.mod",
            build: Some("go build ./...".into()),
            test: Some("go test ./...".into()),
            lint: Some("go vet ./...".into()),
            run: None,
        });
    }
    out
}

/// `cargo run` when the root package has a binary to run: a `src/main.rs`
/// or a `[[bin]]`. A virtual workspace root or a library has none.
fn cargo_run(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    let table: toml::Table = text.parse().ok()?;
    table.get("package")?.as_table()?;
    let has_bin = table
        .get("bin")
        .and_then(|b| b.as_array())
        .is_some_and(|b| !b.is_empty());
    (has_bin || dir.join("src/main.rs").is_file()).then(|| "cargo run".to_string())
}

fn node(dir: &Path) -> Option<Stack> {
    let s = std::fs::read_to_string(dir.join("package.json")).ok()?;
    let pkg: Value = serde_json::from_str(&s).unwrap_or(Value::Null);
    let pm = if dir.join("pnpm-lock.yaml").is_file() {
        "pnpm"
    } else if dir.join("bun.lockb").is_file() || dir.join("bun.lock").is_file() {
        "bun"
    } else if dir.join("yarn.lock").is_file() {
        "yarn"
    } else {
        "npm"
    };
    let script = |name: &str| -> Option<String> {
        pkg.get("scripts")?.get(name)?.as_str()?;
        Some(if name == "test" && pm != "bun" {
            format!("{pm} test")
        } else {
            format!("{pm} run {name}")
        })
    };
    let ts = dir.join("tsconfig.json").is_file();
    Some(Stack {
        name: if ts { "node+typescript" } else { "node" },
        manifest: "package.json",
        build: script("build").or_else(|| ts.then(|| "npx tsc --noEmit".into())),
        test: script("test"),
        lint: script("lint"),
        run: script("dev").or_else(|| script("start")),
    })
}

fn deno(dir: &Path) -> Option<Stack> {
    let manifest = ["deno.json", "deno.jsonc"]
        .into_iter()
        .find(|m| dir.join(m).is_file())?;
    let s = std::fs::read_to_string(dir.join(manifest)).unwrap_or_default();
    let cfg: Value = serde_json::from_str(&s).unwrap_or(Value::Null);
    let task = |name: &str| -> Option<String> {
        cfg.get("tasks")?.get(name)?;
        Some(format!("deno task {name}"))
    };
    Some(Stack {
        name: "deno",
        manifest: if manifest == "deno.json" {
            "deno.json"
        } else {
            "deno.jsonc"
        },
        build: task("build").or_else(|| Some("deno check .".into())),
        test: task("test").or_else(|| Some("deno test".into())),
        lint: task("lint").or_else(|| Some("deno lint".into())),
        run: task("dev"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hk-stack-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (f, text) in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        dir
    }

    fn run_of(dir: &Path) -> Option<String> {
        let r = detect(dir).first().and_then(|s| s.run.clone());
        let _ = std::fs::remove_dir_all(dir);
        r
    }

    #[test]
    fn node_prefers_dev_then_start_with_the_projects_manager() {
        let both = r#"{"scripts":{"dev":"vite","start":"node ."}}"#;
        let d = project("n1", &[("package.json", both), ("pnpm-lock.yaml", "")]);
        assert_eq!(run_of(&d).as_deref(), Some("pnpm run dev"));
        let start = r#"{"scripts":{"start":"node ."}}"#;
        let d = project("n2", &[("package.json", start)]);
        assert_eq!(run_of(&d).as_deref(), Some("npm run start"));
        let none = r#"{"scripts":{"test":"jest"}}"#;
        let d = project("n3", &[("package.json", none)]);
        assert_eq!(run_of(&d), None);
    }

    #[test]
    fn cargo_runs_only_a_root_package_with_a_binary() {
        let pkg = "[package]\nname = \"a\"\n";
        let d = project("c1", &[("Cargo.toml", pkg), ("src/main.rs", "fn main(){}")]);
        assert_eq!(run_of(&d).as_deref(), Some("cargo run"));
        let d = project("c2", &[("Cargo.toml", pkg), ("src/lib.rs", "")]);
        assert_eq!(run_of(&d), None);
        let bin = "[package]\nname = \"a\"\n[[bin]]\nname = \"x\"\npath = \"tools/x.rs\"\n";
        let d = project("c3", &[("Cargo.toml", bin)]);
        assert_eq!(run_of(&d).as_deref(), Some("cargo run"));
        let ws = "[workspace]\nmembers = [\"crates/a\"]\n";
        let d = project("c4", &[("Cargo.toml", ws), ("src/main.rs", "fn main(){}")]);
        assert_eq!(run_of(&d), None);
    }

    #[test]
    fn django_and_deno() {
        let d = project("d1", &[("pyproject.toml", ""), ("manage.py", "")]);
        assert_eq!(run_of(&d).as_deref(), Some("python manage.py runserver"));
        let d = project("d2", &[("pyproject.toml", "")]);
        assert_eq!(run_of(&d), None);
        let d = project(
            "d3",
            &[("deno.json", r#"{"tasks":{"dev":"deno run -A main.ts"}}"#)],
        );
        assert_eq!(run_of(&d).as_deref(), Some("deno task dev"));
        let d = project("d4", &[("deno.json", r#"{"tasks":{"build":"x"}}"#)]);
        assert_eq!(run_of(&d), None);
    }
}
