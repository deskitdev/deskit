use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("path does not exist: {0}")]
    NotFound(PathBuf),

    #[error("not a directory: {0}")]
    NotADirectory(PathBuf),

    #[error("purge only looks inside your home folder, and this is outside it: {0}")]
    OutsideHome(PathBuf),

    #[error(
        "{} is {reason}, so purge leaves it alone: a folder moved out of it would be removed \
         from your other devices too", path.display()
    )]
    CloudSynced { path: PathBuf, reason: String },

    #[error("cannot find your home folder")]
    NoHome,

    #[error("invalid cleanup rules: {0}")]
    InvalidRules(String),

    #[error("no cleanup rule named `{0}`; run `dkit clean --rules` to list them")]
    UnknownRule(String),

    #[error("no clean run named `{0}`; run `dkit history` to list them")]
    UnknownRun(String),

    #[error("nothing to undo: no earlier clean is still being held")]
    NothingToUndo,

    #[error(
        "run `{run}` is not holding anything at {}, so nothing was put back; \
         `dkit history {run}` lists what it holds", path.display()
    )]
    NotHeld { run: String, path: PathBuf },

    #[error("run `{0}` was already {1}, so there is nothing left to act on")]
    RunFinished(String, &'static str),

    #[error("the record of run `{0}` is damaged: {1}")]
    DamagedRecord(String, String),

    #[error(
        "line {line} of your keep list is not a full path, so nothing was changed; \
         fix or remove that line in {}", file.display()
    )]
    InvalidKeepList { file: PathBuf, line: usize },

    #[error(
        "line {line} of your saved purge folders is not a full path, so nothing was changed; \
         fix or remove that line in {}, or name a folder: `dkit purge <path>`", file.display()
    )]
    InvalidSavedFolders { file: PathBuf, line: usize },

    #[error("cannot work out the full path of `{}`; give it without `..`", .0.display())]
    InvalidKeepPath(PathBuf),

    #[error("{0} is only available on macOS so far")]
    NotSupported(&'static str),

    #[error("no app named `{0}`; `dkit uninstall --list` shows the apps Deskit can see")]
    NoSuchApp(String),

    #[error("`{0}` matches more than one app; give the full path of one of: {1}")]
    SeveralApps(String, String),

    /// More than one of the apps named could not be found or told apart.
    #[error("{0}")]
    Apps(String),

    #[error(
        "--interval is a number of seconds from {least} to {most}; anything shorter is too \
         little time to measure CPU load"
    )]
    InvalidInterval { least: f64, most: u64 },

    /// The message says what stopped the update and that nothing changed.
    #[error("{0}")]
    Update(String),

    #[error("scan cancelled")]
    Cancelled,

    #[error("cannot read system information: {0}")]
    System(#[from] sysinfo::Error),

    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

impl Error {
    pub(crate) fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }
}
