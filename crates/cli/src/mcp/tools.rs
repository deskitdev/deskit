//! The tools an assistant is offered, and the limits on them.
//!
//! Three rules shape this file:
//!
//! 1. **Nothing is removed that was not previewed.** `clean`, `purge`,
//!    `installers` and `uninstall` take no description of what to remove.
//!    They take a token that a preview issued, and remove exactly what that
//!    preview listed.
//! 2. **Nothing an assistant removes is final by its choice.** There is no
//!    release tool, no way to free held items, and no way to skip holding.
//!    Only what rebuilds itself is freed at once, as in a default clean.
//! 3. **Protection can be added, not taken away.** The keep list can be
//!    extended here but not shortened.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use deskit_core::held::{
    self, HOLD_PERIOD, Hold, ItemStatus, KeepList, Outcome, Recovery, Store, Target,
};
use deskit_core::{Env, analyze, clean, doctor, format, installers, purge, status, uninstall};
use serde_json::{Value, json};

/// How long a preview stays good. Files change, so a plan is not kept long.
const PLAN_LIFETIME: Duration = Duration::from_secs(600);

const LARGEST_SHOWN: usize = 5;
const FOLDERS_SHOWN: usize = 50;
const ACTIVE_SHOWN: usize = 20;
const FILES_SHOWN: usize = 50;
const FAILURES_SHOWN: usize = 20;
const RUN_ITEMS_SHOWN: usize = 200;
/// How long a clean preview waits for what clean leaves once its plan is
/// ready, as `dkit clean --dry-run` does.
const NOTES_WAIT: Duration = Duration::from_secs(2);

pub fn system_env() -> Result<Env> {
    env_for(Env::from_system()?)
}

/// `env` with the person's keep list loaded.
pub fn env_for(env: Env) -> Result<Env> {
    let keep = KeepList::load(&env)?;
    Ok(env.with_keep(keep.paths))
}

/// Plans that previews have shown and that may still be carried out.
pub struct Plans {
    stored: HashMap<String, Stored>,
    pub(super) lifetime: Duration,
    issued: u64,
}

struct Stored {
    tool: &'static str,
    targets: Vec<Target>,
    made: Instant,
}

impl Default for Plans {
    fn default() -> Self {
        Self {
            stored: HashMap::new(),
            lifetime: PLAN_LIFETIME,
            issued: 0,
        }
    }
}

impl Plans {
    /// Keeps `targets` for `tool` and returns the token that redeems them.
    fn issue(&mut self, tool: &'static str, targets: Vec<Target>) -> String {
        let lifetime = self.lifetime;
        self.stored.retain(|_, plan| plan.made.elapsed() < lifetime);
        self.issued += 1;
        // Not a secret, only a handle that cannot be guessed ahead of a
        // preview: the standard library's randomly keyed hasher is enough.
        let word = |salt: u64| {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u64(self.issued ^ salt);
            hasher.finish()
        };
        let token = format!("{:016x}{:016x}", word(1), word(2));
        self.stored.insert(
            token.clone(),
            Stored {
                tool,
                targets,
                made: Instant::now(),
            },
        );
        token
    }

    /// Hands over the plan behind `token`, once.
    fn redeem(&mut self, token: &str, tool: &str) -> Result<Vec<Target>> {
        let Some(plan) = self.stored.remove(token) else {
            bail!(
                "that plan_token is not known. It may have been used already, or the server was \
                 restarted. Call {tool}_preview again and show the person the new preview."
            );
        };
        if plan.tool != tool {
            // Put it back: the mistake was the tool, not the plan.
            let made_for = plan.tool;
            self.stored.insert(token.to_string(), plan);
            bail!(
                "that plan_token came from {made_for}_preview, so it only works with {made_for}."
            );
        }
        if plan.made.elapsed() >= self.lifetime {
            bail!(
                "that preview has expired, because files change. Call {tool}_preview again and \
                 show the person the new preview."
            );
        }
        Ok(plan.targets)
    }
}

