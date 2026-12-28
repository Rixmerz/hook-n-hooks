//! `hk find <what you want to do>`: search every skill, plugin and MCP
//! server the machine has, including those `hk prune` took out of this
//! project's listing, and say how to use the best matches here.
//!
//! The listing the model sees can stay short (unused skills listed by name
//! only, unused servers and plugins off) because this search gives the rest
//! back on demand:
//!
//! - Skills: names and descriptions from the newest `skill_listing`
//!   attachments across all projects (bundled skills have no file), plus the
//!   SKILL.md path when the skill has one, so it can be read directly.
//! - Skills of installed plugins that no listing shows, because the plugin
//!   is off: from their SKILL.md.
//! - Plugins: their manifest descriptions.
//! - MCP servers and claude.ai connectors: their names.
//!
//! Matching is overlap of word stems (accents dropped, cut to 5 letters),
//! rarer stems weighing more, a name match double. Descriptions are mostly
//! English and some Spanish: a query with words of both finds more.

use crate::prune_sources::{self as src, read_json};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub kind: &'static str,
    pub name: String,
    pub description: String,
    pub file: Option<PathBuf>,
}

/// `- name: description` lines of a skill listing.
pub fn parse_listing(content: &str, into: &mut BTreeMap<String, String>) {
    for line in content.lines() {
        let Some(rest) = line.strip_prefix("- ") else {
            continue;
        };
        let (name, desc) = match rest.split_once(": ") {
            Some((n, d)) => (n.trim(), d.trim()),
            None => (rest.trim().trim_end_matches(':'), ""),
        };
        if name.is_empty() || name.contains(' ') {
            continue;
        }
        let slot = into.entry(name.to_string()).or_default();
        if desc.len() > slot.len() {
            *slot = desc.to_string();
        }
    }
}

/// The newest `n` transcripts across every project.
fn newest_anywhere(n: usize) -> Vec<PathBuf> {
    let root = src::claude_dir().join("projects");
    let Ok(dirs) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = dirs
        .flatten()
        .flat_map(|d| crate::usage::newest_sessions(&d.path(), 2))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files.into_iter().take(n).map(|(_, p)| p).collect()
}

fn listed_skills() -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for f in newest_anywhere(12) {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        for line in text.lines().filter(|l| l.contains("\"skill_listing\"")) {
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                if let Some(c) = v["attachment"]["content"].as_str() {
                    parse_listing(c, &mut out);
                }
            }
        }
    }
    out
}

/// The skills in a plugin's folder, as `plugin:skill`, with their descriptions.
fn plugin_skills(plugin: &str, dir: &Path) -> Vec<(String, String)> {
    std::fs::read_dir(dir.join("skills"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let text = std::fs::read_to_string(e.path().join("SKILL.md")).ok()?;
            let name = e.file_name().to_string_lossy().into_owned();
            Some((format!("{plugin}:{name}"), description(&text)))
        })
        .collect()
}

/// The `description` of a SKILL.md's front matter, on one line. A block
/// (`description: >`) goes on in the indented lines after it.
fn description(skill_md: &str) -> String {
    let mut front = skill_md
        .lines()
        .skip(1)
        .take_while(|l| l.trim() != "---")
        .skip_while(|l| !l.starts_with("description:"));
    let first = front.next().unwrap_or("");
    let first = first.trim_start_matches("description:").trim();
    let mut out = match first {
        ">" | "|" | ">-" | "|-" => String::new(),
        f => f.trim_matches(['"', '\'']).to_string(),
    };
    for l in front.take_while(|l| l.starts_with([' ', '\t'])) {
        out.push(' ');
        out.push_str(l.trim());
    }
    out.trim().to_string()
}

