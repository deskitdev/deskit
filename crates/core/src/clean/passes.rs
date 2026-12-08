//! The planner, in three passes over the rules in rule-file order.
//!
//! **Resolve** finds each rule's candidates and makes every check that needs
//! no measurement: the rule's exclusions, links, the real location, the
//! guard and the keep list. **Measure** measures what is left of the
//! measured rules in one walk, on one set of threads, rather than one walk
//! per candidate. **Decide** then goes through the candidates in the same
//! order and makes the decisions a measurement plays a part in: whether an
//! earlier rule already took the place, the age limit and whether the app
//! is probably running.
//!
//! Those decisions cannot be made before measuring. A candidate too young
//! for its rule is not taken, so a later rule may take it or something
//! inside it; and overlapping is not transitive, so a candidate left out
//! does not leave out what it overlaps. One thing is known without a
//! measurement: a candidate sure to be taken (see [`Claims`]) takes
//! everything after it that overlaps it, so that is never measured.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::guard::Guard;
use super::pattern::Pattern;
use super::{Group, Item, Options, Plan, Rule, Skipped, Step, Unselected};
use crate::env::{Env, real_path};
use crate::fsutil::{Measured, measure, measure_many};
use crate::{Error, Result};

/// One rule, looked through: its group with no items yet, and what each of
/// its candidates came to, in the order they were found.
struct Looked<'a> {
    rule: &'a Rule,
    group: Group,
    outcomes: Vec<Outcome>,
}

