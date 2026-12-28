//! `hk run`: execute a command, tee its raw output to a local log, print a
//! compact summary, and exit with the command's exact exit code.
//!
//! Golden rule: whenever the printed output hides or rewrites any of the raw
//! output (ANSI colours aside), the path to the full log is printed. A command
//! still running after `HEADER_AFTER` prints it *first* and flushed, so it
//! reaches Claude even if the Bash tool's timeout kills us mid-run. One that
//! ends sooner prints it only when something was hidden: a short output that
//! needs no summary is printed as it is, with no header, footer or log, since
//! those cost more tokens than the output itself.

use crate::config::Config;
use crate::filters::{self, generic, Cmd};
use crate::stats::{self, Record};
use crate::text;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

/// Logs older than this are pruned on each run.
const MAX_AGE_SECS: u64 = 7 * 24 * 3600;
/// Above this many logs, the oldest are pruned, but never one written in the
/// last hour or by the running session.
const MAX_LOGS: usize = 1000;
const MIN_AGE_SECS: u64 = 3600;
/// A command still running after this long gets its log path printed up
/// front, so a timeout kill leaves it in Claude's output.
const HEADER_AFTER: std::time::Duration = std::time::Duration::from_secs(2);
/// The characters of the header and footer lines besides the log path.
const FRAME_CHARS: usize = 64;

pub struct RunArgs {
    pub filter: Option<String>,
    pub session: String,
    /// The output is piped into `tail`/`head`: print the log path last as
    /// well as first, so it survives whichever end the slice keeps.
    pub piped: bool,
    /// Capture stdout only and let stderr through untouched (for a pipe
    /// without `2>&1`, where the next stage never saw stderr).
    pub stdout_only: bool,
    pub argv: Vec<String>,
}

/// Result of compacting one command's output.
#[derive(Debug, PartialEq, Eq)]
pub struct Compacted {
    pub filter: &'static str,
    pub text: String,
    /// True when `text` dropped or rewrote something from the cleaned output.
    pub changed: bool,
}

/// Pure compaction step (no I/O), used by `hk run` and by the fixture tests.
pub fn compact(
    filter: Option<&'static dyn filters::Filter>,
    raw: &str,
    exit: i32,
    cfg: &Config,
) -> Compacted {
    let cleaned = text::clean(raw);
    let cleaned_trim = cleaned.trim_end();
    let specific =
        filter.and_then(|f| f.filter(&cleaned, exit, &cfg.limits).map(|t| (f.name(), t)));
    let (name, text) = match specific {
        // A "summary" longer than the output itself is no summary. The output
        // itself is an answer: the filter wants it shown whole.
        Some((n, t)) if t == cleaned_trim || t.chars().count() < cleaned_trim.chars().count() => {
            (n, t)
        }
        _ => (generic::NAME, generic::filter(&cleaned, &cfg.limits)),
    };
    let text = text::cut_lines(text, cfg.limits.line_chars);
    let changed = text != cleaned_trim || raw.trim_end() != cleaned_trim;
    Compacted {
        filter: name,
        text,
        changed,
    }
}

