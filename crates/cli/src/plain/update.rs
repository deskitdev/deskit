//! What `dkit update` reports.

use std::fmt::Write;
use std::path::Path;

use deskit_core::update::{Report, State};

use super::{Style, squeeze, tilde, wrap};

pub fn render(report: &Report, home: &Path, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;
    let changed = report.state == State::Updated;
    let (title, note) = (
        "Update",
        if changed {
            "the program was replaced"
        } else {
            "nothing was changed"
        },
    );
    let _ = writeln!(
        o,
        "\n  {}{}{}\n",
        style.title(title),
        style.gap(title, note),
        style.dim(note)
    );

    let room = style.width.saturating_sub(4);
    let current = &report.current;
    let latest = report.latest.as_deref().unwrap_or(current);
    let mut say = |text: &str, paint: &dyn Fn(&str) -> String| {
        for line in wrap(text, room) {
            let _ = writeln!(o, "  {}", paint(&line));
        }
    };
    let plain = |text: &str| text.to_string();
    match report.state {
        State::UpToDate => say(&format!("dkit {current} is the latest release."), &|text| {
            style.good(text)
        }),
        State::Available => {
            say(
                &format!("dkit {latest} is available. This is {current}."),
                &|text| style.bold(text),
            );
            say("To install it, run: dkit update", &plain);
        }
        State::Updated if latest == current => {
            say(&format!("Installed dkit {latest} again."), &|text| {
                style.good(text)
            })
        }
        State::Updated => say(
            &format!("Updated dkit from {current} to {latest}."),
            &|text| style.good(text),
        ),
        State::Ahead => say(
            &format!(
                "This dkit is {current}, which is newer than the latest release, {latest}. \
                 To install the release anyway, run: dkit update --force"
            ),
            &plain,
        ),
        State::Managed => {
            let how = report
                .install
                .managed_by()
                .unwrap_or("is not Deskit's to update");
            say(
                &format!("This dkit {how}, so `dkit update` leaves it alone."),
                &plain,
            );
            if let Some(command) = &report.command {
                let _ = writeln!(o, "\n  To update it, run:\n\n    {}", style.bold(command));
            }
        }
    }
    let _ = writeln!(
        o,
        "\n  {}",
        style.dim(&squeeze(&tilde(&report.install.path, home), room))
    );
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use deskit_core::install::{Install, Origin};

    use super::*;

    fn report(state: State, origin: Origin, latest: Option<&str>) -> Report {
        let install = Install {
            path: PathBuf::from(
                "/home/sam/a/rather/long/way/down/inside/some/folders/that/go/on/and/on/and/on/bin/dkit",
            ),
            origin,
        };
        Report {
            current: "0.1.0-alpha.1".into(),
            latest: latest.map(str::to_string),
            state,
            command: install.update_command(),
            install,
        }
    }

    #[test]
    fn every_outcome_says_what_happened_and_fits_the_terminal() {
        let home = Path::new("/home/sam");
        let cases = [
            (
                report(State::UpToDate, Origin::Standalone, Some("0.1.0-alpha.1")),
                vec![
                    "dkit 0.1.0-alpha.1 is the latest release.",
                    "nothing was changed",
                ],
            ),
            (
                report(State::Available, Origin::Standalone, Some("0.2.0")),
                vec![
                    "dkit 0.2.0 is available. This is 0.1.0-alpha.1.",
                    "run: dkit update",
                    "nothing was changed",
                ],
            ),
            (
                report(State::Updated, Origin::Standalone, Some("0.2.0")),
                vec![
                    "Updated dkit from 0.1.0-alpha.1 to 0.2.0.",
                    "the program was replaced",
                ],
            ),
            (
                report(State::Updated, Origin::Standalone, Some("0.1.0-alpha.1")),
                vec!["Installed dkit 0.1.0-alpha.1 again."],
            ),
            (
                report(State::Ahead, Origin::Standalone, Some("0.0.9")),
                vec![
                    "newer than the latest release, 0.0.9",
                    "dkit update --force",
                ],
            ),
            (
                report(State::Managed, Origin::Homebrew, None),
                vec![
                    "was installed with Homebrew",
                    "    brew upgrade deskitdev/tap/deskit",
                    "nothing was changed",
                ],
            ),
            (
                report(State::Managed, Origin::Cargo, None),
                vec![
                    "was installed with cargo",
                    "    cargo install --git https://github.com/deskitdev/deskit deskit",
                ],
            ),
            (
                report(State::Managed, Origin::Build, None),
                vec!["development build", "    cargo build"],
            ),
        ];
        for (report, expected) in cases {
            let text = render(&report, home, Style::plain());
            for part in expected {
                assert!(text.contains(part), "missing {part:?} in:\n{text}");
            }
            assert!(text.contains("~/a/rather") && text.contains("…"), "{text}");
            assert!(!text.contains('\x1b') && !text.contains('!'));
            for line in text.lines() {
                assert!(line.chars().count() <= 80, "too wide: {line}");
            }
        }
    }
}
