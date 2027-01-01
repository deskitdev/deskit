# Clean

Removes files that are safe to lose: app caches, old logs, package manager downloads and similar leftovers.

```sh
dkit clean --dry-run   # see what could be removed; changes nothing
dkit clean             # review, untick what should stay, confirm
```

## Review before anything happens

`dkit clean` scans, then shows a list of what it found, grouped by rule:

| Key | Action |
|---|---|
| `↑` `↓` | Move |
| `space` | Tick or untick a rule, or a single item |
| `→` `←` | Open or close a rule to see its items |
| `a` `n` | Tick everything, or nothing |
| `enter` | Go to the confirmation |
| `q` | Quit without changing anything |

The rules that are on are measured before the list shows. The rules that are off are listed with what they found but no size, since measuring a large package cache nobody asked for can take minutes. Open one (`→`) or tick it, and it is measured in the background, one at a time; its size shows when that is done. Measuring can leave out some of what it found: what changed too recently for the rule's age limit, or a cache whose app looks to be running.

Nothing of a rule is cleaned before it is measured. If you press `enter` while a ticked rule is still being measured, the list says so at the bottom and the confirmation opens once it is done; `esc` goes back to the list meanwhile.

The total at the top updates as you tick. Each rule shows what removing it costs you:

| Label | Meaning |
|---|---|
| rebuilds itself | Recreated automatically; you will not notice |
| re-downloads when needed | Fetched again later, which takes time and bandwidth |
| slow to rebuild | Recreated automatically, but it takes a while (indexes, build output) |
| cannot be undone | Gone for good once the space is freed |

Rules that are costly or cannot be undone start unticked. Add one with `--include <rule>` or by ticking it in the list.

## What is freed and what is held

When you confirm, each item goes one of two ways, depending on what losing it costs you:

| Cost | What happens |
|---|---|
| rebuilds itself | **Freed at once.** The space is yours straight away. This cannot be undone, and there is nothing to miss: the app recreates the files. |
| anything else | **Moved aside** into Deskit's own holding folder. Nothing is deleted yet, and `dkit undo` puts it back. |

The preview and the confirmation both show how much falls on each side before anything happens.

```sh
dkit undo       # put back what the last clean is holding
dkit history    # past runs and how long each can still be undone
dkit release    # delete what is being held, freeing the space now
```

Held items can be put back for **7 days**; after that their space is freed. Press `f` in the confirmation to free everything at once, or `h` to hold everything. You can also put back a single item. All of this is covered in [Undo, history and release](undo.md).

## Choosing rules

```sh
dkit clean --rules                    # every rule, its cost and the folders it covers
dkit clean --dry-run --include trash  # add a rule that is off by default
dkit clean --dry-run --skip npm-cache # leave a rule out
dkit clean --dry-run --all            # list every item, not only the largest
dkit clean --dry-run --sizes          # also measure the rules that are not included
```

The rules are plain text files you can read: [`crates/core/rules/`](../../crates/core/rules).

### Rules that are not included

The preview ends its list with **Not included**: the rules that are off by default and whose folders hold something, each with what removing it costs. Their sizes are not measured. A large package cache can hold millions of files, and measuring the ones nobody asked for was most of a preview's time: on one developer's Mac the preview took 95 to 120 seconds, nearly all of it on `uv-cache` and `ide-caches`. Without measuring them it took about nine, and about four since everything a preview found is measured together, in one pass over the disk.

