# Working on Deskit

Guidance for AI coding agents, and a fair summary for human contributors too.

Deskit is a cross-platform system toolkit in Rust: cleanup, disk analysis and system monitoring. The command-line binary is `dkit`. User documentation is in [`docs/`](docs/README.md).

## Commands

```sh
cargo build
cargo test                 # must pass before you call a change done
cargo clippy --all-targets # must be clean
cargo fmt
cargo test -p deskit preview -- --ignored --nocapture   # print the interactive screens as text
```

Run the binary with `cargo run -p deskit -- <args>` or `./target/debug/dkit <args>`.

## Safety rules

This program moves and deletes files on real machines. These rules are not negotiable.

1. **Never run a real clean against a real home folder.** The same goes for any later command that removes files, such as a purge of project build folders: never against real folders without telling the owner first and getting a go-ahead. `dkit clean --dry-run` is safe anywhere. For `clean --yes`, `undo` and `release`, point `HOME` and `TMPDIR` at a scratch folder holding fake files:

   ```sh
   HOME=/path/to/fakehome TMPDIR=/path/to/fakehome/tmp ./target/debug/dkit clean --yes
   ```

2. **Do not weaken [`guard.rs`](crates/core/src/clean/guard.rs) to make a rule work.** The guard decides what can never be cleaned, and no rule may override it. A new exception is a design decision: keep it as narrow as possible, and add tests both for what it allows and for the near misses that must stay refused.

3. **Tests never touch the real system.** Filesystem tests use `tempfile` and a hand-built `Env`. End-to-end tests run the binary with `HOME` set to a temp folder. No test may resolve a rule against the actual home folder.

4. **Purge has its own limits, in [`purge/`](crates/core/src/purge), and they are held to the same standard as the guard.** Purge works under Documents and Desktop, where clean may never go, so it only takes a folder with a known name that still has proof a tool made it. Never add a kind that a name alone can match, and test the near misses. Purge never enters, measures or takes from a folder a cloud service keeps in sync ([`cloud.rs`](crates/core/src/cloud.rs)): moving something out of one deletes it on the person's other devices. That check has no override and must not gain one without the owner deciding it.

5. **Uninstall has its own limits too, in [`uninstall/`](crates/core/src/uninstall).** It reaches app bundles and the Library folders clean is barred from, so it takes only a bundle from an applications folder and entries whose name carries that app's bundle identifier. A display name is never enough to remove something. Several apps in one run are each planned and checked alone ([`plan_several`](crates/core/src/uninstall/mod.rs)), with every other app still counted as installed: removing two together must never let either take more than it could by itself. An app whose one obstacle is that its bundle belongs to another account is marked `needs_admin` and stays blocked; a caller may plan it with `Owner::Any`, but [`execute`](crates/core/src/uninstall/mod.rs) refuses any bundle that is not the person's at the moment it moves it, whatever the plan said, and must keep doing so. Never run it against the machine's real apps: set `DESKIT_APPLICATIONS_DIR` to a folder of fake bundles, alongside a fake `HOME`.

6. **Installers has its own limits too, in [`installers/`](crates/core/src/installers).** It works in Downloads and Desktop, where clean may never go, so it takes only an ordinary file at the top of one of those two folders whose name ends like a known kind of installer and whose content proves it is one. Never add a kind that a name alone can match, or one whose content cannot be told from something a person keeps (`.exe`, `.zip`, `.iso`). Check each signature against a real file of that type, and test the near misses. Installers are always held: it has no way to free one at once, and must not gain one. A Desktop or Downloads folder that a cloud service keeps in sync is not listed at all, for the same reason as in purge and by the same check.

7. **The MCP server must not gain a way to make a removal final.** In [`mcp/tools.rs`](crates/cli/src/mcp/tools.rs): no release tool, no way to skip holding, no way to shorten the keep list, and removing only by a token from a preview. A test enforces the first three; keep it passing rather than editing it. The same test keeps out any tool that updates or removes Deskit itself, and nothing there may edit the saved purge folders.

