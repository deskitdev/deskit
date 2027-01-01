mod debug;
mod mcp;
mod plain;
mod tui;

use std::io::{IsTerminal, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use clap::builder::TypedValueParser;
use clap::builder::styling::{AnsiColor, Style as HelpStyle, Styles};
use clap::{CommandFactory, Parser, Subcommand};
use deskit_core::held::{self, HOLD_PERIOD, Hold, KeepList, Released, Store};
use deskit_core::install::{Install, Origin};
use deskit_core::{
    Env, analyze, clean, doctor, format, installers, purge, remove, status, uninstall, update,
};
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

    /// Say what was looked at and why each thing was taken or left, for a
    /// bug report. Goes to stderr, or to a file while a full-screen view
    /// is open. The log names files and folders and stays on this machine.
    #[arg(long, global = true)]
    debug: bool,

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
    /// piped, or with --plain or --json. Battery, temperatures and disk
    /// activity are shown where the system reports them.
    Status {
        /// Number of processes to list in the plain and JSON output.
        #[arg(long, default_value_t = 5)]
        top: usize,
        /// With --json, keep going: print one JSON object per line, every
        /// --interval seconds, until interrupted.
        #[arg(long)]
        watch: bool,
        /// With --watch, the seconds between lines. At least 0.2.
        #[arg(
            long,
            value_name = "SECONDS",
            requires = "watch",
            default_value_t = status::WATCH_INTERVAL.as_secs_f64()
        )]
        interval: f64,
        /// With --watch, stop after this many lines.
        #[arg(
            long,
            value_name = "N",
            requires = "watch",
            value_parser = clap::value_parser!(u64).range(1..)
        )]
        count: Option<u64>,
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
    /// when piped, or with --plain or --json. Entries that `dkit clean` or
    /// `dkit purge` covers are marked; their previews say what would go.
    #[command(visible_alias = "analyse")]
    Analyze {
        /// Directory to scan. Defaults to the current directory.
        #[arg(value_parser = typed_path())]
        path: Option<PathBuf>,
        /// Number of entries to list in the plain output.
        #[arg(long, default_value_t = 15)]
        limit: usize,
        /// Number of largest files to list.
        #[arg(long, default_value_t = 10)]
        top_files: usize,
        /// Count everything again: no saved result from the last 10 minutes,
        /// and no quick rescan of only the folders that changed since the
        /// last full count.
        #[arg(long)]
        fresh: bool,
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
    /// Looks under the given folders for folders such as node_modules,
    /// target and .venv that a tool can make again. With no folder given
    /// it looks in the ones saved with `dkit purge folders`, or in the
    /// current folder when none are saved. They are moved aside, not deleted: `dkit undo` puts them back
    /// for 7 days. In a terminal this opens a list to review first.
    #[command(args_conflicts_with_subcommands = true)]
    Purge(PurgeArgs),
    /// Remove an app together with what it left behind (macOS).
    ///
    /// The app and its settings and data are moved aside, not deleted:
    /// `dkit undo` puts them back for 7 days. In a terminal this opens a
    /// list to choose from, then a list to review. Several apps can be
    /// named: all of them are removed in one run, or none is.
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
        #[arg(value_name = "PATH", value_parser = typed_path())]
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
    /// Update dkit to the latest release.
    ///
    /// Downloads the release for this machine, checks it against its
    /// published checksum, and replaces this program with it. This is the
    /// only command that uses the network, and only when you run it. A copy
    /// installed with Homebrew or cargo is left to them: you are shown the
    /// command to run instead.
    Update(UpdateArgs),
    /// Remove Deskit itself: the files it keeps, and the dkit program.
    ///
    /// Shows what would be deleted and asks first. That is the held files
    /// and history, your keep list, any debug log, and the dkit program
    /// when the install script put it there. Held files are deleted for
    /// good, so put back what you still want with `dkit undo` first. A copy
    /// installed with Homebrew or cargo keeps its program: you are shown
    /// the command that removes it.
    Remove(RemoveArgs),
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
        #[arg(required = true, value_name = "PATH", value_parser = typed_path())]
        paths: Vec<PathBuf>,
    },
    /// Allow these to be cleaned again.
    Remove {
        #[arg(required = true, value_name = "PATH", value_parser = typed_path())]
        paths: Vec<PathBuf>,
    },
}

#[derive(clap::Args)]
struct UpdateArgs {
    /// Only say whether a newer release exists. Changes nothing.
    #[arg(long, conflicts_with_all = ["yes", "force"])]
    check: bool,
    /// Update without asking. Needed when not in a terminal.
    #[arg(long, short)]
    yes: bool,
    /// Install the release even when it is not newer than this program.
    #[arg(long)]
    force: bool,
}

