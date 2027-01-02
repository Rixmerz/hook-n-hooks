use hk::{hook, run, stats};
use std::io::Write;

const USAGE: &str = "\
hk - token-saving hooks for Claude Code

Usage:
  hk run [--filter NAME] [--session ID] [--piped] -- <command> [args...]
      Run a command, save the full log locally, print a compact summary,
      and exit with the command's exit code. --piped also prints the log
      path last, for output that goes through `| tail` or `| head`.
  hk hook <pre-tool-use|post-tool-use|session-start|user-prompt-submit|stop>
      Hook entry points (read the hook JSON on stdin).
  hk stats [--session ID] [--project NAME] [--since DATE|DURATION] [--quick]
           [--json]
      What hk saved of all the tokens spent, read from the transcripts
      (--quick skips that), then per filter, project and session (local only).
      --since keeps runs from YYYY-MM-DD (UTC) or the last 30m, 12h, 7d, 2w.
  hk misses [--session ID] [--project NAME]
      Large outputs hk did not shorten, grouped by reason.
  hk rereads [--session ID] [--project NAME]
      Per filter: how often the agent went back to the full log after a
      summary, and whether the filter hides too much or could hide more.
  hk tune [list | set NAME [--lines N | --chars N] [--project] | keep NAME | undo NAME]
      Shorten the output of a program or MCP tool no filter knows, in this
      project (in every one, when several show the pattern). The hooks tell
      the agent when one keeps printing large outputs; the full output stays
      in a log, and a rule whose log is opened too often is dropped.
  hk explain \"<command line>\"
      Which filter would wrap the command, or why it would not.
  hk log [last|list|path] [--session ID] [--grep TEXT] [--lines A:B]
      Show part of the newest full log (or list recent logs).
  hk doctor
      Check the binary, config, data directory, formatters and hook errors.
  hk capture <log> <tool> <case>
      Turn a log into an anonymised fixture under tests/fixtures/.
  hk filters
      List the available filters.
  hk map [DIR]
      Print the SessionStart repo map for DIR (default: current directory).
  hk affected [DIR] [--run]
      Print the narrowest test commands that cover the files changed in DIR's
      repository (cargo -p, go packages, vitest related, jest
      --findRelatedTests, ng test --include, pytest --testmon or importing tests, deno test);
      --run runs them.
  hk verify [DIR] [--base REV] [--stats]
      Run now what the Stop hook runs: the tests that cover the changed files
      (or `verify.commands`). The files are those changed since REV; without
      it, since the branch left the main one, or uncommitted, or in the last
      commit. Exit code 0 when tests ran and passed, 1 when something failed,
      2 when nothing tested the changes (no change, no test, only compiled, or
      a command that could not run).
      --stats prints what the Stop-time checks have found so far.
  hk verdict [DIR] [--base REV | --run CMD] [--timeout SECS]
  hk verdict [DIR] --last --session ID
      The same check for other programs: one JSON object with `verdict`
      (passed, failed or not_checked), `tests` (how many ran, null when
      unknown), `commands`, `text` and `tree`. --run CMD judges that command
      in DIR, whatever changed; --timeout replaces `verify.timeout_secs`.
      --last tells how the last Stop of a session was judged, without running
      anything; `tree` stays the same while what it judged does.
  hk compact <request|next|loaded|mode|show|stats> [--session ID] [--cwd DIR]
      The compaction at a good moment: what the plugin's module calls (the
      agent's `compact` tool stores its request; `next` says what to do once
      the turn is over), and `stats` for the numbers behind each advice.
  hk why <FILE[:LINE[-LINE]]>
      The commits behind a file, or behind a range of its lines, with what
      their messages say: the reason a line is the way it is.
  hk rules [FILE]
      The path-scoped rules (.claude/rules, ~/.claude/rules) that apply to
      FILE; without it, how many reached Claude and how.
  hk find <what you want to do>
      Search every skill, plugin and MCP server on this machine, including
      those hk prune took out of this project, and say how to use them here.
  hk memory
      Audit the auto-memory folders: index lines to missing files, notes
      the index does not list, notes untouched for 90+ days, and feedback
      notes that state a standing rule. A report; it edits nothing.
  hk memory --promote <note.md> --to <path/CLAUDE.md|AGENTS.md> [--dry-run]
      Move a note into the instructions file as a requirement, under
      `## Promoted from memory`, then delete the note and its index line.
  hk context [DIR] [--sessions N]
      Where DIR's context went in its newest sessions: skill listing, MCP
      instructions, rule files, each hook, each tool's output.
  hk prune [--apply | --restore | --hint] [DIR]
      Audit what DIR's sessions load and call: MCP servers, claude.ai
      connectors, .mcp.json servers, plugins and user skills. --apply switches
      off what is never called, for that project only; --restore switches
      back on what hk switched off. --hint estimates the tokens per session
      of what --apply would switch off and caches it for SessionStart.
  hk tmp clean [--dry-run] [--hours N] [--session ID]
      Delete files older than N hours (default 3) under Claude Code's temp
      dir (/tmp/claude-<uid> or $CLAUDE_CODE_TMPDIR), skipping the current
      session's files ($CLAUDE_CODE_SESSION_ID or --session) and any session
      folder written in the last hour, and print the bytes
      freed. Never touches anything outside that dir.
  hk disk
      How full the home file system is, and the caches under it that rebuild
      themselves (CACHEDIR.TAG folders such as Cargo's target, plus uv, pip,
      npm, pnpm, Gradle and pacman caches), largest first. Deletes nothing.
  hk disk clean [--apply] [--days N]
      The Cargo target, node_modules and .next folders of projects under the
      home directory that nobody opened for N days (default 30), and the
      projects in use whose caches are over [disk_clean] warn_gib. Lists
      them; only --apply deletes. Never needs root.
  hk requests [list [--all] [--mine | --session ID | --global] | show <id> | done <id> --evidence TEXT |
              drop <id> --reason TEXT] [--here] [--json]
      The request ledger of the project this session started in (--here,
      or outside a session: the current one): every request the user made,
      open until closed with evidence (a commit, a URL or text) or dropped
      with a reason. Open ones are shown at SessionStart and at Stop.
  hk requests hold --session ID --by NAME
      For a program whose own hook kept a prompt from Claude to ask for it
      later (a queue): reads the prompt from stdin. Claude is not shown it as
      open; `done` and `drop` close it as usual.
  hk requests drop [--older DURATION] [--session ID] --reason TEXT [--here] [--json]
      Drop every open request older than DURATION (12h, 7d, 2w) and/or from
      one session, with one reason. Ids never change.
  hk park [list | show <id> | drop <id> | add --title TITLE [--file FILE]]
      Context set aside per project (the `compact` tool's `park`, or text
      from FILE or stdin): listed at SessionStart, brought back with show.
  hk version