8. **Cleanup rules, purge kinds and installer kinds come from first-hand observation.** Do not copy code or rule lists from other cleanup tools. Describe where you verified a location in the pull request.

9. **Ask before every commit or pull request,** and add no AI attribution to either. Commit messages are short: a Conventional Commits subject, and a few terse bullets only when the reason is not obvious from the diff.

10. **`update` and `remove` act on the program that is running.** Never run either with the `dkit` in `target/` or with one that is installed. Copy the binary into a scratch folder and run that copy, with a fake `HOME` and `TMPDIR`, and for `update` with `DESKIT_DOWNLOAD_BASE` pointing at a folder of release files made for the purpose. Tests do the same.

11. **Nothing but [`update/`](crates/core/src/update) uses the network,** and only when `dkit update` is typed. No command may look for updates by itself, no test may download anything, and no HTTP or TLS crate is to be added: the download is the system's `curl`, run by its full path. A download that cannot be checked against its published checksum is refused, never only warned about.

12. **Remove has its own limits, in [`remove/`](crates/core/src/remove).** It is the one command that deletes without holding first, because holding is what it deletes. It takes only entries it can name, directly inside Deskit's data folder, never through a link, and the program only when it stands on its own. A new file of Deskit's own is named by the code that writes it and added to `owned()` there, not spelled a second time.

13. **A rule for recognising a synced folder, in [`cloud.rs`](crates/core/src/cloud.rs), rests on something seen or documented,** and says which next to it. When it cannot be decided whether a folder is synced, it counts as synced. Never list the contents of a real cloud folder, Documents, Desktop or Downloads to find out: build the case as a fake tree under a temp home.

## Layout

