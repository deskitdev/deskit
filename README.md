<div align="center">
  <h1><img src="assets/logo.svg" width="96" height="96" alt="Deskit logo"><br>Deskit</h1>
  <p>Clean, uninstall, analyze disk and monitor macOS, Windows and Linux.<br>Free, open-source CLI and a free desktop app for macOS and Windows.</p>
  <p><a href="https://deskit.dev">Website</a> · <a href="https://deskit.dev/docs">Docs</a> · <a href="https://deskit.dev/app">Desktop app</a></p>
  <p>
    <a href="https://github.com/deskitdev/deskit/releases/latest"><img src="https://img.shields.io/github/v/release/deskitdev/deskit?style=flat-square" alt="Latest release"></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue?style=flat-square" alt="License"></a>
    <img src="https://img.shields.io/badge/built%20with-Rust-orange?style=flat-square" alt="Built with Rust">
  </p>
</div>

<p align="center">
  <img src="assets/app-monitor.png" width="800" alt="The Deskit app's Monitor in its four looks, Light, Cream, Neon and Dark, side by side in diagonal bands"><br>
  <sub>The <a href="#desktop-app">desktop app</a>'s Monitor, in its four looks. The app is not part of this repository.</sub>
</p>

```
$ dkit analyze --plain --limit 5 --top-files 0 /System/Library

  /System/Library  22.8 GB · 299,709 files · 162,924 folders

    12.0 GB  ████████▍░░░░░░░   52.4%  AssetsV2/
     3.8 GB  ██▋░░░░░░░░░░░░░   16.7%  PrivateFrameworks/
     931 MB  ▋░░░░░░░░░░░░░░░    4.1%  CoreServices/
     849 MB  ▋░░░░░░░░░░░░░░░    3.7%  LinguisticData/
     832 MB  ▋░░░░░░░░░░░░░░░    3.6%  Frameworks/
             + 155 more · 4.4 GB

  66 items could not be read (permission denied).

# 2.8 s on a MacBook Pro (M4 Pro)
```

## Features

- **Clean**: app caches, logs and leftovers, as a list you can untick before anything is removed.
- **Purge**: build folders (`node_modules`, `target`, `.venv`, ...) in projects you have not touched lately.
- **Uninstall**: an app, or several at once, together with what they left behind (macOS).
- **Installers**: disk images and packages left in Downloads and on the Desktop after you installed what was in them.
- **Analyze**: what is using disk space, folder by folder, with sizes filling in live, and a mark on what clean or purge covers.
- **Status**: live CPU, memory, disks, network and the busiest processes, with battery, temperatures, disk activity, load average, load per kind of core, GPU and fans where the system reports them.
- **Doctor**: a short report of things worth knowing, such as a nearly full disk or a startup item whose program is gone. It only reports.
- **Undo**: anything that costs time or bandwidth to get back is held for 7 days, not deleted.
- **AI assistants**: a built-in MCP server and plugins for Claude Code, Codex and Gemini CLI. Ask in your own words; anything you could miss stays held.
- **Fast and light**: on a MacBook Pro (M4 Pro), `dkit analyze` sizes 2.2 million files (299 GB) in 10 seconds using 22 MB of memory, and a clean preview of the whole home folder takes 4 seconds. [How it was measured](docs/performance.md).
- **Private**: `dkit` has no account and no telemetry. Everything runs on your machine, and the network is only used when you run `dkit update`.

> **Where it has been run.** Every feature has been run on macOS. On Linux, every command has been run in an Ubuntu 24.04 container and the basics in Fedora 42 and Alpine 3.22 containers, all on an Apple silicon Mac (arm64) against a test home folder; not yet on x86-64, on a machine with its own sensors, or in a desktop session. On Windows 11 (x86-64), every command has been run on a real machine against a test home folder, except the full-screen views; symbolic links and a second drive were not tried.

## Desktop app

