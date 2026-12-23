//! Mirror the user's own Bash permission rules for the original command.
//!
//! Claude Code evaluates permission rules against the command a PreToolUse
//! hook returns, not the original one. Verified end to end: with
//! `--allowedTools 'Bash(cargo test:*)'`, the rewritten
//! `'/…/hk' run … -- cargo test` is not allowed and asks for approval. A deny
//! rule such as `Bash(npm install:*)` would equally stop matching after the
//! rewrite. So, before rewriting, hk checks the *original* command against
//! the rules in the user's settings files:
//!
//! - matches a `deny` or `ask` rule: do not rewrite (the rule keeps working);
//! - matches an `allow` rule: rewrite and return `permissionDecision: allow`,
//!   which only restates a decision the user already made;
//! - matches nothing: see `Rewrite::unapproved` in the config.
//!
//! Matching is deliberately stricter than Claude Code's: when in doubt a rule
//! does not match "allow".
//!
//! Which rules count:
//!
//! - user settings (`$CLAUDE_CONFIG_DIR` or `~/.claude`) and managed settings:
//!   always;
//! - project settings: `deny` and `ask` always, `allow` only in a folder the
//!   person trusted (see [`crate::trust`]), as Claude Code itself does;
//! - the command line (`--disallowedTools`, `--settings`): hooks are not told
//!   about it, so it is read from the arguments of the `claude` process above
//!   hk. Only its `deny` and `ask` rules are used. When a `--settings` value
//!   cannot be read, hk leaves every command alone.

use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone)]
pub struct Rules {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub ask: Vec<String>,
    /// Some rules exist that hk could not read: say nothing about any command.
    pub hidden: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Deny,
    Ask,
    Allow(String),
    Unknown,
}

/// Every rule that applies to a session working in `cwd`.
pub fn effective(cwd: &Path) -> Rules {
    let project = std::env::var_os("CLAUDE_PROJECT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.to_path_buf());
    let mut r = from_files(
        &crate::prune_sources::claude_dir().join("settings.json"),
        &project,
        crate::trust::trusted(&project),
        &managed_files(),
    );
    r.add_command_line(&claude_arguments());
    r
}

fn from_files(user: &Path, project: &Path, trusted: bool, managed: &[PathBuf]) -> Rules {
    let mut r = Rules::default();
    r.add_file(user, true);
    for f in ["settings.json", "settings.local.json"] {
        r.add_file(&project.join(".claude").join(f), trusted);
    }
    let mut only_managed = false;
    let mut m = Rules::default();
    for f in managed {
        if let Some(v) = read_json(f) {
            only_managed |= v["allowManagedPermissionRulesOnly"].as_bool() == Some(true);
            m.add(&v, true);
        }
    }
    if only_managed {
        // The organisation's rules are the only ones that allow anything.
        // The others' deny and ask rules are kept: they only make hk stand back.
        r.allow.clear();
    }
    r.allow.extend(m.allow);
    r.deny.extend(m.deny);
    r.ask.extend(m.ask);
    r
}

/// Managed settings: `managed-settings.json` and `managed-settings.d/*.json`
/// in the system folder of each OS.
fn managed_files() -> Vec<PathBuf> {
    let dir = Path::new(if cfg!(target_os = "macos") {
        "/Library/Application Support/ClaudeCode"
    } else if cfg!(windows) {
        r"C:\Program Files\ClaudeCode"
    } else {
        "/etc/claude-code"
    });
    let mut files = vec![dir.join("managed-settings.json")];
    if let Ok(rd) = std::fs::read_dir(dir.join("managed-settings.d")) {
        files.extend(rd.flatten().map(|e| e.path()));
    }
    files
}

fn read_json(f: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(f).ok()?).ok()
}

