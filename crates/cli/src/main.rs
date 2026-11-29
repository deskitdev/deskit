mod mcp;
mod plain;
mod tui;

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Instant, SystemTime};

use anyhow::Result;
use clap::builder::styling::{AnsiColor, Style as HelpStyle, Styles};
use clap::{Parser, Subcommand};
use deskit_core::held::{self, HOLD_PERIOD, Hold, KeepList, Released, Store};
use deskit_core::{Env, analyze, clean, doctor, format, installers, purge, status, uninstall};
use serde::Serialize;

use crate::plain::Style;

/// Clean, analyze and monitor your machine.
///
/// Run on its own in a terminal, dkit opens a menu.
#[derive(Parser)]
#[command(
    name = "dkit",
    version,
    about,
    styles = help_styles(),
    before_help = banner(),
    after_help = examples()
)]
struct Cli {
    /// Print machine-readable JSON instead of text.
    #[arg(long, global = true)]
    json: bool,

    /// Print once as plain text instead of opening the interactive view.
    #[arg(long, global = true)]
    plain: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

/// Colours for the help text, matching the interactive screens. clap leaves
/// them out when the output is piped or `NO_COLOR` is set.
fn help_styles() -> Styles {
    Styles::styled()
        .header(HELP_HEADER)
        .usage(HELP_HEADER)
        .literal(HELP_ACCENT)
        .placeholder(AnsiColor::Cyan.on_default())
}

const HELP_HEADER: HelpStyle = HelpStyle::new().bold();
const HELP_ACCENT: HelpStyle = AnsiColor::Cyan.on_default().bold();
const HELP_DIM: HelpStyle = AnsiColor::BrightBlack.on_default();

const LOGO: [&str; 4] = [
    r"    _           _    _  _",
    r" __| | ___  ___| |__(_)| |_",
    r"/ _` |/ -_)(_-<| / /| ||  _|",
    r"\__,_|\___|/__/|_\_\|_| \__|",
];

/// Shown above the help text.
fn banner() -> String {
    let (accent, dim) = (HELP_ACCENT, HELP_DIM);
    let mut out = String::new();
    for line in LOGO {
        out.push_str(&format!("{accent}{line}{accent:#}\n"));
    }
    // The address sits beside the last line of the lettering.
    out.pop();
    out.push_str(&format!("   {dim}https://deskit.dev{dim:#}"));
    out
}

/// What to type and what it does, for the examples under the help text.
const EXAMPLES: [(&str, &str); 10] = [
    ("dkit", "Choose a command from a menu"),
    (
        "dkit clean --dry-run",
        "See what a clean would remove; changes nothing",
    ),
    ("dkit clean", "Review the list, untick what stays, confirm"),
    (
        "dkit purge ~/code --dry-run",
        "See which build folders under ~/code would go",
    ),
    (
        "dkit installers --dry-run",
        "See which finished installer files would go",
    ),
    (
        "dkit uninstall <app> --dry-run",
        "See what removing an app would take with it",
    ),
    ("dkit undo", "Put back what the last run is holding"),
    ("dkit keep add <path>", "Never remove this file or folder"),
    ("dkit analyze ~", "Explore what is using disk space"),
    (
        "dkit clean --dry-run --json",
        "The same preview for scripts and AI assistants",
    ),
];

/// Shown below the help text. Every command that removes files has a
/// preview, which the list of commands alone does not say.
fn examples() -> String {
    const COLUMN: usize = 30;
    let (header, accent, dim) = (HELP_HEADER, HELP_ACCENT, HELP_DIM);
    let mut out = format!("{header}Examples:{header:#}\n");
    for (typed, what) in EXAMPLES {
        // One too long for the column puts its explanation on the next line.
        if typed.len() + 2 > COLUMN {
            out.push_str(&format!(
                "  {accent}{typed}{accent:#}\n  {:COLUMN$}{what}\n",
                ""
            ));
        } else {
            out.push_str(&format!("  {accent}{typed:<COLUMN$}{accent:#}{what}\n"));
        }
    }
    out.push_str(&format!(
        "\n{dim}Nothing is removed without a list to review first.\n\
         With AI: add {dim:#}{accent}dkit mcp{accent:#}{dim} as an MCP server · \
         https://github.com/deskitdev/deskit{dim:#}"
    ));
    out
}

#[derive(Subcommand)]
enum Command {
    /// Show CPU, memory, disk, network and the busiest processes.
    ///
    /// Opens a live dashboard in a terminal. Prints a single snapshot when
    /// piped, or with --plain or --json.
    Status {
        /// Number of processes to list in the plain and JSON output.
        #[arg(long, default_value_t = 5)]
        top: usize,
    },
    /// Check a few things worth knowing about this machine. Changes nothing.
    ///
    /// A short report: whether the disk is nearly full and, on macOS, startup
    /// items whose program is gone, settings files that cannot be read, Time
    /// Machine snapshots, the size of your logs and what the disk says about
    /// its health. It only reports, and needs no administrator rights.
    Doctor,
    /// Show what is using disk space under a directory.
    ///
    /// Opens an interactive explorer in a terminal. Prints a single report
    /// when piped, or with --plain or --json.
    #[command(visible_alias = "analyse")]
    Analyze {
        /// Directory to scan. Defaults to the current directory.
        path: Option<PathBuf>,
        /// Number of entries to list in the plain output.
        #[arg(long, default_value_t = 15)]
        limit: usize,
        /// Number of largest files to list.
        #[arg(long, default_value_t = 10)]
        top_files: usize,
    },
    /// Remove caches, logs and leftovers that are safe to lose.
    ///
    /// In a terminal this opens a list to review and untick before anything
    /// happens. What rebuilds itself is freed at once. Anything that costs
    /// time or bandwidth to get back is moved aside instead: `dkit undo` puts
    /// it back for 7 days, after which its space is freed.
    Clean(CleanArgs),
    /// Remove build and dependency folders from projects you have not
    /// touched lately.
    ///
    /// Looks under the given folders (the current one by default) for
    /// folders such as node_modules, target and .venv that a tool can make
    /// again. They are moved aside, not deleted: `dkit undo` puts them back
    /// for 7 days. In a terminal this opens a list to review first.
    Purge(PurgeArgs),
    /// Remove an app together with what it left behind (macOS).
    ///
    /// The app and its settings and data are moved aside, not deleted:
    /// `dkit undo` puts them back for 7 days. In a terminal this opens a
    /// list to choose an app from, then a list to review.
    Uninstall(UninstallArgs),
    /// Remove installer files you have finished with.
    ///
    /// Looks at the top of your Downloads and Desktop folders for disk
    /// images and packages (.dmg, .pkg, .deb, .rpm, .msi) whose content
    /// proves what they are. They are moved aside, not deleted: `dkit undo`
    /// puts them back for 7 days. In a terminal this opens a list to review
    /// first.
    Installers(InstallersArgs),
    /// Put back what an earlier run moved aside.
    ///
    /// On its own this puts back everything the latest run is holding. Name
    /// a run and one or more paths to put back only those.
    Undo {
        /// Run to undo, as listed by `dkit history`. Defaults to the latest.
        run: Option<String>,
        /// Only put back these: an item the run holds, or a folder with held
        /// items inside it. `dkit history <run>` lists them.
        #[arg(value_name = "PATH")]
        paths: Vec<PathBuf>,
    },
    /// List past runs and whether they can still be undone.
    History {
        /// Show one run in full: every item, and what became of it.
        run: Option<String>,
    },
    /// Show or change the keep list: what must never be cleaned.
    ///
    /// Nothing on the list, inside a folder on it, or containing something on
    /// it is ever cleaned, whatever the rules say.
    Keep {
        #[command(subcommand)]
        action: Option<KeepAction>,
    },
    /// Run as a server for AI assistants (Model Context Protocol).
    ///
    /// Not something to type yourself: add `dkit mcp` to an assistant as an
    /// MCP server and it starts this when it needs to. It can then look at
    /// this machine, preview a clean or purge, carry it out once you agree,
    /// and undo it. It cannot release held items: making a removal final
    /// stays with you.
    // Left out of the list of commands, which is for what a person types.
    // The help text explains it under its own heading instead.
    #[command(hide = true)]
    Mcp,
    /// Delete what earlier runs are holding. Frees the space, ends undo.
    Release {
        /// Run to release, as listed by `dkit history`. Defaults to all.
        run: Option<String>,
        /// Do not ask for confirmation.
        #[arg(long, short)]
        yes: bool,
    },
    /// Print a tab-completion script for your shell.
    ///
    /// The script is printed and nothing else happens: no file is written
    /// and your shell's startup files are left alone. To use it, load it
    /// from your own startup file, for example with
    /// `source <(dkit completion zsh)` in ~/.zshrc.
    Completion {
        /// The shell to print the script for.
        shell: clap_complete::Shell,
    },
}

#[derive(Subcommand)]
enum KeepAction {
    /// Never clean these folders or files.
    Add {
        #[arg(required = true, value_name = "PATH")]
        paths: Vec<PathBuf>,
    },
    /// Allow these to be cleaned again.
    Remove {
        #[arg(required = true, value_name = "PATH")]
        paths: Vec<PathBuf>,
    },
}

#[derive(clap::Args)]
struct UninstallArgs {
    /// The app: its name, its bundle identifier or its path.
    app: Option<String>,
    /// List the apps Deskit can see, and which it can remove.
    #[arg(long, conflicts_with_all = ["app", "dry_run", "yes"])]
    list: bool,
    /// Show what would be removed without changing anything.
    #[arg(long, requires = "app", conflicts_with_all = ["yes", "release", "hold"])]
    dry_run: bool,
    /// Uninstall without the review screen. Needed when not in a terminal.
    #[arg(long, short, requires = "app")]
    yes: bool,
    /// Free all the space straight away. Nothing can be undone.
    #[arg(long, requires = "yes")]
    release: bool,
    /// Hold everything for undo, including caches and logs.
    #[arg(long, requires = "yes", conflicts_with = "release")]
    hold: bool,
}

#[derive(clap::Args)]
struct InstallersArgs {
    /// Show what would be removed without changing anything.
    #[arg(long, conflicts_with = "yes")]
    dry_run: bool,
    /// Remove without the review screen. Needed when not in a terminal.
    #[arg(long, short)]
    yes: bool,
    /// Only select installers that arrived at least this many days ago. 0
    /// selects every installer found.
    #[arg(
        long,
        value_name = "DAYS",
        default_value_t = installers::Options::default().min_age_days
    )]
    min_age: u32,
    /// With --dry-run, list every file instead of the largest few.
    #[arg(long, requires = "dry_run")]
    all: bool,
    /// List the kinds of installer Deskit recognises, then exit.
    #[arg(long)]
    kinds: bool,
}