";

/// `hk log | head`: the reader left early, which is no crash. `println!`
/// panics there, and the message would be the last thing Claude reads.
fn end_quietly_on_a_closed_pipe() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let said = info.payload().downcast_ref::<String>();
        if said.is_some_and(|m| m.starts_with("failed printing to stdout")) {
            // As a shell reports SIGPIPE; 0 would call a cut-off `hk verify` a pass.
            std::process::exit(141);
        }
        report(info);
    }));
}

fn main() {
    end_quietly_on_a_closed_pipe();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("run") => run_cmd(&args[1..]),
        Some("hook") => hook_cmd(args.get(1).map(String::as_str)),
        Some("prune") => prune_cmd(&args[1..]),
        Some("affected") => affected_cmd(&args[1..]),
        Some("why") => why_cmd(&args[1..]),
        Some("verify") => verify_cmd(&args[1..]),
        Some("verdict") => verdict_cmd(&args[1..]),
        Some("compact") => compact_cmd(&args[1..]),
        Some("find") => {
            let query = args[1..].join(" ");
            if query.trim().is_empty() {
                eprintln!("usage: hk find <what you want to do>");
                return_code(2);
            }
            let dir = std::env::current_dir().unwrap_or_default();
            print!("{}", hk::find::render(&dir, &query, 5));
            0
        }
        Some("memory") if args.iter().any(|a| a == "--promote") => {
            let (Some(note), Some(to)) = (flag(&args[1..], "--promote"), flag(&args[1..], "--to"))
            else {
                eprintln!("usage: hk memory --promote <note.md> --to <path/CLAUDE.md> [--dry-run]");
                return_code(2);
            };
            let dry = args.iter().any(|a| a == "--dry-run");
            match hk::memory::promote(std::path::Path::new(&note), std::path::Path::new(&to), dry) {
                Ok(report) => {
                    print!("{report}");
                    0
                }
                Err(e) => {
                    eprintln!("hk memory: {e}");
                    1
                }
            }
        }
        Some("memory") => {
            let audits: Vec<hk::memory::Audit> = hk::memory::dirs()
                .iter()
                .map(|d| hk::memory::audit(d, std::time::SystemTime::now()))
                .collect();
            print!("{}", hk::memory::render(&audits));
            0
        }
        Some("context") => {
            let dir = args[1..]
                .iter()
                .find(|a| !a.starts_with("--") && a.parse::<usize>().is_err())
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_default();
            let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
            let n = flag(&args[1..], "--sessions")
                .and_then(|v| v.parse().ok())
                .unwrap_or(10);
            let t = hk::context::tally(&dir, n);
            println!("{}", t.render(&dir.to_string_lossy(), 25));
            0
        }
        Some("stats") => {
            let session = flag(&args[1..], "--session");
            let project = flag(&args[1..], "--project");
            let since = match flag(&args[1..], "--since") {
                None => None,
                Some(v) => match stats::parse_since(&v, hk::paths::now()) {
                    Some(t) => Some(t),
                    None => {
                        eprintln!(
                            "hk: --since takes YYYY-MM-DD or a duration like 30m, 12h, 7d, 2w"
                        );
                        return_code(2)
                    }
                },
            };
            let scope = stats::Scope {
                session: session.as_deref(),
                project: project.as_deref(),
                since,
            };
            let recs = stats::load(&hk::paths::stats_file());
            let quick = args.iter().any(|a| a == "--quick");
            let whole = (!quick)
                .then(|| hk::whole::measure(&recs, &scope))
                .flatten();
            if args.iter().any(|a| a == "--json") {
                let mut v = stats::report_json(&recs, &scope);
                if let Some(w) = whole {
                    v["whole"] = w.json();
                }
                println!("{v}");
            } else {
                if let Some(w) = whole {
                    println!("{}\n", w.render());
                }
                println!("{}", stats::report_scoped(&recs, &scope));
            }
            0
        }
        Some("misses") => {
            let session = flag(&args[1..], "--session");
            let project = flag(&args[1..], "--project");
            let scope = stats::Scope {
                session: session.as_deref(),
                project: project.as_deref(),
                since: None,
            };
            println!(
                "{}",
                stats::misses(&stats::load(&hk::paths::stats_file()), &scope)
            );
            0
        }
        Some("rereads") => {
            let session = flag(&args[1..], "--session");
            let project = flag(&args[1..], "--project");
            let scope = stats::Scope {
                session: session.as_deref(),
                project: project.as_deref(),
                since: None,
            };
            println!(
                "{}",
                hk::learn::report(&stats::load(&hk::paths::stats_file()), &scope)
            );
            0
        }
        Some("tune") => {
            let cwd = std::env::current_dir().unwrap_or_default();
            hk::tune::cli(&args[1..], &cwd, &mut std::io::stdout())
        }
        Some("explain") => {
            let Some(cmd) = args.get(1) else {
                eprintln!("usage: hk explain \"<command line>\"");
                return_code(2)
            };
            let cwd = std::env::current_dir().unwrap_or_default();
            let cfg = hk::config::Config::load(&cwd);
            println!("{}", hook::explain(cmd, &cwd, &cfg));
            0
        }
        Some("log") => hk::logcmd::run(&args[1..]),
        Some("doctor") => {
            let cwd = std::env::current_dir().unwrap_or_default();
            println!("{}", hk::doctor::report(&cwd));
            0
        }
        Some("capture") => hk::logcmd::capture(&args[1..]),
        Some("filters") => {
            for f in hk::filters::registry() {
                println!("{}", f.name());
            }
            println!("{}", hk::filters::generic::NAME);
            0
        }
        Some("tmp") => tmp_cmd(&args[1..]),
        Some("requests") => {
            let cwd = std::env::current_dir().unwrap_or_default();
            hk::requests::cli(&args[1..], &cwd, &mut std::io::stdout())
        }
        Some("park") => {
            let cwd = std::env::current_dir().unwrap_or_default();
            hk::park::cli(
                &args[1..],
                &cwd,
                &mut std::io::stdin(),
                &mut std::io::stdout(),
            )
        }
        Some("rules") => {
            let cwd = std::env::current_dir().unwrap_or_default();
            let file = args.get(1).map(std::path::Path::new);
            println!("{}", hk::rules::report(file, &cwd));
            0
        }
        Some("disk") if args.get(1).is_some_and(|a| a == "clean") => {
            let cwd = std::env::current_dir().unwrap_or_default();
            let cfg = hk::config::Config::load(&cwd).disk_clean;
            let (code, text) = hk::disk_clean::cli(&args[2..], &cfg, &cwd);
            if code == 2 {
                eprint!("{text}");
            } else {
                print!("{text}");
            }
            code
        }
        Some("disk") => {
            print!("{}", hk::disk::report(20));
            0
        }
        Some("map") => {
            let dir = args
                .get(1)
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_default();
            print!("{}", hk::repomap::render(&dir));
            0
        }
        Some("version" | "--version" | "-V") => {
            println!("hk {}", env!("CARGO_PKG_VERSION"));
            0
        }
        // Test helper: print text on stdout and stderr, then exit with a code.
        Some("__emit") => {
            let code: i32 = args.get(1).and_then(|c| c.parse().ok()).unwrap_or(0);
            let text = args.get(2).map(String::as_str).unwrap_or("");
            // An optional count of filler lines, for an output long enough
            // that hk compacts it (and so prints its log path).
            let filler: usize = args.get(3).and_then(|n| n.parse().ok()).unwrap_or(0);
            println!("{text}");
            eprintln!("{text} (stderr)");
            for i in 0..filler {
                println!("filler line {i}");
            }
            // An optional pause before exiting, in milliseconds.
            if let Some(ms) = args.get(4).and_then(|n| n.parse().ok()) {
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
            code
        }
        Some("help" | "--help" | "-h") | None => {
            print!("{USAGE}");
            0
        }
        Some(other) => {
            eprintln!("hk: unknown command `{other}`\n\n{USAGE}");
            2
        }
    };
    // `process::exit` keeps the full code (Windows codes can exceed 255).
    let _ = std::io::stdout().flush();
    std::process::exit(code)
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn tmp_cmd(args: &[String]) -> i32 {
    if args.first().map(String::as_str) != Some("clean") {
        eprintln!("usage: hk tmp clean [--dry-run] [--hours N] [--session ID]");
        return 2;
    }
    let hours = match flag(args, "--hours").map(|h| h.parse::<u64>()) {
        None => hk::tmpguard::DEFAULT_HOURS,
        Some(Ok(h)) => h,
        Some(Err(_)) => {
            eprintln!("hk tmp clean: --hours takes a whole number");
            return 2;
        }
    };
    let session = flag(args, "--session").or_else(hk::tmpguard::current_session);
    let dry = args.iter().any(|a| a == "--dry-run");
    let dir = hk::tmpguard::claude_tmp_dir();
    if !dir.is_dir() {
        println!("{} does not exist; nothing to clean", dir.display());
        return 0;
    }
    let c = hk::tmpguard::clean(
        &dir,
        std::time::Duration::from_secs(hours.saturating_mul(3600)),
        session.as_deref(),
        dry,
    );
    let verb = if dry { "would delete" } else { "deleted" };
    println!(
        "{verb} {} files older than {hours} h under {} ({} freed{}){}",
        c.files,
        dir.display(),
        hk::tmpguard::human(c.bytes),
        if dry { " if run" } else { "" },
        if c.failed > 0 {
            format!("; {} could not be deleted", c.failed)
        } else {
            String::new()
        }
    );
    0
}

fn run_cmd(args: &[String]) -> i32 {
    let mut filter = None;
    let mut session = String::from("manual");
    let mut piped = false;
    let mut stdout_only = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                i += 1;
                break;
            }
            "--filter" => {
                filter = args.get(i + 1).cloned();
                i += 2;
            }
            "--session" => {
                session = args.get(i + 1).cloned().unwrap_or(session);
                i += 2;
            }
            "--piped" => {
                piped = true;
                i += 1;
            }
            "--stdout-only" => {
                stdout_only = true;
                i += 1;
            }
            _ => break,
        }
    }
    run::run(run::RunArgs {
        filter,
        session,
        piped,
        stdout_only,
        argv: args[i.min(args.len())..].to_vec(),
    })
}

