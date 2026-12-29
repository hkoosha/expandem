# Expandem

A command-line tool to expand rust macros selectively, based on rust-analyzer.

## Usage

```sh
# Install from crates.io
cargo install expandem

# Expand all non-std and non-core macros:
expandem path/to/source.rs

# Or only selected macros:
expandem path/to/source.rs my_crate::some_macro

# Every macro of a specific crate:
expandem path/to/source.rs 'my_crate::**'

# Expand std macros too:
expandem path/to/source.rs --include-std

# Cleanup the code to make it more human-readable:
expandem path/to/source.rs --fix

# Many files at once, `foo.rs` to `foo_exp.rs`:
expandem --glob 'examples/*.rs:_exp'

# Print how long each file and the whole run took:
expandem path/to/source.rs --timed

# Enable completion in bash:
source <(expandem --autocomplete bash)
```

### Selecting macros

A selector is the path of a macro, without `!`. A trailing `::*` matches the
macros directly on a path; a trailing `::**` also matches those on nested paths.

A selector matches a macro in either of two ways:

- As written: `some_macro` matches `some_macro!()` and `#[some_macro]`.
- By what it resolves to, if it starts with `crate` or the name of a dependency.
  `my_crate::some_macro` and `my_crate::**` also match a macro that the source
  imports, renames, or gets from a re-export of `my_crate`. `crate::**` matches
  the macros the crate defines, not the ones it imports.

### Selecting files

`--glob` takes `GLOB[:[SUFFIX]]`. Quote it, or the shell may expand it first.

- `*` and `?` match within a name. `**` as a whole name matches nested
  directories, but does not enter symlinked ones.
- Names with a leading dot match only if the glob has the dot, too.
- Everything else is literal, including `.`, `[`, and `{`.

Each result is written next to its source, or at the same relative path below
`--out-dir`, with `SUFFIX` before the last extension:

| Arguments                             | Result of `examples/foo.rs` |
| ------------------------------------- | --------------------------- |
| `-g 'examples/*.rs:_exp'`             | `examples/foo_exp.rs`       |
| `-g 'examples/*.rs:_exp' -o out`      | `out/examples/foo_exp.rs`   |
| `-g 'examples/*.rs' -o out`           | `out/examples/foo.rs`       |
| `-g 'examples/*.rs'`                  | overwrites the source       |

A matched file that is the result of another source is skipped, so running the
first example twice does not create `foo_exp_exp.rs`.

The last `:` starts the suffix. If the glob itself has one, end it with another.

### TODO

- Currently if a procedural macro is consumed by another one, the later ones are
  not dropped from the output as they should be.

### Options

```shell
$ expandem --help
Expand Rust macros

Usage: expandem [OPTIONS] <SOURCE> [MACROS]...
       expandem [OPTIONS] <--file <PATH>|--glob <GLOB>>... [MACROS]...

Arguments:
  [SOURCE]     Source file to transform. Omit when passing `--file` or `--glob`; every positional is
               then a macro
  [MACROS]...  Macro paths to expand, without `!`; omit to expand all macros. A trailing `*` matches
               that path and a trailing `**` also matches nested paths. Paths starting with `crate`
               or a dependency also match macros used through an import

Options:
  -f, --file <PATH>             Source file to transform; repeatable. Sources sharing a Cargo
                                workspace load it once
  -g, --glob <GLOB[:[SUFFIX]]>  Like `--file` for every file the glob matches; quote it. `*` and `?`
                                match within a name, and `**` also matches nested directories. Each
                                result is written next to its source, or below `--out-dir`, with
                                SUFFIX inserted before the extension. Without SUFFIX, results
                                overwrite their sources unless `--out-dir` is given
  -o, --out-dir <DIR>           Directory receiving each result, at the source's path relative to
                                the current directory
  -i, --in-place                Write each result to the directory of its source; takes precedence
                                over `--out-dir`. Several `--file` require one of the two
      --proc-macro-srv <PATH>   Path to rust-analyzer's proc-macro server
      --include-std             Expand macros defined by the `std` crate
      --include-core            Expand macros defined by the `core` crate
  -n, --negate                  Treat the macro paths as exclusions rather than inclusions. Does not
                                affect macros of `std` and `core`
      --skip-build-scripts      Skip running build.rs scripts and proc macros
      --skip-proc-macros        Do not start the proc-macro server or expand proc macros
  -x, --fix                     Simplify branches, return blocks, parentheses, and paths
      --max-depth <N>           Maximum nesting depth of selected macro expansions; 0 means no limit
                                [default: 128]
  -d, --daemon                  Keep the analysis in a background process, to make later runs
                                faster. Every run still rereads all inputs. The daemon runs until
                                `--stop-daemon`, unless limited by the environment variables below
  -t, --timed                   Print to stderr how long each source and the whole run took. Sources
                                are expanded in parallel, and loading their workspace counts only
                                towards the whole run
      --no-timed                Undo an earlier `--timed`
      --stop-daemon             Stop all background processes
      --autocomplete <SHELL>    Print a completion script for the shell [possible values: bash,
                                elvish, fish, powershell, zsh]
  -h, --help                    Print help
  -V, --version                 Print version

Environment:
  EXPANDEM_DAEMON_IDLE_SECS     Seconds without requests after which a daemon
                                exits. Default 0, never
  EXPANDEM_DAEMON_MAX_REQUESTS  Requests after which a daemon exits to free
                                memory; the next run starts a new one and is
                                slow. Default 0, never
```