#[derive(clap::Args)]
struct PurgeArgs {
    /// Folders to look in. Defaults to the current folder.
    #[arg(value_name = "PATH")]
    paths: Vec<PathBuf>,
    /// Show what would be removed without changing anything.
    #[arg(long, conflicts_with_all = ["yes", "release", "hold"])]
    dry_run: bool,
    /// Purge without the review screen. Needed when not in a terminal.
    #[arg(long, short)]
    yes: bool,
    /// Free all the space straight away. Nothing can be undone.
    #[arg(long, requires = "yes")]
    release: bool,
    /// Hold everything for undo, including what rebuilds itself.
    #[arg(long, requires = "yes", conflicts_with = "release")]
    hold: bool,
    /// Only select projects with no activity for this many days. 0 selects
    /// every build folder found.
    #[arg(long, value_name = "DAYS", default_value_t = 30)]
    min_age: u32,
    /// With --dry-run, list every folder instead of the largest few.
    #[arg(long, requires = "dry_run")]
    all: bool,
    /// List the kinds of folder purge looks for, then exit.
    #[arg(long)]
    kinds: bool,
}

#[derive(clap::Args)]
struct CleanArgs {
    /// Show what would be removed without changing anything.
    #[arg(long, conflicts_with_all = ["yes", "release", "hold"])]
    dry_run: bool,
    /// Clean without the review screen. Needed when not in a terminal.
    #[arg(long, short)]
    yes: bool,
    /// Free all the space straight away. Nothing can be undone.
    #[arg(long, requires = "yes")]
    release: bool,
    /// Hold everything for undo, including what rebuilds itself.
    #[arg(long, requires = "yes", conflicts_with = "release")]
    hold: bool,
    /// Also run a rule that is off by default. Can be repeated.
    #[arg(long, value_name = "RULE")]
    include: Vec<String>,
    /// Leave a rule out. Can be repeated.
    #[arg(long, value_name = "RULE")]
    skip: Vec<String>,
    /// With --dry-run, list every item instead of the largest few per rule.
    #[arg(long, requires = "dry_run")]
    all: bool,
    /// List the cleanup rules and what they cover, then exit.
    #[arg(long)]
    rules: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) if err.is::<Cancelled>() => {
            println!("{err}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            if json {
                eprintln!("{}", serde_json::json!({ "error": format!("{err:#}") }));
            } else {
                eprintln!("error: {err:#}");
            }
            ExitCode::FAILURE
        }
    }
}

