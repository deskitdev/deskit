//! Interactive review before a clean: see everything that would go, untick
//! what should stay, then confirm.
//!
//! This screen only chooses. It returns the selection and the caller does
//! the cleaning, so nothing is moved while the full-screen view is up.
//!
//! For a clean, the rules that are off are found and not measured before the
//! list shows: measuring a large package cache nobody asked for took most of
//! two minutes on one developer's Mac. A rule that is off is measured when it
//! is opened or ticked, one at a time on a thread of its own, and nothing of
//! it is carried out until its measurement is in, with every check that
//! brings (its age limit, whether its app is running).

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use deskit_core::clean::{self, Category, Group, Item, Options, Plan, Rule};
use deskit_core::held::{HOLD_PERIOD, Hold, Recovery, Target};
use deskit_core::status::Disk;
use deskit_core::{Env, format, installers, purge, uninstall};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, List, ListItem, ListState, Paragraph};
use ratatui::{DefaultTerminal, Frame};

use super::{ACCENT, DIM, dim, hints, is_ctrl_c, panel};
use crate::plain::{age_text, dir_mark, idle_text, plural, squeeze, tilde};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// What the user decided.
pub struct Choice {
    pub targets: Vec<Target>,
    /// What to keep for undo and what to free straight away.
    pub hold: Hold,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Row {
    Group(usize),
    Item(usize, usize),
}

/// Where a group's sizes stand. Only a clean's rules that are off start
/// as `Found`; every other group is measured from the start.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Sizing {
    Measured,
    /// Found without measuring: its items are where the rule points, with no
    /// size, and some may be left out once measured.
    Found,
    /// Opened or ticked, so it is measured next.
    Wanted,
    Measuring,
    /// The measurement failed, with why. It cannot be ticked.
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tick {
    All,
    Some,
    None,
}

/// The plan plus what is ticked and unfolded.
pub struct Review {
    plan: Plan,
    /// Indices into `plan.groups` in display order; groups with nothing to
    /// clean are left out.
    order: Vec<usize>,
    checked: Vec<Vec<bool>>,
    expanded: Vec<bool>,
    list: ListState,
    home: PathBuf,
    disk: Option<Disk>,
    confirming: bool,
    notice: Option<String>,
    /// What the command calls itself: `Clean` or `Purge`.
    verb: &'static str,
    /// A remark shown after an item, per group; empty when there are none.
    notes: Vec<Vec<String>>,
    /// False when the command holds everything whatever is pressed, so the
    /// confirmation offers no other way.
    hold_choice: bool,
    /// Per group, whether its sizes are in.
    sizing: Vec<Sizing>,
    /// Enter was pressed while a ticked rule was still to be measured: the
    /// confirmation opens once every ticked rule is.
    waiting: bool,
}

impl Review {
    pub fn new(plan: Plan, home: PathBuf, disk: Option<Disk>) -> Self {
        // Rules on by default first, each block largest first.
        let mut order: Vec<usize> = (0..plan.groups.len())
            .filter(|&g| !plan.groups[g].items.is_empty())
            .collect();
        order.sort_by_key(|&g| {
            (
                !plan.groups[g].selected,
                std::cmp::Reverse(plan.groups[g].bytes),
            )
        });
        let checked = plan
            .groups
            .iter()
            .map(|g| vec![g.selected; g.items.len()])
            .collect();
        let mut list = ListState::default();
        list.select((!order.is_empty()).then_some(0));
        let sizing = plan
            .groups
            .iter()
            .map(|g| match g.measured {
                true => Sizing::Measured,
                false => Sizing::Found,
            })
            .collect();
        Self {
            expanded: vec![false; plan.groups.len()],
            sizing,
            waiting: false,
            plan,
            order,
            checked,
            list,
            home,
            disk,
            confirming: false,
            notice: None,
            verb: "Clean",
            notes: Vec::new(),
            hold_choice: true,
        }
    }

    /// A review of the apps to remove: for each, the app itself, then what
    /// it left behind, grouped by what it is. Items found by name alone are
    /// not offered. With several apps each group says whose it is.
    pub fn for_uninstall(found: &[uninstall::Plan], home: PathBuf, disk: Option<Disk>) -> Self {
        let mut groups: Vec<Group> = Vec::new();
        let mut checked: Vec<Vec<bool>> = Vec::new();
        for of_app in found {
            // Groups are never shared between apps: each carries one app's
            // identifier, which the removal checks every item against.
            let first = groups.len();
            let certain = of_app
                .items
                .iter()
                .filter(|item| item.matched != uninstall::Match::Name);
            for item in certain {
                let name = match found.len() {
                    1 => item.what.to_string(),
                    _ => format!("{} · {}", of_app.app.name, item.what),
                };
                let at = match groups[first..].iter().position(|group| group.name == name) {
                    Some(at) => first + at,
                    None => {
                        groups.push(Group {
                            rule_id: of_app.app.bundle_id.clone(),
                            name,
                            description: String::new(),
                            category: Category::Caches,
                            recovery: item.recovery,
                            selected: item.selected,
                            measured: true,
                            bytes: 0,
                            file_count: 0,
                            items: Vec::new(),
                            unreadable: Vec::new(),
                            own_cleanup: None,
                        });
                        checked.push(Vec::new());
                        groups.len() - 1
                    }
                };
                groups[at].bytes += item.bytes;
                groups[at].items.push(Item {
                    path: item.path.clone(),
                    bytes: item.bytes,
                    is_dir: item.is_dir,
                    file_count: 0,
                });
                checked[at].push(item.selected);
            }
        }
        let plan = Plan {
            total_bytes: found.iter().map(|of_app| of_app.total_bytes).sum(),
            item_count: found.iter().map(|of_app| of_app.item_count).sum(),
            groups,
            skipped: Vec::new(),
        };
        let mut review = Self::new(plan, home, disk);
        // Each app leads its own groups, as in the preview, rather than the
        // largest group leading. The removal relies on that order too: an
        // app's files only go once the app has.
        review.order = (0..review.plan.groups.len()).collect();
        review.checked = checked;
        review.verb = "Uninstall";
        review
    }

    /// A review of build folders, one group per kind. Folders of projects
    /// that were active recently start unticked.
    pub fn for_purge(found: &purge::Plan, home: PathBuf, disk: Option<Disk>) -> Self {
        let mut groups = Vec::new();
        let (mut checked, mut notes) = (Vec::new(), Vec::new());
        for kind in purge::KINDS {
            let of_kind: Vec<&purge::Found> =
                found.found.iter().filter(|f| f.kind == kind.id).collect();
            groups.push(Group {
                rule_id: kind.id.to_string(),
                name: kind.name.to_string(),
                description: kind.description.to_string(),
                category: Category::Developer,
                recovery: kind.recovery,
                selected: of_kind.iter().any(|f| f.selected),
                measured: true,
                bytes: of_kind.iter().map(|f| f.bytes).sum(),
                file_count: of_kind.iter().map(|f| f.file_count).sum(),
                items: of_kind
                    .iter()
                    .map(|f| Item {
                        path: f.path.clone(),
                        bytes: f.bytes,
                        is_dir: true,
                        file_count: f.file_count,
                    })
                    .collect(),
                unreadable: Vec::new(),
                own_cleanup: None,
            });
            checked.push(of_kind.iter().map(|f| f.selected).collect());
            notes.push(of_kind.iter().map(|f| idle_text(f.idle_days)).collect());
        }
        let plan = Plan {
            total_bytes: found.total_bytes,
            item_count: found.item_count,
            groups,
            skipped: Vec::new(),
        };
        let mut review = Self::new(plan, home, disk);
        review.checked = checked;
        review.notes = notes;
        review.verb = "Purge";
        review
    }

