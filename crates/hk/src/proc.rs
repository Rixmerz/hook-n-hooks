//! Running other programs with a time limit, without leaving anything behind.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long to wait for the output of a program that already ended: a daemon
/// it started (`prettierd`, `eslint_d`) may keep the pipe open for good.
const DRAIN: Duration = Duration::from_millis(500);

/// Put `cmd` in a process group of its own, so [`kill_group`] reaches its
/// children too. No effect on Windows.
pub fn own_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

/// Kill `child` and, when it leads its own group, everything it started.
pub fn kill_group(child: &mut Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-9", "--", &format!("-{}", child.id())])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// What a program printed and whether it succeeded.
pub struct Output {
    pub ok: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    pub fn text(&self) -> String {
        let mut s = String::from_utf8_lossy(&self.stdout).into_owned();
        s.push_str(&String::from_utf8_lossy(&self.stderr));
        s
    }
}

/// Run `cmd` with `input` on its stdin. `None` when it could not start or was
/// still running after `limit`; then it and its children are killed.
pub fn output(mut cmd: Command, input: Option<Vec<u8>>, limit: Duration) -> Option<Output> {
    own_group(&mut cmd);
    let mut child = cmd
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    // Both pipes are read and stdin is written while waiting: a program that
    // fills one of them would otherwise block and look like a timeout.
    if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
        std::thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(&bytes);
        });
    }
    let out = child.stdout.take().map(drain);
    let err = child.stderr.take().map(drain);
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                kill_group(&mut child);
                return None;
            }
        }
    };
    let until = Instant::now() + DRAIN;
    Some(Output {
        ok: status.success(),
        stdout: collect(out, until),
        stderr: collect(err, until),
    })
}

fn drain(mut r: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                return;
            }
        }
    });
    rx
}

fn collect(rx: Option<mpsc::Receiver<Vec<u8>>>, until: Instant) -> Vec<u8> {
    let mut all = Vec::new();
    if let Some(rx) = rx {
        while let Ok(b) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            all.extend(b);
        }
    }
    all
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str, input: Option<&str>, ms: u64) -> Option<Output> {
        let mut c = Command::new("sh");
        c.args(["-c", script]);
        output(
            c,
            input.map(|s| s.as_bytes().to_vec()),
            Duration::from_millis(ms),
        )
    }

    #[test]
    fn reads_both_pipes_and_the_exit_code() {
        let o = sh("cat; echo e >&2; exit 3", Some("hi"), 5000).unwrap();
        assert!(!o.ok);
        assert_eq!((o.stdout, o.stderr), (b"hi".to_vec(), b"e\n".to_vec()));
    }

    #[test]
    fn a_daemon_holding_the_pipe_does_not_hold_us() {
        let t = Instant::now();
        let o = sh("sleep 20 & echo done", None, 10_000).unwrap();
        assert!(o.ok && o.stdout == b"done\n");
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_timeout_kills_the_children_too() {
        let mark = std::env::temp_dir().join(format!("hk-proc-{}", std::process::id()));
        let _ = std::fs::remove_file(&mark);
        let script = format!("(sleep 1; touch '{}') & wait", mark.display());
        assert!(sh(&script, None, 200).is_none());
        std::thread::sleep(Duration::from_millis(1300));
        assert!(!mark.exists());
    }
}