/// The person left a review without confirming. Not a failure: typed as a
/// command it ends the program quietly, and from the menu it leads back there.
#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Nothing was changed.")
    }
}

impl std::error::Error for Cancelled {}

/// What kind of output the caller asked for.
#[derive(Clone, Copy)]
struct Mode {
    json: bool,
    /// A person is at a terminal and has not asked for one-shot output.
    interactive: bool,
}

fn run(cli: Cli) -> Result<()> {
    // Agents, scripts and pipes get plain output; only a person at a terminal
    // gets the interactive view.
    let mode = Mode {
        json: cli.json,
        interactive: !cli.json && !cli.plain && std::io::stdout().is_terminal(),
    };
    match cli.command {
        Some(command) => run_command(mode, command),
        None => run_menu(mode),
    }
}

fn run_command(mode: Mode, command: Command) -> Result<()> {
    match command {
        Command::Status { .. } if mode.interactive => tui::status::run(),
        Command::Status { top } => {
            let snap = status::snapshot(top)?;
            emit(mode, &snap, || {
                plain::status::render(&snap, Style::detect())
            })
        }
        // No interactive view: a person at a terminal gets the same report.
        Command::Doctor => {
            let env = Env::from_system()?;
            let report = doctor::run(&env, SystemTime::now());
            emit(mode, &report, || {
                plain::doctor::render(&report, env.home(), Style::detect())
            })
        }
        Command::Analyze {
            path, top_files, ..
        } if mode.interactive => tui::analyze::run(
            path.unwrap_or_else(|| PathBuf::from(".")),
            analyze::Options { top_files },
        ),
        Command::Analyze {
            path,
            limit,
            top_files,
        } => {
            let root = path.unwrap_or_else(|| PathBuf::from("."));
            let report = analyze::scan(&root, &analyze::Options { top_files })?;
            // JSON consumers get every entry; --limit only trims the text view.
            emit(mode, &report, || {
                plain::analyze::render(&report, limit, Style::detect())
            })
        }
        Command::Clean(args) => run_clean(mode, args),
        Command::Purge(args) => run_purge(mode, args),
        Command::Uninstall(args) => run_uninstall(mode, args),
        Command::Installers(args) => run_installers(mode, args),
        Command::Undo { run, paths } => {
            let env = Env::from_system()?;
            let here = std::env::current_dir()?;
            let only = paths
                .iter()
                .map(|path| held::full_path(path, &here))
                .collect::<deskit_core::Result<Vec<PathBuf>>>()?;
            let store = Store::for_env(&env);
            let restored = held::restore_only(run.as_deref(), &only, &env, &store)?;
            emit(mode, &restored, || {
                plain::runs::render_restored(&restored, env.home(), Style::detect())
            })
        }
        Command::History { run: Some(id) } => {
            let env = Env::from_system()?;
            let run = Store::for_env(&env).load(&id)?;
            emit(mode, &run, || {
                plain::runs::render_run(&run, env.home(), SystemTime::now(), Style::detect())
            })
        }
        Command::History { run: None } => {
            let env = Env::from_system()?;
            let runs = Store::for_env(&env).history()?;
            emit(mode, &runs, || {
                plain::runs::render_history(&runs, SystemTime::now(), Style::detect())
            })
        }
        Command::Keep { action } => run_keep(mode, action),
        Command::Mcp => mcp::run(),
        Command::Release { run, yes } => run_release(mode, run, yes),
        Command::Completion { shell } => {
            // Built in memory first: the generator stops the program if it
            // cannot write, and a closed pipe should be an ordinary error.
            let mut script = Vec::new();
            clap_complete::generate(shell, &mut completion_command(), "dkit", &mut script);
            std::io::stdout().write_all(&script)?;
            Ok(())
        }
    }
}

