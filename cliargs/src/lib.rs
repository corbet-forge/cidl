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
