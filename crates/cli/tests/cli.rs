//! End-to-end tests: the real `dkit` binary against a home folder made for
//! the test. Nothing here can reach the machine's real home, because every
//! command is given its own `HOME`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use serde_json::Value;

struct Home {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = deskit_core::env::real_path(dir.path()).unwrap();
        fs::create_dir_all(path.join("tmp")).unwrap();
        Self { _dir: dir, path }
    }

    fn file(&self, relative: &str, len: usize) -> PathBuf {
        let path = self.path.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![1u8; len]).unwrap();
        path
    }

    /// Runs `dkit` with this folder as home, from inside it.
    fn dkit(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn command(&self, args: &[&str]) -> Command {
        self.command_for(Path::new(env!("CARGO_BIN_EXE_dkit")), args)
    }

    /// The same, for a copy of `dkit` somewhere inside this folder.
    fn command_for(&self, program: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&self.path)
            .env("HOME", &self.path)
            .env("USERPROFILE", &self.path)
            .env("TMPDIR", self.path.join("tmp"))
            .env("TEMP", self.path.join("tmp"))
            .env("TMP", self.path.join("tmp"))
            .env("LOCALAPPDATA", self.path.join("AppData/Local"))
            .env("APPDATA", self.path.join("AppData/Roaming"))
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CACHE_HOME")
            // Where a sync client on the machine running the tests says its
            // folder is has no place in a home made for a test.
            .env_remove("OneDrive")
            .env_remove("OneDriveConsumer")
            .env_remove("OneDriveCommercial")
            // Always a folder of the test's own, so no test can list or
            // touch the apps really installed on this machine.
            .env("DESKIT_APPLICATIONS_DIR", self.path.join("Apps"))
            .env("NO_COLOR", "1");
        command
    }

    /// Runs `dkit mcp`, sends it `messages` one per line, closes its input
    /// and returns every line it wrote.
    fn mcp(&self, messages: &[Value]) -> Vec<Value> {
        use std::io::Write;
        use std::process::Stdio;

        let mut child = self
            .command(&["mcp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        for message in messages {
            writeln!(stdin, "{message}").unwrap();
        }
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert!(
            output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).expect("every line is one JSON message"))
            .collect()
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.dkit(args);
        assert!(
            output.status.success(),
            "dkit {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).unwrap()
    }

    fn fails(&self, args: &[&str]) -> String {
        let output = self.dkit(args);
        assert!(!output.status.success(), "dkit {args:?} should have failed");
        String::from_utf8(output.stderr).unwrap()
    }

    fn exists(&self, relative: &str) -> bool {
        self.path.join(relative).exists()
    }
}

/// Makes everything under `path` look last changed `days` ago.
fn age(path: &Path, days: u64) {
    let then = SystemTime::now() - Duration::from_secs(days * 86_400);
    if path.is_dir() {
        for entry in fs::read_dir(path).unwrap().flatten() {
            age(&entry.path(), days);
        }
    }
    set_modified(path, then);
}

/// Sets when a file or folder was last changed. Windows needs a folder to
/// be opened in a particular way before it lets its times be set.
fn set_modified(path: &Path, time: SystemTime) {
    let mut options = std::fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_WRITE_ATTRIBUTES, and FILE_FLAG_BACKUP_SEMANTICS for folders.
        options.access_mode(0x0100).custom_flags(0x0200_0000);
    }
    #[cfg(not(windows))]
    options.read(true);
    options.open(path).unwrap().set_modified(time).unwrap();
}

/// A cache every platform's built-in rules clean by default, and that
/// rebuilds itself.
fn app_cache() -> &'static str {
    if cfg!(target_os = "macos") {
        "Library/Caches/com.example.app"
    } else if cfg!(windows) {
        "AppData/Local/Temp/example"
    } else {
        ".cache/example"
    }
}

#[test]
fn nothing_that_changes_files_runs_without_a_go_ahead() {
    let home = Home::new();
    home.file(&format!("{}/blob", app_cache()), 10_000);
    home.file("code/web/package.json", 2);
    home.file("code/web/node_modules/pkg/index.js", 10_000);

    for command in ["clean", "purge"] {
        let error = home.fails(&[command]);
        assert!(
            error.contains("--yes") && error.contains("Nothing was changed"),
            "{error}"
        );
        let error = home.fails(&[command, "--json"]);
        assert!(error.trim_start().starts_with("{\"error\""), "{error}");
    }
    assert!(home.exists(&format!("{}/blob", app_cache())));
    assert!(home.exists("code/web/node_modules/pkg/index.js"));
}

/// Runs `dkit` with an option that only shapes a preview, and no
/// `--dry-run`: it must be refused before anything is looked at, beside
/// `--yes` too, where clap's own `requires` let it through.
fn refuses_a_preview_option_alone(home: &Home, args: &[&str], option: &str) {
    let output = home.dkit(args);
    assert_eq!(output.status.code(), Some(2), "dkit {args:?} was taken");
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error.contains(&format!("{option} changes only what a preview lists"))
            && error.contains("needs --dry-run")
            && error.contains(&format!("--dry-run {option}`")),
        "{error}"
    );
}

#[test]
fn clean_s_preview_options_need_dry_run_even_beside_yes() {
    let home = Home::new();
    home.file(&format!("{}/blob", app_cache()), 10_000);
    for args in [
        &["clean", "--yes", "--all"][..],
        &["clean", "--yes", "--sizes"],
        &["clean", "--yes", "--release", "--all"],
        &["clean", "--all"],
        &["clean", "--sizes", "--json"],
    ] {
        let option = if args.contains(&"--all") {
            "--all"
        } else {
            "--sizes"
        };
        refuses_a_preview_option_alone(&home, args, option);
    }
    assert!(home.exists(&format!("{}/blob", app_cache())));
    // With --dry-run both are taken.
    let text = home.ok(&["clean", "--dry-run", "--all", "--sizes"]);
    assert!(text.contains("Clean preview"), "{text}");
}

#[test]
fn purge_s_all_needs_dry_run_even_beside_yes() {
    let home = Home::new();
    home.file("code/web/package.json", 2);
    home.file("code/web/node_modules/pkg/index.js", 10_000);
    age(&home.path.join("code"), 90);
    for args in [
        &["purge", "--yes", "--all", "code"][..],
        &["purge", "--all", "code"],
    ] {
        refuses_a_preview_option_alone(&home, args, "--all");
    }
    assert!(home.exists("code/web/node_modules/pkg/index.js"));
    let text = home.ok(&["purge", "--dry-run", "--all", "code"]);
    assert!(text.contains("node_modules"), "{text}");
}

#[test]
fn installers_all_needs_dry_run_even_beside_yes() {
    let home = Home::new();
    let image = disk_image(&home, "Downloads/Editor.dmg");
    age(&image, 30);
    for args in [
        &["installers", "--yes", "--all"][..],
        &["installers", "--all"],
    ] {
        refuses_a_preview_option_alone(&home, args, "--all");
    }
    assert!(home.exists("Downloads/Editor.dmg"));
    let text = home.ok(&["installers", "--dry-run", "--all"]);
    assert!(text.contains("Editor.dmg"), "{text}");
}

#[test]
fn clean_previews_then_frees_what_rebuilds_itself() {
    let home = Home::new();
    let cache = format!("{}/blob", app_cache());
    age(&home.file(&cache, 50_000), 30);
    home.file("Documents/thesis.txt", 100);

    let preview = home.json(&["clean", "--dry-run", "--json"]);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["item_count"], 1, "{preview:#}");
    assert!(home.exists(&cache), "a preview must change nothing");
    assert!(home.ok(&["clean", "--dry-run"]).contains("Clean preview"));

    let done = home.json(&["clean", "--yes", "--json"]);
    assert_eq!(done["moved_count"], 1, "{done:#}");
    assert_eq!(
        (&done["freed_count"], &done["held_count"]),
        (&1.into(), &0.into())
    );
    assert_eq!(done["released"], true);
    assert!(!home.exists(&cache));
    assert!(home.exists("Documents/thesis.txt"));
    assert!(home.fails(&["undo"]).contains("nothing to undo"));
}

// The npm cache is a rule that is off by default on every system, in the
// same place on each.
#[test]
fn a_preview_finds_rules_that_are_off_and_measures_them_only_when_asked() {
    let home = Home::new();
    let cache = if cfg!(windows) {
        "AppData/Local/npm-cache/_cacache/index-v5/x"
    } else {
        ".npm/_cacache/index-v5/x"
    };
    home.file(cache, 40_000);
    let npm = |preview: &serde_json::Value| {
        preview["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["rule_id"] == "npm-cache")
            .cloned()
            .unwrap()
    };

    let quick = home.json(&["clean", "--dry-run", "--json"]);
    let group = npm(&quick);
    assert_eq!(group["selected"], false);
    assert_eq!(group["measured"], false, "{group:#}");
    assert!(group["bytes"].is_null() && group["file_count"].is_null());
    assert!(group["items"][0]["bytes"].is_null());
    assert_eq!(quick["total_bytes"], 0);
    let text = home.ok(&["clean", "--dry-run"]);
    assert!(
        text.contains("npm-cache") && text.contains("--sizes measures them"),
        "{text}"
    );

    let sized = home.json(&["clean", "--dry-run", "--sizes", "--json"]);
    let group = npm(&sized);
    assert_eq!(group["measured"], true);
    assert!(group["bytes"].as_u64().unwrap() > 0);
    assert_eq!(sized["total_bytes"], 0);
    let text = home.ok(&["clean", "--dry-run", "--sizes"]);
    assert!(!text.contains("--sizes measures them"), "{text}");
    assert!(home.exists(cache));
}

/// Every path under `dir` with its length, to prove a command changed nothing.
fn tree(dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let meta = entry.path().symlink_metadata().unwrap();
            if meta.is_dir() {
                stack.push(entry.path());
            }
            out.push((entry.path(), meta.len()));
        }
    }
    out.sort();
    out
}

#[test]
fn clean_dry_run_json_always_has_notes_and_changes_nothing() {
    let home = Home::new();
    home.file(".pyenv/versions/3.12.2/bin/python", 20_000);
    home.file(".pyenv/versions/3.14.2/bin/python", 30_000);
    let image = home
        .path
        .join("Library/Group Containers/HUAQ24HBR6.dev.orbstack/data/data.img.raw");
    fs::create_dir_all(image.parent().unwrap()).unwrap();
    let file = fs::File::create(&image).unwrap();
    // Sparse where the filesystem makes it so by itself; NTFS writes the
    // whole length, and no place is known off macOS anyway.
    let length: u64 = if cfg!(unix) { 40 << 30 } else { 1 << 20 };
    file.set_len(length).unwrap();
    drop(file);
    home.file(
        "Library/Group Containers/HUAQ24HBR6.dev.orbstack/data/README.txt",
        500,
    );
    let before = tree(&home.path);

    let preview = home.json(&["clean", "--dry-run", "--json"]);
    let notes = preview["notes"].as_array().expect("always present");
    assert_eq!(preview["notes_unfinished"], serde_json::json!([]));
    assert_eq!(preview["total_bytes"], 0, "notes are never counted");
    if cfg!(target_os = "macos") {
        let ids: Vec<&str> = notes.iter().map(|n| n["id"].as_str().unwrap()).collect();
        // The image holds nothing on disk, so there is nothing to say of it.
        assert_eq!(ids, ["pyenv_versions"], "{preview:#}");
        assert_eq!(notes[0]["count"], 2);
        assert_eq!(notes[0]["handled_by"], "tool");
        assert_eq!(notes[0]["command"], "pyenv uninstall <version>");
        assert!(notes[0]["bytes"].as_u64().unwrap() >= 50_000);
    } else {
        assert!(notes.is_empty(), "no place is known off macOS yet");
    }
    // Under a gigabyte: in the JSON, not in the short table.
    let text = home.ok(&["clean", "--dry-run"]);
    assert!(!text.contains("Also on this disk"), "{text}");
    assert!(text.contains("dkit analyze ~"), "{text}");
    assert_eq!(tree(&home.path), before);
}

#[test]
fn clean_can_hold_everything_and_undo_puts_it_back() {
    let home = Home::new();
    let cache = format!("{}/blob", app_cache());
    age(&home.file(&cache, 50_000), 30);

    let done = home.json(&["clean", "--yes", "--hold", "--json"]);
    assert_eq!(
        (&done["freed_count"], &done["held_count"]),
        (&0.into(), &1.into())
    );
    assert!(!home.exists(&cache));
    let history = home.json(&["history", "--json"]);
    assert_eq!(history[0]["state"], "held");

    // Releasing deletes for good, so it needs the same go-ahead.
    assert!(home.fails(&["release"]).contains("--yes"));

    let undone = home.json(&["undo", "--json"]);
    assert_eq!(undone["restored_count"], 1);
    assert!(home.exists(&cache));
}

