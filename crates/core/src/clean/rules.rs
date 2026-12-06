//! Cleanup rules: what they look like and the set built into Deskit.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::pattern::Pattern;
use crate::held::Recovery;
use crate::{Error, Result};

pub const MACOS: &str = include_str!("../../rules/macos.toml");
pub const LINUX: &str = include_str!("../../rules/linux.toml");
pub const WINDOWS: &str = include_str!("../../rules/windows.toml");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: Category,
    /// What removing these files costs the user. Required, so whoever writes
    /// a rule has to decide.
    pub recovery: Recovery,
    pub paths: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Only items with no change in this many days. 0 means any age.
    #[serde(default)]
    pub min_age_days: u32,
    /// Leave an item alone if anything in it changed within this many
    /// minutes, which is the sign of an app that is running. 0 means never.
    #[serde(default)]
    pub idle_minutes: u32,
    /// Whether the rule runs without being asked for with `--include`.
    #[serde(default = "yes")]
    pub default: bool,
    /// The owning tool's own command for the same folder, when it removes
    /// less than the rule and keeps what is still in use. Shown beside the
    /// rule for the person to type; Deskit never runs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_cleanup: Option<String>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Caches,
    Logs,
    Temp,
    Trash,
    Developer,
}

/// Long enough for any tool's command, short enough to sit on one line of
/// the report.
const OWN_CLEANUP_MAX: usize = 40;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    rule: Vec<Rule>,
}

/// Parses and validates a rule file. Anything questionable is an error rather
/// than a warning: a rule file that is slightly wrong should not run at all.
pub fn parse(text: &str) -> Result<Vec<Rule>> {
    let file: RuleFile =
        toml::from_str(text).map_err(|e| Error::InvalidRules(e.message().to_string()))?;
    let mut ids = HashSet::new();
    for rule in &file.rule {
        let fail = |why: String| Err(Error::InvalidRules(format!("rule `{}`: {why}", rule.id)));
        let id_ok = !rule.id.is_empty()
            && rule
                .id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !id_ok {
            return fail("id may only use a-z, 0-9 and `-`".into());
        }
        if !ids.insert(rule.id.as_str()) {
            return fail("id is used more than once".into());
        }
        if rule.name.trim().is_empty() || rule.description.trim().is_empty() {
            return fail("name and description are required".into());
        }
        if rule.paths.is_empty() {
            return fail("needs at least one path".into());
        }
        for pattern in rule.paths.iter().chain(&rule.exclude) {
            if let Err(why) = Pattern::parse(pattern) {
                return fail(why);
            }
        }
        if let Some(command) = &rule.own_cleanup {
            let plain = !command.trim().is_empty()
                && command.len() <= OWN_CLEANUP_MAX
                && !command.chars().any(char::is_control);
            if !plain {
                return fail(format!(
                    "own_cleanup must be one line of at most {OWN_CLEANUP_MAX} characters"
                ));
            }
        }
    }
    Ok(file.rule)
}

