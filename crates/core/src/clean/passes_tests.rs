//! The planner in three passes makes the plan the old loop made, candidate
//! by candidate, and never measures what it can already rule out.

use std::fs;

use super::*;
use crate::clean::rules;

/// The planner as it was before the passes, one candidate after another
/// with a walk of its own for each, kept as the reference the passes are
/// held to. Word for word but for the empty group, built by
/// [`Group::empty`] as the passes build it.
fn old_plan(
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
        let mut group = Group::empty(rule, selected, look == Unselected::Measure);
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

const DAY: Duration = Duration::from_secs(86_400);

struct Home {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Home {
    /// A temporary home by its real path, so links in the temp folder's own
    /// path (`/var` on a Mac) play no part.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = real_path(dir.path()).unwrap();
        Self { _dir: dir, path }
    }

    fn at(&self, relative: &str) -> PathBuf {
        crate::env::below(&self.path, relative)
    }

    /// A file of `len` bytes last changed `ago` before `now`.
    fn file(&self, relative: &str, len: usize, now: SystemTime, ago: Duration) -> PathBuf {
        let path = self.at(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![1u8; len]).unwrap();
        crate::env::set_modified(&path, now - ago);
        path
    }

    fn env(&self) -> Env {
        Env::new(&self.path)
    }
}

/// One rule. `extra` is more TOML lines, such as limits or `default`.
fn rule(id: &str, paths: &[&str], extra: &str) -> String {
    let paths: Vec<String> = paths.iter().map(|p| format!("{p:?}")).collect();
    format!(
        "[[rule]]\nid = {id:?}\nname = {id:?}\ndescription = \"d\"\ncategory = \"caches\"\n\
         recovery = \"automatic\"\npaths = [{}]\n{extra}\n\n",
        paths.join(", ")
    )
}

fn parse(rules: &[String]) -> Vec<Rule> {
    rules::parse(&rules.concat()).unwrap()
}

/// The plan as JSON: every group with its items in order, their sizes, the
/// totals and what was skipped in order, with its reason.
fn shown(plan: &Plan) -> serde_json::Value {
    serde_json::to_value(plan).unwrap()
}

/// The passes' plan and the rules said as begun, and what was measured.
fn passes(
    rules: &[Rule],
    env: &Env,
    options: &Options,
    now: SystemTime,
    only: Option<&str>,
) -> (Plan, Vec<String>, Vec<PathBuf>) {
    MEASURED.with_borrow_mut(Vec::clear);
    let mut begun = Vec::new();
    let mut measuring = Vec::new();
    let plan = plan_rules(
        rules,
        env,
        options,
        now,
        &mut |step| match step {
            Step::Rule(rule) => {
                assert!(measuring.is_empty(), "a rule begun after measuring");
                begun.push(rule.id.clone());
            }
            Step::Measuring { items } => measuring.push(items),
        },
        only,
    )
    .unwrap();
    let measured = MEASURED.with_borrow_mut(std::mem::take);
    // Said once, with how many are measured, and only when any are.
    let said: &[usize] = if measured.is_empty() {
        &[]
    } else {
        &[measured.len()]
    };
    assert_eq!(measuring, said);
    (plan, begun, measured)
}

/// Holds the passes to the old loop for one set of rules and options, and
/// for each rule measured on its own; returns the passes' plan and what
/// they measured.
fn same(rules: &[Rule], env: &Env, options: &Options, now: SystemTime) -> (Plan, Vec<PathBuf>) {
    let mut begun = Vec::new();
    let old = old_plan(
        rules,
        env,
        options,
        now,
        &mut |rule| begun.push(rule.id.clone()),
        None,
    )
    .unwrap();
    let (new, said, measured) = passes(rules, env, options, now, None);
    assert_eq!(shown(&new), shown(&old));
    assert_eq!(said, begun);
    for rule in rules {
        let id = Some(rule.id.as_str());
        let old = old_plan(rules, env, options, now, &mut |_| {}, id).unwrap();
        let (new, _, _) = passes(rules, env, options, now, id);
        assert_eq!(shown(&new), shown(&old), "{} on its own", rule.id);
    }
    (new, measured)
}

/// [`same`] for every way a plan treats the rules that are off, with and
/// without them included.
fn same_every_way(rules: &[Rule], env: &Env, now: SystemTime) {
    let all: Vec<String> = rules.iter().map(|r| r.id.clone()).collect();
    for unselected in [Unselected::Measure, Unselected::Find, Unselected::Skip] {
        for include in [Vec::new(), all.clone()] {
            let options = Options {
                include,
                skip: Vec::new(),
                unselected,
            };
            same(rules, env, &options, now);
        }
    }
}

fn paths(group: &Group, home: &Home) -> Vec<String> {
    group
        .items
        .iter()
        .map(|i| {
            i.path
                .strip_prefix(&home.path)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect()
}

#[test]
fn a_candidate_too_young_for_its_rule_is_left_for_a_later_one() {
    let home = Home::new();
    let now = SystemTime::now();
    home.file(".cache/tool/old/x", 3_000, now, DAY * 30);
    home.file(".cache/tool/new/x", 2_000, now, Duration::from_secs(60));
    let rules = parse(&[
        rule("young", &["~/.cache/tool/*"], "min_age_days = 7"),
        rule("any", &["~/.cache/tool/*"], ""),
        rule("parent", &["~/.cache/tool"], ""),
    ]);
    same_every_way(&rules, &home.env(), now);

    let (plan, _) = same(&rules, &home.env(), &Options::default(), now);
    assert_eq!(paths(&plan.groups[0], &home), [".cache/tool/old"]);
    assert_eq!(paths(&plan.groups[1], &home), [".cache/tool/new"]);
    assert!(plan.groups[2].items.is_empty());
}

#[test]
fn a_candidate_skipped_as_in_use_is_left_for_a_later_rule_or_overlapped() {
    let home = Home::new();
    let now = SystemTime::now();
    home.file(".cache/app/busy/x", 1_000, now, Duration::from_secs(60));
    home.file(".cache/app/quiet/x", 1_000, now, Duration::from_secs(3_600));
    for later in ["", "idle_minutes = 15"] {
        let rules = parse(&[
            rule("idle", &["~/.cache/app/*"], "idle_minutes = 15"),
            rule("later", &["~/.cache/app/busy"], later),
            rule("inner", &["~/.cache/app/busy/x"], ""),
            rule("outer", &["~/.cache/app"], ""),
        ]);
        same_every_way(&rules, &home.env(), now);

        let (plan, _) = same(&rules, &home.env(), &Options::default(), now);
        assert_eq!(paths(&plan.groups[0], &home), [".cache/app/quiet"]);
        let reasons: Vec<(&str, &str)> = plan
            .skipped
            .iter()
            .map(|s| (s.rule_id.as_str(), s.reason.as_str()))
            .collect();
        let in_use = "changed moments ago, so its app is probably running";
        if later.is_empty() {
            assert_eq!(paths(&plan.groups[1], &home), [".cache/app/busy"]);
            assert!(plan.groups[2].items.is_empty());
            assert_eq!(reasons, [("idle", in_use)]);
        } else {
            // Neither takes it, so the file inside is free to take.
            assert!(plan.groups[1].items.is_empty());
            assert_eq!(paths(&plan.groups[2], &home), [".cache/app/busy/x"]);
            assert_eq!(reasons, [("idle", in_use), ("later", in_use)]);
        }
        assert!(plan.groups[3].items.is_empty());
    }
}

#[test]
fn a_broad_rule_and_a_specific_one_in_either_order() {
    let home = Home::new();
    let now = SystemTime::now();
    home.file(".cache/pkg/a", 1_000, now, Duration::from_secs(60));
    home.file(".cache/pkg/b/c", 2_000, now, DAY * 30);
    home.file(".cache/other/x", 3_000, now, DAY * 30);
    for limit in ["", "min_age_days = 7", "idle_minutes = 15"] {
        let specific = rule("specific", &["~/.cache/pkg", "~/.cache/pkg/b"], limit);
        let broad = rule("broad", &["~/.cache/*"], "");
        for rules in [
            parse(&[specific.clone(), broad.clone()]),
            parse(&[broad, specific]),
        ] {
            same_every_way(&rules, &home.env(), now);
        }
    }
}

/// `c` and `d` sit side by side in `b`: each overlaps `b`, not each other.
#[test]
fn overlapping_is_not_transitive_whatever_the_order_and_the_limits() {
    let home = Home::new();
    let now = SystemTime::now();
    home.file(".cache/a/b/c/f", 1_000, now, Duration::from_secs(60));
    home.file(".cache/a/b/d/f", 2_000, now, DAY * 30);
    home.file(".cache/a/b/e", 4_000, now, DAY * 30);
    let places = [
        ("c", "~/.cache/a/b/c"),
        ("b", "~/.cache/a/b"),
        ("d", "~/.cache/a/b/d"),
    ];
    let limits = ["", "min_age_days = 7", "idle_minutes = 15"];
    let orders = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    for order in orders {
        for first in limits {
            for second in limits {
                for third in limits {
                    let rules: Vec<String> = order
                        .iter()
                        .zip([first, second, third])
                        .map(|(&i, limit)| rule(places[i].0, &[places[i].1], limit))
                        .collect();
                    let rules = parse(&rules);
                    same(&rules, &home.env(), &Options::default(), now);
                    let find = Options {
                        unselected: Unselected::Find,
                        skip: vec![rules[1].id.clone()],
                        ..Default::default()
                    };
                    same(&rules, &home.env(), &find, now);
                }
            }
        }
    }

    // `c` is taken, which leaves `b` out and so `d` free: a planner that
    // let `b` stand for what it overlaps would leave `d` out too.
    let rules = parse(&[
        rule("c", &["~/.cache/a/b/c"], ""),
        rule("b", &["~/.cache/a/b"], ""),
        rule("d", &["~/.cache/a/b/d"], ""),
    ]);
    let (plan, measured) = same(&rules, &home.env(), &Options::default(), now);
    assert_eq!(paths(&plan.groups[0], &home), [".cache/a/b/c"]);
    assert!(plan.groups[1].items.is_empty());
    assert_eq!(paths(&plan.groups[2], &home), [".cache/a/b/d"]);
    // `b` overlaps `c`, which is sure to be taken, so it is never measured.
    assert_eq!(measured, [home.at(".cache/a/b/c"), home.at(".cache/a/b/d")]);
}

#[test]
fn nothing_refused_before_measuring_is_measured() {
    let home = Home::new();
    let now = SystemTime::now();
    home.file(".cache/free/x", 1_000, now, DAY * 30);
    home.file(".cache/kept/x", 1_000, now, DAY * 30);
    home.file(".cache/mine/x", 1_000, now, DAY * 30);
    home.file(".cache/off/x", 1_000, now, DAY * 30);
    home.file("Documents/thesis.txt", 1_000, now, DAY * 30);
    #[cfg(unix)]
    std::os::unix::fs::symlink(home.at("Documents"), home.at(".cache/link")).unwrap();
    let env = home.env().with_keep([home.at(".cache/kept")]);
    let rules = parse(&[
        rule("off", &["~/.cache/off"], "default = false"),
        rule(
            "caches",
            &["~/.cache/*", "~/Documents/*", "~/.cache"],
            "exclude = [\"~/.cache/mine\"]",
        ),
        rule(
            "young",
            &["~/.cache/*"],
            "min_age_days = 7\nexclude = [\"~/.cache/mine\"]",
        ),
    ]);
    same_every_way(&rules, &env, now);

    let find = Options {
        unselected: Unselected::Find,
        ..Default::default()
    };
    let (plan, measured) = same(&rules, &env, &find, now);
    // Found, not measured, and taking `off` from the rules after it.
    assert_eq!(paths(&plan.groups[0], &home), [".cache/off"]);
    assert_eq!(paths(&plan.groups[1], &home), [".cache/free"]);
    let mut reasons: Vec<&str> = plan.skipped.iter().map(|s| s.reason.as_str()).collect();
    let mut expected = vec![
        "on your keep list",
        "inside a protected folder",
        "too close to the top of your home folder",
        "on your keep list",
    ];
    if cfg!(unix) {
        expected.insert(1, "is a symbolic link");
        expected.insert(5, "is a symbolic link");
    }
    reasons.sort_unstable();
    expected.sort_unstable();
    assert_eq!(reasons, expected);
    // Only `free` is measured, once: `off` is found, not measured, and is
    // sure to be taken, so neither later rule measures it; the link, the
    // kept folder, the excluded one and the refused ones never are.
    assert_eq!(measured, [home.at(".cache/free")]);
}

#[test]
fn a_rule_found_without_measuring_beside_measured_ones() {
    let home = Home::new();
    let now = SystemTime::now();
    home.file(".cache/big/x", 9_000, now, DAY * 30);
    home.file(".cache/big/new", 9_000, now, Duration::from_secs(60));
    home.file(".cache/small/x", 1_000, now, DAY * 30);
    let rules = parse(&[
        rule("young", &["~/.cache/big"], "min_age_days = 7"),
        rule(
            "off",
            &["~/.cache/big", "~/.cache/small"],
            "default = false\nidle_minutes = 15",
        ),
        rule("on", &["~/.cache/*"], ""),
    ]);
    same_every_way(&rules, &home.env(), now);

    // Measured, `off` leaves `big` as in use, and `on` takes it.
    let (plan, _) = same(&rules, &home.env(), &Options::default(), now);
    assert_eq!(paths(&plan.groups[2], &home), [".cache/big"]);
    // Found, `off` takes both, so `on` takes neither: `big` is measured once
    // for `young`, and `small` never.
    let find = Options {
        unselected: Unselected::Find,
        ..Default::default()
    };
    let (plan, measured) = same(&rules, &home.env(), &find, now);
    assert_eq!(
        paths(&plan.groups[1], &home),
        [".cache/big", ".cache/small"]
    );
    assert!(plan.groups[2].items.is_empty());
    assert_eq!(measured, [home.at(".cache/big")]);
}

#[test]
fn the_built_in_rules_plan_as_they_did() {
    for text in [rules::MACOS, rules::LINUX, rules::WINDOWS] {
        let home = Home::new();
        let now = SystemTime::now();
        let env = home
            .env()
            .with_var("TMPDIR", home.at("tmp"))
            .with_var("XDG_CACHE_HOME", home.at(".cache"))
            .with_var("LOCALAPPDATA", home.at("AppData/Local"))
            .with_var("APPDATA", home.at("AppData/Roaming"));
        let rules = rules::parse(text).unwrap();
        // Every location filled, half of them recently, so age limits and
        // idle times both take some and leave some.
        let mut fresh = false;
        for rule in &rules {
            for pattern in &rule.paths {
                let (root, rest) = pattern.split_once('/').unwrap();
                let mut path = match root {
                    "~" => env.home.clone(),
                    name => env.vars[name.trim_matches(['{', '}'])].clone(),
                };
                for segment in rest.split('/') {
                    path.push(segment.replace(['*', '?'], "x"));
                }
                fs::create_dir_all(&path).unwrap();
                let data = path.join("data");
                fs::write(&data, [1u8; 100]).unwrap();
                fresh = !fresh;
                let ago = if fresh {
                    Duration::from_secs(60)
                } else {
                    DAY * 40
                };
                crate::env::set_modified(&data, now - ago);
            }
        }
        same_every_way(&rules, &env, now);
    }
}

#[test]
fn a_real_path_found_twice_is_measured_once() {
    let home = Home::new();
    let now = SystemTime::now();
    home.file(".cache/tool/x", 1_000, now, Duration::from_secs(60));
    let rules = parse(&[
        rule("young", &["~/.cache/tool"], "min_age_days = 7"),
        rule(
            "again",
            &["~/.cache/tool", "~/.cache/tool"],
            "min_age_days = 7",
        ),
    ]);
    let (plan, measured) = same(&rules, &home.env(), &Options::default(), now);
    assert!(plan.groups.iter().all(|g| g.items.is_empty()));
    assert_eq!(measured, [home.at(".cache/tool")]);
}
