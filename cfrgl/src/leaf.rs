//! The leaf credential reader: the reader of a unit's credentials directory. Unix only. Taken from our private
//! credentials library.
//!
//! One file per credential, the name is the credential, the content is the value (one trailing newline
//! allowed). The directory is `$CREDENTIALS_DIRECTORY` or an explicit path; a credential may also be
//! named by the path in an environment variable, or fall back to an environment variable whose name the
//! caller gives. Programs differ in how they trim, whether they check the file mode, and whether they fall
//! back; [`Mode`] names each of those rules.
//!
//! The value is a [`Secret`]: redacted `Debug`, no `Display`, and no error text of this module ever
//! carries a value (only a credential name, a path, a variable name, or a mode).

use std::env;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The environment variable that names the credentials directory of a systemd unit.
pub const CREDENTIALS_DIRECTORY_VAR: &str = "CREDENTIALS_DIRECTORY";

/// A credential value. It is never printed through `Debug` and has no `Display` at all; read it with
/// [`Secret::expose`] at the one place that uses it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Replace every occurrence of the secret in `text` with `[redacted]`.
    pub fn redact(&self, text: &str) -> String {
        if self.0.is_empty() {
            text.to_owned()
        } else {
            text.replace(&self.0, "[redacted]")
        }
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<hidden>)")
    }
}

/// What a read found: a value, or one of the three ways there is none. Absent, empty and unreadable are
/// distinct results, never folded into one: a caller that falls back may fall back only on absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// No such file.
    Absent { name: String, path: PathBuf },
    /// The file is there but holds nothing (after the mode's trimming).
    Empty { name: String, path: PathBuf },
    /// The file is there but cannot be used: unreadable, not a regular file, not UTF-8, or (in the
    /// mode-checked mode) accessible by group or others. `reason` never carries a value.
    Unreadable {
        name: String,
        path: PathBuf,
        reason: String,
    },
    /// The environment variable that should carry (or name) the credential is unset or empty.
    EnvUnset { var: String },
    /// The environment variable is set but is not UTF-8.
    EnvNotUtf8 { var: String },
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::Absent { name, path } => {
                write!(f, "credential {name} is absent ({})", path.display())
            }
            ReadError::Empty { name, path } => {
                write!(f, "credential {name} is empty ({})", path.display())
            }
            ReadError::Unreadable { name, path, reason } => {
                write!(
                    f,
                    "credential {name} cannot be read ({}): {reason}",
                    path.display()
                )
            }
            ReadError::EnvUnset { var } => {
                write!(f, "the environment variable {var} is not set or is empty")
            }
            ReadError::EnvNotUtf8 { var } => {
                write!(f, "the environment variable {var} is not UTF-8")
            }
        }
    }
}

impl std::error::Error for ReadError {}

/// The trimming and checking rule of one read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `str::trim` both ends.
    Trim,
    /// Remove every trailing `\n` only. A trailing `\r` stays, and so do surrounding spaces.
    TrimNewline,
    /// Remove every trailing `\n` and `\r`, and refuse a value that still holds a line break inside
    /// (a token is one line). Surrounding spaces stay.
    OneLine,
    /// One trailing newline (then one `\r`) is removed, and the file must have no group or other bits.
    /// Surrounding spaces stay.
    ModeChecked,
    /// Only the path is named; the file is not opened at all (a tool such as ssh wants the file itself).
    PathOnly,
}

impl Mode {
    /// Apply this mode's trimming to file text. The mode bits of `ModeChecked` are checked by the caller.
    fn apply(self, text: &str) -> String {
        match self {
            Mode::Trim => text.trim().to_owned(),
            Mode::TrimNewline => text.trim_end_matches('\n').to_owned(),
            Mode::OneLine => text.trim_end_matches(['\n', '\r']).to_owned(),
            Mode::ModeChecked => {
                let text = text.strip_suffix('\n').unwrap_or(text);
                text.strip_suffix('\r').unwrap_or(text).to_owned()
            }
            Mode::PathOnly => text.to_owned(),
        }
    }
}

