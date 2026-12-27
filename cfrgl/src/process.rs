//! Bounded command execution and owned process-tree cancellation.
//!
//! Every child the CLI starts runs under an explicit deadline inside its own
//! process group; expiry or interruption terminates the whole group. The
//! environment is always explicit, stdin is always null or a caller-owned
//! file, and captured output is capped at 16 MiB.
use crate::{event, failure, validate_command, Environment, Result, INTERRUPTED};
#[cfg(unix)]
use process_wrap::std::{ChildWrapper, CommandWrap};
use serde_json::json;
#[cfg(unix)]
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
};
use std::{
    path::PathBuf,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

/// A command that moves no byte and uses no processor for this long stands still ([`Runner::with_stall_limit`]).
pub const STALL: Duration = Duration::from_secs(15 * 60);

pub struct Runner {
    pub root: PathBuf,
    pub environment: Environment,
    pub(crate) deadline: Instant,
    #[cfg(target_os = "linux")]
    stall: Option<Duration>,
    events_to_stderr: bool,
    suppress_stderr: bool,
    output_in_errors: bool,
    failed_command_events_only: bool,
}
#[cfg(unix)]
struct OwnedChild(Box<dyn ChildWrapper>);
#[cfg(unix)]
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.start_kill();
    }
}
/// Which subprocess events a runner writes, from `CFRG_COMMAND_EVENTS`: `failed` writes only the events of commands that did
/// not exit 0 (a nonzero exit code, or no exit code because a signal ended the command); unset or any other value writes
/// one event per command (the default). Read once per runner.
fn failed_command_events_only(setting: Option<&str>) -> bool {
    setting == Some("failed")
}

/// Whether a command event is written: always, unless only failures are asked for and the command exited 0.
fn command_event_written(failed_only: bool, value: &serde_json::Value) -> bool {
    !failed_only || value.get("exit_code").and_then(serde_json::Value::as_i64) != Some(0)
}