/// The commands as tab completion should offer them: what the help text
/// lists. The generator offers every command, hidden or not, so the ones a
/// person does not type are taken out here.
fn completion_command() -> clap::Command {
    use clap::CommandFactory;
    let full = Cli::command();
    clap::Command::new("dkit")
        .version(env!("CARGO_PKG_VERSION"))
        .args(full.get_arguments().cloned())
        .subcommands(
            full.get_subcommands()
                .filter(|command| !command.is_hide_set())
                .cloned(),
        )
}

fn run_uninstall(mode: Mode, args: UninstallArgs) -> Result<()> {
    let env = Env::from_system()?;
    let keep = KeepList::load(&env)?;
    let env = env.with_keep(keep.paths);
    // Without the process list an app in use cannot be told apart, so the
    // list is required rather than guessed empty.
    let running = status::running_programs()?;
    let apps = uninstall::list(&env, &running)?;

    let app = match args.app {
        Some(query) if !args.list => uninstall::find(&query, &apps)?,
        // No app named: a person chooses one; anything else gets the list.
        None if !args.list && mode.interactive => match tui::apps::run(apps.clone())? {
            Some(app) => app,
            None => return Err(Cancelled.into()),
        },
        _ => {
            return emit(mode, &apps, || {
                plain::uninstall::render_apps(&apps, Style::detect())
            });
        }
    };
    let plan = uninstall::plan(&app, &apps, &env);

    if args.dry_run {
        #[derive(Serialize)]
        struct Preview<'a> {
            dry_run: bool,
            #[serde(flatten)]
            plan: &'a uninstall::Plan,
        }
        return emit(
            mode,
            &Preview {
                dry_run: true,
                plan: &plan,
            },
            || plain::uninstall::render(&plan, env.home(), Style::detect()),
        );
    }
    if let Some(reason) = &app.blocked {
        anyhow::bail!(
            "{} cannot be removed: it {reason}. Nothing was changed.",
            app.name
        );
    }

    let (targets, hold) = if args.yes {
        (plan.selected_targets(), hold_from(args.release, args.hold))
    } else if mode.interactive {
        let disk = status::disk_for(env.home()).ok().flatten();
        match tui::clean::run_uninstall(plan, env.home().to_path_buf(), disk)? {
            Some(choice) => (choice.targets, choice.hold),
            None => return Err(Cancelled.into()),
        }
    } else {
        anyhow::bail!(
            "uninstalling moves an app and its data, so it needs a go-ahead when no one is at \
             the terminal. Preview with `dkit uninstall {name} --dry-run`, then run \
             `dkit uninstall {name} --yes`. Nothing was changed.",
            name = app.name
        );
    };

    carry_out(
        mode,
        &env,
        &targets,
        hold,
        plain::runs::UNINSTALL,
        &[(app.bundle_id.as_str(), app.name.as_str())],
        uninstall::execute,
    )
}