/// The credentials directory: `$CREDENTIALS_DIRECTORY` or an explicit path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directory {
    dir: PathBuf,
}

impl Directory {
    /// The directory named by `$CREDENTIALS_DIRECTORY`; an unset or empty variable is an error, never
    /// a silently different directory.
    pub fn from_env() -> Result<Directory, ReadError> {
        let dir = env::var_os(CREDENTIALS_DIRECTORY_VAR)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| ReadError::EnvUnset {
                var: CREDENTIALS_DIRECTORY_VAR.to_owned(),
            })?;
        Ok(Directory { dir })
    }

    /// The given directory, else `$CREDENTIALS_DIRECTORY` when set and non-empty.
    pub fn resolve(given: Option<&Path>) -> Result<Directory, ReadError> {
        match given {
            Some(dir) => Ok(Directory {
                dir: dir.to_owned(),
            }),
            None => Directory::from_env(),
        }
    }

    pub fn in_dir(dir: impl AsRef<Path>) -> Directory {
        Directory {
            dir: dir.as_ref().to_owned(),
        }
    }

    pub fn as_path(&self) -> &Path {
        &self.dir
    }

    /// The path of one credential file (for a tool that wants a file, such as ssh).
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Whether the unit holds that credential as a regular file.
    pub fn has(&self, name: &str) -> bool {
        self.path(name).is_file()
    }

    /// Read one credential in `mode` (see [`Mode`]). Absent, empty and unreadable come back as the
    /// three distinct [`ReadError`] cases.
    pub fn read(&self, name: &str, mode: Mode) -> Result<Secret, ReadError> {
        let path = self.path(name);
        if mode == Mode::PathOnly {
            return match fs::symlink_metadata(&path) {
                Ok(_) => Ok(Secret::new(path.display().to_string())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(ReadError::Absent {
                    name: name.to_owned(),
                    path,
                }),
                Err(e) => Err(ReadError::Unreadable {
                    name: name.to_owned(),
                    path,
                    reason: e.to_string(),
                }),
            };
        }
        read_file(&path, name, mode)
    }

    /// Read one credential in `mode`, falling back to the environment variable `var` (whose name the
    /// caller gives) only when the file is absent. A file that is there but empty or unreadable is an
    /// error, not a fallback. The fallback value is trimmed of trailing `\n` and `\r`; an unset or empty variable is [`ReadError::EnvUnset`].
    pub fn read_with_env_fallback(
        &self,
        name: &str,
        mode: Mode,
        var: &str,
    ) -> Result<Secret, ReadError> {
        match self.read(name, mode) {
            Ok(secret) => Ok(secret),
            Err(ReadError::Absent { .. }) => secret_from_env(var),
            Err(error) => Err(error),
        }
    }

    /// Read one credential in `mode`, falling back to the environment variable `var` whenever the file
    /// gives no value: missing, empty or unreadable.
    /// With [`Mode::ModeChecked`] this also swallows a mode refusal: a file readable by group or others
    /// falls through to the variable without an error. Use [`Directory::read_with_env_fallback`] where a
    /// mode refusal must stay an error.
    pub fn read_with_env_fallback_any(
        &self,
        name: &str,
        mode: Mode,
        var: &str,
    ) -> Result<Secret, ReadError> {
        match self.read(name, mode) {
            Ok(secret) => Ok(secret),
            Err(_) => secret_from_env(var),
        }
    }
}

/// The credential at the path named by the environment variable `var`: the variable holds a file path, not a value. The file is read in `mode`; an unset or empty
/// variable is [`ReadError::EnvUnset`].
pub fn read_env_named_path(var: &str, mode: Mode) -> Result<Secret, ReadError> {
    let path = env_named_path(var)?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| var.to_owned());
    if mode == Mode::PathOnly {
        return match fs::symlink_metadata(&path) {
            Ok(_) => Ok(Secret::new(path.display().to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(ReadError::Absent { name, path })
            }
            Err(e) => Err(ReadError::Unreadable {
                name,
                path,
                reason: e.to_string(),
            }),
        };
    }
    read_file(&path, &name, mode)
}