- `--sizes` measures them, with sizes, largest first. It can take minutes.
- `--include <rule>` adds one to the clean, which measures it as part of the plan.
- A rule with an age limit (`npx-cache`, `temp-files`) is named when its folder holds anything at all. Whether any of it is old enough is only worked out when it is measured.
- The interactive list (`dkit clean`) measures a rule that is off when you open or tick it there (see [Review before anything happens](#review-before-anything-happens)).
- `--all` and `--sizes` only change what a preview lists, so they need `--dry-run`. Without it, `dkit` refuses them rather than ignore them, even beside `--yes`.

### A tool's own, gentler command

Some tools can tidy their own cache, keeping what is still in use, where the rule takes the whole folder. The rule names that command, and `--rules` shows it:

| Rule | The tool's own command |
|---|---|
| `uv-cache` | `uv cache prune` |
| `pnpm-store` | `pnpm store prune` |
| `homebrew-downloads` | `brew cleanup` |

Under **Not included** it appears beneath the rule when the rule is 1 GB or more, or not measured. Deskit never runs it; it is there for you to type.

`brew cleanup` removes outdated downloads and those more than 120 days old, and keeps the rest. It also does more than the rule: it removes old versions of the formulae you have installed, which live outside the downloads folder. `brew cleanup --dry-run` shows what it would remove first.

### Rules for developer tools on macOS

Besides the caches listed by `dkit clean --rules`, two rules are worth knowing, both off by default:

- **`homebrew-downloads`**: the folder `brew --cache` names, with the packages Homebrew downloaded and the package lists it fetched. Homebrew downloads them again at the next install or upgrade. Before this rule existed it was part of `app-caches` and was freed at once by a default clean; it now costs a download, so it is asked for by name and held for undo.
- **`cargo-git`**: crates that projects take from a git repository, under `~/.cargo/git`. Cargo clones them again at the next build that needs them, which needs the network and, for a private repository, its credentials.

## What clean leaves, and says so

Some of what fills a disk is not clean's to take, ever. The preview ends with a short list of it, after the rules, under **Also on this disk**:

```
  Also on this disk                             clean leaves these · not counted
    63.9 GB  OrbStack's disk             docker --context orbstack system df
    21.5 GB  JetBrains settings, 13      Help › Delete Leftover IDE Directories
     1.6 GB  Python versions (pyenv), 2  pyenv uninstall <version>
             + 1 more · --json lists them
```

- Each line is a size, what it is, and who handles it: a command of that tool's own for you to type, or where it is in that app's menus. Deskit never runs these commands, and no `dkit` command removes any of it.
- None of it is counted in what can be freed. Some of it is your data, such as what a virtual machine's disk holds.
- The list shows what takes 1 GB or more, six lines at most. `--json` lists every one.
- A place that is not there, or holds only one version (the one in use), is not mentioned.
- Looking starts no program and reads no file's content: Deskit measures a few fixed places and lists the versions folder of each tool. It runs beside the rules: on one developer's Mac it took about three seconds while the rules took nine, and the preview took no longer than before. If it is still measuring a second or two after the rules are done, the preview says so and leaves that place out.

On macOS today the places are:

| Place | What it is | Handled by |
|---|---|---|
| OrbStack's disk | The disk image its Linux machines and containers live on, counted by what it holds on the disk, not its length | `docker --context orbstack system df` shows what its images and volumes hold |
| Rust toolchains (rustup) | `~/.rustup/toolchains`, from the second one on | `rustup toolchain uninstall <name>` |
| Python versions (pyenv) | `~/.pyenv/versions`, from the second one on | `pyenv uninstall <version>` |
| Python versions (uv) | `~/.local/share/uv/python`, from the second one on | `uv python uninstall <version>` |
| JetBrains settings | Settings and plugins of each IDE version, for IDEs with more than one | In the IDE: Help › Delete Leftover IDE Directories |
| Simulator devices | Xcode's simulator devices | `xcrun simctl delete unavailable` removes those no Xcode here can run |

More are added as each is seen on a real machine.

## Other commands the preview points to

The preview ends with commands that look where clean does not. It does not run them, since each is a scan of its own:

- `dkit purge --dry-run`: build folders in old projects.
- `dkit installers --dry-run`: installer files in Downloads and Desktop. On macOS, reading those folders makes the system ask your terminal for permission, so clean leaves that to you.
- `dkit analyze ~`: what is using the disk, folder by folder.

## Your keep list

Tell Deskit what it must never clean, whatever the rules say:

```sh
dkit keep add ~/.cache/huggingface   # never clean this folder or file
```

See [Keep list](keep.md).

## What can never be cleaned

These limits are built into the program. No rule can lift them.

- **Only your home folder and your temp folder are in reach.** Nothing system-wide, nothing belonging to another user.
- **Your files are protected**: Documents, Desktop, Downloads, Pictures, Music, Movies, cloud folders.
- **Keys and settings are protected**: `.ssh`, `.gnupg`, cloud credentials, keychains, app preferences and app data. Any folder that contains one of these is protected too.
- **One narrow exception**: inside an app's data folder, a short list of exact cache folder names (such as `Cache`, `GPUCache`, `logs`) can be cleaned. Everything else in there stays protected. On Windows this covers `AppData\Roaming` and `AppData\Local`; in `AppData\Local` a fixed list of other places can be cleaned too: what is inside the temp, crash dump, shader cache and internet cache folders, File Explorer's thumbnail and icon caches, the npm download cache, and the cache folders inside Chrome, Edge, Brave and Firefox profiles. Installed programs, Store apps' data and the rest of a browser profile are never touched.
- **Symbolic links are never followed or removed.** A folder reached through a link is judged by where it really is.
- **Everything is checked twice**: once when planning, and again at the moment each item is moved, in case something changed in between.
- **Apps in use are left alone**: if an app's cache changed in the last few minutes, the app is probably running and its cache is skipped.

The list lives in [`guard.rs`](../../crates/core/src/clean/guard.rs).

## When something is skipped

- **"Could not look inside"**: Deskit lacks permission to read a folder. On macOS the Trash needs Full Disk Access for your terminal (System Settings › Privacy & Security).
- **"left alone (protected, kept or in use)"**: a rule matched something the limits above forbid or that is on your keep list, or an app is running. `dkit clean --dry-run --json` lists each one with its reason.
- **"could not be moved"**: the item was in use, on another disk, or not yours to move. It stays where it was.

## Known limits

- A rule that is included can take a minute or two to measure when it holds millions of files. So can `--sizes`, which measures every rule, and so can a rule you tick in the list before its confirmation opens.
- Whether an app is running is judged by recent file changes, not by looking at processes. A running app that has been idle can still have its cache moved. Apps rebuild their caches, but may need a restart.
- Build folders inside your projects (`node_modules`, `target`, `.next`) are not covered here. Use [`dkit purge`](purge.md) for those.
- On Linux, `{XDG_CACHE_HOME}` in a rule is `$XDG_CACHE_HOME` when that holds a full path, and `~/.cache` when it is unset, empty or not a full path, as the XDG specification says. A cache folder set outside your home folder is out of reach and reported as left alone.