    /// A review of installer files, one group per kind. Files that arrived
    /// recently start unticked. Everything ticked is held: there is no key
    /// to free it at once.
    pub fn for_installers(found: &installers::Plan, home: PathBuf, disk: Option<Disk>) -> Self {
        let mut groups = Vec::new();
        let (mut checked, mut notes) = (Vec::new(), Vec::new());
        for kind in installers::KINDS {
            let of_kind: Vec<&installers::Found> =
                found.found.iter().filter(|f| f.kind == kind.id).collect();
            groups.push(Group {
                rule_id: kind.id.to_string(),
                name: kind.name.to_string(),
                description: kind.description.to_string(),
                category: Category::Temp,
                recovery: kind.recovery,
                selected: of_kind.iter().any(|f| f.selected),
                measured: true,
                bytes: of_kind.iter().map(|f| f.bytes).sum(),
                file_count: of_kind.len() as u64,
                items: of_kind
                    .iter()
                    .map(|f| Item {
                        path: f.path.clone(),
                        bytes: f.bytes,
                        is_dir: false,
                        file_count: 1,
                    })
                    .collect(),
                unreadable: Vec::new(),
                own_cleanup: None,
            });
            checked.push(of_kind.iter().map(|f| f.selected).collect());
            notes.push(of_kind.iter().map(|f| age_text(f.age_days)).collect());
        }
        let plan = Plan {
            total_bytes: found.total_bytes,
            item_count: found.item_count,
            groups,
            skipped: Vec::new(),
        };
        let mut review = Self::new(plan, home, disk);
        review.checked = checked;
        review.notes = notes;
        review.verb = "Remove";
        review.hold_choice = false;
        review
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for &g in &self.order {
            rows.push(Row::Group(g));
            if self.expanded[g] {
                rows.extend((0..self.plan.groups[g].items.len()).map(|i| Row::Item(g, i)));
            }
        }
        rows
    }

    fn current(&self) -> Option<Row> {
        self.list
            .selected()
            .and_then(|i| self.rows().get(i).copied())
    }

    fn tick(&self, g: usize) -> Tick {
        let ticked = self.checked[g].iter().filter(|&&c| c).count();
        match ticked {
            0 => Tick::None,
            n if n == self.checked[g].len() => Tick::All,
            _ => Tick::Some,
        }
    }

    fn group_selected_bytes(&self, g: usize) -> u64 {
        let items = &self.plan.groups[g].items;
        (0..items.len())
            .filter(|&i| self.checked[g][i])
            .map(|i| items[i].bytes)
            .sum()
    }

    fn selected_bytes(&self) -> u64 {
        self.order
            .iter()
            .map(|&g| self.group_selected_bytes(g))
            .sum()
    }

    /// Ticked bytes that are freed at once, and ticked bytes held for undo,
    /// under the default policy.
    fn split(&self) -> (u64, u64) {
        let (mut freed, mut held) = (0, 0);
        for &g in &self.order {
            let bytes = self.group_selected_bytes(g);
            if Hold::Costly.holds(self.plan.groups[g].recovery) {
                held += bytes;
            } else {
                freed += bytes;
            }
        }
        (freed, held)
    }

    fn selected_count(&self) -> usize {
        self.checked.iter().flatten().filter(|&&c| c).count()
    }

    /// What is ticked, from rules that were measured only. A rule that was
    /// found and not measured has not had its age limit or its running-app
    /// check, so nothing of it is ever handed on; the confirmation waits for
    /// it instead (`waiting`).
    pub fn targets(&self) -> Vec<Target> {
        let mut targets = Vec::new();
        for &g in &self.order {
            let group = &self.plan.groups[g];
            if !group.measured || self.sizing[g] != Sizing::Measured {
                continue;
            }
            for (i, item) in group.items.iter().enumerate() {
                if self.checked[g][i] {
                    targets.push(group.target(item));
                }
            }
        }
        targets
    }

    /// True when something ticked can never be rebuilt or downloaded again.
    fn includes_unrecoverable(&self) -> bool {
        self.order
            .iter()
            .any(|&g| self.plan.groups[g].recovery == Recovery::Never && self.tick(g) != Tick::None)
    }

    fn toggle(&mut self) {
        let Some(row) = self.current() else {
            return;
        };
        let (Row::Group(g) | Row::Item(g, _)) = row;
        if let Sizing::Failed(why) = &self.sizing[g] {
            self.notice = Some(format!(
                "{} could not be measured: {why}",
                self.plan.groups[g].name
            ));
            return;
        }
        match row {
            Row::Group(g) => {
                // A partly ticked group becomes fully ticked first.
                let on = self.tick(g) != Tick::All;
                self.checked[g].fill(on);
            }
            Row::Item(g, i) => self.checked[g][i] = !self.checked[g][i],
        }
        if self.tick(g) != Tick::None {
            self.want(g);
        }
    }

    fn set_all(&mut self, on: bool) {
        for g in self.order.clone() {
            if !matches!(self.sizing[g], Sizing::Failed(_)) {
                self.checked[g].fill(on);
                if on {
                    self.want(g);
                }
            }
        }
    }

    /// Asks for a group that was only found to be measured.
    fn want(&mut self, g: usize) {
        if self.sizing[g] == Sizing::Found {
            self.sizing[g] = Sizing::Wanted;
        }
    }

    /// True while a rule waits to be measured or is being measured.
    fn busy(&self) -> bool {
        self.sizing
            .iter()
            .any(|s| matches!(s, Sizing::Wanted | Sizing::Measuring))
    }

    /// Ticked groups whose sizes are not in.
    fn ticked_unmeasured(&self) -> Vec<usize> {
        self.order
            .iter()
            .copied()
            .filter(|&g| self.sizing[g] != Sizing::Measured && self.tick(g) != Tick::None)
            .collect()
    }

    /// The next rule to measure, when none is being measured: a ticked one
    /// before one only opened, each in the list's order. One at a time, as
    /// two walks at once share one pool of threads and either may give up
    /// waiting for it.
    fn next_to_measure(&mut self) -> Option<String> {
        if self.sizing.contains(&Sizing::Measuring) {
            return None;
        }
        let wanted = |g: &usize| self.sizing[*g] == Sizing::Wanted;
        let g = self
            .order
            .iter()
            .copied()
            .filter(wanted)
            .find(|&g| self.tick(g) != Tick::None)
            .or_else(|| self.order.iter().copied().find(wanted))?;
        self.sizing[g] = Sizing::Measuring;
        Some(self.plan.groups[g].rule_id.clone())
    }

    /// Takes in a rule's measurement. Its items are now what the measurement
    /// found, which may be fewer than were found before; a tick carries over
    /// by path.
    fn measured(&mut self, rule_id: &str, result: std::result::Result<Group, String>) {
        let Some(g) = (0..self.plan.groups.len()).find(|&g| {
            self.plan.groups[g].rule_id == rule_id && self.sizing[g] == Sizing::Measuring
        }) else {
            return;
        };
        let name = self.plan.groups[g].name.clone();
        match result {
            Ok(mut group) if group.measured => {
                let whole = self.tick(g) == Tick::All;
                let before = &self.plan.groups[g];
                let checked = group
                    .items
                    .iter()
                    .map(|item| {
                        before
                            .items
                            .iter()
                            .position(|old| old.path == item.path)
                            .map_or(whole, |i| self.checked[g][i])
                    })
                    .collect();
                if group.items.is_empty() && self.tick(g) != Tick::None {
                    self.notice = Some(format!(
                        "Measured, {name} has nothing to clean: what it found is recent, in use or gone."
                    ));
                }
                group.selected = before.selected;
                self.plan.groups[g] = group;
                self.checked[g] = checked;
                self.sizing[g] = Sizing::Measured;
            }
            Ok(_) => self.fail(g, "it came back unmeasured".into()),
            Err(why) => self.fail(g, why),
        }
        let rows = self.rows().len();
        if self.list.selected().is_some_and(|i| i >= rows) {
            self.list.select(rows.checked_sub(1));
        }
        if self.waiting && self.ticked_unmeasured().is_empty() {
            self.waiting = false;
            if self.selected_count() > 0 {
                self.confirming = true;
            }
        }
    }

    fn fail(&mut self, g: usize, why: String) {
        log::debug!(
            "clean: rule {} could not be measured: {why}",
            self.plan.groups[g].rule_id
        );
        self.notice = Some(format!(
            "{} could not be measured, so it is unticked: {why}",
            self.plan.groups[g].name
        ));
        self.checked[g].fill(false);
        self.sizing[g] = Sizing::Failed(why);
    }

    fn select_row(&mut self, row: Row) {
        if let Some(index) = self.rows().iter().position(|&r| r == row) {
            self.list.select(Some(index));
        }
    }

