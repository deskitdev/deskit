# Disk analyzer

```sh
dkit analyze            # the current folder
dkit analyze ~          # your home folder
dkit analyze /Volumes/Backup
```

An explorer that lists everything in a folder, largest first, with the share of space each entry takes. Open a folder to see inside it and work your way down to whatever is filling the disk.

| Key | Action |
|---|---|
| `↑` `↓` or `k` `j` | Move |
| `enter` or `→` | Open the selected folder |
| `←` or `backspace` | Go to the parent folder |
| `f` or `tab` | Switch between folders and the largest files |
| `r` | Scan the current folder again |
| `esc` | Cancel a scan that is running |
| `q` | Quit |

Large folders are scanned in the background with a running file count. Folders you have already visited open instantly.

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
- A file with several hard links is counted once.
- Symbolic links are never followed, so a link to a large folder elsewhere adds nothing.
- Entries that cannot be read, usually for lack of permission, are counted and reported rather than silently skipped.