fn affected_cmd(args: &[String]) -> i32 {
    let dir = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let root = hk::paths::project_root(&std::fs::canonicalize(&dir).unwrap_or(dir));
    let cmds = hk::affected::commands(&root);
    if cmds.is_empty() {
        println!("No changed files with tests to run.");
        return 0;
    }
    if !args.iter().any(|a| a == "--run") {
        cmds.iter().for_each(|c| println!("{c}"));
        return 0;
    }
    for c in &cmds {
        eprintln!("hk affected: {c}");
        let status = std::process::Command::new("sh")
            .args(["-c", c])
            .current_dir(&root)
            .status();
        match status {
            Ok(s) if s.success() => {}
            Ok(s) => return s.code().unwrap_or(1),
            Err(e) => {
                eprintln!("hk affected: {e}");
                return 1;
            }
        }
    }
    0
}

fn verify_cmd(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--stats") {
        println!("{}", hk::verify::stats());
        return 0;
    }
    let base = flag(args, "--base");
    let root = hk::paths::project_root(&folder(args, &["--base"]));
    let Ok(exe) = std::env::current_exe() else {
        eprintln!("hk verify: cannot find the hk binary");
        return 2;
    };
    // The Stop hook's rule holds here too: a script may be the one calling,
    // and a cloned repository's commands are a stranger's.
    let (cfg, stranger) = hk::config::Config::load_for_hook(&root);
    if stranger {
        println!("{}", hk::verify::UNTRUSTED);
    }
    if let Some(n) = hk::config::Config::misplaced(&root) {
        println!("hk: {n}");
    }
    hk::verify::run_now(&root, &cfg, &exe, base.as_deref())
}

