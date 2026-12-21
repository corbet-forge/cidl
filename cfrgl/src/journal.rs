//! Append-only journals of lines: one record per line, written by several processes at once.
//!
//! Beside a journal (beside the file its path leads to, so that every name of one journal meets there) stand
//!
//! - `<journal>.lock`, an empty file writers and readers take turns through. It is never removed, and nobody may clean it
//!   up: a lock file removed while it is held lets a second writer in at once.
//! - `<journal>.torn`, the unfinished lines that were moved out of the journal, if there ever were any.
//! - `<journal>.seq`, the next number as decimal text, for a numbered journal only.
//!
//! ```
//! use cfrgl::journal::Journal;
//! # let dir = std::env::temp_dir().join(format!("cfrgl-journal-doc-{}", std::process::id()));
//! let journal = Journal::state(dir.join("jobs.jsonl"));
//! journal.append(br#"{"job":"a"}"#)?;
//! let jobs = journal.read(|line| String::from_utf8(line.to_vec()))?;
//! assert_eq!(jobs.records, [r#"{"job":"a"}"#]);
//! # std::fs::remove_dir_all(dir)?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! What holds when every writer of a journal goes through this module:
//!
//! - **Writers take turns**, processes and threads alike, and each appends to the file as it is at its turn.
//! - **`Ok` means the line is in the journal**, and for a [state](Journal::state) journal that it is on the disk. After an
//!   `Err` nothing of it stays: what arrived is cut off again (should that fail too, a warning says so).
//! - **An unfinished last line**, left by a writer that was killed, a full disk or a power cut, is never read as a record and
//!   never gets the next line glued to it. Readers leave it where it is and warn; the next writer moves it to
//!   `<journal>.torn` and warns. A last line that lacks only its newline and is a whole JSON object or array is a record
//!   (see [`Journal::whole_if`]), so a writer killed just before the newline leaves a line nobody was told about.
//! - **A damaged line**, a whole line the caller's parser refuses, is reported with its number; the other lines are still
//!   read, and appending goes on.
//! - **Rotation moves only the journal** ([`Locked::rotate_to`]). The file is opened anew for every append. Whatever else
//!   moves, cuts or removes a journal holds `<journal>.lock` while it does (`flock <journal>.lock mv <journal> <journal>.1`).
//!
//! What does not: writers that do not take the lock are not held off; two hard links to one journal have two locks; a lock
//! over a network file system is only as good as that file system makes it; and a [log](Journal::log) journal says `Ok`
//! before the line is on the disk, so a power cut can take it.
//!
//! The lock is not re-entrant: while holding [`Locked`], use its methods, not those of [`Journal`].

use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

/// How far the end of a journal is read before it is widened.
const WINDOW: u64 = 4096;
/// The longest pause between two tries for a lock that has a limit.
const PAUSE_MAX: Duration = Duration::from_millis(10);

type Result<T> = std::result::Result<T, Error>;

/// Why a journal could not be read or written.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The file system refused.
    Io {
        /// What was being done, as in "append to".
        doing: &'static str,
        /// The file it was done to.
        path: PathBuf,
        /// What happened.
        error: io::Error,
    },
    /// Another process held the lock for longer than the [limit](Journal::lock_limit).
    Busy {
        /// The journal.
        path: PathBuf,
        /// The limit.
        limit: Duration,
    },
    /// What was to be appended is not a line, or could not be made.
    Line(String),
    /// A numbered journal whose next number cannot be told: `<journal>.seq` holds none and no line does, or the numbers
    /// are used up.
    Number(PathBuf),
    /// A damaged line, from [`Contents::strict`].
    Damaged {
        /// The journal.
        path: PathBuf,
        /// The line.
        damaged: Damaged,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { doing, path, error } => write!(f, "{doing} {}: {error}", path.display()),
            Self::Busy { path, limit } => write!(
                f,
                "{}: still locked by another writer or reader after {limit:?}",
                path.display()
            ),
            Self::Line(reason) => write!(f, "not a journal line: {reason}"),
            Self::Number(path) => write!(f, "{}: no next number can be told", path.display()),
            Self::Damaged { path, damaged } => write!(
                f,
                "corrupt journal line {} in {}: {}",
                damaged.line,
                path.display(),
                damaged.reason
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { error, .. } => Some(error),
            _ => None,
        }
    }
}