```
crates/core          deskit-core: all logic. No UI, no printing.
├── rules/*.toml     cleanup rules, one file per OS
└── src/
    ├── env.rs       Env: home, known locations, the keep list as loaded
    ├── error.rs     Error: what core returns, with messages a user can act on
    ├── format.rs    sizes as text, counted in 1000s or 1024s as the system's file manager does
    ├── cloud.rs     which folders a cloud service keeps in sync; purge and installers leave them
    ├── install.rs   how this copy of dkit got here: on its own, Homebrew, cargo, a build
    ├── status.rs    system monitoring: snapshots, sampling, temperatures, disk activity
    ├── status/
    │   ├── battery.rs   the battery, from pmset and ioreg (macOS) or /sys (Linux)
    │   ├── cpu.rs       load average, time split (iostat or /proc/stat), kinds of core
    │   ├── gpu.rs       GPU load and memory, from ioreg (macOS) or amdgpu's files (Linux)
    │   ├── fans.rs      fan speeds from hwmon (Linux); none on macOS
    │   └── fixtures/    what this Mac's tools printed, for the parsers' tests
    ├── program.rs   runs one of the system's own tools, with a time limit; starts one at a time (see below)
    ├── plist.rs     reads property lists through plutil
    ├── doctor/      a read-only report of things worth knowing
    │   ├── mod.rs       run(): the report; disk space and log size
    │   ├── launch.rs    startup items whose program is gone (macOS)
    │   ├── prefs.rs     settings files that do not parse (macOS)
    │   └── system.rs    what tmutil and diskutil say (macOS)
    ├── analyze/     disk usage (read-only)
    │   ├── mod.rs       scan(): one report when the whole walk is done
    │   ├── live.rs      Live: a scan readable while it runs, for the explorer
    │   ├── marks.rs     Marker: which entries a cleanup rule or purge kind covers
    │   ├── saved.rs     scan_or_saved(), a one-off report's answer: the last result for a folder, used for 10 minutes
    │   │                while its top is unchanged; else, within QUICK_FOR (24 hours) of the folder's last full
    │   │                count, a quick rescan from its tree (`Rescan` says so); else a full count. `--fresh`
    │   │                counts in full. Forgotten, trees too, by every move, undo and release
    │   └── tree/        the folder tree a scan saves, full or quick (Unix, the home folder's disk, 2,000 folders
    │                    or more; a quick rescan's keeps its full count's time):
    │                    every folder's own figures and stamp, the largest files; two slots of at most 64 MB,
    │                    forgotten with the saved results. format.rs the bytes; sink.rs and taking.rs write it
    │                    as the scan runs; file.rs and load.rs read it back, checked whole or not at all;
    │                    quick.rs the quick rescan: a folder whose stamp is unchanged and was settled is
    │                    taken from the tree, every other one read; a full count whenever the tree cannot
    │                    answer exactly. It cannot see a file that only grew or shrank in place, outside
    │                    the largest saved and the folders seen written in place: the report says so
    ├── fsutil/      size measuring shared by analyze, clean and purge
    │   ├── mod.rs       measure(): a file or folder's size, files and newest change; measure_many(): several
    │   │                in one walk, as clean and purge measure what they found
    │   ├── entries.rs   Reader: the one way a folder's entries are read for sizes, by measure and
    │   │                analyze alike: deskit-bulk on macOS, std elsewhere and for a folder it
    │   │                cannot answer for; never follows a link, not even a folder that became one
    │   ├── walk.rs      walk(): the one folder walker, on a few threads, in no order; nothing held but the folders still to read
    │   ├── stamp.rs     a folder's stamp: its file id, both times and mode, to tell later whether it changed (Unix)
    │   └── test_tree.rs a made-up tree with every kind of entry, for tests that read it each way and compare
    ├── held/        shared by every command that removes files
    │   ├── mod.rs       the checked move, hold policy, undo
    │   ├── store.rs     held runs, history, release
    │   ├── delete.rs    deleting from holding: frees what it can, names what refuses
    │   └── keep.rs      the user's keep list file
    ├── clean/       caches and logs in known places
    │   ├── mod.rs       plan(): what a clean would do (rules that are off found, measured only when
    │   │                asked); measure_rule(): one rule, when the list asks; Coverage: whether a
    │   │                rule covers a path
    │   ├── notes/       what clean leaves to other tools: a closed list of fixed places (places.rs),
    │   │                measured on a thread of their own; read-only, never in a plan or a total
    │   ├── passes.rs    the planner's three passes: resolve (every check that needs no size), measure
    │   │                (all that is left, in one walk), decide (overlaps, age limits, running apps)
    │   ├── rules.rs     rule format and parsing
    │   ├── pattern.rs   rule path patterns
    │   ├── guard.rs     what can never be cleaned
    │   └── execute.rs   execute(): the guard applied to the shared move
    ├── purge/       build folders inside projects
    │   ├── mod.rs       plan() and execute(); the folders found are measured together, in one walk
    │   ├── kinds.rs     the folder kinds and the proof each needs
    │   ├── location.rs  where a build folder may be
    │   └── saved.rs     the folders saved for a purge that names none
    ├── installers/  installer files in Downloads and Desktop
    │   ├── mod.rs       plan() and execute(); always held
    │   ├── kinds.rs     the file kinds and the content each must show
    │   └── location.rs  where an installer file may be
    ├── uninstall/   an app with what it left behind (macOS)
    │   └── mod.rs       list(), plan(), plan_several() (and plan_for(), plan_several_for() with an
    │                    owner policy), location(), execute()
    ├── update/      a newer dkit: the only code that uses the network
    │   ├── mod.rs       fetch(): download, checksum, unpack, try; replace(): the rename
    │   └── version.rs   which of two versions is the newer
    └── remove/      Deskit itself: its own files and, where it is ours, the program
        └── mod.rs       plan() and execute(): only entries it can name
crates/bulk          deskit-bulk: one folder's entries with each file's size on disk, modified time,
                     links, device and file id, from macOS's getattrlistbulk in a few calls rather
                     than one lstat per file, handed over a checked 64 KiB buffer at a time (an error
                     says how many were handed over, so a caller never reads a folder twice);
                     elsewhere it says Unsupported. It holds the repo's one `unsafe` function,
                     `sys::bulk`, and so denies `unsafe_code` (allowed on that function alone)
                     where every other crate forbids it
crates/cli           deskit: the dkit binary
├── src/
│   ├── main.rs      arguments, dispatch, JSON shapes
│   ├── debug.rs     the `--debug` logger: stderr, or a file while a screen is open
│   ├── mcp/         `dkit mcp`: the server for AI assistants and its tools
│   ├── plain/       one-shot text reports
│   └── tui/         interactive screens
└── tests/cli.rs     end-to-end: the real binary against a throwaway home
skills/deskit        SKILL.md: instructions for agents driving dkit from a shell
.claude-plugin       Claude Code plugin and its listing: registers `dkit mcp`, ships the skill above
.codex-plugin        the same for Codex, listed in .agents/plugins/marketplace.json
gemini-extension.json  the same for Gemini CLI
assets               logo.svg, shown in the README
llms.txt             map of the docs for AI tools, and how an agent installs Deskit
install.sh           installs the latest release for one user (macOS, Linux)
CONTRIBUTING.md      for people sending changes: setup, safe testing, what a pull request needs
.github/workflows    ci.yml: checks every push to main and every pull request on Linux, Windows
                     and macOS, and builds the release's other targets; release.yml: builds and
                     publishes on a v* tag
```

