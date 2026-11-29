//! Telling which of two versions is the newer one.
//!
//! Releases are numbered the usual way: `1.2.3`, with an optional early
//! label such as `-alpha.1` that sorts before the plain version.

use std::cmp::Ordering;

/// Compares two versions. `None` when either is not a version this
/// understands, so the caller can fall back to "the same or not".
pub fn compare(a: &str, b: &str) -> Option<Ordering> {
    Some(parse(a)?.cmp(&parse(b)?))
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    numbers: [u64; 3],
    label: Label,
}

/// Declared in this order so that any early label sorts before none.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Label {
    Early(Vec<Part>),
    None,
}

/// A numeric part sorts before a worded one, and numbers by value.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Number(u64),
    Word(String),
}

fn parse(text: &str) -> Option<Version> {
    let text = text.strip_prefix('v').unwrap_or(text);
    // Build details after `+` say nothing about which is newer.
    let text = text.split('+').next()?;
    let (core, label) = match text.split_once('-') {
        Some((core, label)) => (core, Some(label)),
        None => (text, None),
    };
    let mut numbers = [0u64; 3];
    let mut parts = core.split('.');
    for number in &mut numbers {
        *number = parts.next()?.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    let label = match label {
        None => Label::None,
        Some(label) => Label::Early(
            label
                .split('.')
                .map(|part| {
                    if part.is_empty() {
                        None
                    } else {
                        Some(
                            part.parse()
                                .map_or_else(|_| Part::Word(part.to_string()), Part::Number),
                        )
                    }
                })
                .collect::<Option<Vec<Part>>>()?,
        ),
    };
    Some(Version { numbers, label })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_sort_the_way_releases_are_numbered() {
        let ordered = [
            "0.1.0-alpha.1",
            "0.1.0-alpha.2",
            "0.1.0-alpha.10",
            "0.1.0-alpha.beta",
            "0.1.0-beta",
            "0.1.0-beta.1",
            "0.1.0",
            "0.1.1",
            "0.2.0-alpha.1",
            "0.2.0",
            "0.10.0",
            "1.0.0",
        ];
        for (index, older) in ordered.iter().enumerate() {
            for newer in &ordered[index + 1..] {
                assert_eq!(
                    compare(older, newer),
                    Some(Ordering::Less),
                    "{older} {newer}"
                );
                assert_eq!(compare(newer, older), Some(Ordering::Greater));
            }
            assert_eq!(compare(older, older), Some(Ordering::Equal));
        }
        assert_eq!(compare("v0.2.0", "0.2.0+build.5"), Some(Ordering::Equal));
        for odd in [
            "",
            "1.2",
            "1.2.3.4",
            "one.two.three",
            "1.2.x",
            "1.2.3-",
            "1.2.3-a..b",
        ] {
            assert_eq!(compare(odd, "1.0.0"), None, "{odd:?}");
        }
    }
}
