//! Where the lines of a `--debug` run go.
//!
//! The engine says what it looked at and why it decided what it did through
//! the standard `log` facade, and never prints. This is the other end: a
//! logger of our own, a few lines long, installed only when `--debug` is
//! given. Without it no logger exists and the level stays off, so every log
//! line in the engine costs one comparison and nothing is formatted.
//!
//! The log goes to stderr, which keeps stdout clean for `--json` and for
//! pipes. A full-screen view owns the terminal, and anything written to
//! stderr would land in the middle of it, so there the log goes to a file
//! in Deskit's own folder and its path is printed when the view closes.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

use anyhow::{Context, Result};
use log::{LevelFilter, Log, Metadata, Record};

struct Logger {
    started: Instant,
    /// `None` writes to stderr.
    file: Option<Mutex<File>>,
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        // Other crates use the same facade. Only our own lines are wanted.
        let target = metadata.target();
        target.starts_with("deskit") || target.starts_with("dkit")
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!(
            "debug {:>8.3}s  {}\n",
            self.started.elapsed().as_secs_f64(),
            record.args()
        );
        // A log that cannot be written must not stop the command it is
        // describing, so a failure here is let go.
        let _ = match &self.file {
            Some(file) => file
                .lock()
                .map(|mut file| file.write_all(line.as_bytes()))
                .unwrap_or(Ok(())),
            None => std::io::stderr().lock().write_all(line.as_bytes()),
        };
    }

    fn flush(&self) {}
}

/// Turns the log on for the rest of the run. With `file` it is written
/// there, replacing the log of the run before; otherwise to stderr.
pub fn start(file: Option<&Path>) -> Result<()> {
    let file = file.map(open).transpose()?;
    let logger = Logger {
        started: Instant::now(),
        file: file.map(Mutex::new),
    };
    // Lives until the program ends, which is what the facade asks for.
    log::set_logger(Box::leak(Box::new(logger)))
        .map_err(|_| anyhow::anyhow!("the debug log was started twice"))?;
    log::set_max_level(LevelFilter::Debug);
    Ok(())
}

fn open(path: &Path) -> Result<File> {
    let cannot = || format!("cannot write the debug log to {}", path.display());
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).with_context(cannot)?;
    }
    let mut options = File::options();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        // The log names files and folders, so only its owner may read it.
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).with_context(cannot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(logger: &Logger, target: &str, text: &str) {
        logger.log(
            &Record::builder()
                .args(format_args!("{text}"))
                .level(log::Level::Debug)
                .target(target)
                .build(),
        );
    }

    #[test]
    fn our_own_lines_go_to_the_file_and_other_crates_lines_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Deskit").join("debug.log");
        // Something from an earlier run is replaced, not added to.
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "an earlier run\n").unwrap();

        let logger = Logger {
            started: Instant::now(),
            file: Some(Mutex::new(open(&path).unwrap())),
        };
        record(
            &logger,
            "deskit_core::clean",
            "clean: rule app-caches is on",
        );
        record(&logger, "dkit", "dkit 0.1.0");
        record(&logger, "mio::poll", "registering event source");
        drop(logger);

        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(
            lines[0].starts_with("debug ") && lines[0].ends_with("s  clean: rule app-caches is on")
        );
        assert!(lines[1].ends_with("dkit 0.1.0"));
        assert!(!text.contains("earlier") && !text.contains("mio"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let fresh = dir.path().join("fresh.log");
            open(&fresh).unwrap();
            assert_eq!(
                fresh.metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn a_log_that_cannot_be_opened_is_an_error_that_names_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("file");
        fs::write(&blocked, "").unwrap();
        // A file stands where the folder would have to be.
        let error = open(&blocked.join("debug.log")).unwrap_err();
        assert!(format!("{error:#}").contains("cannot write the debug log to"));
    }
}