fn io_error(doing: &'static str, path: &Path) -> impl FnOnce(io::Error) -> Error {
    let path = path.to_path_buf();
    move |error| Error::Io { doing, path, error }
}

/// A whole line the parser refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Damaged {
    /// Its number in the file, from 1, blank lines counted.
    pub line: usize,
    /// What the parser said.
    pub reason: String,
}

/// Something a journal did or found that nobody asked for. Printed on standard error unless the caller takes it
/// ([`Journal::on_warning`]).
#[derive(Debug)]
#[non_exhaustive]
pub enum Warning<'a> {
    /// A reader left out an unfinished last line.
    Unfinished {
        /// The journal.
        journal: &'a Path,
        /// The length of the line.
        bytes: usize,
    },
    /// A writer moved an unfinished last line out of the journal.
    SetAside {
        /// The journal.
        journal: &'a Path,
        /// The length of the line.
        bytes: usize,
        /// The file that has it now.
        aside: &'a Path,
    },
    /// A whole line the parser refused.
    Damaged {
        /// The journal.
        journal: &'a Path,
        /// The line.
        damaged: &'a Damaged,
    },
    /// A failed append whose bytes could not be cut off again.
    LeftBehind {
        /// The journal.
        journal: &'a Path,
        /// Why not.
        error: &'a io::Error,
    },
}

impl fmt::Display for Warning<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unfinished { journal, bytes } => write!(
                f,
                "{}: {bytes} bytes of an unfinished last line ignored",
                journal.display()
            ),
            Self::SetAside {
                journal,
                bytes,
                aside,
            } => write!(
                f,
                "{}: {bytes} bytes of an unfinished last line moved to {}",
                journal.display(),
                aside.display()
            ),
            Self::Damaged { journal, damaged } => write!(
                f,
                "{}: line {} is damaged: {}",
                journal.display(),
                damaged.line,
                damaged.reason
            ),
            Self::LeftBehind { journal, error } => write!(
                f,
                "{}: what a failed append wrote could not be cut off: {error}",
                journal.display()
            ),
        }
    }
}

fn print(warning: &Warning<'_>) {
    // A closed standard error is no reason to stop the writer.
    let _ = writeln!(io::stderr(), "warning: {warning}");
}

/// A journal as read.
#[derive(Debug)]
#[must_use]
pub struct Contents<T> {
    /// What the parser made of each whole line, in file order; blank lines are left out.
    pub records: Vec<T>,
    /// The line number of each record, so that records and damaged lines can be put back in order.
    pub lines: Vec<usize>,
    /// The whole lines the parser refused.
    pub damaged: Vec<Damaged>,
    /// The length of an unfinished last line that was left out, or 0.
    pub unfinished: usize,
    path: PathBuf,
}

impl<T> Contents<T> {
    /// The records, for a caller that cannot go on past a damaged line: the first one is the error.
    pub fn strict(self) -> Result<Vec<T>> {
        match self.damaged.into_iter().next() {
            Some(damaged) => Err(Error::Damaged {
                path: self.path,
                damaged,
            }),
            None => Ok(self.records),
        }
    }
}

/// One journal and how this caller treats it. Making the value touches nothing.
#[derive(Debug, Clone)]
pub struct Journal {
    path: PathBuf,
    synced: bool,
    limit: Option<Duration>,
    whole: fn(&[u8]) -> bool,
    warn: fn(&Warning<'_>),
}

impl Journal {
    /// A journal that holds state: every append is synced to the disk before it says `Ok`.
    pub fn state(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            synced: true,
            limit: None,
            whole: whole_json,
            warn: print,
        }
    }