## Conventions

- **`unsafe` is in one function, `sys::bulk` in `crates/bulk`, and nowhere else.** A second `unsafe`, or another system call through `libc`, is the owner's decision, not a change to make.
- **Core returns data and never prints.** New features go into `crates/core` first, then get a thin layer in the CLI.
- **Core explains itself with `log::debug!`, which costs nothing until `--debug` is given.** A line is for a bug report: what was considered, and why a thing was skipped, refused or moved. One per decision, not one per file looked at. The CLI's own logger in `debug.rs` is the only place that writes them out.
- **A command that removes files gets its own folder in core** with its own limits, and moves things only through `held::execute_checked`. It never deletes in place.
- **Every result type derives `Serialize`**, and every command supports `--json`.
- **Rendering is pure.** Text reports return a `String`; interactive screens draw from state. Both are tested without a terminal (`Style::plain()`, ratatui's `TestBackend`).
- **A reading the system does not give is absent.** In `status`, an optional field is `None` or an empty list, never zero and never worked out from other figures. Report what the system states and pass no verdict on it.
- **Anything that starts a system program is not done per sample.** The dashboard samples every second; such a reading is kept and refreshed at a slow pace, with the reason for the pace next to it. A new one runs on its own thread (`Background` in `status.rs`), so a slow tool never holds up a sample.
- **What analyze marks comes from the commands themselves.** `analyze::Marker` asks `clean::Coverage` and `purge::covering`, which are built from the planner's own patterns, guard, kinds and proof. Never give it a list of its own, and never word a mark as a promise that something would be removed.
- **Environment and time are passed in.** Use `Env` instead of reading the home folder directly, and take `now: SystemTime` wherever age matters, so behaviour is testable.
- **Anything that changes files needs a go-ahead** outside a terminal (`--yes`), supports a preview, and reports exactly what it left alone and why.
- **Errors** use `thiserror` in core with messages a user can act on, and `anyhow` in the CLI.
- **User-facing text is plain and specific.** Say what happened. No alarm, no exaggeration.
- **Text output fits the terminal width.** Tests check line widths; shorten long paths with `squeeze`.
- **The top-level help lists only what a person types.** `mcp` is hidden from its commands and explained in the closing note. The examples under it are checked by a test against commands and options that exist; keep them true.
- **Comments explain why**, not what the code does.

## Adding a cleanup rule

1. Add it to the right file in `crates/core/rules/`. Every rule needs a `recovery` value stating what removal costs the user.
2. Only `recovery = "automatic"` rules may be on by default. Anything with a cost (`download`, `slow`, `never`) must have `default = false`; a test enforces this.
3. If the app may be running while its files are removed, set `idle_minutes`.
   If the owning tool has its own command that removes less and keeps what is in use, name it in `own_cleanup` (verified in the tool's `--help`); Deskit only shows it.
4. Check it with `dkit clean --rules` and `dkit clean --dry-run`.
5. If the guard refuses the location, stop and reconsider rather than loosening the guard.

## Things that have gone wrong before

- **Dependency APIs are newer than you may assume.** In `sysinfo` 0.40, constructors and getters such as `System::name()` return `Result`, and per-core load is `Cpu::usage()`. In `ratatui` 0.30, use `ratatui::init()` / `restore()` and `row_highlight_style`; crossterm is re-exported as `ratatui::crossterm`. Read the source under `~/.cargo/registry/src/` rather than guessing.
- **`cargo fmt` reflows code**, so a scripted search-and-replace can silently miss. Confirm that scripted edits landed.
- **A folder's modified time is not the age of its contents.** `fsutil::measure` reports the newest file inside.
- **Raw terminal captures split words**, because only changed cells are redrawn. Assert on `TestBackend` output instead.
- **A pseudo-terminal from `script` starts at size 0×0.** Set one first: `script -q out sh -c "stty rows 30 cols 110; exec dkit status"`.
- **Sensors answer when they have nothing to say.** On a Mac, switched-off temperature sensors report about -9199 °C, and every volume of one disk reports that disk's read and write counters. `status.rs` filters the first and counts the second once.
- **A tool's first figures are not always now.** `iostat` prints the time since startup on its first line; only a later line is a measurement. In the device tree a processor's entry name (`cpu10@200`) is not its number: `logical-cpu-id` is. A Mac GPU's `Alloc system memory` counts everything set aside for it; `In use system memory` only what running work holds. Check which one a figure is by loading the machine and watching.
- **A `mut`, import or variable needed on one system only breaks the others,** since CI builds Linux, Windows and macOS with warnings as errors. Prefer `cfg!(...)` in an `if`, which compiles every branch everywhere, to a `#[cfg(...)]` block.
- **macOS**: `~/.Trash` cannot be read without Full Disk Access, and `/` and `/System/Volumes/Data` are the same disk.
- **On macOS, std's pipes are not close-on-exec at once.** `Command` makes a child's pipes and marks them close-on-exec a moment later, so a program started by another thread in between inherits the first one's pipe, and the first one's reader waits until that unrelated program ends (`ioreg` held up a second by `iostat`). `program.rs` starts one program at a time; keep it that way.
- **A folder's times do not move when a file in it is written in place.** Only adding, removing or renaming an entry does; appending to a log leaves the folder's modified and changed times as they were (seen on APFS). A quick rescan cannot see such a write, which is why it re-reads folders that showed one, checks the largest files one by one, and says what it may miss.
- **`getattrlistbulk` with `FSOPT_RETURN_REALDEV` gives another device id than `lstat`** for a file on the sealed system volume (`/usr/bin`: the volume's own, where `lstat` gives the volume group's). The hard-link set and the trees key on what `lstat` gives, so `crates/bulk` asks with no options; do not add that one.
- **A fixed far-future `now` in tests is overtaken by real times.** Files a test makes carry the real ctime, which cannot be set; a constant such as `1_800_000_000` passes it on 2027-01-15, after which nothing would count as settled. Where real file times meet `now`, pass the real time plus an offset.

## Before you finish

1. `cargo fmt`, `cargo clippy --all-targets`, `cargo test`.
2. Run the command you changed, against a fake home if it changes files.
3. Update the matching page in `docs/commands/` when behaviour a user sees has changed. Options every command takes are described in `docs/README.md`. A new command gets a page there, a row in `docs/README.md` and a line in `llms.txt`. If it changes what an agent should do, update `skills/deskit/SKILL.md` and the MCP tools too. The plugins for assistants (`.claude-plugin/`, `.codex-plugin/`, `gemini-extension.json`) carry both by reference, so they change only when the server's command, the skill's location or the version does. Their `version` must equal the one in `Cargo.toml`; a test checks.
4. Platforms: macOS has been exercised on a real machine, and Windows 11 against a test home folder. Say which platforms you tested.