// These locations are the macOS ones; the other systems have no rule for
// these folders yet.
#[cfg(target_os = "macos")]
#[test]
fn clean_leaves_package_downloads_alone_until_asked_and_then_holds_them() {
    let home = Home::new();
    let cache = format!("{}/blob", app_cache());
    home.file(&cache, 50_000);
    let costly = [
        "Library/Caches/Yarn/v6/npm-left-pad/index.js",
        "Library/Caches/pnpm/dlx/abc/package.json",
        "Library/Caches/Cypress/15.0.0/Cypress.app/binary",
    ];
    for path in costly {
        home.file(path, 50_000);
    }

    let done = home.json(&["clean", "--yes", "--json"]);
    assert_eq!(done["moved_count"], 1, "{done:#}");
    assert!(!home.exists(&cache));
    assert!(costly.iter().all(|path| home.exists(path)));

    let done = home.json(&[
        "clean",
        "--yes",
        "--json",
        "--include",
        "yarn-cache",
        "--include",
        "pnpm-cache",
        "--include",
        "cypress-binary",
    ]);
    assert_eq!(
        (&done["freed_count"], &done["held_count"]),
        (&0.into(), &3.into()),
        "{done:#}"
    );
    assert!(costly.iter().all(|path| !home.exists(path)));

    let undone = home.json(&["undo", "--json"]);
    assert_eq!(undone["restored_count"], 3);
    assert!(costly.iter().all(|path| home.exists(path)));
}

#[test]
fn the_keep_list_protects_a_folder_from_clean_and_purge() {
    let home = Home::new();
    let cache = format!("{}/blob", app_cache());
    age(&home.file(&cache, 50_000), 30);
    home.file("code/web/package.json", 2);
    home.file("code/web/node_modules/pkg/index.js", 10_000);

    let kept = home.json(&["keep", "add", app_cache(), "code/web", "--json"]);
    assert_eq!(kept["added"].as_array().unwrap().len(), 2);
    assert_eq!(home.json(&["keep", "--json"])["paths"], kept["paths"]);

    assert_eq!(home.json(&["clean", "--yes", "--json"])["moved_count"], 0);
    let purged = home.json(&["purge", "--yes", "--min-age", "0", "--json"]);
    assert_eq!(purged["moved_count"], 0);
    assert!(home.exists(&cache) && home.exists("code/web/node_modules"));

    home.ok(&["keep", "remove", "code/web"]);
    let purged = home.json(&["purge", "--yes", "--min-age", "0", "--json"]);
    assert_eq!(purged["moved_count"], 1);
    assert!(!home.exists("code/web/node_modules"));
}

#[test]
fn purge_takes_idle_build_folders_and_undo_returns_them() {
    let home = Home::new();
    home.file("code/old/package.json", 2);
    home.file("code/old/node_modules/pkg/index.js", 40_000);
    home.file("code/old/src/index.js", 10);
    age(&home.path.join("code/old"), 90);
    home.file("code/fresh/package.json", 2);
    home.file("code/fresh/node_modules/pkg/index.js", 10_000);
    // Under Documents, and with the right name but nothing to prove it.
    home.file("Documents/notes/node_modules/readme.txt", 10);

    let preview = home.json(&["purge", "--dry-run", "--json"]);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["item_count"], 1, "{preview:#}");
    assert_eq!(preview["found"].as_array().unwrap().len(), 2);
    assert_eq!(preview["found"][0]["kind"], "node-modules");
    assert_eq!(preview["found"][0]["selected"], true);
    assert!(
        home.exists("code/old/node_modules"),
        "a preview must change nothing"
    );
    let text = home.ok(&["purge", "--dry-run"]);
    assert!(text.contains("Purge preview") && text.contains("Active in the last 30 days"));

    let done = home.json(&["purge", "--yes", "--json"]);
    assert_eq!(done["moved_count"], 1, "{done:#}");
    assert_eq!(done["held_count"], 1);
    assert!(!home.exists("code/old/node_modules"));
    assert!(home.exists("code/old/src/index.js"));
    assert!(home.exists("code/fresh/node_modules"));
    assert!(home.exists("Documents/notes/node_modules/readme.txt"));

    assert_eq!(home.json(&["undo", "--json"])["restored_count"], 1);
    assert!(home.exists("code/old/node_modules/pkg/index.js"));
}

#[test]
fn purge_refuses_folders_outside_home_and_lists_its_kinds() {
    let home = Home::new();
    let elsewhere = tempfile::tempdir().unwrap();
    let outside = elsewhere.path().to_string_lossy().into_owned();
    assert!(
        home.fails(&["purge", &outside, "--dry-run"])
            .contains("outside")
    );
    assert!(
        home.fails(&["purge", "missing", "--dry-run"])
            .contains("does not exist")
    );

    let kinds = home.json(&["purge", "--kinds", "--json"]);
    assert!(
        kinds
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k["id"] == "node-modules")
    );
    assert!(
        home.ok(&["purge", "--kinds"])
            .contains("next to package.json")
    );
}

#[test]
fn undo_can_put_back_one_project_and_leave_the_rest_held() {
    let home = Home::new();
    for project in ["shop", "blog", "api"] {
        home.file(&format!("code/{project}/package.json"), 2);
        home.file(&format!("code/{project}/node_modules/pkg/index.js"), 10_000);
    }
    let done = home.json(&["purge", "--yes", "--min-age", "0", "--json"]);
    assert_eq!(done["held_count"], 3, "{done:#}");
    let run = done["run_id"].as_str().unwrap();

    // The run can be read item by item, as text and as JSON.
    let listed = home.ok(&["history", run]);
    assert!(listed.contains("~/code/shop/node_modules/") && listed.contains("held"));
    assert_eq!(
        home.json(&["history", run, "--json"])["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );

    // A path the run does not hold stops the undo before anything moves.
    let error = home.fails(&["undo", run, "code/shop", "code/nope"]);
    assert!(error.contains("not holding anything"), "{error}");
    assert!(!home.exists("code/shop/node_modules"));

    // Naming the project folder puts its build folder back.
    let undone = home.json(&["undo", run, "code/shop", "--json"]);
    assert_eq!(
        (&undone["restored_count"], &undone["held_count"]),
        (&1.into(), &2.into())
    );
    assert!(home.exists("code/shop/node_modules/pkg/index.js"));
    assert!(!home.exists("code/blog/node_modules") && !home.exists("code/api/node_modules"));
    assert!(home.ok(&["history", run]).contains("put back"));

    // Naming the folder itself works too, and plain undo finishes the run.
    home.ok(&["undo", run, "code/blog/node_modules"]);
    assert!(home.exists("code/blog/node_modules"));
    assert_eq!(home.json(&["undo", "--json"])["restored_count"], 1);
    assert!(home.exists("code/api/node_modules"));
    assert_eq!(home.json(&["history", run, "--json"])["state"], "restored");
}

#[test]
fn mcp_server_previews_purges_and_undoes_over_stdio() {
    use serde_json::json;

    let home = Home::new();
    home.file("code/shop/package.json", 2);
    home.file("code/shop/node_modules/pkg/index.js", 20_000);
    let call = |id: u64, name: &str, arguments: Value| {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        })
    };
    let hello = [
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "0" },
            },
        }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        call(
            3,
            "purge_preview",
            json!({ "paths": ["~/code"], "min_age_days": 0 }),
        ),
        call(4, "release", json!({})),
    ];
    let replies = home.mcp(&hello);
    // One reply per request, none for the notification, in order.
    let ids: Vec<&Value> = replies.iter().map(|reply| &reply["id"]).collect();
    assert_eq!(ids, [&json!(1), &json!(2), &json!(3), &json!(4)]);
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    let names: Vec<&str> = replies[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"purge") && names.contains(&"undo"));
    assert!(!names.iter().any(|name| name.contains("release")));
    // Updating or removing Deskit itself is the person's to do.
    assert!(
        !names
            .iter()
            .any(|name| name.contains("update") || name.contains("remove"))
    );
    let preview = &replies[2]["result"]["structuredContent"];
    assert_eq!(preview["selected"]["count"], 1, "{preview:#}");
    assert!(
        replies[3]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown tool")
    );
    assert!(
        home.exists("code/shop/node_modules"),
        "a preview must change nothing"
    );

    // A token belongs to the server that issued it: a new one refuses it.
    let token = preview["plan_token"].clone();
    let replies = home.mcp(&[call(1, "purge", json!({ "plan_token": token }))]);
    assert_eq!(replies[0]["result"]["isError"], true);
    assert!(home.exists("code/shop/node_modules"));

    // Preview and purge in one session, as a client would. The second call
    // needs the first one's token, so drive the server step by step.
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    let mut child = home
        .command(&["mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |message: Value| -> Value {
        writeln!(stdin, "{message}").unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let preview = ask(call(
        1,
        "purge_preview",
        json!({ "paths": ["~/code"], "min_age_days": 0 }),
    ));
    let token = preview["result"]["structuredContent"]["plan_token"].clone();
    let done = ask(call(2, "purge", json!({ "plan_token": token })));
    assert_eq!(
        done["result"]["structuredContent"]["held_count"], 1,
        "{done:#}"
    );
    assert!(!home.exists("code/shop/node_modules"));
    let undone = ask(call(3, "undo", json!({})));
    assert_eq!(undone["result"]["structuredContent"]["put_back_count"], 1);
    assert!(home.exists("code/shop/node_modules/pkg/index.js"));
    drop(stdin);
    assert!(child.wait().unwrap().success());

    // What the assistant did is in the same history the person sees.
    assert_eq!(home.json(&["history", "--json"])[0]["state"], "restored");
}

/// The skill and `llms.txt` tell agents which commands and options to use.
/// They are prose, so nothing else notices when a flag is renamed.
#[test]
fn the_agent_skill_and_llms_txt_only_name_things_that_exist() {
    let home = Home::new();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // A Windows checkout may have rewritten the line endings.
    let read = |file: &str| {
        fs::read_to_string(repo.join(file))
            .unwrap()
            .replace("\r\n", "\n")
    };
    let skill = read("skills/deskit/SKILL.md");
    let llms = read("llms.txt");

    let top = home.ok(&["--help"]);
    let commands = [
        "status",
        "doctor",
        "analyze",
        "clean",
        "purge",
        "uninstall",
        "installers",
        "undo",
        "history",
        "keep",
        "release",
        "completion",
        "update",
        "remove",
        "mcp",
    ];
    let mut help = top.clone();
    for command in commands {
        assert!(top.contains(command), "{command} is not a command any more");
        help.push_str(&home.ok(&[command, "--help"]));
    }
    help.push_str(&home.ok(&["keep", "add", "--help"]));

    for text in [&skill, &llms] {
        // Every `--option` mentioned is a real one.
        let mut rest = text.as_str();
        while let Some(start) = rest.find("--") {
            let option: String = rest[start..]
                .chars()
                .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                .collect();
            // `---` and a bare `--` are punctuation, not options.
            // Options of the programs that install Deskit, not of dkit.
            let of_another_tool = ["--git", "--marketplace"].contains(&option.as_str());
            if option
                .chars()
                .nth(2)
                .is_some_and(|c| c.is_ascii_lowercase())
                && !of_another_tool
            {
                assert!(
                    help.contains(&option),
                    "`{option}` is not an option of dkit"
                );
            }
            rest = &rest[start + option.len().max(2)..];
        }
        // Every `dkit <word>` names a real command.
        for part in text.split("dkit ").skip(1) {
            let word: String = part.chars().take_while(char::is_ascii_lowercase).collect();
            if !word.is_empty() {
                assert!(
                    commands.contains(&word.as_str()),
                    "`dkit {word}` is not a command"
                );
            }
        }
    }

    // The skill is found by its front matter.
    assert!(skill.starts_with("---\nname: deskit\ndescription: "));
    // Every local link in llms.txt leads somewhere.
    for part in llms.split("](").skip(1) {
        let target = part.split(')').next().unwrap();
        assert!(
            repo.join(target).exists(),
            "llms.txt links to missing {target}"
        );
    }
}

/// Runs on every system: where only the disk check exists the report is
/// short and says so.
#[test]
fn doctor_reports_on_a_throwaway_home_and_changes_nothing() {
    let home = Home::new();
    let agent = home.file("Library/LaunchAgents/com.example.agent.plist", 10);
    let settings = home.file("Library/Preferences/com.example.app.plist", 10);

    let report = home.json(&["doctor", "--json"]);
    let ids: Vec<&str> = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|check| check["id"].as_str().unwrap())
        .collect();
    if cfg!(target_os = "macos") {
        assert_eq!(
            ids,
            [
                "disk_space",
                "disk_health",
                "startup_items",
                "settings_files",
                "local_snapshots",
                "logs"
            ]
        );
        assert!(report["limits"].is_null());
        // The file is not a property list, and is reported as exactly that.
        let settings_check = &report["checks"][3];
        assert_eq!(settings_check["state"], "note", "{settings_check}");
        assert_eq!(settings_check["items"][0]["name"], "com.example.app.plist");
        // One that cannot be read is never called missing.
        assert_ne!(report["checks"][2]["state"], "note");
    } else {
        assert_eq!(ids, ["disk_space"]);
        assert!(report["limits"].as_str().unwrap().contains("macOS only"));
    }
    for check in report["checks"].as_array().unwrap() {
        let state = check["state"].as_str().unwrap();
        assert!(["ok", "note", "unknown"].contains(&state), "{check}");
        assert!(check["title"].is_string() && check["summary"].is_string());
        assert!(check["items"].is_array());
    }
    assert!(report["checked_unix"].as_u64().unwrap() > 1_700_000_000);

    let text = home.ok(&["doctor", "--plain"]);
    assert!(text.contains("Doctor") && text.contains("changes nothing"));
    assert!(text.contains("Disk space"), "{text}");
    assert!(!text.contains('\x1b') && !text.contains('!'));
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "too wide: {line}");
    }
    // Piped, it prints the same report without being asked to.
    assert!(home.ok(&["doctor"]).contains("Disk space"));
    assert!(
        home.ok(&["doctor", "--help"])
            .contains("no administrator rights")
    );

    // It only looked.
    assert_eq!(fs::read(&agent).unwrap(), vec![1u8; 10]);
    assert_eq!(fs::read(&settings).unwrap(), vec![1u8; 10]);
    assert!(!home.exists("Library/Application Support/Deskit"));
}

