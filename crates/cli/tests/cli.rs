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
        let mut command = Command::new(env!("CARGO_BIN_EXE_dkit"));
        command
            .args(args)
            .current_dir(&self.path)
            .env("HOME", &self.path)
            .env("USERPROFILE", &self.path)
            .env("TMPDIR", self.path.join("tmp"))
            .env("LOCALAPPDATA", self.path.join("AppData/Local"))
            .env("APPDATA", self.path.join("AppData/Roaming"))
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CACHE_HOME")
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