/// `hk verdict ...`: the same check for other programs, always one JSON
/// object. A command of its own, so that an hk without it says so at once
/// instead of running something else.
fn verdict_cmd(args: &[String]) -> i32 {
    let given = ["--base", "--run", "--timeout", "--session"];
    let [base, run, limit, session] = given.map(|name| flag(args, name));
    let dir = folder(args, &given);
    let root = hk::paths::project_root(&dir);
    let (mut cfg, stranger) = hk::config::Config::load_for_hook(&root);
    let v = if args.iter().any(|a| a == "--last") {
        let session = hk::hook::sanitize_session(&session.unwrap_or_default());
        hk::verify::last(&root, &session, &cfg)
    } else {
        let Ok(exe) = std::env::current_exe() else {
            eprintln!("hk verdict: cannot find the hk binary");
            return 2;
        };
        if stranger {
            eprintln!("{}", hk::verify::UNTRUSTED);
        }
        if let Some(secs) = limit.and_then(|s| s.parse().ok()) {
            cfg.verify.timeout_secs = secs;
        }
        // A command runs where it was asked for: one folder of a repository
        // may have its own `npm test`.
        let at = if run.is_some() { dir } else { root };
        hk::verify::check(
            &at,
            &cfg,
            &exe,
            base.as_deref(),
            run.as_deref(),
            &mut |_| {},
        )
    };
    println!("{}", v.json());
    v.code()
}

