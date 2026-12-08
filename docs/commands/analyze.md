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

The analyzer only reads your files. It never changes or removes anything. The only files it writes are its own, in Deskit's data folder: what a one-off report keeps so that [asking again](#asking-again) is quicker.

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

### Asking again

Asking about the same folder again does not always count everything a second time:

| When | What you get | The report says |
|---|---|---|
| Within 10 minutes, with nothing directly inside the folder changed | The [saved result](#a-saved-result), at once | `From a scan 3 minutes ago.` |
| Within 24 hours of the last full count | A [quick rescan](#a-quick-rescan): only the folders that changed are read again | `Read 1,204 of 184,474 folders again; …` |
| With `--fresh`, or when neither of the above applies | A full count of everything | nothing more |

```sh
dkit analyze ~ --plain --fresh       # count everything, whatever is saved
```

Every command that moves, deletes or puts back files (`clean`, `purge`, `installers` and `uninstall` when they remove something, `undo` and `release`) forgets all of it before it starts, so the next report after one is a full count. The marks are worked out again each time, whichever way the sizes were found.

The interactive explorer always counts afresh, and neither uses nor saves any of it.

#### A saved result

A one-off report is saved for 10 minutes, so asking again about the same folder answers at once. The report then says so under its heading:

```
  From a scan 3 minutes ago. `--fresh` scans again.
```

A saved result is used only when all of these hold:

- It is for the same folder, and less than 10 minutes old.
- It was made with at least as many largest files as `--top-files` asks for.
- Nothing directly inside the folder was added, removed or changed since: the folder's own listing is read again each time, which is quick. A change further down, such as a file added inside a subfolder, is not seen by that check; the 10 minutes are what limit it. Use `--fresh` after changing files yourself.

The last 8 folders' results are kept, in `analyze.json` in [Deskit's data folder](undo.md#where-things-are-held). A file that cannot be read is replaced, and `dkit remove` deletes it.

#### A quick rescan

A full count of a large folder saves the folder's tree as well: for each folder inside, its name, how many files it holds directly and their size, and a few of its own details (its file id, when it and its list of entries last changed, its permissions). Asked about the same folder again within 24 hours of that count, `dkit` looks at each folder's details instead of reading every file:

- A folder whose details are what they were, and that had been quiet for a few seconds when it was counted, is taken from the saved tree as it was.
- Every other folder is read again, as a full count would: one where a file was added, removed or renamed, or a folder moved in or out; the folder you asked about, always; one that could not be read; one on another disk; and one where, at the last count, a file had changed later than the folder itself, which is what writing into files in place looks like.
- The 4,096 largest files from the full count are looked at one by one, and the folder of any that changed is read again.

The report then says what it read, under its heading:

```
  Read 1,204 of 184,474 folders again; the rest is from the full count 5 hours
  ago. A file that only grew or shrank in place may be missed. `--fresh` counts
  everything.
```

**What it can miss.** Writing into a file that already exists (a log being added to, a database or disk image being written) changes the file's size but not its folder's details. A quick rescan does not see that, unless the file is among the 4,096 largest or its folder showed writing in place at the last count. A change in what `dkit` is allowed to read, such as a privacy setting on macOS, is not seen either. Both last at most until the next full count: 24 hours after the last one, asking again counts everything, and a chain of quick rescans does not extend that. `--fresh` counts everything now.

Everything else is exact: files and folders added, removed, renamed or moved, hard links, and the largest files. When the saved tree cannot answer for something exactly (a folder it lists is gone although its parent did not change, a file has gained a hard link, or the largest files cannot be worked out exactly from it), `dkit` counts everything instead, and the report is a full count.

A quick rescan is made only on macOS and Linux, for a folder on the same disk as your home folder that held at least 2,000 folders at its full count; a smaller one is counted in full quickly anyway. On Windows, a report that is not a saved one is always a full count.

The trees of the last two folders counted are kept, in `analyze-tree-1.bin` and `analyze-tree-2.bin` in [Deskit's data folder](undo.md#where-things-are-held), at most 64 MB each: about 9 MB for a folder of 184,000 folders. They hold every folder's name, and the names of the largest files. A new count of one of the two folders replaces its tree; a count of another folder replaces the older tree. A tree that is damaged or of another version is not used, and is replaced. `dkit remove` deletes both.

#### In JSON

With `--json`, `from_saved` is `true` for a saved result and `scanned_unix` says when the count it comes from started, in seconds since 1970. A quick rescan adds `rescan`, with `folders_read`, `folders_reused` and `full_scan_unix`: see [automation](../automation.md).

## How sizes are measured

- Sizes are the space a file takes on disk, which can differ from its length (sparse and compressed files).
- A file with several hard links is counted once in totals. In the explorer each of its names shows the full size, so rows can add up to slightly more than the folder's total.
- Symbolic links are never followed, so a link to a large folder elsewhere adds nothing.
- Entries that cannot be read, usually for lack of permission, are counted and reported rather than silently skipped.
