# Disk analyzer

```sh
dkit analyze            # the current folder
dkit analyze ~          # your home folder
dkit analyze /Volumes/Backup
```

An explorer that lists everything in a folder, largest first, with the share of space each entry takes. Open a folder to see inside it and work your way down to whatever is filling the disk.

The folder is listed at once and its sizes fill in while the count runs, so the largest entries rise to the top within moments. You can move around and open folders without waiting for it to finish.

| Key | Action |
|---|---|
| `↑` `↓` or `k` `j` | Move |
| `enter` or `→` | Open the selected folder |
| `←` or `backspace` | Go to the parent folder |
| `f` or `tab` | Switch between folders and the largest files |
| `r` | Count everything again |
| `esc` | Stop a count that is running, keeping what it found. With no count running, quit |
| `q` | Quit |

A size followed by `+` is not final: more may be added to it. That is every unfinished folder while the count runs, and whatever was unfinished if you stopped it. `…` means nothing has been counted there yet.

One count covers the folder you started in and everything below it, so opening any folder inside is immediate. Going above the starting folder starts a new count. The largest-files view belongs to the folder being shown.

Counting uses up to half of the processor's cores, six at most, so the machine stays usable while a large folder is read.

The analyzer only reads your files. It never changes or removes anything. The one file it writes is its own: the [saved result](#a-saved-result) of a one-off report, in Deskit's data folder.

## What clean or purge covers

An entry that a cleanup command knows about carries a mark after its name:

| Mark | Meaning |
|---|---|
| `clean: app-caches` | The cleanup rule `app-caches` covers this entry |
| `clean: xcode-derived-data, off` | A rule covers it, but that rule is off by default and only runs with `--include` |
| `purge: node-modules` | It is a build folder of that kind, with the proof purge asks for |

In the explorer, the line above the keys says what the mark on the highlighted entry means.

**A mark means covered, not "would be removed now".** A rule can be off by default, wait until files are a week old, or skip a cache whose app is running. A build folder is only selected when its project has been idle for 30 days. Your [keep list](keep.md) wins over all of it. The command's own preview is what says what would go:

```sh
dkit clean --dry-run                     # for a `clean:` mark
dkit clean --include <rule> --dry-run    # for one marked `off`
dkit purge <folder> --dry-run            # for a `purge:` mark; the folder that holds the project
```

- The marks come from the same code that plans a clean or a purge: the rules' own paths and exclusions, the limits on [what can never be cleaned](clean.md#what-can-never-be-cleaned), the purge kinds and their proof, and [where purge may go](purge.md#what-purge-never-does). There is no second list.
- Only the entry itself is judged. `~/Library/Caches` has no mark; the folders inside it do.
- Nothing in a protected place is ever marked, and neither is a symbolic link or a build folder in a [synced folder](purge.md#folders-a-cloud-service-keeps-in-sync).
- Marking costs no extra pass over the disk. Each entry of the folder on screen is checked once when the folder is opened, by its path, and only a folder with a build folder's name has its proof looked up.
- [Installers](installers.md) and [uninstall](uninstall.md) are not marked.

## One-off report

```sh
dkit analyze ~/Downloads --plain
dkit analyze . --plain --limit 30    # list more entries (default 15)
dkit analyze . --plain --top-files 20
dkit analyze . --json                # every entry, for scripts
```

With `--json`, a covered entry has `covered_by`: `command` (`clean` or `purge`), `id` (the rule or kind), `name`, and `on_by_default`. Entries nothing covers have no such field. The text report explains the marks under the list whenever it shows one.

### A saved result

A one-off report is saved for 10 minutes, so asking again about the same folder answers at once instead of counting everything a second time. The report then says so under its heading:

```
  From a scan 3 minutes ago. `--fresh` scans again.
```

```sh
dkit analyze ~ --plain --fresh       # count again, whatever is saved
```

A saved result is used only when all of these hold; otherwise the folder is counted again and the new result takes its place:

- It is for the same folder, and less than 10 minutes old.
- It was made with at least as many largest files as `--top-files` asks for.
- Nothing directly inside the folder was added, removed or changed since: the folder's own listing is read again each time, which is quick. A change further down, such as a file added inside a subfolder, is not seen by that check; the 10 minutes are what limit it. Use `--fresh` after changing files yourself.

Every command that moves, deletes or puts back files (`clean`, `purge`, `installers` and `uninstall` when they remove something, `undo` and `release`) forgets every saved result before it starts. The marks are worked out again each time, saved result or not.

The last 8 folders' results are kept, in `analyze.json` in [Deskit's data folder](undo.md#where-things-are-held). A file that cannot be read is replaced, and `dkit remove` deletes it. The interactive explorer always counts afresh and does not use it.

With `--json`, `from_saved` is `true` for a saved result and `scanned_unix` says when the count it comes from started, in seconds since 1970.

## How sizes are measured

- Sizes are the space a file takes on disk, which can differ from its length (sparse and compressed files).
- A file with several hard links is counted once in totals. In the explorer each of its names shows the full size, so rows can add up to slightly more than the folder's total.
- Symbolic links are never followed, so a link to a large folder elsewhere adds nothing.
- Entries that cannot be read, usually for lack of permission, are counted and reported rather than silently skipped.