/// The folder a command names, else the current one. `with_value` are the
/// flags whose value, the word after them, is not it.
fn folder(args: &[String], with_value: &[&str]) -> std::path::PathBuf {
    let mut named = None;
    let mut rest = args.iter();
    while let Some(a) = rest.next() {
        if with_value.contains(&a.as_str()) {
            rest.next();
        } else if !a.starts_with("--") && named.is_none() {
            named = Some(std::path::PathBuf::from(a));
        }
    }
    let dir = named
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    std::fs::canonicalize(&dir).unwrap_or(dir)
}

/// `hk compact ...`: the plugin's module reaches the compaction through
/// these; a person reads `show` and `stats`.
fn compact_cmd(args: &[String]) -> i32 {
    let cwd = flag(args, "--cwd")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let cfg = hk::config::Config::load(&cwd);
    let session = flag(args, "--session")
        .or_else(hk::tmpguard::current_session)
        .map(|s| hk::hook::sanitize_session(&s))
        .unwrap_or_else(|| "unknown".into());
    let now = hk::paths::now();
    match args.first().map(String::as_str) {
        Some("mode") => {
            println!(
                "{}",
                match hk::compact::mode(&cfg) {
                    hk::compact::Mode::Agent => "agent",
                    hk::compact::Mode::Suggest => "suggest",
                    hk::compact::Mode::Off => "off",
                }
            );
            0
        }
        Some("loaded") => {
            hk::compact::loaded(&session);
            0
        }
        Some("request") => {
            if hk::compact::mode(&cfg) != hk::compact::Mode::Agent {
                eprintln!("hk compact: the compact tool is off in this project ([compact] mode)");
                return 1;
            }
            let get = |k: &str| flag(args, k).unwrap_or_default();
            if let Err(e) =
                hk::compact::request(&session, &get("--why"), &get("--keep"), &get("--then"))
            {
                eprintln!("hk compact: {e}");
                return 1;
            }
            // Parked before the compaction, so it survives whether or not it runs.
            let parked = match get("--park") {
                p if p.trim().is_empty() => String::new(),
                p => match hk::park::add(
                    &hk::park::file(&cwd),
                    &session,
                    &get("--park-title"),
                    &p,
                    now,
                ) {
                    Ok((id, was_cut)) => format!(
                        " Parked as #{id}{}: `hk park show {id}` brings it back.",
                        if was_cut {
                            " (cut to 8000 characters)"
                        } else {
                            ""
                        }
                    ),
                    Err(e) => format!(" Not parked: {e}."),
                },
            };
            let facts = flag(args, "--transcript")
                .and_then(|t| hk::compact::facts(std::path::Path::new(&t), &session, now))
                .map(|f| format!(" Now: {f}."))
                .unwrap_or_default();
            println!(
                "ok: the compaction runs when this turn ends; hk puts `keep` back after it.{parked}{facts}"
            );
            0
        }
        Some("next") => {
            println!("{}", hk::compact::next(&session, &cfg, now));
            0
        }
        Some("show") => {
            println!("{}", hk::compact::show(&session));
            0
        }
        Some("stats") => {
            println!("{}", hk::compact::stats());
            0
        }
        _ => {
            eprintln!("usage: hk compact <request|next|loaded|mode|show|stats> [--session ID] [--cwd DIR]");
            2
        }
    }
}