pub fn run(args: RunArgs) -> i32 {
    if args.argv.is_empty() {
        eprintln!("hk run: missing command (usage: hk run [--filter NAME] [--session ID] -- <cmd> [args...])");
        return 2;
    }
    let started = std::time::Instant::now();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut cfg = Config::load(&cwd);
    let parsed = Cmd::from_argv(&args.argv);
    if let Some(n) = parsed
        .as_ref()
        .and_then(|c| cfg.limits.commands.get(&c.program))
    {
        cfg.limits.generic_max_lines = *n;
        // Fewer lines than the two ends would show: the cap is the smaller.
        cfg.limits.head = cfg.limits.head.min(n.div_ceil(2));
        cfg.limits.tail = cfg.limits.tail.min(n / 2);
    }
    let filter = match &args.filter {
        Some(n) => filters::by_name(n),
        None => parsed
            .as_ref()
            .and_then(|c| crate::hook::choose_filter(c, Some(&cwd), &cfg))
            .and_then(filters::by_name),
    };
    let filter_name = filter.map_or(generic::NAME, |f| f.name());
    // Limits follow how often the agent re-read this filter's logs here.
    let factor = if cfg.adapt.loosen || cfg.adapt.tighten {
        let f = crate::learn::scale(
            &crate::paths::stats_file(),
            &crate::paths::project_root(&cwd).display().to_string(),
            filter_name,
            cfg.adapt.tighten,
            now(),
        );
        if f > 1.0 && !cfg.adapt.loosen {
            1.0
        } else {
            f
        }
    } else {
        1.0
    };
    if factor != 1.0 {
        cfg.limits = crate::learn::scaled(&cfg.limits, factor);
    }
    let log_path = new_log_path(&args.session, filter_name);
    let mut log = open_log(&log_path, &args.argv, &cwd);

    let mut stdout = std::io::stdout();
    let header = Header::start(log.is_some().then(|| log_path.clone()));

    let (raw, status) = match execute(&args.argv, log.as_mut(), !args.stdout_only) {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(stdout, "hk: failed to run `{}`: {e}", args.argv[0]);
            return 127;
        }
    };
    let exit = exit_code(status);
    if let Some(f) = log.as_mut() {
        let _ = writeln!(f, "\n[hk] exit code: {exit}");
    }

    let c = compact(filter, &raw, exit, &cfg);
    let project = crate::paths::project_root(&cwd);
    crate::session::note_test(
        &args.session,
        &args.argv,
        &c.text,
        log.is_some().then_some(log_path.as_path()),
    );
    let diff = crate::history::compare(&project, &args.argv, &c.text, filter_name);
    let cleaned = text::clean(&raw);
    let whole = cleaned.trim_end();
    let frame = log_path.as_os_str().len() + FRAME_CHARS;
    // Nothing hidden, or the whole output no longer than summary + frame:
    // print it as it is. A diff against the last run or a header the timer
    // already printed is no reason to wrap a short output: the frame alone
    // would make it longer. The log goes when its path was never printed.
    if !c.changed || whole.chars().count() <= c.text.chars().count() + frame {
        let header_printed = !header.finish(false);
        let _ = writeln!(stdout, "{whole}");
        let _ = stdout.flush();
        drop(log);
        let shown = if header_printed {
            whole.chars().count() + frame
        } else {
            let _ = std::fs::remove_file(&log_path);
            whole.chars().count()
        };
        record(
            &args,
            &raw,
            shown,
            &project,
            exit,
            started,
            &format!("passthrough:{filter_name}"),
        );
        return exit;
    }
    header.finish(true);
    let _ = writeln!(stdout, "{}", c.text);
    if let Some(d) = &diff {
        let _ = writeln!(stdout, "{d}");
    }
    let secs = started.elapsed().as_secs_f64();
    let omitted = raw.lines().count().saturating_sub(c.text.lines().count());
    // One fixed, parseable line: scripts can read it, and it shows the time.
    let _ = write!(
        stdout,
        "[hk] filter={} exit={exit} time={secs:.1}s omitted={omitted}",
        c.filter
    );
    if factor != 1.0 {
        // Say so: the agent and the person can tell why the summary is longer.
        let _ = write!(stdout, " limits=x{factor}");
    }
    if args.piped && log.is_some() {
        let _ = write!(stdout, " log={}", log_path.display());
    }
    let _ = writeln!(stdout);
    let _ = stdout.flush();

    if c.filter == crate::learn::RERUN_FILTER {
        crate::session::note_run(&args.session, c.filter, &args.argv, now());
    }
    // The log is kept even when nothing was hidden: its path was already printed.
    record(
        &args,
        &raw,
        c.text.chars().count() + frame,
        &project,
        exit,
        started,
        c.filter,
    );
    exit
}

/// Append the stats record and prune old logs.
fn record(
    args: &RunArgs,
    raw: &str,
    out: usize,
    project: &Path,
    exit: i32,
    started: std::time::Instant,
    filter: &str,
) {
    // `passthrough:<filter tried>`: printed unchanged.
    let (filter, kind) = match filter.split_once(':') {
        Some((p, _)) => (p, filter.to_string()),
        None => (filter, String::new()),
    };
    let rec = Record {
        ts: now(),
        session: args.session.clone(),
        filter: filter.to_string(),
        raw: raw.chars().count(),
        out,
        project: project.display().to_string(),
        exit: Some(exit),
        ms: Some(started.elapsed().as_millis() as u64),
        // Which filter a passthrough went through, to tell which wraps never pay.
        kind,
        ver: String::new(),
        prog: args
            .argv
            .first()
            .map(|p| filters::program_name(p))
            .unwrap_or_default(),
    };
    let _ = stats::append(&crate::paths::stats_file(), &rec);
    prune_logs(&crate::paths::logs_dir(), &args.session);
}