/// The rules shipped with Deskit for the operating system it was built for.
pub fn builtin() -> Vec<Rule> {
    let text = if cfg!(target_os = "macos") {
        MACOS
    } else if cfg!(windows) {
        WINDOWS
    } else {
        LINUX
    };
    parse(text).expect("built-in rules are checked by tests")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_rule_file_is_valid() {
        for (os, text) in [("macos", MACOS), ("linux", LINUX), ("windows", WINDOWS)] {
            let rules = parse(text).unwrap_or_else(|e| panic!("{os}: {e}"));
            assert!(!rules.is_empty(), "{os}");
            for rule in &rules {
                // Anything that cannot be recovered must be asked for by name.
                if rule.category == Category::Trash || rule.recovery == Recovery::Never {
                    assert!(!rule.default, "{os}: {}", rule.id);
                    assert_eq!(rule.recovery, Recovery::Never, "{os}: {}", rule.id);
                }
                // Only what rebuilds itself unnoticed runs without being
                // asked for. Anything with a cost is the user's call.
                if rule.default {
                    assert_eq!(rule.recovery, Recovery::Automatic, "{os}: {}", rule.id);
                }
            }
        }
        assert!(!builtin().is_empty());
    }

    fn rule(body: &str) -> String {
        format!("[[rule]]\n{body}")
    }

    const VALID: &str = "id = \"a\"\nname = \"A\"\ndescription = \"d\"\ncategory = \"caches\"\nrecovery = \"automatic\"\n";

    #[test]
    fn applies_defaults() {
        let rules = parse(&rule(&format!("{VALID}paths = [\"~/x/*\"]"))).unwrap();
        assert!(rules[0].default);
        assert_eq!(rules[0].min_age_days, 0);
        assert!(rules[0].exclude.is_empty());
    }

    #[test]
    fn a_rule_s_own_cleanup_is_a_fixed_command_and_never_run() {
        let with = |command: &str| {
            parse(&rule(&format!(
                "{VALID}paths = [\"~/x/*\"]\nown_cleanup = {command:?}"
            )))
        };
        assert_eq!(
            with("uv cache prune").unwrap()[0].own_cleanup.as_deref(),
            Some("uv cache prune")
        );
        for bad in [
            "",
            "  ",
            "uv cache prune\nrm -rf ~",
            "tab\there",
            &"x".repeat(41),
        ] {
            assert!(
                matches!(with(bad), Err(Error::InvalidRules(m)) if m.contains("own_cleanup")),
                "{bad:?} was accepted"
            );
        }
        // Every rule file's own commands parse, and are what the docs say.
        let macos = parse(MACOS).unwrap();
        let own: Vec<(&str, &str)> = macos
            .iter()
            .filter_map(|r| Some((r.id.as_str(), r.own_cleanup.as_deref()?)))
            .collect();
        assert_eq!(
            own,
            [
                ("uv-cache", "uv cache prune"),
                ("pnpm-store", "pnpm store prune"),
                ("homebrew-downloads", "brew cleanup")
            ]
        );

        // Nothing that starts a program in core names the field, so nothing
        // can run it. The field is read only in this file and by the planner,
        // which copies it into its report.
        // Spelled in two halves so this file does not match itself.
        let starts = [["Command", "::new"].concat(), ["program", "::run"].concat()];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut readers = Vec::new();
        let mut stack = vec![src];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    if text.contains("own_cleanup") {
                        assert!(
                            !starts.iter().any(|name| text.contains(name.as_str())),
                            "{} names own_cleanup and starts programs",
                            path.display()
                        );
                        readers.push(path.file_name().unwrap().to_string_lossy().into_owned());
                    }
                }
            }
        }
        readers.sort();
        assert_eq!(readers, ["mod.rs", "rules.rs"]);
    }

    #[test]
    fn rejects_bad_rule_files() {
        let cases = [
            ("no paths", format!("{VALID}paths = []")),
            ("escaping path", format!("{VALID}paths = [\"/etc/*\"]")),
            (
                "escaping exclude",
                format!("{VALID}paths = [\"~/x/*\"]\nexclude = [\"~/../y\"]"),
            ),
            (
                "unknown field",
                format!("{VALID}paths = [\"~/x/*\"]\nrecursive = true"),
            ),
            (
                "unknown category",
                VALID.replace("caches", "system") + "paths = [\"~/x/*\"]",
            ),
            (
                "bad id",
                VALID.replace("\"a\"", "\"A b\"") + "paths = [\"~/x/*\"]",
            ),
            (
                "missing name",
                VALID.replace("\"A\"", "\" \"") + "paths = [\"~/x/*\"]",
            ),
            (
                "missing recovery",
                VALID.replace("recovery = \"automatic\"\n", "") + "paths = [\"~/x/*\"]",
            ),
        ];
        for (what, body) in cases {
            assert!(
                matches!(parse(&rule(&body)), Err(Error::InvalidRules(_))),
                "{what} was accepted"
            );
        }
        let twice = format!("{0}\n{0}", rule(&format!("{VALID}paths = [\"~/x/*\"]")));
        assert!(
            matches!(parse(&twice), Err(Error::InvalidRules(m)) if m.contains("more than once"))
        );
        assert!(matches!(parse("not toml ["), Err(Error::InvalidRules(_))));
    }
}