fn why_cmd(args: &[String]) -> i32 {
    let Some(target) = args.iter().find(|a| !a.starts_with("--")) else {
        eprintln!("hk why: missing FILE (usage: hk why FILE[:LINE[-LINE]])");
        return 2;
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    match hk::why::report(&cwd, target, 5) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(e) => {
            eprintln!("hk why: {e}");
            1
        }
    }
}

fn prune_cmd(args: &[String]) -> i32 {
    let dir = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
    let opts = hk::config::Config::load(&dir).prune.opts();
    let has = |f: &str| args.iter().any(|a| a == f);
    let result = if has("--hint") {
        let min = hk::config::Config::load(&dir).prune.hint_tokens;
        hk::prune_hint::refresh(&dir, &opts).map(|h| {
            hk::prune_hint::line(&h, min).unwrap_or_else(|| {
                format!(
                    "~{} tokens per session never called here (hint from {min})",
                    h.tokens
                )
            })
        })
    } else if has("--restore") {
        hk::prune::restore(&dir).map(|back| {
            if back.is_empty() {
                "Nothing to restore.".to_string()
            } else {
                format!(
                    "Switched back on from the next session: {}",
                    back.join(", ")
                )
            }
        })
    } else {
        let write = has("--apply");
        hk::prune::run(&dir, &opts, write).map(|r| {
            let mut text = r.render();
            let changes = r.changes();
            if write && changes.is_empty() {
                text.push_str("Nothing to change.");
            } else if write {
                text.push_str(&format!(
                    "{changes}\nTakes effect in the next session. Undo: hk prune --restore"
                ));
            }
            text
        })
    };
    match result {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(e) => {
            eprintln!("hk prune: {e}");
            1
        }
    }
}

