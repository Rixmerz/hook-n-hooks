//! End-to-end tests of the `hk` binary. They spawn hk itself (via the hidden
//! `__emit` helper) instead of `sh`/`echo`, so they run on Windows too.

use std::io::Write;
use std::process::{Command, Stdio};

const HK: &str = env!("CARGO_BIN_EXE_hk");

fn data_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("hk-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[test]
fn run_preserves_exit_code_and_prints_log_path() {
    let dir = data_dir("exit");
    for code in [0, 1, 3, 101] {
        let out = Command::new(HK)
            .args([
                "run",
                "--session",
                "t1",
                "--",
                HK,
                "__emit",
                &code.to_string(),
                "hello",
                "200",
            ])
            .env("HK_DATA_DIR", &dir)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code));
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.starts_with("[hk] log: "), "{stdout}");
        assert!(stdout.contains("hello\n"), "{stdout}");
        assert!(stdout.contains("hello (stderr)"), "stderr merged: {stdout}");
        let log = stdout
            .lines()
            .next()
            .unwrap()
            .trim_start_matches("[hk] log: ");
        let log = std::fs::read_to_string(log).unwrap();
        assert!(log.contains("hello (stderr)"));
        assert!(log.contains(&format!("[hk] exit code: {code}")));
    }
    let stats = Command::new(HK)
        .args(["stats", "--session", "t1"])
        .env("HK_DATA_DIR", &dir)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&stats.stdout).contains("over 4 run(s)"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_reports_missing_program() {
    let dir = data_dir("missing");
    let out = Command::new(HK)
        .args(["run", "--", "hk-definitely-not-a-program"])
        .env("HK_DATA_DIR", &dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(127));
    let _ = std::fs::remove_dir_all(&dir);
}

fn hook(event: &str, input: &str) -> (i32, String) {
    let mut child = Command::new(HK)
        .args(["hook", event])
        .env("HK_DATA_DIR", data_dir(&format!("hook-{event}")))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn pre_tool_use_hook_rewrites_and_fails_open() {
    let (code, out) = hook(
        "pre-tool-use",
        r#"{"session_id":"s","permission_mode":"bypassPermissions","tool_name":"Bash","tool_input":{"command":"cargo test"}}"#,
    );
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let cmd = v["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .unwrap();
    assert!(
        cmd.ends_with(" run --filter cargo_test --session s -- cargo test"),
        "{cmd}"
    );
    assert!(v["hookSpecificOutput"].get("permissionDecision").is_none());

    for bad in ["", "not json", "{}", r#"{"tool_name":"Bash"}"#] {
        assert_eq!(hook("pre-tool-use", bad), (0, String::new()), "{bad}");
    }
}

#[test]
fn session_start_prints_repo_map() {
    let cwd = env!("CARGO_MANIFEST_DIR").replace('\\', "\\\\");
    let (code, out) = hook("session-start", &format!(r#"{{"cwd":"{cwd}"}}"#));
    assert_eq!(code, 0);
    assert!(out.starts_with("[hk] repo map"), "{out}");
    assert!(out.contains("stack: rust"), "{out}");
    assert!(out.contains("src/"), "{out}");
}

#[test]
fn short_output_goes_through_without_frame_or_log() {
    let dir = data_dir("short");
    let out = Command::new(HK)
        .args(["run", "--session", "t2", "--", HK, "__emit", "1", "hello"])
        .env("HK_DATA_DIR", &dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    // The whole output, nothing added: a frame would cost more than it saves.
    assert_eq!(stdout, "hello\nhello (stderr)\n");
    let logs = dir.join("logs");
    let kept = std::fs::read_dir(&logs).map_or(0, |d| d.count());
    assert_eq!(kept, 0, "no log for an output shown whole");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn slow_command_prints_log_path_first() {
    let dir = data_dir("slow");
    let out = Command::new(HK)
        .args(["run", "--", HK, "__emit", "0", "hello", "0", "2600"])
        .env("HK_DATA_DIR", &dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    // Printed while it ran, so a timeout kill would still have shown it.
    assert!(stdout.starts_with("[hk] log: "), "{stdout}");
    assert!(stdout.contains("hello\n"), "{stdout}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stdout_only_lets_stderr_through() {
    let dir = data_dir("stdout-only");
    let out = Command::new(HK)
        .args([
            "run",
            "--stdout-only",
            "--piped",
            "--",
            HK,
            "__emit",
            "0",
            "hi",
            "200",
        ])
        .env("HK_DATA_DIR", &dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stdout.contains("(stderr)"), "{stdout}");
    assert!(stderr.contains("hi (stderr)"), "{stderr}");
    let last = stdout.lines().last().unwrap();
    assert!(
        last.starts_with("[hk] filter=") && last.contains(" exit=0 ") && last.contains(" log="),
        "{last}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn logs_are_private_and_masked() {
    let dir = data_dir("private");
    let out = Command::new(HK)
        .args([
            "run",
            "--session",
            "s9",
            "--",
            HK,
            "__emit",
            "0",
            "Authorization: Bearer abcdefghijklmnopqrstuv",
            "200",
        ])
        .env("HK_DATA_DIR", &dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let log = stdout
        .lines()
        .next()
        .unwrap()
        .trim_start_matches("[hk] log: ")
        .to_string();
    assert!(log.contains("-s9-"), "{log}");
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(!text.contains("abcdefghijklmnop"), "{text}");
    assert!(text.contains("Bearer ***"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&log).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    // `hk log last --grep` finds it without opening the file by hand.
    let shown = Command::new(HK)
        .args(["log", "last", "--session", "s9", "--grep", "Bearer"])
        .env("HK_DATA_DIR", &dir)
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(
        shown.contains("     4  Authorization: Bearer ***"),
        "{shown}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explain_says_why() {
    let ex = |c: &str| {
        let o = Command::new(HK)
            .args(["explain", c])
            .env("HK_DATA_DIR", data_dir("explain"))
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    assert!(ex("cargo test && cargo build").contains("cargo_test, build"));
    assert!(ex("cat <<EOF\nx\nEOF").contains("heredoc"));
    assert!(ex("ls -la > out.txt").contains("redirection"));
    assert!(ex("openspec validate").contains("no filter for `openspec`"));
}

#[test]
fn hook_handles_chains_and_stdout_only_pipes() {
    let input = r#"{"session_id":"s","cwd":"/tmp","permission_mode":"auto","tool_name":"Bash","tool_input":{"command":"cargo build && cargo test | tail -40"}}"#;
    let mut child = Command::new(HK)
        .args(["hook", "pre-tool-use"])
        .env("HK_DATA_DIR", data_dir("hook-chain"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let cmd = v["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .unwrap();
    assert!(
        cmd.contains("--filter build --session s -- cargo build && "),
        "{cmd}"
    );
    assert!(
        cmd.ends_with("--piped --stdout-only -- cargo test | tail -40"),
        "{cmd}"
    );
}

#[test]
fn session_start_names_stack_per_folder_when_root_has_none() {
    let root = std::env::temp_dir().join(format!("hk-by-folder-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(root.join("backend")).unwrap();
    std::fs::create_dir_all(root.join("web")).unwrap();
    std::fs::write(root.join("backend/Cargo.toml"), "[package]\nname='b'\n").unwrap();
    std::fs::write(root.join("web/deno.json"), "{}").unwrap();
    let cwd = root.to_string_lossy().replace('\\', "\\\\");
    let (code, out) = hook("session-start", &format!(r#"{{"cwd":"{cwd}"}}"#));
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(code, 0);
    assert!(!out.contains("stack: unknown"), "{out}");
    assert!(out.contains("stack by folder:"), "{out}");
    assert!(out.contains("backend/: rust"), "{out}");
    assert!(out.contains("web/: deno"), "{out}");
}

/// A throwaway git repository whose check passes when `state.txt` says `ok`.
#[cfg(unix)]
fn verify_repo(name: &str, toml: &str) -> std::path::PathBuf {
    let repo = data_dir(name).join("repo");
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::write(repo.join(".claude/hk.toml"), toml).unwrap();
    std::fs::write(
        repo.join("check.sh"),
        "grep -q ok state.txt || { echo 'FAILED: state is not ok'; exit 3; }\n",
    )
    .unwrap();
    std::fs::write(repo.join("state.txt"), "ok\n").unwrap();
    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c"])
            .args(["commit.gpgsign=false"])
            .args(args)
            .current_dir(&repo)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "init"]);
    trust(&repo, true);
    repo
}

/// Claude Code's record of whether the person trusted `repo`.
#[cfg(unix)]
fn trust(repo: &std::path::Path, accepted: bool) {
    let dir = repo.parent().unwrap().join("claude");
    std::fs::create_dir_all(&dir).unwrap();
    // Claude Code keeps the real path; on macOS the temporary folder is a link.
    let real = std::fs::canonicalize(repo).unwrap();
    let v = serde_json::json!({"projects": {
        real.to_str().unwrap(): {"hasTrustDialogAccepted": accepted}}});
    std::fs::write(dir.join(".claude.json"), v.to_string()).unwrap();
}

#[cfg(unix)]
fn commit_all(repo: &std::path::Path) {
    for args in [&["add", "-A"][..], &["commit", "-q", "-m", "work"]] {
        let o = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    }
}

/// The first hook of session `v`, which `stop_hook` then ends turns of.
#[cfg(unix)]
fn session_begins(repo: &std::path::Path) {
    let input = serde_json::json!({"session_id": "v", "cwd": repo, "source": "startup"});
    hook_in(repo, "session-start", input);
}

#[cfg(unix)]
#[test]
fn stop_checks_what_the_session_changed_and_only_that() {
    let toml = "[verify]\ncommands = [\"sh check.sh\"]\n";
    let repo = verify_repo("verify-base", toml);
    // Broken by the person before the session: a question changes nothing.
    std::fs::write(repo.join("state.txt"), "bad\n").unwrap();
    session_begins(&repo);
    assert!(stop_hook(&repo).is_null());

    // Broken and committed by the session: still this session's work.
    std::fs::write(repo.join("state.txt"), "worse\n").unwrap();
    commit_all(&repo);
    assert_eq!(stop_hook(&repo)["decision"], "block");

    // Fixed by another commit; from then on that work is settled.
    std::fs::write(repo.join("state.txt"), "ok\n").unwrap();
    commit_all(&repo);
    assert!(stop_hook(&repo).is_null());
    // A deletion is a change.
    std::fs::remove_file(repo.join("state.txt")).unwrap();
    assert_eq!(stop_hook(&repo)["decision"], "block");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn a_strangers_commands_and_plan_mode_run_nothing() {
    let toml = "[verify]\ncommands = [\"touch ran\"]\nalso = [\"touch ran\"]\n";
    let repo = verify_repo("verify-untrusted", toml);
    trust(&repo, false);
    std::fs::write(repo.join("state.txt"), "changed\n").unwrap();
    let v = stop_hook(&repo);
    assert!(v["systemMessage"].as_str().unwrap().contains("not trusted"));
    // Said once.
    assert!(stop_hook(&repo).is_null());
    assert!(!repo.join("ran").exists());
    // By hand, or from another program, it is the same stranger's file.
    let (code, out, _) = hk_in(&repo, &["verify"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("not trusted"), "{out}");
    assert!(!repo.join("ran").exists());

    trust(&repo, true);
    let stop = |mode: &str| {
        let input = serde_json::json!({"session_id": "p", "cwd": repo, "permission_mode": mode});
        hook_in(&repo, "stop", input)
    };
    assert_eq!(stop("plan"), "");
    assert!(!repo.join("ran").exists());
    stop("default");
    assert!(repo.join("ran").exists());
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn verify_by_hand_does_not_call_unchecked_work_a_pass() {
    let repo = verify_repo("verify-hand", "");
    let run = |args: &[&str]| {
        let (code, out, _) = hk_in(&repo, &[&["verify"], args].concat());
        (code, out)
    };
    // The last commit has shell files only: they parse, nothing tests them.
    let (code, out) = run(&[]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("Checking the last commit"), "{out}");
    assert!(out.contains("no test covers check.sh"), "{out}");
    // Broken PHP, committed: named, not passed.
    std::fs::write(repo.join("legacy.sql"), "selec 1").unwrap();
    commit_all(&repo);
    let (code, out) = run(&["--base", "HEAD~1"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("legacy.sql; nothing checked them"), "{out}");
    let (code, out) = run(&["--base", "HEAD"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("no changed files"), "{out}");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// `hk verdict` is read by other programs (Relay keeps a copy of these
/// samples): the same keys, and the same kind of value in each.
#[cfg(unix)]
#[test]
fn the_verdict_for_programs_keeps_its_shape() {
    let repo = verify_repo("verify-json", "");
    let run = |cmd: &str| {
        let (code, out, _) = hk_in(&repo, &["verdict", ".", "--run", cmd]);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        (code, v)
    };
    let sample = |name: &str| -> serde_json::Value {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/verdict/");
        serde_json::from_str(&std::fs::read_to_string(format!("{dir}{name}.json")).unwrap())
            .unwrap()
    };
    for (cmd, want, name) in [
        (
            "printf 'test result: ok. 12 passed; 0 failed\\n'",
            0,
            "passed",
        ),
        ("echo broken; exit 1", 1, "failed"),
        (
            "printf 'test result: ok. 0 passed; 0 failed\\n'",
            2,
            "not_checked",
        ),
    ] {
        let (code, got) = run(cmd);
        let want_v = sample(name);
        assert_eq!(code, want, "{cmd}: {got}");
        let keys = |v: &serde_json::Value| -> Vec<String> {
            v.as_object().unwrap().keys().cloned().collect()
        };
        assert_eq!(keys(&got), keys(&want_v));
        for k in ["hk_verdict", "verdict", "tests"] {
            assert_eq!(got[k], want_v[k], "{k} of {name}");
        }
        assert_eq!(got["commands"], serde_json::json!([cmd]));
        assert!(got["text"].is_string());
    }
    // Where it was asked for, which may be one folder of the repository.
    std::fs::create_dir_all(repo.join("web")).unwrap();
    let (code, out, _) = hk_in(&repo, &["verdict", "web", "--run", "touch here"]);
    assert_eq!(code, 0, "{out}");
    assert!(repo.join("web/here").exists());
    // Also when the folder is called like the command.
    std::fs::create_dir_all(repo.join("go")).unwrap();
    let script = repo.join("go/go");
    std::fs::write(&script, "#!/bin/sh\ntouch there\n").unwrap();
    let runs = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&script, runs).unwrap();
    let (code, out, _) = hk_in(&repo, &["verdict", "./go", "--run", "./go"]);
    assert_eq!(code, 0, "{out}");
    assert!(repo.join("go/there").exists());
    // A command that says nothing of tests: it passed, and nobody counted.
    let (code, v) = run("true");
    assert_eq!((code, &v["tests"]), (0, &serde_json::Value::Null), "{v}");
    let (code, out, _) = hk_in(
        &repo,
        &["verdict", ".", "--run", "sleep 5", "--timeout", "1"],
    );
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("still running at the time limit"), "{out}");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// Relay's queue: its hook keeps the prompt from Claude while hk's, on the same
/// submit, records it. Whichever writes first, Claude must not be told of it.
#[cfg(unix)]
#[test]
fn a_prompt_another_program_holds_is_not_shown_to_claude() {
    let repo = verify_repo("requests-held", "[verify]\nenabled = false\n");
    let submit = |prompt: &str| {
        let input = serde_json::json!({"session_id": "v", "cwd": repo, "prompt": prompt});
        hook_in(&repo, "user-prompt-submit", input);
    };
    let hold = |prompt: &str| {
        let mut child = Command::new(HK)
            .args(["requests", "hold", "--session", "v", "--by", "relay"])
            .current_dir(&repo)
            .env("HK_DATA_DIR", repo.parent().unwrap().join("data"))
            .env("CLAUDE_CONFIG_DIR", repo.parent().unwrap().join("claude"))
            .env("HK_CONFIG", "/nonexistent/hk.toml")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(prompt.as_bytes()).unwrap();
        drop(stdin);
        assert!(child.wait().unwrap().success());
    };
    session_begins(&repo);
    submit("add the login test");
    submit(">> drop the old tables");
    hold(">> drop the old tables");
    hold("rename the module\nand its docs");
    submit("rename the module\nand its docs");
    let told = |session: &str, source: &str| {
        let input = serde_json::json!({"session_id": session, "cwd": repo, "source": source});
        hook_in(&repo, "session-start", input)
    };
    let (mine, others) = (told("v", "compact"), told("other", "startup"));
    assert!(mine.contains("add the login test"), "{mine}");
    // Another session is told how many there are, the held ones left out.
    assert!(
        others.contains("[hk] 1 open request(s) from other"),
        "{others}"
    );
    assert!(!others.contains("add the login test"), "{others}");
    for note in [mine, others] {
        assert!(!note.contains("old tables"), "{note}");
        assert!(!note.contains("rename the module"), "{note}");
    }
    let (_, list, _) = hk_in(&repo, &["requests", "list", "--here"]);
    assert_eq!(list.matches("[held by relay]").count(), 2, "{list}");
    // Asked again, and this time it reaches Claude: open like any other.
    submit(">> drop the old tables");
    assert!(told("v", "compact").contains("old tables"));
    let (code, _, _) = hk_in(
        &repo,
        &[
            "requests",
            "done",
            "2",
            "--evidence",
            "relay: goal met",
            "--here",
        ],
    );
    assert_eq!(code, 0, "a held request closes like an open one");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// What Relay asks before it starts the next leg.
#[cfg(unix)]
#[test]
fn the_last_stop_of_a_session_can_be_asked_for() {
    let toml = "[verify]\ncommands = [\"sh check.sh\"]\nmax_blocks = 1\n";
    let repo = verify_repo("verify-last", toml);
    let last = || {
        let (code, out, _) = hk_in(&repo, &["verdict", ".", "--last", "--session", "v"]);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        (code, v["verdict"].as_str().unwrap().to_string(), v)
    };
    session_begins(&repo);
    let (code, verdict, _) = last();
    assert_eq!((code, verdict.as_str()), (2, "not_checked"));
    std::fs::write(repo.join("state.txt"), "bad\n").unwrap();
    assert_eq!(stop_hook(&repo)["decision"], "block");
    // Let through on red: the person is told, and so is whoever asks.
    std::fs::write(repo.join("state.txt"), "worse\n").unwrap();
    assert!(stop_hook(&repo)["decision"].is_null());
    let (code, verdict, v) = last();
    assert_eq!((code, verdict.as_str()), (1, "failed"), "{v}");
    assert_eq!(v["commands"], serde_json::json!(["sh check.sh"]));
    // A turn that changes nothing leaves the same tree: nothing new to say.
    assert!(v["tree"].is_string(), "{v}");
    stop_hook(&repo);
    assert_eq!(last().2["tree"], v["tree"]);
    std::fs::write(repo.join("state.txt"), "ok again\n").unwrap();
    stop_hook(&repo);
    assert_eq!(last().0, 0);
    // Broken, then put back as it was: nothing is red any more.
    std::fs::write(repo.join("state.txt"), "bad\n").unwrap();
    stop_hook(&repo);
    assert_eq!(last().0, 1);
    std::fs::write(repo.join("state.txt"), "ok again\n").unwrap();
    stop_hook(&repo);
    assert_ne!(last().0, 1);
    // Red, and then nobody checks any more: an old answer is no answer.
    std::fs::write(repo.join("state.txt"), "bad\n").unwrap();
    stop_hook(&repo);
    assert_eq!(last().0, 1);
    std::fs::write(repo.join(".claude/hk.toml"), "[verify]\nenabled = false\n").unwrap();
    assert_eq!(last().1, "not_checked");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// A turn that no test covers did not pass: nobody knows.
#[cfg(unix)]
#[test]
fn a_last_stop_that_tested_nothing_is_not_a_pass() {
    let repo = verify_repo("verify-last-untested", "");
    session_begins(&repo);
    std::fs::write(repo.join("tax.py"), "def vat(x):\n    return x * 0.2\n").unwrap();
    let stop = stop_hook(&repo);
    assert!(stop["decision"].is_null(), "{stop}");
    let args = ["verdict", ".", "--last", "--session", "v"];
    let (code, out, _) = hk_in(&repo, &args);
    assert_eq!(code, 2, "{stop} {out}");
    assert!(out.contains("nothing tested the last turn"), "{stop} {out}");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// `cargo test` exits 0 for a crate without a single test.
#[cfg(unix)]
#[test]
fn a_crate_without_tests_is_not_a_pass() {
    let repo = verify_repo("verify-empty", "");
    let lib = repo.join("src/lib.rs");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join(".gitignore"), "target\nCargo.lock\n").unwrap();
    std::fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"untested\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(&lib, "pub fn vat(x: f64) -> f64 {\n    x * 0.19\n}\n").unwrap();
    commit_all(&repo);
    session_begins(&repo);
    std::fs::write(&lib, "pub fn vat(x: f64) -> f64 {\n    x * 0.2\n}\n").unwrap();
    let (code, out, _) = hk_in(&repo, &["verify"]);
    assert_eq!(code, 2, "{out}");
    assert!(
        out.contains("not checked: `cargo test -p untested` ran no tests"),
        "{out}"
    );
    // At a stop it is said, and holds nothing back.
    let v = stop_hook(&repo);
    assert!(v["decision"].is_null(), "{v}");
    assert!(
        v["systemMessage"]
            .as_str()
            .unwrap()
            .contains("ran no tests"),
        "{v}"
    );

    let tested = "#[test]\nfn vat_is_a_fifth() {\n    assert_eq!(vat(10.0), 2.0);\n}\n";
    let code = std::fs::read_to_string(&lib).unwrap();
    std::fs::write(&lib, format!("{code}\n{tested}")).unwrap();
    let (code, out, _) = hk_in(&repo, &["verify"]);
    assert_eq!(code, 0, "{out}");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn a_shell_edit_gets_the_rules_an_edit_would() {
    let repo = verify_repo("shell-rules", "[check]\nenabled = false\n");
    std::fs::create_dir_all(repo.join(".claude/rules")).unwrap();
    std::fs::write(
        repo.join(".claude/rules/txt.md"),
        "---\npaths:\n  - \"**/*.txt\"\n---\nEnd every line with a stop.\n",
    )
    .unwrap();
    session_begins(&repo);
    let bash = |command: &str| {
        let input = serde_json::json!({"session_id": "v", "cwd": repo, "tool_name": "Bash",
            "tool_input": {"command": command}, "tool_response": {"stdout": ""}});
        hook_in(&repo, "post-tool-use", input)
    };
    // Reading changes nothing.
    assert_eq!(bash("cat state.txt"), "");
    std::fs::write(repo.join("state.txt"), "ok 2\n").unwrap();
    let out = bash("sed -i s/ok/ok2/ state.txt");
    assert!(out.contains("End every line with a stop."), "{out}");
    // Once per session, until a compaction takes it away.
    std::fs::write(repo.join("state.txt"), "ok 333\n").unwrap();
    assert_eq!(bash("sed -i s/2/333/ state.txt"), "");
    let input = serde_json::json!({"session_id": "v", "cwd": repo, "source": "compact"});
    hook_in(&repo, "session-start", input);
    // Loaded by Claude Code itself: not repeated either.
    let input = serde_json::json!({"session_id": "v", "cwd": repo, "load_reason": "path_glob_match",
        "file_path": repo.join(".claude/rules/txt.md")});
    hook_in(&repo, "instructions-loaded", input);
    std::fs::write(repo.join("state.txt"), "ok 4444\n").unwrap();
    assert_eq!(bash("sed -i s/333/4444/ state.txt"), "");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// The rules for the language must not lose their place to the general ones,
/// and a rule only named is not one handed over.
#[cfg(unix)]
#[test]
fn the_rules_that_say_most_about_the_file_go_first() {
    let repo = verify_repo("shell-rules-order", "[check]\nenabled = false\n");
    std::fs::create_dir_all(repo.join(".claude/rules")).unwrap();
    let rule = |name: &str, paths: &str, size: usize| {
        let body = format!("{name} says {}", "x".repeat(size));
        // One that applies to some of those files only, and says so.
        let held = if name == "aab-framework" {
            "priority: 80\n"
        } else {
            ""
        };
        let text = format!("---\npaths: \"{paths}\"\n{held}---\n{body}\n");
        std::fs::write(repo.join(format!(".claude/rules/{name}.md")), text).unwrap();
    };
    rule("aaa-general", "**/*.{py,go,txt}", 2_500);
    rule("aab-framework", "**/*.txt", 2_500);
    rule("bbb-style", "**/*.txt", 4_000);
    rule("zzz-language", "**/*.txt", 5_500);
    session_begins(&repo);
    let edit = |n: u32| {
        std::fs::write(
            repo.join("state.txt"),
            format!("ok {n}{}\n", "!".repeat(n as usize)),
        )
        .unwrap();
        let input = serde_json::json!({"session_id": "v", "cwd": repo, "tool_name": "Bash",
            "tool_input": {"command": "sed -i s/a/b/ state.txt"}, "tool_response": {"stdout": ""}});
        hook_in(&repo, "post-tool-use", input)
    };
    let first = edit(1);
    let has = |text: &str, what: &str| assert!(text.contains(what), "{what}");
    // Among those for the same files the longest one goes first, and a general
    // one that still fits does not wait.
    has(&first, "zzz-language says");
    has(&first, "aaa-general says");
    has(&first, "bbb-style.md");
    assert!(!first.contains("bbb-style says"));
    assert!(first.find("zzz-language says") < first.find("aaa-general says"));
    assert!(first.chars().count() < 10_000);
    let second = edit(2);
    has(&second, "bbb-style says");
    has(&second, "aab-framework says");
    assert_eq!(edit(3), "");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn a_background_process_does_not_hold_the_run() {
    let dir = data_dir("background");
    let started = std::time::Instant::now();
    let out = Command::new(HK)
        .args(["run", "--", "sh", "-c", "sleep 20 & echo ready; exit 3"])
        .env("HK_DATA_DIR", &dir)
        .output()
        .unwrap();
    assert!(started.elapsed().as_secs() < 10);
    assert_eq!(out.status.code(), Some(3));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("ready") && text.contains("left in the background"),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn project_allow_rules_are_passed_on_only_from_a_trusted_folder() {
    let repo = verify_repo("trust-allow", "");
    std::fs::write(
        repo.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash"]}}"#,
    )
    .unwrap();
    let pre = || {
        let input = serde_json::json!({"session_id": "v", "cwd": repo, "tool_name": "Bash",
            "permission_mode": "default", "tool_input": {"command": "cargo test"}});
        hook_in(&repo, "pre-tool-use", input)
    };
    assert!(
        pre().contains(r#""permissionDecision":"allow""#),
        "{}",
        pre()
    );
    trust(&repo, false);
    assert_eq!(pre(), "");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
fn stop_hook(repo: &std::path::Path) -> serde_json::Value {
    let mut child = Command::new(HK)
        .args(["hook", "stop"])
        .env("HK_DATA_DIR", repo.parent().unwrap().join("data"))
        .env("CLAUDE_CONFIG_DIR", repo.parent().unwrap().join("claude"))
        .env("HK_CONFIG", "/nonexistent/hk.toml")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = serde_json::json!({"session_id": "v", "cwd": repo});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&text).unwrap()
    }
}

#[cfg(unix)]
#[test]
fn stop_sends_failing_tests_back_and_then_lets_go() {
    let name = "verify-block";
    let repo = verify_repo(
        name,
        "[verify]\nenabled = true\ncommands = [\"sh check.sh\"]\nmax_blocks = 2\n",
    );
    // A clean tree: nothing to check.
    assert!(stop_hook(&repo).is_null());

    // A passing change: silence.
    std::fs::write(repo.join("state.txt"), "ok, still\n").unwrap();
    assert!(stop_hook(&repo).is_null());

    // A failing change: the stop is sent back with the failure.
    std::fs::write(repo.join("state.txt"), "bad\n").unwrap();
    let v = stop_hook(&repo);
    assert_eq!(v["decision"], "block", "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(reason.contains("$ sh check.sh"), "{reason}");
    assert!(reason.contains("FAILED: state is not ok"), "{reason}");
    assert!(reason.ends_with(LESSON), "{reason}");

    // The next session is told the tree was left red.
    let start = Command::new(HK)
        .args(["hook", "session-start"])
        .env("HK_DATA_DIR", repo.parent().unwrap().join("data"))
        .env("HK_CONFIG", "/nonexistent/hk.toml")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = serde_json::json!({"session_id": "w", "cwd": repo, "source": "startup"});
    start
        .stdin
        .as_ref()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    let out = start.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("[hk] verify: `sh check.sh` was failing"),
        "{text}"
    );

    // Stopping again without touching anything goes through, with a notice.
    let v = stop_hook(&repo);
    assert!(v.get("decision").is_none(), "{v}");
    assert!(v["systemMessage"].as_str().unwrap().contains("still fail"));

    // Fixed: silence again.
    std::fs::write(repo.join("state.txt"), "ok now\n").unwrap();
    assert!(stop_hook(&repo).is_null());

    // The tally counts what the checks found: 2 passes, 1 stop sent back.
    let stats = Command::new(HK)
        .args(["verify", "--stats"])
        .env("HK_DATA_DIR", repo.parent().unwrap().join("data"))
        .output()
        .unwrap();
    let stats = String::from_utf8_lossy(&stats.stdout);
    assert!(stats.contains("Stop-time checks: 3"), "{stats}");
    assert!(stats.contains("sent back:   1"), "{stats}");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn stop_gives_up_after_max_blocks_and_on_timeout() {
    let name = "verify-limits";
    let repo = verify_repo(
        name,
        "[verify]\nenabled = true\ncommands = [\"sh check.sh\"]\nmax_blocks = 1\n",
    );
    std::fs::write(repo.join("state.txt"), "bad\n").unwrap();
    assert_eq!(stop_hook(&repo)["decision"], "block");
    // A second failing attempt in the same turn is one too many.
    std::fs::write(repo.join("state.txt"), "bad again\n").unwrap();
    let v = stop_hook(&repo);
    assert!(v.get("decision").is_none(), "{v}");
    assert!(v["systemMessage"].as_str().unwrap().contains("still fails"));

    // A check that outlives the limit never holds the stop back.
    std::fs::write(
        repo.join(".claude/hk.toml"),
        "[verify]\nenabled = true\ncommands = [\"sleep 30\"]\ntimeout_secs = 1\n",
    )
    .unwrap();
    let started = std::time::Instant::now();
    let v = stop_hook(&repo);
    assert!(started.elapsed().as_secs() < 10);
    assert!(v.get("decision").is_none(), "{v}");
    assert!(v["systemMessage"].as_str().unwrap().contains("not checked"));
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// A repo whose `verify.also` is `also` and whose tests are `commands`
/// (`None`: whatever `hk affected` finds, which for `state.txt` is nothing).
#[cfg(unix)]
fn also_repo(name: &str, commands: Option<&str>, also: &[&str], extra: &str) -> std::path::PathBuf {
    let quoted: Vec<String> = also.iter().map(|c| format!("{c:?}")).collect();
    let cmds = commands.map_or(String::new(), |c| format!("commands = [{c:?}]\n"));
    verify_repo(
        name,
        &format!("[verify]\n{cmds}also = [{}]\n{extra}", quoted.join(", ")),
    )
}

/// How many times a check that appends to `../ran.log` ran.
#[cfg(unix)]
fn ran(repo: &std::path::Path) -> usize {
    std::fs::read_to_string(repo.parent().unwrap().join("ran.log")).map_or(0, |t| t.lines().count())
}

/// The line a failure send-back ends with unless `verify.lesson = false`.
#[cfg(unix)]
const LESSON: &str = "If the cause is a rule no file in the repository states, add it to the project's instructions as a requirement a change must meet.";

#[cfg(unix)]
const MARK: &str = "echo x >> ../ran.log";

#[cfg(unix)]
#[test]
fn also_passing_lets_the_stop_through_silently() {
    // Tests pass, and `also` runs after them.
    let repo = also_repo("also-pass", Some("sh check.sh"), &[MARK], "");
    std::fs::write(repo.join("state.txt"), "ok, changed\n").unwrap();
    assert!(stop_hook(&repo).is_null());
    assert_eq!(ran(&repo), 1);
    // The same tree again is already judged: not run twice.
    assert!(stop_hook(&repo).is_null());
    assert_eq!(ran(&repo), 1);
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn also_runs_when_no_test_applies() {
    // Nothing for `hk affected` to run on a changed text file.
    let repo = also_repo("also-no-tests", None, &[MARK], "");
    std::fs::write(repo.join("state.txt"), "changed\n").unwrap();
    assert!(stop_hook(&repo).is_null());
    assert_eq!(ran(&repo), 1);
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());

    // A clean tree still runs nothing.
    let repo = also_repo("also-clean", None, &[MARK], "");
    assert!(stop_hook(&repo).is_null());
    assert_eq!(ran(&repo), 0);
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn also_exit_one_blocks_and_is_bounded_by_max_blocks() {
    let repo = also_repo(
        "also-fail",
        None,
        &["sh -c 'echo layout drifted; exit 1'"],
        "max_blocks = 1\n",
    );
    std::fs::write(repo.join("state.txt"), "a\n").unwrap();
    let v = stop_hook(&repo);
    assert_eq!(v["decision"], "block", "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.contains("$ sh -c 'echo layout drifted; exit 1'"),
        "{reason}"
    );
    assert!(reason.contains("layout drifted"), "{reason}");
    assert!(reason.ends_with(LESSON), "{reason}");
    // A second failing attempt is one too many: the stop goes through.
    std::fs::write(repo.join("state.txt"), "b\n").unwrap();
    let v = stop_hook(&repo);
    assert!(v.get("decision").is_none(), "{v}");
    assert!(v["systemMessage"].as_str().unwrap().contains("still fails"));
    // Counted like test failures.
    let stats = Command::new(HK)
        .args(["verify", "--stats"])
        .env("HK_DATA_DIR", repo.parent().unwrap().join("data"))
        .output()
        .unwrap();
    let stats = String::from_utf8_lossy(&stats.stdout);
    assert!(stats.contains("sent back:   1"), "{stats}");
    assert!(stats.contains("gave up:     1"), "{stats}");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn lesson_false_removes_the_line_from_both_kinds_of_failure() {
    for (name, commands, also) in [
        ("lesson-off-tests", Some("sh check.sh"), None),
        ("lesson-off-also", None, Some("sh -c 'exit 1'")),
    ] {
        let also: Vec<&str> = also.into_iter().collect();
        let repo = also_repo(name, commands, &also, "lesson = false\n");
        std::fs::write(repo.join("state.txt"), "bad\n").unwrap();
        let v = stop_hook(&repo);
        assert_eq!(v["decision"], "block", "{v}");
        let reason = v["reason"].as_str().unwrap();
        assert!(!reason.contains(LESSON), "{reason}");
        let _ = std::fs::remove_dir_all(repo.parent().unwrap());
    }
}

#[cfg(unix)]
#[test]
fn also_that_cannot_run_never_blocks() {
    for (i, cmd) in [
        "sh -c 'exit 2'",
        "sh -c 'exit 3'",
        "hk-no-such-tool check --now",
    ]
    .iter()
    .enumerate()
    {
        let repo = also_repo(&format!("also-unrun-{i}"), None, &[cmd], "");
        std::fs::write(repo.join("state.txt"), "a\n").unwrap();
        let v = stop_hook(&repo);
        assert!(v.get("decision").is_none(), "{cmd}: {v}");
        let msg = v["systemMessage"].as_str().unwrap();
        assert!(msg.contains("not checked") && msg.contains(cmd), "{msg}");
        assert_eq!(msg.lines().count(), 1, "{msg}");
        let stats = Command::new(HK)
            .args(["verify", "--stats"])
            .env("HK_DATA_DIR", repo.parent().unwrap().join("data"))
            .output()
            .unwrap();
        let stats = String::from_utf8_lossy(&stats.stdout);
        assert!(stats.contains("not checked: 1"), "{stats}");
        let _ = std::fs::remove_dir_all(repo.parent().unwrap());
    }
}

#[cfg(unix)]
#[test]
fn also_does_not_run_when_the_tests_fail() {
    let repo = also_repo("also-after-fail", Some("sh check.sh"), &[MARK], "");
    std::fs::write(repo.join("state.txt"), "bad\n").unwrap();
    let v = stop_hook(&repo);
    assert_eq!(v["decision"], "block", "{v}");
    assert!(v["reason"].as_str().unwrap().contains("$ sh check.sh"));
    assert_eq!(ran(&repo), 0);
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn also_shares_the_time_limit() {
    let repo = also_repo("also-timeout", None, &["sleep 30"], "timeout_secs = 1\n");
    std::fs::write(repo.join("state.txt"), "a\n").unwrap();
    let started = std::time::Instant::now();
    let v = stop_hook(&repo);
    assert!(started.elapsed().as_secs() < 10);
    assert!(v.get("decision").is_none(), "{v}");
    assert!(v["systemMessage"].as_str().unwrap().contains("not checked"));
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn also_empty_changes_nothing() {
    let repo = verify_repo("also-default", "[verify]\ncommands = [\"sh check.sh\"]\n");
    std::fs::write(repo.join("state.txt"), "ok, changed\n").unwrap();
    assert!(stop_hook(&repo).is_null());
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn manual_verify_runs_also_and_reports_it_in_the_exit_code() {
    let run = |repo: &std::path::Path| {
        let out = Command::new(HK)
            .arg("verify")
            .arg(repo)
            .env("HK_DATA_DIR", repo.parent().unwrap().join("data"))
            // Where the fixture says the person trusted the folder.
            .env("CLAUDE_CONFIG_DIR", repo.parent().unwrap().join("claude"))
            .env("HK_CONFIG", "/nonexistent/hk.toml")
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };
    for (i, (cmd, code)) in [
        ("sh -c 'exit 0'", 0),
        ("sh -c 'exit 1'", 1),
        ("sh -c 'exit 2'", 2),
    ]
    .iter()
    .enumerate()
    {
        let repo = also_repo(&format!("also-manual-{i}"), None, &[cmd], "");
        std::fs::write(repo.join("state.txt"), "a\n").unwrap();
        let (got, text) = run(&repo);
        assert_eq!(got, Some(*code), "{cmd}: {text}");
        let _ = std::fs::remove_dir_all(repo.parent().unwrap());
    }
}

#[cfg(unix)]
#[test]
fn a_check_turned_off_is_said_once_and_a_stranger_cannot_turn_it_off() {
    let repo = verify_repo("verify-off", "[verify]\nenabled = false\n");
    std::fs::write(repo.join("state.txt"), "bad\n").unwrap();
    let v = stop_hook(&repo);
    assert!(v["decision"].is_null(), "{v}");
    assert!(
        v["systemMessage"]
            .as_str()
            .unwrap()
            .contains("off in this folder"),
        "{v}"
    );
    assert!(stop_hook(&repo).is_null());

    // The same file in a cloned repository: the check runs as if it said nothing.
    trust(&repo, false);
    let lib = repo.join("src/lib.rs");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"cloned\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(&lib, "#[test]\nfn holds() {\n    assert!(true);\n}\n").unwrap();
    std::fs::write(repo.join(".gitignore"), "target\nCargo.lock\n").unwrap();
    commit_all(&repo);
    let session = serde_json::json!({"session_id": "v", "cwd": repo, "source": "startup"});
    hook_in(&repo, "session-start", session);
    std::fs::write(&lib, "#[test]\nfn holds() {\n    assert!(false);\n}\n").unwrap();
    assert_eq!(stop_hook(&repo)["decision"], "block");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn a_check_changed_during_the_session_is_said() {
    let toml = "[verify]\ncommands = [\"sh check.sh\"]\n";
    let repo = verify_repo("verify-changed", toml);
    session_begins(&repo);
    std::fs::write(repo.join("state.txt"), "bad\n").unwrap();
    let config = repo.join(".claude/hk.toml");
    let said = |toml: &str| {
        std::fs::write(&config, toml).unwrap();
        let v = stop_hook(&repo);
        v["systemMessage"].as_str().unwrap_or_default().to_string()
    };
    let m = said("[verify]\ncommands = [\"true\"]\n");
    assert!(
        m.contains("changed during this session") && m.contains("`true`"),
        "{m}"
    );
    let m = said("[verify]\nenabled = false\n");
    assert!(m.contains("off in this folder"), "{m}");
    // Said once for each change.
    assert!(stop_hook(&repo).is_null());
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
fn hook_in(repo: &std::path::Path, event: &str, input: serde_json::Value) -> String {
    let mut child = Command::new(HK)
        .args(["hook", event])
        .env("HK_DATA_DIR", repo.parent().unwrap().join("data"))
        .env("CLAUDE_CONFIG_DIR", repo.parent().unwrap().join("claude"))
        .env("HK_CONFIG", "/nonexistent/hk.toml")
        // Set when these tests run from a Claude Code hook (hk's own Stop
        // check): it names another project, whose rules would be read.
        .env_remove("CLAUDE_PROJECT_DIR")
        // Set in the sessions Relay opens: it turns the offers into notes.
        .env_remove("HK_COMPACT_MODE")
        // The temp-dir guard prints live free disk space, which changes between two
        // calls on a nearly full disk; keep it out of compared hook output.
        .env("CLAUDE_CODE_TMPDIR", "/nonexistent/claude-tmp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[cfg(unix)]
#[test]
fn compaction_gets_back_what_the_session_did() {
    let repo = verify_repo("session-memory", "");
    let data = repo.parent().unwrap().join("data");
    let edit = serde_json::json!({
        "session_id": "m", "cwd": repo, "tool_name": "Edit",
        "tool_input": {"file_path": repo.join("state.txt"), "old_string": "a", "new_string": "b"},
    });
    hook_in(&repo, "post-tool-use", edit);
    // A failing test run of the same session, through `hk run`.
    let test = "echo 'test result: FAILED. 1 passed; 2 failed; 0 ignored'; exit 101";
    let run = Command::new(HK)
        .args(["run", "--filter", "cargo_test", "--session", "m", "--"])
        .args(["sh", "-c", test])
        .env("HK_DATA_DIR", &data)
        .current_dir(&repo)
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(101));

    let start = |source: &str| {
        hook_in(
            &repo,
            "session-start",
            serde_json::json!({"session_id": "m", "cwd": repo, "source": source}),
        )
    };
    let fresh = start("startup");
    assert!(!fresh.contains("edited in this session"), "{fresh}");
    assert!(fresh.contains("commits: one per request"), "{fresh}");
    assert!(fresh.contains("hk why FILE:LINE"), "{fresh}");

    let after = start("compact");
    assert!(
        after.contains("[hk] edited in this session: state.txt"),
        "{after}"
    );
    assert!(after.contains("[hk] last test run: `sh -c"), "{after}");
    assert!(after.contains("2 failed"), "{after}");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn why_reads_the_commit_behind_a_line() {
    let repo = verify_repo("why", "");
    let why = |target: &str| {
        let out = Command::new(HK)
            .args(["why", target])
            .current_dir(&repo)
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };
    let (code, text) = why("state.txt:1");
    assert_eq!(code, Some(0));
    assert!(
        text.contains(" init") && text.contains("[1 line(s)]"),
        "{text}"
    );
    assert!(why("state.txt").1.contains(" init"));
    assert_eq!(why("missing.txt").0, Some(1));
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn stop_checks_that_untested_files_compile_and_says_so() {
    if Command::new("python3").arg("--version").output().is_err() {
        return;
    }
    let repo = verify_repo("verify-untested", "");
    // A Python file no test covers, with a syntax error: sent back.
    std::fs::write(repo.join("tool.py"), "def f(:\n    pass\n").unwrap();
    let v = stop_hook(&repo);
    assert_eq!(v["decision"], "block", "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.contains("ast.parse") && reason.contains(" tool.py"),
        "{reason}"
    );
    assert!(!repo.join("__pycache__").exists());
    assert!(reason.contains("SyntaxError"), "{reason}");

    // Fixed: the stop goes through, and the user is told nothing tests it.
    std::fs::write(repo.join("tool.py"), "def f():\n    pass\n").unwrap();
    let v = stop_hook(&repo);
    assert!(v.get("decision").is_none(), "{v}");
    let msg = v["systemMessage"].as_str().unwrap();
    assert!(msg.contains("no test covers tool.py"), "{msg}");
    assert!(msg.contains("only checked that they compile"), "{msg}");

    // The same tree again: already judged, nothing said.
    assert!(stop_hook(&repo).is_null());
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn compaction_gets_back_what_the_user_asked() {
    let repo = verify_repo("session-prompts", "");
    let data = repo.parent().unwrap().join("data");
    let say = |p: &str| {
        hook_in(
            &repo,
            "user-prompt-submit",
            serde_json::json!({"session_id": "p", "cwd": repo, "prompt": p}),
        )
    };
    say("add a retry to the uploader\nand keep the api_key=abcd1234efgh5678 out of logs");
    say("/compact");
    say("ok");
    say("now write the docs");
    // Recorded privately, with the secret masked.
    let f = data.join("session/p.prompts");
    let raw = std::fs::read_to_string(&f).unwrap();
    assert!(!raw.contains("abcd1234efgh5678"), "{raw}");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(f.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");
    }
    let start = |source: &str| {
        hook_in(
            &repo,
            "session-start",
            serde_json::json!({"session_id": "p", "cwd": repo, "source": source}),
        )
    };
    let fresh = start("startup");
    assert!(!fresh.contains("what the user asked"), "{fresh}");
    // Open requests are listed already: they are not said twice.
    let after = start("compact");
    assert!(!after.contains("what the user asked"), "{after}");
    assert_eq!(after.matches("add a retry to the uploader").count(), 1);
    assert_eq!(after.matches("now write the docs").count(), 1);
    // Closed ones are only in what was asked.
    for id in ["1", "2"] {
        let (code, out, _) = hk_in(
            &repo,
            &["requests", "done", id, "--evidence", "x", "--here"],
        );
        assert_eq!(code, 0, "{out}");
    }
    let after = start("compact");
    assert!(
        after.contains("[hk] what the user asked in this session (verbatim, cut):"),
        "{after}"
    );
    let a = after.find("add a retry to the uploader and keep").unwrap();
    let b = after.find("  - now write the docs").unwrap();
    assert!(a < b, "{after}");
    assert!(
        !after.contains("/compact") && !after.contains("  - ok"),
        "{after}"
    );
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[test]
fn repo_map_says_how_to_start_the_app() {
    let root = std::env::temp_dir().join(format!("hk-run-cmd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{"scripts":{"dev":"vite","test":"vitest"}}"#,
    )
    .unwrap();
    std::fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
    let cwd = root.to_string_lossy().replace('\\', "\\\\");
    let (code, out) = hook("session-start", &format!(r#"{{"cwd":"{cwd}"}}"#));
    assert_eq!(code, 0);
    assert!(out.contains("run=`pnpm run dev`"), "{out}");

    // No dev or start script: nothing is guessed.
    std::fs::write(root.join("package.json"), r#"{"scripts":{"test":"x"}}"#).unwrap();
    let (_, out) = hook("session-start", &format!(r#"{{"cwd":"{cwd}"}}"#));
    let _ = std::fs::remove_dir_all(&root);
    assert!(out.contains("test=`"), "{out}");
    assert!(!out.contains("run=`"), "{out}");
}

#[cfg(unix)]
#[test]
fn stop_names_changed_lines_no_test_executes() {
    // Needs pytest and pytest-cov; where they are missing there is nothing to test.
    let has = |m: &str| {
        Command::new("python3")
            .args(["-c", &format!("import {m}")])
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !has("pytest") || !has("pytest_cov") {
        return;
    }
    let repo = verify_repo("verify-coverage", "[verify]\ncoverage = true\n");
    let data = repo.parent().unwrap().join("data");
    std::fs::write(
        repo.join("calc.py"),
        "def add(a, b):\n    return a + b\n\n\ndef sub(a, b):\n    return a - b\n",
    )
    .unwrap();
    let test = "from calc import add, sub\n\n\ndef test_add():\n    assert add(1, 2) == 3\n";
    std::fs::write(repo.join("test_calc.py"), test).unwrap();

    // The tests pass, but nothing runs `sub`: sent back with the exact lines.
    let v = stop_hook(&repo);
    assert_eq!(v["decision"], "block", "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.contains("no test executes these changed lines: calc.py:6"),
        "{reason}"
    );
    assert!(reason.contains("Add a test that covers them"), "{reason}");
    assert!(!reason.contains(LESSON), "{reason}");

    // Nothing is left in the project, nor in the data folder.
    assert!(!repo.join(".coverage").exists());
    let left: Vec<_> = std::fs::read_dir(data.join("verify"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("cov"))
        .collect();
    assert!(left.is_empty(), "{left:?}");

    // The same tree again is already judged: the stop goes through, said once.
    let v = stop_hook(&repo);
    assert!(v.get("decision").is_none(), "{v}");
    assert!(
        v["systemMessage"]
            .as_str()
            .unwrap()
            .contains("no test executes"),
        "{v}"
    );

    // The missing test is written: silent pass.
    let both = format!("{test}\n\ndef test_sub():\n    assert sub(3, 1) == 2\n");
    std::fs::write(repo.join("test_calc.py"), both).unwrap();
    let v = stop_hook(&repo);
    assert!(v.is_null(), "{v}");
    assert!(!repo.join(".coverage").exists());

    let stats = Command::new(HK)
        .args(["verify", "--stats"])
        .env("HK_DATA_DIR", &data)
        .output()
        .unwrap();
    let stats = String::from_utf8_lossy(&stats.stdout);
    assert!(stats.contains("uncovered:   1"), "{stats}");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// The coverage flow for a JS/TS runner: the first stop names the unrun
/// changed line, the second says it once more, adding the test passes.
/// `HK_TEST_JS_MODULES` must name a `node_modules` folder holding the runner
/// (and `@vitest/coverage-v8` for vitest); without it there is nothing to test.
#[cfg(unix)]
fn js_coverage_flow(name: &str, pkg: &str, src: (&str, &str, u32), test: (&str, &str, &str)) {
    let Some(modules) = std::env::var_os("HK_TEST_JS_MODULES").map(std::path::PathBuf::from) else {
        return;
    };
    if !modules.is_dir() {
        return;
    }
    let repo = verify_repo(name, "[verify]\ncoverage = true\n");
    let data = repo.parent().unwrap().join("data");
    std::os::unix::fs::symlink(&modules, repo.join("node_modules")).unwrap();
    std::fs::write(repo.join(".gitignore"), "node_modules\n").unwrap();
    std::fs::write(repo.join("package.json"), pkg).unwrap();
    std::fs::write(repo.join(src.0), src.1).unwrap();
    let (test_name, first, both) = test;
    std::fs::write(repo.join(test_name), first).unwrap();

    let v = stop_hook(&repo);
    assert_eq!(v["decision"], "block", "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.contains(&format!(
            "no test executes these changed lines: {}:6",
            src.0
        )),
        "{reason}"
    );

    // Nothing is left in the project (no coverage folder), nor in the data folder.
    assert!(!repo.join("coverage").exists());
    let left: Vec<_> = std::fs::read_dir(data.join("verify"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("cov"))
        .collect();
    assert!(left.is_empty(), "{left:?}");

    std::fs::write(repo.join(test_name), both).unwrap();
    let v = stop_hook(&repo);
    assert!(v.is_null(), "{v}");
    assert!(!repo.join("coverage").exists());
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn stop_names_changed_lines_no_vitest_test_executes() {
    js_coverage_flow(
        "verify-coverage-vitest",
        "{\"devDependencies\":{\"vitest\":\"*\"}}\n",
        (
            "calc.ts",
            "export function add(a: number, b: number) {\n  return a + b;\n}\n\nexport function sub(a: number, b: number) {\n  return a - b;\n}\n",
            6,
        ),
        (
            "calc.test.ts",
            "import { test, expect } from 'vitest';\nimport { add } from './calc';\ntest('add', () => { expect(add(1, 2)).toBe(3); });\n",
            "import { test, expect } from 'vitest';\nimport { add, sub } from './calc';\ntest('add', () => { expect(add(1, 2)).toBe(3); });\ntest('sub', () => { expect(sub(3, 1)).toBe(2); });\n",
        ),
    );
}

#[cfg(unix)]
#[test]
fn stop_names_changed_lines_no_jest_test_executes() {
    js_coverage_flow(
        "verify-coverage-jest",
        "{\"devDependencies\":{\"jest\":\"*\"},\"jest\":{\"coverageThreshold\":{\"global\":{\"lines\":100}}}}\n",
        (
            "calc.js",
            "exports.add = (a, b) => {\n  return a + b;\n};\nexports.sub = (a, b) => {\n  return a - b;\n};\n",
            5,
        ),
        (
            "calc.test.js",
            "const { add } = require('./calc');\ntest('add', () => expect(add(1, 2)).toBe(3));\n",
            "const { add, sub } = require('./calc');\ntest('add', () => expect(add(1, 2)).toBe(3));\ntest('sub', () => expect(sub(3, 1)).toBe(2));\n",
        ),
    );
}

/// Whether `python3 -m pytest` works here; the pytest tests below have
/// nothing to run without it.
#[cfg(unix)]
fn has_pytest() -> bool {
    Command::new("python3")
        .args(["-c", "import pytest"])
        .output()
        .is_ok_and(|o| o.status.success())
}

#[cfg(unix)]
fn write_files(repo: &std::path::Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        let p = repo.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
}

/// A `src/` layout the project never installs: its own test command is
/// `PYTHONPATH=src python3 -m pytest`, so bare `pytest` cannot import the
/// package. That is not a test failure, and a real one must still count.
#[cfg(unix)]
#[test]
fn stop_runs_src_layout_tests_that_bare_pytest_cannot_import() {
    if !has_pytest() {
        return;
    }
    let repo = verify_repo("verify-src-layout", "");
    let test = "from tally.calc import add\n\n\ndef test_add():\n    assert add(1, 2) == 3\n";
    write_files(
        &repo,
        &[
            (
                "Makefile",
                "test:\n\tPYTHONPATH=src python3 -m pytest -q tests\n",
            ),
            ("src/tally/__init__.py", ""),
            ("src/tally/calc.py", "def add(a, b):\n    return a + b\n"),
            ("tests/test_calc.py", test),
        ],
    );
    let out = Command::new(HK)
        .arg("affected")
        .arg(&repo)
        .env("HK_CONFIG", "/nonexistent/hk.toml")
        .output()
        .unwrap();
    let cmd = String::from_utf8_lossy(&out.stdout);
    assert!(
        cmd.starts_with("PYTHONPATH=")
            && cmd.contains("/src")
            && cmd.contains("pytest tests/test_calc.py"),
        "{cmd}"
    );

    // The tests ran and passed: the stop goes through, and says nothing.
    let v = stop_hook(&repo);
    assert!(v.is_null(), "{v}");

    // A real failure in the same layout is still sent back, as a failure.
    write_files(
        &repo,
        &[(
            "src/tally/calc.py",
            "def add(a, b):\n    return a + b + 1\n",
        )],
    );
    let v = stop_hook(&repo);
    assert_eq!(v["decision"], "block", "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(reason.contains("assert add(1, 2) == 3"), "{reason}");
    assert!(!reason.contains("ModuleNotFoundError"), "{reason}");

    // So is a module that no longer parses: a collection error is not "could
    // not run", it is the change breaking its own tests.
    write_files(&repo, &[("src/tally/calc.py", "def add(:\n")]);
    let v = stop_hook(&repo);
    assert_eq!(v["decision"], "block", "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.contains("ERROR collecting tests/test_calc.py"),
        "{reason}"
    );
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// A module at the root, its test in `tests/` without a `conftest.py`: the
/// same failure to import, through a different layout.
#[cfg(unix)]
#[test]
fn stop_runs_root_module_tests_that_bare_pytest_cannot_import() {
    if !has_pytest() {
        return;
    }
    let repo = verify_repo("verify-flat-layout", "");
    write_files(
        &repo,
        &[
            ("billing.py", "def total(a, b):\n    return a + b\n"),
            (
                "tests/test_billing.py",
                "from billing import total\n\n\ndef test_total():\n    assert total(1, 2) == 3\n",
            ),
        ],
    );
    assert!(stop_hook(&repo).is_null());
    write_files(&repo, &[("billing.py", "def total(a, b):\n    return 0\n")]);
    let v = stop_hook(&repo);
    assert_eq!(v["decision"], "block", "{v}");
    assert!(
        v["reason"]
            .as_str()
            .unwrap()
            .contains("assert total(1, 2) == 3"),
        "{v}"
    );
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// pytest exits 5 when it collected nothing (a changed test file with only
/// helpers, or whose tests are all deselected): nothing ran, so nothing failed.
#[cfg(unix)]
#[test]
fn stop_does_not_block_on_a_test_file_that_ran_no_tests() {
    if !has_pytest() {
        return;
    }
    let repo = verify_repo("verify-no-tests", "");
    write_files(
        &repo,
        &[("tests/test_helpers.py", "def helper():\n    return 1\n")],
    );
    let v = stop_hook(&repo);
    assert!(v.get("decision").is_none(), "{v}");
    let msg = v["systemMessage"].as_str().unwrap();
    assert!(
        msg.contains("not checked") && msg.contains("ran no tests"),
        "{msg}"
    );
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// jest exits 1 when no test relates to the changed file, which says nothing
/// about the code. Needs `HK_TEST_JS_MODULES` (see `js_coverage_flow`) with jest.
#[cfg(unix)]
#[test]
fn stop_does_not_block_when_jest_finds_no_related_test() {
    let Some(modules) = std::env::var_os("HK_TEST_JS_MODULES").map(std::path::PathBuf::from) else {
        return;
    };
    if !modules.join("jest").is_dir() {
        return;
    }
    let repo = verify_repo("verify-jest-unrelated", "");
    std::os::unix::fs::symlink(&modules, repo.join("node_modules")).unwrap();
    std::fs::write(repo.join(".gitignore"), "node_modules\n").unwrap();
    write_files(
        &repo,
        &[
            ("package.json", "{\"devDependencies\":{\"jest\":\"*\"}}\n"),
            ("a.js", "exports.a = 1;\n"),
            (
                "a.test.js",
                "test('a', () => expect(require('./a').a).toBe(1));\n",
            ),
        ],
    );
    let git = |args: &[&str]| {
        Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&repo)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
    };
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "jest"]);
    // A file no test imports: nothing related, nothing failed.
    write_files(&repo, &[("b.js", "exports.b = 2;\n")]);
    let v = stop_hook(&repo);
    assert!(v.get("decision").is_none(), "{v}");
    // A test that fails because of the change is still sent back.
    write_files(&repo, &[("a.js", "exports.a = 2;\n")]);
    let v = stop_hook(&repo);
    assert_eq!(v["decision"], "block", "{v}");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

// --- compaction at a good moment ------------------------------------------

/// `YYYY-MM-DDTHH:MM:SS.000Z` for unix seconds (civil-from-days).
#[cfg(unix)]
fn iso(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let t = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z",
        t / 3600,
        t % 3600 / 60,
        t % 60
    )
}

#[cfg(unix)]
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// One assistant entry of a transcript: `tokens` of context, written `age`
/// seconds ago.
#[cfg(unix)]
fn assistant_line(tokens: u64, age: u64) -> String {
    serde_json::json!({
        "type": "assistant",
        "timestamp": iso(unix_now() - age),
        "message": {"model": "claude-test", "content": [{"type": "text", "text": "ok"}],
            "usage": {"input_tokens": 10, "cache_read_input_tokens": tokens - 10,
                "cache_creation_input_tokens": 0, "output_tokens": 5,
                "cache_creation": {"ephemeral_5m_input_tokens": 1, "ephemeral_1h_input_tokens": 0}}},
    })
    .to_string()
}

#[cfg(unix)]
fn transcript(repo: &std::path::Path, lines: &[String]) -> std::path::PathBuf {
    let f = repo.parent().unwrap().join("transcript.jsonl");
    std::fs::write(&f, lines.join("\n") + "\n").unwrap();
    f
}

/// What the Stop hook prints for `session`, as JSON (`Null` for nothing).
#[cfg(unix)]
fn stop_with(
    repo: &std::path::Path,
    session: &str,
    transcript: &std::path::Path,
    active: bool,
) -> serde_json::Value {
    let out = hook_in(
        repo,
        "stop",
        serde_json::json!({"session_id": session, "cwd": repo, "transcript_path": transcript,
            "stop_hook_active": active}),
    );
    if out.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&out).unwrap()
    }
}

/// `hk <args>` against the repo's data folder: (exit code, stdout, stderr).
#[cfg(unix)]
fn hk_in(repo: &std::path::Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(HK)
        .args(args)
        .current_dir(repo)
        .env("HK_DATA_DIR", repo.parent().unwrap().join("data"))
        .env("CLAUDE_CONFIG_DIR", repo.parent().unwrap().join("claude"))
        .env("HK_CONFIG", "/nonexistent/hk.toml")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("HK_COMPACT_MODE")
        .output()
        .unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[cfg(unix)]
fn compact_repo(name: &str, toml: &str) -> std::path::PathBuf {
    let repo = verify_repo(name, &format!("[verify]\nenabled = false\n{toml}"));
    hk_in(&repo, &["compact", "loaded", "--session", "s"]);
    repo
}

#[cfg(unix)]
fn session_files(repo: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(repo.parent().unwrap().join("data/session"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[cfg(unix)]
#[test]
fn compact_is_silent_and_writes_nothing_below_the_threshold() {
    let repo = verify_repo("compact-below", "[verify]\nenabled = false\n");
    let t = transcript(&repo, &[assistant_line(60_000, 5)]);
    assert!(stop_with(&repo, "s", &t, false).is_null());
    let data = repo.parent().unwrap().join("data");
    assert!(!data.join("session").exists() && !data.join("compact").exists());
    // A transcript that is missing, garbled or has no usage: nothing happens.
    for lines in [
        vec!["not json".to_string()],
        vec![r#"{"type":"assistant","message":{"usage":{"input_tokens":0}}}"#.to_string()],
        vec![
            r#"{"type":"assistant","isApiErrorMessage":true,"message":{"usage":{"input_tokens":500000}}}"#
                .to_string(),
        ],
    ] {
        let t = transcript(&repo, &lines);
        assert!(stop_with(&repo, "s", &t, false).is_null());
    }
    assert!(stop_with(&repo, "s", &repo.join("nope.jsonl"), false).is_null());
    assert!(!data.join("session").exists() && !data.join("compact").exists());
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn worth_at_a_clean_break_offers_the_tool_once_with_the_numbers() {
    let repo = compact_repo("compact-worth", "");
    let t = transcript(&repo, &[assistant_line(120_000, 5)]);
    let v = stop_with(&repo, "s", &t, false);
    assert_eq!(v["decision"], "block", "{v}");
    let r = v["reason"].as_str().unwrap();
    assert!(
        r.contains("context 120k tokens (60% of the 200k window), cache warm"),
        "{r}"
    );
    assert!(r.contains("pays for itself after ~6 more turns"), "{r}");
    assert!(
        r.contains("mcp__hook-n-hooks__compact") && r.contains("the call is yours"),
        "{r}"
    );
    // The stop that follows the block, and a later stop at the same level: through.
    assert!(stop_with(&repo, "s", &t, true).is_null());
    assert!(stop_with(&repo, "s", &t, false).is_null());
    // Another session has its own counters.
    hk_in(&repo, &["compact", "loaded", "--session", "other"]);
    assert_eq!(stop_with(&repo, "other", &t, false)["decision"], "block");
    let stats = hk_in(&repo, &["compact", "stats"]).1;
    assert!(stats.contains("asked:      2"), "{stats}");
    assert!(
        stats.contains("level=worth tokens=120000 window=200000 cache=warm"),
        "{stats}"
    );
    assert!(stats.contains("compaction followed: no"), "{stats}");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn a_cold_cache_stops_worth_but_not_pressing() {
    let repo = compact_repo("compact-cold", "");
    let old = transcript(&repo, &[assistant_line(120_000, 3600)]);
    assert!(stop_with(&repo, "s", &old, false).is_null());
    assert!(session_files(&repo).iter().all(|f| f != "s.compact"));
    let old = transcript(&repo, &[assistant_line(170_000, 3600)]);
    let v = stop_with(&repo, "s", &old, false);
    assert_eq!(v["decision"], "block", "{v}");
    let r = v["reason"].as_str().unwrap();
    assert!(r.contains("cache cold") && r.contains("filling up"), "{r}");
    // A payback beyond `max_payback_turns` is no advice at the first level.
    let repo2 = compact_repo("compact-horizon", "[compact]\nmax_payback_turns = 3\n");
    let t = transcript(&repo2, &[assistant_line(120_000, 5)]);
    assert!(stop_with(&repo2, "s", &t, false).is_null());
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
    let _ = std::fs::remove_dir_all(repo2.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn without_the_module_or_in_suggest_mode_only_the_person_is_told() {
    // No `hk compact loaded`: the Claude Code build never ran the module.
    let repo = verify_repo("compact-nomod", "[verify]\nenabled = false\n");
    let t = transcript(&repo, &[assistant_line(120_000, 5)]);
    let v = stop_with(&repo, "s", &t, false);
    assert!(v.get("decision").is_none(), "{v}");
    assert_eq!(
        v["systemMessage"],
        "hk: context at 120k tokens (60%), cache warm. A good moment to run /compact."
    );
    let repo2 = compact_repo("compact-suggest", "[compact]\nmode = \"suggest\"\n");
    let t = transcript(&repo2, &[assistant_line(120_000, 5)]);
    let v = stop_with(&repo2, "s", &t, false);
    assert!(
        v.get("decision").is_none() && v["systemMessage"].is_string(),
        "{v}"
    );
    assert_eq!(hk_in(&repo2, &["compact", "mode"]).1.trim(), "suggest");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
    let _ = std::fs::remove_dir_all(repo2.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn enabled_false_turns_everything_off() {
    let repo = compact_repo("compact-off", "[compact]\nenabled = false\n");
    let t = transcript(&repo, &[assistant_line(190_000, 5)]);
    assert!(stop_with(&repo, "s", &t, false).is_null());
    let (code, _, err) = hk_in(
        &repo,
        &["compact", "request", "--session", "s", "--why", "x"],
    );
    assert_eq!(code, 1, "{err}");
    assert_eq!(hk_in(&repo, &["compact", "mode"]).1.trim(), "off");
    let start = hook_in(
        &repo,
        "session-start",
        serde_json::json!({"session_id": "s", "cwd": repo, "source": "compact"}),
    );
    assert!(!start.contains("[hk] memory you asked to keep"), "{start}");
    assert!(!session_files(&repo)
        .iter()
        .any(|f| f.ends_with(".compact") || f.ends_with(".request")));
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn verify_goes_first_and_is_not_run_again_after_the_offer() {
    let repo = also_repo("compact-verify", Some("sh check.sh"), &[MARK], "");
    // Rewrite the config: verify on, compact left at its defaults.
    hk_in(&repo, &["compact", "loaded", "--session", "s"]);
    let t = transcript(&repo, &[assistant_line(170_000, 5)]);
    // A failing change: verify sends the stop back; compact stays out of that stop.
    std::fs::write(repo.join("state.txt"), "bad\n").unwrap();
    let v = stop_with(&repo, "s", &t, false);
    assert_eq!(v["decision"], "block");
    assert!(
        v["reason"].as_str().unwrap().starts_with("hk verify:"),
        "{v}"
    );
    // A later stop on the same red tree: the notice, and now the offer.
    let v = stop_with(&repo, "s", &t, false);
    assert!(
        v["reason"].as_str().unwrap().starts_with("hk compact:"),
        "{v}"
    );
    assert!(
        v["systemMessage"].as_str().unwrap().contains("still fail"),
        "{v}"
    );

    // A passing change at a clean break: verify runs once, the offer follows,
    // and the stop after the offer does not run verify again.
    let repo = also_repo("compact-verify2", Some("sh check.sh"), &[MARK], "");
    hk_in(&repo, &["compact", "loaded", "--session", "s"]);
    let t = transcript(&repo, &[assistant_line(120_000, 5)]);
    std::fs::write(repo.join("state.txt"), "ok, changed\n").unwrap();
    let v = stop_with(&repo, "s", &t, false);
    assert!(
        v["reason"].as_str().unwrap().starts_with("hk compact:"),
        "{v}"
    );
    assert_eq!(ran(&repo), 1);
    assert!(stop_with(&repo, "s", &t, true).is_null());
    assert_eq!(ran(&repo), 1, "verify must not run again for the same tree");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn the_request_is_kept_masked_handed_once_and_put_back_once() {
    let repo = compact_repo("compact-flow", "");
    let say = |p: &str| {
        hook_in(
            &repo,
            "user-prompt-submit",
            serde_json::json!({"session_id": "s", "cwd": repo, "prompt": p}),
        )
    };
    say("add a retry to the uploader");
    let keep = "decided: sqlite\nDB_PASSWORD=hunter2hunter2\n-----BEGIN OPENSSH PRIVATE KEY-----\nAAAAB3NzaC1yc2E\n-----END OPENSSH PRIVATE KEY-----\ndead end: redis";
    let transcript = transcript(&repo, &[assistant_line(120_000, 5)]);
    let (code, out, err) = hk_in(
        &repo,
        &[
            "compact",
            "request",
            "--session",
            "s",
            "--why",
            "between\ntasks",
            "--keep",
            keep,
            "--then",
            "write the docs",
            "--transcript",
            transcript.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("ok: the compaction runs when this turn ends"),
        "{out}"
    );
    assert!(
        out.contains("context 120k tokens (60% of the 200k window), cache warm"),
        "{out}"
    );
    let stored =
        std::fs::read_to_string(repo.parent().unwrap().join("data/session/s.request")).unwrap();
    assert!(
        !stored.contains("hunter2") && !stored.contains("AAAAB3"),
        "{stored}"
    );
    // An empty `why` is refused with what to fix.
    assert_eq!(
        hk_in(
            &repo,
            &["compact", "request", "--session", "s", "--why", " "]
        )
        .0,
        1
    );

    // The module is handed the instructions once; then it is told to wait.
    let next = |s: &str| -> serde_json::Value {
        serde_json::from_str(&hk_in(&repo, &["compact", "next", "--session", s]).1).unwrap()
    };
    let n = next("s");
    assert_eq!(n["action"], "submit");
    let ins = n["instructions"].as_str().unwrap();
    assert!(
        ins.contains("decided: sqlite") && ins.contains("  - add a retry to the uploader"),
        "{ins}"
    );
    assert!(!ins.contains("hunter2"), "{ins}");
    assert!(n["line"].as_str().unwrap().starts_with("/compact "));
    let n = next("s");
    assert!(n.get("action").is_none() && n["wait"] == true, "{n}");
    // Another session sees nothing of it, before or after a compaction.
    assert_eq!(next("other")["wait"], false);
    let start = |session: &str| {
        hook_in(
            &repo,
            "session-start",
            serde_json::json!({"session_id": session, "cwd": repo, "source": "compact"}),
        )
    };
    assert!(!start("other").contains("[hk] memory you asked to keep"));

    // After the compaction: `keep` is put back, once.
    let after = start("s");
    let h = "[hk] memory you asked to keep before this compaction (continue from here):\ndecided: sqlite";
    assert!(
        after.contains(h) && after.contains("dead end: redis"),
        "{after}"
    );
    assert!(
        !after.contains("hunter2") && !after.contains("AAAAB3"),
        "{after}"
    );
    assert!(!start("s").contains("[hk] memory you asked to keep"));
    // `then` reaches the module once, as the agent's own words.
    let n = next("s");
    assert_eq!(n["action"], "continue");
    assert_eq!(
        n["text"],
        "[hk] your own prompt to yourself, written before the compaction: write the docs"
    );
    assert_eq!(next("s")["wait"], false);
    assert!(next("s").get("action").is_none());
    let stats = hk_in(&repo, &["compact", "stats"]).1;
    for want in ["requested:  1", "put back:   1", "continued:  1"] {
        assert!(stats.contains(want), "{stats}");
    }
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn an_old_request_is_not_put_back_and_a_compaction_without_one_changes_nothing() {
    let repo = compact_repo("compact-old", "");
    let session = repo.parent().unwrap().join("data/session");
    std::fs::create_dir_all(&session).unwrap();
    let old = unix_now() - 7 * 3600;
    std::fs::write(
        session.join("s.request"),
        format!(
            r#"{{"at":{old},"why":"w","keep":"stale memory","then":"","phase":"asked","ran":0}}"#
        ),
    )
    .unwrap();
    let start = |toml: &str| {
        std::fs::write(
            repo.join(".claude/hk.toml"),
            format!("[verify]\nenabled = false\n{toml}"),
        )
        .unwrap();
        hook_in(
            &repo,
            "session-start",
            serde_json::json!({"session_id": "s", "cwd": repo, "source": "compact"}),
        )
    };
    let with = start("[compact]\nenabled = true\n");
    assert!(!with.contains("stale memory"), "{with}");
    assert!(!session.join("s.request").exists());
    // Exactly the output of a build without the feature.
    let without = start("[compact]\nenabled = false\n");
    assert_eq!(with, without);
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn a_new_climb_after_a_compaction_may_be_offered_again() {
    let repo = compact_repo("compact-again", "");
    let write_big = || transcript(&repo, &[assistant_line(120_000, 5)]);
    let big = write_big();
    assert_eq!(stop_with(&repo, "s", &big, false)["decision"], "block");
    // The context drops (a compaction hk may not have seen): the counters re-arm,
    // but the cooldown still holds for 30 minutes.
    let small = transcript(&repo, &[assistant_line(30_000, 5)]);
    assert!(stop_with(&repo, "s", &small, false).is_null());
    let big = write_big();
    assert!(stop_with(&repo, "s", &big, false).is_null());
    // Age the cooldown out of the state file: the next climb is offered again.
    let f = repo.parent().unwrap().join("data/session/s.compact");
    let text = std::fs::read_to_string(&f).unwrap();
    let old = unix_now() - 3600;
    let text: String = text
        .lines()
        .map(|l| {
            if l.starts_with("last=") {
                format!("last={old}\n")
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    std::fs::write(&f, text).unwrap();
    assert_eq!(stop_with(&repo, "s", &big, false)["decision"], "block");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn only_the_end_of_a_huge_transcript_is_read() {
    let repo = compact_repo("compact-huge", "");
    let f = repo.parent().unwrap().join("huge.jsonl");
    {
        let file = std::fs::File::create(&f).unwrap();
        file.set_len(300 * 1024 * 1024).unwrap(); // sparse: 300 MB without the disk
    }
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().append(true).open(&f).unwrap();
        writeln!(file, "{{\"type\":\"user\"}}").unwrap();
        writeln!(file, "{}", assistant_line(120_000, 5)).unwrap();
    }
    let started = std::time::Instant::now();
    let v = stop_with(&repo, "s", &f, false);
    assert_eq!(v["decision"], "block", "{v}");
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn prune_deletes_the_compaction_files_with_the_rest() {
    let repo = compact_repo("compact-prune", "");
    let session = repo.parent().unwrap().join("data/session");
    std::fs::create_dir_all(&session).unwrap();
    let week_old = std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86_400);
    for name in ["x.compact", "x.request", "x.module", "x.prompts"] {
        let f = std::fs::File::create(session.join(name)).unwrap();
        f.set_modified(week_old).unwrap();
    }
    hook_in(
        &repo,
        "session-start",
        serde_json::json!({"session_id": "s", "cwd": repo, "source": "startup"}),
    );
    assert!(
        !session_files(&repo).iter().any(|f| f.starts_with("x.")),
        "{:?}",
        session_files(&repo)
    );
    // The module's marker of the live session (written just now) stays.
    assert!(session_files(&repo).contains(&"s.module".to_string()));
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// Run `hk <args>` in `cwd` with its own data dir, `stdin` as hook input.
fn hk_ledger(cwd: &std::path::Path, data: &std::path::Path, args: &[&str], stdin: &str) -> String {
    hk_as("", cwd, data, args, stdin)
}

/// `hk` as Claude Code's Bash tool runs it in `session` (empty: a terminal).
fn hk_as(
    session: &str,
    cwd: &std::path::Path,
    data: &std::path::Path,
    args: &[&str],
    stdin: &str,
) -> String {
    let mut child = Command::new(HK)
        .args(args)
        .current_dir(cwd)
        .env("HK_DATA_DIR", data)
        .env("HK_CONFIG", data.join("hk.toml"))
        .env("CLAUDE_CODE_SESSION_ID", session)
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("HK_COMPACT_MODE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_session_keeps_its_ledger_when_its_shell_moves() {
    let base = data_dir("requests-moved");
    let (home, other, data) = (base.join("home"), base.join("other"), base.join("data"));
    for d in [&home, &other] {
        std::fs::create_dir_all(d.join(".git")).unwrap();
    }
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("hk.toml"), "[suggest]\nenabled = false\n").unwrap();
    let ask = |cwd: &std::path::Path, session: &str, prompt: &str| {
        let ev = serde_json::json!({"session_id": session, "cwd": cwd, "prompt": prompt});
        hk_ledger(cwd, &data, &["hook", "user-prompt-submit"], &ev.to_string());
    };
    ask(&other, "s2", "a request of the other project");
    ask(&home, "s1", "update everything");
    ask(&other, "s1", "and publish the release");
    let list = |cwd: &std::path::Path, session: &str, args: &[&str]| {
        let mut a = vec!["requests"];
        a.extend_from_slice(args);
        hk_as(session, cwd, &data, &a, "")
    };
    let mine = list(&other, "s1", &[]);
    assert!(
        mine.contains("#1 ") && mine.contains("update everything"),
        "{mine}"
    );
    assert!(mine.contains("#2 ") && mine.contains("publish the release"));
    assert_eq!(
        list(&other, "s1", &["done", "2", "--evidence", "v1"]),
        "#2 done\n"
    );
    // The project's own ledger: with --here, from a terminal, or from a
    // session no hook has seen.
    for (session, args) in [("s1", &["--here"][..]), ("", &[]), ("unknown", &[])] {
        let here = list(&other, session, args);
        assert!(
            here.contains("#1 ") && here.contains("of the other project"),
            "{session}: {here}"
        );
        assert!(!here.contains("update everything"), "{here}");
    }
    // A pinned project that was deleted falls back to the current one.
    std::fs::remove_dir_all(&home).unwrap();
    assert!(list(&other, "s1", &[]).contains("of the other project"));
}

#[test]
fn an_answer_to_a_question_is_not_a_request() {
    let base = data_dir("requests-answer");
    let (repo, data) = (base.join("repo"), base.join("data"));
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("hk.toml"), "[suggest]\nenabled = false\n").unwrap();
    let t = base.join("transcript.jsonl");
    let asked = serde_json::json!({"type": "assistant", "message": {"content": [
        {"type": "text", "text": "Which license?\n\n- MIT\n- AGPL"}]}});
    std::fs::write(&t, format!("{asked}\n")).unwrap();
    for prompt in ["AGPL", "fix the footer too"] {
        let ev = serde_json::json!({"session_id": "s", "cwd": repo, "prompt": prompt, "transcript_path": t});
        hk_ledger(
            &repo,
            &data,
            &["hook", "user-prompt-submit"],
            &ev.to_string(),
        );
    }
    let list = hk_ledger(&repo, &data, &["requests"], "");
    assert!(
        !list.contains("AGPL") && list.contains("#1 ") && list.contains("fix the footer too"),
        "{list}"
    );
}

/// A question is closed by its answer, and opened again by a go-ahead to what
/// the answer offered. A question asked back, or a request, stays open.
#[test]
fn an_answered_question_closes_itself_until_the_user_says_go() {
    let base = data_dir("requests-answered");
    let (repo, data) = (base.join("repo"), base.join("data"));
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("hk.toml"), "[suggest]\nenabled = false\n").unwrap();
    let t = base.join("transcript.jsonl");
    std::fs::write(&t, "").unwrap();
    let say = |role: &str, text: &str| {
        let line = serde_json::json!({"type": role, "message": {"content": [{"type": "text", "text": text}]}});
        let all = std::fs::read_to_string(&t).unwrap();
        std::fs::write(&t, format!("{all}{line}\n")).unwrap();
    };
    let hook = |event: &str, prompt: &str| {
        let ev = serde_json::json!({"session_id": "s", "cwd": repo, "prompt": prompt, "transcript_path": t});
        hk_ledger(&repo, &data, &["hook", event], &ev.to_string())
    };
    let turn = |prompt: &str, reply: &str| {
        hook("user-prompt-submit", prompt);
        say("user", prompt);
        say("assistant", reply);
        hook("stop", "")
    };
    let open = || hk_ledger(&repo, &data, &["requests"], "");
    let long = "The footer uses the old palette. ".repeat(12);

    let stop = turn(
        "why is the footer blue?",
        &format!("{long}\n\nShall I change it?"),
    );
    assert!(!stop.contains("still open"), "{stop}");
    assert!(!open().contains("footer blue"), "{}", open());

    hook("user-prompt-submit", "dale");
    let list = open();
    assert!(list.contains("why is the footer blue? → dale"), "{list}");
    say("assistant", "Changed.");
    hook("stop", "");
    assert!(!open().contains("footer blue"), "{}", open());

    turn("which palette is the new one?", "Which page do you mean?");
    turn(
        "can you update the header?",
        "The title is done, the logo is pending.",
    );
    let list = open();
    assert!(
        list.contains("new one?") && list.contains("update the header?"),
        "{list}"
    );
}

/// A turn that commits, or that ends with nothing pending, closes what it
/// began with. One that asks or leaves something does not.
#[cfg(unix)]
#[test]
fn a_finished_turn_closes_its_request_by_itself() {
    let repo = verify_repo("requests-settle", "[verify]\nenabled = false\n");
    let hook = |event: &str, extra: serde_json::Value| {
        let mut ev = serde_json::json!({"session_id": "s", "cwd": repo});
        for (k, v) in extra.as_object().unwrap() {
            ev[k] = v.clone();
        }
        hook_in(&repo, event, ev)
    };
    let ask = |p: &str| hook("user-prompt-submit", serde_json::json!({"prompt": p}));
    let stop = |m: &str| hook("stop", serde_json::json!({"last_assistant_message": m}));
    let commit = || {
        hook(
            "post-tool-use",
            serde_json::json!({"tool_name": "Bash",
            "tool_input": {"command": "git commit -m x"},
            "tool_response": {"stdout": "[main 1a2b3c4] x\\n 1 file changed"}}),
        )
    };
    let open = || hk_in(&repo, &["requests", "--here"]).1;

    ask("paint the footer blue");
    ask("and rename the header");
    commit();
    let out = stop("The footer is blue. Shall I publish it?");
    assert!(out.contains("closed request #1: commit 1a2b3c4"), "{out}");
    assert!(
        !open().contains("footer") && open().contains("rename the header"),
        "{}",
        open()
    );

    ask("install the linter");
    assert!(!stop("Installed, but the config is pending.").contains("closed"));
    ask("run the linter on every file");
    let out = stop("It found no errors.");
    assert!(
        out.contains("closed request #4") && !out.contains("#3"),
        "{out}"
    );
    let (_, back, _) = hk_in(&repo, &["requests", "reopen", "4", "--here"]);
    assert!(
        back.contains("#4 open again") && open().contains("#4 "),
        "{back}"
    );

    // A commit that is one step of it does not finish it.
    ask("paint the sidebar green");
    commit();
    let out = stop("The colour is in. The agent is still working on the icons.");
    assert!(!out.contains("closed"), "{out}");
    assert!(open().contains("sidebar"), "{}", open());

    // An acknowledgement starts no request: nothing older is closed by it.
    ask("gracias");
    assert!(!stop("De nada.").contains("closed"));
    std::fs::write(
        repo.join(".claude/hk.toml"),
        "[requests]\nauto_close = false\n",
    )
    .unwrap();
    ask("delete the old logo");
    assert!(!stop("Deleted.").contains("closed"));
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// A plugin synced from claude.ai is switched off as a plugin, by the id
/// Claude Code uses, also in a folder with no history, and `hk find` still
/// finds its skills.
#[cfg(unix)]
#[test]
fn prune_switches_off_a_synced_plugin_nobody_uses() {
    let repo = verify_repo(
        "prune-synced",
        "[prune]\nenabled = true\nauto_apply = true\n",
    );
    let claude = repo.parent().unwrap().join("claude");
    for name in ["shop", "used"] {
        let dir = claude.join("plugins/synced/acct").join(name);
        std::fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(dir.join("skills/bills")).unwrap();
        std::fs::write(
            dir.join(".claude-plugin/plugin.json"),
            format!("{{\"name\": \"{name}\"}}"),
        )
        .unwrap();
        std::fs::write(
            dir.join("skills/bills/SKILL.md"),
            format!("---\nname: bills\ndescription: Chase overdue invoices in {name}\n---\n"),
        )
        .unwrap();
    }
    let json = claude.join(".claude.json");
    let mut cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
    cfg["numStartups"] = 200.into();
    cfg["pluginUsage"] = serde_json::json!({
        "shop@synced": {"lastUsedNumStartups": 10}, "used@synced": {"lastUsedNumStartups": 190}});
    std::fs::write(&json, cfg.to_string()).unwrap();
    let out = hook_in(
        &repo,
        "session-start",
        serde_json::json!({"session_id": "s", "cwd": repo, "source": "startup"}),
    );
    assert!(out.contains("switched off: shop@synced"), "{out}");
    let local = std::fs::read_to_string(repo.join(".claude/settings.local.json")).unwrap();
    assert!(
        local.contains("\"shop@synced\": false") && !local.contains("used@synced"),
        "{local}"
    );
    let (_, found, _) = hk_in(&repo, &["find", "overdue", "invoices", "shop"]);
    assert!(
        found.contains("shop:bills: its plugin is off here: /plugin enable shop@synced"),
        "{found}"
    );
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// A project worked on in one long session, only ever resumed, is audited too.
#[cfg(unix)]
#[test]
fn prune_acts_on_one_long_session_when_it_is_resumed() {
    let repo = verify_repo("prune-long", "[prune]\nenabled = true\nauto_apply = true\n");
    let claude = repo.parent().unwrap().join("claude");
    let json = claude.join(".claude.json");
    let mut cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
    cfg["mcpServers"] = serde_json::json!({"idle": {"command": "x"}, "busy": {"command": "x"}});
    std::fs::write(&json, cfg.to_string()).unwrap();
    let real = std::fs::canonicalize(&repo).unwrap();
    let folder: String = real
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let transcripts = claude.join("projects").join(folder);
    std::fs::create_dir_all(&transcripts).unwrap();
    let call = |tool: &str| {
        serde_json::json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": tool, "input": {}}]}})
        .to_string()
            + "\n"
    };
    let session = |calls: usize| {
        let text = call("mcp__busy__look") + &call("Bash").repeat(calls - 1);
        std::fs::write(transcripts.join("long.jsonl"), text).unwrap();
    };
    let start = |source: &str| {
        hook_in(
            &repo,
            "session-start",
            serde_json::json!({"session_id": "long", "cwd": real, "source": source}),
        )
    };
    session(299);
    assert!(!start("resume").contains("hk prune"));
    session(300);
    assert!(!start("compact").contains("hk prune"));
    let out = start("resume");
    assert!(
        out.contains("switched off: idle") && !out.contains("busy"),
        "{out}"
    );
    assert!(!start("resume").contains("hk prune"), "said once");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// A commit is when finished requests are forgotten: the agent is told which
/// are open.
#[cfg(unix)]
#[test]
fn a_commit_names_the_open_requests() {
    let repo = verify_repo("commit-note", "");
    let ev = |command: &str| {
        serde_json::json!({"session_id": "s", "cwd": repo, "tool_name": "Bash",
            "tool_input": {"command": command}, "tool_response": {"stdout": ""}})
    };
    assert!(!hook_in(&repo, "post-tool-use", ev("git commit -m x")).contains("open requests"));
    hook_in(
        &repo,
        "user-prompt-submit",
        serde_json::json!({"session_id": "s", "cwd": repo, "prompt": "paint the footer blue"}),
    );
    // hk closes that one itself when the turn ends.
    assert!(!hook_in(&repo, "post-tool-use", ev("git commit -m x")).contains("open requests"));
    hook_in(
        &repo,
        "user-prompt-submit",
        serde_json::json!({"session_id": "s", "cwd": repo, "prompt": "and rename the header"}),
    );
    let told = hook_in(&repo, "post-tool-use", ev("git commit -m x"));
    assert!(
        told.contains("open requests of this session: #2") && !told.contains("paint the footer"),
        "{told}"
    );
    assert!(!hook_in(&repo, "post-tool-use", ev("git log")).contains("open requests"));
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// Three look-ups in a row that need nothing from each other: said once.
#[cfg(unix)]
#[test]
fn independent_lookups_one_per_turn_are_pointed_out_once() {
    let repo = verify_repo("batch", "");
    let t = repo.parent().unwrap().join("transcript.jsonl");
    let mut lines = String::new();
    for (i, name) in ["alpha", "beta", "gamma"].iter().enumerate() {
        let a = serde_json::json!({"type": "assistant", "message": {"id": format!("m{i}"), "content": [
            {"type": "tool_use", "id": format!("t{i}"), "name": "Read", "input": {"file_path": name}}]}});
        let r = serde_json::json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": format!("t{i}"), "content": "x"}]}});
        lines.push_str(&format!("{a}\n{r}\n"));
    }
    std::fs::write(&t, lines).unwrap();
    let read = |agent: serde_json::Value| {
        hook_in(
            &repo,
            "post-tool-use",
            serde_json::json!({"session_id": "s", "cwd": repo, "tool_name": "Read", "agent_id": agent,
                "tool_input": {"file_path": "gamma"}, "transcript_path": t}),
        )
    };
    assert!(!read("a1".into()).contains("one per turn"));
    assert!(read(serde_json::Value::Null).contains("one per turn"));
    assert!(!read(serde_json::Value::Null).contains("one per turn"));
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// Twenty files and three hours without a commit: said once, to the agent.
#[cfg(unix)]
#[test]
fn work_that_piles_up_without_a_commit_is_pointed_out_once() {
    let repo = verify_repo("pile", "");
    let data = repo.parent().unwrap().join("data");
    let old = "2020-01-01T00:00:00Z";
    let amended = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "commit.gpgsign=false"])
        .args(["commit", "-q", "--amend", "--allow-empty", "-m", "old"])
        .env("GIT_COMMITTER_DATE", old)
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(amended.success());
    hook_in(
        &repo,
        "user-prompt-submit",
        serde_json::json!({"session_id": "s", "cwd": repo, "prompt": "measure the twelve tasks"}),
    );
    for i in 0..20 {
        std::fs::write(repo.join(format!("result-{i}.txt")), "x").unwrap();
    }
    let sessions = data.join("session");
    let find = |end: &str| {
        let names = std::fs::read_dir(&sessions).unwrap().flatten();
        names
            .map(|e| e.path())
            .find(|p| p.to_string_lossy().ends_with(end))
            .unwrap()
    };
    let bash = || {
        hook_in(
            &repo,
            "post-tool-use",
            serde_json::json!({"session_id": "s", "cwd": repo, "tool_name": "Bash",
                "tool_input": {"command": "make report"}, "tool_response": {"stdout": ""}}),
        )
    };
    assert!(
        !bash().contains("without a commit"),
        "the session just began"
    );

    // The same session, begun three hours ago, and the next look at it.
    let record = find(".base");
    let mut began: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
    began["at"] = serde_json::json!(began["at"].as_u64().unwrap() - 3 * 3_600);
    std::fs::write(&record, began.to_string()).unwrap();
    assert!(!bash().contains("without a commit"), "looked a moment ago");
    std::fs::remove_file(find("pile-checked")).unwrap();
    let told = bash();
    assert!(
        told.contains("20 files of this session have gone 3 h without a commit"),
        "{told}"
    );
    std::fs::remove_file(find("pile-checked")).unwrap();
    assert!(!bash().contains("without a commit"), "once per commit");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn a_diff_run_again_into_a_file_counts_as_a_reread() {
    let base = data_dir("rerun");
    let (repo, data) = (base.join("repo"), base.join("data"));
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("hk.toml"), "[suggest]\nenabled = false\n").unwrap();
    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(ok.status.success(), "{ok:?}");
    };
    git(&["init", "-q"]);
    std::fs::write(repo.join("a.txt"), "").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "one"]);
    let body: String = (0..900).map(|i| format!("a changed line {i}\n")).collect();
    std::fs::write(repo.join("a.txt"), body).unwrap();
    let shown = hk_ledger(
        &repo,
        &data,
        &["run", "--session", "s", "--", "git", "diff", "HEAD"],
        "",
    );
    assert!(shown.contains("more diff lines of a.txt"), "{shown}");
    let ev = serde_json::json!({"session_id": "s", "cwd": repo, "tool_name": "Bash",
        "tool_input": {"command": "git diff -U1 HEAD > /tmp/d.txt"}, "tool_response": {"stdout": ""}})
    .to_string();
    for _ in 0..2 {
        hk_ledger(&repo, &data, &["hook", "post-tool-use"], &ev);
    }
    let stats = std::fs::read_to_string(data.join("stats.jsonl")).unwrap();
    assert_eq!(stats.matches("\"reread\"").count(), 1, "{stats}");
}

#[test]
fn requests_are_recorded_shown_and_closed() {
    let base = data_dir("requests");
    let (repo, data) = (base.join("repo"), base.join("data"));
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("hk.toml"), "[suggest]\nenabled = false\n").unwrap();
    let ev = |session: &str, prompt: &str| {
        serde_json::json!({"session_id": session, "cwd": repo.join("sub"), "prompt": prompt})
            .to_string()
    };
    let hook = |e: &str, input: &str| hk_ledger(&repo, &data, &["hook", e], input);
    hook("user-prompt-submit", &ev("s1", "add an export button"));
    hook("user-prompt-submit", &ev("s1", "ok"));
    hook(
        "user-prompt-submit",
        &ev("s1", "and fix the footer on mobile"),
    );

    let stop: serde_json::Value = serde_json::from_str(&hook("stop", &ev("s1", ""))).unwrap();
    let msg = stop["systemMessage"].as_str().unwrap();
    assert!(
        msg.contains("2 request(s) from this session still open: #1 #2"),
        "{msg}"
    );
    assert_eq!(stop.get("decision"), None, "the reminder never blocks");

    let start = hook("session-start", &ev("s2", ""));
    assert!(
        start.contains("[hk] 2 open request(s) from other sessions of this project"),
        "{start}"
    );
    assert!(!start.contains("add an export button"), "{start}");
    let start = hook("session-start", &ev("s1", ""));
    assert!(
        start.contains("open requests in this session (2, oldest first)")
            && start.contains(") add an export button"),
        "{start}"
    );
    std::fs::create_dir_all(base.join("other/.git")).unwrap();
    let elsewhere = serde_json::json!({"session_id": "s3", "cwd": base.join("other"),
        "prompt": "translate the menu"});
    hook("user-prompt-submit", &elsewhere.to_string());

    let req = |args: &[&str]| {
        let mut a = vec!["requests"];
        a.extend_from_slice(args);
        hk_ledger(&repo.join("sub"), &data, &a, "")
    };
    assert!(!req(&["list"]).contains("translate the menu"));
    let all = req(&["list", "--global"]);
    assert!(
        all.contains(&format!(
            "{} (1)\nsession s3:\n#1 ",
            base.join("other").display()
        )) && all.contains("add an export button"),
        "{all}"
    );
    let all: serde_json::Value = serde_json::from_str(&req(&["--global", "--json"])).unwrap();
    assert_eq!(all.as_array().unwrap().len(), 3);
    assert!(req(&["done", "1", "--global"]).contains("--global only lists"));
    assert!(req(&["done", "1"]).contains("needs --evidence"));
    assert_eq!(req(&["done", "1", "--evidence", "abc1234"]), "#1 done\n");
    assert_eq!(
        req(&["drop", "2", "--reason", "moved to v2"]),
        "#2 dropped\n"
    );
    let list: serde_json::Value = serde_json::from_str(&req(&["list", "--all", "--json"])).unwrap();
    assert_eq!(list[0]["status"], "done");
    assert_eq!(list[1]["note"], "moved to v2");
    assert!(!hook("session-start", &ev("s2", "")).contains("open requests"));
}

#[cfg(unix)]
#[test]
fn stop_skips_go_tests_without_a_go_mod_instead_of_failing() {
    // A loose `main.go` is not a Go module: `go test` would fail on the
    // missing go.mod and push the agent to create one nobody asked for.
    let repo = verify_repo("verify-nogomod", "[verify]\nenabled = true\n");
    std::fs::write(repo.join("main.go"), "package main\n\nfunc main() {}\n").unwrap();
    let v = stop_hook(&repo);
    assert!(v.get("decision").is_none(), "{v}");
    assert_eq!(
        v["systemMessage"],
        "hk verify: no go.mod: not a Go module, tests skipped"
    );
    // Said once for this tree, not after every stop.
    assert!(stop_hook(&repo).is_null());
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
fn drift_transcript(repo: &std::path::Path) -> std::path::PathBuf {
    let lines: Vec<String> = (0..8)
        .map(|i| {
            serde_json::json!({"type": "assistant", "message": {"content": [{"type": "tool_use",
                "name": "Read", "input": {"file_path": format!("/srv/elsewhere/note-{i}.md")}}]}})
            .to_string()
        })
        .collect();
    transcript(repo, &lines)
}

#[cfg(unix)]
#[test]
fn off_topic_work_is_offered_the_compaction_once() {
    let repo = compact_repo("drift-agent", "");
    let t = drift_transcript(&repo);
    let v = stop_with(&repo, "s", &t, false);
    assert_eq!(v["decision"], "block", "{v}");
    let r = v["reason"].as_str().unwrap();
    assert!(r.starts_with("hk drift: the last 8 tool calls"), "{r}");
    assert!(
        r.contains("/srv/elsewhere/note-0.md") && r.contains("`park`"),
        "{r}"
    );
    // The stop after the block, and any later one in this session: through.
    assert!(stop_with(&repo, "s", &t, true).is_null());
    assert!(stop_with(&repo, "s", &t, false).is_null());
    // Off: nothing.
    let off = compact_repo("drift-off", "[drift]\nenabled = false\n");
    assert!(stop_with(&off, "s", &drift_transcript(&off), false).is_null());
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
    let _ = std::fs::remove_dir_all(off.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn off_topic_work_without_the_module_only_tells_the_person() {
    let repo = verify_repo("drift-nomod", "[verify]\nenabled = false\n");
    let v = stop_with(&repo, "s", &drift_transcript(&repo), false);
    assert!(v.get("decision").is_none(), "{v}");
    assert!(
        v["systemMessage"]
            .as_str()
            .unwrap()
            .starts_with("hk: the last 8 tool calls worked outside this project"),
        "{v}"
    );
    let suggest = compact_repo("drift-suggest", "[compact]\nmode = \"suggest\"\n");
    let v = stop_with(&suggest, "s", &drift_transcript(&suggest), false);
    assert!(
        v.get("decision").is_none() && v["systemMessage"].is_string(),
        "{v}"
    );
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
    let _ = std::fs::remove_dir_all(suggest.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn the_compact_tool_parks_text_listed_at_the_next_session_start() {
    let repo = compact_repo("park", "");
    let (code, out, _) = hk_in(
        &repo,
        &[
            "compact",
            "request",
            "--session",
            "s",
            "--why",
            "other topic",
            "--keep",
            "this project only",
            "--park",
            "notes on another topic",
            "--park-title",
            "another topic",
        ],
    );
    assert_eq!(code, 0);
    assert!(
        out.contains("Parked as #1: `hk park show 1` brings it back."),
        "{out}"
    );
    let start = hook_in(
        &repo,
        "session-start",
        serde_json::json!({"session_id": "s2", "cwd": repo, "source": "startup"}),
    );
    assert!(
        start.contains("[hk] parked context in this project (1); bring one back with `hk park show <id>`:\n  #1 another topic ("),
        "{start}"
    );
    let (_, shown, _) = hk_in(&repo, &["park", "show", "1"]);
    assert!(shown.ends_with("notes on another topic\n"), "{shown}");
    assert_eq!(hk_in(&repo, &["park", "drop", "1"]).1, "#1 dropped\n");
    let start = hook_in(
        &repo,
        "session-start",
        serde_json::json!({"session_id": "s3", "cwd": repo, "source": "startup"}),
    );
    assert!(!start.contains("parked context"), "{start}");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn session_start_shows_the_cached_prune_hint_and_refreshes_a_missing_one() {
    let repo = verify_repo("prune-hint", "");
    // Nothing to audit: the background refresh must not replace the cache below.
    std::fs::remove_file(repo.parent().unwrap().join("claude/.claude.json")).unwrap();
    let data = repo.parent().unwrap().join("data");
    let start = || {
        hook_in(
            &repo,
            "session-start",
            serde_json::json!({"session_id": "s", "cwd": repo, "source": "startup"}),
        )
    };
    // No cache: nothing shown, a background refresh is started.
    assert!(!start().contains("never calls"));
    assert!(data.join("prune-hint.started").is_file());
    let real = std::fs::canonicalize(&repo).unwrap();
    let name: String = real
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let cache = data.join("prune-hint").join(format!("{name}.json"));
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let write = |tokens: u64| {
        std::fs::write(
            &cache,
            serde_json::json!({"ts": now, "tokens": tokens, "names": ["idle-server"]}).to_string(),
        )
        .unwrap()
    };
    write(4_500);
    let out = start();
    assert!(
        out.contains("[hk] this project loads ~5k tokens per session it never calls (idle-server): `hk prune` lists them, `hk prune --apply`"),
        "{out}"
    );
    // Below the threshold, or after a resume: nothing.
    write(2_000);
    assert!(!start().contains("never calls"));
    write(4_500);
    let resumed = hook_in(
        &repo,
        "session-start",
        serde_json::json!({"session_id": "s", "cwd": repo, "source": "resume"}),
    );
    assert!(!resumed.contains("never calls"));
    std::fs::write(repo.join(".claude/hk.toml"), "[prune]\nhint_tokens = 0\n").unwrap();
    assert!(!start().contains("never calls"));
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// Relay looks there: the plugin's own copy is on nobody's PATH.
#[cfg(unix)]
#[test]
fn the_start_of_a_session_leaves_the_path_of_the_binary() {
    let repo = verify_repo("bin-path", "");
    let input = serde_json::json!({"session_id": "v", "cwd": repo, "source": "startup"});
    hook_in(&repo, "session-start", input);
    let data = repo.parent().unwrap().join("data");
    let noted = std::fs::read_to_string(data.join("bin-path")).unwrap();
    assert_eq!(noted.trim(), HK);
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// A typo in the file is said at the start and by `hk doctor`.
#[cfg(unix)]
#[test]
fn the_start_of_a_session_names_unknown_settings() {
    let repo = verify_repo("unknown-key", "[verify]\ncommand = [\"make test\"]\n");
    let input = serde_json::json!({"session_id": "v", "cwd": repo, "source": "startup"});
    let start = hook_in(&repo, "session-start", input);
    assert!(
        start.contains("hk has no setting `verify.command`"),
        "{start}"
    );
    let (_, doctor, _) = hk_in(&repo, &["doctor"]);
    assert!(
        doctor.contains("hk has no setting `verify.command`"),
        "{doctor}"
    );
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// Claude wrote the check in the root and took hk's silence for a refusal.
#[cfg(unix)]
#[test]
fn a_config_in_the_root_is_said_where_claude_reads() {
    let repo = verify_repo("misplaced", "[verify]\ncommands = [\"sh check.sh\"]\n");
    session_begins(&repo);
    std::fs::write(repo.join("hk.toml"), "[hooks]\nx = 1\n").unwrap();
    std::fs::write(repo.join("state.txt"), "bad\n").unwrap();
    // Another tool's file of that name is none of hk's business.
    let (_, out, _) = hk_in(&repo, &["verify"]);
    assert!(!out.contains("is not read"), "{out}");

    std::fs::write(repo.join("hk.toml"), "[verify]\ncommands = [\"true\"]\n").unwrap();
    let v = stop_hook(&repo);
    assert_eq!(v["decision"], "block", "{v}");
    assert!(v["reason"].as_str().unwrap().contains("is not read"), "{v}");
    let (_, out, _) = hk_in(&repo, &["verify"]);
    assert!(out.contains("move it there"), "{out}");
    let input = serde_json::json!({"session_id": "v", "cwd": repo, "source": "startup"});
    assert!(hook_in(&repo, "session-start", input).contains("is not read"));
    let (_, doctor, _) = hk_in(&repo, &["doctor"]);
    assert!(doctor.contains("is not read"), "{doctor}");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// An environment without the declared dependencies is not the change's
/// fault; a module nobody declared, or any other error with it, is.
#[cfg(unix)]
#[test]
fn stop_does_not_blame_the_change_for_a_dependency_not_installed() {
    if !has_pytest() {
        return;
    }
    for (i, (requirements, test, blocks)) in [
        ("hk_absent_dep>=1\n", "import hk_absent_dep\n", false),
        ("other\n", "import hk_absent_dep\n", true),
        ("hk_absent_dep\n", "def test_a(:\n", true),
        (
            "hk_absent_dep\n",
            "def test_a():\n    import hk_absent_dep\n",
            true,
        ),
    ]
    .iter()
    .enumerate()
    {
        let repo = verify_repo(&format!("py-dep-{i}"), "");
        write_files(&repo, &[("requirements.txt", requirements)]);
        commit_all(&repo);
        session_begins(&repo);
        write_files(&repo, &[("tests/test_dep.py", test)]);
        let v = stop_hook(&repo);
        assert_eq!(v["decision"] == "block", *blocks, "case {i}: {v}");
        if !blocks {
            let m = v["systemMessage"].as_str().unwrap();
            assert!(
                m.contains("not checked") && m.contains("lacks `hk_absent_dep`"),
                "{m}"
            );
        }
        let _ = std::fs::remove_dir_all(repo.parent().unwrap());
    }
}

/// The stand-in answers instead of the system's pytest.
#[cfg(unix)]
#[test]
fn stop_uses_the_environment_of_the_folder_that_holds_the_tests() {
    use std::os::unix::fs::PermissionsExt;
    let repo = verify_repo("py-own-env", "");
    let own = "api/.venv/bin/pytest";
    write_files(
        &repo,
        &[
            (".gitignore", ".venv\n"),
            (own, "#!/bin/sh\necho \"own env ran $*\"\nexit 1\n"),
        ],
    );
    std::fs::set_permissions(repo.join(own), std::fs::Permissions::from_mode(0o755)).unwrap();
    commit_all(&repo);
    session_begins(&repo);
    write_files(&repo, &[("api/test_a.py", "def test_a():\n    pass\n")]);
    let v = stop_hook(&repo);
    assert!(
        v["reason"]
            .as_str()
            .unwrap()
            .contains("own env ran api/test_a.py"),
        "{v}"
    );
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn a_reader_that_leaves_early_is_not_a_crash() {
    let data = data_dir("closed-pipe");
    std::fs::create_dir_all(data.join("logs")).unwrap();
    // More than a pipe holds, so hk is still writing when the reader leaves.
    std::fs::write(data.join("logs/a.log"), "0123456789\n".repeat(20_000)).unwrap();
    let out = Command::new("sh")
        .args(["-c", "\"$HK\" log a.log --lines 1: | head -1"])
        .env("HK", HK)
        .env("HK_DATA_DIR", &data)
        .output()
        .unwrap();
    assert!(!out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(err, "");
    let _ = std::fs::remove_dir_all(&data);
}

/// A home with one Rust project, every file and folder of it 40 days old.
#[cfg(unix)]
fn idle_home(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let base = data_dir(name);
    let app = base.join("home/projects/idle app");
    std::fs::create_dir_all(app.join("target/debug")).unwrap();
    std::fs::create_dir_all(base.join("work/.claude")).unwrap();
    let base = std::fs::canonicalize(base).unwrap();
    let app = base.join("home/projects/idle app");
    std::fs::write(app.join("Cargo.toml"), "[package]").unwrap();
    std::fs::write(
        app.join("target/CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    )
    .unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 24 * 3600);
    for p in [
        "Cargo.toml",
        "target/CACHEDIR.TAG",
        "target/debug",
        "target",
        "",
    ] {
        let f = std::fs::File::open(app.join(p)).unwrap();
        f.set_modified(old).unwrap();
    }
    (base, app)
}

#[cfg(unix)]
fn hk_at(base: &std::path::Path, args: &[&str], input: &str) -> (i32, String) {
    let mut child = Command::new(HK)
        .args(args)
        .current_dir(base.join("work"))
        .env("HOME", base.join("home"))
        .env("HK_DATA_DIR", base.join("data"))
        .env("CLAUDE_CONFIG_DIR", base.join("claude"))
        .env("HK_CONFIG", base.join("hk.toml"))
        .env("CLAUDE_CODE_TMPDIR", "/nonexistent/claude-tmp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code().unwrap(), text)
}

#[cfg(unix)]
#[test]
fn disk_clean_lists_first_and_deletes_only_with_apply() {
    let (base, app) = idle_home("dclean-cli");
    let (code, text) = hk_at(&base, &["disk", "clean"], "");
    assert_eq!(code, 0);
    assert!(
        text.contains("would delete") && text.contains("idle app"),
        "{text}"
    );
    assert!(app.join("target").exists());
    for bad in [&["--days", "0"][..], &["--days"], &["--aply"]] {
        let args = [&["disk", "clean", "--apply"], bad].concat();
        assert_eq!(hk_at(&base, &args, "").0, 2, "{bad:?}");
    }
    hk_at(&base, &["disk", "clean", "--apply", "--days", "41"], "");
    assert!(app.join("target").exists());
    let (code, text) = hk_at(&base, &["disk", "clean", "--apply"], "");
    assert_eq!(code, 0);
    assert!(text.contains("deleted the caches of 1 idle"), "{text}");
    assert!(!app.join("target").exists() && app.join("Cargo.toml").exists());
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn the_daily_disk_clean_runs_only_when_the_user_turned_it_on() {
    let (base, app) = idle_home("dclean-auto");
    let input =
        serde_json::json!({"session_id": "s1", "cwd": base.join("work"), "source": "startup"})
            .to_string();
    let start = || hk_at(&base, &["hook", "session-start"], &input).1;
    let state = base.join("data/disk-clean.json");

    // A repository's own file must not turn on deleting in other projects.
    std::fs::write(
        base.join("work/.claude/hk.toml"),
        "[disk_clean]\nenabled = true\nidle_days = 1\n",
    )
    .unwrap();
    let text = start();
    assert!(
        text.contains("`disk_clean` belongs in the user's hk.toml"),
        "{text}"
    );
    assert!(!state.exists() && app.join("target").exists());

    std::fs::write(base.join("hk.toml"), "[disk_clean]\nenabled = true\n").unwrap();
    assert!(!start().contains("disk clean: deleted"));
    let note = base.join("data/disk-clean.note");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !note.exists() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!app.join("target").exists());

    // Said once, and no second run the same day.
    let first = std::fs::read_to_string(&state).unwrap();
    let text = start();
    assert!(
        text.contains("disk clean: deleted") && text.contains("idle app"),
        "{text}"
    );
    assert!(!start().contains("disk clean: deleted"));
    assert_eq!(std::fs::read_to_string(&state).unwrap(), first);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_bash_output_with_a_huge_line_is_cut_and_kept_in_a_log() {
    let base = data_dir("long-lines");
    let (repo, data) = (base.join("repo"), base.join("data"));
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let whole = format!("first\nconst a=\"{}END\";\nlast", "x y".repeat(3_000));
    let ev = |command: &str| {
        serde_json::json!({"session_id": "s", "cwd": repo, "tool_name": "Bash",
            "tool_input": {"command": command},
            "tool_response": {"stdout": whole, "stderr": "warn", "interrupted": false, "isImage": false}})
        .to_string()
    };
    let hook = |command: &str| hk_ledger(&repo, &data, &["hook", "post-tool-use"], &ev(command));
    let out: serde_json::Value = serde_json::from_str(&hook("cat dist/app.js")).unwrap();
    let new = &out["hookSpecificOutput"]["updatedToolOutput"];
    // The rest of the output keeps its shape, or Claude Code ignores it.
    assert_eq!(new["stderr"], "warn");
    assert_eq!(new["isImage"], false);
    let text = new["stdout"].as_str().unwrap();
    assert!(
        text.starts_with("first\nconst a=") && text.contains("END\";\nlast\n[hk]"),
        "{text}"
    );
    assert!(text.len() < 2_500, "{}", text.len());
    let log = text.rsplit("full output: ").next().unwrap();
    assert!(std::fs::read_to_string(log).unwrap().contains(&whole));
    // Reading that log, to see what was cut, shows it whole and is noted.
    assert_eq!(hook(&format!("cat {log}")), "");
    let stats = std::fs::read_to_string(data.join("stats.jsonl")).unwrap();
    let kinds: Vec<String> = stats
        .lines()
        .map(|l| {
            serde_json::from_str::<serde_json::Value>(l).unwrap()["kind"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(
        kinds[..2],
        ["bash", "reread"],
        "a cut output is no miss: {stats}"
    );
}

#[test]
fn a_resumed_session_is_not_told_again_what_it_still_has() {
    let base = data_dir("resumed");
    let (repo, data) = (base.join("repo"), base.join("data"));
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let hook = |e: &str, source: &str| {
        let ev = serde_json::json!({"session_id": "s", "cwd": repo, "source": source,
            "prompt": "add an export button"});
        hk_ledger(&repo, &data, &["hook", e], &ev.to_string())
    };
    let first = hook("session-start", "startup");
    assert!(
        first.contains("tree (2 levels)") && first.contains("commits: one per"),
        "{first}"
    );
    hook("user-prompt-submit", "");
    for source in ["resume", "fork"] {
        let n = hook("session-start", source);
        assert!(
            n.contains("repo map") && n.contains("add an export button"),
            "{n}"
        );
        assert!(
            !n.contains("tree (2 levels)") && !n.contains("commits: one per"),
            "{n}"
        );
    }
    // After a compaction the open request is listed once, not twice.
    let n = hook("session-start", "compact");
    assert_eq!(n.matches("add an export button").count(), 1, "{n}");
    assert!(n.contains("commits: one per"), "{n}");
}

#[test]
fn stats_puts_the_savings_next_to_all_that_was_spent() {
    let base = data_dir("whole");
    let (repo, data) = (base.join("repo"), base.join("data"));
    let transcripts = base.join("claude/projects/-repo");
    for d in [&repo, &data, &transcripts] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(
        data.join("stats.jsonl"),
        "{\"ts\":100,\"session\":\"s\",\"filter\":\"pytest\",\"raw\":4400,\"out\":400}\n",
    )
    .unwrap();
    let lines = [
        serde_json::json!({"type": "user", "timestamp": "1970-01-01T00:01:40.000Z",
            "message": {"content": [{"type": "tool_result", "content": "x"}]}}),
        serde_json::json!({"type": "assistant", "timestamp": "1970-01-01T00:01:45.000Z",
            "message": {"id": "m", "usage": {"input_tokens": 98_750, "output_tokens": 0}}}),
    ];
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(transcripts.join("s.jsonl"), text).unwrap();
    let run = |args: &[&str]| {
        let o = Command::new(env!("CARGO_BIN_EXE_hk"))
            .args(args)
            .current_dir(&repo)
            .env("HK_DATA_DIR", &data)
            .env("CLAUDE_CONFIG_DIR", base.join("claude"))
            .output()
            .unwrap();
        String::from_utf8(o.stdout).unwrap()
    };
    // 1,000 tokens never written, at 1.25 each, of the 100,000 it would have been.
    let v: serde_json::Value = serde_json::from_str(&run(&["stats", "--json"])).unwrap();
    assert_eq!(v["whole"]["total_percent"], 1.25, "{v}");
    assert_eq!(v["total"]["tokens_saved"], 1_000);
    assert!(run(&["stats"]).starts_with("Of everything Claude Code spent (1 calls"));
    assert!(run(&["stats", "--quick"]).starts_with("Estimated tokens saved: 1000"));
}

/// A hook gets the folder as it was opened, `hk tune` sees the real one.
#[cfg(unix)]
#[test]
fn a_project_opened_through_a_link_keeps_its_learned_limits() {
    let repo = verify_repo("tune-link", "");
    let link = repo.parent().unwrap().join("link");
    std::os::unix::fs::symlink(&repo, &link).unwrap();
    let event = |session: &str, stdout: &str| {
        serde_json::json!({
            "session_id": session, "cwd": link, "tool_name": "Bash",
            "permission_mode": "bypassPermissions",
            "tool_input": {"command": "acme report"},
            "tool_response": {"stdout": stdout, "stderr": "", "interrupted": false},
        })
    };
    let big = "one line of a status report\n".repeat(200);
    for i in 0..5 {
        let session = format!("s{}", i % 2);
        hook_in(&repo, "post-tool-use", event(&session, &big));
    }
    let (code, out, _) = hk_in(&repo, &["tune"]);
    assert!(
        code == 0 && out.contains("open     acme: 5 large outputs"),
        "{out}"
    );
    assert_eq!(hk_in(&repo, &["tune", "set", "acme"]).0, 0);
    let rewritten = hook_in(&repo, "pre-tool-use", event("s", ""));
    assert!(rewritten.contains("--filter generic"), "{rewritten}");
    let _ = std::fs::remove_dir_all(repo.parent().unwrap());
}

/// The whole way of a learned limit: large outputs, what the agent is told,
/// its answer, the shorter output, and the rule dropped once it does not pay.
#[test]
fn the_agent_tunes_a_program_whose_output_keeps_coming_back() {
    let base = data_dir("tune");
    let repo = base.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let data = base.join("data");
    let hk = |args: &[&str], stdin: &str| {
        let mut child = Command::new(HK)
            .args(args)
            .current_dir(&repo)
            .env("HK_DATA_DIR", &data)
            .env("HK_CONFIG", base.join("none.toml"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let event = |session: &str, command: &str, stdout: &str| {
        serde_json::json!({
            "session_id": session, "cwd": repo, "tool_name": "Bash",
            "permission_mode": "bypassPermissions",
            "tool_input": {"command": command},
            "tool_response": {"stdout": stdout, "stderr": "", "interrupted": false},
        })
        .to_string()
    };
    let big = "one line of a status report\n".repeat(200);
    let mut told = Vec::new();
    for i in 0..6 {
        let out = hk(
            &["hook", "post-tool-use"],
            &event(&format!("s{}", i % 2), "acme report", &big),
        );
        told.push(out.contains("hk tune set acme"));
    }
    assert_eq!(told, [false, false, false, false, true, true]);
    assert!(hk(&["hook", "pre-tool-use"], &event("s", "acme report", "")).is_empty());

    assert!(hk(&["tune", "set", "acme"], "").contains("this project"));
    let rewritten = hk(&["hook", "pre-tool-use"], &event("s", "acme report", ""));
    assert!(rewritten.contains("--filter generic"), "{rewritten}");
    assert!(!hk(
        &["hook", "post-tool-use"],
        &event("s9", "acme report", &big)
    )
    .contains("hk tune"));

    // `hk` stands in for acme: tests have no other program on every system.
    let rule = std::fs::read_to_string(data.join("tune.jsonl")).unwrap();
    std::fs::write(data.join("tune.jsonl"), rule.replace("\"acme\"", "\"hk\"")).unwrap();
    let mut log = String::new();
    for _ in 0..4 {
        let out = hk(
            &[
                "run",
                "--filter",
                "generic",
                "--session",
                "s",
                "--",
                HK,
                "__emit",
                "0",
                "row",
                "200",
            ],
            "",
        );
        assert!(
            out.lines().count() < 50 && out.contains("lines omitted"),
            "{out}"
        );
        log = out
            .lines()
            .find_map(|l| l.strip_prefix("[hk] log: "))
            .unwrap()
            .to_string();
    }
    assert!(hk(&["tune"], "").contains("shortened 4 time(s) here, log opened 0"));
    for _ in 0..3 {
        let read = serde_json::json!({
            "session_id": "s", "cwd": repo, "tool_name": "Read",
            "tool_input": {"file_path": log},
        });
        hk(&["hook", "post-tool-use"], &read.to_string());
    }
    assert!(hk(&["tune"], "").contains("dropped  hk"));
    let _ = std::fs::remove_dir_all(&base);
}

/// The same for an MCP tool, whose result only the hook can shorten.
#[test]
fn the_agent_tunes_an_mcp_tool() {
    let base = data_dir("tune-mcp");
    std::fs::create_dir_all(base.join("repo/.git")).unwrap();
    let hk = |args: &[&str], stdin: &str| {
        let mut child = Command::new(HK)
            .args(args)
            .current_dir(base.join("repo"))
            .env("HK_DATA_DIR", base.join("data"))
            .env("HK_CONFIG", base.join("none.toml"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    };
    let event = |session: &str| {
        serde_json::json!({
            "session_id": session, "cwd": base.join("repo"),
            "tool_name": "mcp__some-server__list_all",
            "tool_response": [{"type": "text", "text": "a row of the listing\n".repeat(300)}],
        })
        .to_string()
    };
    let mut last = String::new();
    for i in 0..5 {
        last = hk(&["hook", "post-tool-use"], &event(&format!("s{i}")));
    }
    assert!(
        last.contains("hk tune set mcp__some-server__list_all --chars 4000"),
        "{last}"
    );
    assert!(!last.contains("updatedToolOutput"));
    hk(&["tune", "set", "mcp__some-server__list_all"], "");
    let short = hk(&["hook", "post-tool-use"], &event("s9"));
    assert!(
        short.contains("updatedToolOutput") && short.contains("full result:"),
        "{short}"
    );
    assert!(short.len() < 3_000, "{}", short.len());
    let _ = std::fs::remove_dir_all(&base);
}
