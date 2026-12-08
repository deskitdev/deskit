# Undo, history and release

[`dkit clean`](clean.md), [`dkit purge`](purge.md), [`dkit installers`](installers.md) and [`dkit uninstall`](uninstall.md) do not delete things where they stand. Every item is first moved into Deskit's own holding folder. From there it is either freed at once or held for a while, and what is held can be put back.

```sh
dkit undo       # put back what the last run is holding
dkit history    # what was cleaned, and what can still be undone
dkit release    # delete what is being held, freeing the space now
```

## What is held

It depends on what losing the item would cost you:

| Cost | What happens | Undo |
|---|---|---|
| rebuilds itself | Freed at once. The app recreates the files. | No |
| re-downloads when needed, slow to rebuild, cannot be undone | Held for **7 days**, then freed | Yes, for 7 days |

The preview and the confirmation both show how much falls on each side before anything happens. You can change it for one run:

| To | In the confirmation | With `--yes` |
|---|---|---|
| Hold everything, so all of it can be undone | `h` | `--hold` |
| Free everything at once, with no undo | `f` | `--release` |

Held items still take up space. A run that holds 20 GB frees that 20 GB only when the 7 days are over, or when you release it.

## Undo

```sh
dkit undo                                # everything the latest run is holding
dkit undo 20261128-153045                # everything a specific run is holding
dkit undo 20261128-153045 ~/code/shop    # only what was in this folder
dkit undo 20261128-153045 ~/code/shop/node_modules   # only this item
```

- The run id comes from `dkit history`.
- A path can be an item itself or a folder above it. Naming a project folder puts back every build folder that was taken from it.
- Putting back part of a run leaves the rest held. It can be put back or released later.
- If a path you name is not something that run is holding, nothing is put back and the error says so.
- Items go back to exactly where they were.

Undo cannot put back:

- anything that was freed at once, or released since
- an item whose place has been taken. If an app has already created new files there, undo leaves the new files alone and keeps yours held, where you can still release them. An empty folder in the way is replaced.

## History

```sh
dkit history                    # every run, newest first
dkit history 20261128-153045    # one run, item by item
```

The list shows each run's size, age and state:

| State | Meaning |
|---|---|
| held · undo for 5 days | Everything in the run can still be put back |
| 2.9 GB held for 5 days | Part of the run was freed or put back; this much is still held |
| undone | Everything that was held has been put back |
| released | Nothing is held any more; the space is free |
| released · 4.1 KB not deleted | Released, but part of it could not be deleted and is still in holding. See [What could not be deleted](#what-could-not-be-deleted) |

One run shows every item and what became of it: `held`, `put back`, `freed`, `not freed` with how much of it is left, or `not moved` with the reason it was left where it was.

## Release

```sh
dkit release                    # everything being held, from every run
dkit release 20261128-153045    # one run
```

Releasing deletes held items for good. It asks first, and outside a terminal it needs `--yes`.

You rarely need it: runs older than 7 days are released automatically the next time you run `dkit clean`, `dkit purge`, `dkit installers` or `dkit uninstall`. Use it when you want the space back sooner.

Some tools make what they download read-only: Go's module cache is folders nobody may write to. When a held folder cannot be deleted for that reason, its folders are made writable by you and it is deleted, as `go clean -modcache` does. The same goes for two other things you can lift on your own files: a file locked in the Finder (the `uchg` flag) and an access-control list (`chmod +a`). These are lifted only on files you own inside the held item, and only after deleting them has failed. Links inside are not followed, so nothing outside the held item changes.

### What could not be deleted

An entry that still refuses keeps only itself and the folders it is in. Everything else in the run, and in every other run, is deleted. The report names each entry that refused, by where it was before it was cleaned, and why:

| Reason | What it means |
|---|---|
| owned by root, or owned by another user (uid 502) | It, or the folder it is in, belongs to another user, often because a program ran with `sudo` or as a system service. Only that user can delete it |
| an access-control list forbids deleting it | An access list that is not yours to remove |
| locked against changes | A lock flag only an administrator can clear |
| refused by macOS privacy protection | macOS refused it, and there is no owner, lock or access list to account for it |
| anything else | The system's own words |

For files of another user the report prints the one command that deletes them, with their place in holding, for example:

```sh
sudo rm -rf '/Users/sam/Library/Application Support/Deskit/runs/20261202-062511/items/104/com.example.recovery'
```

Deskit never runs `sudo` itself. Once that is done, `dkit release` deletes the rest. What is left of an item cannot be put back with undo, since part of it is gone, but it stays on record: `dkit history` shows it as `not deleted`, and `dkit release` (every run, or that run by its id) tries it again, whatever became of the run since. A run that expires after 7 days is released the same way: what refuses is reported, and the next run goes on.

With `--json`, each released run has `left`: one entry per item that could not be deleted in full, with `original`, `held_at`, `bytes` (what is left, or `null` when it could not be measured) and `refused`, a list of `path` and `reason`. `reason.kind` is `not_owner` (with `owner`, the user id), `access_control`, `locked`, `protected` or `other` (with `error`). A clean, purge or uninstall reports items it meant to free at once in the same shape, under `left`.

## Where things are held

Inside Deskit's data folder, in `runs/<run id>/`:

| System | Location |
|---|---|
| macOS | `~/Library/Application Support/Deskit` |
| Linux | `~/.local/share/deskit` (or `$XDG_DATA_HOME/deskit`) |
| Windows | `%LOCALAPPDATA%\Deskit` |

Do not move or edit what is in there by hand; `dkit undo` relies on it.

The same folder holds your [keep list](keep.md) (`keep.txt`), your [saved purge folders](purge.md#saved-folders) (`purge-folders.txt`), what `dkit analyze` keeps so that [asking again](analyze.md#asking-again) is quicker (`analyze.json`, `analyze-tree-1.bin` and `analyze-tree-2.bin`) and, after a full-screen view run with `--debug`, `debug.log`. Deskit keeps nothing anywhere else. [`dkit remove`](remove.md) deletes all of it.

## Known limits

- An item on a different disk than your home folder cannot be moved aside yet. It is reported and left where it was.
- `dkit history` does not yet say which command made a run: a clean, a purge, installers or an uninstall.
- There is no list to pick from in the terminal: you name the paths. `dkit history <run>` shows them.