/// JSON shape for `dkit keep`: the list as it now stands, and what this
/// command did to it.
#[derive(Serialize)]
struct Kept<'a> {
    #[serde(flatten)]
    list: &'a KeepList,
    added: &'a [PathBuf],
    removed: &'a [PathBuf],
    /// Paths given that changed nothing: already listed, or not on the list.
    unchanged: &'a [PathBuf],
}

fn run_keep(mode: Mode, action: Option<KeepAction>) -> Result<()> {
    let env = Env::from_system()?;
    let mut list = KeepList::load(&env)?;
    let here = std::env::current_dir()?;
    let (mut added, mut removed, mut unchanged) = (Vec::new(), Vec::new(), Vec::new());
    match action {
        None => {}
        Some(KeepAction::Add { paths }) => {
            for path in paths {
                let (stored, new) = list.add(&path, &here)?;
                if new { &mut added } else { &mut unchanged }.push(stored);
            }
        }
        Some(KeepAction::Remove { paths }) => {
            for path in paths {
                match list.remove(&path, &here)? {
                    Some(stored) => removed.push(stored),
                    None => unchanged.push(here.join(path)),
                }
            }
        }
    }
    if !added.is_empty() || !removed.is_empty() {
        list.save()?;
    }
    emit(
        mode,
        &Kept {
            list: &list,
            added: &added,
            removed: &removed,
            unchanged: &unchanged,
        },
        || {
            plain::clean::render_keep(
                &plain::clean::KeepReport {
                    paths: &list.paths,
                    added: &added,
                    removed: &removed,
                    unchanged: &unchanged,
                    home: env.home(),
                },
                Style::detect(),
            )
        },
    )
}