#[test]
fn dkit_on_its_own_prints_help_when_no_one_is_at_a_terminal() {
    let home = Home::new();
    let output = home.dkit(&[]);
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("Usage: dkit") && text.contains("clean"),
        "{text}"
    );
    // Never a full-screen view: nothing but plain text came out.
    assert!(!text.contains('\x1b'));
}

#[cfg(target_os = "macos")]
#[test]
fn uninstall_previews_removes_an_app_with_its_files_and_undoes_it() {
    let home = Home::new();
    // Fake apps in a folder of their own: the machine's real apps are never
    // listed, let alone touched.
    let apps = home.path.join("Apps");
    let with_apps = |args: &[&str]| {
        home.command(args)
            .env("DESKIT_APPLICATIONS_DIR", &apps)
            .output()
            .unwrap()
    };
    home.file("Apps/Chat.app/Contents/MacOS/Chat", 40_000);
    fs::write(
        apps.join("Chat.app/Contents/Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.example.chat</string>
</dict></plist>"#,
    )
    .unwrap();
    home.file("Library/Preferences/com.example.chat.plist", 10);
    home.file("Library/Caches/com.example.chat/blob", 10_000);
    home.file("Library/Preferences/com.example.other.plist", 10);
    let text = |output: Output| String::from_utf8(output.stdout).unwrap();
    let json = |output: Output| -> Value { serde_json::from_str(&text(output)).unwrap() };

    let listed = json(with_apps(&["uninstall", "--list", "--json"]));
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed:#}");
    assert_eq!(listed[0]["bundle_id"], "com.example.chat");
    assert_eq!(
        (&listed[0]["blocked"], &listed[0]["needs_admin"]),
        (&Value::Null, &false.into())
    );

    let preview = json(with_apps(&["uninstall", "chat", "--dry-run", "--json"]));
    assert_eq!(
        (&preview["dry_run"], &preview["item_count"]),
        (&true.into(), &3.into())
    );
    assert!(
        home.exists("Apps/Chat.app"),
        "a preview must change nothing"
    );
    assert!(text(with_apps(&["uninstall", "chat", "--dry-run"])).contains("Uninstall preview"));

    // Not without a go-ahead, and not an app that is not there.
    let refused = with_apps(&["uninstall", "chat"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--yes"));
    assert!(!with_apps(&["uninstall", "nope", "--yes"]).status.success());
    assert!(home.exists("Apps/Chat.app"));

    let done = json(with_apps(&["uninstall", "chat", "--yes", "--json"]));
    assert_eq!(done["moved_count"], 3, "{done:#}");
    assert_eq!(
        (&done["held_count"], &done["freed_count"]),
        (&2.into(), &1.into())
    );
    assert!(!home.exists("Apps/Chat.app"));
    assert!(!home.exists("Library/Preferences/com.example.chat.plist"));
    assert!(home.exists("Library/Preferences/com.example.other.plist"));

    let undone = json(with_apps(&["undo", "--json"]));
    assert_eq!(undone["restored_count"], 2);
    assert!(home.exists("Apps/Chat.app/Contents/Info.plist"));
    assert!(home.exists("Library/Preferences/com.example.chat.plist"));
}

#[test]
fn help_leads_with_the_name_and_ends_with_examples_that_are_real() {
    let home = Home::new();
    let help = home.ok(&["--help"]);
    assert!(help.contains("https://deskit.dev"), "{help}");
    assert!(help.find("deskit.dev").unwrap() < help.find("Usage:").unwrap());
    assert!(help.find("Examples:").unwrap() > help.find("Options:").unwrap());
    // What we lay out by hand must fit a narrow terminal; the rest wraps.
    let ours = help
        .lines()
        .take(4)
        .chain(help.lines().skip_while(|l| *l != "Examples:"));
    for line in ours {
        assert!(line.chars().count() <= 80, "too wide: {line}");
    }
    // Each example names a command and options that exist.
    for (command, option) in [
        ("clean", "--dry-run"),
        ("purge", "--dry-run"),
        ("installers", "--dry-run"),
        ("uninstall", "--dry-run"),
    ] {
        assert!(help.contains(&format!("dkit {command}")), "{command}");
        assert!(home.ok(&[command, "--help"]).contains(option), "{command}");
    }
    // The assistant note is short and promises nothing about limits; the
    // guide it points to does that.
    assert!(help.contains("With AI: add dkit mcp as an MCP server"));
    assert!(help.contains("https://github.com/deskitdev/deskit"));
    assert!(!help.contains("cannot delete anything"));
    assert!(
        home.ok(&["mcp", "--help"])
            .contains("Model Context Protocol")
    );
    // It is the assistant that runs it, so it is not listed as a command.
    let commands = &help[help.find("Commands:").unwrap()..help.find("Options:").unwrap()];
    assert!(
        !commands.contains("mcp") && commands.contains("release"),
        "{commands}"
    );
    // The banner belongs to the top level only.
    assert!(!home.ok(&["clean", "--help"]).contains("deskit.dev"));
}

/// A file that passes for a disk image: it ends with the 512-byte trailer
/// every compressed image has.
fn disk_image(home: &Home, relative: &str) -> PathBuf {
    let mut content = vec![7u8; 30_000];
    let mut trailer = [0u8; 512];
    trailer[..12].copy_from_slice(b"koly\0\0\0\x04\0\0\x02\0");
    content.extend(trailer);
    let path = home.path.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, content).unwrap();
    path
}

/// A file that passes for a macOS package: it starts with an archive header.
fn package(home: &Home, relative: &str) -> PathBuf {
    let mut content = b"xar!\0\x1c\0\x01".to_vec();
    content.extend([0u8; 5_000]);
    let path = home.path.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, content).unwrap();
    path
}

#[test]
fn installers_previews_holds_every_file_and_undo_returns_them() {
    let home = Home::new();
    disk_image(&home, "Downloads/Editor 2.1.dmg");
    package(&home, "Desktop/tool.pkg");
    home.file("Downloads/thesis.pdf", 100);

    // Files that arrived just now are listed but not selected, so a plain
    // run takes nothing.
    let preview = home.json(&["installers", "--dry-run", "--json"]);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["min_age_days"], 7);
    assert_eq!(preview["item_count"], 0, "{preview:#}");
    assert_eq!(preview["found"].as_array().unwrap().len(), 2);
    assert_eq!(preview["found"][0]["selected"], false);
    assert_eq!(preview["found"][0]["age_days"], 0);
    let done = home.json(&["installers", "--yes", "--json"]);
    assert_eq!(done["moved_count"], 0, "{done:#}");
    assert!(home.exists("Downloads/Editor 2.1.dmg") && home.exists("Desktop/tool.pkg"));

    let preview = home.json(&["installers", "--dry-run", "--min-age", "0", "--json"]);
    assert_eq!(preview["item_count"], 2, "{preview:#}");
    assert_eq!(preview["found"][0]["kind"], "disk-image");
    assert_eq!(preview["found"][0]["recovery"], "download");
    assert_eq!(preview["found"][1]["kind"], "mac-package");
    assert!(
        home.exists("Downloads/Editor 2.1.dmg"),
        "a preview must change nothing"
    );
    let text = home.ok(&["installers", "--dry-run", "--min-age", "0"]);
    assert!(text.contains("Installers preview"), "{text}");
    assert!(text.contains("~/Downloads/Editor 2.1.dmg") && text.contains("held 7 days"));
    assert!(!text.contains("thesis"));
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "too wide: {line}");
    }
    let text = home.ok(&["installers", "--dry-run"]);
    assert!(text.contains("Arrived in the last 7 days"), "{text}");

    // Not without a go-ahead, and never deleted outright.
    let error = home.fails(&["installers", "--min-age", "0"]);
    assert!(
        error.contains("--yes") && error.contains("Nothing was changed"),
        "{error}"
    );
    let error = home.fails(&["installers", "--json"]);
    assert!(error.trim_start().starts_with("{\"error\""), "{error}");
    for option in ["--release", "--hold"] {
        let error = home.fails(&["installers", "--yes", "--min-age", "0", option]);
        assert!(error.contains("unexpected argument"), "{error}");
    }
    assert!(home.exists("Downloads/Editor 2.1.dmg") && home.exists("Desktop/tool.pkg"));

    let done = home.json(&["installers", "--yes", "--min-age", "0", "--json"]);
    assert_eq!(done["moved_count"], 2, "{done:#}");
    assert_eq!(
        (&done["held_count"], &done["freed_count"]),
        (&2.into(), &0.into())
    );
    assert_eq!(done["released"], false);
    assert!(!home.exists("Downloads/Editor 2.1.dmg") && !home.exists("Desktop/tool.pkg"));
    assert!(home.exists("Downloads/thesis.pdf"));

    // The run reads like any other in the history, file by file.
    let run = done["run_id"].as_str().unwrap();
    assert_eq!(home.json(&["history", "--json"])[0]["state"], "held");
    let listed = home.ok(&["history", run]);
    assert!(
        listed.contains("~/Downloads/Editor 2.1.dmg") && listed.contains("held"),
        "{listed}"
    );
    assert!(!listed.contains("Editor 2.1.dmg/"), "a file, not a folder");
    let items = &home.json(&["history", run, "--json"])["items"];
    assert_eq!(items.as_array().unwrap().len(), 2);
    assert_eq!(items[0]["rule_id"], "disk-image");

    // One file by its path, then the rest.
    let undone = home.json(&["undo", run, "Desktop/tool.pkg", "--json"]);
    assert_eq!(
        (&undone["restored_count"], &undone["held_count"]),
        (&1.into(), &1.into())
    );
    assert!(home.exists("Desktop/tool.pkg") && !home.exists("Downloads/Editor 2.1.dmg"));
    assert_eq!(home.json(&["undo", "--json"])["restored_count"], 1);
    let back = fs::read(home.path.join("Downloads/Editor 2.1.dmg")).unwrap();
    assert_eq!(back.len(), 30_512);
    assert_eq!(home.json(&["history", run, "--json"])["state"], "restored");
}

#[test]
fn installers_leaves_alone_whatever_only_looks_like_one() {
    let home = Home::new();
    let real = disk_image(&home, "Downloads/real.dmg");
    // The right name with the wrong content.
    home.file("Downloads/renamed.dmg", 5_000);
    home.file("Downloads/empty.pkg", 0);
    home.file("Downloads/short.pkg", 4);
    // The right content with the wrong name, or in the wrong place.
    disk_image(&home, "Downloads/image.bin");
    disk_image(&home, "Downloads/setup.exe");
    disk_image(&home, "Downloads/older/deep.dmg");
    disk_image(&home, "Documents/kept.dmg");
    disk_image(&home, "elsewhere.dmg");
    // A folder with an installer's name.
    package(&home, "Downloads/bundle.mpkg/Contents/inner.pkg");
    // On the keep list.
    disk_image(&home, "Desktop/mine.dmg");
    home.ok(&["keep", "add", "Desktop/mine.dmg"]);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real, home.path.join("Desktop/link.dmg")).unwrap();

    let preview = home.json(&["installers", "--dry-run", "--min-age", "0", "--json"]);
    assert_eq!(preview["item_count"], 1, "{preview:#}");
    assert!(
        preview["found"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("real.dmg")
    );
    let reasons: Vec<(String, &str)> = preview["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|skipped| {
            let path = Path::new(skipped["path"].as_str().unwrap());
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, skipped["reason"].as_str().unwrap())
        })
        .collect();
    let wrong = "its content is not what its name says";
    let mut expected = vec![
        ("mine.dmg".to_string(), "on your keep list"),
        ("bundle.mpkg".to_string(), "is a folder, not a file"),
        ("empty.pkg".to_string(), wrong),
        ("renamed.dmg".to_string(), wrong),
        ("short.pkg".to_string(), wrong),
    ];
    if cfg!(unix) {
        expected.insert(0, ("link.dmg".to_string(), "is a symbolic link"));
    }
    assert_eq!(reasons, expected);

    let done = home.json(&["installers", "--yes", "--min-age", "0", "--json"]);
    assert_eq!(done["moved_count"], 1, "{done:#}");
    assert!(!real.exists());
    for kept in [
        "Downloads/renamed.dmg",
        "Downloads/empty.pkg",
        "Downloads/short.pkg",
        "Downloads/image.bin",
        "Downloads/setup.exe",
        "Downloads/older/deep.dmg",
        "Documents/kept.dmg",
        "elsewhere.dmg",
        "Downloads/bundle.mpkg/Contents/inner.pkg",
        "Desktop/mine.dmg",
    ] {
        assert!(home.exists(kept), "{kept}");
    }
    #[cfg(unix)]
    assert!(
        home.path
            .join("Desktop/link.dmg")
            .symlink_metadata()
            .is_ok()
    );

    let kinds = home.json(&["installers", "--kinds", "--json"]);
    assert!(
        kinds
            .as_array()
            .unwrap()
            .iter()
            .any(|kind| kind["id"] == "disk-image" && kind["extensions"][0] == "dmg")
    );
    assert!(
        home.ok(&["installers", "--kinds"])
            .contains(".dmg that ends with a disk image trailer")
    );
}

