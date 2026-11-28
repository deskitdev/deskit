//! Rule path patterns: `~/Library/Caches/*`, `{TMPDIR}/*`.
//!
//! Deliberately small. Wildcards match within one path segment only and there
//! is no recursive `**`, so a pattern can never reach deeper than it is written.

use std::path::{Path, PathBuf};

use crate::env::Env;

/// What a pattern found on this machine.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub paths: Vec<PathBuf>,
    /// Folders the pattern needed to list but was not permitted to open.
    pub unreadable: Vec<PathBuf>,
}

/// A parsed pattern: where it starts, then the segments below that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pattern {
    root: Root,
    segments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Root {
    Home,
    Var(String),
}

impl Pattern {
    pub(crate) fn parse(text: &str) -> std::result::Result<Self, String> {
        let bad = |why: &str| Err(format!("`{text}`: {why}"));
        let mut parts = text.split('/');
        let root = match parts.next() {
            Some("~") => Root::Home,
            Some(first) if first.len() > 2 && first.starts_with('{') && first.ends_with('}') => {
                let name = &first[1..first.len() - 1];
                if !name.chars().all(|c| c.is_ascii_uppercase() || c == '_') {
                    return bad("location names use capital letters and underscores");
                }
                Root::Var(name.to_string())
            }
            _ => return bad("must start with `~/` or a `{LOCATION}/`"),
        };
        let segments: Vec<String> = parts.map(str::to_string).collect();
        if segments.is_empty() {
            return bad("must name something inside the starting folder");
        }
        for segment in &segments {
            if segment.is_empty() {
                return bad("has an empty path segment");
            }
            if segment == "." || segment == ".." {
                return bad("`.` and `..` are not allowed");
            }
            if segment.contains("**") {
                return bad("`**` is not supported");
            }
            if segment.contains(['\\', '{', '}', '~']) {
                return bad("contains a character that is not allowed");
            }
        }
        // `~/*` would offer up the whole home folder. A named location such
        // as the temp folder is specific enough on its own.
        let only_wildcards = segments
            .iter()
            .all(|s| s.chars().all(|c| c == '*' || c == '?'));
        if root == Root::Home && only_wildcards {
            return bad("must name at least one real folder");
        }
        Ok(Self { root, segments })
    }

    fn base<'a>(&self, env: &'a Env) -> Option<&'a Path> {
        match &self.root {
            Root::Home => Some(&env.home),
            Root::Var(name) => env.vars.get(name).map(PathBuf::as_path),
        }
    }

    /// Existing paths this pattern matches, sorted. Empty when the starting
    /// location is unavailable on this machine.
    pub(crate) fn resolve(&self, env: &Env) -> Resolved {
        let mut unreadable = Vec::new();
        let Some(base) = self.base(env) else {
            return Resolved::default();
        };
        let mut current = vec![base.to_path_buf()];
        for segment in &self.segments {
            let mut next = Vec::new();
            for dir in &current {
                if has_wildcard(segment) {
                    let entries = match std::fs::read_dir(dir) {
                        Ok(entries) => entries,
                        Err(e) => {
                            // A missing folder simply has nothing to clean. One
                            // we are not allowed to open is worth telling the
                            // user about, or the result looks falsely empty.
                            if e.kind() == std::io::ErrorKind::PermissionDenied {
                                unreadable.push(dir.clone());
                            }
                            continue;
                        }
                    };
                    for entry in entries.flatten() {
                        if wildcard_match(segment, &entry.file_name().to_string_lossy()) {
                            next.push(entry.path());
                        }
                    }
                } else {
                    let path = dir.join(segment);
                    if path.symlink_metadata().is_ok() {
                        next.push(path);
                    }
                }
            }
            current = next;
        }
        current.sort();
        Resolved {
            paths: current,
            unreadable,
        }
    }

    /// Whether `path` is exactly one of the things this pattern describes.
    pub(crate) fn matches(&self, env: &Env, path: &Path) -> bool {
        let Some(base) = self.base(env) else {
            return false;
        };
        let Ok(rest) = path.strip_prefix(base) else {
            return false;
        };
        let names: Vec<_> = rest.components().collect();
        names.len() == self.segments.len()
            && names
                .iter()
                .zip(&self.segments)
                .all(|(name, segment)| wildcard_match(segment, &name.as_os_str().to_string_lossy()))
    }
}