    fn expand(&mut self) {
        if let Some(Row::Group(g)) = self.current() {
            self.expanded[g] = true;
            self.want(g);
        }
    }

    fn collapse(&mut self) {
        match self.current() {
            Some(Row::Group(g)) => self.expanded[g] = false,
            Some(Row::Item(g, _)) => {
                self.expanded[g] = false;
                self.select_row(Row::Group(g));
            }
            None => {}
        }
    }

    fn step(&mut self, target: impl FnOnce(usize, usize) -> usize) {
        let count = self.rows().len();
        if count > 0 {
            let current = self.list.selected().unwrap_or(0);
            self.list
                .select(Some(target(current, count).min(count - 1)));
        }
    }

    /// Handles a key. `Some` ends the screen: with a choice, or `None` inside
    /// to leave without cleaning.
    fn on_key(&mut self, key: KeyEvent) -> Option<Option<Choice>> {
        self.notice = None;
        if is_ctrl_c(&key) {
            return Some(None);
        }
        if self.waiting {
            if matches!(
                key.code,
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q')
            ) {
                self.waiting = false;
            }
            return None;
        }
        if self.confirming {
            match key.code {
                KeyCode::Enter | KeyCode::Char('y') => {
                    return Some(Some(self.choice(Hold::Costly)));
                }
                KeyCode::Char('h') if self.hold_choice => {
                    return Some(Some(self.choice(Hold::Everything)));
                }
                KeyCode::Char('f') if self.hold_choice => {
                    return Some(Some(self.choice(Hold::Nothing)));
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => self.confirming = false,
                _ => {}
            }
            return None;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Some(None),
            KeyCode::Up | KeyCode::Char('k') => self.step(|i, _| i.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.step(|i, _| i + 1),
            KeyCode::PageUp => self.step(|i, _| i.saturating_sub(10)),
            KeyCode::PageDown => self.step(|i, _| i + 10),
            KeyCode::Home | KeyCode::Char('g') => self.step(|_, _| 0),
            KeyCode::End | KeyCode::Char('G') => self.step(|_, count| count - 1),
            KeyCode::Char(' ') => self.toggle(),
            KeyCode::Right | KeyCode::Char('l') => self.expand(),
            KeyCode::Left | KeyCode::Char('h') => self.collapse(),
            KeyCode::Char('a') => self.set_all(true),
            KeyCode::Char('n') => self.set_all(false),
            KeyCode::Enter => {
                if self.selected_count() == 0 {
                    self.notice = Some("Nothing is ticked. Press space to tick an item.".into());
                } else if self.ticked_unmeasured().is_empty() {
                    self.confirming = true;
                } else {
                    self.waiting = true;
                }
            }
            _ => {}
        }
        None
    }

    fn choice(&self, hold: Hold) -> Choice {
        Choice {
            targets: self.targets(),
            hold,
        }
    }
}

/// The review of a clean. The rules that are on are measured before the list
/// shows; those that are off are found, and each is measured when it is
/// opened or ticked (`options.unselected` is set here, whatever it was).
pub fn run(
    rules: Vec<Rule>,
    env: Env,
    options: Options,
    disk: Option<Disk>,
) -> Result<Option<Choice>> {
    let options = Options {
        unselected: clean::Unselected::Find,
        ..options
    };
    let measure: Measure = Box::new({
        let (rules, env, options) = (rules.clone(), env.clone(), options.clone());
        move |id: &str| {
            clean::measure_rule(&rules, &env, &options, id, SystemTime::now())
                .map_err(|e| e.to_string())
        }
    });
    let job = move |say: &dyn Fn(&str)| {
        let home = env.home().to_path_buf();
        let now = SystemTime::now();
        let plan = clean::plan_with_steps(&rules, &env, &options, now, &mut |step| match step {
            clean::Step::Rule(rule) => say(&rule.name),
            clean::Step::Measuring { items } => {
                say(&format!("{} found", plural(items as u64, "item", "items")));
            }
        })?;
        Ok(Review::new(plan, home, disk))
    };
    review_after(job, Some(measure))
}

/// The same review, over one or more apps and what each left behind.
pub fn run_uninstall(
    plans: Vec<uninstall::Plan>,
    home: PathBuf,
    disk: Option<Disk>,
) -> Result<Option<Choice>> {
    review_after(move |_| Ok(Review::for_uninstall(&plans, home, disk)), None)
}

/// The same review, over the build folders `dkit purge` finds.
pub fn run_purge(
    roots: Vec<PathBuf>,
    env: Env,
    options: purge::Options,
    disk: Option<Disk>,
) -> Result<Option<Choice>> {
    review_after(
        move |say| {
            let home = env.home().to_path_buf();
            let now = SystemTime::now();
            let plan =
                purge::plan_with_steps(&roots, &env, &options, now, &mut |step| match step {
                    purge::Step::Searching(dir) => say(&squeeze(&tilde(dir, &home), 60)),
                    purge::Step::Measuring { folders, files } => say(&format!(
                        "{}: {} read",
                        plural(folders as u64, "build folder", "build folders"),
                        plural(files, "file", "files")
                    )),
                })?;
            Ok(Review::for_purge(&plan, home, disk))
        },
        None,
    )
}

/// The same review, over the installer files `dkit installers` finds.
pub fn run_installers(
    env: Env,
    options: installers::Options,
    disk: Option<Disk>,
) -> Result<Option<Choice>> {
    review_after(
        move |say| {
            say("Downloads and Desktop");
            let home = env.home().to_path_buf();
            let plan = installers::plan(&env, &options, SystemTime::now());
            Ok(Review::for_installers(&plan, home, disk))
        },
        None,
    )
}

/// Measures one rule of a clean by its id, as [`clean::measure_rule`] does.
type Measure = Box<dyn Fn(&str) -> std::result::Result<Group, String> + Send>;

/// Measures rules one at a time on a thread of its own, as the review asks.
/// The thread ends when the review does; a walk under way then finishes on
/// its own, reading only.
struct Measurer {
    ask: Sender<String>,
    answers: Receiver<(String, std::result::Result<Group, String>)>,
}

impl Measurer {
    fn start(measure: Measure) -> Self {
        let (ask, asked) = mpsc::channel::<String>();
        let (answer, answers) = mpsc::channel();
        std::thread::spawn(move || {
            for id in asked {
                let result = measure(&id);
                if answer.send((id, result)).is_err() {
                    break;
                }
            }
        });
        Self { ask, answers }
    }

    /// Hands the review whatever has been measured, and asks for the next
    /// rule it wants. A thread that has stopped fails what it was asked.
    fn serve(&self, review: &mut Review) {
        loop {
            match self.answers.try_recv() {
                Ok((id, result)) => review.measured(&id, result),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    stopped(review);
                    break;
                }
            }
        }
        if let Some(id) = review.next_to_measure()
            && self.ask.send(id.clone()).is_err()
        {
            review.measured(&id, Err("measuring stopped unexpectedly".into()));
        }
    }
}

fn stopped(review: &mut Review) {
    for g in 0..review.sizing.len() {
        if review.sizing[g] == Sizing::Measuring {
            let id = review.plan.groups[g].rule_id.clone();
            review.measured(&id, Err("measuring stopped unexpectedly".into()));
        }
    }
}

/// Runs `job` to build the review while showing what it says it is looking
/// at, then lets the user tick and confirm. With `measure`, rules the job
/// only found are measured as the person opens or ticks them.
fn review_after(
    job: impl FnOnce(&dyn Fn(&str)) -> deskit_core::Result<Review> + Send + 'static,
    measure: Option<Measure>,
) -> Result<Option<Choice>> {
    let mut terminal = ratatui::init();
    let result = session(&mut terminal, job, measure);
    ratatui::restore();
    result
}

fn session(
    terminal: &mut DefaultTerminal,
    job: impl FnOnce(&dyn Fn(&str)) -> deskit_core::Result<Review> + Send + 'static,
    measure: Option<Measure>,
) -> Result<Option<Choice>> {
    let Some(mut review) = scan(terminal, job)? else {
        return Ok(None);
    };
    let measurer = measure.map(Measurer::start);
    loop {
        if let Some(measurer) = &measurer {
            measurer.serve(&mut review);
        }
        terminal.draw(|frame| draw(frame, &mut review))?;
        // While a rule is being measured, look up now and then to take its
        // size in; otherwise wait for a key.
        let key_ready = !review.busy() || event::poll(Duration::from_millis(100))?;
        if key_ready
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
            && let Some(result) = review.on_key(key)
        {
            return Ok(result);
        }
    }
}

/// Builds the review on a background thread while showing what is being
/// scanned. `None` means the user quit while waiting.
fn scan(
    terminal: &mut DefaultTerminal,
    job: impl FnOnce(&dyn Fn(&str)) -> deskit_core::Result<Review> + Send + 'static,
) -> Result<Option<Review>> {
    let current = Arc::new(Mutex::new(String::new()));
    let (sender, result): (_, Receiver<deskit_core::Result<Review>>) = mpsc::channel();
    std::thread::spawn({
        let current = Arc::clone(&current);
        move || {
            let say = |what: &str| {
                if let Ok(mut name) = current.lock() {
                    name.clear();
                    name.push_str(what);
                }
            };
            let _ = sender.send(job(&say));
        }
    });

    let started = Instant::now();
    loop {
        match result.try_recv() {
            Ok(review) => {
                log::debug!(
                    "review: the list shows after {:.3} s",
                    started.elapsed().as_secs_f64()
                );
                return Ok(Some(review?));
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => anyhow::bail!("the scan stopped unexpectedly"),
        }
        let name = current.lock().map(|n| n.clone()).unwrap_or_default();
        terminal.draw(|frame| draw_scanning(frame, &name, started.elapsed()))?;
        if event::poll(Duration::from_millis(80))?
            && let Event::Key(key) = event::read()?
        {
            let quit = matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) || is_ctrl_c(&key);
            if key.kind == KeyEventKind::Press && quit {
                return Ok(None);
            }
        }
    }
}

fn draw_scanning(frame: &mut Frame, rule: &str, elapsed: Duration) {
    let [_, middle, _] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(2),
        Constraint::Fill(1),
    ])
    .areas(frame.area());
    let spinner = SPINNER[(elapsed.as_millis() / 80) as usize % SPINNER.len()];
    let what = if rule.is_empty() {
        "Getting ready"
    } else {
        rule
    };
    let lines = vec![
        Line::from(vec![
            Span::styled(format!("{spinner} "), Style::new().fg(ACCENT)),
            Span::styled(
                format!("Scanning {what}…"),
                Style::new().add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(dim("Nothing is changed while scanning · q to quit")),
    ];
    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), middle);
}

fn recovery_span(recovery: Recovery) -> Span<'static> {
    let (text, color) = match recovery {
        Recovery::Automatic => ("rebuilds itself", Color::Green),
        Recovery::Download => ("re-downloads when needed", Color::Yellow),
        Recovery::Slow => ("slow to rebuild", Color::Yellow),
        Recovery::Never => ("cannot be rebuilt", Color::Red),
    };
    Span::styled(text, Style::new().fg(color))
}

