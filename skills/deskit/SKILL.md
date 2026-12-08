---
name: deskit
description: Use the Deskit command-line tool (`dkit`) to see what is using a computer's disk, free space safely, clean build folders out of old projects, uninstall an app with its leftovers, check why a machine is slow, and undo a cleanup. Use it when someone says their disk is full, asks what is taking up space, wants caches or node_modules cleared, asks what a past cleanup removed, or wants a folder protected from cleaning. Works on macOS, Windows and Linux. Read this before running any `dkit` command that removes files.
---

# Deskit

`dkit` cleans a person's own computer. Some of its commands remove files. Your part is to look, show the person what would change in plain terms, and act only on what they agreed to.

If this session has Deskit's MCP tools (`clean_preview`, `purge_preview`, `undo` and others), use those instead of the shell: they enforce the preview step for you. This skill is for driving `dkit` from a shell.

Check it is installed with `dkit --version`. If it is not, say so and stop; do not install it unasked.

## The one rule

**Preview, show, get a yes, then remove.**

1. Run the preview (`--dry-run`). It changes nothing.
2. Tell the person the total, the largest groups, and what each costs to get back.
3. Wait for them to agree to that preview. A question such as "why is my disk full?" is not agreement.
4. Run the command with `--yes`.

Agreement covers what the preview showed. If they want only part of it, narrow the command and preview again before removing.

## Never

- **Never pass `--release`, and never run `dkit release`,** unless the person asks in their own words for the space to be freed for good. Both delete permanently and end undo.
- **Never run `dkit keep remove`** unless the person asks. It removes a protection they set.
- **Never remove with `rm`, `find -delete` or similar** what `dkit` skipped or refused. A refusal is the tool's answer; report it.
- **Never take build folders or installers out of a folder a cloud service keeps in sync** (iCloud Drive, Dropbox, OneDrive and the like) by any other means, after `dkit` has left it alone. Removing a file there deletes it on the person's other devices too. Say what `dkit` reported and stop.
- **Never set a different `HOME`** or point `dkit` at another user's files.
- **Never run `sudo dkit`.** It works on the person's own files and does not need it.

## Commands that only read

Safe to run without asking. Add `--json` to any of them and read the fields rather than the text layout.

| To find out | Run |
|---|---|
| What is using the disk | `dkit analyze <folder> --json`, then again on a large entry |
| What a clean would remove | `dkit clean --dry-run --json` |
| What a purge would remove | `dkit purge <folder> --dry-run --json` |
| Which finished installers could go | `dkit installers --dry-run --json` |
| Which apps are installed | `dkit uninstall --list --json` (macOS) |
| What removing an app would take | `dkit uninstall <app> --dry-run --json` (macOS) |
| Why the machine is slow | `dkit status --json` |
| How load changes over a while | `dkit status --json --watch --count <n> --interval <seconds>` |
| Whether anything is worth a look | `dkit doctor --json` |
| What past cleanups removed | `dkit history --json`, then `dkit history <run-id> --json` |
| What is protected | `dkit keep --json` |
| What the rules cover | `dkit clean --rules --json`, `dkit purge --kinds --json`, `dkit installers --kinds --json` |

Without `--json` or `--plain`, some commands open a full-screen view when run in a terminal. Always pass one of the two.

`dkit status --json --watch` prints one JSON object per line, each with the same fields as `dkit status --json`, every 2 seconds unless `--interval` says otherwise. Always give it `--count`: without one it runs until it is stopped, and you would wait on it for good. `--watch` needs `--json`.

`dkit status --json` leaves out what the system does not report: `battery` is `null` on a machine without one (and on Windows for now), `disk_io`, `cpu.load_average` and `cpu.time` can be `null` (`cpu.time` always is in a single `dkit status --json` on macOS, where measuring it takes a second; `--watch` has it once its first one-second measurement is in), and `temperatures`, `gpus`, `fans` and `cpu.kinds` can be empty (`fans` always is on macOS). Say the reading is not available; never report it as zero. These are readings, so pass them on as they are and do not grade the machine's health from them. Sensor names in `temperatures` are the system's own.

`dkit analyze --json` marks an entry that a cleanup command covers with `covered_by`: `command` is `clean` or `purge`, `id` is the rule or kind, and `on_by_default` is `false` for a cleanup rule that only runs when named. A mark is a pointer, not a result. It does not mean the entry would be removed: follow it with the matching preview and go by what that lists.

- `"command": "clean"`: `dkit clean --dry-run --json`. When `on_by_default` is `false`, the rule costs something to get back; say so, and preview it with `--include <id>` only if the person wants it.
- `"command": "purge"`: `dkit purge <folder> --dry-run --json`, on the folder that holds the project.

