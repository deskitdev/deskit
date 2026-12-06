//! Cleanup planning.
//!
//! [`plan`] works out what the rules would remove and how much space that
//! frees. It only reads the filesystem. Removing anything is a separate step
//! that acts on a finished [`Plan`], so what is shown is exactly what happens.

mod execute;
pub(crate) mod guard;
pub mod notes;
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
    /// What to do with the rules that are not selected.
    pub unselected: Unselected,
}

/// How far a plan goes with a rule that is not selected. Its items are never
/// counted in the totals whichever is chosen; this only decides what the
/// plan can say about them. A large off-by-default cache can take longer to
/// measure than everything else together (two minutes on one developer's
/// Mac, for `~/.cache/uv` and JetBrains' caches), so only a caller that
/// shows their sizes should ask for them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Unselected {
    /// Measure it as if it were selected, so its size can be shown.
    #[default]
    Measure,
    /// Find what it would take, with every check a selected rule gets except
    /// those that need a walk (its age limit and whether its app is
    /// running), and measure nothing. Items come back with no size and the
    /// group with `measured: false`. It takes a directory read or two per
    /// rule, never a walk.
    Find,
    /// Do not look at it: its group comes back empty.
    Skip,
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

#[derive(Debug, Clone)]
pub struct Group {
    pub rule_id: String,
    pub name: String,
    pub description: String,
    pub category: Category,
    pub recovery: Recovery,
    /// False when the rule is off by default or was skipped; its items are
    /// listed but not counted in the plan totals.
    pub selected: bool,
    /// False when the rule's items were not measured ([`Unselected::Find`]
    /// and [`Unselected::Skip`]): then `bytes`, `file_count` and each item's
    /// sizes are 0 and mean nothing, and the JSON says `null` for them.
    /// Always true for a selected rule.
    pub measured: bool,
    pub bytes: u64,
    pub file_count: u64,
    /// Largest first; by path when not measured.
    pub items: Vec<Item>,
    /// Folders this rule covers that could not be opened, so anything in
    /// them is missing from `items`.
    pub unreadable: Vec<PathBuf>,
    /// The rule's [`Rule::own_cleanup`]: the tool's own, gentler command, for
    /// the person to type.
    pub own_cleanup: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub path: PathBuf,
    pub bytes: u64,
    pub is_dir: bool,
    pub file_count: u64,
}

/// Written by hand so a size that was not measured is `null`, never 0: a
/// reader of the JSON cannot tell a 0 that was measured from one that was not.
impl Serialize for Group {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Shown<'a> {
            rule_id: &'a str,
            name: &'a str,
            description: &'a str,
            category: Category,
            recovery: Recovery,
            selected: bool,
            measured: bool,
            bytes: Option<u64>,
            file_count: Option<u64>,
            items: Vec<ShownItem<'a>>,
            unreadable: &'a [PathBuf],
            #[serde(skip_serializing_if = "Option::is_none")]
            own_cleanup: Option<&'a str>,
        }
        #[derive(Serialize)]
        struct ShownItem<'a> {
            path: &'a std::path::Path,
            bytes: Option<u64>,
            is_dir: bool,
            file_count: Option<u64>,
        }
        let size = |n: u64| self.measured.then_some(n);
        Shown {
            rule_id: &self.rule_id,
            name: &self.name,
            description: &self.description,
            category: self.category,
            recovery: self.recovery,
            selected: self.selected,
            measured: self.measured,
            bytes: size(self.bytes),
            file_count: size(self.file_count),
            items: self
                .items
                .iter()
                .map(|item| ShownItem {
                    path: &item.path,
                    bytes: size(item.bytes),
                    is_dir: item.is_dir,
                    file_count: size(item.file_count),
                })
                .collect(),
            unreadable: &self.unreadable,
            own_cleanup: self.own_cleanup.as_deref(),
        }
        .serialize(serializer)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Skipped {
    pub rule_id: String,
    pub path: PathBuf,
    pub reason: String,
}

/// Answers whether a cleanup rule covers one path, without looking for
/// anything: the other direction from [`plan`], which starts at the rules
/// and finds the paths. It is built from the same patterns, the same
/// exclusions and the same guard, so it cannot say yes to a place a clean
/// could never take something from.
///
/// "Covers" is about the location only. Whether the item would be removed
/// now also depends on its age, on whether its app is running and on the
/// keep list, which only a plan works out.
#[derive(Debug, Clone)]
pub struct Coverage {
    env: Env,
    guard: Guard,
    rules: Vec<Covering>,
}

