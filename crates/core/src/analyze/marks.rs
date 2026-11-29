//! Marking what the cleanup commands know about, so a person looking at
//! what fills a folder can see which entries `dkit clean` or `dkit purge`
//! covers.
//!
//! Nothing here keeps a list of its own. A mark comes from asking the same
//! code that plans a clean (the rules' patterns and the guard) or a purge
//! (the kinds, where a build folder may be, and the proof each kind needs).
//!
//! A mark says that a rule or kind covers the location. It does not say the
//! entry would be removed now: a rule can be off by default or wait for an
//! age, a project can be too recently active, and the keep list still wins.
//! Only the command's own preview answers that.

use std::path::Path;

use serde::Serialize;

use super::{Listing, Report};
use crate::clean::{self, Coverage};
use crate::cloud::Cloud;
use crate::env::Env;
use crate::purge;

/// The cleanup command that covers an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Command {
    Clean,
    Purge,
}

/// What covers an entry: which command, and which of its rules or kinds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Covered {
    pub command: Command,
    /// The cleanup rule's id, or the purge kind's.
    pub id: String,
    pub name: String,
    /// False for a cleanup rule that only runs when asked for with
    /// `--include`. Purge has no such switch, so its kinds are always true.
    pub on_by_default: bool,
}

/// Decides, one entry at a time, whether a cleanup command covers it.
#[derive(Debug, Clone)]
pub struct Marker {
    env: Env,
    clean: Coverage,
    cloud: Cloud,
}

impl Marker {
    /// A marker for the rules built into Deskit on this system.
    pub fn new(env: &Env) -> Self {
        Self::with_rules(&clean::rules::builtin(), env)
            .expect("built-in rules are checked by tests")
    }

    /// A marker for `rules`, which fails only if they do not parse.
    pub fn with_rules(rules: &[clean::Rule], env: &Env) -> crate::Result<Self> {
        Ok(Self {
            env: env.clone(),
            clean: Coverage::new(rules, env)?,
            cloud: Cloud::detect(env),
        })
    }

    /// What covers the entry at `path`, if anything does. `path` must have
    /// its links resolved, as the entries of a scanned folder have.
    ///
    /// Cheap enough to ask of every entry in a folder: a cleanup rule is
    /// matched by the path alone, and only a folder with the name of a
    /// purge kind has anything looked up, which is that kind's proof.
    pub fn covering(&self, path: &Path, is_dir: bool) -> Option<Covered> {
        if let Some(rule) = self.clean.rule_for(path) {
            return Some(Covered {
                command: Command::Clean,
                id: rule.id.clone(),
                name: rule.name.clone(),
                on_by_default: rule.default,
            });
        }
        // A build folder is a real folder; a link to one is not taken.
        if !is_dir {
            return None;
        }
        let kind = purge::covering(&self.env, &self.cloud, path)?;
        Some(Covered {
            command: Command::Purge,
            id: kind.id.to_string(),
            name: kind.name.to_string(),
            on_by_default: true,
        })
    }

    /// Marks the entries of a finished report.
    pub fn mark(&self, report: &mut Report) {
        for entry in &mut report.entries {
            entry.covered_by = self.covering(&entry.path, entry.is_dir);
        }
    }