The Deskit app puts the same engine in a window and the menu bar: a live monitor (CPU, GPU, memory, disks, network, temperatures and battery, each with a page and a menu bar item of its own), keep awake, and cleanup with the same review, hold and undo, a click away, along with a look at the Mac's own protections and at updates for your apps. Optional plugins add Capture (capture, mark up, copy or save), Share (a public address for local work) and Cursor (show where the pointer is). It is out for Apple Silicon Macs running macOS 14 or later. On Windows 11 (x86-64) it is out without plugins: the monitor (processor, memory, disks and network), keep awake and cleanup, from one icon in the taskbar's notification area; what it has there is listed at [deskit.dev/app](https://deskit.dev/app). Linux is to follow.

The app is a separate product and is not open source. It is free, with no account; its optional plugins, on macOS only for now, are paid, after a 7 day trial. It does not need `dkit` installed, and `dkit` does not need the app; used together they share one history and one keep list. Download, price and what it sends: [deskit.dev/app](https://deskit.dev/app), [pricing](https://deskit.dev/pricing), [privacy](https://deskit.dev/privacy).

Everything in this repository, the `dkit` command and its server for AI assistants, is free and stays open source.

## Quick start

**macOS and Linux**, with Homebrew:

```sh
brew install deskitdev/tap/deskit
```

Or with the install script:

```sh
curl -fsSL https://raw.githubusercontent.com/deskitdev/deskit/main/install.sh | sh
```

The script puts one file, `dkit`, in `~/.local/bin`, after checking the download against its published checksum. No administrator rights. `dkit update` brings it up to date and `dkit remove` takes it off again.

**Windows**: download `dkit-x86_64-pc-windows-msvc.zip` from [Releases](https://github.com/deskitdev/deskit/releases/latest), unzip it, and put `dkit.exe` on your `PATH`.

**With an AI agent**: tell it

> Install Deskit for me by reading https://raw.githubusercontent.com/deskitdev/deskit/main/llms.txt

**From source**, with [Rust](https://rustup.rs) 1.95 or newer: `cargo install --git https://github.com/deskitdev/deskit deskit`

Then:

```sh
dkit                           # a menu of the main commands
dkit clean --dry-run           # what a clean would remove; changes nothing
dkit clean                     # review the list, untick what stays, confirm
dkit purge ~/code --dry-run    # build folders in old projects under ~/code
dkit purge folders add ~/code  # save it, so a bare `dkit purge` looks there
dkit uninstall                 # choose apps, see what goes with them (macOS)
dkit installers --dry-run      # installer files you have finished with
dkit analyze ~                 # explore what is using disk space
dkit status                    # live system monitor, with battery and temperatures
dkit doctor                    # a few checks worth knowing about; changes nothing
dkit undo                      # put back what the last run is holding
dkit history                   # past runs and what can still be undone
dkit keep add ~/code/client    # never touch this folder
dkit release                   # delete what is held now; ends undo
dkit completion zsh            # print tab completion for your shell
dkit update                    # replace dkit with the latest release
dkit remove                    # remove Deskit itself; shows the list first
```

In a terminal these open an interactive view. Piped, or with `--plain` or `--json`, they print once and exit. `dkit status --json --watch` keeps printing, one line per sample. Add `--debug` to any command for a log to attach to a bug report. Each command has its own page in the [docs](https://deskit.dev/docs), also kept in this repository under [`docs/`](docs/README.md).

## Safety

`--dry-run` shows what would go, grouped by what it costs to get back, and changes nothing:

```
  Clean preview                                         nothing has been removed

  57.7 MB can be freed · 3 items · scanned in 0.0s
  ████████████████████████████████████████████████████████████████████▓▓▓▓
  █ App caches 54.5 MB   ▓ App logs 3.1 MB

  App caches · rebuilds itself                                 54.5 MB · 2 items
    41.9 MB  ██████████████  ~/Library/Caches/com.example.browser/
    12.6 MB  ████▎░░░░░░░░░  ~/Library/Caches/com.example.editor/
```

What happens to an item depends on what losing it costs you:

| Cost | What happens | Undo |
|---|---|---|
| Rebuilds itself (app caches, logs) | Freed at once | No, and nothing is lost |
| Has to be downloaded or rebuilt | Moved aside and held for 7 days, then freed | Yes |

Rules that cost something to get back are off by default. `dkit clean --rules`, `dkit purge --kinds` and `dkit installers --kinds` list everything Deskit can remove and what each costs.

These limits are in the code and no rule can lift them:

- **Clean** only reaches your home and temp folders. Documents, Desktop, Downloads, Pictures, keys and credentials, app settings and app data are protected, along with any folder that contains them. See [`guard.rs`](crates/core/src/clean/guard.rs).
- **Purge** only takes a folder with a known name that still has proof a tool made it, such as `node_modules` next to a `package.json`. It leaves folders a cloud service keeps in sync alone, since removing something there removes it on your other devices. See [`purge/`](crates/core/src/purge).
- **Installers** only takes an ordinary file at the top of Downloads or Desktop whose name ends like an installer and whose content proves it is one. It is always held, never deleted at once. See [`installers/`](crates/core/src/installers).
- **Uninstall** only takes an app bundle from an applications folder, and Library entries whose name carries that app's identifier. `dkit` never asks for administrator rights. See [`uninstall/`](crates/core/src/uninstall).
- Symbolic links are never followed or removed, every item is checked again at the moment it is moved, and nothing on your keep list is ever removed.

## AI assistants

With `dkit` on your `PATH`, install the plugin for your assistant:

```sh
claude plugin install deskit --marketplace deskitdev/deskit                       # Claude Code
codex plugin marketplace add deskitdev/deskit && codex plugin add deskit@deskit   # Codex
```

Any other assistant that speaks MCP: add `dkit mcp` as a server. Then ask "what is filling my disk?" or "remove old build folders in ~/code".

An assistant can look, preview, clean and undo. It can only remove what a preview showed you, and it cannot end the 7-day hold: that takes `dkit release`, typed by you.

- [AI assistants (MCP)](docs/mcp.md): setup for each assistant, the tools, the limits
- [Scripts and agents with a shell](docs/automation.md): JSON shapes, exit codes, and an [agent skill](skills/deskit/SKILL.md)
- [`llms.txt`](llms.txt): a map of the docs for AI tools

## Contributing

Bug reports and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first: Deskit removes files, so there are rules about testing it safely. What is done and what comes next is in the [plan](docs/plan.md).

## Author

Made by [Md Obydullah](https://github.com/mdobydullah).

## License

GPL-3.0-or-later. "Deskit" and its logo are not covered by the code license.