struct Tool {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    /// JSON Schema properties, as JSON text.
    properties: &'static str,
    required: &'static [&'static str],
    changes_files: bool,
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "status",
        title: "System status",
        description: "CPU load with the load average, how processor time divides between \
                      programs and the system, and the load on each kind of core; memory, GPUs, \
                      disks and how busy they are, network speed, battery, temperatures, fans \
                      and the busiest processes right now. Read-only. `battery`, `disk_io`, \
                      `cpu.load_average` and `cpu.time` are null, and `temperatures`, `gpus`, \
                      `fans` and `cpu.kinds` are empty, when the system does not report them: \
                      say the reading is not available, never that it is zero. On macOS \
                      `cpu.time` is always null here: measuring it takes a second, which this \
                      single reading does not wait for (`dkit status` in a terminal shows it). \
                      They are readings, not a verdict on the machine's health.",
        properties: r#"{"top":{"type":"integer","minimum":0,"maximum":50,
            "description":"How many processes to list. Default 5."}}"#,
        required: &[],
        changes_files: false,
    },
    Tool {
        name: "doctor",
        title: "Things worth knowing about this machine",
        description: "A few checks: whether the disk is nearly full and, on macOS, startup \
                      items whose program is gone, settings files that cannot be read, Time \
                      Machine snapshots, log size and disk health. Read-only: it reports and \
                      fixes nothing. Each check has a state: ok, note (worth telling the \
                      person, with advice they can follow themselves) or unknown (could not be \
                      checked, which says nothing either way).",
        properties: "{}",
        required: &[],
        changes_files: false,
    },
    Tool {
        name: "analyze",
        title: "Disk usage of a folder",
        description: "What is using space directly inside one folder, largest first, and the \
                      largest files anywhere under it. Read-only. Call it again on a large \
                      entry to look deeper. Sizes nest, so do not add entries from different \
                      calls together. An entry with `covered_by` is one a cleanup rule \
                      (command clean) or a purge kind (command purge) covers. That is not a \
                      promise it would be removed: follow it with clean_preview (naming the \
                      rule in `include` when on_by_default is false) or purge_preview on the \
                      folder that holds the project, and go by what the preview lists. A \
                      result may be a saved one up to 10 minutes old: `from_saved` says so and \
                      `scanned_unix` says when it was made. Within 24 hours of the folder's \
                      last full count, a repeat may be a quick rescan: only the folders that \
                      changed since are read again and the rest is taken from that count. \
                      `rescan` is then present (`folders_read`, `folders_reused`, \
                      `full_scan_unix`), and a file that only grew or shrank in place may be \
                      missed; say so when exact sizes matter. Saved results are dropped \
                      whenever files are cleaned, purged, uninstalled, undone or released. Pass \
                      fresh: true to count everything again.",
        properties: r#"{"path":{"type":"string",
            "description":"Folder to measure: a full path, or one starting with ~/."},
            "limit":{"type":"integer","minimum":1,"maximum":200,
            "description":"How many entries to return. Default 20."},
            "top_files":{"type":"integer","minimum":0,"maximum":100,
            "description":"How many of the largest files to return. Default 10."},
            "fresh":{"type":"boolean",
            "description":"Count everything again: no saved result and no quick rescan. Default false."}}"#,
        required: &["path"],
        changes_files: false,
    },
    Tool {
        name: "clean_preview",
        title: "Preview a clean",
        description: "What a clean would remove: app caches, logs and similar files that are \
                      safe to lose. Changes nothing. Returns a plan_token for `clean`. Show the \
                      person the total and the groups before going further. Rules listed under \
                      not_included cost something to get back and are only added when named in \
                      `include`; they are not measured, and `found` says whether their folders \
                      hold anything. Entries in also_on_this_disk are space clean leaves, \
                      which no tool here removes: say what handles each and let the person \
                      do it.",
        properties: r#"{"include":{"type":"array","items":{"type":"string"},
            "description":"Ids of rules to add that are off by default."},
            "skip":{"type":"array","items":{"type":"string"},
            "description":"Ids of rules to leave out."}}"#,
        required: &[],
        changes_files: false,
    },
    Tool {
        name: "clean",
        title: "Clean what was previewed",
        description: "Removes exactly what a clean_preview listed. Call it only after the \
                      person has seen that preview and agreed. Items that rebuild themselves \
                      are deleted; everything else is held for 7 days and `undo` puts it back.",
        properties: r#"{"plan_token":{"type":"string",
            "description":"The plan_token from the clean_preview the person agreed to."}}"#,
        required: &["plan_token"],
        changes_files: true,
    },
    Tool {
        name: "purge_preview",
        title: "Preview a purge of old projects",
        description: "Finds build and dependency folders (node_modules, target, .venv and \
                      others) in projects under the given folders. Changes nothing. Only \
                      projects with no activity for min_age_days are selected; the rest are \
                      listed as active. Returns a plan_token for `purge`. Show the person which \
                      projects are affected: they will have to install or build again. Without \
                      `paths` it looks in the folders the person saved with \
                      `dkit purge folders`; that list is theirs and cannot be changed from here. \
                      A folder a cloud service keeps in sync (iCloud Drive, Dropbox, OneDrive \
                      and the like) is never looked in: it is listed under left_alone with \
                      synced_by, and naming one in `paths` is refused. There is no way round \
                      that; tell the person why instead.",
        properties: r#"{"paths":{"type":"array","items":{"type":"string"},"minItems":1,
            "description":"Folders to look in, inside the home folder: full paths, or starting with ~/. Leave out to use the folders the person has saved."},
            "min_age_days":{"type":"integer","minimum":0,
            "description":"Only select projects idle at least this long. Default 30. 0 selects everything found."},
            "exclude":{"type":"array","items":{"type":"string"},
            "description":"Projects or folders to leave out of the plan: full paths, or starting with ~/."}}"#,
        required: &[],
        changes_files: false,
    },
    Tool {
        name: "purge",
        title: "Purge what was previewed",
        description: "Moves aside exactly the folders a purge_preview selected. Call it only \
                      after the person has seen that preview and agreed. The folders are held \
                      for 7 days and `undo` puts them back; their space is free after that.",
        properties: r#"{"plan_token":{"type":"string",
            "description":"The plan_token from the purge_preview the person agreed to."}}"#,
        required: &["plan_token"],
        changes_files: true,
    },
    Tool {
        name: "installers_preview",
        title: "Preview removing finished installers",
        description: "Finds installer files (.dmg, .pkg, .deb, .rpm, .msi) at the top of the \
                      person's Downloads and Desktop folders, checking each file's content as \
                      well as its name. Changes nothing. Only files that arrived at least \
                      min_age_days ago are selected; the rest are listed as recent. Returns a \
                      plan_token for `installers`. Show the person the files: each would have \
                      to be downloaded again. A Desktop or Downloads folder that a cloud \
                      service keeps in sync is not looked in; it is listed under left_alone \
                      with synced_by.",
        properties: r#"{"min_age_days":{"type":"integer","minimum":0,
            "description":"Only select installers that arrived at least this long ago. Default 7. 0 selects everything found."},
            "exclude":{"type":"array","items":{"type":"string"},
            "description":"Files to leave out of the plan: full paths, or starting with ~/."}}"#,
        required: &[],
        changes_files: false,
    },
    Tool {
        name: "installers",
        title: "Remove the installers that were previewed",
        description: "Moves aside exactly the installer files an installers_preview selected. \
                      Call it only after the person has seen that preview and agreed. The \
                      files are held for 7 days and `undo` puts them back; their space is free \
                      after that.",
        properties: r#"{"plan_token":{"type":"string",
            "description":"The plan_token from the installers_preview the person agreed to."}}"#,
        required: &["plan_token"],
        changes_files: true,
    },
    Tool {
        name: "apps",
        title: "Installed apps",
        description: "The apps installed on this Mac, and for each whether Deskit can remove \
                      it and why not if it cannot. Read-only. macOS only.",
        properties: "{}",
        required: &[],
        changes_files: false,
    },
    Tool {
        name: "uninstall_preview",
        title: "Preview uninstalling an app",
        description: "What removing one app would take: the app itself and the settings, \
                      data and caches filed under its identifier. Changes nothing. One app per \
                      preview: for several, preview and uninstall each in turn. Returns a \
                      plan_token for `uninstall`. Tell the person that their settings and data \
                      in that app go too. Items found only by the app's name are listed but \
                      never removed. macOS only.",
        properties: r#"{"app":{"type":"string",
            "description":"The app: its name, its bundle identifier, or its path, as listed by `apps`."}}"#,
        required: &["app"],
        changes_files: false,
    },
    Tool {
        name: "uninstall",
        title: "Uninstall what was previewed",
        description: "Removes exactly the app and items an uninstall_preview listed. Call it \
                      only after the person has seen that preview and agreed. The app, its \
                      settings and its data are held for 7 days and `undo` puts them back; \
                      caches and logs are deleted.",
        properties: r#"{"plan_token":{"type":"string",
            "description":"The plan_token from the uninstall_preview the person agreed to."}}"#,
        required: &["plan_token"],
        changes_files: true,
    },
    Tool {
        name: "undo",
        title: "Put held items back",
        description: "Puts back what an earlier run is holding, where it was. Without \
                      arguments: everything from the latest run. With paths: only those items, \
                      or the items inside those folders. Items that were deleted cannot come \
                      back.",
        properties: r#"{"run_id":{"type":"string",
            "description":"The run to undo, from `history`. Default: the latest run still holding something."},
            "paths":{"type":"array","items":{"type":"string"},
            "description":"Only put back these items or folders: full paths, or starting with ~/."}}"#,
        required: &[],
        changes_files: true,
    },
    Tool {
        name: "history",
        title: "Past runs",
        description: "Past runs, newest first, with how much each still holds and what a \
                      release could not delete. With run_id: every item of that run and what \
                      became of it. Read-only. Use it to answer whether Deskit removed a file.",
        properties: r#"{"run_id":{"type":"string",
            "description":"Show this run item by item."}}"#,
        required: &[],
        changes_files: false,
    },
    Tool {
        name: "keep_list",
        title: "Show the keep list",
        description: "The folders and files the person has said must never be removed. \
                      Read-only.",
        properties: "{}",
        required: &[],
        changes_files: false,
    },
    Tool {
        name: "keep_add",
        title: "Protect a folder or file",
        description: "Adds to the keep list, so clean and purge never remove these or anything \
                      inside them. Use it when the person wants something left alone, then \
                      preview again. Entries can only be removed by the person, with \
                      `dkit keep remove`.",
        properties: r#"{"paths":{"type":"array","items":{"type":"string"},"minItems":1,
            "description":"Folders or files to protect: full paths, or starting with ~/."}}"#,
        required: &["paths"],
        changes_files: true,
    },
    Tool {
        name: "rules",
        title: "What Deskit can remove",
        description: "Every cleanup rule, purge kind and installer kind: what it covers, what \
                      removing it costs, and whether it is on by default. Read-only. Use it to \
                      explain a preview or to choose rules for `include` and `skip`.",
        properties: "{}",
        required: &[],
        changes_files: false,
    },
];

pub fn exists(name: &str) -> bool {
    TOOLS.iter().any(|tool| tool.name == name)
}

/// The tool list as the protocol wants it.
pub fn definitions() -> Vec<Value> {
    TOOLS
        .iter()
        .map(|tool| {
            let properties: Value =
                serde_json::from_str(tool.properties).expect("tool schemas are checked by tests");
            json!({
                "name": tool.name,
                "title": tool.title,
                "description": tool.description,
                "inputSchema": {
                    "type": "object",
                    "properties": properties,
                    "required": tool.required,
                    "additionalProperties": false,
                },
                "annotations": {
                    "readOnlyHint": !tool.changes_files,
                    // Removing is the only thing here that loses anything.
                    "destructiveHint": matches!(tool.name, "clean" | "purge" | "uninstall" | "installers"),
                    "openWorldHint": false,
                },
            })
        })
        .collect()
}