    /// Marks the rows of one folder as it is opened. No walk and no sizes
    /// are involved, so this does not wait for a scan.
    pub fn mark_listing(&self, listing: &mut Listing) {
        for row in &mut listing.rows {
            row.covered_by = self.covering(&row.path, row.is_dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::SystemTime;

    use super::super::{Options, list, scan};
    use super::*;
    use crate::env::real_path;

    const RULES: &str = r#"
        [[rule]]
        id = "app-caches"
        name = "App caches"
        description = "Rebuilt when needed."
        category = "caches"
        recovery = "automatic"
        paths = ["~/.cache/*"]
        exclude = ["~/.cache/models", "~/.cache/huge"]

        [[rule]]
        id = "model-downloads"
        name = "Downloaded models"
        description = "Fetched again when needed."
        category = "caches"
        recovery = "download"
        paths = ["~/.cache/huge"]
        default = false

        [[rule]]
        id = "old-logs"
        name = "Old logs"
        description = "Logs older than a year."
        category = "logs"
        recovery = "automatic"
        paths = ["~/.local/state/*/log"]
        min_age_days = 365

        [[rule]]
        id = "overreach"
        name = "A rule that reaches too far"
        description = "The guard refuses what it names."
        category = "caches"
        recovery = "automatic"
        paths = ["~/Documents/*", "~/.ssh/*", "~/.config/*", "~/top"]
    "#;

    struct Home {
        _dir: tempfile::TempDir,
        path: PathBuf,
    }

    impl Home {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = real_path(dir.path()).unwrap();
            Self { _dir: dir, path }
        }

        fn file(&self, relative: &str) -> PathBuf {
            let path = self.path.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, [1u8; 64]).unwrap();
            path
        }

        fn env(&self) -> Env {
            Env::new(&self.path)
        }

        fn marker(&self) -> Marker {
            Marker::with_rules(&clean::rules::parse(RULES).unwrap(), &self.env()).unwrap()
        }

        /// The mark on `relative`, as `command:id` and whether it is on.
        fn mark(&self, relative: &str) -> Option<(String, bool)> {
            let path = self.path.join(relative);
            let is_dir = path.symlink_metadata().is_ok_and(|meta| meta.is_dir());
            self.marker().covering(&path, is_dir).map(|covered| {
                let command = match covered.command {
                    Command::Clean => "clean",
                    Command::Purge => "purge",
                };
                (format!("{command}:{}", covered.id), covered.on_by_default)
            })
        }
    }

    fn on(mark: &str) -> Option<(String, bool)> {
        Some((mark.to_string(), true))
    }

    #[test]
    fn a_cache_folder_is_marked_with_the_rule_that_covers_it() {
        let home = Home::new();
        home.file(".cache/browser/data");
        home.file(".cache/models/weights.bin");
        home.file(".cache/huge/blob");
        home.file(".cache/loose.tmp");
        home.file(".local/state/app/log/today.log");
        home.file(".local/state/app/data/db");

        assert_eq!(home.mark(".cache/browser"), on("clean:app-caches"));
        // A file is covered like a folder is.
        assert_eq!(home.mark(".cache/loose.tmp"), on("clean:app-caches"));
        // Left out by the rule's own exclusions, and covered by no other.
        assert_eq!(home.mark(".cache/models"), None);
        // Covered by a rule that is off by default, and the mark says so.
        assert_eq!(
            home.mark(".cache/huge"),
            Some(("clean:model-downloads".to_string(), false))
        );
        // Covered although far too new to be removed: a mark is about the
        // location, and the preview says what would go now.
        assert_eq!(home.mark(".local/state/app/log"), on("clean:old-logs"));
        let name = home
            .marker()
            .covering(&home.path.join(".cache/browser"), true);
        assert_eq!(name.unwrap().name, "App caches");

        // Near misses: the folder that holds the covered ones, something
        // inside a covered one, a sibling, and a name that only looks alike.
        for path in [
            ".cache",
            ".cache/browser/data",
            ".local/state/app",
            ".local/state/app/data",
            ".local/state/app/log/today.log",
            ".cache-old/browser",
            ".local/state/app/logs",
        ] {
            assert_eq!(home.mark(path), None, "{path}");
        }
    }

    #[test]
    fn a_guarded_location_is_never_marked_whatever_a_rule_says() {
        let home = Home::new();
        for path in [
            "Documents/thesis/chapter.txt",
            "Documents/notes.txt",
            ".ssh/id_ed25519",
            ".config/app/settings.json",
            "top/file",
        ] {
            home.file(path);
        }
        for path in [
            "Documents/thesis",
            "Documents/notes.txt",
            ".ssh/id_ed25519",
            ".config/app",
            // Too close to the top of home for a clean to take.
            "top",
        ] {
            assert_eq!(home.mark(path), None, "{path}");
        }
    }

    #[test]
    fn a_build_folder_is_marked_only_with_its_proof_and_only_where_purge_may_go() {
        let home = Home::new();
        home.file("code/web/package.json");
        home.file("code/web/node_modules/pkg/index.js");
        home.file("code/tool/Cargo.toml");
        home.file("code/tool/target/CACHEDIR.TAG");
        home.file("Documents/work/api/.venv/pyvenv.cfg");
        // The right name without the proof.
        home.file("notes/node_modules/readme.txt");
        home.file("code/other/Cargo.toml");
        home.file("code/other/target/notes.txt");
        // Names that only look alike.
        home.file("code/web/node_modules_old/pkg/index.js");
        home.file("code/web/Node_Modules/pkg/index.js");
        // Proof and all, but where purge does not go.
        home.file("package.json");
        home.file("node_modules/pkg/index.js");
        home.file(".config/app/package.json");
        home.file(".config/app/node_modules/pkg/index.js");
        home.file("code/web/node_modules/pkg/package.json");
        home.file("code/web/node_modules/pkg/node_modules/dep/x.js");
        // In a folder a cloud service keeps in sync.
        home.file("Dropbox/site/package.json");
        home.file("Dropbox/site/node_modules/pkg/index.js");

        assert_eq!(home.mark("code/web/node_modules"), on("purge:node-modules"));
        assert_eq!(home.mark("code/tool/target"), on("purge:rust-target"));
        // Under Documents, where purge works and a clean never does.
        assert_eq!(
            home.mark("Documents/work/api/.venv"),
            on("purge:python-venv")
        );
        for path in [
            "notes/node_modules",
            "code/other/target",
            "code/web/node_modules_old",
            "node_modules",
            ".config/app/node_modules",
            "code/web/node_modules/pkg/node_modules",
            "Dropbox/site/node_modules",
            // The project itself, and a file with a kind's name.
            "code/web",
            "code/web/package.json",
        ] {
            assert_eq!(home.mark(path), None, "{path}");
        }
        // Where letter case is ignored this is the same folder as
        // `node_modules`, and written this way it is still not a kind.
        assert_eq!(home.mark("code/web/Node_Modules"), None);
        // Once the proof goes, so does the mark.
        fs::remove_file(home.path.join("code/web/package.json")).unwrap();
        assert_eq!(home.mark("code/web/node_modules"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_never_marked() {
        use std::os::unix::fs::symlink;

        let home = Home::new();
        home.file("elsewhere/data");
        home.file("code/web/package.json");
        home.file("code/real/node_modules/pkg/x.js");
        fs::create_dir_all(home.path.join(".cache")).unwrap();
        symlink(home.path.join("elsewhere"), home.path.join(".cache/linked")).unwrap();
        symlink(
            home.path.join("code/real/node_modules"),
            home.path.join("code/web/node_modules"),
        )
        .unwrap();
        assert_eq!(home.mark(".cache/linked"), None);
        assert_eq!(home.mark("code/web/node_modules"), None);
    }

    #[test]
    fn marks_agree_with_what_a_clean_and_a_purge_would_plan() {
        let home = Home::new();
        for path in [
            ".cache/browser/data",
            ".cache/models/weights.bin",
            ".cache/huge/blob",
            ".local/state/app/log/today.log",
            "Documents/notes.txt",
            ".config/app/settings.json",
            "code/web/package.json",
            "code/web/node_modules/pkg/index.js",
            "code/tool/Cargo.toml",
            "code/tool/target/CACHEDIR.TAG",
            "notes/node_modules/readme.txt",
        ] {
            home.file(path);
        }
        let env = home.env();
        let rules = clean::rules::parse(RULES).unwrap();
        let marker = home.marker();

        // Every item a clean would list is marked under the same rule, and
        // nothing the guard made it leave is marked at all.
        let mut rules_with_no_age = rules.clone();
        for rule in &mut rules_with_no_age {
            rule.min_age_days = 0;
        }
        let plan = clean::plan(
            &rules_with_no_age,
            &env,
            &clean::Options::default(),
            SystemTime::now(),
        )
        .unwrap();
        let mut items = 0;
        for group in &plan.groups {
            for item in &group.items {
                let covered = marker.covering(&item.path, item.is_dir).unwrap();
                assert_eq!(
                    (covered.command, covered.id.as_str(), covered.on_by_default),
                    (Command::Clean, group.rule_id.as_str(), group.selected),
                    "{}",
                    item.path.display()
                );
                items += 1;
            }
        }
        assert_eq!(items, 3);
        assert!(!plan.skipped.is_empty());
        for skipped in &plan.skipped {
            assert_eq!(marker.covering(&skipped.path, true), None);
        }

        // And every folder a purge would find is marked under its kind.
        let options = purge::Options {
            min_idle_days: 0,
            ..purge::Options::default()
        };
        let found = purge::plan(
            std::slice::from_ref(&home.path),
            &env,
            &options,
            SystemTime::now(),
        )
        .unwrap();
        assert_eq!(found.found.len(), 2);
        for folder in &found.found {
            let covered = marker.covering(&folder.path, true).unwrap();
            assert_eq!(
                (covered.command, covered.id.as_str()),
                (Command::Purge, folder.kind)
            );
        }
    }

    #[test]
    fn a_report_and_a_listing_carry_the_marks_and_marking_changes_nothing_else() {
        let home = Home::new();
        home.file("code/web/package.json");
        home.file("code/web/node_modules/pkg/index.js");
        home.file("code/web/src/main.js");
        let project = home.path.join("code/web");
        let marker = home.marker();

        let mut report = scan(&project, &Options::default()).unwrap();
        assert!(
            report
                .entries
                .iter()
                .all(|entry| entry.covered_by.is_none())
        );
        let before: Vec<(String, u64)> = report
            .entries
            .iter()
            .map(|entry| (entry.name.clone(), entry.bytes))
            .collect();
        marker.mark(&mut report);
        let marks: Vec<(&str, Option<&str>)> = report
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.name.as_str(),
                    entry.covered_by.as_ref().map(|covered| covered.id.as_str()),
                )
            })
            .collect();
        let mut sorted = marks.clone();
        sorted.sort();
        assert_eq!(
            sorted,
            [
                ("node_modules", Some("node-modules")),
                ("package.json", None),
                ("src", None)
            ]
        );
        let after: Vec<(String, u64)> = report
            .entries
            .iter()
            .map(|entry| (entry.name.clone(), entry.bytes))
            .collect();
        assert_eq!(before, after);

        // In JSON the field is there only where there is a mark.
        let json = serde_json::to_value(&report).unwrap();
        let entries = json["entries"].as_array().unwrap();
        let marked: Vec<_> = entries
            .iter()
            .filter(|entry| entry.get("covered_by").is_some())
            .collect();
        assert_eq!(marked.len(), 1);
        assert_eq!(
            marked[0]["covered_by"],
            serde_json::json!({
                "command": "purge",
                "id": "node-modules",
                "name": "Node packages",
                "on_by_default": true,
            })
        );

        let mut listing = list(&project).unwrap();
        marker.mark_listing(&mut listing);
        let marked: Vec<&str> = listing
            .rows
            .iter()
            .filter(|row| row.covered_by.is_some())
            .map(|row| row.name.as_str())
            .collect();
        assert_eq!(marked, ["node_modules"]);
    }

    #[test]
    fn the_built_in_rules_make_a_marker_on_every_system() {
        let env = Env::new(crate::env::abs("/home/sam"));
        for text in [
            clean::rules::MACOS,
            clean::rules::LINUX,
            clean::rules::WINDOWS,
        ] {
            let rules = clean::rules::parse(text).unwrap();
            let marker = Marker::with_rules(&rules, &env).unwrap();
            assert_eq!(
                marker.covering(&crate::env::abs("/home/sam/Documents/thesis"), true),
                None
            );
        }
        let _ = Marker::new(&env);
    }
}