/// The `[hk] log: <path>` line: printed by a timer once the command has run
/// `HEADER_AFTER`, else by `finish` when the output needs it.
struct Header {
    path: Option<PathBuf>,
    /// (finished, printed), under one lock so the timer and `finish` agree.
    state: std::sync::Arc<(std::sync::Mutex<(bool, bool)>, std::sync::Condvar)>,
}

impl Header {
    fn start(path: Option<PathBuf>) -> Header {
        let state = std::sync::Arc::new((
            std::sync::Mutex::new((false, false)),
            std::sync::Condvar::new(),
        ));
        if let Some(p) = path.clone() {
            let st = state.clone();
            std::thread::spawn(move || {
                let (lock, cv) = &*st;
                let Ok(g) = lock.lock() else { return };
                let Ok((mut g, _)) = cv.wait_timeout_while(g, HEADER_AFTER, |s| !s.0) else {
                    return;
                };
                if !g.0 {
                    print_header(&p);
                    g.1 = true;
                }
            });
        }
        Header { path, state }
    }

    /// Stop the timer; print the header now when `needed` and not printed
    /// yet. Returns true when the output may go without it (nothing printed).
    fn finish(&self, needed: bool) -> bool {
        let (lock, cv) = &*self.state;
        let mut g = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        g.0 = true;
        cv.notify_all();
        if g.1 {
            return false;
        }
        if needed {
            if let Some(p) = &self.path {
                print_header(p);
                g.1 = true;
            }
        }
        !needed
    }
}

fn print_header(path: &Path) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "[hk] log: {}", path.display());
    let _ = out.flush();
}

/// How long to keep reading after the command itself ended, while something
/// it left in the background still holds its output open.
const GRACE: std::time::Duration = std::time::Duration::from_millis(500);

/// Run `argv` with stdout and stderr merged into one pipe (preserving their
/// interleaving), teeing every chunk to `log` as it arrives.
fn execute(
    argv: &[String],
    mut log: Option<&mut std::fs::File>,
    merge: bool,
) -> std::io::Result<(String, ExitStatus)> {
    use std::sync::mpsc::{channel, RecvTimeoutError};
    let (mut reader, writer) = std::io::pipe()?;
    let spare = reader.try_clone()?;
    let mut child = spawn(argv, &writer, merge)?;
    drop(writer);
    let (tx, rx) = channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => return,
                Ok(n) if tx.send(buf[..n].to_vec()).is_err() => return,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    });
    let mut raw = Vec::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut masker = crate::redact::Masker::default();
    let mut ended: Option<(ExitStatus, std::time::Instant)> = None;
    loop {
        let wait = match ended {
            Some((_, until)) => until.saturating_duration_since(std::time::Instant::now()),
            None => std::time::Duration::from_millis(100),
        };
        let chunk = match rx.recv_timeout(wait) {
            Ok(c) => c,
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) if ended.is_some() => {
                // A server left running by the command. A shell would return
                // here too, so do we; its output goes on being read, or its
                // next write would kill it.
                keep_draining(spare);
                raw.extend_from_slice(
                    b"\n[hk] a process left in the background still holds the output; \
                      what it prints from here on is not shown\n",
                );
                break;
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some(s) = child.try_wait()? {
                    ended = Some((s, std::time::Instant::now() + GRACE));
                }
                continue;
            }
        };
        if let Some(f) = log.as_deref_mut() {
            // Masked line by line, so a secret split across reads is still seen.
            pending.extend_from_slice(&chunk);
            if let Some(nl) = pending.iter().rposition(|b| *b == b'\n') {
                let done: Vec<u8> = pending.drain(..=nl).collect();
                let _ = f.write_all(mask(&done, &mut masker).as_bytes());
            }
        }
        raw.extend_from_slice(&chunk);
    }
    if let Some(f) = log {
        let _ = f.write_all(mask(&pending, &mut masker).as_bytes());
    }
    let status = match ended {
        Some((s, _)) => s,
        None => child.wait()?,
    };
    Ok((String::from_utf8_lossy(&raw).into_owned(), status))
}

