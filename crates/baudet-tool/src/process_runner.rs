use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const HEAD_BYTES: usize = 8 * 1024;
const TAIL_BYTES: usize = 8 * 1024;
const CAP_BYTES: usize = HEAD_BYTES + TAIL_BYTES;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Captured {
    pub text: String,
    pub truncated: bool,
    pub length: usize,
}

impl Captured {
    pub fn section(&self, label: &str) -> String {
        if self.length == 0 {
            return String::new();
        }
        let marker = if self.truncated { format!(" (truncated, {} bytes read)", self.length) } else { String::new() };
        format!("\n--- {label}{marker} ---\n{}", self.text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcessOutcome {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    /// The user stopped the turn, so the run was cut short before it timed out.
    pub interrupted: bool,
    pub stdout: Captured,
    pub stderr: Captured,
    pub duration_ms: u64,
}

impl ProcessOutcome {
    pub fn body(&self) -> String {
        let mut out = self.stdout.section("stdout");
        out.push_str(&self.stderr.section("stderr"));
        if self.stdout.length == 0 && self.stderr.length == 0 {
            out.push_str("\n(no output)");
        }
        out
    }
}

const JOIN_MILLIS: u64 = 1_000;

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("could not run {program}: {source}")]
    Start {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("could not finish {program}: {source}")]
    Wait {
        program: String,
        #[source]
        source: std::io::Error,
    },
}

// Inherit only platform settings needed to find programs, user configuration and temp files.
pub(crate) fn restrict_environment(command: &mut Command) {
    const INHERITED: &[&str] = &[
        "PATH",
        "HOME",
        "USERPROFILE",
        "SystemRoot",
        "WINDIR",
        "ComSpec",
        "PATHEXT",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "TMPDIR",
        "TEMP",
        "TMP",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
    ];
    command.env_clear();
    for name in INHERITED {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
}

#[cfg(test)]
#[test]
fn given_a_child_environment_with_an_app_secret_when_restricted_then_only_explicit_settings_can_restore_it() {
    let mut command = Command::new("fixture");
    command.env("BAUDET_TEST_SECRET", "ambient");
    restrict_environment(&mut command);
    assert!(!command.get_envs().any(|(key, _)| key == "BAUDET_TEST_SECRET"));
    command.env("BAUDET_TEST_SECRET", "explicit");
    assert!(command
        .get_envs()
        .any(|(key, value)| { key == "BAUDET_TEST_SECRET" && value.is_some_and(|value| value == "explicit") }));
}

pub struct ProcessRunner;

impl ProcessRunner {
    pub fn run(argv: &[&str], dir: &Path, timeout: Duration) -> Result<ProcessOutcome, RunError> {
        Self::run_with(argv, dir, timeout, |_| {})
    }

    pub fn run_with(
        argv: &[&str],
        dir: &Path,
        timeout: Duration,
        configure: impl FnOnce(&mut Command),
    ) -> Result<ProcessOutcome, RunError> {
        Self::run_cancellable(argv, dir, timeout, configure, || false)
    }

    // A stopped turn must not wait for the run to finish on its own.
    pub fn run_cancellable(
        argv: &[&str],
        dir: &Path,
        timeout: Duration,
        configure: impl FnOnce(&mut Command),
        cancelled: impl Fn() -> bool,
    ) -> Result<ProcessOutcome, RunError> {
        Self::run_streaming(argv, dir, timeout, configure, cancelled, &|_| {})
    }

    pub(crate) fn run_streaming(
        argv: &[&str],
        dir: &Path,
        timeout: Duration,
        configure: impl FnOnce(&mut Command),
        cancelled: impl Fn() -> bool,
        output: &dyn Fn(&str),
    ) -> Result<ProcessOutcome, RunError> {
        let started_at = Instant::now();
        let program = argv.first().copied().unwrap_or_default();
        let mut command = Command::new(program);
        command.args(&argv[1..]).current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        restrict_environment(&mut command);
        configure(&mut command);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command.spawn().map_err(|source| RunError::Start { program: program.to_owned(), source })?;

        let (sender, receiver) = mpsc::channel();
        let out_thread = drain_stream(child.stdout.take(), sender.clone());
        let err_thread = drain_stream(child.stderr.take(), sender);
        let poll_output = || {
            for chunk in receiver.try_iter() {
                output(&chunk);
            }
        };

        let (exit_code, ended) = wait_for_process(&mut child, timeout, || {
            poll_output();
            cancelled()
        })
        .map_err(|source| RunError::Wait { program: program.to_owned(), source })?;

        let stdout = collect_drain(out_thread);
        let stderr = collect_drain(err_thread);

        poll_output();
        Ok(ProcessOutcome {
            exit_code,
            timed_out: ended.timed_out(),
            interrupted: ended.interrupted(),
            stdout,
            stderr,
            duration_ms: started_at.elapsed().as_millis() as u64,
        })
    }
}

/// Why the waiter stopped watching the run: it finished, timed out, or the user stopped it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    Finished,
    TimedOut,
    Interrupted,
}

impl Ended {
    fn timed_out(self) -> bool {
        self == Ended::TimedOut
    }

