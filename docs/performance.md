# Performance

How long `dkit` takes and how much memory it uses, measured on a real Mac with a full home folder, and how to measure it on yours. Every command here only reads: previews, lists and scans. Nothing was removed.

## The numbers

Measured on 2026-12-08 with `dkit` 0.1.0, on a MacBook Pro with an Apple M4 Pro (14 cores), 24 GB of memory and its internal SSD, running macOS 26.6. The folders are a working developer's own: `~/Workspace` holds 292 GB in 2.1 million files and 184,000 folders, `~/Library` 219 GB in 1.2 million files.

Each command was run three times (twice for the longest) and the middle time is shown. Time is from start to finish; memory is the most the program used at any moment.

| Command | What it did | Time | Memory |
|---|---|---|---|
| `dkit analyze --fresh ~/Workspace` | sized 2.1 million files | 13 s | 19 MB |
| `dkit analyze --fresh ~/Library` | sized 1.2 million files | 9.7 s | 12 MB |
| `dkit analyze ~/Workspace`, asked again | answered from the scan it just made | under 0.01 s | 8 MB |
| `dkit clean --dry-run` | previewed a cleanup of the home folder: 6.0 GB in 216 items | 8.3 s | 13 MB |
| `dkit clean --dry-run --sizes` | also measured every rule that is off: 176 GB found | 33 s | 14 MB |
| `dkit purge --dry-run ~/Workspace ~/Developer` | found 107 build folders, 68 of them idle for 30 days | 16 s | 21 MB |
| `dkit uninstall --list` | listed 68 apps | 0.25 s | 10 MB |
| `dkit installers --dry-run` | looked in Downloads and on the Desktop | 0.01 s | 7 MB |
| `dkit status` | one reading of the whole machine | 1.2 s | 19 MB |

## What sets the pace

- **The disk, not the processor.** A scan asks the system about every file, and past a handful of threads the disk and the system's own bookkeeping decide how fast that goes. `dkit` reads folders on half your cores, at most six: on the Mac above, six threads were as fast as ten or fourteen and left the system far less busy. Of the processor time a scan of 2.1 million files took, under a second was `dkit`'s own; the rest was the system looking files up.
- **Memory stays small.** A scan keeps running totals, the largest files, and the folders it has still to read, never a list of every file: 12 MB for 1.2 million files, 19 MB for 2.1 million.
- **A second look is instant.** `dkit analyze` keeps what it found for a few minutes and answers from it while the folder's top level is unchanged; anything `dkit` moves or puts back forgets it. `--fresh` scans again.
- **The first scan after a restart is slower.** The system keeps folder listings in memory once read, and the numbers above were taken with them there.
- **`status` waits about a second on macOS**, because processor load is measured as the change between two readings, not at one instant.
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