#[test]
fn completion_prints_a_script_for_each_shell_and_writes_nothing() {
    let home = Home::new();
    for shell in ["bash", "zsh", "fish", "powershell", "elvish"] {
        let script = home.ok(&["completion", shell]);
        assert!(script.len() > 1_000, "{shell}: {script}");
        for expected in ["dkit", "installers", "purge", "dry-run", "completion"] {
            assert!(script.contains(expected), "{shell} lacks {expected}");
        }
        // What the help text hides is not offered either.
        assert!(!script.contains("mcp"), "{shell}");
        assert!(!script.contains('\x1b'), "{shell}");
    }

    let unknown = home.dkit(&["completion", "tcsh"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(unknown.stdout.is_empty());
    let error = String::from_utf8(unknown.stderr).unwrap();
    assert!(
        error.contains("tcsh") && error.contains("possible values") && error.contains("zsh"),
        "{error}"
    );
    assert!(home.fails(&["completion"]).contains("<SHELL>"));
    let help = home.ok(&["completion", "--help"]);
    assert!(help.contains("no file is written"), "{help}");

    // It only printed: the home folder holds what the test put there.
    let left: Vec<_> = fs::read_dir(&home.path)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert_eq!(left, ["tmp"]);
    assert_eq!(fs::read_dir(home.path.join("tmp")).unwrap().count(), 0);
}

/// The files that let an assistant install Deskit are read by nothing else
/// here, so a slip in one would only show up for someone installing it.
#[test]
fn every_agent_package_starts_the_real_server_and_ships_the_skill() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = |file: &str| std::fs::read_to_string(root.join(file)).unwrap();
    let json = |file: &str| -> Value { serde_json::from_str(&text(file)).unwrap() };

    // Each assistant has its own manifest; all must start this binary's own
    // `mcp` command, under the same plugin name.
    let manifests = [
        ".claude-plugin/plugin.json",
        ".codex-plugin/plugin.json",
        "gemini-extension.json",
    ];
    for file in manifests {
        let manifest = json(file);
        assert_eq!(manifest["name"], "deskit", "{file}");
        let server = &manifest["mcpServers"]["deskit"];
        assert_eq!(server["command"], "dkit", "{file}");
        assert_eq!(server["args"], serde_json::json!(["mcp"]), "{file}");
        // A version, where one is given, is the version of the program.
        if let Some(version) = manifest.get("version") {
            assert_eq!(version, env!("CARGO_PKG_VERSION"), "{file}");
        }
    }
    let home = Home::new();
    assert!(
        home.ok(&["mcp", "--help"])
            .contains("Model Context Protocol")
    );

    // Installing fails unless a listing and its plugin agree on the name,
    // and each listing must point at the folder that holds `skills/`.
    let claude = &json(".claude-plugin/marketplace.json")["plugins"][0];
    assert_eq!(
        (&claude["name"], &claude["source"]),
        (&"deskit".into(), &"./".into())
    );
    let codex = &json(".agents/plugins/marketplace.json")["plugins"][0];
    assert_eq!(
        (&codex["name"], &codex["source"]["path"]),
        (&"deskit".into(), &"./".into())
    );
    assert_eq!(json(".codex-plugin/plugin.json")["skills"], "./skills/");

    // One copy of the skill, where every one of them looks for it, and
    // within the limits the Agent Skills format sets.
    let skill = text("skills/deskit/SKILL.md");
    let front = skill.split("---").nth(1).unwrap();
    assert!(front.contains("\nname: deskit\n"), "must match its folder");
    let description = front.split("description: ").nth(1).unwrap().trim();
    assert!((1..=1024).contains(&description.chars().count()));

    // A root `.mcp.json` would offer the server, against the real home, to
    // anyone who opens this repository in an assistant.
    assert!(!root.join(".mcp.json").exists() && !root.join("mcp.json").exists());

    // No address to scrape: a name and a profile link only.
    let listings = [
        ".claude-plugin/marketplace.json",
        ".agents/plugins/marketplace.json",
    ];
    for file in manifests.iter().chain(&listings) {
        assert!(!text(file).contains('@'), "{file}");
    }
}

/// A copy of the `dkit` under test inside the test's own home. `update` and
/// `remove` act on the program that is running, so they are only ever run
/// from such a copy, never from the one cargo built.
struct Copy<'a> {
    home: &'a Home,
    path: PathBuf,
    /// The copy as it was made, to show later that it was left alone.
    sum: String,
}

impl<'a> Copy<'a> {
    fn at(home: &'a Home, relative: &str) -> Self {
        // `dkit.exe` on Windows, which will not start it under another name,
        // and with the separators `dkit` will report it with.
        let path = home
            .path
            .join(format!("{relative}{}", std::env::consts::EXE_SUFFIX))
            .components()
            .collect::<PathBuf>();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_dkit"), &path).unwrap();
        let sum = deskit_core::update::checksum(&path).unwrap();
        Self { home, path, sum }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.home.command_for(&self.path, args);
        // Whatever the machine running the tests has set must not decide
        // where this copy seems to have come from, or reach the network.
        command
            .env_remove("CARGO_HOME")
            .env_remove("DESKIT_VERSION")
            .env("DESKIT_DOWNLOAD_BASE", self.home.path.join("no-release"));
        command
    }

    fn run(&self, args: &[&str], release: Option<&Path>) -> Output {
        let mut command = self.command(args);
        if let Some(release) = release {
            command.env("DESKIT_DOWNLOAD_BASE", base_of(release));
        }
        command.output().unwrap()
    }

    fn json(&self, args: &[&str], release: Option<&Path>) -> Value {
        let output = self.run(args, release);
        assert!(
            output.status.success(),
            "dkit {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn fails(&self, args: &[&str], release: Option<&Path>) -> String {
        let output = self.run(args, release);
        assert!(!output.status.success(), "dkit {args:?} should have failed");
        assert!(output.stdout.is_empty());
        String::from_utf8(output.stderr).unwrap()
    }

    fn untouched(&self) -> bool {
        deskit_core::update::checksum(&self.path).is_ok_and(|sum| sum == self.sum)
    }

    /// Whether it is now the program inside the fake release `name`.
    fn is_from(&self, name: &str) -> bool {
        let released = self
            .home
            .path
            .join(format!("{name}-stage"))
            .join(self.path.file_name().unwrap());
        deskit_core::update::checksum(&self.path).unwrap()
            == deskit_core::update::checksum(&released).unwrap()
    }

    /// Nothing an update makes along the way is left behind.
    fn no_leftovers(&self) {
        self.only_beside_it(&[]);
    }

    /// The same once it was replaced, when Windows keeps the program that was
    /// running beside the new one.
    fn no_leftovers_but_the_old_one(&self) {
        if !cfg!(windows) {
            return self.no_leftovers();
        }
        self.only_beside_it(&["dkit.exe.old"]);
        let old = self.path.with_file_name("dkit.exe.old");
        assert_eq!(deskit_core::update::checksum(&old).unwrap(), self.sum);
    }

    fn only_beside_it(&self, others: &[&str]) {
        let mut beside: Vec<_> = fs::read_dir(self.path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        beside.sort();
        let mut expected = vec![self.path.file_name().unwrap()];
        expected.extend(others.iter().map(std::ffi::OsStr::new));
        assert_eq!(beside, expected);
        let temp = self.home.path.join("tmp");
        assert_eq!(fs::read_dir(temp).unwrap().count(), 0);
    }
}

/// A release folder as `DESKIT_DOWNLOAD_BASE` takes it on each system.
fn base_of(release: &Path) -> String {
    if cfg!(windows) {
        release.display().to_string()
    } else {
        format!("file://{}", release.display())
    }
}

/// What a fake release's `dkit` is: a script that answers `--version`.
#[cfg(unix)]
fn write_fake_program(path: &Path, version: &str) {
    use std::os::unix::fs::PermissionsExt;

    fs::write(path, format!("#!/bin/sh\necho \"dkit {version}\"\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// The same on Windows, where only a real program can be started as one: two
/// lines of Rust, built by the compiler that built these tests.
#[cfg(windows)]
fn write_fake_program(path: &Path, version: &str) {
    let source = path.with_extension("rs");
    fs::write(
        &source,
        format!("fn main() {{\n    println!(\"dkit {version}\");\n}}\n"),
    )
    .unwrap();
    let built = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .args(["-C", "debuginfo=0", "-o"])
        .arg(path)
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    fs::remove_file(source).unwrap();
}

/// A link to a folder: a symbolic link, or on Windows a junction, which
/// needs no special rights.
fn link_folder(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        // `mklink` takes a `/` inside a path for the start of an option.
        let plain = |path: &Path| path.components().collect::<PathBuf>();
        let made = Command::new(r"C:\Windows\System32\cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(plain(link))
            .arg(plain(target))
            .output()
            .unwrap();
        assert!(made.status.success());
    }
}

/// A folder holding a release as the release workflow publishes it: the
/// archive for this system and its checksum. Built here, so no test
/// downloads anything.
fn fake_release(home: &Home, name: &str, version: &str) -> PathBuf {
    let file = deskit_core::update::asset().expect("a release exists for this system");
    let (dir, stage) = (
        home.path.join(name),
        home.path.join(format!("{name}-stage")),
    );
    fs::create_dir_all(&dir).unwrap();
    fs::create_dir_all(&stage).unwrap();
    let program = format!("dkit{}", std::env::consts::EXE_SUFFIX);
    write_fake_program(&stage.join(program), version);
    fs::write(stage.join("README.md"), "readme").unwrap();
    // Windows gets a .zip, as the workflow makes it there.
    let (tar, how) = if cfg!(windows) {
        (r"C:\Windows\System32\tar.exe", "-acf")
    } else {
        ("/usr/bin/tar", "-czf")
    };
    let packed = Command::new(tar)
        .arg(how)
        .arg(dir.join(file))
        .arg("-C")
        .arg(&stage)
        .arg(".")
        .status()
        .unwrap();
    assert!(packed.success());
    let sum = deskit_core::update::checksum(&dir.join(file)).unwrap();
    fs::write(dir.join(format!("{file}.sha256")), format!("{sum}\n")).unwrap();
    fs::write(dir.join("version.txt"), format!("{version}\n")).unwrap();
    dir
}

#[test]
fn update_checks_then_replaces_a_copy_that_stands_on_its_own() {
    let home = Home::new();
    let copy = Copy::at(&home, "bin/dkit");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&copy.path, fs::Permissions::from_mode(0o750)).unwrap();
    }
    let release = fake_release(&home, "release", "9.9.9");
    let current = env!("CARGO_PKG_VERSION");

    // Looking changes nothing, as JSON and as text.
    let found = copy.json(&["update", "--check", "--json"], Some(&release));
    assert_eq!(found["state"], "available", "{found:#}");
    assert_eq!(
        (&found["current"], &found["latest"], &found["origin"]),
        (&current.into(), &"9.9.9".into(), &"standalone".into())
    );
    assert_eq!(found["path"], copy.path.to_string_lossy().as_ref());
    let text = copy.run(&["update", "--check"], Some(&release));
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains("dkit 9.9.9 is available") && text.contains("nothing was changed"),
        "{text}"
    );
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "too wide: {line}");
    }
    assert!(copy.untouched());

    // Not without a go-ahead, and the refusal comes before any download.
    let error = copy.fails(&["update"], None);
    assert!(
        error.contains("--yes") && error.contains("Nothing was changed"),
        "{error}"
    );
    let error = copy.fails(&["update", "--json"], None);
    assert!(error.trim_start().starts_with("{\"error\""), "{error}");
    assert!(copy.untouched());
    copy.no_leftovers();

    let done = copy.json(&["update", "--yes", "--json"], Some(&release));
    assert_eq!(
        (&done["state"], &done["latest"]),
        (&"updated".into(), &"9.9.9".into()),
        "{done:#}"
    );
    assert!(copy.is_from("release"));
    // The program kept the permissions it had.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = copy.path.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o750);
    }
    let ran = Command::new(&copy.path).arg("--version").output().unwrap();
    assert_eq!(String::from_utf8(ran.stdout).unwrap(), "dkit 9.9.9\n");
    copy.no_leftovers_but_the_old_one();
}