    fn interrupted(self) -> bool {
        self == Ended::Interrupted
    }
}

#[cfg(unix)]
fn wait_for_process(
    child: &mut std::process::Child,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
) -> std::io::Result<(Option<i32>, Ended)> {
    let pid = i32::try_from(child.id()).map_err(std::io::Error::other)?;
    let started = Instant::now();
    let ended = loop {
        // Observe termination without reaping the leader. Its PID must remain
        // reserved until we have signalled the process group.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let observed = unsafe {
            libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT)
        };
        if observed == 0 {
            if info.si_signo != 0 {
                break Ended::Finished;
            }
        } else {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        // Cancellation cuts the run short like a timeout does: the group is killed,
        // so the pipes close and the drains below finish instead of being abandoned.
        if cancelled() {
            break Ended::Interrupted;
        }
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break Ended::TimedOut;
        }
        thread::sleep(remaining.min(Duration::from_millis(5)));
    };
    let timed_out = ended != Ended::Finished;
    let stopped = if unsafe { libc::kill(-pid, libc::SIGKILL) } == 0 {
        Ok(())
    } else {
        let error = std::io::Error::last_os_error();
        let no_group = error.raw_os_error() == Some(libc::ESRCH);
        // Darwin returns EPERM for a group containing only its exited,
        // unreaped leader. Accept that result only after observing exit.
        let exited_group =
            !timed_out && (no_group || cfg!(target_os = "macos") && error.raw_os_error() == Some(libc::EPERM));
        if exited_group {
            Ok(())
        } else if no_group {
            child.kill()
        } else {
            Err(error)
        }
    };
    if stopped.is_err() && timed_out {
        child.kill()?;
    }
    let status = child.wait()?;
    stopped?;
    Ok((if timed_out { None } else { status.code() }, ended))
}

#[cfg(not(unix))]
fn wait_for_process(
    child: &mut std::process::Child,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
) -> std::io::Result<(Option<i32>, Ended)> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok((status.code(), Ended::Finished));
        }
        let stopped = cancelled();
        let remaining = timeout.saturating_sub(started.elapsed());
        if stopped || remaining.is_zero() {
            child.kill()?;
            child.wait()?;
            return Ok((None, if stopped { Ended::Interrupted } else { Ended::TimedOut }));
        }
        thread::sleep(remaining.min(Duration::from_millis(5)));
    }
}

pub(crate) fn drain_stream<R: Read + Send + 'static>(
    reader: Option<R>,
    output: mpsc::Sender<String>,
) -> thread::JoinHandle<Captured> {
    thread::spawn(move || match reader {
        Some(reader) => read_capped(Box::new(reader), output),
        None => Captured::default(),
    })
}

