//! The pin files the release tools read.
//!
//! A pin file is the shell-style file a build script already sources: blank
//! lines and lines whose first non-blank character is `#` are ignored, and
//! every other line is `KEY=VALUE`. A `KEY` matches `[A-Za-z_][A-Za-z0-9_]*`
//! with no blanks around the `=` and no `export`. A `VALUE` is unquoted
//! (only `[A-Za-z0-9._+/:@%,=-]` -- no blank, quote, `$`, backtick,
//! backslash, `;`, `&`, `|`, `<`, `>` or leading `~`, so sh reads the value
//! as one word exactly as written), `"double quoted"` (no `"`, `$`,
//! backtick or backslash inside) or `'single quoted'` (no `'` inside); a
//! quote must be closed and after the closing quote only trailing blanks
//! may follow. A carriage return or any other control character except
//! tab, anywhere in the file, is refused with its line number. An empty
//! value, a duplicate key and a file with no key are refused.
//!
//! [`Pin::resolve`] replaces each `{key}` of an upstream name by that key's
//! value. A placeholder naming no key, an unclosed `{`, a stray `}` and a
//! name given with a pin that holds no placeholder at all are refused.
//!
//! Every error names the file (as given) and, for a line error, the line
//! number, and says what is wrong.

use std::collections::BTreeMap;
use std::fmt;

/// The values of one pin file, keyed by name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Pin {
    path_label: String,
    values: BTreeMap<String, String>,
}

/// An error reading a pin file or resolving a name from it. The message names
/// the file (as given) and, for a line error, the line number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    message: String,
}

