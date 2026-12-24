# cidl

<!-- ccid:security:begin (rendered by ccid render; do not edit by hand) -->
**Security and dependencies:** watched by Renovate (with OSV vulnerability alerts); an update is merged only when its tests pass. See the [security policy](SECURITY.md).
<!-- ccid:security:end -->

The library letter of the forge family `cid`: code the pieces of the other letters share. A letter takes a crate of this
workspace as a git dependency on a published revision, as it takes `cidf`.

The packages are the members of one Cargo workspace, each in a directory of its own.

| Package | Kind | What |
|---|---|---|
| `pyjson` | library | JSON text exactly as Python's `json.dumps` writes it (`indent`, `sort_keys`, `ensure_ascii`, float `repr`), so a file written by a former Python tool and by its port are the same bytes; Python's `str()`, `repr()`, truthiness and `splitlines` of a JSON value |
| `cliargs` | library | a small option parser: `--name value`, `--name=value`, flags, positional arguments (`-` is one), `--help`; an unknown option or a missing value is an error text |
| `cfrgl` | library | shared primitives of cfrg: errors, the explicit environment, the interruption flag, bounded command execution (moved here from the cfrg repository), `journal`: append-only journals of lines, and `leaf` (unix): the reader of a unit's credentials directory |
| `pinfile` | library | the pin files the release tools read: one strict parser (`KEY=VALUE` lines, quoted values, no duplicates, no empty values) and the resolution of an upstream bundle's name from it, shared by cidr and ccid |

`cfrgl::journal` is the one writer and reader of a journal of lines that several processes append to: writers take turns
through `<journal>.lock`, a failed write is cut off again, a last line a writer never finished is moved to
`<journal>.torn` with a warning, a damaged line is reported with its number while the others are read, rotation moves only
the journal, and numbering, syncing and a limit on the wait for the lock are the caller's choice. Its module text says what
holds and what does not. A crate that wants the journal alone takes `cfrgl` with `default-features = false`, which leaves
`process` and `hmac` and their dependencies out. The tests kill and refuse writers at every byte and run twenty of them at once; they run on Linux.
The module compiles for macOS and Windows and has not been run there.

```text
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

`pyjson` has one test over real files: set `PYJSON_ROUNDTRIP_FILES` to a list of JSON files and `cargo test -p pyjson
--test roundtrip` checks that each is read and written back byte for byte.

CI is declared once, in `.ci/ccid.toml`; the adapters are rendered by `ccid render`.

The libraries are released on the forge (a tag, a record and the package file on the forge release) and taken as git
dependencies by revision. `cfrgl` also declares a crates.io package, because published crates depend on it; it has its own
[README](cfrgl/README.md).