/// The arguments of each process above this one, nearest first, joined with
/// spaces: `ps` does not say where one ends, and none of what is looked for
/// depends on it.
fn claude_arguments() -> Vec<String> {
    let mut found = Vec::new();
    let mut pid = std::process::id();
    let table = if cfg!(any(target_os = "linux", windows)) {
        Vec::new()
    } else {
        ps_table()
    };
    for _ in 0..16 {
        let Some((parent, args)) = process(pid, &table) else {
            break;
        };
        found.push(args);
        if parent <= 1 {
            break;
        }
        pid = parent;
    }
    found
}

/// Parent and arguments of `pid`.
fn process(pid: u32, table: &[(u32, u32, String)]) -> Option<(u32, String)> {
    #[cfg(windows)]
    if let Some((parent, line)) = windows::process(pid) {
        return Some((parent, split_windows(&line).join(" ")));
    }
    if cfg!(target_os = "linux") {
        // `pid (name) state ppid ...`: the name may hold spaces and brackets.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let ppid = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?;
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let args = String::from_utf8_lossy(&raw).replace('\0', " ");
        return Some((ppid.parse().ok()?, args));
    }
    table
        .iter()
        .find(|(p, _, _)| *p == pid)
        .map(|(_, parent, args)| (*parent, args.clone()))
}

/// The arguments in a Windows command line, which is one string there: quotes
/// group, `\"` is a quote, and backslashes count only before one.
#[cfg_attr(not(windows), allow(dead_code))]
fn split_windows(line: &str) -> Vec<String> {
    let (mut args, mut arg) = (Vec::new(), String::new());
    let (mut quoted, mut started, mut slashes) = (false, false, 0);
    for c in line.chars() {
        if c == '\\' {
            slashes += 1;
            started = true;
            continue;
        }
        let escaped = c == '"' && slashes % 2 == 1;
        let kept = if c == '"' { slashes / 2 } else { slashes };
        arg.extend(std::iter::repeat_n('\\', kept));
        slashes = 0;
        match c {
            '"' if !escaped => {
                quoted = !quoted;
                started = true;
            }
            ' ' | '\t' if !quoted => {
                if started {
                    args.push(std::mem::take(&mut arg));
                    started = false;
                }
            }
            _ => {
                arg.push(c);
                started = true;
            }
        }
    }
    arg.extend(std::iter::repeat_n('\\', slashes));
    if started {
        args.push(arg);
    }
    args
}

/// Parent and command line of another process, from the system itself: asking
/// PowerShell takes longer than the rest of the hook.
#[cfg(windows)]
mod windows {
    use std::ffi::c_void;

