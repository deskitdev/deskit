# Performance

How long `dkit` takes and how much memory it uses, measured on a real Mac with a full home folder, and how to measure it on yours. Every command here only reads: previews, lists and scans. Nothing was removed.

## The numbers

Measured on 2026-12-08 with `dkit` 0.1.1, not yet released at the time, on a MacBook Pro with an Apple M4 Pro (14 cores), 24 GB of memory and its internal SSD, running macOS 26.6. The folders are a working developer's own: `~/Workspace` holds 299 GB in 2.2 million files and 184,000 folders, `~/Library` 222 GB in 1.2 million files.

Each command was run three times and the middle time is shown, with the middle of the three memory figures. The quick rescan was run once, since it needs the last count to be more than 10 minutes old. Time is from start to finish; memory is the most the program used at any moment.

| Command | What it did | Time | Memory |
|---|---|---|---|
| `dkit analyze --fresh ~/Workspace` | sized 2.2 million files | 9.6 s | 22 MB |
| `dkit analyze --fresh ~/Library` | sized 1.2 million files | 7.2 s | 15 MB |
| `dkit analyze ~/Workspace`, asked again at once | answered from the scan it just made | under 0.01 s | 9 MB |
| `dkit analyze ~/Workspace`, asked again 10 minutes later | a quick rescan: read 3,838 of the 184,483 folders again, took the rest from the full count | 1.0 s | 38 MB |
| `dkit clean --dry-run` | previewed a cleanup of the home folder: 6.6 GB in 218 items | 3.9 s | 15 MB |
| `dkit clean --dry-run --sizes` | also measured every rule that is off: 179 GB found | 18 s | 16 MB |
| `dkit purge --dry-run ~/Workspace ~/Developer` | found 107 build folders, 68 of them idle for 30 days | 10 s | 23 MB |
| `dkit uninstall --list` | listed 68 apps | 0.28 s | 10 MB |
| `dkit installers --dry-run` | looked in Downloads and on the Desktop | under 0.01 s | 7 MB |
| `dkit status` | one reading of the whole machine, without the processor's time split on macOS | 0.38 s | 14 MB |

## What sets the pace

- **The disk, not the processor.** A scan needs the size of every file, and past a handful of threads the disk and the system's own bookkeeping decide how fast that goes. On macOS `dkit` reads each folder's entries together with their sizes in a few calls (`getattrlistbulk`), rather than asking about each file in turn; on other systems, and for a folder the system cannot answer for that way, it asks about each file. `dkit` reads folders on half your cores, at most six: on the Mac above, six threads were as fast as ten or fourteen and left the system far less busy. Of the 16 seconds of processor time a scan of 2.2 million files took, under half a second was `dkit`'s own; the rest was the system looking files up.
- **Everything found is measured in one go.** A clean preview first finds what each rule covers and makes every check that needs no size, then measures all of it together on the same threads; a purge measures the build folders it found the same way once its search is done. With that and the reading in a few calls above, both new in 0.1.1, the clean preview on the Mac above went from 8.3 s with 0.1.0 to 3.9 s, and the purge from 16 s to 10 s.
- **Memory stays small.** A scan keeps running totals, the largest files, and the folders it has still to read, never a list of every file: 15 MB for 1.2 million files, 22 MB for 2.2 million. On macOS each reading thread also holds one 64 KiB buffer of entries, handed on before the next is read, so a folder of a great many entries costs no more than a small one. The folder tree a full scan saves for a quick rescan is written out as the scan goes, never held whole: about 9 MB on disk for the 184,000 folders above. A quick rescan holds the saved folders' records while it works, so it uses more memory than a full count: 38 MB here.
- **Asking again is quick.** Within 10 minutes, and with nothing directly inside the folder changed, `dkit analyze` answers from the result it saved. Within 24 hours of the last full count it makes a [quick rescan](commands/analyze.md#a-quick-rescan): it looks at each folder's own details, one call per folder, and reads again only the folders that changed. That can miss a file that only grew or shrank in place, and the report says so. Anything `dkit` moves or puts back forgets both, and `--fresh` counts everything.
- **The first scan after a restart is slower.** The system keeps folder listings in memory once read, and the numbers above were taken with them there. So is a quick rescan, which looks at every folder: measured the same day, 0.69 to 1.0 s with the listings in memory, and 2.6 to 4.6 s after other heavy work on the disk (large scans, a build) had pushed them out.
- **`status` waits a fifth of a second**, because processor load is measured as the change between two readings, not at one instant. On macOS the one-off report leaves out how the processor's time divides between programs, the system and idling, which takes a full second to measure; the dashboard and `--watch` show it.
- **Folders the system keeps to itself are counted, not read.** macOS refuses to list some folders under `~/Library` even to their owner (142 on the Mac above). `dkit analyze` says how many could not be read, and the sizes around them are then a lower bound.

## Measure it on your machine

Every command below only reads. On macOS, `/usr/bin/time -l` prints the time and the most memory used (`maximum resident set size`, in bytes); on Linux use `/usr/bin/time -v` and read `Maximum resident set size`, in kilobytes.

```sh
/usr/bin/time -l dkit analyze --json --fresh ~/Library > /dev/null
/usr/bin/time -l dkit clean --dry-run --json > /dev/null
/usr/bin/time -l dkit purge --dry-run --json ~/Projects > /dev/null
```

`--json` and `> /dev/null` keep the full-screen view closed and the terminal's own drawing out of the time. Run each two or three times and take the middle one. Never time a command without `--dry-run`: the point is to measure, not to clean.

Your numbers depend on your disk, how many files you have (their count matters more than their size), and what else the machine is doing. If `dkit` is much slower than this on a similar machine, run the same command with `--debug 2> debug.txt` and open an issue with the timings: the log shows what was looked at and how long its steps took. It names files and folders, so read it before you attach it.