    /// A journal of plain records: an append is handed to the system and not synced.
    pub fn log(path: impl Into<PathBuf>) -> Self {
        Self::state(path).synced(false)
    }

    /// Whether appends and rotations are synced. Moving an unfinished line aside always is.
    #[must_use]
    pub fn synced(mut self, synced: bool) -> Self {
        self.synced = synced;
        self
    }

    /// Wait no longer than this for the lock, then fail with [`Error::Busy`]. Without a limit a caller waits as long as
    /// another holds the lock. With one the lock is tried again and again, so writers that wait without a limit can get
    /// ahead.
    #[must_use]
    pub fn lock_limit(mut self, limit: Duration) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Which last lines without a newline are whole. By default those that are a JSON object or array: no unfinished part
    /// of one is. A format with a check of its own, or plain text, takes `|_| false`.
    #[must_use]
    pub fn whole_if(mut self, whole: fn(&[u8]) -> bool) -> Self {
        self.whole = whole;
        self
    }

    /// Take the warnings, which are otherwise printed on standard error. Those of a writer are given within its turn: a
    /// function that does not return, or a standard error nobody empties, holds up the other writers.
    #[must_use]
    pub fn on_warning(mut self, warn: fn(&Warning<'_>)) -> Self {
        self.warn = warn;
        self
    }

    /// The journal as it was named.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read every line. The bytes are read under the lock shared with other readers, which is let go before the first line
    /// is parsed: neither a slow parser nor a standard error nobody empties holds up a writer. A journal that does not
    /// exist is empty; reading makes and changes nothing.
    pub fn read<T, E: fmt::Display>(
        &self,
        parse: impl FnMut(&[u8]) -> std::result::Result<T, E>,
    ) -> Result<Contents<T>> {
        let path = resolve(&self.path);
        let bytes = {
            let lock_path = beside(&path, ".lock");
            // No lock file means that no writer of this module has been here.
            let _shared = match File::open(&lock_path) {
                Ok(file) => {
                    self.take(&file, true, &lock_path)?;
                    Some(Held(file))
                }
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(error) => return Err(io_error("open", &lock_path)(error)),
            };
            read_all(&path)?
        };
        let contents = self.contents(&bytes, parse);
        if contents.unfinished > 0 {
            (self.warn)(&Warning::Unfinished {
                journal: &self.path,
                bytes: contents.unfinished,
            });
        }
        Ok(contents)
    }

    /// Take the writers' turn, held until the value is dropped: to read, decide and append with nobody in between. Makes
    /// the missing directories and the lock file.
    pub fn lock(&self) -> Result<Locked<'_>> {
        make_parent(&self.path, self.synced)?;
        let mut path = resolve(&self.path);
        // A link can lead into a directory that does not exist yet.
        if path.parent().is_some_and(|dir| !dir.exists()) {
            make_parent(&path, self.synced)?;
            path = resolve(&self.path);
        }
        let lock_path = beside(&path, ".lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(io_error("open", &lock_path))?;
        self.take(&lock, false, &lock_path)?;
        Ok(Locked {
            journal: self,
            path,
            _lock: Held(lock),
        })
    }

    /// Append one line, given without its newline. A blank line and one that holds a newline are refused.
    pub fn append(&self, line: impl AsRef<[u8]>) -> Result<()> {
        self.lock()?.append(line)
    }

    fn take(&self, lock: &File, shared: bool, path: &Path) -> Result<()> {
        let Some(limit) = self.limit else {
            return uninterrupted(|| {
                if shared {
                    lock.lock_shared()
                } else {
                    lock.lock()
                }
            })
            .map_err(io_error("lock", path));
        };
        // A limit too far off to be a point in time is none.
        let deadline = Instant::now().checked_add(limit);
        let mut pause = Duration::from_millis(1);
        loop {
            let tried = if shared {
                lock.try_lock_shared()
            } else {
                lock.try_lock()
            };
            match tried {
                Ok(()) => return Ok(()),
                Err(TryLockError::Error(error)) => return Err(io_error("lock", path)(error)),
                Err(TryLockError::WouldBlock) => {}
            }
            let left = deadline.map_or(pause, |at| at.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return Err(Error::Busy {
                    path: self.path.clone(),
                    limit,
                });
            }
            thread::sleep(pause.min(left));
            pause = (pause * 2).min(PAUSE_MAX);
        }
    }

    /// The lines of a journal's bytes.
    fn contents<T, E: fmt::Display>(
        &self,
        bytes: &[u8],
        mut parse: impl FnMut(&[u8]) -> std::result::Result<T, E>,
    ) -> Contents<T> {
        let mut contents = Contents {
            records: Vec::new(),
            lines: Vec::new(),
            damaged: Vec::new(),
            unfinished: 0,
            path: self.path.clone(),
        };
        for (index, line) in bytes.split_inclusive(|&byte| byte == b'\n').enumerate() {
            let (text, ended) = match line.strip_suffix(b"\n") {
                Some(text) => (text, true),
                None => (line, false),
            };
            if text.trim_ascii().is_empty() {
                continue;
            }
            if !ended && !(self.whole)(text) {
                contents.unfinished = text.len();
                continue;
            }
            match parse(text) {
                Ok(record) => {
                    contents.records.push(record);
                    contents.lines.push(index + 1);
                }
                Err(error) => {
                    let damaged = Damaged {
                        line: index + 1,
                        reason: format!("{error:#}"),
                    };
                    (self.warn)(&Warning::Damaged {
                        journal: &self.path,
                        damaged: &damaged,
                    });
                    contents.damaged.push(damaged);
                }
            }
        }
        contents
    }
}

/// A lock that is let go when this is dropped. Closing the file is not enough: a child forked while the lock is held shares
/// it until it runs its program.
#[derive(Debug)]
struct Held(File);

impl Drop for Held {
    fn drop(&mut self) {
        // Nothing is left to do about a refusal; closing the file, which follows, lets go too.
        let _ = self.0.unlock();
    }
}

/// The writers' turn on a journal, from [`Journal::lock`].
#[derive(Debug)]
#[must_use]
pub struct Locked<'a> {
    journal: &'a Journal,
    path: PathBuf,
    _lock: Held,
}