fn tick_span(tick: Tick) -> Span<'static> {
    match tick {
        Tick::All => Span::styled("● ", Style::new().fg(ACCENT)),
        Tick::Some => Span::styled("◐ ", Style::new().fg(ACCENT)),
        Tick::None => Span::styled("○ ", Style::new().fg(DIM)),
    }
}

pub fn draw(frame: &mut Frame, review: &mut Review) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    let verb = review.verb.to_lowercase();
    let bytes = review.selected_bytes();
    // Held items still take up space until their undo period ends.
    let (freed, _) = review.split();
    let mut head = vec![
        Span::styled(
            format!(" {}", review.verb),
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  {} ticked", format::bytes(bytes)),
            Style::new().add_modifier(Modifier::BOLD),
        ),
        dim(format!(" · {} items", review.selected_count())),
    ];
    let unmeasured = review.ticked_unmeasured().len();
    if unmeasured > 0 {
        head.push(dim(format!(
            " · {unmeasured} {} still to measure",
            if unmeasured == 1 { "rule" } else { "rules" }
        )));
    }
    if let Some(disk) = &review.disk {
        head.push(dim(format!(
            " · {} free now → {} after",
            format::bytes(disk.available_bytes),
            format::bytes(disk.available_bytes.saturating_add(freed))
        )));
    }
    frame.render_widget(Paragraph::new(Line::from(head)), header);

    if review.order.is_empty() {
        let empty = Paragraph::new(dim(format!("Nothing to {verb} right now.")))
            .alignment(Alignment::Center)
            .block(panel("Review"));
        frame.render_widget(empty, body);
    } else {
        let name_width = review
            .order
            .iter()
            .map(|&g| review.plan.groups[g].name.chars().count())
            .max()
            .unwrap_or(0);
        let items: Vec<ListItem> = review
            .rows()
            .into_iter()
            .map(|row| ListItem::new(row_line(review, row, name_width)))
            .collect();
        let list = List::new(items)
            .block(panel("Review · untick anything you want to keep"))
            .highlight_style(Style::new().add_modifier(Modifier::BOLD))
            .highlight_symbol("▌");
        frame.render_stateful_widget(list, body, &mut review.list);
    }

    let foot = if let Some(notice) = &review.notice {
        Line::from(Span::styled(
            format!(" {notice}"),
            Style::new().fg(Color::Yellow),
        ))
    } else if review.waiting {
        let names: Vec<&str> = review
            .ticked_unmeasured()
            .into_iter()
            .map(|g| review.plan.groups[g].name.as_str())
            .collect();
        Line::from(vec![
            Span::styled(
                format!(" Measuring {} before asking", names.join(", ")),
                Style::new().fg(Color::Yellow),
            ),
            dim(" · esc to go back"),
        ])
    } else {
        hints(&[
            ("↑↓", "move"),
            ("space", "tick"),
            ("→ ←", "open / close"),
            ("a n", "all / none"),
            ("enter", verb.as_str()),
            ("q", super::leave()),
        ])
    };
    frame.render_widget(Paragraph::new(foot), footer);

    if review.confirming {
        draw_confirm(frame, review);
    }
}

fn row_line(review: &Review, row: Row, name_width: usize) -> Line<'static> {
    match row {
        Row::Group(g) => {
            let group = &review.plan.groups[g];
            let fold = if review.expanded[g] { "▾ " } else { "▸ " };
            let ticked = review.group_selected_bytes(g);
            let sizing = &review.sizing[g];
            let measured = *sizing == Sizing::Measured;
            // Show what is ticked; when that is only part, show the whole too.
            let size = if !measured {
                format!("{:>9}", "–")
            } else if ticked == group.bytes || ticked == 0 {
                format!("{:>9}", format::bytes(group.bytes))
            } else {
                format!("{:>9}", format::bytes(ticked))
            };
            let mut spans = vec![
                dim(format!(" {fold}")),
                tick_span(review.tick(g)),
                Span::raw(format!("{:<name_width$}", group.name)),
                Span::raw(format!("  {size}")),
                dim(format!(
                    "  {:>4} {:<5}  ",
                    group.items.len(),
                    if group.items.len() == 1 {
                        "item"
                    } else {
                        "items"
                    }
                )),
                recovery_span(group.recovery),
            ];
            match sizing {
                Sizing::Measured if ticked != group.bytes && ticked != 0 => {
                    spans.push(dim(format!("  of {}", format::bytes(group.bytes))));
                }
                Sizing::Measured => {}
                Sizing::Found => spans.push(dim("  not measured · → or space measures it")),
                Sizing::Wanted => spans.push(dim("  to be measured")),
                Sizing::Measuring => {
                    spans.push(Span::styled("  measuring…", Style::new().fg(ACCENT)))
                }
                Sizing::Failed(_) => spans.push(dim("  could not be measured")),
            }
            Line::from(spans)
        }
        Row::Item(g, i) => {
            let item = &review.plan.groups[g].items[i];
            let on = review.checked[g][i];
            let mut path = tilde(&item.path, &review.home);
            if item.is_dir {
                path.push(dir_mark(&path));
            }
            let note = review.notes.get(g).and_then(|notes| notes.get(i));
            Line::from(vec![
                Span::raw("      "),
                tick_span(if on { Tick::All } else { Tick::None }),
                Span::raw(match review.sizing[g] {
                    Sizing::Measured => format!("{:>9}  ", format::bytes(item.bytes)),
                    _ => format!("{:>9}  ", "–"),
                }),
                if on { Span::raw(path) } else { dim(path) },
                dim(note.map_or(String::new(), |note| format!("  {note}"))),
            ])
        }
    }
}

