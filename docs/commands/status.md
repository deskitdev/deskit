# System status

```sh
dkit status
```

A live dashboard that refreshes every second:

- **CPU**: overall load with a history graph, chip name and core count
- **Memory**: RAM and swap in use
- **Disks**: used and free space per disk
- **Network**: download and upload speed of the busiest connection, with a history graph
- **Processes**: the busiest programs

| Key | Action |
|---|---|
| `c` | Sort processes by CPU |
| `m` | Sort processes by memory |
| `q` or `esc` | Quit |

## One-off snapshot

```sh
dkit status --plain          # print once and exit
dkit status --plain --top 10 # list ten processes instead of five
dkit status --json           # the same data for scripts
```

`dkit status` also prints once, without the dashboard, whenever its output is piped or redirected.

## A stream for programs

```sh
dkit status --json --watch                 # one JSON object per line, every 2 seconds
dkit status --json --watch --interval 10   # every 10 seconds
dkit status --json --watch --count 30      # stop after 30 lines
```

With `--watch`, `dkit status --json` keeps going: it prints one snapshot per line, each a complete JSON object with the same fields as the one-off `--json` report, and sends each line as soon as it is taken. It runs until you interrupt it (ctrl-c), until `--count` lines have been printed, or until whatever was reading it stops:

```sh
dkit status --json --watch | head -n 5     # ends quietly after five lines
```

- **`--interval SECONDS`** is the time between lines. The default is 2 seconds. Decimals work (`--interval 0.5`). Anything under 0.2 seconds is refused: CPU load is the change between two readings of the system's counters, and closer together than that the figures would be wrong, not fresher. The longest is a day.
- **The first line comes after about 0.2 seconds**, measured over that short window exactly as the one-off report is, so its CPU load and network speeds are real figures and not zeros. Every later line covers the interval since the line before.
- **`--watch` needs `--json`.** With `--plain`, or on its own, it is refused with a message saying so: repeating the text report would only scroll the terminal, and the dashboard is the live view for a person.
- `--interval` and `--count` only mean something with `--watch` and are refused without it.

## Good to know

- A process's CPU figure is a share of one core, so a program using several cores can show more than 100%.
- Network speed is shown for the busiest connection only. Adding connections together would count VPN traffic twice.
- On macOS the startup disk appears once. The separate system and data volumes macOS creates behind it are folded together.