pub fn call(
    name: &str,
    arguments: &Value,
    env: &dyn Fn() -> Result<Env>,
    plans: &mut Plans,
    progress: &mut dyn FnMut(&str),
) -> Result<Value> {
    let tool = TOOLS
        .iter()
        .find(|tool| tool.name == name)
        .ok_or_else(|| anyhow!("unknown tool `{name}`"))?;
    let args = Args::new(tool, arguments)?;
    match name {
        "status" => Ok(serde_json::to_value(status::snapshot(
            args.number("top")?.unwrap_or(5) as usize,
        )?)?),
        "doctor" => Ok(serde_json::to_value(doctor::run(
            &env()?,
            SystemTime::now(),
        ))?),
        "analyze" => analyze_folder(&args, &env()?),
        "clean_preview" => clean_preview(&args, &env()?, plans, progress),
        "clean" => {
            let targets = plans.redeem(args.text("plan_token")?, "clean")?;
            removed(&targets, &env()?, clean::execute)
        }
        "purge_preview" => purge_preview(&args, &env()?, plans, progress),
        "purge" => {
            let targets = plans.redeem(args.text("plan_token")?, "purge")?;
            removed(&targets, &env()?, purge::execute)
        }
        "installers_preview" => installers_preview(&args, &env()?, plans),
        "installers" => {
            let targets = plans.redeem(args.text("plan_token")?, "installers")?;
            // Installers are always held; the policy `removed` passes is not
            // theirs to follow.
            removed(&targets, &env()?, |targets, env, store, _, now| {
                installers::execute(targets, env, store, now)
            })
        }
        "apps" => apps(&env()?),
        "uninstall_preview" => uninstall_preview(&args, &env()?, plans),
        "uninstall" => {
            let targets = plans.redeem(args.text("plan_token")?, "uninstall")?;
            removed(&targets, &env()?, uninstall::execute)
        }
        "undo" => undo(&args, &env()?),
        "history" => history(&args, &env()?),
        "keep_list" => keep_list(&env()?, &[], &[]),
        "keep_add" => keep_add(&args, &env()?),
        "rules" => Ok(rules()),
        _ => unreachable!("every tool in TOOLS is handled"),
    }
}

/// The arguments of one call, checked against the tool's own list.
struct Args<'a> {
    values: &'a Value,
}

impl<'a> Args<'a> {
    fn new(tool: &Tool, values: &'a Value) -> Result<Self> {
        let Some(given) = values.as_object() else {
            bail!("arguments must be an object");
        };
        let known: Value = serde_json::from_str(tool.properties)?;
        for key in given.keys() {
            // An argument we do not have is refused, not ignored: it may be
            // an attempt to ask for something this server does not offer.
            if known.get(key).is_none() {
                bail!("`{}` has no argument `{key}`", tool.name);
            }
        }
        for key in tool.required {
            if given.get(*key).is_none_or(Value::is_null) {
                bail!("`{}` needs `{key}`", tool.name);
            }
        }
        Ok(Self { values })
    }

    fn get(&self, key: &str) -> Option<&'a Value> {
        self.values.get(key).filter(|value| !value.is_null())
    }

    fn text(&self, key: &str) -> Result<&'a str> {
        self.optional_text(key)?
            .ok_or_else(|| anyhow!("`{key}` is needed"))
    }

    fn optional_text(&self, key: &str) -> Result<Option<&'a str>> {
        match self.get(key) {
            None => Ok(None),
            Some(value) => value
                .as_str()
                .map(Some)
                .ok_or_else(|| anyhow!("`{key}` must be text")),
        }
    }

    fn number(&self, key: &str) -> Result<Option<u64>> {
        match self.get(key) {
            None => Ok(None),
            Some(value) => value
                .as_u64()
                .map(Some)
                .ok_or_else(|| anyhow!("`{key}` must be a whole number, 0 or more")),
        }
    }

    fn flag(&self, key: &str) -> Result<bool> {
        match self.get(key) {
            None => Ok(false),
            Some(value) => value
                .as_bool()
                .ok_or_else(|| anyhow!("`{key}` must be true or false")),
        }
    }

    fn texts(&self, key: &str) -> Result<Vec<String>> {
        let Some(value) = self.get(key) else {
            return Ok(Vec::new());
        };
        let wrong = || anyhow!("`{key}` must be a list of text values");
        value
            .as_array()
            .ok_or_else(wrong)?
            .iter()
            .map(|item| item.as_str().map(str::to_string).ok_or_else(wrong))
            .collect()
    }

    fn paths(&self, key: &str, env: &Env) -> Result<Vec<PathBuf>> {
        self.texts(key)?
            .iter()
            .map(|text| full_path(text, env))
            .collect()
    }
}

/// A path as an assistant gives it. The server's own working folder means
/// nothing to the person, so a relative path is refused rather than guessed.
fn full_path(text: &str, env: &Env) -> Result<PathBuf> {
    let path = if text == "~" {
        env.home().to_path_buf()
    } else if let Some(rest) = text.strip_prefix("~/") {
        env.home().join(rest)
    } else {
        PathBuf::from(text)
    };
    if !path.is_absolute() {
        bail!("`{text}` is not a full path. Give a full path, or one starting with ~/.");
    }
    Ok(held::full_path(&path, env.home())?)
}

fn cost(recovery: Recovery) -> &'static str {
    match recovery {
        Recovery::Automatic => "rebuilds itself",
        Recovery::Download => "re-downloads when needed",
        Recovery::Slow => "slow to rebuild",
        Recovery::Never => "cannot be rebuilt",
    }
}

fn hold_days() -> u64 {
    HOLD_PERIOD.as_secs() / 86_400
}

fn analyze_folder(args: &Args, env: &Env) -> Result<Value> {
    let path = full_path(args.text("path")?, env)?;
    let limit = args.number("limit")?.unwrap_or(20) as usize;
    let top_files = args.number("top_files")?.unwrap_or(10) as usize;
    let fresh = args.flag("fresh")?;
    let options = analyze::Options { top_files };
    let now = SystemTime::now();
    let mut scanned = analyze::scan_or_saved(env, &path, &options, fresh, now)?;
    // Marked every time, a saved report too: the rules may have changed.
    analyze::Marker::new(env).mark(&mut scanned.report);
    let omitted = scanned.report.entries.len().saturating_sub(limit);
    let mut value = serde_json::to_value(&scanned)?;
    value["total"] = json!(format::bytes(scanned.report.total_bytes));
    if let Some(entries) = value["entries"].as_array_mut() {
        entries.truncate(limit);
    }
    value["entries_omitted"] = json!(omitted);
    if let Some(rescan) = &scanned.rescan {
        value["rescan_note"] = json!(rescan_note(rescan, now));
    }
    Ok(value)
}

/// What a quick rescan read and what it may miss, for the assistant to pass
/// on. The scanned folder is always read; like `dir_count`, the counts here
/// are of the folders inside it.
fn rescan_note(rescan: &analyze::Rescan, now: SystemTime) -> String {
    let full = UNIX_EPOCH + Duration::from_secs(rescan.full_scan_unix);
    let age = now.duration_since(full).unwrap_or_default();
    let read = rescan.folders_read.saturating_sub(1);
    let of = (rescan.folders_reused + rescan.folders_read).saturating_sub(1);
    format!(
        "A quick rescan: {} of {} were read again, and the rest taken from the full count \
         {} ago. A file that only grew or shrank in place may be missed. Call again with \
         fresh: true to count everything.",
        crate::plain::count(read),
        crate::plain::plural(of, "folder", "folders"),
        crate::plain::span(age)
    )
}