fn draw_confirm(frame: &mut Frame, review: &Review) {
    let verb = review.verb.to_lowercase();
    let days = HOLD_PERIOD.as_secs() / 86_400;
    let key = |k: &str| {
        Span::styled(
            format!("  {k:<6}"),
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        )
    };
    let mut lines = vec![
        Line::default(),
        Line::from(Span::styled(
            format!(
                "  {} {} items · {}?",
                review.verb,
                review.selected_count(),
                format::bytes(review.selected_bytes())
            ),
            Style::new().add_modifier(Modifier::BOLD),
        )),
        Line::default(),
    ];
    let (freed, held) = review.split();
    if freed > 0 {
        lines.push(Line::from(format!(
            "  {} rebuilds itself. It is freed at once and cannot be undone.",
            format::bytes(freed)
        )));
    }
    if held > 0 {
        lines.push(Line::from(format!(
            "  {} is moved aside, not deleted. You can undo for {days} days;",
            format::bytes(held)
        )));
        lines.push(Line::from("  after that its space is freed."));
    }
    if review.includes_unrecoverable() {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            "  This includes items that cannot be rebuilt once the space is freed.",
            Style::new().fg(Color::Red),
        )));
    }
    lines.extend([
        Line::default(),
        Line::from(vec![key("enter"), Span::raw(verb.clone())]),
    ]);
    if review.hold_choice {
        lines.extend([
            Line::from(vec![
                key("h"),
                Span::raw(format!(
                    "{verb} and hold everything, so all of it can be undone"
                )),
            ]),
            Line::from(vec![
                key("f"),
                Span::raw(format!("{verb} and free all the space now, no undo")),
            ]),
        ]);
    }
    lines.push(Line::from(vec![key("esc"), Span::raw("go back")]));

    let area = centered(frame.area(), 74, lines.len() as u16 + 3);
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(lines).block(panel("Confirm")), area);
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::KeyModifiers;

    use super::*;
    use crate::tui::render_to_string;

    const GB: u64 = deskit_core::format::BASE.pow(3);

    fn group(id: &str, name: &str, recovery: Recovery, selected: bool, sizes: &[u64]) -> Group {
        Group {
            rule_id: id.into(),
            name: name.into(),
            description: String::new(),
            category: Category::Caches,
            recovery,
            selected,
            measured: true,
            bytes: sizes.iter().sum(),
            file_count: 0,
            items: sizes
                .iter()
                .enumerate()
                .map(|(i, &bytes)| Item {
                    path: PathBuf::from(format!("/home/sam/Library/Caches/{id}-{i}")),
                    bytes,
                    is_dir: true,
                    file_count: 1,
                })
                .collect(),
            unreadable: Vec::new(),
            own_cleanup: None,
        }
    }

    fn review() -> Review {
        let groups = vec![
            group("logs", "App logs", Recovery::Download, true, &[GB]),
            group("trash", "Trash", Recovery::Never, false, &[9 * GB]),
            group("empty", "Empty", Recovery::Automatic, true, &[]),
            group(
                "caches",
                "App caches",
                Recovery::Automatic,
                true,
                &[4 * GB, 2 * GB],
            ),
        ];
        let plan = Plan {
            total_bytes: 7 * GB,
            item_count: 3,
            groups,
            skipped: Vec::new(),
        };
        Review::new(plan, PathBuf::from("/home/sam"), None)
    }

    fn press(review: &mut Review, code: KeyCode) -> Option<Option<Choice>> {
        review.on_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn screen(review: &mut Review) -> String {
        render_to_string(100, 20, |frame| draw(frame, review))
    }

    #[test]
    fn starts_with_default_rules_ticked_largest_first() {
        let mut r = review();
        // caches (6 GB), logs (1 GB), then the off-by-default trash; empty is hidden.
        assert_eq!(r.rows(), [Row::Group(3), Row::Group(0), Row::Group(1)]);
        assert_eq!((r.selected_bytes(), r.selected_count()), (7 * GB, 3));
        assert_eq!(r.tick(1), Tick::None);

        let text = screen(&mut r);
        assert!(
            text.contains("7.0 GB ticked") && text.contains("3 items"),
            "{text}"
        );
        assert!(text.find("App caches").unwrap() < text.find("App logs").unwrap());
        assert!(text.contains("cannot be rebuilt") && !text.contains("Empty"));
    }

    #[test]
    fn ticking_items_and_groups_updates_the_total() {
        let mut r = review();
        press(&mut r, KeyCode::Right); // open App caches
        assert_eq!(r.rows().len(), 5);
        press(&mut r, KeyCode::Down);
        press(&mut r, KeyCode::Char(' ')); // untick the 4 GB item
        assert_eq!(r.tick(3), Tick::Some);
        assert_eq!((r.selected_bytes(), r.selected_count()), (3 * GB, 2));
        let text = screen(&mut r);
        assert!(
            text.contains("2.0 GB") && text.contains("of 6.0 GB"),
            "{text}"
        );

        // Space on a partly ticked group ticks all of it, then none.
        press(&mut r, KeyCode::Left);
        assert_eq!(r.current(), Some(Row::Group(3)));
        assert_eq!(r.rows().len(), 3);
        press(&mut r, KeyCode::Char(' '));
        assert_eq!(r.tick(3), Tick::All);
        press(&mut r, KeyCode::Char(' '));
        assert_eq!(r.tick(3), Tick::None);
        assert_eq!(r.selected_bytes(), GB);

        press(&mut r, KeyCode::Char('a'));
        assert_eq!((r.selected_bytes(), r.selected_count()), (16 * GB, 4));
        press(&mut r, KeyCode::Char('n'));
        assert_eq!(r.selected_count(), 0);
    }

    #[test]
    fn cleaning_needs_a_selection_and_a_confirmation() {
        let mut r = review();
        press(&mut r, KeyCode::Char('n'));
        assert!(press(&mut r, KeyCode::Enter).is_none());
        assert!(!r.confirming && r.notice.is_some());

        press(&mut r, KeyCode::Char(' ')); // tick App caches
        assert!(press(&mut r, KeyCode::Enter).is_none());
        assert!(r.confirming);
        let text = screen(&mut r);
        assert!(text.contains("Clean 2 items · 6.0 GB?"), "{text}");
        assert!(text.contains("6.0 GB rebuilds itself. It is freed at once"));
        assert!(!text.contains("moved aside"));
        assert!(!text.contains("cannot be rebuilt once"));

        // Esc backs out without cleaning; other keys do nothing here.
        assert!(press(&mut r, KeyCode::Char(' ')).is_none());
        assert_eq!(r.selected_count(), 2);
        assert!(press(&mut r, KeyCode::Esc).is_none());
        assert!(!r.confirming);

        press(&mut r, KeyCode::Enter);
        let choice = press(&mut r, KeyCode::Enter).unwrap().unwrap();
        assert_eq!(choice.hold, Hold::Costly);
        assert!(
            choice
                .targets
                .iter()
                .all(|t| t.recovery == Recovery::Automatic)
        );
        let paths: Vec<_> = choice
            .targets
            .iter()
            .map(|t| t.path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            paths,
            [
                "/home/sam/Library/Caches/caches-0",
                "/home/sam/Library/Caches/caches-1"
            ]
        );
        assert!(choice.targets.iter().all(|t| t.rule_id == "caches"));
    }

    #[test]
    fn freeing_now_is_a_separate_key_and_trash_gets_a_warning() {
        let mut r = review();
        press(&mut r, KeyCode::End);
        press(&mut r, KeyCode::Char(' ')); // tick Trash
        press(&mut r, KeyCode::Enter);
        let text = screen(&mut r);
        assert!(text.contains("cannot be rebuilt once the space is freed"));
        // Caches rebuild themselves; the logs here and the trash do not.
        assert!(text.contains("6.0 GB rebuilds itself"), "{text}");
        assert!(text.contains("10.0 GB is moved aside, not deleted") && text.contains("7 days"));
        let choice = press(&mut r, KeyCode::Char('f')).unwrap().unwrap();
        assert_eq!(choice.hold, Hold::Nothing);
        assert_eq!(choice.targets.len(), 4);

        let mut r = review();
        press(&mut r, KeyCode::Enter);
        let choice = press(&mut r, KeyCode::Char('h')).unwrap().unwrap();
        assert_eq!(choice.hold, Hold::Everything);
    }

    #[test]
    fn header_counts_only_space_that_is_free_straight_after() {
        let mut r = review();
        r.disk = Some(Disk {
            name: "disk".into(),
            mount_point: "/".into(),
            file_system: "apfs".into(),
            total_bytes: 900 * GB,
            available_bytes: 100 * GB,
            used_bytes: 800 * GB,
            removable: false,
            io: None,
        });
        assert_eq!(r.split(), (6 * GB, GB));
        let text = render_to_string(110, 20, |frame| draw(frame, &mut r));
        assert!(text.contains("7.0 GB ticked"), "{text}");
        assert!(text.contains("100 GB free now → 106 GB after"), "{text}");
    }

    /// A clean's review as the list first shows it: the rule that is on
    /// measured, the rules that are off found, with no size.
    fn lazy_review() -> Review {
        let found = |id: &str, name: &str, recovery, count: usize| {
            let mut group = group(id, name, recovery, false, &vec![0; count]);
            group.measured = false;
            group
        };
        let plan = Plan {
            total_bytes: 6 * GB,
            item_count: 2,
            groups: vec![
                group(
                    "caches",
                    "App caches",
                    Recovery::Automatic,
                    true,
                    &[4 * GB, 2 * GB],
                ),
                found("uv", "uv cache", Recovery::Download, 2),
                found("trash", "Trash", Recovery::Never, 1),
            ],
            skipped: Vec::new(),
        };
        Review::new(plan, PathBuf::from("/home/sam"), None)
    }

    /// What measuring `id` would give: its items, of which those listed in
    /// `kept` survive the age limit and the running-app check.
    fn measured_group(review: &Review, id: &str, kept: &[(usize, u64)]) -> Group {
        let found = review.plan.groups.iter().find(|g| g.rule_id == id).unwrap();
        let mut group = found.clone();
        group.measured = true;
        group.items = kept
            .iter()
            .map(|&(i, bytes)| Item {
                bytes,
                ..found.items[i].clone()
            })
            .collect();
        group.bytes = kept.iter().map(|&(_, bytes)| bytes).sum();
        group
    }

    fn select(review: &mut Review, id: &str) {
        let g = review
            .plan
            .groups
            .iter()
            .position(|g| g.rule_id == id)
            .unwrap();
        review.select_row(Row::Group(g));
    }

    #[test]
    fn off_rules_are_listed_as_found_with_no_size_and_nothing_is_measured_unasked() {
        let mut r = lazy_review();
        assert_eq!((r.selected_bytes(), r.selected_count()), (6 * GB, 2));
        assert!(!r.busy());
        assert_eq!(r.next_to_measure(), None);
        let text = screen(&mut r);
        assert!(text.contains("6.0 GB ticked"), "{text}");
        assert!(
            text.contains("uv cache") && text.contains("not measured · → or space measures it"),
            "{text}"
        );
        // Moving past a rule asks for nothing either.
        press(&mut r, KeyCode::Down);
        press(&mut r, KeyCode::Down);
        assert!(!r.busy());
    }

    #[test]
    fn an_off_rule_is_measured_when_opened_or_ticked_one_at_a_time_ticked_first() {
        let mut r = lazy_review();
        select(&mut r, "uv");
        press(&mut r, KeyCode::Right); // open: wanted, not ticked
        select(&mut r, "trash");
        press(&mut r, KeyCode::Char(' ')); // tick: wanted and ticked
        assert!(r.busy());

        assert_eq!(r.next_to_measure().as_deref(), Some("trash"));
        assert_eq!(r.next_to_measure(), None, "one at a time");
        assert!(screen(&mut r).contains("measuring…"));
        let trash = measured_group(&r, "trash", &[(0, 9 * GB)]);
        r.measured("trash", Ok(trash));
        assert_eq!(r.selected_bytes(), 15 * GB);

        assert_eq!(r.next_to_measure().as_deref(), Some("uv"));
        let uv = measured_group(&r, "uv", &[(1, 3 * GB), (0, GB)]);
        r.measured("uv", Ok(uv));
        assert!(!r.busy());
        assert_eq!(r.next_to_measure(), None);
        // Opened, not ticked: its size shows and nothing of it is ticked.
        let text = screen(&mut r);
        assert!(
            text.contains("4.0 GB") && !text.contains("not measured"),
            "{text}"
        );
        assert_eq!(r.selected_bytes(), 15 * GB);
    }

    // The safety of the lazy list: a ticked rule that has only been found
    // has had no age limit and no running-app check, so nothing of it is
    // carried out until its measurement is in, and then only what that
    // measurement kept.
    #[test]
    fn a_ticked_rule_is_carried_out_only_once_measured_and_only_what_was_kept() {
        let mut r = lazy_review();
        select(&mut r, "uv");
        press(&mut r, KeyCode::Char(' '));
        assert_eq!(r.ticked_unmeasured().len(), 1);
        assert!(screen(&mut r).contains("1 rule still to measure"));
        // Whatever is ticked, only measured rules are ever handed on.
        assert!(r.targets().iter().all(|t| t.rule_id == "caches"));

        assert!(press(&mut r, KeyCode::Enter).is_none());
        assert!(r.waiting && !r.confirming);
        let text = screen(&mut r);
        assert!(text.contains("Measuring uv cache before asking"), "{text}");
        // No key carries it out while it waits; esc goes back to the list.
        for code in [KeyCode::Enter, KeyCode::Char('y'), KeyCode::Char('f')] {
            assert!(press(&mut r, code).is_none());
            assert!(!r.confirming);
        }
        press(&mut r, KeyCode::Esc);
        assert!(!r.waiting && !r.confirming);
        press(&mut r, KeyCode::Enter);
        assert!(r.waiting);

        // The measurement left the second item out (too recent, or its app
        // running): the confirmation opens on what was kept.
        assert_eq!(r.next_to_measure().as_deref(), Some("uv"));
        let uv = measured_group(&r, "uv", &[(0, 3 * GB)]);
        let left = r.plan.groups[1].items[1].path.clone();
        r.measured("uv", Ok(uv));
        assert!(!r.waiting && r.confirming);
        let text = screen(&mut r);
        assert!(text.contains("Clean 3 items · 9.0 GB?"), "{text}");
        let choice = press(&mut r, KeyCode::Enter).unwrap().unwrap();
        let uv: Vec<&Target> = choice
            .targets
            .iter()
            .filter(|t| t.rule_id == "uv")
            .collect();
        assert_eq!(uv.len(), 1);
        assert_eq!(uv[0].bytes, 3 * GB);
        assert!(choice.targets.iter().all(|t| t.path != left));
    }

    #[test]
    fn a_rule_that_could_not_be_measured_is_unticked_and_cannot_be_ticked() {
        let mut r = lazy_review();
        select(&mut r, "uv");
        press(&mut r, KeyCode::Char(' '));
        press(&mut r, KeyCode::Enter);
        assert!(r.waiting);
        assert_eq!(r.next_to_measure().as_deref(), Some("uv"));
        r.measured("uv", Err("the folder went away".into()));
        // The rest is still ticked, so the confirmation opens without it.
        assert!(!r.waiting && r.confirming);
        assert_eq!(r.tick(1), Tick::None);
        press(&mut r, KeyCode::Esc);
        assert!(screen(&mut r).contains("could not be measured"));
        press(&mut r, KeyCode::Char(' '));
        assert_eq!(r.tick(1), Tick::None);
        assert!(
            r.notice
                .as_deref()
                .unwrap()
                .contains("the folder went away")
        );
        press(&mut r, KeyCode::Char('a'));
        assert_eq!(r.tick(1), Tick::None);
        assert!(r.targets().iter().all(|t| t.rule_id != "uv"));
    }

    // The same path with the real planner and the thread that measures,
    // against a made-up home: no terminal, nothing moved.
    #[test]
    fn the_list_measures_an_off_rule_with_the_planner_on_its_own_thread() {
        let dir = tempfile::tempdir().unwrap();
        // Not `canonicalize`: on Windows its `\\?\` form matches no rule's path.
        let home = deskit_core::env::real_path(dir.path()).unwrap();
        let file = |relative: &str| {
            let path = home.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, [1u8; 5_000]).unwrap();
            path
        };
        file("Library/Caches/app/x");
        let old = file("Library/Logs/old.log");
        let new = file("Library/Logs/new.log");
        let now = SystemTime::now();
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(now - Duration::from_secs(30 * 86_400))
            .unwrap();
        let rules = clean::rules::parse(
            r#"
            [[rule]]
            id = "caches"
            name = "Caches"
            description = "d"
            category = "caches"
            recovery = "automatic"
            paths = ["~/Library/Caches/*"]

            [[rule]]
            id = "logs"
            name = "Old logs"
            description = "d"
            category = "logs"
            recovery = "download"
            paths = ["~/Library/Logs/*"]
            min_age_days = 7
            default = false
            "#,
        )
        .unwrap();
        let env = Env::new(&home);
        let options = Options {
            unselected: clean::Unselected::Find,
            ..Default::default()
        };
        let plan = clean::plan(&rules, &env, &options, now).unwrap();
        let mut r = Review::new(plan, home.clone(), None);
        assert_eq!(r.plan.groups[1].items.len(), 2);
        let measurer = Measurer::start(Box::new({
            let (rules, env, options) = (rules.clone(), env.clone(), options.clone());
            move |id: &str| {
                clean::measure_rule(&rules, &env, &options, id, SystemTime::now())
                    .map_err(|e| e.to_string())
            }
        }));

        select(&mut r, "logs");
        press(&mut r, KeyCode::Char(' '));
        press(&mut r, KeyCode::Enter);
        assert!(r.waiting);
        let started = Instant::now();
        while r.busy() {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "never measured"
            );
            measurer.serve(&mut r);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(r.confirming);
        let choice = press(&mut r, KeyCode::Enter).unwrap().unwrap();
        let paths: Vec<&PathBuf> = choice.targets.iter().map(|t| &t.path).collect();
        assert!(paths.contains(&&old) && !paths.contains(&&new), "{paths:?}");
        assert!(old.exists() && new.exists());
    }

    /// Prints the review screen so layout changes can be eyeballed:
    /// `cargo test -p deskit preview -- --ignored --nocapture`
    #[test]
    #[ignore = "prints a preview, asserts nothing"]
    fn preview_clean() {
        let mut r = review();
        press(&mut r, KeyCode::Right);
        press(&mut r, KeyCode::Down);
        press(&mut r, KeyCode::Char(' '));
        println!("{}", render_to_string(96, 12, |frame| draw(frame, &mut r)));
        press(&mut r, KeyCode::Enter);
        println!("{}", render_to_string(96, 16, |frame| draw(frame, &mut r)));
    }

    /// `cargo test -p deskit preview -- --ignored --nocapture`
    #[test]
    #[ignore = "prints a preview, asserts nothing"]
    fn preview_clean_measured_on_asking() {
        let mut r = lazy_review();
        select(&mut r, "uv");
        press(&mut r, KeyCode::Char(' '));
        select(&mut r, "trash");
        press(&mut r, KeyCode::Right);
        r.next_to_measure();
        println!("{}", render_to_string(100, 10, |frame| draw(frame, &mut r)));
        press(&mut r, KeyCode::Enter);
        println!("{}", render_to_string(100, 10, |frame| draw(frame, &mut r)));
    }

    fn purge_review() -> Review {
        let found = |project: &str, kind: &str, bytes, idle: Option<u64>| {
            let kind = purge::KINDS.iter().find(|k| k.id == kind).unwrap();
            let project = PathBuf::from(format!("/home/sam/code/{project}"));
            purge::Found {
                kind: kind.id,
                name: kind.name,
                path: project.join(kind.folder),
                project,
                recovery: kind.recovery,
                bytes,
                file_count: 5,
                idle_days: idle,
                selected: idle.is_some_and(|days| days >= 30),
            }
        };
        let plan = purge::Plan {
            roots: vec![PathBuf::from("/home/sam/code")],
            min_idle_days: 30,
            total_bytes: 5 * GB,
            item_count: 2,
            found: vec![
                found("shop", "node-modules", 4 * GB, Some(400)),
                found("tool", "rust-target", 3 * GB, Some(2)),
                found("blog", "node-modules", 2 * GB, Some(3)),
                found("api", "python-venv", GB, Some(45)),
            ],
            skipped: Vec::new(),
            unreadable: Vec::new(),
        };
        Review::for_purge(&plan, PathBuf::from("/home/sam"), None)
    }

    #[test]
    fn uninstall_review_leads_with_the_app_and_carries_its_identifier() {
        use deskit_core::uninstall::{App, Item as Found, Match};
        let found = |path: &str, what: &'static str, matched, recovery, bytes| Found {
            path: PathBuf::from(path),
            what,
            matched,
            recovery,
            bytes,
            is_dir: true,
            selected: matched != Match::Name,
        };
        let plan = uninstall::Plan {
            app: App {
                name: "Chat".into(),
                bundle_id: "com.example.chat".into(),
                version: None,
                path: PathBuf::from("/Applications/Chat.app"),
                blocked: None,
                needs_admin: false,
            },
            total_bytes: 7 * GB,
            item_count: 4,
            items: vec![
                found(
                    "/Applications/Chat.app",
                    "The app",
                    Match::App,
                    Recovery::Download,
                    GB,
                ),
                found(
                    "/home/sam/Library/Caches/com.example.chat",
                    "Caches",
                    Match::Id,
                    Recovery::Automatic,
                    4 * GB,
                ),
                found(
                    "/home/sam/Library/Containers/com.example.chat",
                    "App data",
                    Match::Id,
                    Recovery::Never,
                    GB,
                ),
                found(
                    "/home/sam/Library/Application Support/com.example.chat",
                    "App data",
                    Match::Id,
                    Recovery::Never,
                    GB,
                ),
                found(
                    "/home/sam/Library/Application Support/Chat",
                    "App data",
                    Match::Name,
                    Recovery::Never,
                    9 * GB,
                ),
            ],
            unreadable: Vec::new(),
        };
        let mut r = Review::for_uninstall(
            std::slice::from_ref(&plan),
            PathBuf::from("/home/sam"),
            None,
        );
        assert_eq!((r.selected_bytes(), r.selected_count()), (7 * GB, 4));
        let text = screen(&mut r);
        assert!(text.contains(" Uninstall  7.0 GB ticked"), "{text}");
        assert!(text.find("The app").unwrap() < text.find("Caches").unwrap());
        assert!(text.contains("App data") && text.contains("2 items"));
        assert!(text.contains("enter uninstall"));

        press(&mut r, KeyCode::Enter);
        let text = screen(&mut r);
        assert!(text.contains("Uninstall 4 items · 7.0 GB?"), "{text}");
        assert!(text.contains("4.0 GB rebuilds itself"));
        assert!(text.contains("3.0 GB is moved aside, not deleted"));
        assert!(text.contains("cannot be rebuilt once the space is freed"));
        let choice = press(&mut r, KeyCode::Enter).unwrap().unwrap();
        // The app first; the name-only match is not there at all.
        assert_eq!(choice.targets.len(), 4);
        assert!(choice.targets[0].path.ends_with("Chat.app"));
        assert!(
            choice
                .targets
                .iter()
                .all(|t| t.rule_id == "com.example.chat")
        );
        assert!(
            !choice
                .targets
                .iter()
                .any(|t| t.path.ends_with("Application Support/Chat"))
        );
        assert_eq!(choice.targets[1].recovery, Recovery::Automatic);

        // A second app in the same review keeps its items under its own
        // identifier, in groups of its own, after the first app's.
        let mut other = plan.clone();
        other.app.name = "Notes".into();
        other.app.bundle_id = "org.sample.notes".into();
        other.items.truncate(2);
        other.items[0].path = PathBuf::from("/Applications/Notes.app");
        other.items[1].path = PathBuf::from("/home/sam/Library/Caches/org.sample.notes");
        (other.total_bytes, other.item_count) = (5 * GB, 2);
        let mut r = Review::for_uninstall(&[plan, other], PathBuf::from("/home/sam"), None);
        assert_eq!((r.selected_bytes(), r.selected_count()), (12 * GB, 6));
        let text = screen(&mut r);
        for expected in [
            " Uninstall  12.0 GB ticked",
            "Chat · The app",
            "Chat · Caches",
            "Notes · The app",
            "Notes · Caches",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
        assert!(text.find("Chat · App data").unwrap() < text.find("Notes · The app").unwrap());
        press(&mut r, KeyCode::Enter);
        let choice = press(&mut r, KeyCode::Enter).unwrap().unwrap();
        let ids: Vec<&str> = choice.targets.iter().map(|t| t.rule_id.as_str()).collect();
        assert_eq!(ids[..4], ["com.example.chat"; 4]);
        assert_eq!(ids[4..], ["org.sample.notes"; 2]);
        // Each app comes before its own files.
        assert!(choice.targets[4].path.ends_with("Notes.app"));
        assert!(choice.targets[5].path.ends_with("org.sample.notes"));
    }

    #[test]
    fn purge_review_ticks_idle_projects_and_says_how_idle() {
        let mut r = purge_review();
        // Only the 4 GB and 1 GB folders belong to idle projects.
        assert_eq!((r.selected_bytes(), r.selected_count()), (5 * GB, 2));
        let text = screen(&mut r);
        assert!(text.contains(" Purge  5.0 GB ticked"), "{text}");
        assert!(text.contains("Node packages") && text.contains("of 6.0 GB"));
        assert!(text.contains("Rust build output") && text.contains("slow to rebuild"));
        // Groups with nothing ticked sort after the others.
        assert!(text.find("Python environments").unwrap() < text.find("Rust build").unwrap());
        assert!(text.contains("enter purge") && !text.contains("Clean"));

        press(&mut r, KeyCode::Right); // open Node packages
        let text = screen(&mut r);
        assert!(
            text.contains("~/code/shop/node_modules/  idle 13 months"),
            "{text}"
        );
        assert!(text.contains("~/code/blog/node_modules/  idle 3 days"));

        press(&mut r, KeyCode::Enter);
        let text = screen(&mut r);
        assert!(text.contains("Purge 2 items · 5.0 GB?"), "{text}");
        assert!(text.contains("5.0 GB is moved aside, not deleted"));
        assert!(text.contains("purge and free all the space now"));
        let choice = press(&mut r, KeyCode::Enter).unwrap().unwrap();
        assert_eq!(choice.hold, Hold::Costly);
        let ids: Vec<&str> = choice.targets.iter().map(|t| t.rule_id.as_str()).collect();
        assert_eq!(ids, ["node-modules", "python-venv"]);
        assert!(choice.targets[0].path.ends_with("shop/node_modules"));
    }

    fn installers_review() -> Review {
        let found = |file: &str, kind: &str, bytes, age: Option<u64>| {
            let kind = installers::KINDS.iter().find(|k| k.id == kind).unwrap();
            installers::Found {
                kind: kind.id,
                name: kind.name,
                path: PathBuf::from(format!("/home/sam/Downloads/{file}")),
                recovery: kind.recovery,
                bytes,
                age_days: age,
                selected: age.is_some_and(|days| days >= 7),
            }
        };
        let plan = installers::Plan {
            folders: vec![PathBuf::from("/home/sam/Downloads")],
            min_age_days: 7,
            total_bytes: 5 * GB,
            item_count: 2,
            found: vec![
                found("Editor.dmg", "disk-image", 4 * GB, Some(400)),
                found("Browser.dmg", "disk-image", 2 * GB, Some(3)),
                found("tool.pkg", "mac-package", GB, Some(45)),
            ],
            skipped: Vec::new(),
            unreadable: Vec::new(),
        };
        Review::for_installers(&plan, PathBuf::from("/home/sam"), None)
    }

    #[test]
    fn installers_review_ticks_old_files_and_offers_no_way_to_skip_the_hold() {
        let mut r = installers_review();
        assert_eq!((r.selected_bytes(), r.selected_count()), (5 * GB, 2));
        let text = screen(&mut r);
        assert!(text.contains(" Remove  5.0 GB ticked"), "{text}");
        assert!(text.contains("Disk images") && text.contains("of 6.0 GB"));
        assert!(text.contains("macOS packages"));
        assert!(text.contains("re-downloads when needed"));
        assert!(text.contains("enter remove"));
        // Kinds with nothing found are not listed.
        assert!(!text.contains("Debian") && !text.contains("RPM"));

        press(&mut r, KeyCode::Right); // open Disk images
        let text = screen(&mut r);
        assert!(
            text.contains("~/Downloads/Editor.dmg  13 months old"),
            "{text}"
        );
        assert!(text.contains("~/Downloads/Browser.dmg  3 days old"));

        press(&mut r, KeyCode::Enter);
        assert!(r.confirming);
        let text = screen(&mut r);
        assert!(text.contains("Remove 2 items · 5.0 GB?"), "{text}");
        assert!(text.contains("5.0 GB is moved aside, not deleted") && text.contains("7 days"));
        assert!(!text.contains("free all the space now"));
        assert!(!text.contains("hold everything"));
        // The keys that choose another hold elsewhere do nothing here.
        assert!(press(&mut r, KeyCode::Char('f')).is_none());
        assert!(press(&mut r, KeyCode::Char('h')).is_none());
        assert!(r.confirming);
        let choice = press(&mut r, KeyCode::Enter).unwrap().unwrap();
        assert_ne!(choice.hold, Hold::Nothing);
        let ids: Vec<&str> = choice.targets.iter().map(|t| t.rule_id.as_str()).collect();
        assert_eq!(ids, ["disk-image", "mac-package"]);
        assert!(choice.targets[0].path.ends_with("Downloads/Editor.dmg"));
        assert!(choice.targets.iter().all(|t| !t.is_dir));
    }

    /// `cargo test -p deskit preview -- --ignored --nocapture`
    #[test]
    #[ignore = "prints a preview, asserts nothing"]
    fn preview_installers() {
        let mut r = installers_review();
        press(&mut r, KeyCode::Right);
        println!("{}", render_to_string(96, 12, |frame| draw(frame, &mut r)));
        press(&mut r, KeyCode::Enter);
        println!("{}", render_to_string(96, 14, |frame| draw(frame, &mut r)));
    }

    /// `cargo test -p deskit preview -- --ignored --nocapture`
    #[test]
    #[ignore = "prints a preview, asserts nothing"]
    fn preview_purge() {
        let mut r = purge_review();
        press(&mut r, KeyCode::Right);
        println!("{}", render_to_string(96, 12, |frame| draw(frame, &mut r)));
        press(&mut r, KeyCode::Enter);
        println!("{}", render_to_string(96, 16, |frame| draw(frame, &mut r)));
    }

    #[test]
    fn quitting_returns_no_choice() {
        for code in [KeyCode::Char('q'), KeyCode::Esc] {
            assert!(matches!(press(&mut review(), code), Some(None)));
        }
        let mut r = review();
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        press(&mut r, KeyCode::Enter);
        assert!(matches!(r.on_key(ctrl_c), Some(None)));
    }

    #[test]
    fn empty_plan_and_tiny_terminals_draw_without_panicking() {
        let plan = Plan {
            total_bytes: 0,
            item_count: 0,
            groups: Vec::new(),
            skipped: Vec::new(),
        };
        let mut empty = Review::new(plan, PathBuf::from("/home/sam"), None);
        assert!(screen(&mut empty).contains("Nothing to clean right now."));
        assert!(press(&mut empty, KeyCode::Char(' ')).is_none());
        assert!(press(&mut empty, KeyCode::Enter).is_none());

        let mut r = review();
        press(&mut r, KeyCode::Enter);
        for (w, h) in [(1, 1), (10, 3), (40, 6), (300, 8)] {
            render_to_string(w, h, |frame| draw(frame, &mut r));
        }
        render_to_string(30, 5, |frame| {
            draw_scanning(frame, "App caches", Duration::ZERO)
        });
    }
}