#[test]
fn update_leaves_a_current_or_newer_copy_alone_unless_forced() {
    let home = Home::new();
    let copy = Copy::at(&home, "bin/dkit");
    let current = env!("CARGO_PKG_VERSION");
    let same = fake_release(&home, "same", current);
    let older = fake_release(&home, "older", "0.0.1");

    let done = copy.json(&["update", "--yes", "--json"], Some(&same));
    assert_eq!(done["state"], "up_to_date", "{done:#}");
    let text = copy.run(&["update", "--yes"], Some(&same));
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("is the latest release"), "{text}");
    assert_eq!(
        copy.json(&["update", "--check", "--json"], Some(&same))["state"],
        "up_to_date"
    );

    let done = copy.json(&["update", "--yes", "--json"], Some(&older));
    assert_eq!(
        (&done["state"], &done["latest"]),
        (&"ahead".into(), &"0.0.1".into())
    );
    assert!(copy.untouched());
    copy.no_leftovers();

    // Asked to, it installs the release whatever its version.
    let done = copy.json(&["update", "--yes", "--force", "--json"], Some(&same));
    assert_eq!(done["state"], "updated", "{done:#}");
    assert!(copy.is_from("same"));
    copy.no_leftovers_but_the_old_one();
}

#[test]
fn update_refuses_a_download_it_cannot_check() {
    let home = Home::new();
    let copy = Copy::at(&home, "bin/dkit");
    let release = fake_release(&home, "release", "9.9.9");
    let file = deskit_core::update::asset().unwrap();
    let published = release.join(format!("{file}.sha256"));

    // The checksum of something else, one that is not a checksum, an empty
    // file, and none at all.
    let other = copy.sum.clone();
    let cases = [
        (
            Some(other.as_str()),
            "does not match its published checksum",
        ),
        (Some("abc123"), "is not a SHA-256 checksum"),
        (Some(""), "is not a SHA-256 checksum"),
        (None, "could not download the checksum"),
    ];
    for (content, reason) in cases {
        match content {
            Some(content) => fs::write(&published, content).unwrap(),
            None => fs::remove_file(&published).unwrap(),
        }
        let error = copy.fails(&["update", "--yes"], Some(&release));
        assert!(
            error.contains(reason) && error.contains("Nothing was changed."),
            "{content:?}: {error}"
        );
        // A check reads the version file only, so it has nothing to refuse.
        let report = copy.json(&["update", "--check", "--json"], Some(&release));
        assert_eq!(report["state"], "available", "{content:?}");
        assert!(copy.untouched(), "{content:?}");
        copy.no_leftovers();
    }

    // A release with no file for this system, and an archive without dkit.
    let error = copy.fails(&["update", "--yes"], None);
    assert!(error.contains("which version is the latest"), "{error}");
    let version_file = release.join("version.txt");
    fs::remove_file(release.join(file)).unwrap();
    let error = copy.fails(&["update", "--yes"], Some(&release));
    assert!(error.contains("could not download"), "{error}");

    // A check works from the version file alone, and without one, or with
    // one that is not a version, there is no answer to give.
    let report = copy.json(&["update", "--check", "--json"], Some(&release));
    assert_eq!(report["latest"], "9.9.9");
    fs::write(&version_file, "<html>not found</html>").unwrap();
    let error = copy.fails(&["update", "--check"], Some(&release));
    assert!(error.contains("does not say which version"), "{error}");
    fs::remove_file(&version_file).unwrap();
    let error = copy.fails(&["update", "--check"], Some(&release));
    assert!(error.contains("which version is the latest"), "{error}");

    // A release whose program is not the version it was announced as.
    let release = fake_release(&home, "release", "9.9.9");
    fs::write(release.join("version.txt"), "9.9.8\n").unwrap();
    let error = copy.fails(&["update", "--yes"], Some(&release));
    assert!(
        error.contains("says it is dkit 9.9.8") && error.contains("Nothing was changed."),
        "{error}"
    );
    assert!(copy.untouched());
    copy.no_leftovers();
    let release = fake_release(&home, "release", "9.9.9");
    fs::write(release.join(file), "not an archive").unwrap();
    let sum = deskit_core::update::checksum(&release.join(file)).unwrap();
    fs::write(&published, sum).unwrap();
    let error = copy.fails(&["update", "--yes"], Some(&release));
    assert!(error.contains("does not contain dkit"), "{error}");
    assert!(copy.untouched());
    copy.no_leftovers();

    // Built again with its own checksum, the same release installs.
    let release = fake_release(&home, "release", "9.9.9");
    let done = copy.json(&["update", "--yes", "--json"], Some(&release));
    assert_eq!(done["state"], "updated");
}

#[test]
fn update_leaves_a_homebrew_or_cargo_copy_to_them() {
    let home = Home::new();
    let release = fake_release(&home, "release", "9.9.9");
    for (place, origin, command) in [
        (
            "brew/Cellar/deskit/0.1.0/bin/dkit",
            "homebrew",
            "brew upgrade deskitdev/tap/deskit",
        ),
        (
            ".cargo/bin/dkit",
            "cargo",
            "cargo install --git https://github.com/deskitdev/deskit deskit",
        ),
    ] {
        let copy = Copy::at(&home, place);
        for args in [
            &["update", "--json"][..],
            &["update", "--yes", "--force", "--json"],
            &["update", "--check", "--json"],
        ] {
            // A release is on offer and must not even be looked at.
            let told = copy.json(args, Some(&release));
            assert_eq!(
                (&told["state"], &told["origin"], &told["command"]),
                (&"managed".into(), &origin.into(), &command.into()),
                "{told:#}"
            );
            assert!(told["latest"].is_null());
        }
        let text = copy.run(&["update"], None);
        assert!(text.status.success());
        let text = String::from_utf8(text.stdout).unwrap();
        assert!(
            text.contains(command) && text.contains("nothing was changed"),
            "{text}"
        );
        assert!(copy.untouched());
    }
    // Reached through a link, as Homebrew's own bin folder reaches it.
    #[cfg(unix)]
    {
        let real = home.path.join("brew/Cellar/deskit/0.1.0/bin/dkit");
        fs::create_dir_all(home.path.join("brew/bin")).unwrap();
        let link = home.path.join("brew/bin/dkit");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let output = home
            .command_for(&link, &["update", "--yes", "--json"])
            .env("DESKIT_DOWNLOAD_BASE", base_of(&release))
            .output()
            .unwrap();
        let told: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(told["state"], "managed", "{told:#}");
    }
    assert_eq!(fs::read_dir(home.path.join("tmp")).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn update_stops_at_a_folder_it_may_not_write_to() {
    use std::os::unix::fs::PermissionsExt;

    let home = Home::new();
    let copy = Copy::at(&home, "bin/dkit");
    let release = fake_release(&home, "release", "9.9.9");
    let folder = copy.path.parent().unwrap();
    fs::set_permissions(folder, fs::Permissions::from_mode(0o555)).unwrap();
    // An administrator may write anywhere, which leaves nothing to test.
    if fs::write(folder.join("probe"), "").is_ok() {
        fs::remove_file(folder.join("probe")).unwrap();
        fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }

    let error = copy.fails(&["update", "--yes"], Some(&release));
    assert!(
        error.contains("cannot write to")
            && error.contains("does not ask for administrator rights")
            && error.contains("Nothing was changed."),
        "{error}"
    );
    assert!(copy.untouched());
    // Looking needs no write access.
    let found = copy.json(&["update", "--check", "--json"], Some(&release));
    assert_eq!(found["state"], "available");

    fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
    copy.no_leftovers();
}

/// Everything Deskit keeps for one home: a run that holds something, a
/// keep list and a debug log. Returns the data folder.
fn deskit_files(home: &Home) -> PathBuf {
    home.file("code/shop/package.json", 2);
    home.file("code/shop/node_modules/pkg/index.js", 20_000);
    let done = home.json(&["purge", "code", "--yes", "--min-age", "0", "--json"]);
    assert_eq!(done["held_count"], 1, "{done:#}");
    home.ok(&["keep", "add", "code/client"]);
    home.ok(&["purge", "folders", "add", "code"]);
    let data = if cfg!(target_os = "macos") {
        home.path.join("Library/Application Support/Deskit")
    } else if cfg!(windows) {
        home.path.join("AppData").join("Local").join("Deskit")
    } else {
        home.path.join(".local/share/deskit")
    };
    assert!(data.join("runs").is_dir() && data.join("keep.txt").is_file());
    data
}

#[test]
fn remove_shows_what_it_would_delete_then_deletes_deskit_and_nothing_else() {
    let home = Home::new();
    let data = deskit_files(&home);
    let copy = Copy::at(&home, "bin/dkit");
    home.file("Documents/thesis.txt", 100);
    home.file(".zshrc", 50);

    let preview = copy.json(&["remove", "--dry-run", "--json"], None);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["data_dir"], data.to_string_lossy().as_ref());
    let whats: Vec<&str> = preview["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["what"].as_str().unwrap())
        .collect();
    assert_eq!(whats, ["runs", "keep_list", "purge_folders"], "{preview:#}");
    assert_eq!(
        (&preview["held_run_count"], &preview["held_count"]),
        (&1.into(), &1.into())
    );
    assert!(preview["held_bytes"].as_u64().unwrap() > 0);
    assert_eq!(
        (&preview["program"]["delete"], &preview["program"]["origin"]),
        // Windows will not delete a program that is running.
        (&cfg!(not(windows)).into(), &"standalone".into())
    );
    let text = copy.run(&["remove", "--dry-run"], None);
    let text = String::from_utf8(text.stdout).unwrap();
    for expected in [
        "nothing has been removed",
        "Held files and history",
        "Keep list",
        "Saved purge folders",
        "The dkit program",
        "1 run is holding 1 item",
        "ends undo for good",
        "`dkit undo`",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "too wide: {line}");
    }

    // Not without a go-ahead.
    let error = copy.fails(&["remove"], None);
    assert!(
        error.contains("--yes") && error.contains("Nothing was changed"),
        "{error}"
    );
    let error = copy.fails(&["remove", "--json"], None);
    assert!(error.trim_start().starts_with("{\"error\""), "{error}");
    assert!(
        copy.fails(&["remove", "--dry-run", "--yes"], None)
            .contains("cannot be used with")
    );
    assert!(copy.untouched() && data.join("runs").is_dir() && data.join("keep.txt").is_file());

    let done = copy.json(&["remove", "--yes", "--json"], None);
    assert_eq!(done["dry_run"], false);
    assert_eq!(done["removed"].as_array().unwrap().len(), 3, "{done:#}");
    assert_eq!(
        (&done["data_dir_removed"], &done["program_removed"]),
        (&true.into(), &cfg!(not(windows)).into())
    );
    assert!(done["failed"].as_array().unwrap().is_empty());
    assert!(!data.exists());
    assert_eq!(copy.path.exists(), cfg!(windows));
    // The folder the program was in is the person's, and stays.
    assert!(copy.path.parent().unwrap().is_dir());
    // What was held is gone with holding; everything else is as it was.
    assert!(!home.exists("code/shop/node_modules"));
    assert!(home.exists("code/shop/package.json"));
    assert_eq!(
        fs::read(home.path.join("Documents/thesis.txt"))
            .unwrap()
            .len(),
        100
    );
    assert_eq!(fs::read(home.path.join(".zshrc")).unwrap(), vec![1u8; 50]);
}

#[test]
fn remove_leaves_the_program_to_homebrew_or_cargo_and_says_how() {
    for (place, origin, command) in [
        (
            "brew/Cellar/deskit/0.1.0/bin/dkit",
            "homebrew",
            "brew uninstall deskitdev/tap/deskit",
        ),
        (".cargo/bin/dkit", "cargo", "cargo uninstall deskit"),
    ] {
        let home = Home::new();
        let data = deskit_files(&home);
        let copy = Copy::at(&home, place);

        let preview = copy.json(&["remove", "--dry-run", "--json"], None);
        assert_eq!(
            (
                &preview["program"]["delete"],
                &preview["program"]["origin"],
                &preview["program"]["command"]
            ),
            (&false.into(), &origin.into(), &command.into()),
            "{preview:#}"
        );
        let output = copy.run(&["remove", "--yes"], None);
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.contains("The dkit program stays") && text.contains(command),
            "{text}"
        );
        for line in text.lines() {
            assert!(line.chars().count() <= 80, "too wide: {line}");
        }
        assert!(!data.exists());
        assert!(copy.untouched());
    }
}

#[test]
fn remove_with_nothing_to_delete_says_so_and_needs_no_go_ahead() {
    let home = Home::new();
    let copy = Copy::at(&home, ".cargo/bin/dkit");
    let output = copy.run(&["remove"], None);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("Deskit has no files of its own on this machine."),
        "{text}"
    );
    assert!(copy.untouched());
    let told = copy.json(&["remove", "--json"], None);
    assert_eq!(told["dry_run"], true);
    assert!(told["items"].as_array().unwrap().is_empty());
    // Looking made nothing.
    assert!(!home.exists("Library/Application Support/Deskit"));
    assert!(!home.exists(".local/share/deskit"));
    assert!(!home.exists("AppData/Local/Deskit"));
}