/// `dkit` with no command: a menu for a person at a terminal. Anything else
/// gets the help text and a failing exit code, since a script that runs a
/// bare `dkit` has made a mistake and should not be left waiting on a menu.
///
/// Whatever is chosen leads back to the menu when it ends, until the person
/// quits from the menu itself.
fn run_menu(mode: Mode) -> Result<()> {
    use clap::CommandFactory;
    if !mode.interactive {
        Cli::command().print_help()?;
        std::process::exit(2);
    }
    let env = Env::from_system()?;
    let here = std::env::current_dir()?;
    tui::opened_from_menu();
    let mut last = None;
    loop {
        // Read again each time round: a clean changes the free space.
        let disk = status::disk_for(env.home()).ok().flatten();
        let Some(word) = tui::home::run(env.home().to_path_buf(), here.clone(), disk, last)? else {
            return Ok(());
        };
        last = Some(word);
        // Parsed like typed input, so the menu and the command line cannot drift.
        let Some(command) = Cli::parse_from(["dkit", word]).command else {
            continue;
        };
        // A full-screen view leaves nothing behind to read, so the menu can
        // follow at once. Anything printed has to be read first.
        let report = !matches!(command, Command::Status { .. } | Command::Analyze { .. });
        match run_command(mode, command) {
            Ok(()) if !report => continue,
            Ok(()) => {}
            Err(err) if err.is::<Cancelled>() => continue,
            // A command that fails should not take the menu down with it.
            Err(err) => eprintln!("error: {err:#}"),
        }
        if !tui::back_to_menu()? {
            return Ok(());
        }
    }
}

/// Prints `value` as JSON, or the text from `render`.
fn emit<T: Serialize>(mode: Mode, value: &T, render: impl FnOnce() -> String) -> Result<()> {
    if mode.json {
        println!("{}", serde_json::to_string_pretty(value)?);
    } else {
        print!("{}", render());
    }
    Ok(())
}

/// JSON shape for `clean --dry-run`: the plan, marked so a reader cannot
/// mistake it for a record of files that were removed.
#[derive(Serialize)]
struct DryRun<'a> {
    dry_run: bool,
    #[serde(flatten)]
    plan: &'a clean::Plan,
}

/// JSON shape for a clean that was carried out.
#[derive(Serialize)]
struct Cleaned<'a> {
    dry_run: bool,
    #[serde(flatten)]
    outcome: &'a held::Outcome,
    /// True when nothing is being held, so the run cannot be undone.
    released: bool,
    /// Older runs released along the way because their undo period had ended.
    expired: &'a [Released],
}

fn run_clean(mode: Mode, args: CleanArgs) -> Result<()> {
    let rules = clean::rules::builtin();
    if args.rules {
        return emit(mode, &rules, || {
            plain::clean::render_rules(&rules, Style::detect())
        });
    }

    let env = Env::from_system()?;
    let keep = KeepList::load(&env)?;
    let env = env.with_keep(keep.paths);
    let options = clean::Options {
        include: args.include,
        skip: args.skip,
        selected_only: false,
    };
    // Free space is a nicety; every report is still useful without it.
    let disk = || status::disk_for(env.home()).ok().flatten();

    if args.dry_run {
        let started = Instant::now();
        let plan = scan(mode, &rules, &env, &options)?;
        let disk = disk();
        return emit(
            mode,
            &DryRun {
                dry_run: true,
                plan: &plan,
            },
            || {
                let context = plain::clean::Context {
                    home: env.home(),
                    all: args.all,
                    elapsed: Some(started.elapsed()),
                    disk: disk.as_ref(),
                };
                plain::clean::render(&plan, &context, Style::detect())
            },
        );
    }

    let (targets, hold) = if args.yes {
        (
            scan(mode, &rules, &env, &options)?.selected_targets(),
            hold_from(args.release, args.hold),
        )
    } else if mode.interactive {
        match tui::clean::run(rules.clone(), env.clone(), options, disk())? {
            Some(choice) => (choice.targets, choice.hold),
            None => return Err(Cancelled.into()),
        }
    } else {
        anyhow::bail!(
            "cleaning moves files, so it needs a go-ahead when no one is at the terminal. \
             Preview with `dkit clean --dry-run`, then run `dkit clean --yes`. Nothing was changed."
        );
    };

    let labels: Vec<(&str, &str)> = rules
        .iter()
        .map(|rule| (rule.id.as_str(), rule.name.as_str()))
        .collect();
    carry_out(
        mode,
        &env,
        &targets,
        hold,
        plain::runs::CLEAN,
        &labels,
        clean::execute,
    )
}

/// What `clean::execute` and `purge::execute` have in common.
type Execute =
    fn(&[held::Target], &Env, &Store, Hold, SystemTime) -> deskit_core::Result<held::Outcome>;