#[derive(clap::Args)]
struct RemoveArgs {
    /// Show what would be deleted without changing anything.
    #[arg(long, conflicts_with = "yes")]
    dry_run: bool,
    /// Remove without asking. Needed when not in a terminal.
    #[arg(long, short)]
    yes: bool,
}

#[derive(clap::Args)]
struct UninstallArgs {
    /// The apps: each by its name, its bundle identifier or its path.
    #[arg(value_name = "APP")]
    apps: Vec<String>,
    /// List the apps Deskit can see, and which it can remove.
    #[arg(long, conflicts_with_all = ["apps", "dry_run", "yes"])]
    list: bool,
    /// Show what would be removed without changing anything.
    #[arg(long, requires = "apps", conflicts_with_all = ["yes", "release", "hold"])]
    dry_run: bool,
    /// Uninstall without the review screen. Needed when not in a terminal.
    #[arg(long, short, requires = "apps")]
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
    #[arg(long)]
    all: bool,
    /// List the kinds of installer Deskit recognises, then exit.
    #[arg(long)]
    kinds: bool,
}

#[derive(Subcommand)]
enum PurgeAction {
    /// Show or change the folders purge looks in when none is named.
    ///
    /// Save the folders you keep projects in once, and `dkit purge` on its
    /// own looks in all of them, wherever you run it. A saved folder is
    /// only a place to start looking: what purge may take is decided the
    /// same way as when you name the folder yourself.
    Folders {
        #[command(subcommand)]
        action: Option<FoldersAction>,
    },
}

#[derive(Subcommand)]
enum FoldersAction {
    /// Look in these folders from now on.
    Add {
        #[arg(required = true, value_name = "PATH", value_parser = typed_path())]
        paths: Vec<PathBuf>,
    },
    /// Stop looking in these folders.
    Remove {
        #[arg(required = true, value_name = "PATH", value_parser = typed_path())]
        paths: Vec<PathBuf>,
    },
}

#[derive(clap::Args)]
struct PurgeArgs {
    #[command(subcommand)]
    action: Option<PurgeAction>,
    /// Folders to look in. Defaults to the folders saved with
    /// `dkit purge folders`, or the current folder when none are saved.
    #[arg(value_name = "PATH", value_parser = typed_path())]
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
    #[arg(long)]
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
    #[arg(long)]
    all: bool,
    /// With --dry-run, also measure the rules that are not included, to
    /// show their sizes. Large package caches can make this take minutes.
    #[arg(long)]
    sizes: bool,
    /// List the cleanup rules and what they cover, then exit.
    #[arg(long)]
    rules: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Some((name, option)) = cli.command.as_ref().and_then(Command::preview_option_alone) {
        let mut command = Cli::command();
        command.build();
        let message = format!(
            "{option} changes only what a preview lists, so it needs --dry-run. \
             Preview with `dkit {name} --dry-run {option}`, or leave {option} out."
        );
        if let Some(sub) = command.find_subcommand_mut(name) {
            sub.error(clap::error::ErrorKind::MissingRequiredArgument, message)
                .exit();
        }
    }
    let json = cli.json;
    // Agents, scripts and pipes get plain output; only a person at a terminal
    // gets the interactive view.
    let mode = Mode {
        json: cli.json,
        interactive: !cli.json && !cli.plain && std::io::stdout().is_terminal(),
    };
    let failed = |err: anyhow::Error| {
        if json {
            eprintln!("{}", serde_json::json!({ "error": format!("{err:#}") }));
        } else {
            eprintln!("error: {err:#}");
        }
        ExitCode::FAILURE
    };
    let log_file = match start_debug(&cli, mode) {
        Ok(file) => file,
        Err(err) => return failed(err),
    };
    let code = match run(cli, mode) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) if err.is::<Cancelled>() => {
            println!("{err}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            log::debug!("failed: {err:#}");
            failed(err)
        }
    };
    // Said last, once any full-screen view has given the terminal back.
    if let Some(file) = log_file {
        eprintln!("Debug log: {}", file.display());
    }
    code
}