/// Where a skill's SKILL.md lives, if it has one.
fn skill_file(name: &str, plugin_dirs: &BTreeMap<String, PathBuf>) -> Option<PathBuf> {
    let skills = src::claude_dir().join("skills");
    let (prefix, short) = name.split_once(':').unwrap_or(("", name));
    let mut candidates = vec![skills.join(short).join("SKILL.md")];
    if let Some(dir) = plugin_dirs.get(prefix) {
        candidates.push(dir.join("skills").join(short).join("SKILL.md"));
    }
    if let Ok(rd) = std::fs::read_dir(skills.join("synced")) {
        candidates.extend(rd.flatten().map(|d| d.path().join(short).join("SKILL.md")));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Every skill, plugin and MCP server known on this machine.
pub fn catalog(project: &Path) -> Vec<Entry> {
    let installed = src::installed_plugins();
    let plugin_dirs: BTreeMap<String, PathBuf> = installed
        .iter()
        .map(|(name, (_, dir))| (name.clone(), dir.clone()))
        .collect();
    let mut out: Vec<Entry> = Vec::new();
    let mut seen_desc: BTreeSet<String> = BTreeSet::new();
    // Namespaced names first, so `p:x` wins over a stale bare `x` that an
    // older listing showed with the same description.
    let mut listed = listed_skills();
    for (name, (_, dir)) in &installed {
        for (skill, description) in plugin_skills(name, dir) {
            listed.entry(skill).or_insert(description);
        }
    }
    let mut skills: Vec<(String, String)> = listed.into_iter().collect();
    skills.sort_by_key(|(n, _)| !n.contains(':'));
    for (name, description) in skills {
        if !description.is_empty() && !seen_desc.insert(description.clone()) {
            continue;
        }
        out.push(Entry {
            kind: "skill",
            file: skill_file(&name, &plugin_dirs),
            name,
            description,
        });
    }
    for (name, (id, dir)) in &installed {
        let manifest = read_json(&dir.join(".claude-plugin").join("plugin.json"));
        let description = manifest
            .as_ref()
            .and_then(|m| m["description"].as_str())
            .unwrap_or("")
            .to_string();
        out.push(Entry {
            kind: "plugin",
            name: format!("{id} ({name})"),
            description,
            file: None,
        });
    }
    let cfg = read_json(&src::claude_json()).unwrap_or(Value::Null);
    for s in src::mcp_servers(&cfg, &src::project_key(project)) {
        out.push(Entry {
            kind: "mcp",
            name: s,
            description: String::new(),
            file: None,
        });
    }
    out
}

/// Lowercase, accents dropped, so "rúbrica" and "rubric" can meet.
fn fold(c: char) -> char {
    match c {
        'á' | 'à' | 'ä' | 'â' => 'a',
        'é' | 'è' | 'ë' | 'ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' => 'o',
        'ú' | 'ù' | 'ü' | 'û' => 'u',
        'ñ' => 'n',
        c => c,
    }
}

/// Common Spanish and English words: they match half the descriptions and
/// would make every prompt look like a request for some skill.
const STOP: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "into", "when", "use", "your", "you",
    "are", "una", "uno", "unos", "las", "los", "del", "con", "por", "para", "que", "como", "esta",
    "este", "pero", "mas", "hay", "hace", "hacer", "haz", "todo", "toda", "sus", "son", "algo",
    "cosas", "otra", "otras", "otro", "otros", "debe", "puede", "podem", "quier", "sobre", "cuand",
    "donde", // Generic task verbs: every coding request has one.
    "arreg", "corri", "mejor", "optim", "agreg", "cambi", "crea", "crear", "usar", "bug", "fix",
    "error", "falla", "make", "build", "add", "change", "improv",
];

/// Word stems: folded, longer than 2 characters, cut to 5 so "charts" and
/// "chart", "evaluaciones" and "evaluar" meet. Crude, but language-free.
fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .chars()
        .map(fold)
        .collect::<String>()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 2)
        .map(|w| w.chars().take(5).collect::<String>())
        .filter(|w| !STOP.contains(&w.as_str()))
        .collect()
}