#[test]
fn remove_never_goes_through_a_link_in_place_of_its_data_folder() {
    let home = Home::new();
    let data = deskit_files(&home);
    let copy = Copy::at(&home, "bin/dkit");
    // The data folder is moved to Documents and a link left in its place.
    let moved = home.path.join("Documents/moved");
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::rename(&data, &moved).unwrap();
    link_folder(&moved, &data);

    let done = copy.json(&["remove", "--yes", "--json"], None);
    // Windows leaves the program to the person, so there nothing at all is
    // left to delete, and the answer is the plan rather than an outcome.
    let left = if cfg!(windows) {
        assert_eq!(done["dry_run"], true, "{done:#}");
        assert!(done["items"].as_array().unwrap().is_empty(), "{done:#}");
        &done["left_alone"]
    } else {
        assert!(done["removed"].as_array().unwrap().is_empty(), "{done:#}");
        assert_eq!(done["data_dir_removed"], false);
        &done["failed"]
    };
    assert!(
        left[0]["reason"]
            .as_str()
            .unwrap()
            .contains("symbolic link")
    );
    assert!(moved.join("runs").is_dir() && moved.join("keep.txt").is_file());
    assert!(data.symlink_metadata().is_ok());
}

/// `cmd` and Windows PowerShell hand `~` over as it was typed.
#[cfg(windows)]
#[test]
fn a_tilde_typed_on_windows_is_the_home_folder() {
    let home = Home::new();
    home.file("code/big.bin", 50_000);
    for typed in ["~/code", r"~\code"] {
        let report = home.json(&["analyze", typed, "--json"]);
        assert_eq!(
            report["root"],
            home.path.join("code").to_string_lossy().as_ref(),
            "{report:#}"
        );
        assert_eq!(report["file_count"], 1);
    }
    home.ok(&["keep", "add", r"~\code"]);
    assert!(home.ok(&["keep"]).contains("~/code"));
}

#[test]
fn status_watch_prints_one_snapshot_per_line_and_stops_when_told() {
    let home = Home::new();
    let once = home.json(&["status", "--json", "--top", "2"]);

    let started = std::time::Instant::now();
    let output = home.dkit(&[
        "status",
        "--json",
        "--watch",
        "--interval",
        "0.3",
        "--count",
        "3",
        "--top",
        "2",
    ]);
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("every line is one JSON object"))
        .collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert!(text.ends_with('\n'));
    // Two gaps of the interval, after a first line that does not wait for one.
    assert!(started.elapsed() >= Duration::from_millis(600));
    let keys =
        |value: &Value| -> Vec<String> { value.as_object().unwrap().keys().cloned().collect() };
    for line in &lines {
        // The same shape as the one-off report, section by section.
        assert_eq!(keys(line), keys(&once));
        for section in ["host", "cpu", "memory"] {
            assert_eq!(keys(&line[section]), keys(&once[section]), "{section}");
        }
        assert!(line["cpu"]["cores"].as_u64().unwrap() > 0);
        assert!(line["top_processes"].as_array().unwrap().len() <= 2);
    }

    // Text is not repeated: the dashboard is the live view for a person.
    for args in [
        &["status", "--watch"][..],
        &["status", "--watch", "--plain"],
    ] {
        let error = home.fails(args);
        assert!(
            error.contains("needs --json") && error.contains("dkit status"),
            "{error}"
        );
    }
    // Too short to measure anything, and options that mean nothing alone.
    for interval in ["0.05", "0", "100000"] {
        let error = home.fails(&["status", "--json", "--watch", "--interval", interval]);
        assert!(error.contains("--interval"), "{interval}: {error}");
    }
    assert!(
        home.fails(&["status", "--json", "--count", "2"])
            .contains("--watch")
    );
    assert!(
        home.fails(&["status", "--json", "--interval", "1"])
            .contains("--watch")
    );
    assert!(
        !home
            .dkit(&["status", "--json", "--watch", "--count", "0"])
            .status
            .success()
    );
    let help = home.ok(&["status", "--help"]);
    assert!(
        help.contains("--watch") && help.contains("[default: 2]"),
        "{help}"
    );
}

/// What `dkit status --json --watch | head -n 1` does to it.
#[test]
fn status_watch_ends_quietly_when_its_reader_goes_away() {
    use std::io::{BufRead, BufReader, Read};
    use std::process::Stdio;

    let home = Home::new();
    let mut child = home
        .command(&["status", "--json", "--watch", "--interval", "0.2"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let first: Value = serde_json::from_str(&line).unwrap();
    assert!(first["memory"]["total_bytes"].as_u64().unwrap() > 0);
    drop(stdout);

    // It notices at its next line. Give it far longer than that, then stop
    // waiting so a mistake here cannot hang the tests.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() > deadline {
            child.kill().unwrap();
            panic!("still running after its reader went away");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut said = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut said)
        .unwrap();
    assert!(status.success(), "{status}: {said}");
    assert!(said.is_empty(), "{said}");
}

#[test]
fn debug_explains_on_stderr_and_leaves_stdout_as_it_was() {
    let home = Home::new();
    let cache = format!("{}/blob", app_cache());
    age(&home.file(&cache, 50_000), 30);
    home.file("code/old/package.json", 2);
    home.file("code/old/node_modules/pkg/index.js", 40_000);
    home.file("code/notes/node_modules/readme.txt", 10);
    home.ok(&["keep", "add", "code/kept"]);
    home.file("code/kept/package.json", 2);
    home.file("code/kept/node_modules/pkg/index.js", 10);
    disk_image(&home, "Downloads/Editor.dmg");
    home.file("Downloads/renamed.dmg", 5_000);

    let run = |args: &[&str]| -> (String, String) {
        let output = home.dkit(args);
        assert!(output.status.success(), "{args:?}");
        (
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    // Each line is marked and timed, so it can be told from anything else.
    let lines = |log: &str| {
        for line in log.lines() {
            assert!(line.starts_with("debug ") && line.contains("s  "), "{line}");
        }
    };

    // Without the option nothing at all is said on stderr.
    for args in [
        &["clean", "--dry-run", "--json"][..],
        &["purge", "code", "--dry-run", "--json", "--min-age", "0"],
        &["installers", "--dry-run", "--json", "--min-age", "0"],
        &["doctor", "--json"],
        &["history", "--json"],
    ] {
        let (quiet, nothing) = run(args);
        assert!(nothing.is_empty(), "{args:?}: {nothing}");

        let mut with: Vec<&str> = args.to_vec();
        with.push("--debug");
        let (out, log) = run(&with);
        let (plain, told): (Value, Value) = (
            serde_json::from_str(&quiet).unwrap(),
            serde_json::from_str(&out).expect("stdout is still one JSON document"),
        );
        // The same report, give or take a time that was measured twice.
        let keys = |value: &Value| {
            value
                .as_object()
                .map(|map| map.keys().cloned().collect::<Vec<_>>())
        };
        assert_eq!(keys(&plain), keys(&told), "{args:?}");
        assert!(log.contains(env!("CARGO_PKG_VERSION")), "{log}");
        assert!(log.contains("env: home"), "{log}");
        lines(&log);
    }

    // What was considered, and why each thing was taken or left.
    let (_, log) = run(&["clean", "--dry-run", "--json", "--debug"]);
    assert!(
        log.contains("clean: rule ") && log.contains(" looks in "),
        "{log}"
    );
    assert!(log.contains("blob") || log.contains(app_cache().rsplit('/').next().unwrap()));
    assert!(log.contains("keep list: 1 entries"), "{log}");

    let (_, log) = run(&[
        "purge",
        "code",
        "--dry-run",
        "--plain",
        "--min-age",
        "0",
        "--debug",
    ]);
    assert!(log.contains("purge: looking in"), "{log}");
    assert!(
        log.contains("is node-modules") && log.contains("selected"),
        "{log}"
    );
    assert!(log.contains("no proof a tool made it"), "{log}");
    assert!(log.contains("skipped: on your keep list"), "{log}");

    let (_, log) = run(&["installers", "--dry-run", "--min-age", "0", "--debug"]);
    assert!(log.contains("installers: looking at the top of"), "{log}");
    assert!(log.contains("Editor.dmg is disk-image"), "{log}");
    assert!(
        log.contains("renamed.dmg skipped: its content is not what its name says"),
        "{log}"
    );

    // A real run says what moved into holding, and undo what came back.
    let (out, log) = run(&[
        "purge",
        "code",
        "--yes",
        "--json",
        "--min-age",
        "0",
        "--debug",
    ]);
    let done: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(done["moved_count"], 1, "{done:#}");
    assert!(
        log.contains("moved") && log.contains("into holding as item 0"),
        "{log}"
    );
    assert!(
        log.contains("1 moved, 0 of them freed at once, 1 held"),
        "{log}"
    );
    let (_, log) = run(&["undo", "--json", "--debug"]);
    assert!(log.contains("undo ") && log.contains("put back"), "{log}");
    let (_, log) = run(&[
        "purge",
        "code",
        "--yes",
        "--json",
        "--min-age",
        "0",
        "--hold",
        "--debug",
    ]);
    assert!(log.contains("into holding"), "{log}");
    let (_, log) = run(&["release", "--yes", "--json", "--debug"]);
    assert!(
        log.contains("release ") && log.contains("deleting 1 held items"),
        "{log}"
    );

    // An error is still the last word on stderr, after the log.
    let output = home.dkit(&["purge", "missing", "--dry-run", "--json", "--debug"]);
    assert!(!output.status.success() && output.stdout.is_empty());
    let said = String::from_utf8(output.stderr).unwrap();
    let last = said.lines().last().unwrap();
    assert!(last.starts_with("{\"error\""), "{said}");
    assert!(
        said.contains("debug ") && said.contains("failed: "),
        "{said}"
    );

    // Nothing here opened a view, so no log file was written.
    assert!(!home.exists("Library/Application Support/Deskit/debug.log"));
    assert!(!home.exists(".local/share/deskit/debug.log"));
    assert!(home.ok(&["--help"]).contains("--debug"));
}

/// System tools are only run on macOS so far, by `doctor`.
#[cfg(target_os = "macos")]
#[test]
fn debug_names_each_system_tool_that_was_run_and_how_long_it_took() {
    let home = Home::new();
    home.file("Library/Preferences/com.example.app.plist", 10);
    let output = home.dkit(&["doctor", "--json", "--debug"]);
    assert!(output.status.success());
    let _: Value = serde_json::from_slice(&output.stdout).unwrap();
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.contains("ran /usr/sbin/diskutil info / in "), "{log}");
    assert!(log.contains(" ms: "), "{log}");
    assert!(log.contains("doctor: disk_space is "), "{log}");
    assert!(log.contains("doctor: settings_files is Note"), "{log}");
}

fn node_project(home: &Home, folder: &str) {
    home.file(&format!("{folder}/package.json"), 2);
    home.file(&format!("{folder}/node_modules/pkg/index.js"), 20_000);
}

fn found_in(preview: &Value) -> Vec<String> {
    let mut projects: Vec<String> = preview["found"]
        .as_array()
        .unwrap()
        .iter()
        .map(|found| {
            let project = Path::new(found["project"].as_str().unwrap());
            project.file_name().unwrap().to_string_lossy().into_owned()
        })
        .collect();
    projects.sort();
    projects
}

#[test]
fn purge_with_no_folder_looks_in_the_saved_ones_and_says_so() {
    let home = Home::new();
    node_project(&home, "code/shop");
    node_project(&home, "work/api");
    node_project(&home, "other/blog");
    let path = |relative: &str| home.path.join(relative).to_string_lossy().into_owned();
    let preview = &["purge", "--dry-run", "--json", "--min-age", "0"][..];

    // Nothing saved: the folder dkit is run in, as before.
    let empty = home.json(&["purge", "folders", "--json"]);
    assert!(empty["paths"].as_array().unwrap().is_empty());
    assert!(
        home.ok(&["purge", "folders"])
            .contains("No folders are saved")
    );
    let here = home.json(preview);
    assert_eq!(here["looked_in"], "here");
    assert_eq!(found_in(&here), ["api", "blog", "shop"]);
    assert!(!home.ok(&["purge", "--dry-run"]).contains("saved folders"));

    // Saved once, relative to where it was typed, and not twice.
    let saved = home.json(&["purge", "folders", "add", "code", "work", "--json"]);
    assert_eq!(
        saved["added"],
        serde_json::json!([path("code"), path("work")])
    );
    assert_eq!(saved["paths"], saved["added"]);
    assert!(Path::new(saved["file"].as_str().unwrap()).ends_with("purge-folders.txt"));
    let again = home.json(&["purge", "folders", "add", "./code", "--json"]);
    assert!(again["added"].as_array().unwrap().is_empty());
    assert_eq!(again["unchanged"], serde_json::json!([path("code")]));
    let text = home.ok(&["purge", "folders"]);
    assert!(
        text.contains("~/code")
            && text.contains("~/work")
            && text.contains("dkit purge folders add"),
        "{text}"
    );
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "too wide: {line}");
    }

    // Now a bare purge looks there, from wherever it is run, and says so.
    let elsewhere = home.path.join("other/blog");
    let from_elsewhere = |args: &[&str]| -> String {
        let output = home.command(args).current_dir(&elsewhere).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let found: Value = serde_json::from_str(&from_elsewhere(preview)).unwrap();
    assert_eq!(found["looked_in"], "saved");
    assert_eq!(
        found["roots"],
        serde_json::json!([path("code"), path("work")])
    );
    assert_eq!(found_in(&found), ["api", "shop"]);
    let text = from_elsewhere(&["purge", "--dry-run", "--min-age", "0"]);
    assert!(
        text.contains("Looked in your saved folders: ~/code, ~/work"),
        "{text}"
    );
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "too wide: {line}");
    }

    // A folder that is named wins over the saved ones.
    let named = home.json(&["purge", "other", "--dry-run", "--json", "--min-age", "0"]);
    assert_eq!(named["looked_in"], "named");
    assert_eq!(found_in(&named), ["blog"]);

    // The real run reports the same folders, and takes only what is in them.
    let done = home.json(&["purge", "--yes", "--json", "--min-age", "0"]);
    assert_eq!(done["moved_count"], 2, "{done:#}");
    assert_eq!(
        done["roots"],
        serde_json::json!([path("code"), path("work")])
    );
    assert!(home.exists("other/blog/node_modules"));
    assert!(!home.exists("code/shop/node_modules") && !home.exists("work/api/node_modules"));
    home.ok(&["undo"]);
    let output = home.ok(&["purge", "--yes", "--min-age", "0"]);
    assert!(
        output.contains("Looked in your saved folders: ~/code, ~/work"),
        "{output}"
    );
    home.ok(&["undo"]);

    // Removed from the list, purge stops looking there.
    let removed = home.json(&["purge", "folders", "remove", "work", "nope", "--json"]);
    assert_eq!(removed["removed"], serde_json::json!([path("work")]));
    assert_eq!(removed["unchanged"], serde_json::json!([path("nope")]));
    assert_eq!(found_in(&home.json(preview)), ["shop"]);

    // Options for a purge do not mix with managing the list.
    assert!(
        home.fails(&["purge", "folders", "--dry-run"])
            .contains("unexpected argument")
    );
    assert!(home.fails(&["purge", "folders", "add"]).contains("<PATH>"));
    // A folder that really is called `folders` can still be named.
    node_project(&home, "folders/app");
    let named = home.json(&[
        "purge",
        "./folders",
        "--dry-run",
        "--json",
        "--min-age",
        "0",
    ]);
    assert_eq!(found_in(&named), ["app"]);
    assert!(
        home.ok(&["purge", "folders", "--help"])
            .contains("only a place to start looking")
    );
}

