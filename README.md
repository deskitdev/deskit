# Deskit

Clean, analyze and monitor your computer from the terminal. Works on macOS, Windows and Linux. The command is `dkit`.

- **See before you remove.** Every cleanup has a preview and a list you can untick.
- **Undo.** Anything that costs time or bandwidth to get back is held for 7 days, not deleted.
- **Made for people and for AI assistants.** Every command has JSON output, and `dkit mcp` lets an assistant clean for you, while anything you could miss stays held for 7 days.
- **Private.** No account, no telemetry. Everything runs on your machine.

A desktop app built on the same engine is coming soon. Until then, Deskit is the `dkit` command and its server for AI assistants.

> Early version. Tested on macOS only so far. The Windows and Linux code and rules exist and pass the tests, but have not been run on real machines.

## Build

Needs [Rust](https://rustup.rs) 1.95 or newer.

```sh
cargo build --release
./target/release/dkit --help
```

The examples below assume `dkit` is on your `PATH`.

## Commands

| Command | What it does |
|---|---|
| `dkit` | Opens a menu of the commands below |
| [`dkit status`](docs/commands/status.md) | Live view of CPU, memory, disks, network and processes |
| [`dkit analyze <folder>`](docs/commands/analyze.md) | What is using disk space, folder by folder |
| [`dkit clean`](docs/commands/clean.md) | Removes app caches, logs and leftovers |
| [`dkit purge <folder>`](docs/commands/purge.md) | Removes build folders (`node_modules`, `target`, `.venv`, ...) from projects you have not touched lately |
| [`dkit uninstall`](docs/commands/uninstall.md) | Removes an app together with what it left behind (macOS) |
| [`dkit undo`, `history`, `release`](docs/commands/undo.md) | Puts removed items back, lists past runs, frees held space |
| [`dkit keep`](docs/commands/keep.md) | Your own list of what must never be removed |
| [`dkit mcp`](docs/mcp.md) | The server an AI assistant starts to use Deskit. Not typed by hand |

In a terminal, `status`, `analyze`, `clean`, `purge` and `uninstall` open an interactive view. When the output is piped, or with `--plain` or `--json`, they print once and exit.

## Freeing space

```sh
dkit clean --dry-run          # what could be removed; changes nothing
dkit clean                    # review the list, untick what should stay, confirm
dkit purge ~/code --dry-run   # build folders in old projects under ~/code
dkit purge ~/code             # review and confirm
```

What happens to an item depends on what losing it costs you:

| Cost | What happens | Undo |
|---|---|---|
| Rebuilds itself (app caches, logs) | Freed at once | No, and nothing is lost |
| Has to be downloaded or rebuilt | Moved aside and held for 7 days, then freed | Yes |

```sh
dkit undo                          # put back everything the last run is holding
dkit undo <run> ~/code/shop        # put back one project
dkit history                       # past runs and what can still be undone
dkit release                       # delete what is held now; ends undo
dkit keep add ~/code/client-site   # never touch this folder
```

Rules that cost something to get back are off by default. `dkit clean --rules` and `dkit purge --kinds` list everything Deskit can remove and what each costs.

## What it will not touch

These limits are in the code and no rule can lift them:

- **Clean** only reaches your home folder and your temp folder. Documents, Desktop, Downloads, Pictures, keys and credentials, app settings and app data are protected, along with any folder that contains them. See [`guard.rs`](crates/core/src/clean/guard.rs).
- **Uninstall** only takes an app bundle from an applications folder, and entries in your Library whose name carries that app's identifier. It never asks for administrator rights. See [`uninstall/`](crates/core/src/uninstall).
- **Purge** only takes a folder with a known name that still has proof a tool made it, such as `node_modules` next to a `package.json`. See [`purge/`](crates/core/src/purge).
- Symbolic links are never followed or removed.
- Every item is checked again at the moment it is moved, in case anything changed since the preview.
- Nothing on your keep list is ever removed.

## Scripts and AI assistants

```sh
dkit clean --dry-run --json   # the plan
dkit clean --yes --json       # carry it out; without --yes nothing is removed outside a terminal
```

- [AI assistants (MCP)](docs/mcp.md): `claude mcp add deskit -- dkit mcp`. An assistant can look, preview, clean and undo. It can only remove what a preview showed, and it cannot release held items.
- [Scripts and agents with a shell](docs/automation.md): JSON shapes, exit codes, and an [agent skill](skills/deskit/SKILL.md).
- [`llms.txt`](llms.txt): a map of the docs for AI tools.

Errors go to stderr (as `{"error": "..."}` with `--json`) with exit code 1. Colour is off when piped; `NO_COLOR=1` and `FORCE_COLOR=1` override.

## Documentation

- [Commands](docs/README.md)
- [Plan](docs/plan.md): what is done and what comes next
- [AGENTS.md](AGENTS.md): how to work on the code, for contributors and AI agents

## Develop

```sh
cargo test                   # unit tests and end-to-end tests against a throwaway home
cargo clippy --all-targets
cargo fmt
```

| Path | What |
|---|---|
| `crates/core` | The engine: all logic, no UI, no printing. Cleanup rules are in `crates/core/rules/`. |
| `crates/cli` | The `dkit` binary: arguments, text and JSON output, interactive views, the MCP server. |
| `docs/` | User documentation |
| `skills/` | Instructions for AI agents that drive `dkit` from a shell |

Read the safety rules in [AGENTS.md](AGENTS.md) before running anything that removes files: never test a real clean or purge against your own home folder.

## Author

Made by [Md Obydullah](https://github.com/mdobydullah).

## License

GPL-3.0-or-later. "Deskit" and its logo are not covered by the code license.