/// Rank `entries` for `query`; returns the best `top` with their scores.
pub fn rank<'a>(entries: &'a [Entry], query: &str, top: usize) -> Vec<(f64, &'a Entry)> {
    let terms: BTreeSet<String> = words(query).into_iter().collect();
    let docs: Vec<(BTreeSet<String>, BTreeSet<String>)> = entries
        .iter()
        .map(|e| {
            (
                words(&e.name).into_iter().collect(),
                words(&e.description).into_iter().collect(),
            )
        })
        .collect();
    let n = docs.len().max(1) as f64;
    let idf = |t: &String| {
        let df = docs
            .iter()
            .filter(|(a, b)| a.contains(t) || b.contains(t))
            .count() as f64;
        (n / (1.0 + df)).ln().max(0.1)
    };
    let weights: BTreeMap<&String, f64> = terms.iter().map(|t| (t, idf(t))).collect();
    let mut scored: Vec<(f64, &Entry)> = entries
        .iter()
        .zip(&docs)
        .map(|(e, (name, desc))| {
            let score: f64 = weights
                .iter()
                .map(|(t, w)| {
                    if name.contains(*t) {
                        w * 2.0
                    } else if desc.contains(*t) {
                        *w
                    } else {
                        0.0
                    }
                })
                .sum();
            (score, e)
        })
        .filter(|(s, _)| *s > 0.0)
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.truncate(top);
    scored
}

/// How to use `e` in `project`, given what hk prune switched off there.
fn how(e: &Entry, project: &Path) -> String {
    let local =
        read_json(&project.join(".claude").join("settings.local.json")).unwrap_or(Value::Null);
    match e.kind {
        "skill" => {
            let state = local["skillOverrides"][&e.name].as_str().unwrap_or("on");
            let read = e
                .file
                .as_ref()
                .map(|f| format!("; or read {}", f.display()))
                .unwrap_or_default();
            let plugin = e.name.split_once(':').and_then(|(p, _)| {
                let (id, _) = src::installed_plugins().remove(p)?;
                (local["enabledPlugins"][&id] == Value::Bool(false)).then_some(id)
            });
            if let Some(id) = plugin {
                return format!(
                    "its plugin is off here: /plugin enable {id}, then a new session{read}"
                );
            }
            match state {
                "off" | "user-invocable-only" => {
                    format!("hidden here: ask the user to run /{}{read}", e.name)
                }
                _ => format!("Skill tool \"{}\"{read}", e.name),
            }
        }
        "plugin" => {
            let id = e.name.split(' ').next().unwrap_or(&e.name);
            if local["enabledPlugins"][id] == Value::Bool(false) {
                format!("off here: `hk prune --restore` or /plugin enable {id}, then a new session")
            } else {
                "on".to_string()
            }
        }
        _ => {
            let cfg = read_json(&src::claude_json()).unwrap_or(Value::Null);
            let key = src::project_key(project);
            let off = src::names(cfg["projects"][&key].get("disabledMcpServers")).contains(&e.name);
            if off {
                format!("off here: /mcp enable {}, then a new session", e.name)
            } else {
                "on: its tools load through ToolSearch".to_string()
            }
        }
    }
}

/// The best `top` entries for `query`: by meaning when the local embedding
/// model answers, else by word overlap.
fn best<'a>(entries: &'a [Entry], query: &str, top: usize) -> Vec<(f64, &'a Entry)> {
    let model = crate::semantic::model();
    if let Some(r) =
        crate::semantic::index(&model, entries).and_then(|idx| crate::semantic::rank(&idx, query))
    {
        return r
            .into_iter()
            .take(top)
            .map(|(i, c, _)| (f64::from(c), &entries[i]))
            .collect();
    }
    rank(entries, query, top)
}

pub fn render(project: &Path, query: &str, top: usize) -> String {
    let entries = catalog(project);
    let ranked = best(&entries, query, top);
    if ranked.is_empty() {
        return format!("No skill, plugin or MCP server matches \"{query}\".");
    }
    let mut out = String::new();
    for (_, e) in ranked {
        let desc: String = e.description.chars().take(220).collect();
        out.push_str(&format!("{} {}: {}\n", e.kind, e.name, how(e, project)));
        if !desc.is_empty() {
            out.push_str(&format!("  {desc}\n"));
        }
    }
    out
}