/// The journal open for one append.
struct Ready {
    file: File,
    /// Its length once an unfinished line is out of the way.
    length: u64,
    /// The last line is whole and has no newline.
    open: bool,
}

impl Locked<'_> {
    /// The file the lines go to: where the journal's path leads.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// As [`Journal::read`], within this turn: the lock stays, so the parser and the warnings run inside the turn and hold up
    /// the other writers for as long as they take. An unfinished last line is counted but not warned about here: the next
    /// append moves it aside and says so.
    pub fn read<T, E: fmt::Display>(
        &self,
        parse: impl FnMut(&[u8]) -> std::result::Result<T, E>,
    ) -> Result<Contents<T>> {
        Ok(self.journal.contents(&read_all(&self.path)?, parse))
    }

    /// As [`Journal::append`], within this turn.
    pub fn append(&mut self, line: impl AsRef<[u8]>) -> Result<()> {
        let line = line.as_ref();
        check_line(line)?;
        let ready = self.ready()?;
        self.write(ready, line)
    }

    /// Append a line that carries the journal's next number, and return the number. `number_of` reads the number out of a
    /// line; `line` makes the line for a number.
    ///
    /// The next number is what `<journal>.seq` says or one past the last numbered line, whichever is larger, and 1 when
    /// neither says anything, so it goes on after a rotation and after a lost `.seq`. It is noted in `.seq` before the line
    /// is written and never taken back: no number is given twice, and a failed or killed append leaves a gap, also when the
    /// whole line was written and only its sync failed (somebody may have seen it). That rests on `.seq`: without it, or with
    /// it damaged, numbering goes on from the last numbered line that is left, so the number of a failed append, and after a
    /// rotation any number, can come again. A log journal can lose line and number together in a power cut.
    pub fn append_numbered<L: AsRef<[u8]>, E: fmt::Display>(
        &mut self,
        number_of: impl Fn(&[u8]) -> Option<u64>,
        line: impl FnOnce(u64) -> std::result::Result<L, E>,
    ) -> Result<u64> {
        let mut ready = self.ready()?;
        let last = last_number(&mut ready.file, ready.length, number_of)
            .map_err(io_error("read", &self.path))?;
        let seed = beside(&self.path, ".seq");
        let used_up = || Error::Number(seed.clone());
        let after = match last {
            Some(last) => Some(last.checked_add(1).ok_or_else(used_up)?),
            None => None,
        };
        let number = match fs::read_to_string(&seed) {
            Ok(text) => match text.trim().parse::<u64>() {
                Ok(said) => said.max(after.unwrap_or(1)),
                Err(_) => after.ok_or_else(used_up)?,
            },
            Err(error) if error.kind() == ErrorKind::NotFound => after.unwrap_or(1),
            Err(error) => return Err(io_error("read", &seed)(error)),
        }
        .max(1);
        let next = number.checked_add(1).ok_or_else(used_up)?;
        let line = line(number).map_err(|error| Error::Line(format!("{error:#}")))?;
        let line = line.as_ref();
        check_line(line)?;
        self.write_number(&seed, next)?;
        self.write(ready, line)?;
        Ok(number)
    }

    /// Move the journal, as it is, to `to`, which must not exist and must be on the same file system; the next append
    /// starts a new one. `.lock`, `.seq` and `.torn` stay. `false` when there is no journal to move. (An error from the
    /// sync of a state journal's directory comes after the move.)
    pub fn rotate_to(&mut self, to: impl AsRef<Path>) -> Result<bool> {
        let to = to.as_ref();
        if fs::symlink_metadata(to).is_ok() {
            return Err(io_error("rotate to", to)(ErrorKind::AlreadyExists.into()));
        }
        match fs::rename(&self.path, to) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound && !self.path.exists() => {
                return Ok(false);
            }
            Err(error) => return Err(io_error("rotate to", to)(error)),
        }
        if self.journal.synced {
            sync_parent(to).map_err(io_error("sync the directory of", to))?;
            sync_parent(&self.path).map_err(io_error("sync the directory of", &self.path))?;
        }
        Ok(true)
    }

    /// Open the journal and see to its end: an unfinished last line goes to `<journal>.torn`.
    fn ready(&self) -> Result<Ready> {
        let mut file = open_to_append(&self.path).map_err(io_error("open", &self.path))?;
        let length = file.metadata().map_err(io_error("read", &self.path))?.len();
        let tail = open_tail(&mut file, length).map_err(io_error("read", &self.path))?;
        Ok(match tail {
            Some(tail) if !(self.journal.whole)(&tail) => {
                let length = length - tail.len() as u64;
                self.set_aside(&tail, length)?;
                Ready {
                    file,
                    length,
                    open: false,
                }
            }
            tail => Ready {
                file,
                length,
                open: tail.is_some(),
            },
        })
    }

    /// Move the unfinished line `tail`, which begins at `at`, to `<journal>.torn`. It is there and synced before the
    /// journal is cut.
    fn set_aside(&self, tail: &[u8], at: u64) -> Result<()> {
        let aside = beside(&self.path, ".torn");
        let failed = || io_error("move the unfinished line to", &aside);
        let mut file = open_to_append(&aside).map_err(failed())?;
        let length = file.metadata().map_err(failed())?.len();
        let open = open_tail(&mut file, length).map_err(failed())?.is_some();
        let written = file
            .write_all(&framed(open, tail))
            .and_then(|()| sync(&file, &aside))
            .and_then(|()| match length {
                0 => sync_parent(&aside),
                _ => Ok(()),
            });
        if let Err(error) = written {
            // The line is still in the journal; only take back what of the copy arrived.
            let _ = cut(&aside, length, false);
            return Err(failed()(error));
        }
        cut(&self.path, at, true).map_err(io_error("cut", &self.path))?;
        (self.journal.warn)(&Warning::SetAside {
            journal: &self.path,
            bytes: tail.len(),
            aside: &aside,
        });
        Ok(())
    }

    fn write(&self, mut ready: Ready, line: &[u8]) -> Result<()> {
        let synced = self.journal.synced;
        let written = ready
            .file
            .write_all(&framed(ready.open, line))
            .and_then(|()| match synced {
                true => sync(&ready.file, &self.path),
                false => Ok(()),
            })
            // The first line of a file: the name must be on the disk as well.
            .and_then(|()| match synced && ready.length == 0 {
                true => sync_parent(&self.path),
                false => Ok(()),
            });
        written.map_err(|error| {
            if let Err(left) = cut(&self.path, ready.length, synced) {
                (self.journal.warn)(&Warning::LeftBehind {
                    journal: &self.path,
                    error: &left,
                });
            }
            io_error("append to", &self.path)(error)
        })
    }

    /// Replace the number file in one step, so that it is never half written.
    fn write_number(&self, seed: &Path, next: u64) -> Result<()> {
        let part = beside(&self.path, ".seq.tmp");
        let synced = self.journal.synced;
        let write = || {
            let mut file = File::create(&part)?;
            file.write_all(format!("{next}\n").as_bytes())?;
            if synced {
                sync(&file, &part)?;
            }
            fs::rename(&part, seed)?;
            if synced {
                sync_parent(seed)?;
            }
            Ok(())
        };
        write().map_err(io_error("write", seed))
    }
}

