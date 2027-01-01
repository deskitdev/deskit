# Contributing to Deskit

Bug reports, ideas and pull requests are welcome.

**Please open an issue before starting work on a change.** A short note on what you want to do saves you from building something that cannot be merged, and lets us agree on the approach first. Fixes for typos and obvious small bugs can go straight to a pull request.

## Reporting a problem

Say which system you are on, the output of `dkit --version`, what you ran and what happened. For anything about cleaning, the output of the same command with `--dry-run` helps most: it shows what Deskit saw without changing anything.

Adding `--debug` helps more still. It prints what Deskit looked at and why it took or left each thing, on stderr: `dkit clean --dry-run --debug 2> debug.txt`. The log names files and folders on your machine, so read it and cut what you would rather not share before attaching it. See [`--debug`](docs/README.md#--debug).

If Deskit removed something it should not have, say so in the title. `dkit history` shows what each run took, and `dkit undo` puts back whatever is still held.

## Setting up

You need [Rust](https://rustup.rs) 1.95 or newer.

```sh
git clone https://github.com/deskitdev/deskit && cd deskit
cargo build
cargo run -p deskit -- --help
```

`crates/core` is the engine: all logic, no printing. `crates/cli` is the `dkit` binary: text, JSON, interactive views and the server for AI assistants. [AGENTS.md](AGENTS.md) has the full layout and the conventions the code follows.

## Deskit removes files, so test it safely

These are the rules that matter most. The complete list is in [AGENTS.md](AGENTS.md).

- **Never run a real clean, purge or uninstall against your own home folder or apps while developing.** Previews (`--dry-run`) are safe anywhere. For anything that removes, point Deskit at a scratch folder of fake files:

  ```sh
  HOME=/path/to/fakehome TMPDIR=/path/to/fakehome/tmp ./target/debug/dkit clean --yes
  ```

  For uninstall, also set `DESKIT_APPLICATIONS_DIR` to a folder of fake app bundles.

- **`dkit update` and `dkit remove` act on the program that is running.** Never try them with the `dkit` in `target/` or one you use. Copy the binary into a scratch folder, run that copy with a fake `HOME`, and for update set `DESKIT_DOWNLOAD_BASE` to a folder of release files you made, so nothing is downloaded.

- **Tests never touch the real system.** They use temporary folders and a hand-built environment.
- **Do not loosen a safety limit to make a rule work.** What clean, purge, installers and uninstall may never take is decided in code (`clean/guard.rs`, `purge/`, `installers/`, `uninstall/`). A new exception is a design decision: raise it in an issue first.
- **Cleanup rules come from first-hand observation.** Do not copy rule lists or code from other cleanup tools. In the pull request, say where you verified a location.
- **A rule that costs the user something to get back is off by default.** Only what rebuilds itself may be on by default; a test enforces this.

## Before you open a pull request

```sh
cargo fmt
cargo clippy --all-targets   # must be clean
cargo test                   # must pass
```

CI runs the same checks, with warnings counted as errors, on Linux, Windows and macOS for every pull request and every push to `main`. It also builds the Linux and Intel Mac versions the way a release does, so a pull request that would break a release shows it before one is made.

- Run the command you changed, against a fake home if it changes files.
- Update what describes it: the page in `docs/commands/`, and `docs/mcp.md` if a tool for AI assistants changed. A new command also gets a row in `docs/README.md` and a line in `llms.txt`. Tests fail when `docs/mcp.md` does not list exactly the server's tools, or when the agent skill or `llms.txt` name a command or option that does not exist; the other pages are not checked.
- Say which systems you tested on. macOS has been used on a real machine, and Windows 11 against a test home folder, so results from Linux and from more Windows machines are especially useful.
- Keep commits small, with a short [Conventional Commits](https://www.conventionalcommits.org) subject such as `fix: skip unreadable folders in analyze`.

## What comes next

The [plan](docs/plan.md) lists what is done and what is planned.