enum Outcome {
    /// Left alone for a reason the plan reports.
    Skip { path: PathBuf, reason: &'static str },
    /// Passed every check that needs no measurement.
    Found {
        candidate: PathBuf,
        real: PathBuf,
        is_dir: bool,
        size: Size,
    },
}

enum Size {
    /// Its rule is found, not measured.
    Unmeasured,
    /// Overlaps an earlier candidate that is sure to be taken, so it is not
    /// taken itself and is never measured.
    Covered,
    /// Measured: its place among the measure pass's answers.
    At(usize),
}

/// What the resolve pass knows of the candidates so far about being taken.
#[derive(Default)]
struct Claims {
    /// Candidates the decide pass is sure to take: their rule takes without
    /// measuring (found only), or has neither an age limit nor an idle time,
    /// and they overlap no earlier candidate in `open`. Every candidate the
    /// decide pass takes before one of these is in `open`, so none of them
    /// overlaps it, and it is taken: `sure` holds only what will be taken.
    sure: Vec<PathBuf>,
    /// Candidates that are sure to be taken or may be. A candidate that
    /// overlaps one of `sure` is not here: it is never taken.
    open: Vec<PathBuf>,
    /// What the measure pass measures, each path once.
    to_measure: Vec<PathBuf>,
    place: HashMap<PathBuf, usize>,
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

impl Claims {
    /// Notes a candidate that passed every check needing no measurement, and
    /// says whether it is measured.
    fn note(&mut self, real: &Path, measured: bool, no_limits: bool) -> Size {
        if self.sure.iter().any(|sure| overlaps(sure, real)) {
            return Size::Covered;
        }
        let clear = !self.open.iter().any(|open| overlaps(open, real));
        self.open.push(real.to_path_buf());
        if clear && (!measured || no_limits) {
            self.sure.push(real.to_path_buf());
        }
        if !measured {
            return Size::Unmeasured;
        }
        let next = self.to_measure.len();
        let at = *self.place.entry(real.to_path_buf()).or_insert_with(|| {
            self.to_measure.push(real.to_path_buf());
            next
        });
        Size::At(at)
    }
}

/// The real path of a candidate's folder, asked once per folder in a plan:
/// a pattern's candidates mostly share one.
fn real_parent(known: &mut HashMap<PathBuf, Option<PathBuf>>, parent: &Path) -> Option<PathBuf> {
    if let Some(real) = known.get(parent) {
        return real.clone();
    }
    let real = real_path(parent).ok();
    known.insert(parent.to_path_buf(), real.clone());
    real
}

#[cfg(test)]
thread_local! {
    /// Every path handed over to be measured on this thread, so a test can
    /// show what never is.
    pub(super) static MEASURED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn measure_all(paths: &[PathBuf]) -> Vec<Measured> {
    #[cfg(test)]
    MEASURED.with_borrow_mut(|measured| measured.extend_from_slice(paths));
    log::debug!("clean: measuring {} items together", paths.len());
    measure_many(paths)
}

/// The planner. With `only`, that one rule is measured, every rule before
/// it is found without measuring and the plan ends with it.
pub(super) fn plan_rules(
    rules: &[Rule],
    env: &Env,
    options: &Options,
    now: SystemTime,
    on_step: &mut dyn FnMut(Step<'_>),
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

    // Resolve.
    let guard = Guard::new(env);
    let mut looked: Vec<Looked<'_>> = Vec::with_capacity(rules.len());
    let mut claims = Claims::default();
    let mut parents: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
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
        let mut outcomes = Vec::new();
        if look == Unselected::Skip {
            log::debug!("clean: rule {} is off and was not scanned", rule.id);
            looked.push(Looked {
                rule,
                group,
                outcomes,
            });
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
        on_step(Step::Rule(rule));
        let no_limits = rule.min_age_days == 0 && rule.idle_minutes == 0;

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
                let Ok(meta) = candidate.symlink_metadata() else {
                    continue; // vanished since it was listed
                };
                if meta.file_type().is_symlink() {
                    outcomes.push(Outcome::Skip {
                        path: candidate,
                        reason: "is a symbolic link",
                    });
                    continue;
                }
                // Judge the item by where it really lives, in case a folder
                // above it is a link pointing somewhere else.
                let real = candidate
                    .parent()
                    .and_then(|parent| real_parent(&mut parents, parent))
                    .zip(candidate.file_name())
                    .map(|(parent, name)| parent.join(name));
                let Some(real) = real else {
                    outcomes.push(Outcome::Skip {
                        path: candidate,
                        reason: "its location could not be verified",
                    });
                    continue;
                };
                let refused = guard.check(&real).err().or_else(|| env.kept(&real));
                if let Some(reason) = refused {
                    outcomes.push(Outcome::Skip {
                        path: candidate,
                        reason,
                    });
                    continue;
                }
                let size = claims.note(&real, group.measured, no_limits);
                outcomes.push(Outcome::Found {
                    candidate,
                    real,
                    is_dir: meta.is_dir(),
                    size,
                });
            }
        }

        let last = only == Some(rule.id.as_str());
        looked.push(Looked {
            rule,
            group,
            outcomes,
        });
        if last {
            break;
        }
    }

    // Measure.
    let answers = if claims.to_measure.is_empty() {
        Vec::new()
    } else {
        on_step(Step::Measuring {
            items: claims.to_measure.len(),
        });
        measure_all(&claims.to_measure)
    };

    // Decide.
    let mut plan = Plan {
        total_bytes: 0,
        item_count: 0,
        groups: Vec::with_capacity(looked.len()),
        skipped: Vec::new(),
    };
    // Real paths already claimed, so overlapping rules never count space twice.
    let mut claimed: Vec<PathBuf> = Vec::new();
    for Looked {
        rule,
        mut group,
        outcomes,
    } in looked
    {
        let max_age = Duration::from_secs(u64::from(rule.min_age_days) * 86_400);
        let idle = Duration::from_secs(u64::from(rule.idle_minutes) * 60);
        for outcome in outcomes {
            let (candidate, real, is_dir, size) = match outcome {
                Outcome::Skip { path, reason } => {
                    log::debug!("clean: {} skipped: {reason}", path.display());
                    plan.skipped.push(Skipped {
                        rule_id: rule.id.clone(),
                        path,
                        reason: reason.to_string(),
                    });
                    continue;
                }
                Outcome::Found {
                    candidate,
                    real,
                    is_dir,
                    size,
                } => (candidate, real, is_dir, size),
            };
            if claimed.iter().any(|c| overlaps(c, &real)) {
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
                    is_dir,
                    file_count: 0,
                });
                claimed.push(real);
                continue;
            }

            // A covered candidate overlaps one that is claimed by now, so it
            // never gets here. Were it to, it is measured on its own: a
            // mistake in that reasoning costs time, never a wrong decision.
            debug_assert!(matches!(size, Size::At(_)), "{}", real.display());
            let alone;
            let measured = match size {
                Size::At(at) => &answers[at],
                Size::Unmeasured | Size::Covered => {
                    alone = measure(&real);
                    &alone
                }
            };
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
            if rule.idle_minutes > 0 && !age.is_some_and(|age| age >= idle) {
                let reason = "changed moments ago, so its app is probably running";
                log::debug!("clean: {} skipped: {reason}", candidate.display());
                plan.skipped.push(Skipped {
                    rule_id: rule.id.clone(),
                    path: candidate,
                    reason: reason.to_string(),
                });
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
                is_dir,
                file_count: measured.file_count,
            });
            claimed.push(real);
        }

        group
            .items
            .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        if group.selected && group.measured {
            plan.total_bytes += group.bytes;
            plan.item_count += group.items.len() as u64;
        }
        plan.groups.push(group);
    }

    Ok(plan)
}

#[cfg(test)]
#[path = "passes_tests.rs"]
mod tests;