pub(crate) fn collect_drain(handle: thread::JoinHandle<Captured>) -> Captured {
    // A descendant may still hold the pipe after the direct child exits.
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let captured = handle.join().unwrap_or_default();
        let _ = sender.send(captured);
    });
    receiver.recv_timeout(Duration::from_millis(JOIN_MILLIS)).unwrap_or_default()
}

fn read_capped(input: Box<dyn Read>, output: mpsc::Sender<String>) -> Captured {
    // Continue draining after the capture limit to avoid blocking the child.
    let mut buffer = vec![0u8; 8192];
    let mut front: Vec<u8> = Vec::new();
    let mut tail: VecDeque<Vec<u8>> = VecDeque::new();
    let mut tail_size = 0usize;
    let mut total = 0usize;

    let mut reader = input;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let preview = n.min(CAP_BYTES.saturating_sub(total));
                if preview > 0 {
                    let _ = output.send(String::from_utf8_lossy(&buffer[..preview]).into_owned());
                }
                total += n;
                if front.len() < CAP_BYTES {
                    let room = CAP_BYTES - front.len();
                    front.extend_from_slice(&buffer[..n.min(room)]);
                }
                tail_size += n;
                tail.push_back(buffer[..n].to_vec());
                while tail_size > TAIL_BYTES && tail.len() > 1 {
                    if let Some(dropped) = tail.pop_front() {
                        tail_size -= dropped.len();
                    }
                }
            }
        }
    }
    let truncated = total > CAP_BYTES;
    Captured { text: render(&front, &tail, total, truncated), truncated, length: total }
}

