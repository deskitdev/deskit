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

## Good to know

- A process's CPU figure is a share of one core, so a program using several cores can show more than 100%.
- Network speed is shown for the busiest connection only. Adding connections together would count VPN traffic twice.
- On macOS the startup disk appears once. The separate system and data volumes macOS creates behind it are folded together.