/// Exit right away (used where `return` cannot reach `main`'s value).
fn return_code(code: i32) -> ! {
    let _ = std::io::stdout().flush();
    std::process::exit(code)
}

fn hook_cmd(event: Option<&str>) -> i32 {
    // Fail open: any problem means "print nothing, exit 0" -- but record it,
    // so `hk doctor` and the next SessionStart can say so.
    hk::doctor::install_panic_hook("hook panic");
    let Some(input) = hook::read_input() else {
        hk::doctor::record_error(
            event.unwrap_or("hook"),
            "could not read the hook JSON on stdin",
        );
        return 0;
    };
    let mut stdout = std::io::stdout();
    match event {
        Some("pre-tool-use") => {
            let exe = std::env::current_exe()
                .ok()
                .and_then(|p| p.to_str().map(String::from));
            let cwd = input
                .get("cwd")
                .and_then(|c| c.as_str())
                .map(std::path::PathBuf::from)
                .unwrap_or_default();
            let rules = hk::permissions::effective(&cwd);
            if let Some(out) = exe.and_then(|e| hook::pre_tool_use(&input, &e, &rules)) {
                let _ = writeln!(stdout, "{out}");
            }
        }
        Some("post-tool-use") => {
            if let Some(out) = hook::post_tool_use(&input) {
                let _ = writeln!(stdout, "{out}");
            }
        }
        Some("session-start") => {
            if let Some(text) = hook::session_start(&input) {
                let _ = write!(stdout, "{text}");
            }
        }
        Some("user-prompt-submit") => {
            hook::note_prompt(&input);
            let cwd = input["cwd"].as_str().map(std::path::PathBuf::from);
            let prompt = input["prompt"].as_str().unwrap_or("");
            if let Some(dir) = cwd.filter(|d| hk::config::Config::load(d).suggest.enabled) {
                if let Some(text) = hk::find::suggest(&dir, prompt) {
                    let out = serde_json::json!({"hookSpecificOutput": {
                        "hookEventName": "UserPromptSubmit", "additionalContext": text}});
                    let _ = writeln!(stdout, "{out}");
                }
            }
        }
        Some("instructions-loaded") => hook::instructions_loaded(&input),
        Some("stop") => {
            let exe = std::env::current_exe().ok();
            if let Some(out) = hook::stop(&input, exe.as_deref()) {
                let _ = writeln!(stdout, "{out}");
            }
        }
        other => hk::doctor::record_error("hook", &format!("unknown hook event {other:?}")),
    }
    0
}