fn check_line(line: &[u8]) -> Result<()> {
    if line.contains(&b'\n') {
        return Err(Error::Line("it holds a newline".into()));
    }
    if line.trim_ascii().is_empty() {
        return Err(Error::Line("it is blank".into()));
    }
    Ok(())
}

/// `line` with its newline, and one before it where the file ends in the middle of a line.
fn framed(open: bool, line: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(line.len() + 2);
    if open {
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(line);
    bytes.push(b'\n');
    bytes
}

/// A JSON object or array: no unfinished part of one reads as a whole one.
fn whole_json(line: &[u8]) -> bool {
    matches!(line.trim_ascii_start().first(), Some(b'{' | b'['))
        && serde_json::from_slice::<serde_json::Value>(line).is_ok()
}

fn open_to_append(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(path)
}

/// Put the bytes and the length of the file at `path`, open as `file`, on the disk.
fn sync(file: &File, path: &Path) -> io::Result<()> {
    #[cfg(test)]
    tests::syncing(path)?;
    #[cfg(not(test))]
    let _ = path;
    file.sync_data()
}

/// `lock` is not taken up again by the system after a signal whose handler does not ask for that.
fn uninterrupted(mut lock: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    loop {
        match lock() {
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            taken => return taken,
        }
    }
}

/// The bytes of a journal; a missing one is empty.
fn read_all(path: &Path) -> Result<Vec<u8>> {
    match fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(io_error("read", path)(error)),
    }
}