#[test]
fn a_saved_folder_gives_purge_nothing_it_would_not_have_otherwise() {
    let home = Home::new();
    node_project(&home, "code/shop");
    node_project(&home, "code/client");
    // The right name with nothing to prove it, and a project in a place
    // purge never enters.
    home.file("code/notes/node_modules/readme.txt", 10);
    node_project(&home, "code/.hidden/tool");
    home.ok(&["keep", "add", "code/client"]);
    let outside = tempfile::tempdir().unwrap();

    // Only a folder purge could be pointed at can be saved.
    assert!(
        home.fails(&["purge", "folders", "add", &outside.path().to_string_lossy()])
            .contains("outside")
    );
    assert!(
        home.fails(&["purge", "folders", "add", "missing"])
            .contains("does not exist")
    );
    assert!(
        home.fails(&["purge", "folders", "add", "code/shop/package.json"])
            .contains("not a directory")
    );
    assert!(
        home.json(&["purge", "folders", "--json"])["paths"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    home.ok(&["purge", "folders", "add", "code"]);
    let preview = home.json(&["purge", "--dry-run", "--json", "--min-age", "0"]);
    assert_eq!(found_in(&preview), ["shop"], "{preview:#}");
    assert_eq!(preview["skipped"][0]["reason"], "on your keep list");
    let done = home.json(&["purge", "--yes", "--json", "--min-age", "0"]);
    assert_eq!(done["moved_count"], 1, "{done:#}");
    for kept in [
        "code/client/node_modules",
        "code/notes/node_modules/readme.txt",
        "code/.hidden/tool/node_modules",
    ] {
        assert!(home.exists(kept), "{kept}");
    }
    home.ok(&["undo"]);

    // The file can be edited by hand. A line that leads outside home is not
    // searched, and one that is not a full path stops the purge.
    let file = home.json(&["purge", "folders", "--json"])["file"]
        .as_str()
        .unwrap()
        .to_string();
    let outside_line = deskit_core::env::real_path(outside.path()).unwrap();
    let outside = Home {
        _dir: outside,
        path: outside_line.clone(),
    };
    node_project(&outside, "proj");
    let code = home.path.join("code");
    fs::write(
        &file,
        format!("{}\n{}\n", code.display(), outside_line.display()),
    )
    .unwrap();
    let preview = home.json(&["purge", "--dry-run", "--json", "--min-age", "0"]);
    assert_eq!(found_in(&preview), ["shop"]);
    assert_eq!(
        preview["saved_not_searched"][0]["path"],
        outside_line.to_string_lossy().as_ref()
    );
    assert!(
        preview["saved_not_searched"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("outside")
    );
    let text = home.ok(&["purge", "--dry-run", "--min-age", "0"]);
    assert!(
        text.contains("Not searched:") && text.contains("this is outside it"),
        "{text}"
    );
    assert!(outside_line.join("proj/node_modules").exists());

    fs::write(&file, format!("{}\ncode\n", code.display())).unwrap();
    let error = home.fails(&["purge", "--dry-run"]);
    assert!(
        error.contains("line 2 of your saved purge folders") && error.contains("dkit purge <path>"),
        "{error}"
    );
    // Naming a folder still works while the file is wrong.
    assert_eq!(
        found_in(&home.json(&["purge", "code", "--dry-run", "--json", "--min-age", "0"])),
        ["shop"]
    );
}

#[test]
fn a_saved_folder_that_has_gone_does_not_stop_the_others() {
    let home = Home::new();
    node_project(&home, "code/shop");
    node_project(&home, "old/site");
    home.ok(&["purge", "folders", "add", "code", "old"]);
    fs::remove_dir_all(home.path.join("old")).unwrap();

    let preview = home.json(&["purge", "--dry-run", "--json", "--min-age", "0"]);
    assert_eq!(found_in(&preview), ["shop"]);
    assert_eq!(
        preview["saved_not_searched"][0]["path"],
        home.path.join("old").to_string_lossy().as_ref()
    );
    let text = home.ok(&["purge", "--dry-run", "--min-age", "0"]);
    assert!(
        text.contains("Not searched: ~/old (path does not exist)"),
        "{text}"
    );
    let listed = home.ok(&["purge", "folders"]);
    assert!(listed.contains("~/old  path does not exist"), "{listed}");

    // With none left to search it says so and does not fall back to
    // wherever it happens to be run.
    fs::remove_dir_all(home.path.join("code")).unwrap();
    node_project(&home, "here/app");
    let error = home.fails(&["purge", "--yes", "--min-age", "0"]);
    assert!(
        error.contains("none of your saved folders can be searched")
            && error.contains("Nothing was changed"),
        "{error}"
    );
    assert!(home.exists("here/app/node_modules"));

    // A folder that is gone can still be taken off the list.
    let removed = home.json(&["purge", "folders", "remove", "old", "code", "--json"]);
    assert_eq!(removed["removed"].as_array().unwrap().len(), 2);
    assert_eq!(
        home.json(&["purge", "--dry-run", "--json"])["looked_in"],
        "here"
    );
}

#[test]
fn an_assistant_can_use_the_saved_folders_but_not_change_them() {
    use serde_json::json;

    let home = Home::new();
    node_project(&home, "code/shop");
    node_project(&home, "other/blog");
    let call = |id: u64, name: &str, arguments: Value| {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        })
    };

    // Nothing saved and nothing named: it has to ask.
    let replies = home.mcp(&[call(1, "purge_preview", json!({ "min_age_days": 0 }))]);
    assert_eq!(replies[0]["result"]["isError"], true, "{replies:#?}");
    assert!(
        replies[0]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no saved folders"),
        "{replies:#?}"
    );

    home.ok(&["purge", "folders", "add", "code"]);
    let replies = home.mcp(&[
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        call(2, "purge_preview", json!({ "min_age_days": 0 })),
        call(
            3,
            "purge_preview",
            json!({ "paths": ["~/other"], "min_age_days": 0 }),
        ),
        call(4, "purge_folders_add", json!({ "paths": ["~/other"] })),
    ]);
    let saved = &replies[1]["result"]["structuredContent"];
    assert_eq!(saved["roots_from"], "saved_folders", "{saved:#}");
    assert_eq!(saved["selected"]["count"], 1);
    assert!(
        saved["selected"]["folders"][0]["path"]
            .as_str()
            .unwrap()
            .contains("shop")
    );
    let named = &replies[2]["result"]["structuredContent"];
    assert_eq!(named["roots_from"], "paths");
    assert!(
        named["selected"]["folders"][0]["path"]
            .as_str()
            .unwrap()
            .contains("blog")
    );
    // No tool edits the list, under any name.
    assert!(
        replies[3]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown tool")
    );
    for tool in replies[0]["result"]["tools"].as_array().unwrap() {
        let name = tool["name"].as_str().unwrap();
        assert!(
            !name.contains("folder") && !name.contains("saved"),
            "{name}"
        );
    }
    let list = home.json(&["purge", "folders", "--json"]);
    assert_eq!(list["paths"].as_array().unwrap().len(), 1);
}

/// Marks `folder` (Desktop or Documents) as held by iCloud Drive, the way
/// the system does.
fn icloud_holds(home: &Home, folder: &str) {
    let drive = home
        .path
        .join("Library")
        .join("Mobile Documents")
        .join("com~apple~CloudDocs");
    fs::create_dir_all(drive.join(folder)).unwrap();
}

#[test]
fn purge_leaves_folders_a_cloud_service_keeps_in_sync() {
    use serde_json::json;

    let home = Home::new();
    node_project(&home, "code/shop");
    node_project(&home, "Dropbox/site");
    node_project(&home, "Dropbox-notes/site");
    node_project(&home, "Documents/work/api");
    icloud_holds(&home, "Documents");

    let preview = home.json(&["purge", "--dry-run", "--min-age", "0", "--json"]);
    assert_eq!(found_in(&preview), ["shop", "site"], "{preview:#}");
    let left: Vec<(String, &str)> = preview["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|skipped| {
            let path = Path::new(skipped["path"].as_str().unwrap());
            (
                path.file_name().unwrap().to_string_lossy().into_owned(),
                skipped["synced_by"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        left,
        [
            ("Documents".to_string(), "iCloud Drive"),
            ("Dropbox".to_string(), "Dropbox")
        ]
    );
    assert_eq!(
        preview["skipped"][1]["reason"],
        "kept in sync by Dropbox, so it was not looked in"
    );
    let text = home.ok(&["purge", "--dry-run", "--min-age", "0"]);
    assert!(
        text.contains("Synced folders, left alone")
            && text.contains("~/Documents  iCloud Drive")
            && text.contains("~/Dropbox  Dropbox"),
        "{text}"
    );
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "too wide: {line}");
    }

    // Named outright, such a folder is refused with the reason, whether as
    // a place to look or as one to save.
    for args in [
        ["purge", "Dropbox/site", "--dry-run"].as_slice(),
        &["purge", "Documents", "--yes"],
        &["purge", "code", "Dropbox", "--yes", "--min-age", "0"],
        &["purge", "folders", "add", "Documents/work"],
    ] {
        let error = home.fails(args);
        assert!(
            error.contains("is kept in sync by") && error.contains("other devices"),
            "{args:?}: {error}"
        );
    }
    assert!(home.exists("code/shop/node_modules"));

    // A real run takes what is outside them and nothing else.
    let done = home.json(&["purge", "--yes", "--min-age", "0", "--json"]);
    assert_eq!(done["moved_count"], 2, "{done:#}");
    assert!(!home.exists("code/shop/node_modules"));
    assert!(!home.exists("Dropbox-notes/site/node_modules"));
    assert!(home.exists("Dropbox/site/node_modules/pkg/index.js"));
    assert!(home.exists("Documents/work/api/node_modules/pkg/index.js"));

    // An assistant is told the same, and is refused the same way.
    home.ok(&["undo"]);
    let call = |id: u64, name: &str, arguments: Value| {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        })
    };
    let replies = home.mcp(&[
        call(
            1,
            "purge_preview",
            json!({ "paths": ["~"], "min_age_days": 0 }),
        ),
        call(2, "purge_preview", json!({ "paths": ["~/Dropbox/site"] })),
    ]);
    let preview = &replies[0]["result"]["structuredContent"];
    assert_eq!(preview["selected"]["count"], 2, "{preview:#}");
    assert_eq!(preview["left_alone"][0]["synced_by"], "iCloud Drive");
    assert_eq!(preview["left_alone"][1]["synced_by"], "Dropbox");
    assert_eq!(replies[1]["result"]["isError"], true);
    assert!(
        replies[1]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("kept in sync by Dropbox"),
        "{:#}",
        replies[1]
    );
}

