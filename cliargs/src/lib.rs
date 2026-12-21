//! A small option parser: `--name value`, `--name=value`, flags without a value, positional arguments, `--help`.
use std::collections::{HashMap, HashSet};

#[derive(Debug, Default)]
pub struct Parsed {
    pub values: HashMap<String, String>,
    pub flags: HashSet<String>,
    pub positional: Vec<String>,
    pub help: bool,
}

impl Parsed {
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// A required option.
    pub fn need(&self, name: &str) -> Result<&str, String> {
        self.value(name)
            .ok_or_else(|| format!("{name} is required"))
    }
}

/// `with_value` names the options that take a value, `flags` the ones that do not. An unknown option is an error.
pub fn parse<I: IntoIterator<Item = String>>(
    args: I,
    with_value: &[&str],
    flags: &[&str],
) -> Result<Parsed, String> {
    let mut parsed = Parsed::default();
    let mut args = args.into_iter();
    let mut only_positional = false;
    while let Some(arg) = args.next() {
        if only_positional || !arg.starts_with('-') || arg == "-" {
            parsed.positional.push(arg);
            continue;
        }
        if arg == "--" {
            only_positional = true;
            continue;
        }
        if arg == "-h" || arg == "--help" {
            parsed.help = true;
            continue;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        if with_value.contains(&name.as_str()) {
            let value = match inline {
                Some(v) => v,
                None => args.next().ok_or_else(|| format!("{name} needs a value"))?,
            };
            parsed.values.insert(name, value);
        } else if flags.contains(&name.as_str()) && inline.is_none() {
            parsed.flags.insert(name);
        } else {
            return Err(format!("unknown option {arg}"));
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str], with_value: &[&str], flags: &[&str]) -> Result<Parsed, String> {
        parse(args.iter().map(|arg| (*arg).to_string()), with_value, flags)
    }

    #[test]
    fn value_as_separate_argument() {
        let parsed = run(&["--name", "value"], &["--name"], &[]).unwrap();
        assert_eq!(parsed.value("--name"), Some("value"));
        assert!(parsed.positional.is_empty());
    }

    #[test]
    fn value_inline() {
        let parsed = run(&["--name=value"], &["--name"], &[]).unwrap();
        assert_eq!(parsed.value("--name"), Some("value"));
    }

    #[test]
    fn value_inline_containing_equals() {
        let parsed = run(&["--env=A=B"], &["--env"], &[]).unwrap();
        assert_eq!(parsed.value("--env"), Some("A=B"));
    }

    #[test]
    fn value_inline_empty() {
        let parsed = run(&["--name="], &["--name"], &[]).unwrap();
        assert_eq!(parsed.value("--name"), Some(""));
    }

    #[test]
    fn value_taken_from_next_argument_even_if_it_looks_like_an_option() {
        let parsed = run(&["--name", "-h"], &["--name"], &[]).unwrap();
        assert_eq!(parsed.value("--name"), Some("-h"));
        assert!(!parsed.help);
    }

    #[test]
    fn repeated_option_last_value_wins() {
        let parsed = run(&["--name", "a", "--name=b"], &["--name"], &[]).unwrap();
        assert_eq!(parsed.value("--name"), Some("b"));
    }

    #[test]
    fn flag_is_recorded_and_takes_no_value() {
        let parsed = run(&["--verbose", "file"], &[], &["--verbose"]).unwrap();
        assert!(parsed.flags.contains("--verbose"));
        assert_eq!(parsed.positional, ["file"]);
        assert!(parsed.values.is_empty());
    }

    #[test]
    fn flags_before_and_between_positionals() {
        let parsed = run(
            &["--verbose", "a", "--quiet", "b"],
            &[],
            &["--verbose", "--quiet"],
        )
        .unwrap();
        assert!(parsed.flags.contains("--verbose"));
        assert!(parsed.flags.contains("--quiet"));
        assert_eq!(parsed.positional, ["a", "b"]);
    }

    #[test]
    fn bare_dash_is_positional() {
        let parsed = run(&["-", "file"], &[], &[]).unwrap();
        assert_eq!(parsed.positional, ["-", "file"]);
    }

    #[test]
    fn everything_after_double_dash_is_positional() {
        let parsed = run(&["--", "-x", "--help", "-h", "--flag=1"], &[], &["--flag"]).unwrap();
        assert_eq!(parsed.positional, ["-x", "--help", "-h", "--flag=1"]);
        assert!(!parsed.help);
        assert!(parsed.flags.is_empty());
    }

    #[test]
    fn double_dash_itself_is_not_positional() {
        let parsed = run(&["--", "file"], &[], &[]).unwrap();
        assert_eq!(parsed.positional, ["file"]);
    }

    #[test]
    fn help_short_and_long() {
        for arg in ["-h", "--help"] {
            let parsed = run(&[arg], &[], &[]).unwrap();
            assert!(parsed.help, "{arg} must set help");
            assert!(parsed.positional.is_empty());
        }
        let parsed = run(&["file", "--help"], &[], &[]).unwrap();
        assert!(parsed.help);
        assert_eq!(parsed.positional, ["file"]);
    }

    #[test]
    fn value_absent_is_none() {
        let parsed = run(&["--name", "value"], &["--name"], &[]).unwrap();
        assert_eq!(parsed.value("--missing"), None);
        let empty = run(&[], &["--name"], &[]).unwrap();
        assert_eq!(empty.value("--name"), None);
    }

    #[test]
    fn need_returns_value_or_error() {
        let parsed = run(&["--name", "value"], &["--name"], &[]).unwrap();
        assert_eq!(parsed.need("--name"), Ok("value"));
        assert_eq!(
            parsed.need("--missing"),
            Err("--missing is required".to_string())
        );
        let empty = run(&[], &["--name"], &[]).unwrap();
        assert_eq!(empty.need("--name"), Err("--name is required".to_string()));
    }

    #[test]
    fn missing_value_at_end_is_an_error() {
        let error = run(&["--name"], &["--name"], &[]).unwrap_err();
        assert_eq!(error, "--name needs a value");
    }

    #[test]
    fn unknown_option_is_an_error() {
        assert_eq!(
            run(&["--bogus"], &["--name"], &[]).unwrap_err(),
            "unknown option --bogus"
        );
        assert_eq!(
            run(&["-x"], &["--name"], &[]).unwrap_err(),
            "unknown option -x"
        );
    }

    #[test]
    fn flag_given_an_inline_value_is_an_unknown_option() {
        let error = run(&["--flag=1"], &[], &["--flag"]).unwrap_err();
        assert_eq!(error, "unknown option --flag=1");
    }
}