/// Moves `targets` with `execute` and reports what happened. Shared by every
/// command that takes files away, so they all record, hold and report alike.
fn carry_out(
    mode: Mode,
    env: &Env,
    targets: &[held::Target],
    hold: Hold,
    wording: plain::runs::Wording,
    labels: &[(&str, &str)],
    execute: Execute,
) -> Result<()> {
    let store = Store::for_env(env);
    let now = SystemTime::now();
    // Earlier runs whose undo period is over give their space back now.
    let expired = store.release_older_than(HOLD_PERIOD, now)?;
    let outcome = execute(targets, env, &store, hold, now)?;
    let record = match &outcome.run_id {
        Some(id) => Some(store.load(id)?),
        None => None,
    };
    let disk = status::disk_for(env.home()).ok().flatten();
    emit(
        mode,
        &Cleaned {
            dry_run: false,
            outcome: &outcome,
            released: outcome.moved_count > 0 && outcome.held_count == 0,
            expired: &expired,
        },
        || {
            plain::runs::render_clean(
                &plain::runs::CleanReport {
                    wording,
                    outcome: &outcome,
                    run: record.as_ref(),
                    expired: &expired,
                    labels,
                    home: env.home(),
                    disk: disk.as_ref(),
                },
                Style::detect(),
            )
        },
    )
}

/// The hold policy asked for on the command line.
fn hold_from(release: bool, hold: bool) -> Hold {
    match (release, hold) {
        (true, _) => Hold::Nothing,
        (_, true) => Hold::Everything,
        _ => Hold::Costly,
    }
}

/// JSON shape for `purge --dry-run`, marked like a clean preview.
#[derive(Serialize)]
struct PurgeDryRun<'a> {
    dry_run: bool,
    #[serde(flatten)]
    plan: &'a purge::Plan,
}

fn run_purge(mode: Mode, args: PurgeArgs) -> Result<()> {
    if args.kinds {
        return emit(mode, &purge::KINDS, || {
            plain::purge::render_kinds(purge::KINDS, Style::detect())
        });
    }

    let env = Env::from_system()?;
    let keep = KeepList::load(&env)?;
    let env = env.with_keep(keep.paths);
    let roots = if args.paths.is_empty() {
        vec![std::env::current_dir()?]
    } else {
        args.paths
    };
    let options = purge::Options {
        min_idle_days: args.min_age,
        ..purge::Options::default()
    };
    let disk = || status::disk_for(env.home()).ok().flatten();

    if args.dry_run {
        let started = Instant::now();
        let plan = scan_projects(mode, &roots, &env, &options)?;
        let disk = disk();
        return emit(
            mode,
            &PurgeDryRun {
                dry_run: true,
                plan: &plan,
            },
            || {
                let context = plain::purge::Context {
                    home: env.home(),
                    all: args.all,
                    elapsed: Some(started.elapsed()),
                    disk: disk.as_ref(),
                };
                plain::purge::render(&plan, &context, Style::detect())
            },
        );
    }

    let (targets, hold) = if args.yes {
        (
            scan_projects(mode, &roots, &env, &options)?.selected_targets(),
            hold_from(args.release, args.hold),
        )
    } else if mode.interactive {
        match tui::clean::run_purge(roots, env.clone(), options, disk())? {
            Some(choice) => (choice.targets, choice.hold),
            None => return Err(Cancelled.into()),
        }
    } else {
        anyhow::bail!(
            "purging moves folders, so it needs a go-ahead when no one is at the terminal. \
             Preview with `dkit purge --dry-run`, then run `dkit purge --yes`. Nothing was changed."
        );
    };

    let labels: Vec<(&str, &str)> = purge::KINDS.iter().map(|k| (k.id, k.name)).collect();
    carry_out(
        mode,
        &env,
        &targets,
        hold,
        plain::runs::PURGE,
        &labels,
        purge::execute,
    )
}

/// JSON shape for `installers --dry-run`, marked like a clean preview.
#[derive(Serialize)]
struct InstallersDryRun<'a> {
    dry_run: bool,
    #[serde(flatten)]
    plan: &'a installers::Plan,
}