#[test]
fn installers_leaves_a_desktop_that_a_cloud_service_keeps_in_sync() {
    use serde_json::json;

    let home = Home::new();
    disk_image(&home, "Downloads/Editor.dmg");
    package(&home, "Desktop/tool.pkg");
    icloud_holds(&home, "Desktop");

    let preview = home.json(&["installers", "--dry-run", "--min-age", "0", "--json"]);
    assert_eq!(preview["item_count"], 1, "{preview:#}");
    assert_eq!(preview["folders"].as_array().unwrap().len(), 1);
    assert_eq!(preview["skipped"][0]["synced_by"], "iCloud Drive");
    assert_eq!(
        preview["skipped"][0]["reason"],
        "is kept in sync by iCloud Drive, so it was not looked in"
    );
    let text = home.ok(&["installers", "--dry-run", "--min-age", "0"]);
    assert!(
        text.contains("Synced folders, left alone") && text.contains("~/Desktop  iCloud Drive"),
        "{text}"
    );

    let done = home.json(&["installers", "--yes", "--min-age", "0", "--json"]);
    assert_eq!(done["moved_count"], 1, "{done:#}");
    assert!(!home.exists("Downloads/Editor.dmg") && home.exists("Desktop/tool.pkg"));

    let replies = home.mcp(&[json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "installers_preview", "arguments": { "min_age_days": 0 } },
    })]);
    let preview = &replies[0]["result"]["structuredContent"];
    assert_eq!(preview["selected"]["count"], 0, "{preview:#}");
    assert_eq!(preview["left_alone"][0]["synced_by"], "iCloud Drive");
}

/// A fake app in the test's own applications folder.
#[cfg(target_os = "macos")]
fn fake_app(home: &Home, name: &str, id: &str) {
    home.file(&format!("Apps/{name}.app/Contents/MacOS/{name}"), 40_000);
    fs::write(
        home.path
            .join(format!("Apps/{name}.app/Contents/Info.plist")),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{id}</string>
</dict></plist>"#
        ),
    )
    .unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn uninstall_takes_several_apps_in_one_run_or_none_of_them() {
    let home = Home::new();
    fake_app(&home, "Chat", "com.example.chat");
    fake_app(&home, "Notes Pro", "org.sample.notes");
    fake_app(&home, "Clock", "com.apple.clock");
    home.file("Library/Preferences/com.example.chat.plist", 10);
    home.file("Library/Caches/com.example.chat/blob", 10_000);
    home.file("Library/Preferences/org.sample.notes.plist", 10);
    home.file("Library/Preferences/com.example.other.plist", 10);
    let untouched = || {
        home.exists("Apps/Chat.app")
            && home.exists("Apps/Notes Pro.app")
            && home.exists("Library/Preferences/com.example.chat.plist")
            && home.exists("Library/Preferences/org.sample.notes.plist")
            && !home.exists("Library/Application Support/Deskit/runs")
    };

    let preview = home.json(&[
        "uninstall",
        "chat",
        "org.sample.notes",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["item_count"], 5, "{preview:#}");
    let plans = preview["apps"].as_array().unwrap();
    assert_eq!(plans.len(), 2);
    assert_eq!(plans[0]["app"]["name"], "Chat");
    assert_eq!(plans[1]["app"]["bundle_id"], "org.sample.notes");
    assert_eq!(
        (&plans[0]["item_count"], &plans[1]["item_count"]),
        (&3.into(), &2.into())
    );
    assert_eq!(
        preview["total_bytes"].as_u64().unwrap(),
        plans[0]["total_bytes"].as_u64().unwrap() + plans[1]["total_bytes"].as_u64().unwrap()
    );
    let text = home.ok(&["uninstall", "Chat", "Notes Pro", "--dry-run"]);
    assert!(
        text.contains("Chat · com.example.chat")
            && text.contains("Notes Pro · org.sample.notes")
            && text.contains("5 items in 2 apps"),
        "{text}"
    );
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "too wide: {line}");
    }
    // One app named keeps the shape it has always had.
    let one = home.json(&["uninstall", "chat", "--dry-run", "--json"]);
    assert!(
        one.get("apps").is_none() && one["app"]["name"] == "Chat",
        "{one:#}"
    );
    assert!(untouched(), "a preview must change nothing");

    // Any one that cannot be found, told apart or removed stops them all.
    let missing = home.fails(&["uninstall", "chat", "nope", "Notes Pro", "--yes"]);
    assert!(missing.contains("no app named `nope`"), "{missing}");
    let two = home.fails(&["uninstall", "nope", "chat", "neither", "--yes"]);
    assert!(two.contains("`nope`") && two.contains("`neither`"), "{two}");
    let blocked = home.fails(&["uninstall", "chat", "Clock", "Notes Pro", "--yes"]);
    assert!(
        blocked.contains("Clock cannot be removed: it is part of macOS.")
            && blocked.contains("Nothing was changed."),
        "{blocked}"
    );
    let preview = home.ok(&["uninstall", "chat", "Clock", "--dry-run"]);
    assert!(
        preview.contains("Nothing would be removed: Clock cannot be"),
        "{preview}"
    );
    let unasked = home.fails(&["uninstall", "chat", "Notes Pro"]);
    assert!(
        unasked.contains("dkit uninstall Chat \"Notes Pro\" --yes"),
        "{unasked}"
    );
    assert!(untouched());

    // Both go in one run, and one undo brings both back.
    let done = home.json(&["uninstall", "chat", "Notes Pro", "--yes", "--json"]);
    assert_eq!(done["moved_count"], 5, "{done:#}");
    assert_eq!(
        (&done["held_count"], &done["freed_count"]),
        (&4.into(), &1.into())
    );
    assert!(!home.exists("Apps/Chat.app") && !home.exists("Apps/Notes Pro.app"));
    assert!(!home.exists("Library/Preferences/org.sample.notes.plist"));
    assert!(home.exists("Library/Preferences/com.example.other.plist"));
    assert!(home.exists("Apps/Clock.app"));
    let history = home.json(&["history", "--json"]);
    assert_eq!(history.as_array().unwrap().len(), 1, "{history:#}");
    let report = home.ok(&["history", done["run_id"].as_str().unwrap()]);
    assert!(
        report.contains("Chat.app") && report.contains("Notes Pro.app"),
        "{report}"
    );

    assert_eq!(home.json(&["undo", "--json"])["restored_count"], 4);
    assert!(home.exists("Apps/Chat.app/Contents/Info.plist"));
    assert!(home.exists("Apps/Notes Pro.app/Contents/Info.plist"));
    assert!(home.exists("Library/Preferences/org.sample.notes.plist"));
}

/// A repeat `dkit analyze` within a day of a full count reads again only the
/// folders that may have changed, and says so in its JSON, its text and to
/// an assistant; `--fresh` counts everything. The folders here were all made
/// moments ago, so none is settled and every one is read again: which ones
/// are taken from the saved tree is for the core's tests, which can set the
/// clock. Only on Unix: elsewhere a repeat is a full count.
#[test]
fn a_repeat_analyze_says_when_it_is_a_quick_rescan() {
    use serde_json::json;

    let home = Home::new();
    // A tree is kept only for a folder of 2,000 folders or more.
    for i in 0..2_000 {
        fs::create_dir_all(home.path.join(format!("big/{:02}/{i}", i % 40))).unwrap();
    }
    home.file("big/00/0/data.bin", 50_000);
    let full = home.json(&["analyze", "big", "--json"]);
    assert_eq!(full["from_saved"], false);
    assert!(full.get("rescan").is_none(), "{full:#}");

    // A change at the top, so the saved result is not the answer.
    home.file("big/one.bin", 1_000);
    let quick = home.json(&["analyze", "big", "--json"]);
    assert_eq!(quick["from_saved"], false);
    if !cfg!(unix) {
        assert!(quick.get("rescan").is_none(), "{quick:#}");
        return;
    }
    let rescan = &quick["rescan"];
    assert_eq!(rescan["full_scan_unix"], full["scanned_unix"], "{quick:#}");
    let number = |key: &str| rescan[key].as_u64().unwrap();
    // The folder asked about is always read, and counted among those read.
    assert!(number("folders_read") >= 1, "{rescan}");
    assert_eq!(
        number("folders_reused") + number("folders_read"),
        quick["dir_count"].as_u64().unwrap() + 1,
        "{quick:#}"
    );

    // Asked again at once: that report, saved, and still saying how it was
    // made.
    let saved = home.json(&["analyze", "big", "--json"]);
    assert_eq!(saved["from_saved"], true);
    assert_eq!(saved["rescan"], quick["rescan"]);
    let text = home.ok(&["analyze", "big"]);
    let said = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        said.contains("From a scan under a minute ago that read ")
            && said.contains("folders again; the rest is from the full count under a minute ago.")
            && said.contains("A file that only grew or shrank in place may be missed.")
            && said.contains("`--fresh` counts everything."),
        "{text}"
    );

    // Another change: another quick rescan, which builds on the same full
    // count rather than on the quick one.
    home.file("big/two.bin", 1_000);
    let text = home.ok(&["analyze", "big"]);
    let said = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[2].starts_with("  Read "), "{text}");
    assert!(
        said.contains("folders again; the rest is from the full count under a minute ago."),
        "{text}"
    );
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "too wide: {line}");
    }

    let replies = home.mcp(&[json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "analyze", "arguments": { "path": "~/big" } },
    })]);
    let answer = &replies[0]["result"]["structuredContent"];
    assert_eq!(answer["rescan"]["full_scan_unix"], full["scanned_unix"]);
    let note = answer["rescan_note"].as_str().unwrap();
    assert!(
        note.contains("grew or shrank in place") && note.contains("fresh: true"),
        "{note}"
    );

    // --fresh counts everything, and finds what the quick rescan found.
    let fresh = home.json(&["analyze", "big", "--json", "--fresh"]);
    assert_eq!(fresh["from_saved"], false);
    assert!(fresh.get("rescan").is_none(), "{fresh:#}");
    for key in ["total_bytes", "file_count", "dir_count"] {
        assert_eq!(fresh[key], answer[key], "{key}");
    }
    assert!(
        home.mcp(&[json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "analyze", "arguments": { "path": "~/big" } },
        })])[0]["result"]["structuredContent"]
            .get("rescan_note")
            .is_none()
    );
}

#[test]
fn analyze_marks_what_purge_covers_for_people_scripts_and_assistants() {
    use serde_json::json;

    let home = Home::new();
    node_project(&home, "code/web");
    home.file("code/web/src/main.js", 100);
    // The right name with nothing to prove it, and a synced project.
    home.file("code/notes/node_modules/readme.txt", 10);
    node_project(&home, "Dropbox/site");

    let report = home.json(&["analyze", "code/web", "--json"]);
    let marks: Vec<(&str, &Value)> = report["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| (entry["name"].as_str().unwrap(), &entry["covered_by"]))
        .collect();
    let of = |name: &str| marks.iter().find(|(n, _)| *n == name).unwrap().1;
    assert_eq!(
        of("node_modules"),
        &json!({
            "command": "purge", "id": "node-modules",
            "name": "Node packages", "on_by_default": true,
        })
    );
    assert!(
        of("src").is_null() && of("package.json").is_null(),
        "{report:#}"
    );
    for unmarked in ["code/notes", "Dropbox/site"] {
        let report = home.json(&["analyze", unmarked, "--json"]);
        let entries = report["entries"].as_array().unwrap();
        assert!(
            entries
                .iter()
                .all(|entry| entry.get("covered_by").is_none()),
            "{report:#}"
        );
    }

    let text = home.ok(&["analyze", "code/web"]);
    let said = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        text.contains("node_modules/  purge: node-modules")
            && said.contains("does not mean they would be removed now")
            && said.contains("`dkit purge <folder> --dry-run` shows that."),
        "{text}"
    );
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "too wide: {line}");
    }
    assert!(!home.ok(&["analyze", "code/notes"]).contains("Marked"));

    // The command it points at agrees.
    let preview = home.json(&["purge", "code", "--dry-run", "--min-age", "0", "--json"]);
    assert_eq!(found_in(&preview), ["web"]);

    let replies = home.mcp(&[json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "analyze", "arguments": { "path": "~/code/web" } },
    })]);
    let entries = replies[0]["result"]["structuredContent"]["entries"]
        .as_array()
        .unwrap();
    let marked: Vec<&str> = entries
        .iter()
        .filter(|entry| entry["covered_by"]["command"] == "purge")
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert_eq!(marked, ["node_modules"]);
    // Looking changed nothing.
    assert!(home.exists("code/web/node_modules/pkg/index.js"));
}