    const QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const BASIC_INFORMATION: u32 = 0;
    const COMMAND_LINE_INFORMATION: u32 = 60;

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryInformationProcess(
            process: *mut c_void,
            class: u32,
            out: *mut c_void,
            len: u32,
            needed: *mut u32,
        ) -> i32;
    }

    /// `UNICODE_STRING`; the text follows it in the same buffer.
    #[repr(C)]
    struct Text {
        bytes: u16,
        capacity: u16,
        at: *const u16,
    }

    pub(super) fn process(pid: u32) -> Option<(u32, String)> {
        // SAFETY: plain call; a null handle is checked and the handle closed.
        let handle = unsafe { OpenProcess(QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let found = read(handle);
        // SAFETY: `handle` came from `OpenProcess` and is not used after this.
        unsafe { CloseHandle(handle) };
        found
    }

    fn read(handle: *mut c_void) -> Option<(u32, String)> {
        // PROCESS_BASIC_INFORMATION is six pointer-sized fields; the last one
        // is the parent's id.
        let mut basic = [0usize; 6];
        let size = std::mem::size_of_val(&basic) as u32;
        // SAFETY: `basic` is writable for `size` bytes.
        let status = unsafe {
            NtQueryInformationProcess(
                handle,
                BASIC_INFORMATION,
                basic.as_mut_ptr().cast(),
                size,
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            return None;
        }
        // A command line is at most 32,767 characters. usize keeps it aligned.
        let mut buf = vec![0usize; 70_000 / std::mem::size_of::<usize>()];
        let size = std::mem::size_of_val(buf.as_slice()) as u32;
        // SAFETY: `buf` is writable for `size` bytes.
        let status = unsafe {
            NtQueryInformationProcess(
                handle,
                COMMAND_LINE_INFORMATION,
                buf.as_mut_ptr().cast(),
                size,
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            return None;
        }
        // SAFETY: on success `buf` starts with a `UNICODE_STRING`, it is
        // aligned for one, and any bit pattern is a valid one.
        let text = unsafe { &*buf.as_ptr().cast::<Text>() };
        if text.at.is_null() {
            return Some((basic[5] as u32, String::new()));
        }
        // SAFETY: the system set `at` to `bytes` bytes of UTF-16 in `buf`,
        // which is alive and not written to here.
        let line = unsafe { std::slice::from_raw_parts(text.at, usize::from(text.bytes) / 2) };
        Some((basic[5] as u32, String::from_utf16_lossy(line)))
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn ps_table() -> Vec<(u32, u32, String)> {
    let mut c = std::process::Command::new("ps");
    c.args(["-axww", "-o", "pid=,ppid=,args="]);
    let Some(o) = crate::proc::output(c, None, std::time::Duration::from_secs(2)) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| {
            let (pid, rest) = l.trim_start().split_once(' ')?;
            let (ppid, args) = rest.trim_start().split_once(' ')?;
            Some((pid.parse().ok()?, ppid.parse().ok()?, args.to_string()))
        })
        .collect()
}

/// The values of a flag in a joined command line: what follows each `--name`
/// (or `--name=`) up to the next ` --`.
fn flag_values<'a>(line: &'a str, names: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    for name in names {
        for (at, _) in line.match_indices(name) {
            let before = line[..at].chars().next_back();
            let rest = &line[at + name.len()..];
            if !(before.is_none() || before == Some(' ')) || !rest.starts_with([' ', '=']) {
                continue;
            }
            let rest = &rest[1..];
            let end = rest.find(" --").unwrap_or(rest.len());
            out.push(rest[..end].trim());
        }
    }
    out
}

/// `Bash` rules in a `--disallowedTools` value: `Bash(git log:*) Edit,Bash`.
fn bash_rules(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = value[from..].find("Bash").map(|i| i + from) {
        let rest = &value[at + 4..];
        let word = value[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        from = at + 4;
        if !word {
            continue;
        }
        if rest.starts_with('(') {
            // To the bracket before a separator: a rule may hold brackets.
            let end = rest
                .char_indices()
                .find(|(i, c)| {
                    *c == ')'
                        && rest[i + 1..]
                            .chars()
                            .next()
                            .is_none_or(|n| n == ' ' || n == ',')
                })
                .map_or(rest.len(), |(i, _)| i + 1);
            out.push(format!("Bash{}", &rest[..end]));
            from += end;
        } else if rest.chars().next().is_none_or(|c| c == ' ' || c == ',') {
            out.push("Bash".into());
        }
    }
    out
}

impl Rules {
    fn add_file(&mut self, f: &Path, allow: bool) {
        if let Some(v) = read_json(f) {
            self.add(&v, allow);
        }
    }

    fn add(&mut self, settings: &Value, allow: bool) {
        let p = &settings["permissions"];
        for (key, dst) in [
            ("allow", &mut self.allow),
            ("deny", &mut self.deny),
            ("ask", &mut self.ask),
        ] {
            if key == "allow" && !allow {
                continue;
            }
            if let Some(a) = p[key].as_array() {
                dst.extend(a.iter().filter_map(|x| x.as_str().map(String::from)));
            }
        }
    }

    /// The rules of the `claude` processes among `lines`.
    fn add_command_line(&mut self, lines: &[String]) {
        for line in lines {
            for v in flag_values(line, &["--disallowedTools", "--disallowed-tools"]) {
                self.deny.extend(bash_rules(v));
            }
            // Other programs have a `--settings` of their own.
            let start: Vec<&str> = line.split(' ').take(3).collect();
            if !start.iter().any(|w| w.contains("claude")) {
                continue;
            }
            for v in flag_values(line, &["--settings", "--managed-settings"]) {
                let json = if v.starts_with('{') {
                    // A prompt may follow the object: read the first value only.
                    serde_json::Deserializer::from_str(v)
                        .into_iter::<Value>()
                        .next()
                        .and_then(Result::ok)
                } else {
                    // Same for a path: the longest prefix that is a file.
                    std::iter::once(v.len())
                        .chain(v.rmatch_indices(' ').map(|(i, _)| i))
                        .find_map(|end| read_json(Path::new(&v[..end])))
                };
                match json {
                    Some(j) => self.add(&j, false),
                    None => self.hidden = true,
                }
            }
        }
    }

    pub fn verdict(&self, command: &str) -> Verdict {
        let command = command.trim();
        if self.hidden {
            return Verdict::Ask;
        }
        // Deny/ask: match loosely (any rule that *might* cover the command).
        if self.deny.iter().any(|r| matches(r, command, true)) {
            return Verdict::Deny;
        }
        if self.ask.iter().any(|r| matches(r, command, true)) {
            return Verdict::Ask;
        }
        // Allow: match strictly.
        match self.allow.iter().find(|r| matches(r, command, false)) {
            Some(r) => Verdict::Allow(r.clone()),
            None => Verdict::Unknown,
        }
    }
}

/// Match a `Bash(...)` rule. `loose` widens matching for deny/ask rules.
fn matches(rule: &str, command: &str, loose: bool) -> bool {
    let rule = rule.trim();
    if rule == "Bash" || rule == "Bash(*)" {
        return true;
    }
    let Some(spec) = rule.strip_prefix("Bash(").and_then(|r| r.strip_suffix(')')) else {
        return false;
    };
    if let Some(prefix) = spec.strip_suffix(":*") {
        return command == prefix || command.starts_with(&format!("{prefix} "));
    }
    if spec.contains('*') {
        return glob(spec, command) || (loose && glob(spec.trim_end_matches(" *"), command));
    }
    if loose {
        command == spec || command.starts_with(&format!("{spec} "))
    } else {
        command == spec
    }
}

/// `*` matches any run of characters (including none).
fn glob(pattern: &str, s: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut rest = s;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            match rest.strip_prefix(part) {
                Some(r) => rest = r,
                None => return false,
            }
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            match rest.find(part) {
                Some(idx) => rest = &rest[idx + part.len()..],
                None => return false,
            }
        }
    }
    rest.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(allow: &[&str], deny: &[&str], ask: &[&str]) -> Rules {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect();
        Rules {
            allow: v(allow),
            deny: v(deny),
            ask: v(ask),
            hidden: false,
        }
    }

    #[test]
    fn reads_the_arguments_of_the_processes_above() {
        let found = claude_arguments();
        let me = std::env::current_exe().unwrap();
        let me = me.file_stem().unwrap().to_string_lossy().into_owned();
        assert!(found[0].contains(&me), "{found:?}");
        assert!(found.len() > 1 && !found[1].is_empty(), "{found:?}");
    }

    #[test]
    fn splits_a_windows_command_line() {
        let line = r#""C:\Program Files\claude.exe" -p "say \"hi\"" --disallowedTools "Bash(npm install:*)" --settings "{\"permissions\":{\"deny\":[\"Bash(git push:*)\"]}}" "C:\dir\\" "" a\b"#;
        let args = split_windows(line);
        assert_eq!(args[0], r"C:\Program Files\claude.exe");
        assert_eq!(args[2], r#"say "hi""#);
        assert_eq!(args[7..], [r"C:\dir\", "", r"a\b"]);
        let mut r = Rules::default();
        r.add_command_line(&[args.join(" ")]);
        assert_eq!(r.deny, ["Bash(npm install:*)", "Bash(git push:*)"]);
        assert!(!r.hidden);
    }

    #[test]
    fn project_allow_rules_need_trust_and_deny_rules_do_not() {
        let d = std::env::temp_dir().join(format!("hk-perm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("p/.claude")).unwrap();
        let w = |f: &str, s: &str| std::fs::write(d.join(f), s).unwrap();
        w("user.json", r#"{"permissions":{"allow":["Bash(ls)"]}}"#);
        w(
            "p/.claude/settings.json",
            r#"{"permissions":{"allow":["Bash"],"deny":["Bash(rm:*)"]}}"#,
        );
        w(
            "managed.json",
            r#"{"allowManagedPermissionRulesOnly":true,"permissions":{"allow":["Bash(go test:*)"],"deny":["Bash(curl:*)"]}}"#,
        );
        let (user, p) = (d.join("user.json"), d.join("p"));
        let r = from_files(&user, &p, false, &[]);
        assert_eq!(r.allow, ["Bash(ls)"]);
        assert_eq!(r.deny, ["Bash(rm:*)"]);
        assert_eq!(from_files(&user, &p, true, &[]).allow, ["Bash(ls)", "Bash"]);
        let r = from_files(&user, &p, true, &[d.join("managed.json")]);
        assert_eq!(r.allow, ["Bash(go test:*)"]);
        assert_eq!(r.deny, ["Bash(rm:*)", "Bash(curl:*)"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn command_line_denials_are_seen() {
        let of = |line: &str| {
            let mut r = Rules::default();
            r.add_command_line(&[line.to_string()]);
            r
        };
        let r = of("claude -p --disallowedTools Edit,Bash(npm test:*) Bash(a (b):*) --model x");
        assert_eq!(r.deny, ["Bash(npm test:*)", "Bash(a (b):*)"]);
        assert_eq!(of("claude --disallowed-tools=Bash hi").deny, ["Bash"]);
        assert!(of("claude --disallowedTools BashOutput").deny.is_empty());
        let r = of(
            r#"/x/claude --settings {"permissions":{"deny":["Bash(rm:*)"],"allow":["Bash"]}} do it"#,
        );
        assert_eq!((r.deny.len(), r.allow.len(), r.hidden), (1, 0, false));
        assert!(of("claude --settings /no/such/file.json -p").hidden);
        assert!(!of("python manage.py --settings app.dev").hidden);
    }

    #[test]
    fn hidden_rules_leave_every_command_alone() {
        let mut r = rules(&["Bash"], &[], &[]);
        r.hidden = true;
        assert_eq!(r.verdict("cargo test"), Verdict::Ask);
    }

    #[test]
    fn verdicts() {
        let r = rules(
            &["Bash(cargo test:*)", "Bash(npm run *)", "Bash(pytest)"],
            &["Bash(npm install:*)"],
            &["Bash(pnpm add)"],
        );
        assert_eq!(
            r.verdict("cargo test --lib"),
            Verdict::Allow("Bash(cargo test:*)".into())
        );
        assert_eq!(
            r.verdict("cargo test"),
            Verdict::Allow("Bash(cargo test:*)".into())
        );
        assert_eq!(r.verdict("cargo testx"), Verdict::Unknown);
        assert_eq!(
            r.verdict("npm run test"),
            Verdict::Allow("Bash(npm run *)".into())
        );
        assert_eq!(r.verdict("pytest"), Verdict::Allow("Bash(pytest)".into()));
        assert_eq!(r.verdict("pytest -x"), Verdict::Unknown);
        assert_eq!(r.verdict("npm install left-pad"), Verdict::Deny);
        assert_eq!(r.verdict("pnpm add react"), Verdict::Ask);
        assert_eq!(r.verdict("go test ./..."), Verdict::Unknown);
    }

    #[test]
    fn deny_wins_over_allow() {
        let r = rules(&["Bash"], &["Bash(cargo publish:*)"], &[]);
        assert_eq!(r.verdict("cargo publish"), Verdict::Deny);
        assert_eq!(r.verdict("cargo test"), Verdict::Allow("Bash".into()));
    }
}