#[derive(Debug, Clone)]
struct Covering {
    rule: Rule,
    paths: Vec<Pattern>,
    excludes: Vec<Pattern>,
}

impl Coverage {
    pub fn new(rules: &[Rule], env: &Env) -> Result<Self> {
        let parse = |rule: &Rule, patterns: &[String]| {
            patterns
                .iter()
                .map(|text| {
                    Pattern::parse(text)
                        .map_err(|why| Error::InvalidRules(format!("rule `{}`: {why}", rule.id)))
                })
                .collect::<Result<Vec<_>>>()
        };
        let rules = rules
            .iter()
            .map(|rule| {
                Ok(Covering {
                    rule: rule.clone(),
                    paths: parse(rule, &rule.paths)?,
                    excludes: parse(rule, &rule.exclude)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            env: env.clone(),
            guard: Guard::new(env),
            rules,
        })
    }

    /// The rule that covers `real`, a path with its links resolved: the
    /// first, in rule-file order, that names exactly this path and does not
    /// exclude it. `None` when no rule does, when the guard would refuse the
    /// path, and for a link, which a clean never takes.
    pub fn rule_for(&self, real: &std::path::Path) -> Option<&Rule> {
        let covering = self.rules.iter().find(|covering| {
            covering
                .paths
                .iter()
                .any(|pattern| pattern.matches(&self.env, real))
                && !covering
                    .excludes
                    .iter()
                    .any(|pattern| pattern.matches(&self.env, real))
        })?;
        self.guard.check(real).ok()?;
        // Asked last, and only of a path a rule names: it reads the disk.
        let link = real
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink());
        (!link).then_some(&covering.rule)
    }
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
    plan_rules(rules, env, options, now, on_rule, None)
}

/// Measures one rule as a plan would, for a list that found the rules that
/// are off ([`Unselected::Find`]) and measures one only when the person asks.
///
/// The group comes back with every check a selected rule gets: the guard,
/// the keep list, the age limit and whether its app is running. The rules
/// before it are only found, never measured, and a rule found claims at
/// least what it would claim measured, so the group never holds more than
/// it would in a plan that measured every rule. The rules after it are not
/// looked at. Nothing is modified.
pub fn measure_rule(
    rules: &[Rule],
    env: &Env,
    options: &Options,
    id: &str,
    now: SystemTime,
) -> Result<Group> {
    let plan = plan_rules(rules, env, options, now, &mut |_| {}, Some(id))?;
    plan.groups
        .into_iter()
        .find(|group| group.rule_id == id)
        .ok_or_else(|| Error::UnknownRule(id.to_string()))
}

/// The planner. With `only`, that one rule is measured, every rule before
/// it is found without measuring and the plan ends with it.
fn plan_rules(
    rules: &[Rule],
    env: &Env,
    options: &Options,
    now: SystemTime,
    on_rule: &mut dyn FnMut(&Rule),
    only: Option<&str>,
) -> Result<Plan> {
    let asked = options
        .include
        .iter()
        .chain(&options.skip)
        .map(String::as_str);
    for id in asked.chain(only) {
        if !rules.iter().any(|r| r.id == id) {
            return Err(Error::UnknownRule(id.to_string()));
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
        let look = match only {
            Some(id) if rule.id == id => Unselected::Measure,
            Some(_) => Unselected::Find,
            None if selected => Unselected::Measure,
            None => options.unselected,
        };
        let mut group = Group {
            rule_id: rule.id.clone(),
            name: rule.name.clone(),
            description: rule.description.clone(),
            category: rule.category,
            recovery: rule.recovery,
            selected,
            measured: look == Unselected::Measure,
            bytes: 0,
            file_count: 0,
            items: Vec::new(),
            unreadable: Vec::new(),
            own_cleanup: rule.own_cleanup.clone(),
        };
        let max_age = Duration::from_secs(u64::from(rule.min_age_days) * 86_400);
        if look == Unselected::Skip {
            log::debug!("clean: rule {} is off and was not scanned", rule.id);
            plan.groups.push(group);
            continue;
        }
        log::debug!(
            "clean: rule {} ({}) looks in {}",
            rule.id,
            match look {
                Unselected::Measure if selected => "on",
                Unselected::Measure if only.is_some() => "off, measured on its own",
                Unselected::Measure => "off, listed only",
                _ if selected => "on, found without measuring",
                _ => "off, found without measuring",
            },
            rule.paths.join(", ")
        );
        on_rule(rule);

        for text in &rule.paths {
            let pattern = Pattern::parse(text).map_err(invalid)?;
            let resolved = pattern.resolve(env);
            group.unreadable.extend(resolved.unreadable);
            for candidate in resolved.paths {
                if excludes.iter().any(|e| e.matches(env, &candidate)) {
                    log::debug!(
                        "clean: {} left out by rule {}'s own exclusions",
                        candidate.display(),
                        rule.id
                    );
                    continue;
                }
                let mut skip = |reason: &str| {
                    log::debug!("clean: {} skipped: {reason}", candidate.display());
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
                    log::debug!(
                        "clean: {} already counted by an earlier rule",
                        real.display()
                    );
                    continue;
                }

                // Claimed all the same, so a later rule takes nothing an
                // unmeasured one found: the plan's selected part comes out as
                // it would with every rule measured.
                if !group.measured {
                    log::debug!(
                        "clean: {} found by rule {}, not measured",
                        real.display(),
                        rule.id
                    );
                    group.items.push(Item {
                        path: real.clone(),
                        bytes: 0,
                        is_dir: meta.is_dir(),
                        file_count: 0,
                    });
                    claimed.push(real);
                    continue;
                }

                let measured = measure(&real);
                let age = measured
                    .newest
                    .and_then(|newest| now.duration_since(newest).ok());
                if rule.min_age_days > 0 && !age.is_some_and(|age| age >= max_age) {
                    log::debug!(
                        "clean: {} left: changed in the last {} days",
                        real.display(),
                        rule.min_age_days
                    );
                    continue;
                }
                let idle = Duration::from_secs(u64::from(rule.idle_minutes) * 60);
                if rule.idle_minutes > 0 && !age.is_some_and(|age| age >= idle) {
                    skip("changed moments ago, so its app is probably running");
                    continue;
                }

                log::debug!(
                    "clean: {} matched rule {}, {} bytes",
                    real.display(),
                    rule.id,
                    measured.bytes
                );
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
        if group.selected && group.measured {
            plan.total_bytes += group.bytes;
            plan.item_count += group.items.len() as u64;
        }
        let last = only == Some(rule.id.as_str());
        plan.groups.push(group);
        if last {
            break;
        }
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

        // Unselected rules can be left unlooked at: listed, but empty.
        let quick = with(Options {
            unselected: Unselected::Skip,
            ..Default::default()
        });
        assert_eq!(quick.groups.len(), 2);
        assert_eq!(quick.total_bytes, default.total_bytes);
        assert!(quick.groups[1].items.is_empty() && !quick.groups[1].measured);

        // Or found without being measured: named, with no size.
        let found = with(Options {
            unselected: Unselected::Find,
            ..Default::default()
        });
        assert_eq!(names(&found.groups[1]), ["old.zip"]);
        assert!(!found.groups[1].measured && found.groups[1].bytes == 0);
        assert!(found.groups[0].measured);
        assert_eq!(found.total_bytes, default.total_bytes);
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

    fn group<'a>(plan: &'a Plan, id: &str) -> &'a Group {
        plan.groups
            .iter()
            .find(|g| g.rule_id == id)
            .unwrap_or_else(|| panic!("no rule `{id}`"))
    }

    fn including(ids: &[&str]) -> Options {
        Options {
            include: ids.iter().map(|id| id.to_string()).collect(),
            ..Default::default()
        }
    }

    // The rule files are plain text, so the macOS one can be checked on any
    // system against a home folder laid out the way macOS does it.
    #[test]
    fn macos_default_clean_leaves_package_and_app_downloads_alone() {
        let home = Home::new();
        home.file("Library/Caches/com.example.app/blob", 10_000);
        home.file("Library/Caches/Yarn/v6/npm-left-pad/index.js", 20_000);
        home.file("Library/Caches/pnpm/dlx/abc/package.json", 30_000);
        home.file("Library/Caches/pnpm/metadata-v1.3/left-pad.json", 30_000);
        home.file("Library/Caches/Cypress/15.0.0/Cypress.app/binary", 40_000);
        // Browser profiles kept under Caches: no rule takes them at all.
        home.file(
            "Library/Caches/ms-playwright-mcp/mcp-chrome-1/Cookies",
            5_000,
        );
        home.file("Library/Caches/Codex/Default/Cookies", 5_000);
        let macos = rules(rules::MACOS);
        let costly = ["yarn-cache", "pnpm-cache", "cypress-binary"];
        let now = SystemTime::now();

        let default = plan(&macos, &home.env(), &Options::default(), now).unwrap();
        let caches = group(&default, "app-caches");
        assert_eq!(names(caches), ["com.example.app"]);
        assert_eq!(default.total_bytes, caches.bytes);
        assert_eq!(default.item_count, 1);
        for id in costly {
            let group = group(&default, id);
            assert!(!group.selected && !group.items.is_empty(), "{id}");
            // Not automatic, so a clean holds these for undo.
            assert_eq!(group.recovery, Recovery::Download, "{id}");
        }

        let included = plan(&macos, &home.env(), &including(&costly), now).unwrap();
        assert_eq!(names(group(&included, "app-caches")), ["com.example.app"]);
        assert_eq!(names(group(&included, "yarn-cache")), ["v6"]);
        assert_eq!(
            names(group(&included, "pnpm-cache")),
            ["dlx", "metadata-v1.3"]
        );
        assert_eq!(names(group(&included, "cypress-binary")), ["15.0.0"]);
        assert!(costly.iter().all(|id| group(&included, id).selected));
        assert_eq!(included.item_count, 5);
    }

    #[test]
    fn macos_npx_packages_are_taken_only_after_a_month() {
        let home = Home::new();
        home.file(".npm/_npx/fresh/node_modules/a/index.js", 1_000);
        let old = home.file(".npm/_npx/old/node_modules/b/index.js", 1_000);
        home.file(".npm/_cacache/index-v5/x", 1_000);
        let now = SystemTime::now();
        crate::env::set_modified(&old, now - Duration::from_secs(31 * 86_400));

        let plan = plan(
            &rules(rules::MACOS),
            &home.env(),
            &including(&["npx-cache", "npm-cache"]),
            now,
        )
        .unwrap();

        assert_eq!(names(group(&plan, "npx-cache")), ["old"]);
        assert_eq!(names(group(&plan, "npm-cache")), ["_cacache"]);
        assert_eq!(plan.item_count, 2);
    }

    #[test]
    fn macos_cargo_sources_and_downloads_are_separate_items() {
        let home = Home::new();
        home.file(".cargo/registry/cache/index.crates.io-1/serde.crate", 1_000);
        home.file(".cargo/registry/src/index.crates.io-1/serde/lib.rs", 5_000);
        home.file(".cargo/registry/index/index.crates.io-1/.cache/se", 100);
        let before = home.listing().len();
        let macos = rules(rules::MACOS);
        let now = SystemTime::now();
        let with = |ids: &[&str]| plan(&macos, &home.env(), &including(ids), now).unwrap();
        let paths = |plan: &Plan, id: &str| -> Vec<PathBuf> {
            group(plan, id)
                .items
                .iter()
                .map(|i| i.path.clone())
                .collect()
        };

        let both = with(&["cargo-cache", "cargo-sources"]);
        let downloads = home.path.join(".cargo/registry/cache/index.crates.io-1");
        let sources = home.path.join(".cargo/registry/src/index.crates.io-1");
        assert_eq!(paths(&both, "cargo-cache"), [downloads]);
        assert_eq!(
            paths(&both, "cargo-sources"),
            std::slice::from_ref(&sources)
        );
        assert_eq!(both.item_count, 2);

        // Asking for the sources alone leaves the downloads they are
        // unpacked from out of the plan.
        let only = with(&["cargo-sources"]);
        assert_eq!(only.item_count, 1);
        assert_eq!(only.total_bytes, group(&only, "cargo-sources").bytes);
        assert_eq!(paths(&only, "cargo-sources"), [sources]);
        assert_eq!(home.listing().len(), before);
    }

    #[test]
    fn homebrew_downloads_are_their_own_rule_and_not_app_caches() {
        let home = Home::new();
        home.file("Library/Caches/com.example.app/blob", 1_000);
        home.file(
            "Library/Caches/Homebrew/downloads/abc--wget.bottle.tar.gz",
            5_000,
        );
        home.file("Library/Caches/Homebrew/api/formula.jws.json", 5_000);
        let macos = rules(rules::MACOS);
        let now = SystemTime::now();

        let default = plan(&macos, &home.env(), &Options::default(), now).unwrap();
        assert_eq!(names(group(&default, "app-caches")), ["com.example.app"]);
        let brew = group(&default, "homebrew-downloads");
        assert!(!brew.selected && brew.recovery == Recovery::Download);
        assert_eq!(names(brew), ["Homebrew"]);
        assert_eq!(default.item_count, 1);

        let included = plan(
            &macos,
            &home.env(),
            &including(&["homebrew-downloads"]),
            now,
        )
        .unwrap();
        assert_eq!(names(group(&included, "homebrew-downloads")), ["Homebrew"]);
        assert_eq!(names(group(&included, "app-caches")), ["com.example.app"]);
        // Taken once, whole, and held for undo since it costs a download.
        assert_eq!(included.item_count, 2);
        assert_eq!(
            included.split(crate::held::Hold::Costly).1,
            group(&included, "homebrew-downloads").bytes
        );
    }

    #[test]
    fn cargo_git_takes_checkouts_and_db_and_leaves_the_rest_of_cargo() {
        let home = Home::new();
        home.file(".cargo/git/checkouts/tool-1a2b/abc1234/src/lib.rs", 2_000);
        home.file(".cargo/git/db/tool-1a2b/HEAD", 1_000);
        let near_misses = [
            ".cargo/git/CACHEDIR.TAG",
            ".cargo/bin/cargo-tool",
            ".cargo/credentials.toml",
            ".cargo/config.toml",
            ".cargo/registry/index/index.crates.io-1/.cache/se",
        ];
        for path in near_misses {
            home.file(path, 100);
        }
        let before = home.listing();
        let macos = rules(rules::MACOS);
        let now = SystemTime::now();

        let default = plan(&macos, &home.env(), &Options::default(), now).unwrap();
        assert!(!group(&default, "cargo-git").selected);
        assert_eq!(default.item_count, 0);

        let included = plan(&macos, &home.env(), &including(&["cargo-git"]), now).unwrap();
        let taken: Vec<PathBuf> = included
            .selected_targets()
            .iter()
            .map(|t| t.path.strip_prefix(&home.path).unwrap().to_path_buf())
            .collect();
        assert_eq!(
            taken,
            [
                PathBuf::from(".cargo/git/checkouts/tool-1a2b"),
                PathBuf::from(".cargo/git/db/tool-1a2b"),
            ]
        );
        assert_eq!(group(&included, "cargo-git").recovery, Recovery::Download);
        for path in near_misses {
            assert!(
                !taken.iter().any(|t| Path::new(path).starts_with(t)),
                "{path} would be taken"
            );
        }
        assert_eq!(home.listing(), before);
    }

    /// One path a pattern would match, with each wildcard filled in.
    fn sample(pattern: &str, env: &Env) -> Option<PathBuf> {
        let (root, rest) = pattern.split_once('/').unwrap();
        let mut path = match root {
            "~" => env.home.clone(),
            name => env.vars.get(name.trim_matches(['{', '}']))?.clone(),
        };
        for segment in rest.split('/') {
            path.push(segment.replace(['*', '?'], "x"));
        }
        Some(path)
    }

    // The check that only automatic rules are on by default looks at one rule
    // at a time, so it cannot see a broad default pattern such as a whole
    // caches folder taking in a folder that another rule calls costly. This
    // one builds every costly rule's location and runs a default clean.
    #[test]
    fn no_default_rule_takes_what_another_rule_calls_costly() {
        // Letter case is ignored, as macOS and Windows filesystems do.
        let folded = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
        for (os, text) in [
            ("macos", rules::MACOS),
            ("linux", rules::LINUX),
            ("windows", rules::WINDOWS),
        ] {
            let home = Home::new();
            let env = home
                .env()
                .with_var("TMPDIR", home.path.join("tmp"))
                .with_var("XDG_CACHE_HOME", home.path.join(".cache"))
                .with_var("LOCALAPPDATA", home.path.join("AppData/Local"))
                .with_var("APPDATA", home.path.join("AppData/Roaming"));
            let rules = rules(text);
            let mut costly = Vec::new();
            for rule in rules.iter().filter(|r| r.recovery != Recovery::Automatic) {
                for pattern in &rule.paths {
                    let path = sample(pattern, &env).expect("every location is set");
                    fs::create_dir_all(&path).unwrap();
                    fs::write(path.join("data"), [1u8; 100]).unwrap();
                    costly.push((rule.id.as_str(), folded(&path)));
                }
            }
            assert!(!costly.is_empty(), "{os}");

            // Only default rules are looked at, so a costly rule earlier in
            // the file cannot hide the overlap by claiming the folder first.
            // The date is far ahead so no age or idle limit holds a rule back.
            let options = Options {
                unselected: Unselected::Skip,
                ..Default::default()
            };
            let later = SystemTime::now() + Duration::from_secs(400 * 86_400);
            let plan = plan(&rules, &env, &options, later).unwrap();

            for group in plan.groups.iter().filter(|g| g.selected) {
                for item in &group.items {
                    let item = folded(&item.path);
                    for (id, path) in &costly {
                        assert!(
                            !item.starts_with(path) && !path.starts_with(&item),
                            "{os}: default rule `{}` would remove {}, which rule `{id}` \
                             covers as costly. Add it to the `exclude` of `{}`.",
                            group.rule_id,
                            item.display(),
                            group.rule_id,
                        );
                    }
                }
            }
        }
    }

    // Finding instead of measuring must change nothing a clean would take:
    // every built-in rule gets something to find, and the selected part of
    // the plan, and where each unselected rule's items are, come out the same.
    #[test]
    fn rules_found_without_measuring_leave_the_selected_part_as_it_was() {
        for text in [rules::MACOS, rules::LINUX, rules::WINDOWS] {
            let home = Home::new();
            let env = home
                .env()
                .with_var("TMPDIR", home.path.join("tmp"))
                .with_var("XDG_CACHE_HOME", home.path.join(".cache"))
                .with_var("LOCALAPPDATA", home.path.join("AppData/Local"))
                .with_var("APPDATA", home.path.join("AppData/Roaming"));
            let rules = rules(text);
            for rule in &rules {
                for pattern in &rule.paths {
                    let path = sample(pattern, &env).unwrap();
                    fs::create_dir_all(&path).unwrap();
                    fs::write(path.join("data"), [1u8; 100]).unwrap();
                }
            }
            // Far ahead, so no age limit makes the two differ.
            let later = SystemTime::now() + Duration::from_secs(400 * 86_400);
            let with = |unselected| {
                let options = Options {
                    unselected,
                    ..Default::default()
                };
                plan(&rules, &env, &options, later).unwrap()
            };
            let measured = with(Unselected::Measure);
            let found = with(Unselected::Find);

            assert_eq!(found.total_bytes, measured.total_bytes);
            assert_eq!(found.item_count, measured.item_count);
            assert!(measured.total_bytes > 0);
            let paths = |group: &Group| -> Vec<PathBuf> {
                let mut paths: Vec<PathBuf> = group.items.iter().map(|i| i.path.clone()).collect();
                paths.sort();
                paths
            };
            for (a, b) in measured.groups.iter().zip(&found.groups) {
                assert_eq!(paths(a), paths(b), "{}", a.rule_id);
                if a.selected {
                    assert!(b.measured);
                    assert_eq!((a.bytes, a.file_count), (b.bytes, b.file_count));
                } else {
                    assert!(a.measured && !b.measured, "{}", a.rule_id);
                    assert_eq!((b.bytes, b.file_count), (0, 0));
                }
            }
            assert_eq!(
                found.selected_targets().len(),
                measured.selected_targets().len()
            );
        }
    }

    // The interactive list finds the rules that are off and measures one
    // when the person opens or ticks it. What it measures then must be what
    // a plan that measured every rule would have held.
    #[test]
    fn a_rule_measured_on_its_own_holds_what_a_measured_plan_holds() {
        for text in [rules::MACOS, rules::LINUX, rules::WINDOWS] {
            let home = Home::new();
            let env = home
                .env()
                .with_var("TMPDIR", home.path.join("tmp"))
                .with_var("XDG_CACHE_HOME", home.path.join(".cache"))
                .with_var("LOCALAPPDATA", home.path.join("AppData/Local"))
                .with_var("APPDATA", home.path.join("AppData/Roaming"));
            let rules = rules(text);
            for rule in &rules {
                for pattern in &rule.paths {
                    let path = sample(pattern, &env).unwrap();
                    fs::create_dir_all(&path).unwrap();
                    fs::write(path.join("data"), [1u8; 100]).unwrap();
                }
            }
            let later = SystemTime::now() + Duration::from_secs(400 * 86_400);
            let measured = plan(&rules, &env, &Options::default(), later).unwrap();
            for whole in measured.groups.iter().filter(|g| !g.selected) {
                let alone =
                    measure_rule(&rules, &env, &Options::default(), &whole.rule_id, later).unwrap();
                assert!(alone.measured && !alone.selected, "{}", whole.rule_id);
                let paths = |group: &Group| -> Vec<(PathBuf, u64)> {
                    group
                        .items
                        .iter()
                        .map(|i| (i.path.clone(), i.bytes))
                        .collect()
                };
                assert_eq!(paths(&alone), paths(whole), "{}", whole.rule_id);
                assert_eq!(
                    (alone.bytes, alone.file_count),
                    (whole.bytes, whole.file_count)
                );
            }
        }
    }

    #[test]
    fn a_rule_measured_on_its_own_keeps_its_age_limit_and_running_app_check() {
        let home = Home::new();
        let old = home.file("Library/Logs/old.log", 2_000);
        home.file("Library/Logs/new.log", 1_000);
        home.file("Library/Application Support/Busy/Cache/x", 1_000);
        let now = SystemTime::now();
        fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(now - Duration::from_secs(10 * 86_400))
            .unwrap();
        let toml = r#"
            [[rule]]
            id = "logs"
            name = "Logs"
            description = "d"
            category = "logs"
            recovery = "download"
            paths = ["~/Library/Logs/*"]
            min_age_days = 7
            default = false

            [[rule]]
            id = "busy"
            name = "Busy"
            description = "d"
            category = "caches"
            recovery = "download"
            paths = ["~/Library/Application Support/*/Cache"]
            idle_minutes = 5
            default = false
        "#;
        let rules = rules(toml);
        let find = Options {
            unselected: Unselected::Find,
            ..Default::default()
        };
        // Found, both logs are listed and the busy cache too.
        let found = plan(&rules, &home.env(), &find, now).unwrap();
        assert_eq!(names(&found.groups[0]), ["new.log", "old.log"]);
        assert_eq!(names(&found.groups[1]), ["Cache"]);

        let logs = measure_rule(&rules, &home.env(), &find, "logs", now).unwrap();
        assert_eq!(names(&logs), ["old.log"]);
        assert!(logs.measured && logs.bytes >= 2_000);
        let busy = measure_rule(&rules, &home.env(), &find, "busy", now).unwrap();
        assert!(busy.measured && busy.items.is_empty());
        assert!(matches!(
            measure_rule(&rules, &home.env(), &find, "nothing", now),
            Err(Error::UnknownRule(id)) if id == "nothing"
        ));
    }

    #[test]
    fn a_size_that_was_not_measured_is_null_in_the_json_never_zero() {
        let home = Home::new();
        home.file("Library/Caches/app/x", 1_000);
        home.file(".Trash/old.zip", 1_000);
        let options = Options {
            unselected: Unselected::Find,
            ..Default::default()
        };
        let plan = plan(&rules(TWO_RULES), &home.env(), &options, SystemTime::now()).unwrap();
        let json = serde_json::to_value(&plan).unwrap();

        let on = &json["groups"][0];
        assert_eq!(on["measured"], true);
        assert!(on["bytes"].as_u64().unwrap() > 0);
        assert!(on["items"][0]["bytes"].as_u64().unwrap() > 0);
        assert_eq!(on["items"][0]["file_count"], 1);

        let off = &json["groups"][1];
        assert_eq!(off["measured"], false);
        assert!(off["bytes"].is_null() && off["file_count"].is_null());
        assert!(
            off["items"][0]["path"]
                .as_str()
                .unwrap()
                .ends_with("old.zip")
        );
        assert!(off["items"][0]["bytes"].is_null());
        assert!(off["items"][0]["file_count"].is_null());
        assert_eq!(off["items"][0]["is_dir"], false);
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
