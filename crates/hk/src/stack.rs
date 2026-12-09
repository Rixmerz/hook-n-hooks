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
    out.extend(maven(dir));
    out.extend(gradle(dir));
    out.extend(dotnet(dir));
    out
}

/// `java`, or `kotlin` when the build names the Kotlin plugin or the
/// sources live under `src/main/kotlin`.
fn jvm_name(build: &str, dir: &Path) -> &'static str {
    if build.contains("kotlin") || dir.join("src/main/kotlin").is_dir() {
        "kotlin"
    } else {
        "java"
    }
}

/// The wrapper the project ships (`./mvnw`, `./gradlew`), else the tool.
pub(crate) fn wrapper(dir: &Path, script: &str, tool: &str) -> String {
    if dir.join(script).is_file() {
        format!("./{script}")
    } else {
        tool.to_string()
    }
}

fn maven(dir: &Path) -> Option<Stack> {
    let pom = std::fs::read_to_string(dir.join("pom.xml")).ok()?;
    let mvn = wrapper(dir, "mvnw", "mvn");
    Some(Stack {
        name: jvm_name(&pom, dir),
        manifest: "pom.xml",
        build: Some(format!("{mvn} -q compile")),
        test: Some(format!("{mvn} test")),
        lint: None,
        run: pom
            .contains("spring-boot-maven-plugin")
            .then(|| format!("{mvn} spring-boot:run")),
    })
}

fn gradle(dir: &Path) -> Option<Stack> {
    let (manifest, text) = [
        "build.gradle.kts",
        "build.gradle",
        "settings.gradle.kts",
        "settings.gradle",
    ]
    .into_iter()
    .find_map(|m| Some((m, std::fs::read_to_string(dir.join(m)).ok()?)))?;
    let g = wrapper(dir, "gradlew", "gradle");
    let run = if text.contains("org.springframework.boot") {
        Some(format!("{g} bootRun"))
    } else if text.contains("application") {
        Some(format!("{g} run"))
    } else {
        None
    };
    Some(Stack {
        name: jvm_name(&text, dir),
        manifest,
        build: Some(format!("{g} assemble")),
        test: Some(format!("{g} test")),
        lint: None,
        run,
    })
}

/// A solution or project file at the root. `dotnet build` and `dotnet test`
/// refuse a folder with more than one, so then none is assumed.
fn dotnet(dir: &Path) -> Option<Stack> {
    let found: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| {
            [".sln", ".slnx", ".csproj", ".fsproj"]
                .iter()
                .any(|x| n.ends_with(x))
        })
        .collect();
    let sln = found.iter().filter(|n| n.contains(".sln")).count();
    let proj = found.len() - sln;
    if sln > 1 || (sln == 0 && proj != 1) {
        return None;
    }
    let is_proj = sln == 0;
    Some(Stack {
        name: "dotnet",
        manifest: if is_proj { "*.csproj" } else { "*.sln" },
        build: Some("dotnet build".into()),
        test: Some("dotnet test".into()),
        lint: Some("dotnet format --verify-no-changes".into()),
        run: is_proj.then(|| "dotnet run".into()),
    })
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

    fn first(dir: &Path) -> Option<Stack> {
        let s = detect(dir).into_iter().next();
        let _ = std::fs::remove_dir_all(dir);
        s
    }

    #[test]
    fn maven_uses_the_wrapper_and_spring_boot() {
        let pom = "<project><build><plugin>spring-boot-maven-plugin</plugin></build></project>";
        let s = first(&project("m1", &[("pom.xml", pom), ("mvnw", "")])).unwrap();
        assert_eq!((s.name, s.test.as_deref()), ("java", Some("./mvnw test")));
        assert_eq!(s.run.as_deref(), Some("./mvnw spring-boot:run"));
        let s = first(&project(
            "m2",
            &[("pom.xml", "<project/>"), ("src/main/kotlin/A.kt", "")],
        ))
        .unwrap();
        assert_eq!(
            (s.name, s.build.as_deref(), s.run),
            ("kotlin", Some("mvn -q compile"), None)
        );
    }

    #[test]
    fn gradle_kotlin_dsl_and_application() {
        let kts = "plugins { kotlin(\"jvm\"); application }";
        let s = first(&project(
            "g1",
            &[("build.gradle.kts", kts), ("gradlew", "")],
        ))
        .unwrap();
        assert_eq!((s.name, s.manifest), ("kotlin", "build.gradle.kts"));
        assert_eq!(s.test.as_deref(), Some("./gradlew test"));
        assert_eq!(s.run.as_deref(), Some("./gradlew run"));
        let groovy = "plugins { id 'org.springframework.boot' version '3.3.0'; id 'java' }";
        let s = first(&project("g2", &[("build.gradle", groovy)])).unwrap();
        assert_eq!((s.name, s.run.as_deref()), ("java", Some("gradle bootRun")));
    }

    #[test]
    fn dotnet_needs_exactly_one_entry_point() {
        let s = first(&project("dn1", &[("App.csproj", "<Project/>")])).unwrap();
        assert_eq!((s.name, s.run.as_deref()), ("dotnet", Some("dotnet run")));
        let s = first(&project("dn2", &[("All.sln", ""), ("App.csproj", "")])).unwrap();
        assert_eq!((s.manifest, s.run), ("*.sln", None));
        assert!(first(&project("dn3", &[("A.csproj", ""), ("B.csproj", "")])).is_none());
    }
}