/// The path held by the environment variable `var`; unset or empty is [`ReadError::EnvUnset`].
pub fn env_named_path(var: &str) -> Result<PathBuf, ReadError> {
    match env::var_os(var) {
        Some(value) if !value.is_empty() => Ok(PathBuf::from(value)),
        _ => Err(ReadError::EnvUnset {
            var: var.to_owned(),
        }),
    }
}

/// The value held by the environment variable `var` itself, trimmed of trailing `\n` and `\r`.
pub fn secret_from_env(var: &str) -> Result<Secret, ReadError> {
    let value: OsString = env::var_os(var).ok_or_else(|| ReadError::EnvUnset {
        var: var.to_owned(),
    })?;
    let text = value.into_string().map_err(|_| ReadError::EnvNotUtf8 {
        var: var.to_owned(),
    })?;
    let value = text.trim_end_matches(['\n', '\r']);
    if value.is_empty() {
        return Err(ReadError::EnvUnset {
            var: var.to_owned(),
        });
    }
    Ok(Secret::new(value))
}

fn read_file(path: &Path, name: &str, mode: Mode) -> Result<Secret, ReadError> {
    let unreadable = |reason: String| ReadError::Unreadable {
        name: name.to_owned(),
        path: path.to_owned(),
        reason,
    };
    if mode == Mode::ModeChecked {
        let meta = fs::metadata(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ReadError::Absent {
                    name: name.to_owned(),
                    path: path.to_owned(),
                }
            } else {
                unreadable(e.to_string())
            }
        })?;
        if !meta.is_file() {
            return Err(unreadable("not a regular file".to_owned()));
        }
        let bits = meta.permissions().mode();
        if bits & 0o077 != 0 {
            return Err(unreadable(format!(
                "accessible by group or others (mode {:o})",
                bits & 0o777
            )));
        }
    }
    let bytes = fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ReadError::Absent {
                name: name.to_owned(),
                path: path.to_owned(),
            }
        } else {
            unreadable(e.to_string())
        }
    })?;
    let text = String::from_utf8(bytes).map_err(|_| unreadable("not UTF-8".to_owned()))?;
    let value = mode.apply(&text);
    if value.is_empty() {
        return Err(ReadError::Empty {
            name: name.to_owned(),
            path: path.to_owned(),
        });
    }
    if mode == Mode::OneLine && value.contains(['\n', '\r']) {
        return Err(unreadable("empty or is not one line".to_owned()));
    }
    Ok(Secret::new(value))
}

