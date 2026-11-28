//! Cleanup planning.
//!
//! [`plan`] works out what the rules would remove and how much space that
//! frees. It only reads the filesystem. Removing anything is a separate step
//! that acts on a finished [`Plan`], so what is shown is exactly what happens.

mod execute;
pub(crate) mod guard;
mod pattern;
pub mod rules;

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde::Serialize;

pub use self::execute::execute;
use self::guard::Guard;
use self::pattern::Pattern;
pub use self::rules::{Category, Rule};
use crate::env::{Env, real_path};
use crate::fsutil::measure;
use crate::held::Recovery;
use crate::{Error, Result};

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Rule ids to run even though they are off by default.
    pub include: Vec<String>,
    /// Rule ids to leave out.
    pub skip: Vec<String>,
    /// Do not look at rules that are not selected. Their groups come back
    /// empty, which saves measuring folders nobody asked about: a large
    /// off-by-default cache can take longer to measure than everything else.
    pub selected_only: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    /// Space freed by the selected rules.
    pub total_bytes: u64,
    /// Top-level items the selected rules would remove.
    pub item_count: u64,
    /// One entry per rule, in rule-file order, including rules that found
    /// nothing and rules that are not selected.
    pub groups: Vec<Group>,
    /// Things a rule matched that were left alone, and why.
    pub skipped: Vec<Skipped>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Group {
    pub rule_id: String,
    pub name: String,
    pub description: String,
    pub category: Category,
    pub recovery: Recovery,
    /// False when the rule is off by default or was skipped; its items are
    /// listed but not counted in the plan totals.
    pub selected: bool,
    pub bytes: u64,
    pub file_count: u64,
    /// Largest first.
    pub items: Vec<Item>,
    /// Folders this rule covers that could not be opened, so anything in
    /// them is missing from `items`.
    pub unreadable: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub path: PathBuf,
    pub bytes: u64,
    pub is_dir: bool,
    pub file_count: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Skipped {
    pub rule_id: String,
    pub path: PathBuf,
    pub reason: String,
}

/// Works out what `rules` would remove. Nothing is modified.
///
/// `now` is passed in so age limits can be tested.
pub fn plan(rules: &[Rule], env: &Env, options: &Options, now: SystemTime) -> Result<Plan> {
    plan_with_progress(rules, env, options, now, &mut |_| {})
}

/// Like [`plan`], calling `on_rule` as work on each rule begins so a UI can
/// say what is being looked at.
pub fn plan_with_progress(
    rules: &[Rule],
    env: &Env,
    options: &Options,
    now: SystemTime,
    on_rule: &mut dyn FnMut(&Rule),
) -> Result<Plan> {
    for id in options.include.iter().chain(&options.skip) {
        if !rules.iter().any(|r| &r.id == id) {
            return Err(Error::UnknownRule(id.clone()));
        }
    }

    let guard = Guard::new(env);
    let mut plan = Plan {
        total_bytes: 0,
        item_count: 0,
        groups: Vec::with_capacity(rules.len()),
        skipped: Vec::new(),
    };
    // Real paths already claimed, so overlapping rules never count space twice.
    let mut claimed: Vec<PathBuf> = Vec::new();

    for rule in rules {
        let invalid = |why: String| Error::InvalidRules(format!("rule `{}`: {why}", rule.id));
        let excludes = rule
            .exclude
            .iter()
            .map(|p| Pattern::parse(p).map_err(invalid))
            .collect::<Result<Vec<_>>>()?;
        let selected = !options.skip.contains(&rule.id)
            && (rule.default || options.include.contains(&rule.id));
        let mut group = Group {
            rule_id: rule.id.clone(),
            name: rule.name.clone(),
            description: rule.description.clone(),
            category: rule.category,
            recovery: rule.recovery,
            selected,
            bytes: 0,
            file_count: 0,
            items: Vec::new(),
            unreadable: Vec::new(),
        };
        let max_age = Duration::from_secs(u64::from(rule.min_age_days) * 86_400);
        if options.selected_only && !selected {
            plan.groups.push(group);
            continue;
        }
        on_rule(rule);

        for text in &rule.paths {
            let pattern = Pattern::parse(text).map_err(invalid)?;
            let resolved = pattern.resolve(env);
            group.unreadable.extend(resolved.unreadable);
            for candidate in resolved.paths {
                if excludes.iter().any(|e| e.matches(env, &candidate)) {
                    continue;
                }
                let mut skip = |reason: &str| {
                    plan.skipped.push(Skipped {
                        rule_id: rule.id.clone(),
                        path: candidate.clone(),
                        reason: reason.to_string(),
                    });
                };

                let Ok(meta) = candidate.symlink_metadata() else {
                    continue; // vanished since it was listed
                };
                if meta.file_type().is_symlink() {
                    skip("is a symbolic link");
                    continue;
                }
                // Judge the item by where it really lives, in case a folder
                // above it is a link pointing somewhere else.
                let real = candidate
                    .parent()
                    .and_then(|parent| real_path(parent).ok())
                    .zip(candidate.file_name())
                    .map(|(parent, name)| parent.join(name));
                let Some(real) = real else {
                    skip("its location could not be verified");
                    continue;
                };
                if let Err(reason) = guard.check(&real) {
                    skip(reason);
                    continue;
                }
                if let Some(reason) = env.kept(&real) {
                    skip(reason);
                    continue;
                }
                if claimed
                    .iter()
                    .any(|c| real.starts_with(c) || c.starts_with(&real))
                {
                    continue;
                }

                let measured = measure(&real);
                let age = measured
                    .newest
                    .and_then(|newest| now.duration_since(newest).ok());
                if rule.min_age_days > 0 && !age.is_some_and(|age| age >= max_age) {
                    continue;
                }
                let idle = Duration::from_secs(u64::from(rule.idle_minutes) * 60);
                if rule.idle_minutes > 0 && !age.is_some_and(|age| age >= idle) {
                    skip("changed moments ago, so its app is probably running");
                    continue;
                }

                group.bytes += measured.bytes;
                group.file_count += measured.file_count;
                group.items.push(Item {
                    path: real.clone(),
                    bytes: measured.bytes,
                    is_dir: meta.is_dir(),
                    file_count: measured.file_count,
                });
                claimed.push(real);
            }
        }

        group
            .items
            .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        if group.selected {
            plan.total_bytes += group.bytes;
            plan.item_count += group.items.len() as u64;
        }
        plan.groups.push(group);
    }

    Ok(plan)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;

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

        fn file(&self, relative: &str, len: usize) -> PathBuf {
            let path = self.path.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, vec![1u8; len]).unwrap();
            path
        }

        fn env(&self) -> Env {
            Env::new(&self.path)
        }

        /// Every file under home, to prove planning changes nothing.
        fn listing(&self) -> Vec<PathBuf> {
            fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
                for entry in fs::read_dir(dir).unwrap().flatten() {
                    let path = entry.path();
                    let is_real_dir = path.symlink_metadata().unwrap().is_dir();
                    out.push(path.clone());
                    if is_real_dir {
                        walk(&path, out);
                    }
                }
            }
            let mut out = Vec::new();
            walk(&self.path, &mut out);
            out.sort();
            out
        }
    }

    fn rules(toml: &str) -> Vec<Rule> {
        rules::parse(toml).unwrap()
    }

    fn run(home: &Home, toml: &str) -> Plan {
        plan(
            &rules(toml),
            &home.env(),
            &Options::default(),
            SystemTime::now(),
        )
        .unwrap()
    }

    fn names(group: &Group) -> Vec<String> {
        group
            .items
            .iter()
            .map(|i| i.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    const CACHES: &str = r#"
        [[rule]]
        id = "caches"
        name = "Caches"
        description = "d"
        category = "caches"
        recovery = "automatic"
        paths = ["~/Library/Caches/*"]
        exclude = ["~/Library/Caches/com.apple.*"]
    "#;

    #[test]
    fn plans_matches_largest_first_and_changes_nothing() {
        let home = Home::new();
        home.file("Library/Caches/small/a", 10_000);
        home.file("Library/Caches/big/a", 300_000);
        home.file("Library/Caches/big/deep/b", 200_000);
        home.file("Library/Caches/loose.db", 50_000);
        home.file("Library/Caches/com.apple.Safari/x", 900_000);
        home.file("Documents/thesis.txt", 100);
        let before = home.listing();

        let plan = run(&home, CACHES);

        let group = &plan.groups[0];
        assert_eq!(names(group), ["big", "loose.db", "small"]);
        assert!(group.items[0].is_dir && !group.items[1].is_dir);
        assert_eq!(group.items[0].file_count, 2);
        assert_eq!(group.file_count, 4);
        assert!(
            group.bytes >= 560_000 && group.bytes < 900_000,
            "{}",
            group.bytes
        );
        assert_eq!(plan.total_bytes, group.bytes);
        assert_eq!(plan.item_count, 3);
        assert!(plan.skipped.is_empty());
        assert_eq!(home.listing(), before);
    }

    #[test]
    fn a_rule_cannot_reach_protected_folders() {
        let home = Home::new();
        home.file("Documents/thesis.txt", 5_000);
        home.file(".ssh/id_ed25519", 400);
        home.file("Library/Keychains/login.keychain-db", 9_000);
        home.file("Library/Other/x", 10);

        let plan = run(
            &home,
            r#"
            [[rule]]
            id = "evil"
            name = "Evil"
            description = "d"
            category = "caches"
            recovery = "automatic"
            paths = ["~/Documents/*", "~/.ssh/*", "~/Library/Keychains", "~/Library/*", "~/Library"]
            "#,
        );

        // `~/Library/Other` is two levels down and holds nothing protected, so
        // it is the only thing a rule this broad can reach.
        assert_eq!(names(&plan.groups[0]), ["Other"]);
        let reasons: Vec<(String, &str)> = plan
            .skipped
            .iter()
            .map(|s| {
                (
                    s.path
                        .strip_prefix(&home.path)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                    s.reason.as_str(),
                )
            })
            .collect();
        assert_eq!(
            reasons,
            [
                (
                    "Documents/thesis.txt".to_string(),
                    "inside a protected folder"
                ),
                (".ssh/id_ed25519".to_string(), "inside a protected folder"),
                ("Library/Keychains".to_string(), "inside a protected folder"),
                ("Library/Keychains".to_string(), "inside a protected folder"),
                (
                    "Library".to_string(),
                    "too close to the top of your home folder"
                ),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_cannot_redirect_a_rule_into_user_data() {
        use std::os::unix::fs::symlink;

        let home = Home::new();
        home.file("Documents/novel/chapter1.txt", 5_000);
        home.file("Library/Caches/real/x", 1_000);
        // A cache entry that is a link to user data.
        symlink(
            home.path.join("Documents/novel"),
            home.path.join("Library/Caches/sneaky"),
        )
        .unwrap();
        // A whole cache folder that is a link into user data.
        fs::create_dir_all(home.path.join("Other")).unwrap();
        symlink(home.path.join("Documents"), home.path.join("Other/Caches")).unwrap();

        let plan = run(
            &home,
            r#"
            [[rule]]
            id = "caches"
            name = "Caches"
            description = "d"
            category = "caches"
            recovery = "automatic"
            paths = ["~/Library/Caches/*", "~/Other/Caches/*"]
            "#,
        );

        assert_eq!(names(&plan.groups[0]), ["real"]);
        let reasons: Vec<&str> = plan.skipped.iter().map(|s| s.reason.as_str()).collect();
        assert_eq!(reasons, ["is a symbolic link", "inside a protected folder"]);
    }

    #[test]
    fn age_limit_keeps_recent_items() {
        let home = Home::new();
        let old = home.file("Library/Logs/old.log", 1_000);
        home.file("Library/Logs/new.log", 1_000);
        // A folder counts as recent if anything inside it is.
        let stale = home.file("Library/Logs/app/stale.log", 1_000);
        home.file("Library/Logs/app/fresh.log", 1_000);
        let now = SystemTime::now();
        let ten_days_ago = now - Duration::from_secs(10 * 86_400);
        for path in [&old, &stale] {
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(ten_days_ago)
                .unwrap();
        }

        let toml = r#"
            [[rule]]
            id = "logs"
            name = "Logs"
            description = "d"
            category = "logs"
            recovery = "automatic"
            paths = ["~/Library/Logs/*"]
            min_age_days = 7
        "#;
        let plan = plan(&rules(toml), &home.env(), &Options::default(), now).unwrap();
        assert_eq!(names(&plan.groups[0]), ["old.log"]);
    }

    const TWO_RULES: &str = r#"
        [[rule]]
        id = "caches"
        name = "Caches"
        description = "d"
        category = "caches"
        recovery = "automatic"
        paths = ["~/Library/Caches/*"]

        [[rule]]
        id = "trash"
        name = "Trash"
        description = "d"
        category = "trash"
        recovery = "never"
        paths = ["~/.Trash/*"]
        default = false
    "#;

    #[test]
    fn off_by_default_rules_are_listed_but_not_counted() {
        let home = Home::new();
        home.file("Library/Caches/app/x", 100_000);
        home.file(".Trash/old.zip", 400_000);
        let now = SystemTime::now();
        let with = |options: Options| plan(&rules(TWO_RULES), &home.env(), &options, now).unwrap();

        let default = with(Options::default());
        assert!(default.groups[0].selected && !default.groups[1].selected);
        assert_eq!(names(&default.groups[1]), ["old.zip"]);
        assert_eq!(default.total_bytes, default.groups[0].bytes);
        assert_eq!(default.item_count, 1);

        let included = with(Options {
            include: vec!["trash".into()],
            ..Default::default()
        });
        assert_eq!(
            included.total_bytes,
            included.groups[0].bytes + included.groups[1].bytes
        );
        assert_eq!(included.item_count, 2);

        let skipped = with(Options {
            skip: vec!["caches".into()],
            ..Default::default()
        });
        assert_eq!((skipped.total_bytes, skipped.item_count), (0, 0));

        // Skip wins when a rule is named both ways.
        let both = with(Options {
            include: vec!["trash".into()],
            skip: vec!["trash".into()],
            ..Default::default()
        });
        assert!(!both.groups[1].selected);

        // Unselected rules can be left unmeasured: listed, but empty.
        let quick = with(Options {
            selected_only: true,
            ..Default::default()
        });
        assert_eq!(quick.groups.len(), 2);
        assert_eq!(quick.total_bytes, default.total_bytes);
        assert!(quick.groups[1].items.is_empty() && quick.groups[1].bytes == 0);
    }

    #[test]
    fn unknown_rule_ids_are_an_error() {
        let home = Home::new();
        for options in [
            Options {
                include: vec!["nope".into()],
                ..Default::default()
            },
            Options {
                skip: vec!["nope".into()],
                ..Default::default()
            },
        ] {
            let result = plan(&rules(TWO_RULES), &home.env(), &options, SystemTime::now());
            assert!(matches!(result, Err(Error::UnknownRule(id)) if id == "nope"));
        }
    }

    #[test]
    fn overlapping_rules_count_space_once() {
        let home = Home::new();
        home.file("Library/Caches/Yarn/pkg", 200_000);
        let plan = run(
            &home,
            r#"
            [[rule]]
            id = "caches"
            name = "Caches"
            description = "d"
            category = "caches"
            recovery = "automatic"
            paths = ["~/Library/Caches/*"]

            [[rule]]
            id = "yarn"
            name = "Yarn"
            description = "d"
            category = "developer"
            recovery = "automatic"
            paths = ["~/Library/Caches/Yarn", "~/Library/Caches/Yarn/pkg"]
            "#,
        );
        assert_eq!(names(&plan.groups[0]), ["Yarn"]);
        assert!(plan.groups[1].items.is_empty());
        assert_eq!(plan.total_bytes, plan.groups[0].bytes);
    }

    #[test]
    fn temp_folder_outside_home_is_reachable_only_through_its_location() {
        let home = Home::new();
        let temp = Home::new();
        temp.file("scratch/x", 10_000);
        let toml = r#"
            [[rule]]
            id = "temp"
            name = "Temp"
            description = "d"
            category = "temp"
            recovery = "automatic"
            paths = ["{TMPDIR}/*"]
        "#;
        let now = SystemTime::now();

        let without = plan(&rules(toml), &home.env(), &Options::default(), now).unwrap();
        assert!(without.groups[0].items.is_empty() && without.skipped.is_empty());

        let env = home.env().with_var("TMPDIR", &temp.path);
        let with = plan(&rules(toml), &env, &Options::default(), now).unwrap();
        assert_eq!(names(&with.groups[0]), ["scratch"]);
    }

    #[cfg(unix)]
    #[test]
    fn reports_folders_it_is_not_allowed_to_open() {
        use std::os::unix::fs::PermissionsExt;

        let home = Home::new();
        home.file(".Trash/old.zip", 1_000);
        let trash = home.path.join(".Trash");
        fs::set_permissions(&trash, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_dir(&trash).is_ok() {
            return; // running as root: permissions do not apply
        }

        let plan = run(&home, TWO_RULES);
        fs::set_permissions(&trash, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(plan.groups[0].unreadable.is_empty());
        assert!(plan.groups[1].items.is_empty());
        assert_eq!(plan.groups[1].unreadable, [trash]);
    }

    #[test]
    fn items_that_just_changed_are_left_for_a_running_app() {
        let home = Home::new();
        let quiet = home.file("Library/Application Support/Quiet/Cache/data", 1_000);
        home.file("Library/Application Support/Busy/Cache/data", 1_000);
        home.file("Library/Application Support/Busy/Local Storage/db", 1_000);
        let now = SystemTime::now();
        let hour_ago = now - Duration::from_secs(3_600);
        fs::File::options()
            .write(true)
            .open(&quiet)
            .unwrap()
            .set_modified(hour_ago)
            .unwrap();

        let toml = r#"
            [[rule]]
            id = "apps"
            name = "Apps"
            description = "d"
            category = "caches"
            recovery = "automatic"
            paths = ["~/Library/Application Support/*/Cache", "~/Library/Application Support/*/Local Storage"]
            idle_minutes = 15
        "#;
        let plan = plan(&rules(toml), &home.env(), &Options::default(), now).unwrap();

        let found: Vec<_> = plan.groups[0]
            .items
            .iter()
            .map(|i| {
                i.path
                    .strip_prefix(&home.path)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(found, ["Library/Application Support/Quiet/Cache"]);
        let reasons: Vec<&str> = plan.skipped.iter().map(|s| s.reason.as_str()).collect();
        assert_eq!(
            reasons,
            [
                "changed moments ago, so its app is probably running",
                "inside a protected folder",
            ]
        );
    }

    #[test]
    fn the_keep_list_takes_items_out_of_the_plan() {
        let home = Home::new();
        home.file("Library/Caches/kept/x", 1_000);
        home.file("Library/Caches/partly/keep-me.db", 1_000);
        home.file("Library/Caches/partly/other", 1_000);
        home.file("Library/Caches/free/x", 1_000);
        let env = home.env().with_keep([
            home.path.join("Library/Caches/kept"),
            home.path.join("Library/Caches/partly/keep-me.db"),
        ]);

        let plan = plan(&rules(CACHES), &env, &Options::default(), SystemTime::now()).unwrap();

        // `partly` is one item, so it stays whole rather than losing a file.
        assert_eq!(names(&plan.groups[0]), ["free"]);
        let reasons: Vec<(&str, &str)> = plan
            .skipped
            .iter()
            .map(|s| {
                (
                    s.path.file_name().unwrap().to_str().unwrap(),
                    s.reason.as_str(),
                )
            })
            .collect();
        assert_eq!(
            reasons,
            [
                ("kept", "on your keep list"),
                ("partly", "contains something on your keep list"),
            ]
        );
        assert_eq!(plan.item_count, 1);
    }

    #[test]
    fn progress_names_each_rule_in_order() {
        let home = Home::new();
        let mut seen = Vec::new();
        plan_with_progress(
            &rules(TWO_RULES),
            &home.env(),
            &Options::default(),
            SystemTime::now(),
            &mut |rule| seen.push(rule.id.clone()),
        )
        .unwrap();
        assert_eq!(seen, ["caches", "trash"]);
    }

    #[test]
    fn builtin_rules_run_against_an_empty_home() {
        let home = Home::new();
        let plan = plan(
            &rules::builtin(),
            &home.env(),
            &Options::default(),
            SystemTime::now(),
        )
        .unwrap();
        assert_eq!((plan.total_bytes, plan.item_count), (0, 0));
        assert!(plan.skipped.is_empty());
    }
}