/// Cut a file to `length`, through a handle of its own: one opened to append may not shorten on every system.
fn cut(path: &Path, length: u64, synced: bool) -> io::Result<()> {
    let file = OpenOptions::new().write(true).open(path)?;
    file.set_len(length)?;
    if synced {
        sync(&file, path)?;
    }
    Ok(())
}

/// The bytes of `file` from `start` to `end`.
fn range(file: &mut File, start: u64, end: u64) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(end - start).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The last line when it has no newline.
fn open_tail(file: &mut File, length: u64) -> io::Result<Option<Vec<u8>>> {
    let mut window = WINDOW;
    loop {
        let start = length.saturating_sub(window);
        let bytes = range(file, start, length)?;
        if bytes.last().is_none_or(|&byte| byte == b'\n') {
            return Ok(None);
        }
        match bytes.iter().rposition(|&byte| byte == b'\n') {
            Some(end) => return Ok(Some(bytes[end + 1..].to_vec())),
            None if start == 0 => return Ok(Some(bytes)),
            None => window = window.saturating_mul(16),
        }
    }
}

/// The number of the last line that has one.
fn last_number(
    file: &mut File,
    length: u64,
    number_of: impl Fn(&[u8]) -> Option<u64>,
) -> io::Result<Option<u64>> {
    let mut window = WINDOW;
    loop {
        let start = length.saturating_sub(window);
        let bytes = range(file, start, length)?;
        // A window that starts inside the file starts inside a line.
        let whole = match bytes.iter().position(|&byte| byte == b'\n') {
            _ if start == 0 => &bytes[..],
            Some(end) => &bytes[end + 1..],
            None => &[],
        };
        let found = whole
            .rsplit(|&byte| byte == b'\n')
            .filter(|line| !line.trim_ascii().is_empty())
            .find_map(&number_of);
        if found.is_some() || start == 0 {
            return Ok(found);
        }
        window = window.saturating_mul(16);
    }
}