/// A short hint for a prompt, for the UserPromptSubmit hook: up to three
/// skills, plugins or MCP servers that clearly match it, or None. Kept small
/// on purpose: it is paid on every prompt that triggers it.
fn reindex_detached(project: &Path) {
    use std::process::{Command, Stdio};
    // A rebuild takes ~30 s; prompts sent meanwhile must not start more.
    let mark = crate::paths::data_dir().join("reindex.started");
    let busy = std::fs::metadata(&mark)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().is_ok_and(|e| e.as_secs() < 180));
    if busy || std::fs::write(&mark, b"").is_err() {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        // Null stdio: Claude Code waits for the hook's pipes to close.
        let _ = Command::new(exe)
            .args(["find", "reindex"])
            .current_dir(project)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

pub fn suggest(project: &Path, prompt: &str) -> Option<String> {
    let p = prompt.trim();
    if p.starts_with('<') || p.starts_with('/') || p.split_whitespace().count() < 4 {
        return None;
    }
    let entries = catalog(project);
    // Rebuilding embeds every skill and takes far longer than the prompt
    // hook's 10 s timeout, so the hook only reads the saved index; a stale or
    // missing one is rebuilt by a detached `hk find` and used from next prompt.
    let (idx, fresh) = crate::semantic::saved(&crate::semantic::model(), &entries)
        .map_or((None, false), |(i, f)| (Some(i), f));
    if !fresh {
        reindex_detached(project);
    }
    let idx = idx?;
    if idx.len() != entries.len() {
        return None; // positions would not line up with this catalog
    }
    let ranked = crate::semantic::rank(&idx, p)?;
    let mut by_z = ranked.clone();
    by_z.sort_by(|a, b| b.2.total_cmp(&a.2));
    if std::env::var_os("HK_SUGGEST_DEBUG").is_some() {
        for (i, c, z) in by_z.iter().take(3) {
            eprintln!(
                "z={z:.2} cos={c:.3} thr={:.2} {}",
                idx.threshold(),
                idx.name(*i)
            );
        }
    }
    let lines: Vec<String> = by_z
        .into_iter()
        .take(2)
        .filter(|(_, _, z)| *z > idx.threshold())
        .map(|(i, _, _)| {
            let e = &entries[i];
            let desc: String = e.description.chars().take(90).collect();
            let how = how(e, project);
            let how = how.split("; or read").next().unwrap_or(&how);
            format!("- {} {}: {how} ({desc})", e.kind, e.name)
        })
        .collect();
    (!lines.is_empty()).then(|| {
        format!(
            "hk find: these may fit this request; use one only if it does (`hk find <words>` for more):\n{}",
            lines.join("\n")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_description_on_one_line_or_in_a_block() {
        assert_eq!(
            description("---\nname: a\ndescription: \"Ship it\"\n---\nx"),
            "Ship it"
        );
        assert_eq!(
            description("---\ndescription: >\n  Ship it\n  now\nname: a\n---\n  body"),
            "Ship it now"
        );
        assert_eq!(description("no front matter"), "");
    }

    #[test]
    fn parses_listing_lines_and_keeps_the_longest_description() {
        let mut m = BTreeMap::new();
        parse_listing(
            "- chart-maker: Draw charts from rows\n- pa:guide\n- chart-maker: short",
            &mut m,
        );
        assert_eq!(m["chart-maker"], "Draw charts from rows");
        assert_eq!(m["pa:guide"], "");
    }

    #[test]
    fn ranks_name_matches_above_description_matches() {
        let e = |name: &str, d: &str| Entry {
            kind: "skill",
            name: name.into(),
            description: d.into(),
            file: None,
        };
        assert!(words("arregla el bug").is_empty());
        let entries = vec![
            e("slides-maker", "make a deck"),
            e("chart-maker", "draw charts and slides"),
            e("other", "nothing related"),
        ];
        let got = rank(&entries, "build slides", 5);
        assert_eq!(words("Rúbricas"), vec!["rubri"]);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].1.name, "slides-maker");
    }
}
