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
| `cfrgl` | library | shared primitives of cfrg: errors, the explicit environment, the interruption flag, bounded command execution. Moved here from the cfrg repository. |
| `pinfile` | library | the pin files the release tools read: one strict parser (`KEY=VALUE` lines, quoted values, no duplicates, no empty values) and the resolution of an upstream bundle's name from it, shared by cidr and ccid |

```text
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

`pyjson` has one test over real files: set `PYJSON_ROUNDTRIP_FILES` to a list of JSON files and `cargo test -p pyjson
--test roundtrip` checks that each is read and written back byte for byte.

CI is declared once, in `.ci/ccid.toml`; the adapters are rendered by `ccid render`.

The libraries are released on the forge only (a tag, a record and the package file on the forge release); consumers take them as git dependencies by revision.
