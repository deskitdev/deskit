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
| `esc` | Stop a count that is running, keeping what it found |
| `q` | Quit |

A size followed by `+` is not final: more may be added to it. That is every unfinished folder while the count runs, and whatever was unfinished if you stopped it. `…` means nothing has been counted there yet.

One count covers the folder you started in and everything below it, so opening any folder inside is immediate. Going above the starting folder starts a new count. The largest-files view belongs to the folder being shown.

Counting uses up to half of the processor's cores, six at most, so the machine stays usable while a large folder is read.

The analyzer only reads. It never changes or removes anything.

## One-off report

```sh
dkit analyze ~/Downloads --plain
dkit analyze . --plain --limit 30    # list more entries (default 15)
dkit analyze . --plain --top-files 20
dkit analyze . --json                # every entry, for scripts
```

## How sizes are measured

- Sizes are the space a file takes on disk, which can differ from its length (sparse and compressed files).
- A file with several hard links is counted once in totals. In the explorer each of its names shows the full size, so rows can add up to slightly more than the folder's total.
- Symbolic links are never followed, so a link to a large folder elsewhere adds nothing.
- Entries that cannot be read, usually for lack of permission, are counted and reported rather than silently skipped.
