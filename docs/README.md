# Deskit documentation

Deskit is a toolkit for keeping your computer clean and seeing how it is running. It works on macOS, Windows and Linux. These pages document the `dkit` command-line tool. The desktop app, free, for macOS and Windows 11, is described at [deskit.dev/app](https://deskit.dev/app).

## Commands

One page per command, in [`commands/`](commands).

| Page | Command | What it does |
|---|---|---|
| [System status](commands/status.md) | `dkit status` | Live view of CPU, memory, disks, network, battery, temperatures and processes |
| [Doctor](commands/doctor.md) | `dkit doctor` | Checks a few things worth knowing about; reports only, changes nothing |
| [Disk analyzer](commands/analyze.md) | `dkit analyze` | Shows what is using space, folder by folder, and what clean or purge covers |
| [Clean](commands/clean.md) | `dkit clean` | Removes caches, logs and leftovers, with review and undo |
| [Purge](commands/purge.md) | `dkit purge` | Removes build folders from projects you have not touched lately |
| [Uninstall](commands/uninstall.md) | `dkit uninstall` | Removes an app, or several, together with what they left behind (macOS) |
| [Installers](commands/installers.md) | `dkit installers` | Removes installer files you have finished with from Downloads and Desktop |
| [Keep list](commands/keep.md) | `dkit keep` | Your own list of what must never be removed |
| [Undo, history and release](commands/undo.md) | `dkit undo`, `dkit history`, `dkit release` | Puts cleaned items back, shows past runs, frees held space |
| [Completion](commands/completion.md) | `dkit completion` | Prints a tab-completion script for your shell |
| [Update](commands/update.md) | `dkit update` | Replaces `dkit` with the latest release, after checking the download; the only command that uses the network |
| [Remove](commands/remove.md) | `dkit remove` | Removes Deskit itself: the files it keeps, and the program |

Run `dkit` with no command in a terminal to choose from a menu: press a number, the first letter, or move and press enter. It only chooses; the command then runs exactly as if you had typed it. When the command ends you are back at the menu, after a key press if it printed something to read. Press `q` in the menu to leave. Outside a terminal, a bare `dkit` prints the help text and exits with code 2.

## Options every command takes

| Option | What it does |
|---|---|
| `--plain` | Print once as text, without opening a full-screen view |
| `--json` | Print once as JSON, for scripts and agents. See [Scripts and AI agents](automation.md) |
| `--debug` | Also say what was looked at and why each thing was taken or left |

In a terminal some commands open a full-screen view. Piped, or with `--plain` or `--json`, every command prints once and exits.

### `--debug`

For bug reports. It adds a log of what Deskit did: which rules and folders it considered, why an item was skipped or refused (the built-in limits, your keep list, its age, missing proof), each system program it ran and how long that took, and each item it moved into holding.

```sh
dkit clean --dry-run --debug 2> debug.txt   # the report on screen, the log in a file
dkit clean --dry-run --json --debug         # JSON on stdout, the log on stderr
```

- The log goes to **stderr**, one line each starting with `debug`, so the report on stdout is unchanged and `--json` output still parses.
- A full-screen view owns the terminal, so there the log is written to **`debug.log` in [Deskit's data folder](commands/undo.md#where-things-are-held)** instead, and the file's path is printed when the view closes. Each such run replaces the file. Add `--plain` to get the log on stderr.
- **The log names files and folders on your machine and stays on your machine.** Deskit sends it nowhere. Read it before you attach it to a bug report, and cut what you would rather not share.
- Without `--debug` nothing is logged and nothing is slower.

Sizes are counted the way your system counts them, so they match its file manager: 1 GB is 1000 MB on macOS and Linux, and 1024 MB on Windows. With `--json`, sizes are always plain bytes.

## Guides

- [AI assistants (MCP)](mcp.md): let an assistant look, preview, clean and undo for you
- [Scripts and AI agents](automation.md): JSON output, exit codes, what needs a go-ahead, and the agent skill
- [Performance](performance.md): how long `dkit` takes and how much memory it uses, and how to measure it on your machine
- [Plan](plan.md): what is done, what comes next

## Status of this project

Every feature here has been run on macOS.

On Linux, every command has been run in an Ubuntu 24.04 container, and `status`, `doctor`, `clean`, `purge`, `installers`, `undo` and `release` in Fedora 42 and Alpine 3.22 containers, all on an Apple silicon Mac (arm64, kernel 6.18), against a test home folder holding caches that real tools made there. Not yet run: x86-64, a machine with its own battery, temperature sensors, fans, GPU or disks (a container has none of these, so those readings were only ever absent), and a desktop session with real desktop apps. Uninstall is macOS only.

On Windows 11 (x86-64), every command has been run on a real machine against a test home folder, except the full-screen views; symbolic links and a second drive were not tried.
