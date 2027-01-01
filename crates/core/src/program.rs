//! Running one of the system's own tools and reading what it prints.
//!
//! Only ever called with an absolute path, so the answer cannot come from a
//! different program that happens to be earlier on `PATH`.

use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

/// Long enough for a tool on a busy machine, short enough that a stuck one
/// does not leave the person looking at nothing.
pub(crate) const LIMIT: Duration = Duration::from_secs(5);

/// Held while a program is started, and only then. On macOS the standard
/// library makes a child's pipes with `pipe()` and marks them close-on-exec
/// a moment later, so a second child started by another thread in between
/// inherits the write end of the first child's pipe, and the first one's
/// reader then waits until that unrelated child ends (seen: `ioreg`'s output
/// held up a second by `iostat`, started beside it). One start at a time
/// leaves no such moment. Waiting and reading are not held up by it.
static STARTING: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ran {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `program` and waits for it, but never longer than `limit`. The error
/// is a short reason a person can read.
pub(crate) fn run<S: AsRef<OsStr>>(
    program: &str,
    args: &[S],
    dir: Option<&Path>,
    limit: Duration,
) -> Result<Ran, String> {
    let started = Instant::now();
    let ran = run_quietly(program, args, dir, limit);
    log::debug!(
        "ran {program} {} in {} ms: {}",
        args.iter()
            .map(|arg| arg.as_ref().to_string_lossy())
            .collect::<Vec<_>>()
            .join(" "),
        started.elapsed().as_millis(),
        match &ran {
            Ok(ran) if ran.success => "ok",
            Ok(_) => "it reported failure",
            Err(reason) => reason.as_str(),
        }
    );
    ran
}

fn run_quietly<S: AsRef<OsStr>>(
    program: &str,
    args: &[S],
    dir: Option<&Path>,
    limit: Duration,
) -> Result<Ran, String> {
    let name = Path::new(program)
        .file_name()
        .map_or_else(|| program.to_string(), |n| n.to_string_lossy().into_owned());
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    // Started by a program without a console, such as the desktop app, each
    // tool would otherwise open a console window of its own for a moment.
    // Its output is read through the pipes either way.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let spawned = {
        // A thread that panicked while starting a program left nothing
        // half done that matters here, so a poisoned lock still starts.
        let _one_at_a_time = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
        command.spawn()
    };
    let mut child = spawned.map_err(|_| format!("{name} could not be started"))?;

    // Both streams are drained as they fill: a child that prints more than
    // a pipe holds would otherwise wait for a reader that is waiting for it.
    let (sender, receiver) = mpsc::channel();
    let drain = |stream: Option<Box<dyn Read + Send>>, error: bool| {
        let sender = sender.clone();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut stream) = stream {
                let _ = stream.read_to_end(&mut bytes);
            }
            let _ = sender.send((error, bytes));
        });
    };
    drain(child.stdout.take().map(|s| Box::new(s) as _), false);
    drain(child.stderr.take().map(|s| Box::new(s) as _), true);

    let deadline = Instant::now() + limit;
    let stop = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
        format!("{name} did not answer in time")
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    for _ in 0..2 {
        let left = deadline.saturating_duration_since(Instant::now());
        match receiver.recv_timeout(left) {
            Ok((true, bytes)) => stderr = bytes,
            Ok((false, bytes)) => stdout = bytes,
            Err(_) => return Err(stop(&mut child)),
        }
    }
    // Its output is closed, so it is all but gone; this only covers a child
    // that closes its output and then stays.
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1));
            }
            _ => return Err(stop(&mut child)),
        }
    };
    Ok(Ran {
        success: status.success(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_program_is_a_reason_not_a_panic() {
        let none: [&str; 0] = [];
        let error = run("/no/such/folder/sometool", &none, None, LIMIT).unwrap_err();
        assert_eq!(error, "sometool could not be started");
    }

    #[cfg(unix)]
    #[test]
    fn output_is_read_and_a_stuck_program_is_stopped() {
        let ran = run(
            "/bin/sh",
            &["-c", "echo out; echo err >&2; exit 3"],
            None,
            LIMIT,
        )
        .unwrap();
        assert_eq!(
            (ran.success, ran.stdout.as_str(), ran.stderr.as_str()),
            (false, "out\n", "err\n")
        );

        // More than a pipe holds, to show the reader does not wait for exit.
        let big = run(
            "/bin/sh",
            &["-c", "i=0; while [ $i -lt 3000 ]; do echo 0123456789012345678901234567890123456789; i=$((i+1)); done"],
            None,
            LIMIT,
        )
        .unwrap();
        assert_eq!(big.stdout.lines().count(), 3000);

        let started = Instant::now();
        let error = run(
            "/bin/sh",
            &["-c", "exec sleep 30"],
            None,
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert_eq!(error, "sh did not answer in time");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// Slow programs started one by one while quick ones are being started
    /// on other threads, and every quick one read in full while every slow
    /// one is still running. Had a quick one's pipe been inherited by a slow
    /// one, its reader would have waited for the slow one to end. Checked by
    /// order, not by how long anything took: the quick ones are done long
    /// before the first slow one ends.
    #[cfg(unix)]
    #[test]
    fn a_quick_program_is_not_held_up_by_a_slow_one_started_beside_it() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        const SLOW: usize = 24;
        const QUICK: usize = 8;
        const RUNS: usize = 25;
        let begun = AtomicUsize::new(0);
        let slow_ended = AtomicBool::new(false);
        let late = AtomicUsize::new(0);
        let failures = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for slow in 0..SLOW {
                let (begun, slow_ended, failures) = (&begun, &slow_ended, &failures);
                scope.spawn(move || {
                    // Spread over the quick ones' starts, so each slow one
                    // starts while quick ones are starting too.
                    while begun.load(Ordering::SeqCst) < slow * QUICK * RUNS / (2 * SLOW) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    // Far longer than the quick ones take together, even
                    // on a slow machine, and with a limit of its own.
                    let ran = run("/bin/sh", &["-c", "exec sleep 8"], None, 4 * LIMIT);
                    slow_ended.store(true, Ordering::SeqCst);
                    if !ran.is_ok_and(|ran| ran.success) {
                        failures.lock().unwrap().push("a slow one did not run");
                    }
                });
            }
            for _ in 0..QUICK {
                scope.spawn(|| {
                    for _ in 0..RUNS {
                        begun.fetch_add(1, Ordering::SeqCst);
                        let ran = run("/bin/sh", &["-c", "echo ok"], None, LIMIT);
                        if slow_ended.load(Ordering::SeqCst) {
                            late.fetch_add(1, Ordering::SeqCst);
                        }
                        if !ran.is_ok_and(|ran| ran.stdout == "ok\n") {
                            failures.lock().unwrap().push("a quick one did not answer");
                        }
                    }
                });
            }
        });
        assert_eq!(failures.into_inner().unwrap(), Vec::<&str>::new());
        assert_eq!(late.load(Ordering::SeqCst), 0);
    }

    /// Started without a console window, a console tool still writes where it
    /// is read, and a stuck one is still stopped.
    #[cfg(windows)]
    #[test]
    fn output_is_read_and_a_stuck_program_is_stopped_on_windows() {
        const CMD: &str = r"C:\Windows\System32\cmd.exe";
        let ran = run(
            CMD,
            &["/d", "/c", "echo out& echo err>&2& exit 3"],
            None,
            LIMIT,
        )
        .unwrap();
        assert_eq!(
            (ran.success, ran.stdout.as_str(), ran.stderr.as_str()),
            (false, "out\r\n", "err\r\n")
        );

        let error = run(
            r"C:\Windows\System32\ping.exe",
            &["-n", "30", "127.0.0.1"],
            None,
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(error.ends_with("did not answer in time"), "{error}");
    }
}