fn render(front: &[u8], tail: &VecDeque<Vec<u8>>, total: usize, truncated: bool) -> String {
    let all = String::from_utf8_lossy(front).into_owned();
    if !truncated {
        return all;
    }
    let tail_text: String = tail.iter().map(|chunk| String::from_utf8_lossy(chunk).into_owned()).collect();
    let head: String = all.chars().take(HEAD_BYTES).collect();
    let omitted = total.saturating_sub(head.len()).saturating_sub(tail_text.len());
    format!("{head}\n\n[... {omitted} bytes omitted ...]\n\n{tail_text}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[cfg(unix)]
    use std::sync::Arc;

    #[cfg(unix)]
    fn sh(script: &str, timeout: Duration) -> ProcessOutcome {
        let dir = std::env::temp_dir();
        ProcessRunner::run(&["/bin/sh", "-c", script], &dir, timeout).expect("sh must start here")
    }

    #[test]
    #[cfg(unix)]
    fn a_timeout_closes_pipes_held_by_a_background_child() {
        let result = sh("sleep 5 & echo stdout; echo stderr >&2; wait", Duration::from_millis(200));
        assert!(result.timed_out);
        assert_eq!(result.exit_code, None);
        assert_eq!(result.stdout.text, "stdout\n");
        assert_eq!(result.stderr.text, "stderr\n");
        assert!(result.duration_ms < JOIN_MILLIS, "timeout took {} ms", result.duration_ms);
    }

    #[test]
    #[cfg(unix)]
    fn it_keeps_the_exit_code_of_a_clean_run() {
        let result = sh("exit 3", Duration::from_secs(10));
        assert_eq!(result.exit_code, Some(3), "the exit code must survive, it is the feedback for the model");
        assert!(!result.timed_out);
    }

    #[test]
    #[cfg(unix)]
    fn it_captures_both_streams_without_mixing_them() {
        let result = sh("echo to-stdout; echo to-stderr >&2", Duration::from_secs(10));
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.stdout.text, "to-stdout\n");
        assert_eq!(result.stderr.text, "to-stderr\n");
        assert_eq!(result.stdout.length, 10);
        assert_eq!(result.stderr.length, 10);
    }

    #[test]
    #[cfg(unix)]
    fn a_timeout_kills_the_run_and_reports_no_exit_code() {
        let started = Instant::now();
        let result = sh("sleep 2", Duration::from_millis(200));
        assert!(result.timed_out);
        assert_eq!(result.exit_code, None, "a killed process has no exit code");
        assert!(started.elapsed() < Duration::from_secs(2), "the timeout must really kill, not wait");
    }

    #[test]
    #[cfg(unix)]
    fn given_a_command_with_a_background_child_when_the_leader_exits_then_the_child_stops() {
        let result = sh("(sleep 0.5; echo background-output) & exit 3", Duration::from_secs(10));

        assert_eq!(result.exit_code, Some(3));
        assert!(!result.timed_out);
        assert!(result.stdout.text.is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn a_chatty_run_neither_hangs_the_pipe_nor_floods_the_text() {
        let result =
            sh("for i in $(seq 1 8000); do echo 'a line of text to take up some width'; done", Duration::from_secs(30));
        assert!(result.stdout.length > CAP_BYTES * 4, "the stream must really exceed the cap");
        assert!(result.stdout.truncated);
        assert!(result.stdout.text.len() < result.stdout.length, "the kept text stays below what there was");
        assert!(result.stdout.text.contains("[... ") && result.stdout.text.contains("bytes omitted ...]"));
        assert_eq!(result.exit_code, Some(0), "the run finished normally, even when cut");
    }

    #[test]
    #[cfg(unix)]
    fn the_kept_tail_holds_the_last_lines_because_failures_report_there() {
        let result = sh("for i in $(seq 1 8000); do echo $i; done; echo LAST-LINE", Duration::from_secs(30));
        assert!(result.stdout.truncated);
        assert!(result.stdout.text.contains("LAST-LINE"), "without the tail the failing line would be missing");
    }

    #[test]
    #[cfg(unix)]
    fn a_small_output_is_kept_whole_without_any_marker() {
        let result = sh("echo small", Duration::from_secs(10));
        assert!(!result.stdout.truncated);
        assert!(!result.stdout.text.contains("omitted"));
        assert_eq!(result.stdout.text, "small\n");
    }

    #[test]
    #[cfg(unix)]
    fn the_body_labels_the_streams_and_says_so_when_there_is_nothing() {
        let quiet = sh("true", Duration::from_secs(10));
        assert_eq!(quiet.body(), "\n(no output)");

        let loud = sh("echo hello", Duration::from_secs(10));
        assert_eq!(loud.body(), "\n--- stdout ---\nhello\n");
    }

    #[test]
    fn a_truncated_stream_says_how_many_bytes_it_read() {
        let mut captured = Captured { text: "head".into(), truncated: true, length: 99_999 };
        assert_eq!(captured.section("stdout"), "\n--- stdout (truncated, 99999 bytes read) ---\nhead");
        captured.truncated = false;
        assert_eq!(captured.section("stdout"), "\n--- stdout ---\nhead");
        captured.length = 0;
        assert_eq!(captured.section("stdout"), "", "nothing captured is no section");
    }

    #[test]
    fn a_drain_that_outlives_the_run_does_not_outrun_the_join_cap() {
        let handle = thread::spawn(|| {
            thread::sleep(Duration::from_secs(2));
            Captured { text: "too late".into(), truncated: false, length: 8 }
        });
        let started = Instant::now();
        let captured = collect_drain(handle);
        let waited = started.elapsed();
        assert_eq!(captured, Captured::default(), "what arrives after the cap is no longer part of this run");
        assert!(waited >= Duration::from_millis(900), "the cap must not be slipped past: {waited:?}");
        assert!(waited < Duration::from_millis(1_600), "the caller must stop at the cap: {waited:?}");
    }

    #[test]
    #[cfg(unix)]
    fn given_a_run_that_outlives_the_stop_request_when_the_stop_flag_is_set_then_the_run_ends_at_once() {
        let dir = std::env::temp_dir();
        let stopped = Arc::new(AtomicBool::new(false));
        let watcher = Arc::clone(&stopped);
        let flipper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            watcher.store(true, Ordering::Relaxed);
        });

        let started = Instant::now();
        let outcome = ProcessRunner::run_cancellable(
            &["/bin/sh", "-c", "sleep 30"],
            &dir,
            Duration::from_secs(60),
            |_| {},
            || stopped.load(Ordering::Relaxed),
        )
        .expect("sh must start here");
        flipper.join().unwrap();

        assert!(outcome.interrupted, "the user stopped the run, and the run must say so");
        assert!(!outcome.timed_out, "a stop is not a timeout, that report would deceive the model");
        assert_eq!(outcome.exit_code, None, "a killed process has no exit code");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the stop had to take effect at once: {:?}",
            started.elapsed()
        );
    }

    #[test]
    #[cfg(unix)]
    fn given_a_running_shell_when_output_arrives_then_it_is_visible_before_stop_finishes_the_run() {
        let stopped = std::cell::Cell::new(false);
        let output = std::cell::RefCell::new(String::new());
        let outcome = ProcessRunner::run_streaming(
            &["/bin/sh", "-c", "printf ready; printf warning >&2; exec sleep 30"],
            &std::env::temp_dir(),
            Duration::from_secs(10),
            |_| {},
            || stopped.get(),
            &|chunk| {
                let mut output = output.borrow_mut();
                output.push_str(chunk);
                stopped.set(output.contains("ready") && output.contains("warning"));
            },
        )
        .unwrap();
        assert!(outcome.interrupted);
        assert_eq!(outcome.stdout.text, "ready");
        assert_eq!(outcome.stderr.text, "warning");
    }

    #[test]
    #[cfg(unix)]
    fn given_a_run_that_finishes_while_nobody_stops_it_when_the_run_ends_then_nothing_is_reported_as_stopped() {
        let dir = std::env::temp_dir();
        let outcome = ProcessRunner::run_cancellable(
            &["/bin/sh", "-c", "echo done"],
            &dir,
            Duration::from_secs(10),
            |_| {},
            || false,
        )
        .expect("sh must start here");
        assert_eq!(outcome.exit_code, Some(0));
        assert!(!outcome.interrupted);
        assert!(!outcome.timed_out);
        assert_eq!(outcome.stdout.text, "done\n");
    }

    #[test]
    fn given_a_wait_failure_when_reported_then_it_says_the_program_could_not_finish() {
        let error = RunError::Wait { program: "fixture".into(), source: std::io::Error::other("wait failed") };
        assert_eq!(error.to_string(), "could not finish fixture: wait failed");
    }

    #[test]
    fn a_program_that_cannot_start_is_an_error_and_not_a_panic() {
        let dir = std::env::temp_dir();
        let error =
            ProcessRunner::run(&["/no/such/program"], &dir, Duration::from_secs(5)).expect_err("this cannot start");
        assert!(error.to_string().contains("/no/such/program"), "{error}");
    }

    #[test]
    fn the_render_drops_only_the_middle_and_names_the_size_of_it() {
        assert!(!render(&[b'a'; HEAD_BYTES], &VecDeque::new(), CAP_BYTES, false).contains("omitted"));
        let front: Vec<u8> = vec![b'h'; CAP_BYTES];
        let mut tail = VecDeque::new();
        tail.push_back(vec![b't'; TAIL_BYTES]);
        let text = render(&front, &tail, CAP_BYTES * 3, true);
        assert!(text.starts_with(&"h".repeat(HEAD_BYTES)));
        assert!(text.ends_with(&"t".repeat(TAIL_BYTES)));
        assert!(text.contains(&format!("... {} bytes omitted ...", CAP_BYTES * 3 - HEAD_BYTES - TAIL_BYTES)));
    }
}