An entry with no mark is not covered. Do not remove it yourself.

`dkit analyze --json` may answer from a saved result up to 10 minutes old: then `from_saved` is `true` and `scanned_unix` says when it was counted. Asked again within 24 hours of the folder's last full count, it may be a quick rescan instead: it reads again only the folders that changed, and has a `rescan` object (`folders_read`, `folders_reused`, `full_scan_unix`). A quick rescan can miss a file that only grew or shrank in place, such as a log or a disk image being written; when you report its sizes, say they come partly from the full count, and use `--fresh` when exact sizes of such files matter. Clean, purge, installers, uninstall, undo and release drop saved results by themselves. If files were changed some other way since, add `--fresh`.

`dkit doctor` reports and fixes nothing. Each check has a `state`: `ok`, `note` or `unknown`. Pass a `note` on with its `advice` and let the person act on it; do not carry the advice out yourself, for example by deleting a startup item's file. `unknown` means the check could not be made, not that something is wrong. On Linux and Windows only the disk space check exists.

## Freeing space

Start from what the person needs. If `dkit status --json` shows plenty of free space, say that cleaning is not needed. If they need a set amount, propose the smallest steps that reach it.

**Clean** covers app caches and logs in known places.

```sh
dkit clean --dry-run --json
dkit clean --yes --json
```

- Each group has a `recovery` cost: `automatic` (rebuilds itself), `download` (fetched again, takes time and bandwidth), `slow` (rebuilt slowly), `never` (gone for good).
- Only `automatic` rules are on by default. Others appear with `"selected": false`. Offer them with their cost; add one only if the person says so, with `--include <rule-id>`. Leave one out with `--skip <rule-id>`.
- Rules that are off by default are found but not measured: their `bytes` are `null` and `measured` is `false`. Never report those as 0. To size them, preview again with `--include <rule-id>` for the ones the person cares about, or with `--sizes` for all of them, which can take minutes.
- Some rules carry `own_cleanup`, the tool's own command that keeps what is still in use (`uv cache prune`, `brew cleanup`). Mention it as the gentler choice, for the person to run. `brew cleanup` also removes old versions of installed formulae; say so.
- `--all` and `--sizes` are for a preview only. With `--yes` and no `--dry-run` they are refused, so leave them off the command that removes.
- `notes` is space clean leaves to other tools: a virtual machine's disk, old toolchains, settings of old IDE versions. It is not in the total and no `dkit` command removes it. Never offer to remove these yourself; tell the person what each is and give them its `command` or `place`.

**Purge** covers build and dependency folders inside projects: `node_modules`, `target`, `.venv` and others.

```sh
dkit purge <folder> --dry-run --json
dkit purge <folder> --yes --json
```

- Name the folder to look in. It must be inside the home folder.
- With no folder, `dkit purge` looks in the folders the person saved with `dkit purge folders`, or in the current folder when none are saved. The preview says which: `looked_in` is `saved`, `named` or `here`, and `roots` lists the folders. Read both before going on, and tell the person where it looked. `dkit purge folders --json` shows the saved list.
- Only projects with no activity for 30 days are selected. `--min-age <days>` changes that; `--min-age 0` selects everything found. Do not lower it unless the person asks.
- Say which projects are affected. After a purge they must install or build again before working on those projects.
- To purge only some projects, pass those project folders as the paths.
- A folder a cloud service keeps in sync is never looked in. It appears in `skipped` with `synced_by` naming the service, and naming one as the folder fails with the reason. Tell the person their projects there were left alone and why; there is no option to change it.

**Installers** covers installer files the person has finished with: `.dmg`, `.pkg`, `.deb`, `.rpm` and `.msi` files at the top of their Downloads and Desktop folders.

```sh
dkit installers --dry-run --json
dkit installers --yes --json
```

- It takes no folder. It never looks below the top of those two folders, and it only takes a file whose content proves what it is.
- Only installers that arrived at least 7 days ago are selected. `--min-age <days>` changes that. Do not lower it unless the person asks: a recent installer may not have been run yet.
- Name the files in the preview. Whether an installer was actually run cannot be known, so the person decides.
- Everything it removes is held for 7 days. It has no way to delete at once.
- A Desktop or Downloads folder that a cloud service keeps in sync is not looked in: it is in `skipped` with `synced_by`, and missing from `folders`. With iCloud's "Desktop & Documents Folders" on, that is the Desktop. Say so if the person expected files from there.
- On macOS the system may ask the person to let the terminal read Downloads or Desktop. If a folder is under `unreadable`, say so; do not try another way in.