/// The credential file names the public programs of the forge family read.
pub mod names {
    pub const FORGEJO_TOKEN: &str = "forgejo-token";
    pub const GITLAB_TOKEN: &str = "gitlab-token";
    pub const GITHUB_TOKEN: &str = "github-token";
    pub const BITBUCKET_TOKEN: &str = "bitbucket-token";
    pub const FORGEJO_MIRROR_TOKEN: &str = "forgejo-mirror-token";
    pub const GITHUB_APP_ID: &str = "github-app-id";
    pub const GITHUB_APP_KEY: &str = "github-app-key";
    pub const HMAC_FORGEJO: &str = "hmac_forgejo";
    pub const HMAC_GITHUB: &str = "hmac_github";
    pub const HMAC_GITLAB: &str = "hmac_gitlab";
    pub const WIKI_FORGEJO_TOKEN: &str = "wiki-forgejo-token";
    pub const CLOUDFLARE_TOKEN: &str = "cloudflare-token";
    pub const FORGE_TOKEN: &str = "forge-token";
    pub const PACKAGE_TOKEN: &str = "package-token";
    pub const FORGE_WRITE: &str = "forge-write";
    pub const FORGE_READ: &str = "forge-read";
    pub const CRATES_IO: &str = "crates-io";
    pub const NPM: &str = "npm";
    pub const PYPI: &str = "pypi";
    pub const JSR: &str = "jsr";
    pub const AUR_PUSH: &str = "aur-push";
    pub const TAP_WRITE: &str = "tap-write";
    pub const DEB_WRITE: &str = "deb-write";
    pub const FORGEJO_CI_READ: &str = "forgejo-ci-read";
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A directory of this test's own, removed when it is dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = env::temp_dir().join(format!(
                "cfrgl-leaf-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn dir_with(file: &str, text: &[u8], mode: u32) -> (TempDir, Directory) {
        let dir = TempDir::new();
        let path = dir.path().join(file);
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        let directory = Directory::in_dir(dir.path());
        (dir, directory)
    }

    #[test]
    fn secret_debug_is_redacted_and_there_is_no_display() {
        let secret = Secret::new("super-secret-value");
        assert_eq!(format!("{secret:?}"), "Secret(<hidden>)");
        assert!(!format!("{secret:?}").contains("super-secret-value"));
        assert_eq!(secret.redact("a super-secret-value b"), "a [redacted] b");
    }

    #[test]
    fn trim_mode_trims_both_ends_and_empty_is_empty() {
        let (_dir, directory) = dir_with("tok", b"  value \r\n", 0o600);
        assert_eq!(directory.read("tok", Mode::Trim).unwrap().expose(), "value");
        let (_dir, directory) = dir_with("tok", b"\n", 0o600);
        assert!(matches!(
            directory.read("tok", Mode::Trim),
            Err(ReadError::Empty { .. })
        ));
        let (_dir, directory) = dir_with("tok", b"  \n", 0o600);
        assert!(matches!(
            directory.read("tok", Mode::Trim),
            Err(ReadError::Empty { .. })
        ));
    }

    #[test]
    fn trim_newline_removes_only_newlines() {
        let (_dir, directory) = dir_with("tok", b" value \r\n\n", 0o644);
        assert_eq!(
            directory.read("tok", Mode::TrimNewline).unwrap().expose(),
            " value \r"
        );
        let (_dir, directory) = dir_with("tok", b"\n\n", 0o644);
        assert!(matches!(
            directory.read("tok", Mode::TrimNewline),
            Err(ReadError::Empty { .. })
        ));
    }

    #[test]
    fn mode_checked_refuses_group_or_other_bits_and_trims_one_newline() {
        let (_dir, directory) = dir_with("tok", b"token\n", 0o644);
        let error = directory.read("tok", Mode::ModeChecked).unwrap_err();
        assert!(matches!(error, ReadError::Unreadable { .. }), "{error}");
        assert!(!error.to_string().contains("token\n"));
        for loose in [0o640, 0o604] {
            let (_dir, directory) = dir_with("tok", b"token\n", loose);
            let error = directory.read("tok", Mode::ModeChecked).unwrap_err();
            assert!(
                matches!(error, ReadError::Unreadable { .. }),
                "mode {loose:o}: {error}"
            );
        }
        let (_dir, directory) = dir_with("tok", b"token\n", 0o400);
        assert_eq!(
            directory.read("tok", Mode::ModeChecked).unwrap().expose(),
            "token"
        );
        let (_dir, directory) = dir_with("tok", b"token\r\n", 0o600);
        assert_eq!(
            directory.read("tok", Mode::ModeChecked).unwrap().expose(),
            "token"
        );
        let (_dir, directory) = dir_with("tok", b"token\n\n", 0o600);
        assert_eq!(
            directory.read("tok", Mode::ModeChecked).unwrap().expose(),
            "token\n"
        );
    }

    #[test]
    fn absent_empty_and_unreadable_are_distinct() {
        let dir = TempDir::new();
        let directory = Directory::in_dir(dir.path());
        assert!(matches!(
            directory.read("missing", Mode::Trim),
            Err(ReadError::Absent { .. })
        ));
        fs::write(dir.path().join("empty"), b"").unwrap();
        assert!(matches!(
            directory.read("empty", Mode::Trim),
            Err(ReadError::Empty { .. })
        ));
        fs::create_dir(dir.path().join("adir")).unwrap();
        assert!(matches!(
            directory.read("adir", Mode::Trim),
            Err(ReadError::Unreadable { .. })
        ));
        assert!(matches!(
            directory.read("adir", Mode::ModeChecked),
            Err(ReadError::Unreadable { .. })
        ));
    }

    #[test]
    fn env_fallback_only_on_absent_for_the_strict_form() {
        let dir = TempDir::new();
        let directory = Directory::in_dir(dir.path());
        let var = "CFRGL_TEST_FALLBACK_STRICT";
        assert!(matches!(
            directory.read_with_env_fallback("missing", Mode::Trim, var),
            Err(ReadError::EnvUnset { .. })
        ));
        fs::write(dir.path().join("empty"), b"\n").unwrap();
        assert!(matches!(
            directory.read_with_env_fallback("empty", Mode::Trim, var),
            Err(ReadError::Empty { .. })
        ));
    }

    #[test]
    fn path_only_names_the_path_without_opening() {
        let (_dir, directory) = dir_with("tok", b"secret\n", 0o644);
        let secret = directory.read("tok", Mode::PathOnly).unwrap();
        assert!(secret.expose().ends_with("/tok"), "{}", secret.expose());
        assert!(!secret.expose().contains("secret"));
    }

    #[test]
    fn env_fallback_takes_a_set_variable() {
        let dir = TempDir::new();
        let directory = Directory::in_dir(dir.path());
        let var = "CFRGL_TEST_FALLBACK_SET";
        env::set_var(var, "envvalue\n");
        let got = directory
            .read_with_env_fallback("tok", Mode::Trim, var)
            .unwrap();
        assert_eq!(got.expose(), "envvalue");
        // The any-failure form also falls through from an empty file; the strict form does not.
        fs::write(dir.path().join("tok"), b"\n").unwrap();
        let got = directory
            .read_with_env_fallback_any("tok", Mode::Trim, var)
            .unwrap();
        assert_eq!(got.expose(), "envvalue");
        assert!(matches!(
            directory.read_with_env_fallback("tok", Mode::Trim, var),
            Err(ReadError::Empty { .. })
        ));
        env::remove_var(var);
    }

    #[test]
    fn one_line_refuses_a_second_line() {
        let (_dir, directory) = dir_with("tok", b"value\r\n", 0o600);
        assert_eq!(
            directory.read("tok", Mode::OneLine).unwrap().expose(),
            "value"
        );
        let (_dir, directory) = dir_with("tok", b"aaa\nbbb\n", 0o600);
        assert!(matches!(
            directory.read("tok", Mode::OneLine),
            Err(ReadError::Unreadable { .. })
        ));
    }

    #[test]
    fn a_path_named_by_a_variable_is_read() {
        let (dir, _) = dir_with("tok", b"readvalue\n", 0o600);
        let var = "CFRGL_TEST_NAMED_PATH";
        env::set_var(var, dir.path().join("tok"));
        let got = read_env_named_path(var, Mode::Trim).unwrap();
        assert_eq!(got.expose(), "readvalue");
        env::remove_var(var);
        assert!(matches!(
            read_env_named_path(var, Mode::Trim),
            Err(ReadError::EnvUnset { .. })
        ));
    }

    #[test]
    fn a_given_directory_wins_and_has_sees_regular_files() {
        let (dir, directory) = dir_with("tok", b"secret\n", 0o600);
        assert!(directory.has("tok"));
        assert!(!directory.has("missing"));
        let resolved = Directory::resolve(Some(dir.path())).unwrap();
        assert_eq!(resolved.as_path(), dir.path());
    }
}