/// Hand the read end of the pipe to a process that outlives us.
fn keep_draining(reader: std::io::PipeReader) {
    #[cfg(unix)]
    {
        let mut c = Command::new("cat");
        c.stdin(reader).stdout(Stdio::null()).stderr(Stdio::null());
        crate::proc::own_group(&mut c);
        let _ = c.spawn();
    }
    #[cfg(not(unix))]
    drop(reader);
}

fn mask(bytes: &[u8], masker: &mut crate::redact::Masker) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    for l in text.split_inclusive('\n') {
        let (body, nl) = match l.strip_suffix('\n') {
            Some(b) => (b, "\n"),
            None => (l, ""),
        };
        out.push_str(&masker.line(body));
        out.push_str(nl);
    }
    out
}

fn spawn(
    argv: &[String],
    writer: &std::io::PipeWriter,
    merge: bool,
) -> std::io::Result<std::process::Child> {
    let build = |prog: &str, args: &[String]| -> std::io::Result<Command> {
        let mut c = Command::new(prog);
        c.args(args)
            .stdin(Stdio::inherit())
            .stdout(writer.try_clone()?);
        if merge {
            c.stderr(writer.try_clone()?);
        } else {
            c.stderr(Stdio::inherit());
        }
        Ok(c)
    };
    match build(&argv[0], &argv[1..])?.spawn() {
        Ok(c) => Ok(c),
        // Windows: `npm`, `pnpm`, `npx` are `.cmd` shims that CreateProcess
        // cannot start directly; run those through `cmd /C`.
        Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::NotFound => {
            let shim = crate::format::which(&argv[0], Path::new(".")).filter(|p| {
                p.extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|x| x.eq_ignore_ascii_case("cmd") || x.eq_ignore_ascii_case("bat"))
            });
            match shim {
                Some(p) => {
                    let mut args = vec!["/C".to_string(), p.to_string_lossy().into_owned()];
                    args.extend_from_slice(&argv[1..]);
                    build("cmd", &args)?.spawn()
                }
                None => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}

fn exit_code(status: ExitStatus) -> i32 {
    if let Some(c) = status.code() {
        return c;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    1
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `<nanos>-<pid>-<session>-<filter>.log`. The session and filter are
/// sanitised to `[A-Za-z0-9_-]`, so `-` splits are only used for the prefix.
fn new_log_path(session: &str, filter: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let session: String = session
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    crate::paths::logs_dir().join(format!(
        "{nanos}-{}-{session}-{filter}.log",
        std::process::id()
    ))
}

fn open_log(path: &Path, argv: &[String], cwd: &Path) -> Option<std::fs::File> {
    crate::paths::create_private_dir(path.parent()?).ok()?;
    let mut f = crate::paths::private()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .ok()?;
    let _ = writeln!(
        f,
        "[hk] cwd: {}\n[hk] command: {}\n",
        cwd.display(),
        crate::redact::line(&argv.join(" "))
    );
    Some(f)
}

/// Seconds since the epoch encoded in a log name, if any.
pub fn log_time(p: &Path) -> Option<u64> {
    let name = p.file_name()?.to_str()?;
    let nanos: u128 = name.split('-').next()?.parse().ok()?;
    Some((nanos / 1_000_000_000) as u64)
}

fn prune_logs(dir: &Path, session: &str) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let now = now();
    let mut names: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "log"))
        .collect();
    // File names start with a nanosecond timestamp, so lexical order is age order.
    names.sort();
    let tag = format!("-{session}-");
    let mut left = names.len();
    for p in &names {
        let age = log_time(p).map_or(u64::MAX, |t| now.saturating_sub(t));
        let mine = p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.contains(&tag));
        let expired = age > MAX_AGE_SECS;
        let over = left > MAX_LOGS && age > MIN_AGE_SECS && !mine;
        if expired || over {
            let _ = std::fs::remove_file(p);
            left -= 1;
        }
    }
}