**Uninstall** removes an app with the settings, data and caches filed under its identifier. macOS only.

```sh
dkit uninstall --list --json
dkit uninstall <app> --dry-run --json
dkit uninstall <app> --yes --json
dkit uninstall <app> <app> --dry-run --json   # several: one preview, one run
```

- Name the app as the list shows it, or by its `bundle_id` if two apps share a name.
- Say plainly that the person's settings and data in that app go with it. They are held for 7 days, so `dkit undo` brings the app and its data back together.
- An app with `blocked` set cannot be removed: it is part of macOS, it is running, or it needs an administrator. Report the reason. Do not quit the app for them, and never reach for `sudo` or `rm`.
- Items with `"matched": "name"` are only shown. Do not remove them yourself; tell the person where they are.
- Several apps can be named in one command. The preview then lists each under `apps`, with totals for all of them; with one app there is no `apps` field. It is all or none: if any app named cannot be found, matches more than one app or is `blocked`, `--yes` fails, says which, and removes nothing. Report that, and run it again without that app only if the person agrees to the shorter list. All of them make one run, so one `dkit undo` brings every app back.

Offer cheap things first: what rebuilds itself, then what must be downloaded again, and last anything the person might miss. Point out items they would care about even when `dkit` calls them safe, such as a project they mentioned earlier in the conversation.

## What happens to removed files

- Items that rebuild themselves are deleted at once. They cannot be put back, and nothing is lost.
- Everything else is **held for 7 days**. It still uses disk space during that time, then the space is freed.
- The result reports both: `freed_bytes` is free now, `held_bytes` is held. Tell the person which is which, so they are not surprised that the disk is not emptier yet.

## Undo

```sh
dkit undo --json                          # everything the latest run holds
dkit undo <run-id> --json                 # everything one run holds
dkit undo <run-id> <path>... --json       # only these items, or what was in these folders
```

Run ids come from `dkit history --json`. `dkit history <run-id> --json` lists each item of a run with its status. Undo puts items back exactly where they were. It needs no confirmation: it only restores.

To answer "did Deskit delete my file?", look in the history. If no run lists the path, say Deskit has no record of it. Do not go searching the person's folders.

A release, or a run that frees items at once, can report `left`: items that could not be deleted in full, each with the entries that refused and a `reason.kind` (`not_owner`, `access_control`, `locked`, `protected`, `other`). Tell the person what refused and why. For `not_owner` the text report gives a `sudo rm -rf` command: show it to them to run themselves if they want; never run `sudo`, and never delete anything in Deskit's data folder by another route. History shows such runs as `not deleted`; `dkit release` tries them again.

## Protecting something

```sh
dkit keep add <path>... --json
```

Nothing on the keep list, or inside a folder on it, is ever removed by clean, purge, installers or uninstall. Use it when the person wants something left alone, then preview again to confirm it is gone from the plan.

## What belongs to the person's own terminal

Give them the command and stop:

- `dkit clean`, `dkit purge`, `dkit installers` and `dkit uninstall` without `--yes`: a list to tick through by hand.
- `dkit completion <shell>`: it prints a script for their shell. Do not add it to their startup files unasked.
- `dkit release`: delete held items for good.
- `dkit keep remove <path>`: remove a protection.
- `dkit purge folders add <path>` and `dkit purge folders remove <path>`: where a purge looks when no folder is named. It is their list; change it only when they ask.
- `dkit update`: replace `dkit` with the latest release. It is the only command that uses the network. `dkit update --check --json` only looks: it reads one small file and downloads no program. It still uses the network, so run it when they ask whether an update exists, not as a habit.
- `dkit remove`: remove Deskit itself. It deletes everything still held, which ends undo for good. `dkit remove --dry-run --json` shows what would go and is safe to run.

## When something looks wrong

If `dkit` did something the person did not expect, or they want to report a bug, run the same command again as a preview with `--debug` added. The log comes on stderr, one line each starting with `debug`, and says what was looked at and why each thing was taken or left; stdout is unchanged, so `--json` still parses. The log names files and folders on their machine. Show it to them and let them decide what to share; do not send it anywhere yourself.

## Reporting

- Lead with the answer, then the few numbers that support it.
- Quote sizes from `dkit`'s output. Do not measure folders yourself and do not add sizes from different `analyze` calls together: they overlap.
- After removing, report what was freed, what is held and for how long, and anything in `failed` with its reason. Say that `dkit undo` reverses the held part.
- If a command fails, with `--json` the error is `{"error": "..."}` on stderr. Report it as it is.
- Documents, photos, virtual machines and backups are the person's data. `dkit` removes none of them. Report their size and location and let the person decide.