/// Starts the `--debug` log when it was asked for. Returns the file it goes
/// to when that is not stderr.
fn start_debug(cli: &Cli, mode: Mode) -> Result<Option<PathBuf>> {
    if !cli.debug {
        return Ok(None);
    }
    // Stderr would be drawn over a full-screen view, so the log of a run
    // that opens one goes to a file in Deskit's own folder instead.
    let screen = mode.interactive && cli.command.as_ref().is_none_or(Command::opens_screen);
    let file = if screen {
        Some(Env::from_system()?.debug_log())
    } else {
        None
    };
    debug::start(file.as_deref())?;
    log::debug!(
        "dkit {} on {} {}, arguments {:?}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::env::args().skip(1).collect::<Vec<_>>()
    );
    Ok(file)
}

impl Command {
    /// The command's name and an option given that only changes what its
    /// preview lists, when `--dry-run` was not given. Checked here rather
    /// than with clap's `requires`: clap waives a requirement when anything
    /// given conflicts with what is required, and `--yes` conflicts with
    /// `--dry-run`, so `--yes --all` was taken and `--all` ignored. Declaring
    /// a conflict with `--yes` instead waives `--release`'s need of `--yes`.
    fn preview_option_alone(&self) -> Option<(&'static str, &'static str)> {
        let (name, dry_run, options) = match self {
            Command::Clean(args) => (
                "clean",
                args.dry_run,
                vec![("--all", args.all), ("--sizes", args.sizes)],
            ),
            Command::Purge(args) => ("purge", args.dry_run, vec![("--all", args.all)]),
            Command::Installers(args) => ("installers", args.dry_run, vec![("--all", args.all)]),
            _ => return None,
        };
        if dry_run {
            return None;
        }
        let (option, _) = options.into_iter().find(|&(_, given)| given)?;
        Some((name, option))
    }

    /// Whether this command, typed at a terminal, takes the terminal over
    /// with a full-screen view. The ones that print a report do not.
    fn opens_screen(&self) -> bool {
        match self {
            Command::Status { watch, .. } => !watch,
            Command::Analyze { .. } => true,
            Command::Clean(args) => !(args.dry_run || args.yes || args.rules),
            Command::Purge(args) => {
                args.action.is_none() && !(args.dry_run || args.yes || args.kinds)
            }
            Command::Installers(args) => !(args.dry_run || args.yes || args.kinds),
            Command::Uninstall(args) => !(args.list || args.dry_run || args.yes),
            _ => false,
        }
    }
}

/// Reads a path argument. Unix shells put the home folder in place of a
/// leading `~` themselves; `cmd` and Windows PowerShell hand it over as
/// typed, while `dkit` shows paths and examples that start with it on every
/// system.
fn typed_path() -> impl TypedValueParser<Value = PathBuf> {
    clap::builder::PathBufValueParser::new().map(|path| {
        if !cfg!(windows) || !path.starts_with("~") {
            return path;
        }
        match Env::from_system() {
            Ok(env) => in_home(&path, env.home()),
            Err(_) => path,
        }
    })
}