fn has_wildcard(segment: &str) -> bool {
    segment.contains(['*', '?'])
}

/// `*` matches any run of characters, `?` exactly one. Letter case is ignored
/// because macOS and Windows filesystems ignore it too.
pub(crate) fn wildcard_match(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n) = (0, 0);
    let mut backtrack: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || same_char(pattern[p], name[n])) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            backtrack = Some((p, n));
            p += 1;
        } else if let Some((star, matched)) = backtrack {
            p = star + 1;
            n = matched + 1;
            backtrack = Some((star, matched + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

fn same_char(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn wildcards() {
        assert!(wildcard_match("*", "anything"));
        assert!(wildcard_match("*", ""));
        assert!(wildcard_match("com.apple.*", "com.apple.Safari"));
        assert!(wildcard_match("com.apple.*", "COM.Apple.x"));
        assert!(!wildcard_match("com.apple.*", "com.google.Chrome"));
        assert!(wildcard_match("thumbcache_*.db", "thumbcache_256.db"));
        assert!(!wildcard_match("thumbcache_*.db", "thumbcache_256.db.bak"));
        assert!(wildcard_match("a?c", "abc"));
        assert!(!wildcard_match("a?c", "ac"));
        assert!(wildcard_match("*a*b*", "xxaxxbxx"));
        assert!(!wildcard_match("*a*b*", "xxbxxaxx"));
        assert!(wildcard_match("Caches", "caches"));
        assert!(!wildcard_match("", "x"));
        assert!(wildcard_match("", ""));
    }

    #[test]
    fn rejects_patterns_that_could_escape() {
        for bad in [
            "/etc/*",
            "etc/*",
            "~",
            "~/",
            "~/*",
            "~/*/*",
            "~/../other",
            "~/Library/../../etc",
            "~/./x",
            "~/Library//Caches",
            "~/Library/**",
            "{TMPDIR}",
            "{tmpdir}/*",
            "{}/x",
            "~/a\\b",
            "~/a/~/b",
            "C:/Windows/*",
        ] {
            assert!(Pattern::parse(bad).is_err(), "accepted {bad:?}");
        }
        for good in ["~/Library/Caches/*", "{TMPDIR}/*.tmp", "~/.npm/_cacache"] {
            assert!(Pattern::parse(good).is_ok(), "rejected {good:?}");
        }
    }

    #[test]
    fn resolves_only_what_exists_one_level_per_wildcard() {
        let home = tempfile::tempdir().unwrap();
        let home = crate::env::real_path(home.path()).unwrap();
        fs::create_dir_all(home.join("Caches/alpha/deep")).unwrap();
        fs::create_dir_all(home.join("Caches/beta")).unwrap();
        fs::write(home.join("Caches/file.bin"), b"x").unwrap();
        let env = Env::new(&home);

        let all = Pattern::parse("~/Caches/*").unwrap();
        assert_eq!(
            all.resolve(&env).paths,
            [
                home.join("Caches/alpha"),
                home.join("Caches/beta"),
                home.join("Caches/file.bin")
            ]
        );
        assert!(all.matches(&env, &home.join("Caches/alpha")));
        assert!(!all.matches(&env, &home.join("Caches/alpha/deep")));
        assert!(!all.matches(&env, &home.join("Caches")));

        let literal = Pattern::parse("~/Caches/beta").unwrap();
        assert_eq!(literal.resolve(&env).paths, [home.join("Caches/beta")]);
        assert!(
            Pattern::parse("~/Caches/missing")
                .unwrap()
                .resolve(&env)
                .paths
                .is_empty()
        );
        assert!(
            Pattern::parse("~/Nope/*")
                .unwrap()
                .resolve(&env)
                .paths
                .is_empty()
        );
    }

    #[test]
    fn unknown_location_matches_nothing() {
        let home = tempfile::tempdir().unwrap();
        let env = Env::new(home.path());
        let pattern = Pattern::parse("{TMPDIR}/*").unwrap();
        assert!(pattern.resolve(&env).paths.is_empty());
        assert!(!pattern.matches(&env, &home.path().join("x")));
    }
}