impl Runner {
    pub fn new(root: PathBuf, environment: Environment, timeout: Duration) -> Result<Self> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| failure("Deadline is out of range"))?;
        Self::until(root, environment, deadline)
    }

    pub fn until(root: PathBuf, environment: Environment, deadline: Instant) -> Result<Self> {
        Ok(Self {
            root,
            environment,
            deadline,
            #[cfg(target_os = "linux")]
            stall: None,
            events_to_stderr: false,
            suppress_stderr: false,
            output_in_errors: false,
            failed_command_events_only: failed_command_events_only(
                std::env::var("CFRG_COMMAND_EVENTS").ok().as_deref(),
            ),
        })
    }
    /// End a command only when it stands still: for `limit` its process group moved no byte and used no processor. The
    /// total time limit is dropped, a busy command takes as long as it takes. Linux only (it reads `/proc`); elsewhere the
    /// total limit stays. A connection that sends keepalives is at work and is not ended by this.
    pub fn with_stall_limit(self, limit: Duration) -> Self {
        #[cfg(target_os = "linux")]
        {
            let mut runner = self;
            runner.stall = Some(limit);
            runner.deadline = Instant::now() + Duration::from_secs(u64::from(u32::MAX));
            runner
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = limit;
            self
        }
    }
    /// Keep machine-readable stdout separate from process timing diagnostics.
    pub fn with_stderr_events(mut self) -> Self {
        self.events_to_stderr = true;
        self
    }

    /// Remote diagnostics can contain credentials or attacker-controlled text.
    /// Retain exit status and timing, without forwarding the untrusted stream.
    pub fn without_child_stderr(mut self) -> Self {
        self.suppress_stderr = true;
        self
    }

    /// Keep what a failed command wrote to stdout: it follows the first line of the error (at most 64 KiB). For callers that must
    /// read what the command said before it failed, such as the per-ref status lines of `git push --porcelain`.
    pub fn with_output_in_errors(mut self) -> Self {
        self.output_in_errors = true;
        self
    }

    pub(crate) fn command_event(&self, value: serde_json::Value) {
        if !command_event_written(self.failed_command_events_only, &value) {
            return;
        }
        if self.events_to_stderr {
            eprintln!("{value}");
        } else {
            event(value);
        }
    }
    pub fn run(&self, argv: &[String], capture: bool) -> Result<String> {
        validate_command(argv)?;
        if INTERRUPTED.load(Ordering::SeqCst) || Instant::now() >= self.deadline {
            return Err(failure("Command interrupted or total deadline exceeded"));
        }
        #[cfg(all(windows, feature = "windows-experimental"))]
        {
            crate::windows::run(self, argv, capture)
        }
        #[cfg(all(windows, not(feature = "windows-experimental")))]
        {
            Err(failure("Windows command execution requires an experimental native build; process-tree cancellation remains unverified"))
        }
        #[cfg(unix)]
        {
            self.run_unix(argv, capture)
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(failure(
                "Owned process cancellation is unsupported on this platform",
            ))
        }
    }
    /// Capture bounded binary output with stdin read from a caller-owned file.
    /// The file is opened read-only; ownership, contents and lifetime remain the
    /// caller's responsibility. The ordinary `run` path keeps null stdin.
    pub fn run_bytes_with_input_file(
        &self,
        argv: &[String],
        input: &std::path::Path,
    ) -> Result<Vec<u8>> {
        validate_command(argv)?;
        if INTERRUPTED.load(Ordering::SeqCst) || Instant::now() >= self.deadline {
            return Err(failure("Command interrupted or total deadline exceeded"));
        }
        #[cfg(unix)]
        {
            self.run_unix_bytes(argv, true, Some(input), None)
        }
        #[cfg(not(unix))]
        {
            let _ = input;
            Err(failure(
                "Binary input execution requires the verified Unix backend",
            ))
        }
    }
    #[cfg(unix)]
    fn run_unix(&self, argv: &[String], capture: bool) -> Result<String> {
        Ok(
            String::from_utf8(self.run_unix_bytes(argv, capture, None, None)?)?
                .trim()
                .to_owned(),
        )
    }
    /// Read a bounded prefix and terminate the producer's owned group.
    /// Only for format sniffing after object integrity was independently checked.
    pub fn run_prefix(&self, argv: &[String], length: usize) -> Result<Vec<u8>> {
        validate_command(argv)?;
        if length == 0 || length > 16 * 1024 * 1024 || Instant::now() >= self.deadline {
            return Err(failure("Invalid prefix bound or expired deadline"));
        }
        #[cfg(unix)]
        {
            self.run_unix_bytes(argv, true, None, Some(length))
        }
        #[cfg(not(unix))]
        {
            Err(failure("Bounded prefix inspection requires Unix"))
        }
    }
    #[cfg(unix)]
    fn run_unix_bytes(
        &self,
        argv: &[String],
        capture: bool,
        input: Option<&Path>,
        prefix: Option<usize>,
    ) -> Result<Vec<u8>> {
        let started = Instant::now();
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .current_dir(&self.root)
            .env_clear()
            .envs(&self.environment);
        command
            .stdin(match input {
                Some(path) => Stdio::from(std::fs::File::open(path)?),
                None => Stdio::null(),
            })
            .stderr(if self.suppress_stderr {
                Stdio::null()
            } else {
                Stdio::inherit()
            });
        command.stdout(if capture {
            Stdio::piped()
        } else {
            Stdio::inherit()
        });
        let mut command = CommandWrap::from(command);
        #[cfg(unix)]
        command.wrap(process_wrap::std::ProcessGroup::leader());
        let mut child = OwnedChild(command.spawn()?);
        let reader = if capture {
            let stdout = child
                .0
                .stdout()
                .take()
                .ok_or_else(|| failure("Missing captured stdout"))?;
            let (send, receive) = mpsc::channel();
            thread::spawn(move || {
                let mut bytes = Vec::new();
                let result = stdout
                    .take(prefix.unwrap_or(16 * 1024 * 1024 + 1) as u64)
                    .read_to_end(&mut bytes)
                    .map(|_| bytes);
                let _ = send.send(result);
            });
            Some(receive)
        } else {
            None
        };
        #[cfg(target_os = "linux")]
        let mut watch = self.stall.map(|limit| Watch::new(child.0.id(), limit));
        let status = loop {
            #[cfg(target_os = "linux")]
            let still = watch.as_mut().is_some_and(Watch::stands_still);
            #[cfg(not(target_os = "linux"))]
            let still = false;
            if INTERRUPTED.load(Ordering::SeqCst) || Instant::now() >= self.deadline || still {
                #[cfg(unix)]
                {
                    let _ = child.0.signal(15);
                    let grace = Instant::now() + Duration::from_secs(10);
                    while Instant::now() < grace {
                        if child.0.try_wait()?.is_some() {
                            break;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                }
                let _ = child.0.start_kill();
                let _ = child.0.wait();
                if still {
                    return Err(failure(
                        "Command stood still (no byte moved, no processor used); its owned process group was terminated",
                    ));
                }
                return Err(failure(
                    "Command interrupted or timed out; its owned process group/job was terminated",
                ));
            }
            if prefix.is_some() {
                if let Some(Ok(output)) = reader.as_ref().map(|reader| reader.try_recv()) {
                    let bytes = output?;
                    let _ = child.0.start_kill();
                    let _ = child.0.wait();
                    if Some(bytes.len()) != prefix {
                        return Err(failure("Truncated object prefix"));
                    }
                    return Ok(bytes);
                }
            }
            if let Some(status) = child.0.try_wait()? {
                break status;
            }
            thread::sleep(Duration::from_millis(20));
        };
        // Do not let detached descendants retain the shared project cache or pipes.
        let _ = child.0.start_kill();
        self.command_event(
            json!({"event":"command", "executable":Path::new(&argv[0]).file_name().map(|s|s.to_string_lossy()), "seconds":started.elapsed().as_secs_f64(), "exit_code":status.code()}),
        );
        if !status.success() && prefix.is_none() {
            let mut text = format!(
                "{} failed: {status}",
                Path::new(&argv[0])
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            );
            if self.output_in_errors {
                if let Some(Ok(Ok(bytes))) = reader
                    .as_ref()
                    .map(|reader| reader.recv_timeout(Duration::from_secs(10)))
                {
                    text.push('\n');
                    text.push_str(&String::from_utf8_lossy(
                        &bytes[..bytes.len().min(64 * 1024)],
                    ));
                }
            }
            return Err(failure(text));
        }
        if let Some(reader) = reader {
            let bytes = reader.recv_timeout(Duration::from_secs(10)).map_err(|_| {
                failure("Captured output did not close after command termination")
            })??;
            if let Some(expected) = prefix {
                if bytes.len() != expected {
                    return Err(failure("Truncated object prefix"));
                }
            }
            if bytes.len() > 16 * 1024 * 1024 {
                return Err(failure("Captured command output exceeded 16 MiB"));
            }
            return Ok(bytes);
        }
        Ok(Vec::new())
    }
}

/// Watches one process group for progress.
#[cfg(target_os = "linux")]
struct Watch {
    group: u32,
    limit: Duration,
    looked: Instant,
    moved: Instant,
    seen: (u64, u64, u64),
}

#[cfg(target_os = "linux")]
impl Watch {
    fn new(group: u32, limit: Duration) -> Self {
        let now = Instant::now();
        Self {
            group,
            limit,
            looked: now,
            moved: now,
            seen: (0, 0, 0),
        }
    }

    fn stands_still(&mut self) -> bool {
        if self.looked.elapsed() < (self.limit / 10).min(Duration::from_secs(5)) {
            return false;
        }
        self.looked = Instant::now();
        let seen = group_progress(self.group);
        if seen != self.seen {
            self.seen = seen;
            self.moved = self.looked;
        }
        self.looked - self.moved >= self.limit
    }
}

/// Processor ticks (with those of reaped children) and bytes read and written of every process of `group`. A process whose
/// `io` cannot be read (ssh forbids tracing) counts by its processor time and by how often its tasks gave up the processor:
/// waking for a keepalive takes less than a tick.
#[cfg(target_os = "linux")]
fn group_progress(group: u32) -> (u64, u64, u64) {
    let (mut ticks, mut bytes, mut switches) = (0u64, 0u64, 0u64);
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let path = entry.path();
        let Ok(stat) = std::fs::read_to_string(path.join("stat")) else {
            continue;
        };
        // after the command name in brackets: state ppid pgrp ... utime (12th) stime cutime cstime
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        if fields.len() < 15 || fields[2].parse() != Ok(group) {
            continue;
        }
        ticks += fields[11..15]
            .iter()
            .filter_map(|f| f.parse::<u64>().ok())
            .sum::<u64>();
        if let Ok(io) = std::fs::read_to_string(path.join("io")) {
            bytes += io
                .lines()
                .filter(|l| l.starts_with("rchar:") || l.starts_with("wchar:"))
                .filter_map(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
                .sum::<u64>();
        } else {
            switches += context_switches(&path);
        }
    }
    (ticks, bytes, switches)
}

/// Voluntary and involuntary context switches of every task of the process at `path` (`/proc/<pid>`).
#[cfg(target_os = "linux")]
fn context_switches(path: &std::path::Path) -> u64 {
    std::fs::read_dir(path.join("task"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|task| std::fs::read_to_string(task.path().join("status")).ok())
        .flat_map(|status| {
            status
                .lines()
                .filter(|l| l.contains("voluntary_ctxt_switches:"))
                .filter_map(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
                .collect::<Vec<_>>()
        })
        .sum()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn run(runner: Runner, script: &str) -> String {
        let argv = ["sh".to_string(), "-c".into(), script.into()];
        runner.run(&argv, true).unwrap_or_else(|e| e.to_string())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_that_stands_still_is_ended_and_a_busy_one_is_not() {
        let new = || {
            Runner::new(
                std::env::temp_dir(),
                std::env::vars_os().collect(),
                Duration::from_millis(1),
            )
            .unwrap()
            .with_stderr_events()
            .with_stall_limit(Duration::from_secs(2))
        };
        let still = run(new(), "sleep 60; echo late");
        assert!(still.starts_with("Command stood still"), "{still}");
        // longer than the limit, but at work: neither the total limit it was made with nor the stall ends it
        let busy = run(
            new(),
            "end=$(($(date +%s)+5)); while [ $(date +%s) -lt $end ]; do :; done; echo done",
        );
        assert_eq!(busy, "done");
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "the child of the next test"]
    fn waker_for_the_stall_test() {
        if std::env::var_os("CFRGL_WAKER").is_some() {
            for _ in 0..80 {
                std::thread::sleep(Duration::from_millis(100));
            }
            println!("woke to the end");
        }
    }

    /// As ssh does: it forbids tracing, so its `io` is unreadable, and waiting for keepalives costs no processor tick.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_child_that_forbids_tracing_and_only_wakes_up_is_not_standing_still() {
        let dir = std::env::temp_dir().join(format!("cfrgl-waker-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // an executable nobody may read makes its process untraceable (for root nothing is unreadable)
        // Copied before the watch starts: copying a freshly built file can wait seconds for the disk. A child copies, so
        // that no thread of this process holds the file open for writing when it is started.
        let waker = dir.join("w");
        let copied = std::process::Command::new("cp")
            .arg(std::env::current_exe().unwrap())
            .arg(&waker)
            .status()
            .unwrap();
        assert!(copied.success());
        std::fs::set_permissions(&waker, std::os::unix::fs::PermissionsExt::from_mode(0o111))
            .unwrap();
        let script = format!(
            "CFRGL_WAKER=1 exec '{}' --exact process::tests::waker_for_the_stall_test --ignored --nocapture",
            waker.display(),
        );
        let runner = Runner::new(
            std::env::temp_dir(),
            std::env::vars_os().collect(),
            Duration::from_secs(60),
        )
        .unwrap()
        .with_stderr_events()
        .with_stall_limit(Duration::from_secs(3));
        let out = run(runner, &script);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(out.contains("woke to the end"), "{out}");
    }

    #[test]
    fn a_failed_command_keeps_its_stdout_only_when_asked() {
        let new = || {
            Runner::new(
                std::env::temp_dir(),
                std::env::vars_os().collect(),
                Duration::from_secs(30),
            )
            .unwrap()
            .with_stderr_events()
        };
        let plain = run(new(), "echo said; exit 3");
        assert!(plain.starts_with("sh failed: exit status: 3"), "{plain}");
        assert!(!plain.contains("said"), "{plain}");
        let kept = run(new().with_output_in_errors(), "echo said; exit 3");
        assert_eq!(kept, "sh failed: exit status: 3\nsaid\n");
        assert_eq!(run(new().with_output_in_errors(), "echo fine"), "fine");
    }

    #[test]
    fn command_events_setting() {
        assert!(!failed_command_events_only(None));
        assert!(!failed_command_events_only(Some("all")));
        assert!(!failed_command_events_only(Some("")));
        assert!(failed_command_events_only(Some("failed")));
    }

    #[test]
    fn every_command_event_by_default_only_failures_when_asked() {
        let event = |exit: serde_json::Value| json!({"event":"command","executable":"git","seconds":0.5,"exit_code":exit});
        let ok = event(json!(0));
        let failed = event(json!(128));
        let signalled = event(serde_json::Value::Null);
        // default (all): every command, the successful ones included
        assert!(command_event_written(false, &ok));
        assert!(command_event_written(false, &failed));
        assert!(command_event_written(false, &signalled));
        // failed: a command that exited 0 is not written; a nonzero exit and a signal (no exit code) are
        assert!(!command_event_written(true, &ok));
        assert!(command_event_written(true, &failed));
        assert!(command_event_written(true, &signalled));
    }
}