/// `~` or `~/x` as a path in `home`; anything else, `./~` included, as it is.
fn in_home(path: &Path, home: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        // Name by name, so the separators come out as the system writes them.
        Ok(rest) => rest
            .components()
            .fold(home.to_path_buf(), |full, name| full.join(name)),
        Err(_) => path.to_path_buf(),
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

fn run(cli: Cli, mode: Mode) -> Result<()> {
    match cli.command {
        Some(command) => run_command(mode, command),
        None => run_menu(mode),
    }
}

fn run_command(mode: Mode, command: Command) -> Result<()> {
    match command {
        Command::Status {
            top,
            watch: true,
            interval,
            count,
        } => watch_status(mode, top, interval, count),
        Command::Status { .. } if mode.interactive => tui::status::run(),
        Command::Status { top, .. } => {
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
            fresh,
        } => {
            let root = path.unwrap_or_else(|| PathBuf::from("."));
            let options = analyze::Options { top_files };
            let now = SystemTime::now();
            // A saved result from the last few minutes answers at once, and a
            // repeat within a day reads again only the folders that changed
            // (see `analyze::scan_or_saved`). A machine with no home folder has nowhere
            // to keep one, nor to resolve the rules against: it gets a scan,
            // and the sizes without the marks.
            let scanned = match Env::from_system() {
                Ok(env) => {
                    let mut scanned = analyze::scan_or_saved(&env, &root, &options, fresh, now)?;
                    // Marked every time: the rules may have changed since.
                    analyze::Marker::new(&env).mark(&mut scanned.report);
                    scanned
                }
                Err(_) => analyze::Scanned {
                    report: analyze::scan(&root, &options)?,
                    from_saved: false,
                    scanned_unix: now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
                    rescan: None,
                },
            };
            // A saved result says how old it is; a quick rescan, what it read
            // again and what the rest is from.
            let made = plain::analyze::Made::of(&scanned, now);
            // JSON consumers get every entry; --limit only trims the text view.
            emit(mode, &scanned, || {
                plain::analyze::render(&scanned.report, limit, made, Style::detect())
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
        Command::Update(args) => run_update(mode, args),
        Command::Remove(args) => run_remove(mode, args),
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

/// `dkit status --json --watch`: one snapshot per line until interrupted,
/// until `count` lines have gone out, or until whoever was reading stops.
fn watch_status(mode: Mode, top: usize, interval: f64, count: Option<u64>) -> Result<()> {
    // Repeating the text report would only scroll the terminal, where the
    // dashboard already updates in place, and a program cannot read it.
    if !mode.json {
        anyhow::bail!(
            "--watch prints one JSON object per line, so it needs --json. For a live view in \
             a terminal, run `dkit status` on its own."
        );
    }
    let interval = status::watch_interval(interval)?;
    let mut stdout = std::io::stdout().lock();
    let mut written = 0u64;
    let mut failed = None;
    status::watch(top, interval, &mut |snap| {
        // One line each and sent at once, so a reader sees every sample
        // when it is taken and not when a buffer happens to fill.
        let sent = serde_json::to_writer(&mut stdout, snap)
            .map_err(std::io::Error::from)
            .and_then(|()| stdout.write_all(b"\n"))
            .and_then(|()| stdout.flush());
        written += 1;
        match sent {
            Ok(()) if count.is_some_and(|count| written >= count) => ControlFlow::Break(()),
            Ok(()) => ControlFlow::Continue(()),
            Err(error) => {
                failed = Some(error);
                ControlFlow::Break(())
            }
        }
    })?;
    match failed {
        // The reader went away, as `head` does once it has enough. That is
        // how a stream like this normally ends, not a failure.
        Some(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Some(error) => Err(error.into()),
        None => Ok(()),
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

/// Where the running program is and how it got there.
fn this_install(env: &Env) -> Result<Install> {
    let exe = std::env::current_exe()?;
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    Ok(Install::locate(&exe, env.home(), cargo_home.as_deref())?)
}

/// Asks a yes-or-no question on the terminal. Only an explicit yes counts
/// unless `default_yes`, where a bare return does too.
fn confirm(question: &str, default_yes: bool) -> Result<bool> {
    let choices = if default_yes { "[Y/n]" } else { "[y/N]" };
    print!("  {question} {choices} ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(match answer.trim().to_lowercase().as_str() {
        "y" | "yes" => true,
        "" => default_yes,
        _ => false,
    })
}

fn run_update(mode: Mode, args: UpdateArgs) -> Result<()> {
    let env = Env::from_system()?;
    let install = this_install(&env)?;
    let current = env!("CARGO_PKG_VERSION");
    let report = |state, latest: Option<&str>| {
        let report = update::Report {
            current: current.to_string(),
            latest: latest.map(str::to_string),
            state,
            command: install.update_command(),
            install: install.clone(),
        };
        emit(mode, &report, || {
            plain::update::render(&report, env.home(), Style::detect())
        })
    };

    // A copy something else manages is told how, without using the network.
    if install.origin != Origin::Standalone {
        return report(update::State::Managed, None);
    }
    if !args.check {
        if !args.yes && !mode.interactive {
            anyhow::bail!(
                "updating replaces the dkit program, so it needs a go-ahead when no one is at \
                 the terminal. See what is available with `dkit update --check`, then run \
                 `dkit update --yes`. Nothing was changed."
            );
        }
        update::writable(&install.path)?;
    }

    // The same two settings the install script reads.
    let setting = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let source = update::Source {
        base: setting("DESKIT_DOWNLOAD_BASE"),
        version: setting("DESKIT_VERSION"),
    };
    // Only a version file is read here. The release itself is downloaded
    // after the go-ahead, so a check runs nothing that came from outside.
    let latest = update::latest(&source)?;
    let latest = latest.as_str();

    use std::cmp::Ordering;
    let state = match update::compare(latest, current) {
        Some(Ordering::Greater) => update::State::Available,
        Some(Ordering::Less) => update::State::Ahead,
        Some(Ordering::Equal) => update::State::UpToDate,
        // Not a version this can order: the same, or something else.
        None if latest == current => update::State::UpToDate,
        None => update::State::Available,
    };
    if args.check || (state != update::State::Available && !args.force) {
        return report(state, Some(latest));
    }
    if !args.yes {
        let question = if latest == current {
            format!("Install dkit {latest} again?")
        } else {
            format!("Replace dkit {current} with {latest}?")
        };
        if !confirm(&question, true)? {
            return Err(Cancelled.into());
        }
    }

    let narrate = !mode.json && std::io::stderr().is_terminal() && plain::escapes_work();
    let fetched = update::fetch(&source, &mut |step| {
        if narrate {
            eprint!("\r\x1b[2K  {step}…");
        }
    });
    if narrate {
        eprint!("\r\x1b[2K");
    }
    let fetched = fetched?;
    if fetched.version != latest {
        anyhow::bail!(
            "the release says it is dkit {latest}, but the program in it says {}. Nothing was \
             changed.",
            fetched.version
        );
    }
    update::replace(&fetched, &install.path)?;
    report(update::State::Updated, Some(latest))
}

/// JSON shape for `remove --dry-run`, marked like every other preview.
#[derive(Serialize)]
struct RemoveDryRun<'a> {
    dry_run: bool,
    #[serde(flatten)]
    plan: &'a remove::Plan,
}

/// JSON shape for a removal that was carried out.
#[derive(Serialize)]
struct Removed<'a> {
    dry_run: bool,
    #[serde(flatten)]
    outcome: &'a remove::Outcome,
}

fn run_remove(mode: Mode, args: RemoveArgs) -> Result<()> {
    let env = Env::from_system()?;
    let exe = std::env::current_exe()?;
    let install = this_install(&env)?;
    let plan = remove::plan(&env, &install, &exe)?;
    let preview = |asking: bool| plain::remove::render(&plan, env.home(), asking, Style::detect());

    let nothing = plan.items.is_empty() && !plan.program.delete;
    if args.dry_run || nothing {
        return emit(
            mode,
            &RemoveDryRun {
                dry_run: true,
                plan: &plan,
            },
            || preview(false),
        );
    }
    if !args.yes {
        if !mode.interactive {
            anyhow::bail!(
                "removing Deskit deletes its files for good, held files included, so it needs \
                 a go-ahead when no one is at the terminal. Preview with \
                 `dkit remove --dry-run`, then run `dkit remove --yes`. Nothing was changed."
            );
        }
        print!("{}", preview(true));
        println!();
        if !confirm("Delete these? This cannot be undone.", false)? {
            return Err(Cancelled.into());
        }
    }

    let outcome = remove::execute(&env, &install, &exe)?;
    emit(
        mode,
        &Removed {
            dry_run: false,
            outcome: &outcome,
        },
        || plain::remove::render_done(&outcome, env.home(), Style::detect()),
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

    // Every app named is found before anything else happens, so a name that
    // is wrong stops the command while nothing has changed.
    let chosen = if !args.apps.is_empty() {
        uninstall::find_all(&args.apps, &apps)?
    } else if !args.list && mode.interactive {
        // No app named: a person chooses; anything else gets the list.
        let picked = tui::apps::run(apps.clone())?;
        if picked.is_empty() {
            return Err(Cancelled.into());
        }
        picked
    } else {
        return emit(mode, &apps, || {
            plain::uninstall::render_apps(&apps, Style::detect())
        });
    };
    let several = uninstall::plan_several(&chosen, &apps, &env);

    if args.dry_run {
        /// One app keeps the shape it has always had; several are listed
        /// under `apps` with their total.
        #[derive(Serialize)]
        struct Preview<'a, T: Serialize> {
            dry_run: bool,
            #[serde(flatten)]
            plan: &'a T,
        }
        return match several.apps.as_slice() {
            [plan] => emit(
                mode,
                &Preview {
                    dry_run: true,
                    plan,
                },
                || plain::uninstall::render(plan, env.home(), Style::detect()),
            ),
            _ => emit(
                mode,
                &Preview {
                    dry_run: true,
                    plan: &several,
                },
                || plain::uninstall::render_several(&several, env.home(), Style::detect()),
            ),
        };
    }
    // One app that cannot go stops them all: a run that removed some of
    // what was named and not the rest would have to be read closely to know
    // which.
    let blocked = several.blocked();
    if !blocked.is_empty() {
        let reasons: Vec<String> = blocked
            .iter()
            .filter_map(|(app, _)| {
                let reason = plain::uninstall::why_not(app)?;
                Some(format!("{} cannot be removed: it {reason}.", app.name))
            })
            .collect();
        anyhow::bail!("{} Nothing was changed.", reasons.join(" "));
    }

    let (targets, hold) = if args.yes {
        (
            several.selected_targets(),
            hold_from(args.release, args.hold),
        )
    } else if mode.interactive {
        let disk = status::disk_for(env.home()).ok().flatten();
        match tui::clean::run_uninstall(several.apps.clone(), env.home().to_path_buf(), disk)? {
            Some(choice) => (choice.targets, choice.hold),
            None => return Err(Cancelled.into()),
        }
    } else {
        // As it would be typed again: a name with a space needs quotes.
        let names: Vec<String> = chosen
            .iter()
            .map(|app| match app.name.contains(' ') {
                true => format!("\"{}\"", app.name),
                false => app.name.clone(),
            })
            .collect();
        anyhow::bail!(
            "uninstalling moves an app and its data, so it needs a go-ahead when no one is at \
             the terminal. Preview with `dkit uninstall {names} --dry-run`, then run \
             `dkit uninstall {names} --yes`. Nothing was changed.",
            names = names.join(" ")
        );
    };

    let labels: Vec<(&str, &str)> = chosen
        .iter()
        .map(|app| (app.bundle_id.as_str(), app.name.as_str()))
        .collect();
    carry_out(
        mode,
        &env,
        &targets,
        hold,
        Told {
            wording: plain::runs::UNINSTALL,
            labels: &labels,
            roots: None,
        },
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
        // Read each time round too: the list can be changed between visits.
        let saved = purge::SavedFolders::load(&env).map_or(0, |saved| saved.paths.len());
        let menu = tui::home::Menu::new(env.home().to_path_buf(), here.clone(), disk, last)
            .with_saved_folders(saved);
        let Some(word) = tui::home::run(menu)? else {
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
    /// Space clean leaves to other tools. Never part of the plan.
    notes: &'a [clean::notes::Note],
    /// Places still being measured when the plan was ready, left out.
    notes_unfinished: &'a [&'static str],
}

/// How long a preview waits for its notes once its own plan is ready. They
/// run beside the plan, so this matters only when the plan is quicker than
/// they are; on a developer's Mac they take about three seconds in all.
const NOTES_WAIT: Duration = Duration::from_secs(2);

/// JSON shape for a clean that was carried out.
#[derive(Serialize)]
struct Cleaned<'a> {
    dry_run: bool,
    /// The folders that were searched, for a command that searches folders.
    #[serde(skip_serializing_if = "Option::is_none")]
    roots: Option<&'a [PathBuf]>,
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
    // Rules that are not part of the clean are found but not measured unless
    // sizes are asked for: measuring a large package cache nobody included
    // was most of a preview's time. The review screen measures one when it
    // is opened or ticked there, and carries it out only once it has.
    let options = |unselected| clean::Options {
        include: args.include.clone(),
        skip: args.skip.clone(),
        unselected,
    };
    // Free space is a nicety; every report is still useful without it.
    let disk = || status::disk_for(env.home()).ok().flatten();

    if args.dry_run {
        let started = Instant::now();
        let unselected = if args.sizes {
            clean::Unselected::Measure
        } else {
            clean::Unselected::Find
        };
        let notes = clean::notes::start(&env);
        let plan = scan(mode, &rules, &env, &options(unselected))?;
        let notes = notes.wait(NOTES_WAIT);
        let elapsed = started.elapsed();
        let disk = disk();
        return emit(
            mode,
            &DryRun {
                dry_run: true,
                plan: &plan,
                notes: &notes.notes,
                notes_unfinished: &notes.unfinished,
            },
            || {
                let context = plain::clean::Context {
                    home: env.home(),
                    all: args.all,
                    elapsed: Some(elapsed),
                    disk: disk.as_ref(),
                    notes: Some(&notes),
                };
                plain::clean::render(&plan, &context, Style::detect())
            },
        );
    }

    let (targets, hold) = if args.yes {
        (
            scan(mode, &rules, &env, &options(clean::Unselected::Find))?.selected_targets(),
            hold_from(args.release, args.hold),
        )
    } else if mode.interactive {
        let options = options(clean::Unselected::Find);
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
        Told {
            wording: plain::runs::CLEAN,
            labels: &labels,
            roots: None,
        },
        clean::execute,
    )
}

/// What `clean::execute` and `purge::execute` have in common.
type Execute =
    fn(&[held::Target], &Env, &Store, Hold, SystemTime) -> deskit_core::Result<held::Outcome>;

/// What a report of a run needs besides the outcome: the words of the
/// command that made it, and the names behind the ids.
struct Told<'a> {
    wording: plain::runs::Wording,
    labels: &'a [(&'a str, &'a str)],
    /// The folders that were searched, for a command that searches folders.
    roots: Option<&'a [PathBuf]>,
}

/// Moves `targets` with `execute` and reports what happened. Shared by every
/// command that takes files away, so they all record, hold and report alike.
fn carry_out(
    mode: Mode,
    env: &Env,
    targets: &[held::Target],
    hold: Hold,
    told: Told,
    execute: Execute,
) -> Result<()> {
    let Told {
        wording,
        labels,
        roots,
    } = told;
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
            roots,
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
    /// How the folders in `roots` were chosen.
    looked_in: LookedIn,
    /// Saved folders that could not be searched, and why.
    saved_not_searched: &'a [purge::Unusable],
    #[serde(flatten)]
    plan: &'a purge::Plan,
}

/// How a purge came to look where it did.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum LookedIn {
    /// The folders were named on the command line.
    Named,
    /// None were named, so the saved ones were used.
    Saved,
    /// None were named or saved, so the current folder was used.
    Here,
}

/// Where a purge starts looking: the folders named, else the saved ones,
/// else the folder `dkit` was run in, as it was before folders could be
/// saved.
fn purge_roots(
    env: &Env,
    named: Vec<PathBuf>,
) -> Result<(Vec<PathBuf>, LookedIn, Vec<purge::Unusable>)> {
    if !named.is_empty() {
        return Ok((named, LookedIn::Named, Vec::new()));
    }
    let saved = purge::SavedFolders::load(env)?;
    if saved.paths.is_empty() {
        return Ok((vec![std::env::current_dir()?], LookedIn::Here, Vec::new()));
    }
    let (usable, unusable) = saved.usable(env);
    if usable.is_empty() {
        anyhow::bail!(
            "none of your saved folders can be searched ({}). See them with \
             `dkit purge folders`, or name a folder: `dkit purge <path>`. Nothing was changed.",
            unusable[0].reason
        );
    }
    Ok((usable, LookedIn::Saved, unusable))
}

/// JSON shape for `dkit purge folders`: the list as it now stands, and what
/// this command did to it.
#[derive(Serialize)]
struct Folders<'a> {
    #[serde(flatten)]
    list: &'a purge::SavedFolders,
    added: &'a [PathBuf],
    removed: &'a [PathBuf],
    /// Paths given that changed nothing: already saved, or not on the list.
    unchanged: &'a [PathBuf],
    /// Saved folders that cannot be searched right now, and why.
    not_searched: &'a [purge::Unusable],
}

fn run_purge_folders(mode: Mode, action: Option<FoldersAction>) -> Result<()> {
    let env = Env::from_system()?;
    let mut list = purge::SavedFolders::load(&env)?;
    let here = std::env::current_dir()?;
    let (mut added, mut removed, mut unchanged) = (Vec::new(), Vec::new(), Vec::new());
    match action {
        None => {}
        Some(FoldersAction::Add { paths }) => {
            for path in paths {
                let (stored, new) = list.add(&path, &here, &env)?;
                if new { &mut added } else { &mut unchanged }.push(stored);
            }
        }
        Some(FoldersAction::Remove { paths }) => {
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
    let (_, unusable) = list.usable(&env);
    emit(
        mode,
        &Folders {
            list: &list,
            added: &added,
            removed: &removed,
            unchanged: &unchanged,
            not_searched: &unusable,
        },
        || {
            plain::purge::render_folders(
                &plain::purge::FoldersReport {
                    paths: &list.paths,
                    added: &added,
                    removed: &removed,
                    unchanged: &unchanged,
                    unusable: &unusable,
                    home: env.home(),
                },
                Style::detect(),
            )
        },
    )
}

fn run_purge(mode: Mode, args: PurgeArgs) -> Result<()> {
    if let Some(PurgeAction::Folders { action }) = args.action {
        return run_purge_folders(mode, action);
    }
    if args.kinds {
        return emit(mode, &purge::KINDS, || {
            plain::purge::render_kinds(purge::KINDS, Style::detect())
        });
    }

    let env = Env::from_system()?;
    let keep = KeepList::load(&env)?;
    let env = env.with_keep(keep.paths);
    let (roots, looked_in, unusable) = purge_roots(&env, args.paths)?;
    let saved = (looked_in == LookedIn::Saved).then_some(unusable.as_slice());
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
                looked_in,
                saved_not_searched: &unusable,
                plan: &plan,
            },
            || {
                let context = plain::purge::Context {
                    home: env.home(),
                    all: args.all,
                    elapsed: Some(started.elapsed()),
                    disk: disk.as_ref(),
                    saved,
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
        match tui::clean::run_purge(roots.clone(), env.clone(), options, disk())? {
            Some(choice) => (choice.targets, choice.hold),
            None => return Err(Cancelled.into()),
        }
    } else {
        anyhow::bail!(
            "purging moves folders, so it needs a go-ahead when no one is at the terminal. \
             Preview with `dkit purge --dry-run`, then run `dkit purge --yes`. Nothing was changed."
        );
    };

    // Nobody typed these folders, so the report says which were searched.
    let roots: Vec<PathBuf> = roots
        .iter()
        .map(|root| deskit_core::env::real_path(root).unwrap_or_else(|_| root.clone()))
        .collect();
    if let Some(unusable) = saved
        && !mode.json
    {
        println!();
        print!(
            "{}",
            plain::purge::render_saved(&roots, unusable, env.home(), Style::detect())
                .trim_end_matches('\n')
        );
        println!();
    }
    let labels: Vec<(&str, &str)> = purge::KINDS.iter().map(|k| (k.id, k.name)).collect();
    carry_out(
        mode,
        &env,
        &targets,
        hold,
        Told {
            wording: plain::runs::PURGE,
            labels: &labels,
            roots: Some(&roots),
        },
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
        Told {
            wording: plain::runs::INSTALLERS,
            labels: &labels,
            roots: None,
        },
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
    let narrate = !mode.json && std::io::stderr().is_terminal() && plain::escapes_work();
    let mut last = Instant::now();
    let plan = purge::plan_with_steps(roots, env, options, SystemTime::now(), &mut |step| {
        // A scan visits thousands of folders; naming each would only flicker.
        if narrate && last.elapsed().as_millis() >= 80 {
            last = Instant::now();
            match step {
                purge::Step::Searching(dir) => {
                    let shown = plain::squeeze(&plain::tilde(dir, env.home()), 60);
                    eprint!("\r\x1b[2K  Scanning {shown}…");
                }
                purge::Step::Measuring { folders, files } => eprint!(
                    "\r\x1b[2K  Measuring {}: {} read…",
                    plain::plural(folders as u64, "build folder", "build folders"),
                    plain::plural(files, "file", "files")
                ),
            }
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
    let narrate = !mode.json && std::io::stderr().is_terminal() && plain::escapes_work();
    let plan = clean::plan_with_steps(rules, env, options, SystemTime::now(), &mut |step| {
        if narrate {
            match step {
                clean::Step::Rule(rule) => eprint!("\r\x1b[2K  Scanning {}…", rule.name),
                clean::Step::Measuring { items } => eprint!(
                    "\r\x1b[2K  Measuring {}…",
                    plain::plural(items as u64, "item", "items")
                ),
            }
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
        // Runs still holding, and runs with something an earlier release
        // could not delete, which is tried again.
        None => store
            .history()?
            .into_iter()
            .filter(|r| r.state == held::RunState::Held || r.left_count() > 0)
            .map(|r| r.id)
            .collect(),
    };
    let held: u64 = ids
        .iter()
        .filter_map(|id| store.load(id).ok())
        .map(|r| r.held_bytes() + r.left_bytes())
        .sum();

    if !ids.is_empty() && !yes {
        if !mode.interactive {
            anyhow::bail!(
                "releasing deletes held files for good, so it needs `--yes` when no one is at the \
                 terminal. Nothing was changed."
            );
        }
        let question = format!(
            "Delete {} held by {}? This cannot be undone.",
            format::bytes(held),
            plain::plural(ids.len() as u64, "run", "runs")
        );
        if !confirm(&question, false)? {
            println!("  Nothing was changed.");
            return Ok(());
        }
    }

    // One run that cannot be released does not keep the others held.
    let mut released: Vec<Released> = Vec::new();
    let mut stopped = Vec::new();
    for id in &ids {
        match store.release(id) {
            Ok(done) => released.push(done),
            Err(e) if ids.len() == 1 => return Err(e.into()),
            Err(e) => stopped.push(format!("run {id}: {e}")),
        }
    }
    emit(mode, &released, || {
        plain::runs::render_released(&released, env.home(), Style::detect())
    })?;
    if !stopped.is_empty() {
        anyhow::bail!("{}", stopped.join("; "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leading_tilde_is_the_home_folder_and_any_other_is_a_name() {
        let home = Path::new("home").join("sam");
        let read = |typed: &str| in_home(Path::new(typed), &home);
        assert_eq!(read("~"), home);
        assert_eq!(read("~/"), home);
        assert_eq!(read("~/code/web"), home.join("code").join("web"));
        for other in ["~sam/code", "./~", "code/~", "a~", "code"] {
            assert_eq!(read(other), Path::new(other), "{other}");
        }
    }
}