impl Error {
    fn new(message: String) -> Self {
        Error { message }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

fn is_blank(character: char) -> bool {
    character == ' ' || character == '\t'
}

fn is_key_start(character: char) -> bool {
    character.is_ascii_alphabetic() || character == '_'
}

fn is_key_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

fn is_unquoted_value_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || "._+/:@%,=-".contains(character)
}

impl Pin {
    /// The value of `key`, if the pin file sets it.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    /// Replace each `{key}` of `name` by that key's value from this pin file.
    ///
    /// Refused, naming the file: a placeholder naming no key, an unclosed
    /// `{`, a stray `}`, and a name that holds no placeholder at all (the pin
    /// would do nothing).
    pub fn resolve(&self, name: &str) -> Result<String, Error> {
        let label = &self.path_label;
        let mut resolved = String::with_capacity(name.len());
        let mut rest = name;
        let mut placeholders = 0usize;
        loop {
            match rest.find(['{', '}']) {
                None => {
                    resolved.push_str(rest);
                    break;
                }
                Some(at) if rest.as_bytes()[at] == b'}' => {
                    return Err(Error::new(format!(
                        "{label}: the upstream name {name:?} holds a stray }} with no opening {{"
                    )));
                }
                Some(at) => {
                    resolved.push_str(&rest[..at]);
                    let after = &rest[at + 1..];
                    let Some(close) = after.find('}') else {
                        return Err(Error::new(format!(
                            "{label}: the upstream name {name:?} holds a placeholder that does not close (an unclosed {{)"
                        )));
                    };
                    let key = &after[..close];
                    if key.is_empty() {
                        return Err(Error::new(format!(
                            "{label}: the upstream name {name:?} holds an empty placeholder {{}}"
                        )));
                    }
                    if key.contains('{') {
                        return Err(Error::new(format!(
                            "{label}: the upstream name {name:?} holds a placeholder that does not close (an unclosed {{ before {{{key}}})"
                        )));
                    }
                    let Some(value) = self.values.get(key) else {
                        return Err(Error::new(format!(
                            "{label}: the upstream name {name:?} takes {{{key}}} from the pin file, which has no {key:?} key"
                        )));
                    };
                    placeholders += 1;
                    resolved.push_str(value);
                    rest = &after[close + 1..];
                }
            }
        }
        if placeholders == 0 {
            return Err(Error::new(format!(
                "{label}: the upstream name {name:?} holds no placeholder for the pin to fill: a pin given with a name that holds no placeholder does nothing"
            )));
        }
        // The resolved name is one file of an upstream release, written into a directory
        // of ours: a separator or a bare `.`/`..` would name another place.
        if resolved.contains(['/', '\\']) || resolved == "." || resolved == ".." {
            return Err(Error::new(format!(
                "{label}: the upstream name {name:?} resolves to {resolved:?}, which is not a plain file name (no / or \\, not . or ..)"
            )));
        }
        Ok(resolved)
    }
}

/// Parse the text of a pin file named `path_label` (as given, for error
/// messages).
pub fn parse(path_label: &str, text: &str) -> Result<Pin, Error> {
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    for (index, line) in text.split('\n').enumerate() {
        let line_number = index + 1;
        let bad = |why: String| Error::new(format!("{path_label}: line {line_number}: {why}"));
        for character in line.chars() {
            if character == '\r' {
                return Err(bad(format!(
                    "{line:?} holds a carriage return: line endings are LF, and sh keeps the \\r in the value"
                )));
            }
            if character.is_control() && character != '\t' {
                return Err(bad(format!(
                    "{line:?} holds the control character {character:?}: only tab may appear in a pin file"
                )));
            }
        }
        let trimmed_start = line.trim_start_matches(is_blank);
        if trimmed_start.is_empty() || trimmed_start.starts_with('#') {
            continue;
        }
        if trimmed_start.starts_with("export")
            && trimmed_start[6..]
                .chars()
                .next()
                .is_some_and(|c| is_blank(c) || c == '=')
        {
            return Err(bad(format!("{line:?} is not a key=value line: no export")));
        }
        let Some(eq) = trimmed_start.find('=') else {
            return Err(bad(format!("{line:?} is not a key=value line")));
        };
        let key = &trimmed_start[..eq];
        let raw_value = &trimmed_start[eq + 1..];
        if key.is_empty()
            || !key.chars().next().is_some_and(is_key_start)
            || !key.chars().all(is_key_char)
        {
            return Err(bad(format!(
                "{line:?} has a key {key:?} that is not a plain name ([A-Za-z_][A-Za-z0-9_]*)"
            )));
        }
        if raw_value.starts_with(is_blank) {
            return Err(bad(format!(
                "{line:?} has blanks around =: the line is KEY=VALUE with no blanks"
            )));
        }
        let value = parse_value(raw_value, line, path_label, line_number)?;
        if value.is_empty() {
            return Err(bad(format!(
                "{line:?} sets the key {key:?} to an empty value: an empty value is refused"
            )));
        }
        if values.insert(key.to_owned(), value).is_some() {
            return Err(bad(format!("sets the key {key:?} twice")));
        }
    }
    if values.is_empty() {
        return Err(Error::new(format!(
            "{path_label}: the pin file holds no key: a file with no key is refused"
        )));
    }
    Ok(Pin {
        path_label: path_label.to_owned(),
        values,
    })
}

fn parse_value(
    raw: &str,
    line: &str,
    path_label: &str,
    line_number: usize,
) -> Result<String, Error> {
    let bad = |why: String| Error::new(format!("{path_label}: line {line_number}: {why}"));
    if let Some(rest) = raw.strip_prefix('"') {
        let Some(close) = rest.find('"') else {
            return Err(bad(format!(
                "{line:?} has a value whose double quotes do not close"
            )));
        };
        let inside = &rest[..close];
        let after = &rest[close + 1..];
        if !after.chars().all(is_blank) {
            return Err(bad(format!(
                "{line:?} has characters after the closing quote: {after:?} (only trailing blanks may follow)"
            )));
        }
        for character in inside.chars() {
            if character == '$' || character == '`' || character == '\\' {
                return Err(bad(format!(
                    "{line:?} has a double-quoted value holding {character:?}: no $, backtick or backslash inside double quotes"
                )));
            }
        }
        Ok(inside.to_owned())
    } else if let Some(rest) = raw.strip_prefix('\'') {
        let Some(close) = rest.find('\'') else {
            return Err(bad(format!(
                "{line:?} has a value whose single quotes do not close"
            )));
        };
        let inside = &rest[..close];
        let after = &rest[close + 1..];
        if !after.chars().all(is_blank) {
            return Err(bad(format!(
                "{line:?} has characters after the closing quote: {after:?} (only trailing blanks may follow)"
            )));
        }
        Ok(inside.to_owned())
    } else {
        let value = raw.trim_end_matches(is_blank);
        if value.starts_with('~') {
            return Err(bad(format!(
                "{line:?} has an unquoted value {value:?} starting with ~: sh expands a leading ~, so quote the value or remove the ~"
            )));
        }
        for character in value.chars() {
            if is_blank(character) {
                return Err(bad(format!(
                    "{line:?} has a blank in the unquoted value {value:?}: quote the value or remove the blank"
                )));
            }
            if !is_unquoted_value_char(character) {
                return Err(bad(format!(
                    "{line:?} has {character:?} in the unquoted value {value:?}: an unquoted value holds only [A-Za-z0-9._+/:@%,=-]"
                )));
            }
        }
        Ok(value.to_owned())
    }
}

/// Refusals of the pin-file rules: `(case name, file text, upstream name)`.
/// Feeding a case through [`parse`] and then [`Pin::resolve`] refuses it with
/// the parser's message. A file text that parses but whose name is refused by
/// resolution (a missing key, an unclosed or stray brace, no placeholder) is
/// refused by `resolve`; a text no name rescues is refused by `parse`.
/// [`BAD_EXPECTED`] runs parallel to this list: entry `i` is a fragment the
/// refusal message for case `i` must hold.
pub const BAD_EXAMPLES: &[(&str, &str, &str)] = &[
    ("line without =", "version 4.51\n", "x-{version}.tgz"),
    ("blank before =", "version =4.51\n", "x-{version}.tgz"),
    ("blank after =", "version= 4.51\n", "x-{version}.tgz"),
    ("export", "export version=4.51\n", "x-{version}.tgz"),
    (
        "key starting with a digit",
        "1version=4.51\n",
        "x-{version}.tgz",
    ),
    ("key with a hyphen", "patch-level=cw2\n", "x-{version}.tgz"),
    ("key with a dot", "patch.level=cw2\n", "x-{version}.tgz"),
    ("empty key", "=4.51\n", "x-{version}.tgz"),
    (
        "duplicate key",
        "version=4.51\nversion=4.52\n",
        "x-{version}.tgz",
    ),
    ("empty unquoted value", "version=\n", "x-{version}.tgz"),
    (
        "empty double-quoted value",
        "version=\"\"\n",
        "x-{version}.tgz",
    ),
    (
        "empty single-quoted value",
        "version=''\n",
        "x-{version}.tgz",
    ),
    (
        "unclosed double quote",
        "version=\"4.51\n",
        "x-{version}.tgz",
    ),
    (
        "unclosed single quote",
        "version='4.51\n",
        "x-{version}.tgz",
    ),
    (
        "characters after closing double quote",
        "version=\"4.51\"x\n",
        "x-{version}.tgz",
    ),
    (
        "characters after closing single quote",
        "version='4.51'x\n",
        "x-{version}.tgz",
    ),
    (
        "blank in unquoted value",
        "version=4 51\n",
        "x-{version}.tgz",
    ),
    (
        "quote in unquoted value",
        "version=4\"51\n",
        "x-{version}.tgz",
    ),
    (
        "single quote in unquoted value",
        "version=4'51\n",
        "x-{version}.tgz",
    ),
    (
        "dollar in unquoted value",
        "version=$4.51\n",
        "x-{version}.tgz",
    ),
    (
        "backtick in unquoted value",
        "version=`4.51`\n",
        "x-{version}.tgz",
    ),
    (
        "backslash in unquoted value",
        "version=4\\51\n",
        "x-{version}.tgz",
    ),
    (
        "dollar in double-quoted value",
        "version=\"4$51\"\n",
        "x-{version}.tgz",
    ),
    (
        "backtick in double-quoted value",
        "version=\"4`51\"\n",
        "x-{version}.tgz",
    ),
    (
        "backslash in double-quoted value",
        "version=\"4\\51\"\n",
        "x-{version}.tgz",
    ),
    (
        "semicolon in unquoted value",
        "version=1.0;patch=2\n",
        "x-{version}.tgz",
    ),
    (
        "ampersand in unquoted value",
        "version=1.0&patch=2\n",
        "x-{version}.tgz",
    ),
    (
        "pipe in unquoted value",
        "version=1.0|2\n",
        "x-{version}.tgz",
    ),
    (
        "less-than in unquoted value",
        "version=1.0<2\n",
        "x-{version}.tgz",
    ),
    (
        "greater-than in unquoted value",
        "version=1.0>2\n",
        "x-{version}.tgz",
    ),
    (
        "tilde at start of unquoted value",
        "version=~/x\n",
        "x-{version}.tgz",
    ),
    ("CRLF line ending", "version=4.51\r\n", "x-{version}.tgz"),
    ("no key at all", "# only a comment\n\n", "x-{version}.tgz"),
    ("empty file", "", "x-{version}.tgz"),
    (
        "placeholder naming no key",
        "version=4.51\n",
        "x-{version}-{patch_level}.tgz",
    ),
    ("unclosed placeholder", "version=4.51\n", "x-{version.tgz"),
    ("stray closing brace", "version=4.51\n", "x-{version}}.tgz"),
    ("stray closing brace alone", "version=4.51\n", "x-}.tgz"),
    ("empty placeholder", "version=4.51\n", "x-{}.tgz"),
    ("pin with no placeholder", "version=4.51\n", "x-4.51.tgz"),
    ("name with a slash", "version=4.51\n", "dir/x-{version}.tgz"),
    (
        "value that adds a slash",
        "version=4.51/../x\n",
        "x-{version}.tgz",
    ),
    ("name resolving to ..", "version=..\n", "{version}"),
    (
        "name with a backslash",
        "version=4.51\n",
        "dir\\x-{version}.tgz",
    ),
];

/// Expected message fragments, parallel to [`BAD_EXAMPLES`]: entry `i` must
/// appear in the refusal message for [`BAD_EXAMPLES`]`[i]`, so a case refused
/// for the wrong reason fails the test that walks both lists together.
pub const BAD_EXPECTED: &[&str] = &[
    "not a key=value line",
    "not a plain name",
    "blanks around =",
    "no export",
    "not a plain name",
    "not a plain name",
    "not a plain name",
    "not a plain name",
    "twice",
    "empty value",
    "empty value",
    "empty value",
    "double quotes do not close",
    "single quotes do not close",
    "after the closing quote",
    "after the closing quote",
    "blank in the unquoted value",
    "in the unquoted value",
    "in the unquoted value",
    "in the unquoted value",
    "in the unquoted value",
    "in the unquoted value",
    "inside double quotes",
    "inside double quotes",
    "inside double quotes",
    "';'",
    "'&'",
    "'|'",
    "'<'",
    "'>'",
    "starting with ~",
    "carriage return",
    "no key",
    "no key",
    "has no \"patch_level\" key",
    "unclosed {",
    "stray }",
    "stray }",
    "empty placeholder {}",
    "holds no placeholder",
    "not a plain file name",
    "not a plain file name",
    "not a plain file name",
    "not a plain file name",
];

/// A pin file and upstream name the rules accept: `version` and `patch_level`
/// fill the bundle's name.
pub const GOOD_EXAMPLE: (&str, &str) = (
    "# the bundle this release ships beside its own binary\nversion=4.51\npatch_level=\"cw2\"\n",
    "seaweedfs-cw-{version}-{patch_level}-linux-amd64.tar.gz",
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn good_example_resolves() {
        let (text, name) = GOOD_EXAMPLE;
        let pin = parse("patches/seaweedfs.pin", text).unwrap();
        assert_eq!(pin.get("version"), Some("4.51"));
        assert_eq!(pin.get("patch_level"), Some("cw2"));
        assert_eq!(
            pin.resolve(name).unwrap(),
            "seaweedfs-cw-4.51-cw2-linux-amd64.tar.gz"
        );
    }

    #[test]
    fn every_bad_example_is_refused_naming_the_file() {
        assert_eq!(
            BAD_EXAMPLES.len(),
            BAD_EXPECTED.len(),
            "BAD_EXPECTED runs parallel to BAD_EXAMPLES"
        );
        for ((case, text, name), expected) in BAD_EXAMPLES.iter().zip(BAD_EXPECTED) {
            let outcome =
                parse("patches/seaweedfs.pin", text).and_then(|pin| pin.resolve(name).map(|_| ()));
            let refused = match outcome {
                Ok(()) => panic!("{case}: not refused"),
                Err(error) => error.to_string(),
            };
            assert!(
                refused.contains("patches/seaweedfs.pin"),
                "{case}: {refused}"
            );
            assert!(
                refused.contains(expected),
                "{case}: expected fragment {expected:?} in {refused:?}"
            );
        }
    }

    #[test]
    fn the_real_fleet_pin_files_parse_as_sh_reads_them() {
        let drbd = parse(
            "patches/drbd-reactor.pin",
            include_str!("../tests/fixtures/drbd-reactor.pin"),
        )
        .unwrap();
        assert_eq!(drbd.get("version"), Some("1.9.0"));
        assert_eq!(drbd.get("patches"), Some("ctlauthors"));
        assert_eq!(
            drbd.get("source_url"),
            Some("https://codeload.github.com/LINBIT/drbd-reactor/tar.gz/refs/tags/v1.9.0")
        );
        assert_eq!(
            drbd.resolve("drbd-reactor-{version}-linux-amd64.tar.gz")
                .unwrap(),
            "drbd-reactor-1.9.0-linux-amd64.tar.gz"
        );
        let seaweedfs = parse(
            "patches/seaweedfs.pin",
            include_str!("../tests/fixtures/seaweedfs.pin"),
        )
        .unwrap();
        assert_eq!(seaweedfs.get("version"), Some("4.51"));
        assert_eq!(seaweedfs.get("patch_level"), Some("cw2"));
        assert_eq!(
            seaweedfs.get("patches"),
            Some("upload-slot-wait-bound volume-heartbeat-liveness")
        );
        assert_eq!(
            seaweedfs.get("source_url"),
            Some(
                "https://codeload.github.com/seaweedfs/seaweedfs/tar.gz/153ab668c99731a6d29492bf6c61d0b4fa701101"
            )
        );
        assert_eq!(
            seaweedfs
                .resolve("seaweedfs-cw-{version}-{patch_level}-linux-amd64.tar.gz")
                .unwrap(),
            "seaweedfs-cw-4.51-cw2-linux-amd64.tar.gz"
        );
    }

    #[test]
    fn a_control_character_other_than_tab_is_refused_with_its_line_number() {
        let error = parse("p.pin", "version=4.51\npatch_level=\"cw2\u{1}\"\n")
            .unwrap_err()
            .to_string();
        assert!(error.contains("line 2"), "{error}");
        assert!(error.contains("control character"), "{error}");
        let crlf = parse("p.pin", "version=4.51\r\n").unwrap_err().to_string();
        assert!(crlf.contains("line 1"), "{crlf}");
        assert!(crlf.contains("carriage return"), "{crlf}");
    }

    #[test]
    fn line_errors_name_the_line_number() {
        let error = parse("patches/seaweedfs.pin", "version=4.51\npatch level=cw2\n")
            .unwrap_err()
            .to_string();
        assert!(error.contains("line 2"), "{error}");
        assert!(error.contains("patches/seaweedfs.pin"), "{error}");
    }

    #[test]
    fn blanks_and_comments_are_ignored_and_quotes_are_dropped() {
        let pin = parse(
            "p.pin",
            "\n  # a comment\nversion=4.51\n\npatch_level='cw2'\nrel=\"a b\"\nemptyish=\" \"\n",
        )
        .unwrap();
        assert_eq!(pin.get("version"), Some("4.51"));
        assert_eq!(pin.get("patch_level"), Some("cw2"));
        assert_eq!(pin.get("rel"), Some("a b"));
        // A quoted blank is a value: only an empty value is refused.
        assert_eq!(pin.get("emptyish"), Some(" "));
        assert_eq!(pin.get("missing"), None);
    }

    #[test]
    fn trailing_blanks_after_a_value_are_allowed() {
        let pin = parse("p.pin", "version=4.51 \nrel=\"a b\"\t \n").unwrap();
        assert_eq!(pin.get("version"), Some("4.51"));
        assert_eq!(pin.get("rel"), Some("a b"));
    }

    #[test]
    fn single_quoted_values_may_hold_what_double_quoted_may_not() {
        // Inside single quotes only a single quote is refused; $, backtick and
        // backslash pass through literally.
        let pin = parse("p.pin", "version='4$`\\51'\n").unwrap();
        assert_eq!(pin.get("version"), Some("4$`\\51"));
    }

    #[test]
    fn leading_blanks_before_a_key_are_part_of_no_key() {
        // Blanks before the key are stripped with the line's leading blanks;
        // blanks between key and = are refused (see BAD_EXAMPLES).
        let pin = parse("p.pin", "  version=4.51\n").unwrap();
        assert_eq!(pin.get("version"), Some("4.51"));
    }

    #[test]
    fn a_resolved_name_may_repeat_a_placeholder() {
        let pin = parse("p.pin", "version=4.51\n").unwrap();
        assert_eq!(pin.resolve("{version}-{version}").unwrap(), "4.51-4.51");
    }

    #[test]
    fn error_is_a_std_error() {
        fn assert_error<E: std::error::Error>(_: &E) {}
        let error = parse("p.pin", "nope\n").unwrap_err();
        assert_error(&error);
    }
}