fn run_installers(mode: Mode, args: InstallersArgs) -> Result<()> {
    if args.kinds {
        return emit(mode, &installers::KINDS, || {
            plain::installers::render_kinds(installers::KINDS, Style::detect())
        });
    }

    let env = Env::from_system()?;
    let keep = KeepList::load(&env)?;
    let env = env.with_keep(keep.paths);
    let options = installers::Options {
        min_age_days: args.min_age,
    };

    if args.dry_run {
        let started = Instant::now();
        let plan = installers::plan(&env, &options, SystemTime::now());
        return emit(
            mode,
            &InstallersDryRun {
                dry_run: true,
                plan: &plan,
            },
            || {
                let context = plain::installers::Context {
                    home: env.home(),
                    all: args.all,
                    elapsed: Some(started.elapsed()),
                };
                plain::installers::render(&plan, &context, Style::detect())
            },
        );
    }

    let targets = if args.yes {
        installers::plan(&env, &options, SystemTime::now()).selected_targets()
    } else if mode.interactive {
        let disk = status::disk_for(env.home()).ok().flatten();
        match tui::clean::run_installers(env.clone(), options, disk)? {
            // Whatever the review says about holding, everything is held.
            Some(choice) => choice.targets,
            None => return Err(Cancelled.into()),
        }
    } else {
        anyhow::bail!(
            "removing installers moves files, so it needs a go-ahead when no one is at the \
             terminal. Preview with `dkit installers --dry-run`, then run \
             `dkit installers --yes`. Nothing was changed."
        );
    };

    let labels: Vec<(&str, &str)> = installers::KINDS.iter().map(|k| (k.id, k.name)).collect();
    carry_out(
        mode,
        &env,
        &targets,
        Hold::Everything,
        plain::runs::INSTALLERS,
        &labels,
        // There is no hold policy to pass on: installers are always held.
        |targets, env, store, _, now| installers::execute(targets, env, store, now),
    )
}

/// Finds build folders, saying where the search is on stderr when a person
/// is there to read it.
fn scan_projects(
    mode: Mode,
    roots: &[PathBuf],
    env: &Env,
    options: &purge::Options,
) -> Result<purge::Plan> {
    let narrate = !mode.json && std::io::stderr().is_terminal();
    let mut last = Instant::now();
    let plan = purge::plan_with_progress(roots, env, options, SystemTime::now(), &mut |dir| {
        // A scan visits thousands of folders; naming each would only flicker.
        if narrate && last.elapsed().as_millis() >= 80 {
            last = Instant::now();
            let shown = plain::squeeze(&plain::tilde(dir, env.home()), 60);
            eprint!("\r\x1b[2K  Scanning {shown}…");
        }
    });
    if narrate {
        eprint!("\r\x1b[2K");
    }
    Ok(plan?)
}

/// Builds the plan, saying what is being scanned on stderr (so it never
/// mixes with the report) when a person is there to read it.
fn scan(
    mode: Mode,
    rules: &[clean::Rule],
    env: &Env,
    options: &clean::Options,
) -> Result<clean::Plan> {
    let narrate = !mode.json && std::io::stderr().is_terminal();
    let plan = clean::plan_with_progress(rules, env, options, SystemTime::now(), &mut |rule| {
        if narrate {
            eprint!("\r\x1b[2K  Scanning {}…", rule.name);
        }
    });
    if narrate {
        eprint!("\r\x1b[2K");
    }
    Ok(plan?)
}

fn run_release(mode: Mode, run: Option<String>, yes: bool) -> Result<()> {
    let env = Env::from_system()?;
    let store = Store::for_env(&env);
    let ids: Vec<String> = match run {
        // Loading first turns a mistyped id into a clear error before asking.
        Some(id) => vec![store.load(&id)?.id],
        None => store
            .history()?
            .into_iter()
            .filter(|r| r.state == held::RunState::Held)
            .map(|r| r.id)
            .collect(),
    };
    let held: u64 = ids
        .iter()
        .filter_map(|id| store.load(id).ok())
        .map(|r| r.held_bytes())
        .sum();

    if !ids.is_empty() && !yes {
        if !mode.interactive {
            anyhow::bail!(
                "releasing deletes held files for good, so it needs `--yes` when no one is at the \
                 terminal. Nothing was changed."
            );
        }
        print!(
            "  Delete {} held by {}? This cannot be undone. [y/N] ",
            format::bytes(held),
            plain::plural(ids.len() as u64, "run", "runs")
        );
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
            println!("  Nothing was changed.");
            return Ok(());
        }
    }

    let released = ids
        .iter()
        .map(|id| store.release(id))
        .collect::<deskit_core::Result<Vec<Released>>>()?;
    emit(mode, &released, || {
        plain::runs::render_released(&released, Style::detect())
    })
}
