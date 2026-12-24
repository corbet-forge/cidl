# cfrgl

Small shared parts of the cfrg tools, usable on their own:

- `journal`: append-only journals of lines (JSON lines, or any other record that fits on one line), written by several
  processes at once.
- `leaf` (unix): read a credential from a unit's credentials directory, in a named trimming and mode-checking rule; the
  value is a `Secret` that is never printed.
- `process` (a feature, on by default): run a command with an explicit environment and a deadline, owning its whole
  process group.
- `hmac` (a feature, on by default): HMAC-SHA256, constant-time comparison, webhook signature checks.
- At the root of the crate: the error and result types, the environment type, the interruption flag and a few helpers.

```toml
[dependencies]
cfrgl = "0.5"
```

For the journal alone, which needs `serde_json` and nothing else:

```toml
[dependencies]
cfrgl = { version = "0.5", default-features = false }
```

## Journals

```rust
use cfrgl::journal::Journal;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("cfrgl-example-{}", std::process::id()));
    let journal = Journal::state(dir.join("jobs.jsonl"));
    journal.append(br#"{"job":"a"}"#)?;
    let jobs = journal.read(|line| String::from_utf8(line.to_vec()))?;
    assert_eq!(jobs.records, [r#"{"job":"a"}"#]);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
```

`Journal::state` syncs every line to disk before it says `Ok`; `Journal::log` does not. A turn (`Journal::lock`) reads and
appends without anybody in between, can number its lines and can rotate the file.

What holds when every writer of a journal goes through this module:

- Writers take turns through `<journal>.lock`, an empty file that stays beside the journal. Nobody may clean it up:
  removing it while it is held lets a second writer in.
- `Ok` means the line is in the journal. After an `Err` nothing of it stays: what arrived is cut off again, and should
  that fail too, a warning says so.
- A last line that was never finished is not read as a record. Readers leave it and warn; the next writer moves it to
  `<journal>.torn`. A last line that lacks only its newline and is a whole JSON object or array is a record
  (`Journal::whole_if` changes that rule).
- A damaged line is reported with its number, and the other lines are still read.
- Rotation moves only the journal.
- Numbering keeps the next number in `<journal>.seq`; while that file stays, no number is given twice. A failed append
  leaves a gap. A `Journal::log` journal can lose a line and its number together in a power cut.

What does not: a writer that does not take the lock is not held off; two hard links to one journal have two locks; a lock
over a network file system is only as good as that file system makes it. The tests run on Linux. The module compiles for
macOS and Windows and has not been run there.

## Commands

```rust
use cfrgl::{process::Runner, Environment};
use std::time::Duration;

fn main() -> cfrgl::Result<()> {
    let environment = Environment::from([("LANG".into(), "C".into())]);
    let runner = Runner::new(std::env::temp_dir(), environment, Duration::from_secs(10))?;
    let said = runner.run(&["/bin/sh".into(), "-c".into(), "echo $LANG".into()], true)?;
    assert_eq!(said, "C");
    Ok(())
}
```

The child gets exactly the environment given and no input, and its whole process group is ended at the deadline or when
`cfrgl::INTERRUPTED` is set. Whatever a command leaves running in that group is killed when the command ends. A command that does not exit with 0 is an error, and so is more than 16 MiB of captured
output. For a command that runs to its end the runner writes one line of JSON about it to standard output
(`with_stderr_events` moves it to standard error; with `CFRG_COMMAND_EVENTS=failed` only failed commands are written). On
Windows commands are refused unless the `windows-experimental` feature is on.

## Source revision

`cfrgl::SOURCE_REVISION` is the commit the build was made from, taken at build time from `CFRG_SOURCE_REVISION`, or else
from `CI_COMMIT_SHA`, and `unversioned` when neither is set. A value that is not 40 lowercase hexadecimal digits stops the
build.

## License

`LGPL-3.0-only WITH LGPL-3.0-linking-exception`. The texts are in `LICENSES/`.