/// The file the path leads to, so that every name of one journal meets on one lock. A journal that does not exist yet is
/// followed through a link that leads nowhere and placed in its resolved directory.
fn resolve(path: &Path) -> PathBuf {
    if let Ok(real) = fs::canonicalize(path) {
        return real;
    }
    let mut path = path.to_path_buf();
    // As many links as Linux follows; a loop fails at open.
    for _ in 0..40 {
        let Ok(target) = fs::read_link(&path) else {
            break;
        };
        // An absolute target replaces the whole path.
        path = path.parent().unwrap_or(Path::new("")).join(target);
    }
    let Some(name) = path.file_name() else {
        return path;
    };
    match fs::canonicalize(parent(&path)) {
        Ok(dir) => dir.join(name),
        Err(_) => path,
    }
}

/// `<path><suffix>`.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// The directory a file stands in.
fn parent(path: &Path) -> &Path {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    }
}

/// Make the missing directories of a journal; for a state journal their names are put on the disk as well.
fn make_parent(path: &Path, synced: bool) -> Result<()> {
    let dir = parent(path);
    // What is missing, deepest first.
    let missing: Vec<&Path> = dir
        .ancestors()
        .take_while(|dir| !dir.as_os_str().is_empty() && !dir.exists())
        .collect();
    fs::create_dir_all(dir).map_err(io_error("create", dir))?;
    if synced {
        for made in missing.into_iter().rev() {
            sync_parent(made).map_err(io_error("sync the directory of", made))?;
        }
    }
    Ok(())
}

/// Put the name of a new or moved file on the disk. A file system that cannot sync a directory at all says so; there is
/// nothing to wait for there.
#[cfg(unix)]
fn sync_parent(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    tests::syncing(parent(path))?;
    match File::open(parent(path))?.sync_all() {
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::InvalidInput | ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        synced => synced,
    }
}

