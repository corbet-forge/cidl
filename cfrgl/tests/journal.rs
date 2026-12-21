//! Journals under writers that are killed, refused and many. The writers are processes of their own: this test program
//! run again with the `child` test.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use cfrgl::journal::{Error, Journal, Warning};
use serde_json::Value;

/// The journal a child writes; without it `child` does nothing.
const CHILD: &str = "CFRGL_TEST_JOURNAL";

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("cfrgl-journal-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(fs::canonicalize(path).unwrap())
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

static WARNINGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn keep(warning: &Warning<'_>) {
    WARNINGS.lock().unwrap().push(warning.to_string());
}

/// The warnings about journals in `dir`, taken out.
fn warnings(dir: &Dir) -> Vec<String> {
    let mut all = WARNINGS.lock().unwrap();
    let (here, rest) = std::mem::take(&mut *all)
        .into_iter()
        .partition(|w| w.contains(dir.0.to_str().unwrap()));
    *all = rest;
    here
}

fn object(line: &[u8]) -> Result<Value, serde_json::Error> {
    serde_json::from_slice(line)
}

fn number_of(line: &[u8]) -> Option<u64> {
    object(line).ok()?.get("seq")?.as_u64()
}

fn line(writer: &str, i: u64) -> String {
    format!(r#"{{"writer":"{writer}","i":{i},"note":"über"}}"#)
}

/// `(writer, i)` of every record of `journal`, which must hold nothing damaged or unfinished.
fn records(journal: &Path) -> Vec<(String, u64)> {
    let contents = Journal::log(journal).on_warning(keep).read(object).unwrap();
    assert_eq!(contents.damaged, [], "{}", journal.display());
    assert_eq!(contents.unfinished, 0, "{}", journal.display());
    contents
        .records
        .iter()
        .map(|r| {
            (
                r["writer"].as_str().unwrap().to_owned(),
                r["i"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn names(records: &[(String, u64)]) -> Vec<&str> {
    records.iter().map(|(writer, _)| writer.as_str()).collect()
}

fn bytes(path: &Path) -> Vec<u8> {
    match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => panic!("{}: {e}", path.display()),
    }
}

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

#[derive(Default)]
struct Writer {
    name: &'static str,
    owned_name: String,
    count: u64,
    numbered: bool,
    state: bool,
    pause: Duration,
    /// The size no file of the child may grow past.
    #[cfg_attr(not(unix), allow(dead_code))]
    file_size: Option<u64>,
    /// Get an error at that size instead of being killed.
    #[cfg_attr(not(unix), allow(dead_code))]
    refused: bool,
}

impl Writer {
    #[cfg(unix)]
    fn one(name: &'static str) -> Self {
        Self {
            name,
            count: 1,
            ..Self::default()
        }
    }

    fn start(&self, journal: &Path) -> Child {
        let name = match self.owned_name.as_str() {
            "" => self.name,
            owned => owned,
        };
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["child", "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD, journal)
            .env("CFRGL_TEST_NAME", name)
            .env("CFRGL_TEST_COUNT", self.count.to_string())
            .env("CFRGL_TEST_PAUSE", self.pause.as_micros().to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (on, variable) in [
            (self.numbered, "CFRGL_TEST_NUMBERED"),
            (self.state, "CFRGL_TEST_STATE"),
            (self.refused, "CFRGL_TEST_REFUSED"),
        ] {
            if on {
                command.env(variable, "1");
            }
        }
        if let Some(size) = self.file_size {
            command.env("CFRGL_TEST_FILE_SIZE", size.to_string());
        }
        command.spawn().unwrap()
    }

    #[cfg(unix)]
    fn run(&self, journal: &Path) -> Output {
        self.start(journal).wait_with_output().unwrap()
    }
}

/// The `i` of every append the child was told had happened.
fn acknowledged(output: &Output) -> Vec<u64> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("@ok "))
        .map(|i| i.parse().unwrap())
        .collect()
}

#[cfg(unix)]
fn refusal(output: &Output) -> Option<String> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("@refused ").map(str::to_owned))
}

/// Not a test: the writer the tests start.
#[test]
fn child() {
    let Some(path) = env::var_os(CHILD) else {
        return;
    };
    #[cfg(unix)]
    if let Ok(size) = env::var("CFRGL_TEST_FILE_SIZE") {
        limit_file_size(
            size.parse().unwrap(),
            env::var_os("CFRGL_TEST_REFUSED").is_some(),
        );
    }
    let set = |variable: &str| env::var_os(variable).is_some();
    let number = |variable: &str| env::var(variable).unwrap().parse::<u64>().unwrap();
    let name = env::var("CFRGL_TEST_NAME").unwrap();
    let journal = Journal::log(path).synced(set("CFRGL_TEST_STATE"));
    for i in 0..number("CFRGL_TEST_COUNT") {
        let written = if set("CFRGL_TEST_NUMBERED") {
            journal.lock().and_then(|mut turn| {
                turn.append_numbered(number_of, |seq| {
                    Ok::<_, Error>(format!(r#"{{"seq":{seq},"writer":"{name}","i":{i}}}"#))
                })
                .map(drop)
            })
        } else {
            journal.append(line(&name, i))
        };
        // The test program has its own words on standard output, so each of ours starts a line.
        match written {
            Ok(()) => println!("\n@ok {i}"),
            Err(error) => println!("\n@refused {error}"),
        }
        thread::sleep(Duration::from_micros(number("CFRGL_TEST_PAUSE")));
    }
}

/// From here on no file of this process grows past `size`: a write stops there, and the next one kills the process or,
/// with the signal held back, fails.
#[cfg(unix)]
fn limit_file_size(size: u64, refused: bool) {
    use nix::sys::resource::{setrlimit, Resource};
    use nix::sys::signal::{SigSet, Signal};

    // No core dump of a writer that is meant to die. A limit of 0 is not enough where dumps are piped to a program.
    setrlimit(Resource::RLIMIT_CORE, 0, 0).unwrap();
    #[cfg(target_os = "linux")]
    nix::sys::prctl::set_dumpable(false).unwrap();
    if refused {
        let mut signals = SigSet::empty();
        signals.add(Signal::SIGXFSZ);
        signals.thread_block().unwrap();
    }
    setrlimit(Resource::RLIMIT_FSIZE, size, size).unwrap();
}

/// Killed at the size limit, and without a core dump.
#[cfg(unix)]
fn killed_for_size(output: &Output) -> bool {
    use std::os::unix::process::ExitStatusExt as _;
    output.status.signal() == Some(nix::sys::signal::Signal::SIGXFSZ as i32)
        && !output.status.core_dumped()
}

/// A journal with the line of `a`, and the line of `b` as an append would write it.
#[cfg(unix)]
fn one_line(dir: &Dir) -> (PathBuf, Vec<u8>, Vec<u8>) {
    let journal = dir.file("journal.jsonl");
    Journal::log(&journal).append(line("a", 0)).unwrap();
    let before = bytes(&journal);
    (journal, before, format!("{}\n", line("b", 0)).into_bytes())
}

#[cfg(unix)]
#[test]
fn a_writer_killed_at_any_byte_of_a_line_leaves_its_neighbours() {
    let dir = Dir::new("killed");
    let (journal, before, next) = one_line(&dir);
    let torn = beside(&journal, ".torn");
    let whole = next.len() - 1;
    for cut in 0..next.len() {
        fs::write(&journal, &before).unwrap();
        let _ = fs::remove_file(&torn);
        let output = Writer {
            file_size: Some((before.len() + cut) as u64),
            ..Writer::one("b")
        }
        .run(&journal);
        assert!(killed_for_size(&output), "byte {cut}: {output:?}");
        assert_eq!(acknowledged(&output), [] as [u64; 0], "byte {cut}");
        assert_eq!(
            bytes(&journal),
            [&before[..], &next[..cut]].concat(),
            "byte {cut}"
        );

        // A reader takes the whole records and changes nothing.
        let read = Journal::log(&journal)
            .on_warning(keep)
            .read(object)
            .unwrap();
        assert_eq!(read.damaged, [], "byte {cut}");
        assert_eq!(read.records.len(), 1 + usize::from(cut == whole));
        assert_eq!(read.unfinished, if cut == whole { 0 } else { cut });
        assert_eq!(bytes(&journal).len(), before.len() + cut, "byte {cut}");
        assert_eq!(warnings(&dir).len(), usize::from(read.unfinished > 0));

        Journal::log(&journal)
            .on_warning(keep)
            .append(line("c", 0))
            .unwrap();
        let after = records(&journal);
        if cut == whole {
            assert_eq!(names(&after), ["a", "b", "c"]);
        } else {
            assert_eq!(names(&after), ["a", "c"], "byte {cut}");
        }
        if cut == 0 || cut == whole {
            assert!(!torn.exists(), "byte {cut}");
            assert_eq!(warnings(&dir), [] as [String; 0]);
        } else {
            assert_eq!(bytes(&torn), [&next[..cut], b"\n"].concat(), "byte {cut}");
            let said = warnings(&dir);
            assert!(
                said.len() == 1 && said[0].contains("moved to"),
                "byte {cut}: {said:?}"
            );
        }
    }
    // With room for all of it the write is acknowledged.
    fs::write(&journal, &before).unwrap();
    let output = Writer {
        file_size: Some((before.len() + next.len()) as u64),
        ..Writer::one("b")
    }
    .run(&journal);
    assert_eq!(acknowledged(&output), [0], "{output:?}");
}

#[cfg(unix)]
#[test]
fn a_write_refused_at_any_byte_is_taken_back() {
    let dir = Dir::new("refused");
    let (journal, before, next) = one_line(&dir);
    for cut in 0..next.len() {
        for state in [false, true] {
            let output = Writer {
                file_size: Some((before.len() + cut) as u64),
                refused: true,
                state,
                ..Writer::one("b")
            }
            .run(&journal);
            assert!(output.status.success(), "byte {cut}: {output:?}");
            assert_eq!(acknowledged(&output), [] as [u64; 0], "byte {cut}");
            let said = refusal(&output).unwrap();
            assert!(said.starts_with("append to "), "byte {cut}: {said}");
            assert_eq!(bytes(&journal), before, "byte {cut}");
            assert!(!beside(&journal, ".torn").exists());
        }
    }
    Journal::log(&journal).append(line("b", 0)).unwrap();
    assert_eq!(names(&records(&journal)), ["a", "b"]);
}

#[cfg(unix)]
#[test]
fn nothing_is_lost_when_moving_a_line_aside_is_cut_short() {
    let dir = Dir::new("aside");
    let (journal, mut before, next) = one_line(&dir);
    let half = &next[..next.len() - 4];
    before.extend_from_slice(half);
    let torn = beside(&journal, ".torn");
    for cut in 0..=half.len() {
        for refused in [false, true] {
            fs::write(&journal, &before).unwrap();
            let _ = fs::remove_file(&torn);
            let output = Writer {
                file_size: Some(cut as u64),
                refused,
                ..Writer::one("c")
            }
            .run(&journal);
            assert_eq!(acknowledged(&output), [] as [u64; 0], "byte {cut}");
            assert_eq!(bytes(&journal), before, "byte {cut}");
            if refused {
                assert!(refusal(&output)
                    .unwrap()
                    .starts_with("move the unfinished line to "));
                assert_eq!(bytes(&torn), b"", "byte {cut}");
            } else {
                assert!(killed_for_size(&output), "byte {cut}: {output:?}");
                assert_eq!(bytes(&torn), &half[..cut], "byte {cut}");
            }

            Journal::log(&journal)
                .on_warning(keep)
                .append(line("d", 0))
                .unwrap();
            assert_eq!(names(&records(&journal)), ["a", "d"], "byte {cut}");
            let aside = bytes(&torn);
            let mut lines = aside
                .strip_suffix(b"\n")
                .unwrap()
                .split(|&b| b == b'\n')
                .collect::<Vec<_>>();
            assert_eq!(lines.pop(), Some(half), "byte {cut}");
            assert!(lines.iter().all(|l| half.starts_with(l)), "byte {cut}");
            warnings(&dir);
        }
    }
}

#[test]
fn twenty_writers_and_rotation_lose_and_repeat_nothing() {
    let dir = Dir::new("twenty");
    let journal = dir.file("journal.jsonl");
    let mut writers: Vec<Child> = (0..20)
        .map(|w| {
            Writer {
                owned_name: format!("w{w}"),
                count: 50,
                numbered: true,
                state: w % 2 == 0,
                pause: Duration::from_millis(1),
                ..Writer::default()
            }
            .start(&journal)
        })
        .collect();

    let rotating = Journal::log(&journal).on_warning(keep);
    let mut rotated = Vec::new();
    while writers.iter_mut().any(|w| w.try_wait().unwrap().is_none()) {
        let read = rotating.read(number_of_record).unwrap();
        assert_eq!(read.damaged, []);
        assert_eq!(read.unfinished, 0, "a reader saw a write going on");
        if !read.records.is_empty() {
            let to = dir.file(&format!("journal.{}", rotated.len()));
            assert!(rotating.lock().unwrap().rotate_to(&to).unwrap());
            rotated.push(to);
        }
        thread::sleep(Duration::from_millis(3));
    }
    for writer in writers {
        let output = writer.wait_with_output().unwrap();
        assert_eq!(acknowledged(&output).len(), 50, "{output:?}");
    }
    assert!(rotated.len() > 1, "no rotation while writing");
    if journal.exists() {
        rotated.push(journal.clone());
    }

    let mut seen = BTreeSet::new();
    let mut numbers = Vec::new();
    for file in &rotated {
        for record in records(file) {
            assert!(seen.insert(record.clone()), "twice: {record:?}");
        }
        numbers.extend(Journal::log(file).read(number_of_record).unwrap().records);
    }
    assert_eq!(seen.len(), 1000);
    numbers.sort_unstable();
    assert_eq!(numbers, (1..=1000).collect::<Vec<u64>>());
    assert!(!beside(&journal, ".torn").exists());
}

fn number_of_record(line: &[u8]) -> Result<u64, String> {
    number_of(line).ok_or_else(|| "no number".into())
}

#[test]
fn writers_killed_at_any_moment_lose_no_acknowledged_line() {
    let dir = Dir::new("sigkill");
    let journal = dir.file("journal.jsonl");
    let mut writers: Vec<Child> = (0..20)
        .map(|w| {
            Writer {
                owned_name: format!("w{w}"),
                count: 200,
                numbered: true,
                state: w % 2 == 0,
                pause: Duration::from_micros(200),
                ..Writer::default()
            }
            .start(&journal)
        })
        .collect();
    let started = Instant::now();
    for (w, writer) in writers.iter_mut().enumerate() {
        let at = Duration::from_millis(10 + 9 * w as u64);
        thread::sleep(at.saturating_sub(started.elapsed()));
        writer.kill().unwrap();
    }
    let told: Vec<Vec<u64>> = writers
        .into_iter()
        .map(|w| acknowledged(&w.wait_with_output().unwrap()))
        .collect();

    // Whatever a killed writer left goes aside; the next number is new.
    let last = Journal::state(&journal)
        .on_warning(keep)
        .lock()
        .unwrap()
        .append_numbered(number_of, |seq| {
            Ok::<_, Error>(format!(r#"{{"seq":{seq},"writer":"last","i":0}}"#))
        })
        .unwrap();
    let all = records(&journal);
    let distinct: BTreeSet<_> = all.iter().cloned().collect();
    assert_eq!(distinct.len(), all.len(), "a line came twice");
    for (w, told) in told.iter().enumerate() {
        for &i in told {
            assert!(distinct.contains(&(format!("w{w}"), i)), "lost w{w} {i}");
        }
    }
    let numbers = Journal::log(&journal)
        .read(number_of_record)
        .unwrap()
        .records;
    assert!(
        numbers.windows(2).all(|n| n[0] < n[1]),
        "a number came twice"
    );
    assert_eq!(numbers.last(), Some(&last));
}

#[test]
fn an_unfinished_line_is_left_by_readers_and_moved_by_the_next_writer() {
    let dir = Dir::new("unfinished");
    let journal = dir.file("journal.jsonl");
    let log = Journal::log(&journal).on_warning(keep);
    log.append(line("a", 0)).unwrap();
    // Cut inside the two bytes of a letter.
    let next = line("b", 0).into_bytes();
    let cut = next.windows(2).position(|w| w == "ü".as_bytes()).unwrap() + 1;
    let damaged = [bytes(&journal), next[..cut].to_vec()].concat();
    fs::write(&journal, &damaged).unwrap();

    let read = log.read(object).unwrap();
    assert_eq!((read.records.len(), read.unfinished), (1, cut));
    assert_eq!(bytes(&journal), damaged, "a reader changes nothing");
    assert!(warnings(&dir)[0].contains("unfinished last line ignored"));

    log.append(line("c", 0)).unwrap();
    assert_eq!(names(&records(&journal)), ["a", "c"]);
    assert_eq!(
        bytes(&beside(&journal, ".torn")),
        [&next[..cut], b"\n"].concat()
    );
    assert!(warnings(&dir)[0].contains("journal.jsonl.torn"));
}

#[test]
fn a_whole_object_without_its_newline_is_a_record_and_gets_it() {
    let dir = Dir::new("open");
    let journal = dir.file("journal.jsonl");
    let log = Journal::log(&journal).on_warning(keep);
    fs::write(&journal, line("a", 0)).unwrap();
    assert_eq!(names(&records(&journal)), ["a"]);
    log.append(line("b", 0)).unwrap();
    assert_eq!(names(&records(&journal)), ["a", "b"]);
    assert_eq!(warnings(&dir), [] as [String; 0]);

    // The start of a number reads as a number, so only an object or an array can be told to be whole.
    fs::write(&journal, "12").unwrap();
    assert_eq!(log.read(object).unwrap().unfinished, 2);
    // And a format of its own says that no line is whole without its newline.
    fs::write(&journal, line("a", 0)).unwrap();
    let strict = log.clone().whole_if(|_| false);
    assert!(strict.read(object).unwrap().records.is_empty());
    strict.append("x").unwrap();
    assert_eq!(bytes(&journal), b"x\n");
}

#[test]
fn a_damaged_line_is_named_and_the_others_are_read() {
    let dir = Dir::new("damaged");
    let journal = dir.file("journal.jsonl");
    let log = Journal::state(&journal).on_warning(keep);
    let mut file = format!("{}\n\nnot a record\n", line("a", 0)).into_bytes();
    file.extend_from_slice(b"\xff\xfe\n");
    file.extend_from_slice(format!("{}\n", line("b", 0)).as_bytes());
    fs::write(&journal, &file).unwrap();

    let read = log.read(object).unwrap();
    assert_eq!(read.records.len(), 2);
    assert_eq!(read.lines, [1, 5]);
    assert_eq!(
        read.damaged.iter().map(|d| d.line).collect::<Vec<_>>(),
        [3, 4]
    );
    assert_eq!(warnings(&dir).len(), 2);
    let said = read.strict().unwrap_err().to_string();
    assert!(said.starts_with("corrupt journal line 3 in "), "{said}");

    // Damage does not stop the writers, and nothing of it is touched.
    log.append(line("c", 0)).unwrap();
    assert_eq!(
        bytes(&journal),
        [file, format!("{}\n", line("c", 0)).into_bytes()].concat()
    );
    assert_eq!(log.read(object).unwrap().records.len(), 3);
    warnings(&dir);
}

#[test]
fn what_is_not_one_line_is_refused() {
    let dir = Dir::new("not-a-line");
    let journal = Journal::log(dir.file("journal.jsonl"));
    for bad in ["", "  ", "a\nb", "a\n"] {
        assert!(
            matches!(journal.append(bad), Err(Error::Line(_))),
            "{bad:?}"
        );
    }
    assert!(!journal.path().exists());
}

#[test]
fn lines_longer_than_one_window_are_handled() {
    let dir = Dir::new("long");
    let journal = dir.file("journal.jsonl");
    let log = Journal::log(&journal).on_warning(keep);
    let long = "x".repeat(100_000);
    let numbered = |seq: u64| Ok::<_, Error>(format!(r#"{{"seq":{seq},"text":"{long}"}}"#));
    let mut turn = log.lock().unwrap();
    assert_eq!(turn.append_numbered(number_of, numbered).unwrap(), 1);
    drop(turn);
    for _ in 0..3 {
        log.append(format!(r#"{{"text":"{long}"}}"#)).unwrap();
    }
    fs::remove_file(beside(&journal, ".seq")).unwrap();
    // The last number is several windows back.
    assert_eq!(
        log.lock()
            .unwrap()
            .append_numbered(number_of, numbered)
            .unwrap(),
        2
    );

    let mut file = bytes(&journal);
    let whole = file.len();
    file.extend_from_slice(format!(r#"{{"text":"{long}"#).as_bytes());
    fs::write(&journal, &file).unwrap();
    log.append("{}").unwrap();
    assert_eq!(bytes(&journal), [&file[..whole], b"{}\n"].concat());
    assert_eq!(
        bytes(&beside(&journal, ".torn")).len(),
        file.len() - whole + 1
    );
    warnings(&dir);
}

#[test]
fn numbers_go_on_and_never_come_twice() {
    let dir = Dir::new("numbers");
    let journal = dir.file("journal.jsonl");
    let seed = beside(&journal, ".seq");
    let state = Journal::state(&journal);
    let numbered = |seq: u64| Ok::<_, Error>(format!(r#"{{"seq":{seq}}}"#));
    let next = || state.lock().unwrap().append_numbered(number_of, numbered);
    assert_eq!(next().unwrap(), 1);
    assert_eq!(next().unwrap(), 2);
    // A line that could not be made takes no number.
    let refused = state
        .lock()
        .unwrap()
        .append_numbered(number_of, |_| Err::<String, _>("no"));
    assert!(matches!(refused, Err(Error::Line(_))));

    // After a rotation the number file knows.
    assert!(state.lock().unwrap().rotate_to(dir.file("old")).unwrap());
    assert_eq!(next().unwrap(), 3);
    // Without it the journal does.
    fs::remove_file(&seed).unwrap();
    assert_eq!(next().unwrap(), 4);
    // An old number file does not bring numbers back.
    fs::write(&seed, "2\n").unwrap();
    assert_eq!(next().unwrap(), 5);
    fs::write(&seed, "rubbish").unwrap();
    assert_eq!(next().unwrap(), 6);
    // With neither, nothing is made up.
    fs::write(&seed, "rubbish").unwrap();
    fs::write(&journal, "").unwrap();
    assert!(matches!(next(), Err(Error::Number(_))));
    assert_eq!(bytes(&journal), b"");
}

#[cfg(unix)]
#[test]
fn a_number_is_noted_before_its_line_is_written() {
    let dir = Dir::new("noted");
    let journal = dir.file("journal.jsonl");
    let numbered = Writer {
        numbered: true,
        ..Writer::one("a")
    };
    assert_eq!(acknowledged(&numbered.run(&journal)), [0]);
    // Room for the number file, none for another line: the write fails after the number is taken, as it does for a
    // writer that dies with its line on the way.
    let output = Writer {
        file_size: Some(bytes(&journal).len() as u64),
        refused: true,
        ..numbered
    }
    .run(&journal);
    assert!(refusal(&output).unwrap().starts_with("append to "));
    let log = Journal::log(&journal);
    let next = || {
        log.lock()
            .unwrap()
            .append_numbered(number_of, |seq| {
                Ok::<_, Error>(format!(r#"{{"seq":{seq}}}"#))
            })
            .unwrap()
    };
    assert_eq!(next(), 3, "`.seq` is ahead of the last line, which says 1");
    // A rotation takes the lines away, and only `.seq` knows.
    assert!(log.lock().unwrap().rotate_to(dir.file("old")).unwrap());
    assert_eq!(next(), 4);
}

/// Refuses to be called while somebody else could not get a turn.
fn take_a_turn(journal: &Path) -> Result<(), Error> {
    Journal::log(journal)
        .lock_limit(Duration::ZERO)
        .lock()
        .map(drop)
}

#[test]
fn a_reader_holds_up_no_writer_while_it_parses_and_warns() {
    let dir = Dir::new("parsing");
    let journal = dir.file("journal.jsonl");
    fs::write(&journal, "{\"n\":1}\nnot a record\n").unwrap();
    take_a_turn(&journal).unwrap();
    let read = Journal::state(&journal)
        .on_warning(|warning| {
            if let Warning::Damaged { journal, .. } = warning {
                take_a_turn(journal).expect("a turn while the reader warns");
            }
        })
        .read(|line| {
            take_a_turn(&journal).expect("a turn while the reader parses");
            object(line)
        })
        .unwrap();
    assert_eq!((read.records.len(), read.damaged.len()), (1, 1));
}

#[test]
fn rotation_moves_only_the_journal() {
    let dir = Dir::new("rotate");
    let journal = dir.file("journal.jsonl");
    let log = Journal::state(&journal);
    assert!(!log.lock().unwrap().rotate_to(dir.file("old")).unwrap());
    log.lock()
        .unwrap()
        .append_numbered(number_of, |seq| {
            Ok::<_, Error>(format!(r#"{{"seq":{seq}}}"#))
        })
        .unwrap();
    fs::write(beside(&journal, ".torn"), "half\n").unwrap();
    assert!(log.lock().unwrap().rotate_to(dir.file("old")).unwrap());
    assert!(!journal.exists());
    assert_eq!(bytes(&dir.file("old")), b"{\"seq\":1}\n");
    for stays in [".lock", ".seq", ".torn"] {
        assert!(beside(&journal, stays).exists(), "{stays}");
    }
    log.append("{}").unwrap();
    // An earlier rotation is not written over.
    let refused = log.lock().unwrap().rotate_to(dir.file("old"));
    assert!(matches!(refused, Err(Error::Io { .. })), "{refused:?}");
    assert_eq!(bytes(&journal), b"{}\n");
    assert_eq!(bytes(&dir.file("old")), b"{\"seq\":1}\n");
}

#[test]
fn a_lock_limit_ends_the_wait() {
    let dir = Dir::new("limit");
    let journal = dir.file("journal.jsonl");
    let limit = Duration::from_millis(200);
    let log = Journal::log(&journal).lock_limit(limit);
    log.append("{}").unwrap();
    let holder = fs::File::open(beside(&journal, ".lock")).unwrap();

    // Readers share.
    holder.lock_shared().unwrap();
    assert_eq!(log.read(object).unwrap().records.len(), 1);
    let started = Instant::now();
    assert!(matches!(log.append("{}"), Err(Error::Busy { .. })));
    assert!(started.elapsed() >= limit);
    holder.unlock().unwrap();

    holder.lock().unwrap();
    assert!(matches!(log.read(object), Err(Error::Busy { .. })));
    // A writer that waits is served when the holder lets go.
    let waiting = {
        let journal = Journal::log(&journal).lock_limit(Duration::from_secs(60));
        thread::spawn(move || journal.append("{}"))
    };
    thread::sleep(Duration::from_millis(50));
    assert!(!waiting.is_finished());
    holder.unlock().unwrap();
    waiting.join().unwrap().unwrap();
    assert_eq!(records_count(&log), 2);
}

fn records_count(journal: &Journal) -> usize {
    journal.read(object).unwrap().records.len()
}

#[cfg(unix)]
#[test]
fn links_share_one_lock_and_rotation_keeps_the_link() {
    let dir = Dir::new("links");
    let real = dir.file("real").join("journal.jsonl");
    let link = dir.file("link.jsonl");
    std::os::unix::fs::symlink("real/journal.jsonl", &link).unwrap();
    let through = Journal::log(&link);
    let limited = through.clone().lock_limit(Duration::from_millis(50));

    // Once while the file and even its directory do not exist, once after.
    for _ in 0..2 {
        through.append("{}").unwrap();
        let holder = fs::File::open(beside(&real, ".lock")).unwrap();
        holder.lock().unwrap();
        assert!(matches!(limited.append("{}"), Err(Error::Busy { .. })));
        holder.unlock().unwrap();
        assert!(through.lock().unwrap().path() == real);
    }
    assert!(!beside(&link, ".lock").exists());

    assert!(through.lock().unwrap().rotate_to(dir.file("old")).unwrap());
    through.append("{}").unwrap();
    assert!(fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(bytes(&real), b"{}\n");
}
