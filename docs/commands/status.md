# System status

```sh
dkit status
```

A live dashboard that refreshes every second:

- **CPU**: overall load with a history graph, chip name and core count, and where the machine reports them: how the processor's time divides between programs, the system and idling, the load average, the load on each kind of core (performance and efficiency), a few temperatures and the fan speeds
- **Memory**: RAM and swap in use, and each GPU's load and the memory it is using, where the system gives them
- **Disks**: used and free space per disk, and how much is being read and written
- **Network**: download and upload speed of the busiest connection, with a history graph
- **Battery**, on the top line: charge, whether it is charging, the time the system estimates, cycle count and how much a full charge holds against the design
- **Processes**: the busiest programs

A reading the system does not give is left out. It is never shown as zero, and nothing is estimated in its place: a desktop shows no battery, a machine without readable sensors shows no temperatures, and a Mac shows no fans.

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

The one-off report takes a few tenths of a second. On macOS it leaves out how the processor's time divides between programs, the system and idling: measuring that takes `iostat` a full second, so the one-off report does not start it. The dashboard and `--watch` show it. On Linux the one-off report has it, measured over the same short window as the CPU load. A tool that has not answered within 2 seconds is left out of the report rather than holding it up.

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
- **The first line comes after about 0.2 seconds**, measured over that short window, so its CPU load and network speeds are real figures and not zeros. Every later line covers the interval since the line before. It does not wait for the readings taken by the system's tools: on macOS the first line or two can have `cpu.time` as `null` until `iostat` has measured it.
- **`--watch` needs `--json`.** With `--plain`, or on its own, it is refused with a message saying so: repeating the text report would only scroll the terminal, and the dashboard is the live view for a person.
- `--interval` and `--count` only mean something with `--watch` and are refused without it.

## Battery, temperatures, disk activity, processor, GPU and fans

These are readings, stated as the system gives them. There is no score and no verdict on them.

| Reading | macOS | Linux | Windows |
|---|---|---|---|
| Battery charge, state, time left | `pmset -g batt` | `/sys/class/power_supply` | not read yet |
| Battery cycle count, capacity against design | the battery's entry in `ioreg` | `/sys/class/power_supply` | not read yet |
| Temperatures | the machine's sensors | the kernel's `hwmon` sensors | the system's thermal zones, where it exposes any |
| Disk reading and writing | the disk driver's counters | `/proc/diskstats` | the disk's performance counters |
| Load average | the system's load average (as `sysctl vm.loadavg`) | `/proc/loadavg` | none: Windows keeps no load average |
| Processor time split | `iostat`, over one second; not in the one-off report | `/proc/stat`, between samples | not read |
| Kinds of core | `sysctl hw` for the kinds and counts, the device tree in `ioreg` for which core is which | `/sys/devices/cpu_core` and `cpu_atom` on Intel processors with both kinds | not read |
| GPU load, memory in use, name | the GPU's entry in `ioreg` | the `amdgpu` driver's files under `/sys/class/drm` | not read |
| Fan speeds | not read | the kernel's `hwmon` sensors | not read |

macOS has been run on a real machine (an Apple silicon Mac), and Windows 11 on one x86-64 PC, where the processor, memory, swap, disks, disk activity, network and processes were given and the other readings were absent. On Linux, `status` has been run in Ubuntu 24.04, Fedora 42 and Alpine 3.22 containers on that Mac (arm64): CPU load, time split, load average, memory, swap, disks, network and processes matched what `/proc`, `free`, `df` and `ip` said. A container has no battery, temperature sensors, fans, GPU or disk device of its own, so there those readings were absent, as they should be. The Linux files for them are tested on copies only.

With `--json`:

- **`battery`** is `null` when there is no battery or it cannot be read. Otherwise it has `charge_percent`, `state` (`charging`, `discharging`, `full`, `not_charging` or `unknown`), `on_mains`, `time_to_empty_secs`, `time_to_full_secs`, `cycle_count` and `health_percent`. Any of the last five can be `null`. `health_percent` is what a full charge holds now as a percentage of what it held when new; it moves a little from reading to reading and can be just over 100 on a new battery.
- **`temperatures`** is every sensor the machine reports, each with the `label` the system gives it and `celsius`. It is empty when there are none. The dashboard and the text report show three: the processor's first, then the warmest of the rest, counting sensors named alike (`PMU tdie1`, `PMU tdie2`) as one.
- **`disk_io`** has `read_bytes_per_sec` and `written_bytes_per_sec` across all disks, over the time since the sample before. Each entry of `disks` has the same two under `io`. Either is `null` when the system gives no counters.
- **`cpu.load_average`** has `one`, `five` and `fifteen`: how many processes, on average over the last 1, 5 and 15 minutes, were running or waiting to run. `null` on Windows.
- **`cpu.time`** has `user_percent` (running programs), `system_percent` (the system working on their behalf) and `idle_percent`. `null` where it is not read, in the one-off report on macOS, and with `--watch` on macOS until the first measurement is in. On Linux, niced programs count as user, interrupts as system and waiting for a disk as idle; time a virtual machine's host took for others is in none of the three. On macOS the three are whole numbers from `iostat` and can add up to 99 or 101.
- **`cpu.kinds`** is empty on a machine with one kind of core. Otherwise each kind has `name` (`Performance` or `Efficiency`), `cores` (how many), `core_indexes` (which entries of `cpu.per_core_percent` they are) and `usage_percent` (their average load). `core_indexes` is empty and `usage_percent` is `null` when the system does not say which cores are which, or when what it says does not account for every core exactly once.
- **`gpus`** is every GPU the system says something about, each with `name`, `usage_percent`, `memory_used_bytes` and `memory_total_bytes`, any of them `null`. It is empty when there are none. On a Mac, `memory_used_bytes` is the shared memory taken by the work the GPU is doing at that moment, not everything set aside for it, and `memory_total_bytes` is `null` because the GPU shares the machine's memory. On Linux they are the card's video memory in use and in all.
- **`fans`** is every fan whose speed the system gives, each with the `label` the system gives it and `rpm`. It is empty when there are none, which is always so on macOS and Windows. A fan that has stopped reads 0.

Good to know about these:

- **The battery is read at most every 30 seconds**, however often the dashboard or `--watch` samples. On macOS each reading starts two of the system's own tools, which is too much to do once a second, and the charge does not move faster than that. A plug going in or out can therefore show up to half a minute late.
- **Temperatures are read at most every 5 seconds**, and so are the GPUs and the fans. On macOS each GPU reading starts `ioreg`, which once a second would cost as much again as the rest of a sample. GPU load moves quickly, so the figure is a recent one rather than this second's.
- **On macOS the time split is measured every 5 seconds** while the dashboard or `--watch` runs, each time by `iostat` watching for one second, so it describes the second before it arrived. The one-off report does not start `iostat`, so it has no time split; nothing is left running after it. On Linux it covers exactly the same time as the CPU load beside it, in the one-off report too.
- **Which core is which is read once**, when the dashboard or stream starts. On a Mac with Apple silicon it comes from the cluster each core sits in; a Mac with an Intel processor has one kind of core and shows none.
- **Readings taken by the system's tools never hold up a sample.** Each runs on its own and the sample takes the last one that came in. A tool that does not answer within 5 seconds is stopped, and its reading is left out until one does.
- **Macs do not give fan speeds** to a program without administrator rights, so they are never shown there.
- **Time left is the system's own estimate** and only appears when the system gives one. On Linux most drivers give none; it is not worked out from the power draw.
- **Sensor names are the system's**, and say what they say: `PMU tdie1` on a Mac, `coretemp Package id 0` on Linux. A sensor that answers with a value no working sensor can have (below -50 °C or above 200 °C) is left out.
- **Volumes on the same disk report that disk's activity**, so on a Mac the startup disk's figures are the whole internal disk's. The total counts volumes whose counters agree as one disk.
- **Windows reports no battery, time split, kinds of core, GPU or fans yet.** Temperatures there depend on what the system exposes, which is often nothing without administrator rights.
- **Linux shows a GPU's figures only from the `amdgpu` driver.** Other drivers do not put them in files a program can read, so their GPUs are not listed.
- A Linux machine with two batteries shows the first.
- **Some systems give no processor name**, such as Linux in a virtual machine on an Apple silicon Mac. None is shown then, and `cpu.brand` is empty.
- **In a container**, the processes are the container's own, and the disks are what it has mounted, often with no device whose activity can be read.

## Good to know

- A process's CPU figure is a share of one core, so a program using several cores can show more than 100%.
- Network speed is shown for the busiest connection only. Adding connections together would count VPN traffic twice.
- On macOS the startup disk appears once. The separate system and data volumes macOS creates behind it are folded together.