/// A directory cannot be opened as a file here, so its entries are left to the file system.
#[cfg(not(unix))]
fn sync_parent(_: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    thread_local! {
        /// What was synced on this thread, in order.
        static SYNCED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
        /// Makes the next sync of this file fail, on this thread.
        static REFUSE: Cell<Option<&'static str>> = const { Cell::new(None) };
    }

    /// Called in front of every sync.
    pub(super) fn syncing(path: &Path) -> io::Result<()> {
        SYNCED.with_borrow_mut(|synced| synced.push(path.to_path_buf()));
        match REFUSE.get() {
            Some(name) if path.file_name().is_some_and(|file| file == name) => {
                REFUSE.set(None);
                Err(io::Error::other("sync refused by the test"))
            }
            _ => Ok(()),
        }
    }

    /// An empty directory of the test's own, resolved, as journal paths are.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cfrgl-journal-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        fs::canonicalize(dir).unwrap()
    }

    fn number_of(line: &[u8]) -> Option<u64> {
        serde_json::from_slice::<serde_json::Value>(line).ok()?["seq"].as_u64()
    }

    fn append_numbered(journal: &Journal) -> Result<u64> {
        journal.lock()?.append_numbered(number_of, |seq| {
            Ok::<_, Error>(format!(r#"{{"seq":{seq}}}"#))
        })
    }

    #[test]
    fn a_line_whose_sync_fails_is_cut_off_and_its_number_stays_used() {
        let dir = scratch("refused");
        let journal = Journal::state(dir.join("journal.jsonl"));
        assert_eq!(append_numbered(&journal).unwrap(), 1);

        REFUSE.set(Some("journal.jsonl"));
        let refused = append_numbered(&journal).unwrap_err().to_string();
        assert!(refused.starts_with("append to "), "{refused}");
        assert!(REFUSE.get().is_none(), "the sync was not reached");
        assert_eq!(fs::read(journal.path()).unwrap(), b"{\"seq\":1}\n");

        assert_eq!(
            append_numbered(&journal).unwrap(),
            3,
            "2 was on the file for a moment"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_state_journal_syncs_what_it_writes_and_a_log_journal_only_what_it_moves_aside() {
        let dir = scratch("synced");
        let path = dir.join("new/journal.jsonl");
        // What was synced since the last call, below the test's directory, which is "" itself.
        let synced = || -> Vec<String> {
            SYNCED
                .take()
                .iter()
                .map(|path| path.strip_prefix(&dir).unwrap().display().to_string())
                .collect()
        };
        let cut_short = |path: &Path| {
            let mut file = open_to_append(path).unwrap();
            file.write_all(br#"{"seq""#).unwrap();
        };
        let state = Journal::state(&path).on_warning(|_| {});
        let log = Journal::log(&path).on_warning(|_| {});
        let append = br#"{"n":0}"#;

        append_numbered(&state).unwrap();
        assert_eq!(
            synced(),
            [
                "",                          // the name of the new directory
                "new/journal.jsonl.seq.tmp", // the number
                "new",                       // its name, `.seq`
                "new/journal.jsonl",         // the line
                "new",                       // the name of the new journal
            ]
        );
        state.append(append).unwrap();
        assert_eq!(synced(), ["new/journal.jsonl"]);

        cut_short(&path);
        state.append(append).unwrap();
        assert_eq!(
            synced(),
            [
                "new/journal.jsonl.torn", // the copy
                "new",                    // the name of the new file
                "new/journal.jsonl",      // the cut
                "new/journal.jsonl",      // the line
            ]
        );

        assert!(state.lock().unwrap().rotate_to(dir.join("old")).unwrap());
        assert_eq!(synced(), ["", "new"]);

        log.append(append).unwrap();
        append_numbered(&log).unwrap();
        assert!(log.lock().unwrap().rotate_to(dir.join("older")).unwrap());
        assert_eq!(synced(), [""; 0]);
        log.append(append).unwrap();
        cut_short(&path);
        log.append(append).unwrap();
        assert_eq!(synced(), ["new/journal.jsonl.torn", "new/journal.jsonl"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_turn_is_over_when_it_is_dropped_though_its_lock_file_is_open_elsewhere() {
        let dir = scratch("forked");
        let journal = Journal::state(dir.join("journal.jsonl")).lock_limit(Duration::ZERO);
        let turn = journal.lock().unwrap();
        // As in a child forked during the turn that has not run its program yet.
        let elsewhere = turn._lock.0.try_clone().unwrap();
        assert!(matches!(journal.lock(), Err(Error::Busy { .. })));
        drop(turn);
        drop(journal.lock().expect("the turn is over"));
        drop(elsewhere);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_wait_that_a_signal_cut_short_is_taken_up_again() {
        let mut tries = 0;
        uninterrupted(|| {
            tries += 1;
            match tries {
                1 | 2 => Err(ErrorKind::Interrupted.into()),
                _ => Ok(()),
            }
        })
        .unwrap();
        assert_eq!(tries, 3);
        let other = uninterrupted(|| Err(ErrorKind::Unsupported.into())).unwrap_err();
        assert_eq!(other.kind(), ErrorKind::Unsupported);
    }
}