fn clean_preview(
    args: &Args,
    env: &Env,
    plans: &mut Plans,
    progress: &mut dyn FnMut(&str),
) -> Result<Value> {
    let rules = clean::rules::builtin();
    let options = clean::Options {
        include: args.texts("include")?,
        skip: args.texts("skip")?,
        // Rules that are not part of the plan are found, not measured, so
        // the preview comes back in seconds rather than minutes.
        unselected: clean::Unselected::Find,
    };
    let notes = clean::notes::start(env);
    let plan = clean::plan_with_steps(&rules, env, &options, SystemTime::now(), &mut |step| {
        progress(&match step {
            clean::Step::Rule(rule) => format!("Scanning {}", rule.name),
            clean::Step::Measuring { items } => format!(
                "Measuring {}",
                crate::plain::plural(items as u64, "item", "items")
            ),
        });
    })?;
    let notes = notes.wait(NOTES_WAIT);
    let also: Vec<Value> = notes
        .notes
        .iter()
        .map(|note| {
            json!({
                "id": note.id,
                "title": note.title,
                "count": note.count,
                "size": note.bytes.map(format::bytes),
                "handled_by": note.handled_by,
                "command": note.command,
                "place": note.place,
                "cost": note.cost,
            })
        })
        .collect();
    let (freed, held) = plan.split(Hold::Costly);

    let mut groups: Vec<&clean::Group> = plan
        .groups
        .iter()
        .filter(|group| group.selected && !group.items.is_empty())
        .collect();
    groups.sort_by_key(|group| std::cmp::Reverse(group.bytes));
    let groups: Vec<Value> = groups
        .iter()
        .map(|group| {
            json!({
                "rule_id": group.rule_id,
                "name": group.name,
                "description": group.description,
                "cost": cost(group.recovery),
                "can_be_undone": Hold::Costly.holds(group.recovery),
                "bytes": group.bytes,
                "size": format::bytes(group.bytes),
                "item_count": group.items.len(),
                "largest": group.items.iter().take(LARGEST_SHOWN).map(|item| json!({
                    "path": item.path, "size": format::bytes(item.bytes),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let not_included: Vec<Value> = plan
        .groups
        .iter()
        .filter(|group| !group.selected)
        .map(|group| {
            json!({
                "rule_id": group.rule_id,
                "name": group.name,
                "description": group.description,
                "cost": cost(group.recovery),
                "found": !group.items.is_empty(),
                "own_cleanup": group.own_cleanup,
            })
        })
        .collect();
    let unreadable: Vec<&PathBuf> = plan.groups.iter().flat_map(|g| &g.unreadable).collect();

    let targets = plan.selected_targets();
    let token = (!targets.is_empty()).then(|| plans.issue("clean", targets));
    Ok(json!({
        "plan_token": token,
        "plan_expires_in_seconds": plans.lifetime.as_secs(),
        "total_bytes": plan.total_bytes,
        "total": format::bytes(plan.total_bytes),
        "item_count": plan.item_count,
        "freed_at_once": format::bytes(freed),
        "held_for_undo": format::bytes(held),
        "hold_days": hold_days(),
        "groups": groups,
        "not_included": not_included,
        "also_on_this_disk": also,
        "left_alone_count": plan.skipped.len(),
        "unreadable": unreadable,
        "next": if token.is_some() {
            "Show the person this preview. If they agree, call `clean` with plan_token."
        } else {
            "There is nothing to clean with these rules."
        },
    }))
}

fn purge_preview(
    args: &Args,
    env: &Env,
    plans: &mut Plans,
    progress: &mut dyn FnMut(&str),
) -> Result<Value> {
    let named = args.paths("paths", env)?;
    // With no folder named, the ones the person saved are used. This only
    // reads their list; nothing in this server can add to it or cut it.
    let from_saved = args.get("paths").is_none();
    if !from_saved && named.is_empty() {
        bail!(
            "`paths` needs at least one folder to look in. Leave it out to use the folders \
             the person has saved."
        );
    }
    let (roots, not_searched) = if from_saved {
        let (usable, unusable) = purge::SavedFolders::load(env)?.usable(env);
        if usable.is_empty() {
            bail!(
                "`paths` was not given and the person has no saved folders that can be \
                 searched. Ask which folder holds their projects and pass it as `paths`."
            );
        }
        (usable, unusable)
    } else {
        (named, Vec::new())
    };
    let exclude = args.paths("exclude", env)?;
    let options = purge::Options {
        min_idle_days: match args.number("min_age_days")? {
            Some(days) => u32::try_from(days).unwrap_or(u32::MAX),
            None => purge::Options::default().min_idle_days,
        },
        ..purge::Options::default()
    };
    let mut last = Instant::now();
    let mut first = true;
    let plan = purge::plan_with_steps(&roots, env, &options, SystemTime::now(), &mut |step| {
        // Thousands of folders go by; one note a second says enough.
        if first || last.elapsed() >= Duration::from_secs(1) {
            (first, last) = (false, Instant::now());
            progress(&match step {
                purge::Step::Searching(dir) => format!("Looking in {}", dir.display()),
                purge::Step::Measuring { folders, files } => format!(
                    "Measuring {}: {} read",
                    crate::plain::plural(folders as u64, "build folder", "build folders"),
                    crate::plain::plural(files, "file", "files")
                ),
            });
        }
    })?;

    let describe = |found: &purge::Found| {
        json!({
            "path": found.path,
            "project": found.project,
            "kind": found.kind,
            "name": found.name,
            "cost": cost(found.recovery),
            "bytes": found.bytes,
            "size": format::bytes(found.bytes),
            "idle_days": found.idle_days,
        })
    };
    let left_out = |found: &purge::Found| exclude.iter().any(|path| found.path.starts_with(path));
    let selected: Vec<&purge::Found> = plan
        .found
        .iter()
        .filter(|found| found.selected && !left_out(found))
        .collect();
    let excluded: Vec<&purge::Found> = plan
        .found
        .iter()
        .filter(|found| found.selected && left_out(found))
        .collect();
    let active: Vec<&purge::Found> = plan.found.iter().filter(|found| !found.selected).collect();
    let bytes = |list: &[&purge::Found]| list.iter().map(|found| found.bytes).sum::<u64>();
    let total = bytes(&selected);
    let held: u64 = selected
        .iter()
        .filter(|found| Hold::Costly.holds(found.recovery))
        .map(|found| found.bytes)
        .sum();
    let listed = |list: &[&purge::Found], shown: usize| {
        let rest = &list[list.len().min(shown)..];
        json!({
            "count": list.len(),
            "size": format::bytes(bytes(list)),
            "folders": list.iter().take(shown).map(|found| describe(found)).collect::<Vec<_>>(),
            "not_listed": { "count": rest.len(), "size": format::bytes(bytes(rest)) },
        })
    };

    let targets: Vec<Target> = selected.iter().map(|found| found.target()).collect();
    let token = (!targets.is_empty()).then(|| plans.issue("purge", targets));
    Ok(json!({
        "plan_token": token,
        "plan_expires_in_seconds": plans.lifetime.as_secs(),
        "roots": plan.roots,
        "roots_from": if from_saved { "saved_folders" } else { "paths" },
        "saved_folders_not_searched": not_searched,
        "min_age_days": plan.min_idle_days,
        "total_bytes": total,
        "total": format::bytes(total),
        "freed_at_once": format::bytes(total - held),
        "held_for_undo": format::bytes(held),
        "hold_days": hold_days(),
        "selected": listed(&selected, FOLDERS_SHOWN),
        "excluded": listed(&excluded, FOLDERS_SHOWN),
        "active_not_selected": listed(&active, ACTIVE_SHOWN),
        "left_alone": plan.skipped,
        "unreadable": plan.unreadable,
        "next": if token.is_some() {
            "Show the person which projects are affected. If they agree, call `purge` with \
             plan_token. Held folders keep using disk space until the hold ends or the person \
             runs `dkit release`."
        } else {
            "Nothing is selected. Projects active recently are under active_not_selected; a \
             lower min_age_days would select them."
        },
    }))
}

fn installers_preview(args: &Args, env: &Env, plans: &mut Plans) -> Result<Value> {
    let exclude = args.paths("exclude", env)?;
    let options = installers::Options {
        min_age_days: match args.number("min_age_days")? {
            Some(days) => u32::try_from(days).unwrap_or(u32::MAX),
            None => installers::Options::default().min_age_days,
        },
    };
    let plan = installers::plan(env, &options, SystemTime::now());

    let describe = |found: &installers::Found| {
        json!({
            "path": found.path,
            "kind": found.kind,
            "name": found.name,
            "cost": cost(found.recovery),
            "bytes": found.bytes,
            "size": format::bytes(found.bytes),
            "age_days": found.age_days,
        })
    };
    let left_out =
        |found: &installers::Found| exclude.iter().any(|path| found.path.starts_with(path));
    let selected: Vec<&installers::Found> = plan
        .found
        .iter()
        .filter(|found| found.selected && !left_out(found))
        .collect();
    let excluded: Vec<&installers::Found> = plan
        .found
        .iter()
        .filter(|found| found.selected && left_out(found))
        .collect();
    let recent: Vec<&installers::Found> =
        plan.found.iter().filter(|found| !found.selected).collect();
    let bytes = |list: &[&installers::Found]| list.iter().map(|found| found.bytes).sum::<u64>();
    let total = bytes(&selected);
    let listed = |list: &[&installers::Found], shown: usize| {
        let rest = &list[list.len().min(shown)..];
        json!({
            "count": list.len(),
            "size": format::bytes(bytes(list)),
            "files": list.iter().take(shown).map(|found| describe(found)).collect::<Vec<_>>(),
            "not_listed": { "count": rest.len(), "size": format::bytes(bytes(rest)) },
        })
    };

    let targets: Vec<Target> = selected.iter().map(|found| found.target()).collect();
    let token = (!targets.is_empty()).then(|| plans.issue("installers", targets));
    Ok(json!({
        "plan_token": token,
        "plan_expires_in_seconds": plans.lifetime.as_secs(),
        "folders": plan.folders,
        "min_age_days": plan.min_age_days,
        "total_bytes": total,
        "total": format::bytes(total),
        // An installer has to be downloaded again, so none is freed at once.
        "freed_at_once": format::bytes(0),
        "held_for_undo": format::bytes(total),
        "hold_days": hold_days(),
        "selected": listed(&selected, FILES_SHOWN),
        "excluded": listed(&excluded, FILES_SHOWN),
        "recent_not_selected": listed(&recent, ACTIVE_SHOWN),
        "left_alone": plan.skipped,
        "unreadable": plan.unreadable,
        "next": if token.is_some() {
            "Show the person the files. If they agree, call `installers` with plan_token. Held \
             files keep using disk space until the hold ends or the person runs `dkit release`."
        } else {
            "Nothing is selected. Installers that arrived recently are under \
             recent_not_selected; a lower min_age_days would select them."
        },
    }))
}

type Execute = fn(&[Target], &Env, &Store, Hold, SystemTime) -> deskit_core::Result<Outcome>;

/// Carries out a redeemed plan. The hold policy is not the assistant's to
/// choose, and runs whose undo period has ended are left for the person's
/// own next clean to release: this server never deletes a held item.
fn removed(targets: &[Target], env: &Env, execute: Execute) -> Result<Value> {
    let store = Store::for_env(env);
    let outcome = execute(targets, env, &store, Hold::Costly, SystemTime::now())?;
    let failed: Vec<Value> = outcome
        .failed
        .iter()
        .take(FAILURES_SHOWN)
        .map(|failure| json!({ "path": failure.path, "reason": failure.reason }))
        .collect();
    let next = match (outcome.moved_count, outcome.held_count) {
        (0, _) => "Nothing was removed. `left_where_it_was` says why.".to_string(),
        (_, 0) => {
            "Done. Everything removed rebuilds itself, so there is nothing to undo.".to_string()
        }
        _ => format!(
            "Done. `undo` puts the held items back for {} days. Their space is free after \
             that, or sooner if the person runs `dkit release` in a terminal.",
            hold_days()
        ),
    };
    Ok(json!({
        "run_id": outcome.run_id,
        "removed": format::bytes(outcome.moved_bytes),
        "removed_count": outcome.moved_count,
        "freed_now": format::bytes(outcome.freed_bytes),
        "freed_now_bytes": outcome.freed_bytes,
        "held_for_undo": format::bytes(outcome.held_bytes),
        "held_for_undo_bytes": outcome.held_bytes,
        "held_count": outcome.held_count,
        "left_where_it_was": failed,
        "left_where_it_was_count": outcome.failed.len(),
        "next": next,
    }))
}

fn installed(env: &Env) -> Result<Vec<uninstall::App>> {
    // Without the process list an app in use cannot be told apart.
    let running = status::running_programs()?;
    Ok(uninstall::list(env, &running)?)
}

fn apps(env: &Env) -> Result<Value> {
    let apps: Vec<Value> = installed(env)?
        .iter()
        .map(|app| {
            json!({
                "name": app.name,
                "bundle_id": app.bundle_id,
                "version": app.version,
                "path": app.path,
                "can_be_removed": app.blocked.is_none(),
                "why_not": crate::plain::uninstall::why_not(app),
            })
        })
        .collect();
    Ok(json!({ "apps": apps }))
}

fn uninstall_preview(args: &Args, env: &Env, plans: &mut Plans) -> Result<Value> {
    let apps = installed(env)?;
    let app = uninstall::find(args.text("app")?, &apps)?;
    let plan = uninstall::plan(&app, &apps, env);
    let (freed, held) = plan.split(Hold::Costly);
    let describe = |item: &uninstall::Item| {
        json!({
            "path": item.path,
            "what": item.what,
            "cost": cost(item.recovery),
            "can_be_undone": Hold::Costly.holds(item.recovery),
            "size": format::bytes(item.bytes),
        })
    };
    let by_name = |item: &&uninstall::Item| item.matched == uninstall::Match::Name;
    let items: Vec<Value> = plan
        .items
        .iter()
        .filter(|i| !by_name(i))
        .map(describe)
        .collect();
    let name_only: Vec<Value> = plan.items.iter().filter(by_name).map(describe).collect();

    let targets = plan.selected_targets();
    let token = (!targets.is_empty()).then(|| plans.issue("uninstall", targets));
    Ok(json!({
        "plan_token": token,
        "plan_expires_in_seconds": plans.lifetime.as_secs(),
        "app": { "name": app.name, "bundle_id": app.bundle_id, "version": app.version },
        "cannot_be_removed_because": crate::plain::uninstall::why_not(&app),
        "total_bytes": plan.total_bytes,
        "total": format::bytes(plan.total_bytes),
        "item_count": plan.item_count,
        "freed_at_once": format::bytes(freed),
        "held_for_undo": format::bytes(held),
        "hold_days": hold_days(),
        "items": items,
        "found_by_name_only_not_removed": name_only,
        "unreadable": plan.unreadable,
        "next": if token.is_some() {
            "Show the person this preview and say that the app's settings and data go with \
             it. If they agree, call `uninstall` with plan_token."
        } else {
            "This app cannot be removed by Deskit; cannot_be_removed_because says why."
        },
    }))
}

fn undo(args: &Args, env: &Env) -> Result<Value> {
    let only = args.paths("paths", env)?;
    let store = Store::for_env(env);
    let restored = held::restore_only(args.optional_text("run_id")?, &only, env, &store)?;
    Ok(json!({
        "run_id": restored.run_id,
        "put_back": format::bytes(restored.restored_bytes),
        "put_back_count": restored.restored_count,
        "could_not_put_back": restored.kept,
        "still_held": format::bytes(restored.held_bytes),
        "still_held_count": restored.held_count,
    }))
}

fn history(args: &Args, env: &Env) -> Result<Value> {
    let store = Store::for_env(env);
    let now = SystemTime::now();
    let summary = |run: &held::Manifest| {
        let age = now.duration_since(run.created()).unwrap_or_default();
        json!({
            "run_id": run.id,
            "days_ago": age.as_secs() / 86_400,
            "state": run.state,
            "removed": format::bytes(run.moved_bytes()),
            "removed_count": run.moved_count(),
            "still_held": format::bytes(run.held_bytes()),
            "still_held_count": run.held_count(),
            "undo_days_left": (run.held_count() > 0)
                .then(|| HOLD_PERIOD.saturating_sub(age).as_secs().div_ceil(86_400)),
            // Items that a release could not delete in full. Only the person
            // can try again, with `dkit release` in their own terminal.
            "could_not_delete": (run.left_count() > 0).then(|| format::bytes(run.left_bytes())),
            "could_not_delete_count": run.left_count(),
        })
    };
    let Some(id) = args.optional_text("run_id")? else {
        let runs: Vec<Value> = store.history()?.iter().map(summary).collect();
        return Ok(json!({ "runs": runs }));
    };
    let run = store.load(id)?;
    let items: Vec<Value> = run
        .items
        .iter()
        .take(RUN_ITEMS_SHOWN)
        .map(|item| {
            let (status, reason) = match &item.status {
                ItemStatus::Held | ItemStatus::Pending => ("held", None),
                ItemStatus::Restored => ("put back", None),
                ItemStatus::Released => ("deleted", None),
                ItemStatus::Failed(reason) => ("not moved", Some(reason)),
                ItemStatus::Leftover => ("could not be deleted", None),
            };
            json!({
                "path": item.original,
                "size": format::bytes(item.bytes),
                "status": status,
                "reason": reason,
            })
        })
        .collect();
    let mut value = summary(&run);
    value["items_not_listed"] = json!(run.items.len().saturating_sub(RUN_ITEMS_SHOWN));
    value["items"] = json!(items);
    Ok(value)
}

fn keep_list(env: &Env, added: &[PathBuf], unchanged: &[PathBuf]) -> Result<Value> {
    let list = KeepList::load(env)?;
    Ok(json!({
        "paths": list.paths,
        "added": added,
        "already_listed": unchanged,
        "file": list.file,
    }))
}

fn keep_add(args: &Args, env: &Env) -> Result<Value> {
    let paths = args.paths("paths", env)?;
    if paths.is_empty() {
        bail!("`paths` needs at least one folder or file to protect");
    }
    let mut list = KeepList::load(env)?;
    let (mut added, mut unchanged) = (Vec::new(), Vec::new());
    for path in &paths {
        let (stored, new) = list.add(path, Path::new("/"))?;
        if new { &mut added } else { &mut unchanged }.push(stored);
    }
    if !added.is_empty() {
        list.save()?;
    }
    keep_list(env, &added, &unchanged)
}

fn rules() -> Value {
    let clean: Vec<Value> = clean::rules::builtin()
        .iter()
        .map(|rule| {
            json!({
                "rule_id": rule.id,
                "name": rule.name,
                "description": rule.description,
                "cost": cost(rule.recovery),
                "on_by_default": rule.default,
                "paths": rule.paths,
                "own_cleanup": rule.own_cleanup,
            })
        })
        .collect();
    let kinds: Vec<Value> = purge::KINDS
        .iter()
        .map(|kind| {
            json!({
                "kind": kind.id,
                "folder": kind.folder,
                "name": kind.name,
                "description": kind.description,
                "cost": cost(kind.recovery),
                "needs_beside": kind.beside,
                "needs_inside": kind.inside,
            })
        })
        .collect();
    let installer_kinds: Vec<Value> = installers::KINDS
        .iter()
        .map(|kind| {
            json!({
                "kind": kind.id,
                "file_endings": kind.extensions,
                "name": kind.name,
                "description": kind.description,
                "cost": cost(kind.recovery),
                "content_must_show": kind.proof,
            })
        })
        .collect();
    json!({ "clean_rules": clean, "purge_kinds": kinds, "installer_kinds": installer_kinds })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;

    use super::super::tests::{Home, exchange, tool};
    use super::*;

    /// The page people read to decide whether to trust an assistant with
    /// this must list exactly the tools the server offers, and say truthfully
    /// which of them change files.
    #[test]
    fn the_mcp_page_lists_every_tool_and_no_others() {
        let page = include_str!("../../../../docs/mcp.md");
        let rows: Vec<(&str, &str)> = page
            .lines()
            .filter_map(|line| line.strip_prefix("| `"))
            .filter_map(|line| {
                let (name, rest) = line.split_once('`')?;
                Some((name, rest.rsplit('|').nth(1)?.trim()))
            })
            .collect();

        let documented: Vec<&str> = rows.iter().map(|(name, _)| *name).collect();
        let offered: Vec<&str> = TOOLS.iter().map(|tool| tool.name).collect();
        for name in &offered {
            assert!(documented.contains(name), "docs/mcp.md is missing `{name}`");
        }
        for name in &documented {
            assert!(
                offered.contains(name),
                "docs/mcp.md lists `{name}`, not a tool"
            );
        }
        assert_eq!(documented.len(), offered.len(), "a tool is listed twice");

        for (name, changes) in rows {
            let tool = TOOLS.iter().find(|tool| tool.name == name).unwrap();
            assert_eq!(
                changes.starts_with("Yes"),
                tool.changes_files,
                "docs/mcp.md is wrong about whether `{name}` changes files"
            );
        }
    }

    /// A cache every platform's built-in rules clean by default.
    fn app_cache() -> &'static str {
        if cfg!(target_os = "macos") {
            "Library/Caches/com.example.app"
        } else if cfg!(windows) {
            "AppData/Local/Temp/example"
        } else {
            ".cache/example"
        }
    }

    fn age(path: &Path, days: u64) {
        let then = SystemTime::now() - Duration::from_secs(days * 86_400);
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(then)
            .unwrap();
    }

    fn node_project(home: &Home, name: &str) {
        home.file(&format!("code/{name}/package.json"), 2);
        home.file(&format!("code/{name}/node_modules/pkg/index.js"), 20_000);
    }

    #[test]
    fn tools_are_well_formed_and_none_can_make_a_removal_final() {
        let tools = definitions();
        let mut names = HashSet::new();
        for tool in &tools {
            let name = tool["name"].as_str().unwrap();
            assert!(names.insert(name), "{name} is listed twice");
            assert!(exists(name));
            assert!(tool["description"].as_str().unwrap().len() > 20, "{name}");
            assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
            let properties = tool["inputSchema"]["properties"].as_object().unwrap();
            for required in tool["inputSchema"]["required"].as_array().unwrap() {
                assert!(
                    properties.contains_key(required.as_str().unwrap()),
                    "{name}"
                );
            }
            // No tool may delete held items, shorten the keep list, or let
            // the caller choose to skip holding.
            assert!(
                !name.contains("release") && !name.contains("remove"),
                "{name}"
            );
            for argument in properties.keys() {
                assert!(
                    !["release", "hold", "force", "yes", "permanent"].contains(&argument.as_str()),
                    "{name} takes `{argument}`"
                );
            }
        }
        assert_eq!(tools.len(), TOOLS.len());
        let removing: Vec<&str> = tools
            .iter()
            .filter(|tool| tool["annotations"]["destructiveHint"] == true)
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(removing, ["clean", "purge", "installers", "uninstall"]);
        assert!(!exists("release") && !exists("keep_remove"));
        // Updating or removing Deskit itself is the person's to do.
        assert!(!exists("update") && !exists("remove"));
        assert!(!names.iter().any(|name| name.contains("update")));
    }

    #[test]
    fn clean_only_removes_what_a_preview_showed() {
        let home = Home::new();
        let cache = home.file(&format!("{}/blob", app_cache()), 50_000);
        age(&cache, 30);
        let thesis = home.file("Documents/thesis.txt", 100);
        let mut server = home.server();

        // No token, an invented token, and unknown arguments all fail.
        assert!(
            tool(&mut server, "clean", json!({}))
                .unwrap_err()
                .contains("plan_token")
        );
        let invented = json!({ "plan_token": "0123456789abcdef0123456789abcdef" });
        assert!(
            tool(&mut server, "clean", invented)
                .unwrap_err()
                .contains("not known")
        );
        let sneaky = json!({ "plan_token": "x", "release": true });
        assert!(
            tool(&mut server, "clean", sneaky)
                .unwrap_err()
                .contains("no argument `release`")
        );
        assert!(cache.exists());

        let preview = tool(&mut server, "clean_preview", json!({})).unwrap();
        assert_eq!(preview["item_count"], 1, "{preview:#}");
        assert_eq!(preview["groups"][0]["can_be_undone"], false);
        assert_eq!(preview["groups"][0]["cost"], "rebuilds itself");
        let not_included = preview["not_included"].as_array().unwrap();
        assert!(!not_included.is_empty());
        // Named, never sized: nothing of them was there to find here.
        assert!(not_included.iter().all(|rule| rule["found"] == false
            && rule.get("bytes").is_none()
            && rule.get("size").is_none()));
        assert!(cache.exists(), "a preview must change nothing");
        let token = preview["plan_token"].as_str().unwrap().to_string();
        assert_eq!(token.len(), 32);

        // A clean token does not work for purge, and survives the mistake.
        let wrong = tool(&mut server, "purge", json!({ "plan_token": token })).unwrap_err();
        assert!(wrong.contains("only works with clean"), "{wrong}");

        let done = tool(&mut server, "clean", json!({ "plan_token": token })).unwrap();
        assert_eq!(done["removed_count"], 1, "{done:#}");
        assert_eq!(done["held_count"], 0);
        assert!(!cache.exists() && thesis.exists());

        // The token is spent.
        let again = tool(&mut server, "clean", json!({ "plan_token": token })).unwrap_err();
        assert!(again.contains("not known"), "{again}");
        let empty = tool(&mut server, "clean_preview", json!({})).unwrap();
        assert!(empty["plan_token"].is_null());
    }

    #[test]
    fn clean_preview_names_what_clean_leaves_and_no_tool_removes_it() {
        let home = Home::new();
        home.file(".pyenv/versions/3.12.2/bin/python", 20_000);
        home.file(".pyenv/versions/3.14.2/bin/python", 30_000);
        let mut server = home.server();

        let preview = tool(&mut server, "clean_preview", json!({})).unwrap();
        let also = preview["also_on_this_disk"].as_array().unwrap();
        assert!(preview["plan_token"].is_null(), "{preview:#}");
        if cfg!(target_os = "macos") {
            assert_eq!(also.len(), 1, "{preview:#}");
            assert_eq!(also[0]["id"], "pyenv_versions");
            assert_eq!(also[0]["handled_by"], "tool");
            assert_eq!(also[0]["command"], "pyenv uninstall <version>");
            assert_eq!(also[0]["count"], 2);
            assert!(also[0]["size"].as_str().unwrap().ends_with("KB"));
        } else {
            assert!(also.is_empty());
        }
        // Said in the tool's description, and no tool takes a note's id.
        let list = exchange(
            &mut server,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        );
        let text = list[0].to_string();
        assert!(
            text.contains("also_on_this_disk are space clean leaves, which no tool here removes")
        );
        for tool in TOOLS {
            assert!(!tool.properties.contains("note"), "{}", tool.name);
        }
        assert!(home.path.join(".pyenv/versions/3.12.2/bin/python").exists());
    }

    #[test]
    fn purge_holds_folders_and_undo_returns_chosen_ones() {
        let home = Home::new();
        for name in ["shop", "blog", "api"] {
            node_project(&home, name);
        }
        let code = home.path.join("code");
        let mut server = home.server();

        let preview = tool(
            &mut server,
            "purge_preview",
            json!({ "paths": [code], "min_age_days": 0, "exclude": [code.join("api")] }),
        )
        .unwrap();
        assert_eq!(preview["selected"]["count"], 2, "{preview:#}");
        assert_eq!(preview["excluded"]["count"], 1);
        assert_eq!(preview["selected"]["folders"][0]["kind"], "node-modules");
        assert_eq!(preview["held_for_undo"], preview["total"]);
        let token = preview["plan_token"].as_str().unwrap();

        let done = tool(&mut server, "purge", json!({ "plan_token": token })).unwrap();
        assert_eq!(
            (&done["removed_count"], &done["held_count"]),
            (&json!(2), &json!(2))
        );
        assert!(!code.join("shop/node_modules").exists());
        assert!(!code.join("blog/node_modules").exists());
        assert!(code.join("api/node_modules").exists());
        let run = done["run_id"].as_str().unwrap();

        let runs = tool(&mut server, "history", json!({})).unwrap();
        assert_eq!(runs["runs"][0]["run_id"], run);
        assert_eq!(runs["runs"][0]["still_held_count"], 2);
        assert_eq!(runs["runs"][0]["undo_days_left"], 7);
        let detail = tool(&mut server, "history", json!({ "run_id": run })).unwrap();
        assert_eq!(detail["items"].as_array().unwrap().len(), 2);
        assert_eq!(detail["items"][0]["status"], "held");

        let undone = tool(
            &mut server,
            "undo",
            json!({ "run_id": run, "paths": [code.join("shop")] }),
        )
        .unwrap();
        assert_eq!(
            (&undone["put_back_count"], &undone["still_held_count"]),
            (&json!(1), &json!(1))
        );
        assert!(code.join("shop/node_modules/pkg/index.js").exists());
        assert!(!code.join("blog/node_modules").exists());

        // The rest is still there for the person to undo or release.
        let rest = tool(&mut server, "undo", json!({})).unwrap();
        assert_eq!(rest["put_back_count"], 1);
        assert!(
            tool(&mut server, "undo", json!({}))
                .unwrap_err()
                .contains("nothing to undo")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn uninstall_takes_a_previewed_app_and_undo_returns_it() {
        let home = Home::new();
        let bundle = home.path.join("Apps/Chat.app");
        home.file("Apps/Chat.app/Contents/MacOS/Chat", 30_000);
        fs::write(
            bundle.join("Contents/Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.example.chat</string>
</dict></plist>"#,
        )
        .unwrap();
        let settings = home.file("Library/Preferences/com.example.chat.plist", 10);
        let by_name = home.file("Library/Application Support/Chat/history", 10);
        let mut server = home.server();

        let listed = tool(&mut server, "apps", json!({})).unwrap();
        assert_eq!(listed["apps"][0]["name"], "Chat");
        assert_eq!(listed["apps"][0]["can_be_removed"], true);

        let preview = tool(&mut server, "uninstall_preview", json!({ "app": "chat" })).unwrap();
        assert_eq!(preview["item_count"], 2, "{preview:#}");
        assert_eq!(preview["items"][0]["what"], "The app");
        assert_eq!(
            preview["found_by_name_only_not_removed"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(bundle.exists(), "a preview must change nothing");
        let token = preview["plan_token"].as_str().unwrap();

        let wrong = tool(&mut server, "clean", json!({ "plan_token": token })).unwrap_err();
        assert!(wrong.contains("only works with uninstall"), "{wrong}");
        let done = tool(&mut server, "uninstall", json!({ "plan_token": token })).unwrap();
        assert_eq!(
            (&done["removed_count"], &done["held_count"]),
            (&json!(2), &json!(2))
        );
        assert!(!bundle.exists() && !settings.exists() && by_name.exists());

        assert_eq!(
            tool(&mut server, "undo", json!({})).unwrap()["put_back_count"],
            2
        );
        assert!(bundle.join("Contents/Info.plist").exists() && settings.exists());
        let missing = tool(&mut server, "uninstall_preview", json!({ "app": "nope" }));
        assert!(missing.unwrap_err().contains("no app named"));
    }

    #[test]
    fn idle_projects_are_selected_and_active_ones_only_listed() {
        let home = Home::new();
        node_project(&home, "fresh");
        let mut server = home.server();
        let preview = tool(&mut server, "purge_preview", json!({ "paths": ["~/code"] })).unwrap();
        assert!(preview["plan_token"].is_null(), "{preview:#}");
        assert_eq!(preview["min_age_days"], 30);
        assert_eq!(preview["selected"]["count"], 0);
        assert_eq!(preview["active_not_selected"]["count"], 1);
        assert_eq!(preview["active_not_selected"]["folders"][0]["idle_days"], 0);
    }

    /// The smallest file that passes for a disk image: it ends with the
    /// 512-byte trailer every compressed image has.
    fn disk_image(home: &Home, relative: &str) -> PathBuf {
        let path = home.file(relative, 2_000);
        let mut content = fs::read(&path).unwrap();
        let mut trailer = [0u8; 512];
        trailer[..12].copy_from_slice(b"koly\0\0\0\x04\0\0\x02\0");
        content.extend(trailer);
        fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn installers_are_held_by_a_previewed_token_and_undo_returns_them() {
        let home = Home::new();
        let editor = disk_image(&home, "Downloads/Editor.dmg");
        let browser = disk_image(&home, "Downloads/Browser.dmg");
        let player = disk_image(&home, "Desktop/Player.dmg");
        // The right name is not enough, and neither is the right content.
        let renamed = home.file("Downloads/renamed.dmg", 3_000);
        let unnamed = disk_image(&home, "Downloads/image.bin");
        let elsewhere = disk_image(&home, "Documents/kept.dmg");
        let deep = disk_image(&home, "Downloads/old/deep.dmg");
        let thesis = home.file("Downloads/thesis.pdf", 100);
        let mut server = home.server();

        // Files that arrived just now are listed, not selected.
        let preview = tool(&mut server, "installers_preview", json!({})).unwrap();
        assert!(preview["plan_token"].is_null(), "{preview:#}");
        assert_eq!(preview["min_age_days"], 7);
        assert_eq!(preview["selected"]["count"], 0);
        assert_eq!(preview["recent_not_selected"]["count"], 3);
        assert_eq!(preview["recent_not_selected"]["files"][0]["age_days"], 0);

        let preview = tool(
            &mut server,
            "installers_preview",
            json!({ "min_age_days": 0, "exclude": ["~/Desktop/Player.dmg"] }),
        )
        .unwrap();
        assert_eq!(preview["selected"]["count"], 2, "{preview:#}");
        assert_eq!(preview["excluded"]["count"], 1);
        assert_eq!(preview["selected"]["files"][0]["kind"], "disk-image");
        assert_eq!(
            preview["selected"]["files"][0]["cost"],
            "re-downloads when needed"
        );
        assert_eq!(preview["held_for_undo"], preview["total"]);
        assert_eq!(preview["left_alone"].as_array().unwrap().len(), 1);
        assert_eq!(
            preview["left_alone"][0]["reason"],
            "its content is not what its name says"
        );
        assert!(editor.exists(), "a preview must change nothing");
        let token = preview["plan_token"].as_str().unwrap();

        // The token is for this tool only, and there is no way to ask for
        // the files to be deleted outright.
        let wrong = tool(&mut server, "purge", json!({ "plan_token": token })).unwrap_err();
        assert!(wrong.contains("only works with installers"), "{wrong}");
        let sneaky = json!({ "plan_token": token, "release": true });
        assert!(
            tool(&mut server, "installers", sneaky)
                .unwrap_err()
                .contains("no argument `release`")
        );
        assert!(
            tool(&mut server, "installers", json!({}))
                .unwrap_err()
                .contains("plan_token")
        );
        assert!(editor.exists() && browser.exists());

        let done = tool(&mut server, "installers", json!({ "plan_token": token })).unwrap();
        assert_eq!(
            (&done["removed_count"], &done["held_count"]),
            (&json!(2), &json!(2)),
            "{done:#}"
        );
        assert_eq!(done["freed_now_bytes"], 0);
        assert!(!editor.exists() && !browser.exists());
        for kept in [&player, &renamed, &unnamed, &elsewhere, &deep, &thesis] {
            assert!(kept.exists(), "{}", kept.display());
        }
        let again = tool(&mut server, "installers", json!({ "plan_token": token })).unwrap_err();
        assert!(again.contains("not known"), "{again}");

        let run = done["run_id"].as_str().unwrap();
        let detail = tool(&mut server, "history", json!({ "run_id": run })).unwrap();
        assert_eq!(detail["items"].as_array().unwrap().len(), 2);
        assert_eq!(detail["items"][0]["status"], "held");

        let undone = tool(
            &mut server,
            "undo",
            json!({ "run_id": run, "paths": [editor] }),
        )
        .unwrap();
        assert_eq!(
            (&undone["put_back_count"], &undone["still_held_count"]),
            (&json!(1), &json!(1))
        );
        assert!(editor.exists() && !browser.exists());
        assert_eq!(
            tool(&mut server, "undo", json!({})).unwrap()["put_back_count"],
            1
        );
        assert!(browser.exists());

        let rules = tool(&mut server, "rules", json!({})).unwrap();
        assert!(
            rules["installer_kinds"]
                .as_array()
                .unwrap()
                .iter()
                .any(|kind| kind["kind"] == "disk-image")
        );
    }

    #[test]
    fn an_expired_preview_cannot_be_carried_out() {
        let home = Home::new();
        node_project(&home, "shop");
        let mut server = home.server();
        let arguments = json!({ "paths": [home.path.join("code")], "min_age_days": 0 });
        let preview = tool(&mut server, "purge_preview", arguments).unwrap();
        let token = preview["plan_token"].as_str().unwrap();

        server.plans.lifetime = Duration::ZERO;
        let late = tool(&mut server, "purge", json!({ "plan_token": token })).unwrap_err();
        assert!(late.contains("expired"), "{late}");
        assert!(home.path.join("code/shop/node_modules").exists());
    }

    #[test]
    fn the_keep_list_can_be_extended_and_is_obeyed() {
        let home = Home::new();
        node_project(&home, "shop");
        node_project(&home, "client");
        let mut server = home.server();
        assert_eq!(
            tool(&mut server, "keep_list", json!({})).unwrap()["paths"],
            json!([])
        );

        let kept = tool(
            &mut server,
            "keep_add",
            json!({ "paths": ["~/code/client"] }),
        )
        .unwrap();
        assert_eq!(
            kept["added"],
            json!([home.path.join("code").join("client")])
        );
        let again = tool(
            &mut server,
            "keep_add",
            json!({ "paths": ["~/code/client"] }),
        )
        .unwrap();
        assert_eq!(again["added"], json!([]));
        assert_eq!(again["already_listed"].as_array().unwrap().len(), 1);

        let preview = tool(
            &mut server,
            "purge_preview",
            json!({ "paths": ["~/code"], "min_age_days": 0 }),
        )
        .unwrap();
        assert_eq!(preview["selected"]["count"], 1, "{preview:#}");
        assert_eq!(preview["left_alone"][0]["reason"], "on your keep list");
        assert!(
            tool(&mut server, "keep_add", json!({}))
                .unwrap_err()
                .contains("paths")
        );
    }

    #[test]
    fn arguments_are_checked() {
        let home = Home::new();
        let mut server = home.server();
        let error = |server: &mut _, name: &str, arguments: Value| {
            tool(server, name, arguments).unwrap_err()
        };
        assert!(error(&mut server, "analyze", json!({})).contains("needs `path`"));
        assert!(
            error(&mut server, "analyze", json!({ "path": "relative/x" })).contains("full path")
        );
        assert!(error(&mut server, "purge_preview", json!({ "paths": "~/code" })).contains("list"));
        assert!(error(&mut server, "purge_preview", json!({ "paths": [] })).contains("at least"));
        let elsewhere = Home::new();
        assert!(
            error(
                &mut server,
                "purge_preview",
                json!({ "paths": [elsewhere.path] })
            )
            .contains("outside")
        );
        assert!(
            error(&mut server, "clean_preview", json!({ "include": ["nope"] }))
                .contains("no cleanup rule")
        );
        assert!(error(&mut server, "status", json!({ "top": -1 })).contains("whole number"));
        assert!(
            error(&mut server, "history", json!({ "run_id": "../x" })).contains("no clean run")
        );
        assert!(error(&mut server, "undo", json!([])).contains("object"));
    }

    #[test]
    fn doctor_reports_without_changing_anything() {
        let home = Home::new();
        let kept = home.file("Library/LaunchAgents/com.example.agent.plist", 10);
        let mut server = home.server();

        let definition = definitions()
            .into_iter()
            .find(|tool| tool["name"] == "doctor")
            .expect("doctor is offered");
        assert_eq!(definition["annotations"]["readOnlyHint"], true);
        assert_eq!(definition["annotations"]["destructiveHint"], false);
        assert!(
            definition["inputSchema"]["properties"]
                .as_object()
                .unwrap()
                .is_empty()
        );

        let report = tool(&mut server, "doctor", json!({})).unwrap();
        let checks = report["checks"].as_array().unwrap();
        assert_eq!(checks[0]["id"], "disk_space");
        assert_eq!(checks.len(), if cfg!(target_os = "macos") { 6 } else { 1 });
        for check in checks {
            let state = check["state"].as_str().unwrap();
            assert!(["ok", "note", "unknown"].contains(&state), "{check}");
            assert!(check["summary"].as_str().is_some_and(|s| !s.is_empty()));
        }
        assert_eq!(report["limits"].is_null(), cfg!(target_os = "macos"));
        // It takes no arguments, so there is nothing to steer it with.
        assert!(
            tool(&mut server, "doctor", json!({ "fix": true }))
                .unwrap_err()
                .contains("no argument")
        );
        assert_eq!(fs::read(&kept).unwrap(), vec![1u8; 10]);
    }

    #[test]
    fn reading_tools_report_the_machine() {
        let home = Home::new();
        home.file("stuff/big.bin", 200_000);
        home.file("stuff/small.txt", 10);
        home.file("other/x", 10);
        let mut server = home.server();

        let report = tool(&mut server, "analyze", json!({ "path": "~", "limit": 1 })).unwrap();
        assert_eq!(report["entries"].as_array().unwrap().len(), 1);
        assert_eq!(report["entries"][0]["name"], "stuff");
        assert_eq!(report["entries_omitted"], 1);
        assert!(report["total"].is_string());
        assert!(
            report["largest_files"][0]["path"]
                .as_str()
                .unwrap()
                .ends_with("big.bin")
        );
        assert_eq!(report["from_saved"], false);
        assert!(report["scanned_unix"].as_u64().is_some_and(|t| t > 0));

        // Asked again at once: the saved result, cut the same way. (Home
        // itself gained Deskit's folder when the first was saved, so a
        // folder inside it is asked about.)
        let stuff = json!({ "path": "~/stuff", "limit": 1 });
        let first = tool(&mut server, "analyze", stuff.clone()).unwrap();
        assert_eq!(first["from_saved"], false);
        let again = tool(&mut server, "analyze", stuff).unwrap();
        assert_eq!(again["from_saved"], true);
        assert_eq!(again["scanned_unix"], first["scanned_unix"]);
        assert_eq!(again["entries"], first["entries"]);
        assert_eq!(again["largest_files"], first["largest_files"]);
        assert_eq!(again["entries_omitted"], 1);
        let fresh = json!({ "path": "~/stuff", "limit": 1, "fresh": true });
        assert_eq!(
            tool(&mut server, "analyze", fresh).unwrap()["from_saved"],
            false
        );
        assert!(
            tool(
                &mut server,
                "analyze",
                json!({ "path": "~", "fresh": "yes" })
            )
            .unwrap_err()
            .contains("true or false")
        );

        let snapshot = tool(&mut server, "status", json!({ "top": 2 })).unwrap();
        assert!(snapshot["cpu"].is_object() && snapshot["memory"].is_object());
        assert!(snapshot["top_processes"].as_array().unwrap().len() <= 2);

        let rules = tool(&mut server, "rules", json!({})).unwrap();
        assert!(!rules["clean_rules"].as_array().unwrap().is_empty());
        assert!(
            rules["purge_kinds"]
                .as_array()
                .unwrap()
                .iter()
                .any(|kind| kind["folder"] == "node_modules")
        );
    }
}
