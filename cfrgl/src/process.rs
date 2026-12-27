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
    /// End a command only when it stands still: for `limit` its process group moved no byte, used no processor and had no task
    /// waiting for one at two looks in a row. The total time limit is dropped, a busy command takes as long as it takes. Linux only (it reads
    /// `/proc`); elsewhere the total limit stays. A connection that sends keepalives is at work and is not ended by this.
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
    /// `/proc`; a test gives a made-up one.
    proc: PathBuf,
    group: u32,
    limit: Duration,
    looked: Instant,
    moved: Instant,
    seen: (u64, u64, u64),
    /// The tasks that were in state `R` at the last look.
    runnable: Vec<u32>,
}

#[cfg(target_os = "linux")]
impl Watch {
    fn new(group: u32, limit: Duration) -> Self {
        let now = Instant::now();
        Self {
            proc: PathBuf::from("/proc"),
            group,
            limit,
            looked: now,
            moved: now,
            seen: (0, 0, 0),
            runnable: Vec::new(),
        }
    }

    fn stands_still(&mut self) -> bool {
        if self.looked.elapsed() < (self.limit / 10).min(Duration::from_secs(5)) {
            return false;
        }
        self.looked = Instant::now();
        let (seen, runnable) = group_progress(&self.proc, self.group);
        // waiting for a processor is not standing still: on a full machine a busy process can gain no tick for the whole limit.
        // The same task has to wait at two looks in a row: a standing group with a small poller is caught in `R` by chance.
        let waits = runnable.iter().any(|task| self.runnable.contains(task));
        self.runnable = runnable;
        if waits || seen != self.seen {
            self.seen = seen;
            self.moved = self.looked;
        }
        self.looked - self.moved >= self.limit
    }
}

/// Processor ticks (with those of reaped children) and bytes read and written of every process of `group`. A process whose
/// `io` cannot be read (ssh forbids tracing) counts by its processor time and by how often its tasks gave up the processor:
/// waking for a keepalive takes less than a tick. The second value: the tasks of the group that are running or waiting for a
/// processor (state `R`; a task waiting for the disk, `D`, is not).
#[cfg(target_os = "linux")]
fn group_progress(proc: &std::path::Path, group: u32) -> ((u64, u64, u64), Vec<u32>) {
    let mut runnable = Vec::new();
    let (mut ticks, mut bytes, mut switches) = (0u64, 0u64, 0u64);
    for entry in std::fs::read_dir(proc).into_iter().flatten().flatten() {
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
        runnable.extend(runnable_tasks(&path));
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
    ((ticks, bytes, switches), runnable)
}

/// The tasks of the process at `path` that are in state `R`: the first field after the command name in their `stat`.
#[cfg(target_os = "linux")]
fn runnable_tasks(path: &std::path::Path) -> impl Iterator<Item = u32> {
    std::fs::read_dir(path.join("task"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|task| {
            let stat = std::fs::read_to_string(task.path().join("stat")).ok()?;
            let (_, rest) = stat.rsplit_once(')')?;
            (rest.split_whitespace().next() == Some("R"))
                .then(|| task.file_name().to_str()?.parse().ok())?
        })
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

    /// ssh forbids tracing, so its `io` is unreadable for an ordinary user, and waiting for keepalives costs no processor tick. A
    /// made-up `/proc`, so that the answer does not depend on who runs the test.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_with_unreadable_io_is_seen_at_work_by_its_context_switches() {
        let proc = std::env::temp_dir().join(format!("cfrgl-proc-{}", std::process::id()));
        let task = proc.join("8/task/8");
        std::fs::create_dir_all(&task).unwrap();
        std::fs::write(
            proc.join("8/stat"),
            "8 (a) b) S 1 7 7 0 -1 0 0 0 0 0 2 3 0 0 20",
        )
        .unwrap();
        let woke = |times: u64| {
            let status =
                format!("voluntary_ctxt_switches:\t{times}\nnonvoluntary_ctxt_switches:\t1\n");
            std::fs::write(task.join("status"), status).unwrap();
            group_progress(&proc, 7)
        };
        assert_eq!(woke(4), ((5, 0, 5), vec![]));
        assert_eq!(woke(6), ((5, 0, 7), vec![]));
        // where `io` can be read, the bytes count and waking up alone is not progress
        std::fs::write(proc.join("8/io"), "rchar: 10\nwchar: 20\nsyscr: 9\n").unwrap();
        assert_eq!(woke(8), ((5, 30, 0), vec![]));
        assert_eq!(woke(9), ((5, 30, 0), vec![]));
        // any task running or waiting for a processor counts, also one beside the main thread; waiting for the disk does not
        let thread = proc.join("8/task/9");
        std::fs::create_dir_all(&thread).unwrap();
        for (state, runnable) in [("D", vec![]), ("S", vec![]), ("R", vec![9])] {
            std::fs::write(thread.join("stat"), format!("9 (a) R) {state} 1 7 7")).unwrap();
            assert_eq!(woke(9).1, runnable, "{state}");
        }
        std::fs::remove_dir_all(&proc).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_watch_takes_a_group_as_moving_when_one_task_wants_a_processor_twice() {
        let proc = std::env::temp_dir().join(format!("cfrgl-watch-{}", std::process::id()));
        let task = proc.join("8/task/8");
        std::fs::create_dir_all(&task).unwrap();
        std::fs::write(
            proc.join("8/stat"),
            "8 (a) S 1 7 7 0 -1 0 0 0 0 0 2 3 0 0 20",
        )
        .unwrap();
        let mut watch = Watch::new(7, Duration::from_millis(1));
        watch.proc = proc.clone();
        // a look long after the last movement: only what this look finds can say that the group moves
        let second = proc.join("8/task/9");
        std::fs::create_dir_all(&second).unwrap();
        let mut still = |first: &str, other: &str| {
            std::fs::write(task.join("stat"), format!("8 (a) {first} 1 7 7")).unwrap();
            std::fs::write(second.join("stat"), format!("9 (a) {other} 1 7 7")).unwrap();
            let past = Instant::now() - Duration::from_secs(1);
            (watch.looked, watch.moved) = (past, past);
            watch.stands_still()
        };
        assert!(
            !still("S", "S"),
            "the first look finds the counters changed"
        );
        assert!(still("S", "S"));
        // once is chance, and so are two tasks taking turns
        assert!(still("R", "S"));
        assert!(still("S", "R"));
        // the same task twice
        assert!(!still("S", "R"));
        // waiting for the disk is not waiting for a processor
        assert!(still("D", "S"));
        assert!(still("D", "S"));
        std::fs::remove_dir_all(&proc).unwrap();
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
