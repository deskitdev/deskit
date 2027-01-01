# Plan

What Deskit does today and what comes next. Order may change; there are no dates.

## Principles

- **Show before acting.** Anything that changes files can be previewed first, and lists exactly what it will touch.
- **Undo by default.** Cleaning moves files aside rather than deleting them.
- **Safety limits live in code**, not in configuration, and cannot be switched off by a rule.
- **Readable rules.** What gets cleaned is defined in plain text files anyone can inspect.
- **Private.** No account, no telemetry. The network is used only by `dkit update`, and only when it is typed.
- **Works for people and programs.** Every command has JSON output and predictable behaviour without a terminal.

## Done

| Feature | Notes |
|---|---|
| [System status](commands/status.md) | Live dashboard, plain and JSON snapshots, a stream of JSON lines with `--watch`. Battery, temperatures, disk activity, load average, processor time split, kinds of core, GPU load and memory, and fan speeds where the system reports them (no battery on Windows yet; fans on Linux only) |
| [Disk analyzer](commands/analyze.md) | Interactive explorer, largest files, plain and JSON reports. Marks what clean or purge covers |
| [Clean](commands/clean.md) | Preview, review list, undo for 7 days |
| [Keep list](commands/keep.md) | Your own list of what clean and purge must never remove |
| [Purge](commands/purge.md) | Build folders of idle projects: preview, review list, undo; folders to look in can be saved. Folders a cloud service keeps in sync are left alone |
| [Uninstall](commands/uninstall.md) | macOS: an app with what it left behind, found by its identifier; several apps in one run; undo |
| [Installers](commands/installers.md) | Installer files in Downloads and Desktop, recognised by content as well as name: preview, review list, always held for undo. A synced Desktop or Downloads is not looked in |
| [Doctor](commands/doctor.md) | A report that changes nothing: disk nearly full, and on macOS startup items whose program is gone, damaged settings files, snapshots, log size, disk health |
| [Undo, history and release](commands/undo.md) | Put back a whole run or chosen items, list runs, free held space |
| [Completion](commands/completion.md) | Tab-completion scripts for bash, zsh, fish, PowerShell and elvish |
| [Update](commands/update.md) | Replaces a copy the install script put in place with the latest release, after checking its checksum. Never runs by itself |
| [Remove](commands/remove.md) | Removes Deskit itself: its files and, where it is Deskit's own, the program |
| [Desktop app](https://deskit.dev/app) | macOS and Windows 11: the same engine in a window and the menu bar (on Windows, the taskbar's notification area), with a live monitor, keep awake, and cleanup with the same review, hold and undo. Free; a separate product, not open source |
| [`--debug`](README.md#--debug) | A log of what was looked at and why, for bug reports. It stays on the machine |
| [AI assistants](mcp.md) | An MCP server: an assistant can look, preview, clean and undo, but not release. Also an [agent skill](automation.md#agent-skill) and `llms.txt` |

## Next

| Feature | What it will do |
|---|---|
| Uninstall on Windows and Linux | The same, for the other two systems |
| Desktop app on Linux | The app's monitor, keep awake and cleanup, in the system tray |
| Install packages | winget for Windows and signed builds. A Homebrew tap and an install script for macOS and Linux exist |

## Later

| Feature | What it will do |
|---|---|
| More to clean | Leftovers of removed apps, duplicate files |
| More to monitor | Fans on macOS and Windows, the battery, time split, kinds of core and GPU on Windows, alerts |
| Windows and Linux | Verification on real machines, then platform-specific rules |

## Not planned

- Scare tactics: no "1,247 issues found", no fake urgency.
- Registry "optimizers", RAM "boosters" and similar tricks that do not help. For the same reason there is no "optimize" command: on a healthy system, flushing and rebuilding caches changes little, most of it needs administrator rights, and none of it can be undone.
- Anything that needs an account to run locally.
