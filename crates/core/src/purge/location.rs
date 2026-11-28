//! Where a project's build folder may be, judged by its path alone.

use std::path::{Component, Path};

use super::kinds::Kind;
use crate::env::Env;

/// Folders directly under home that hold app and system data, not projects.
pub(super) const SYSTEM_TOP: &[&str] = &["Library", "Applications", "AppData"];

/// Whether `path` is somewhere a project's build folder can be, judged by
/// the path alone. `path` must already have symlinks in its parent folders
/// resolved.
pub(crate) fn location(env: &Env, path: &Path) -> std::result::Result<(), &'static str> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err("not a plain absolute path");
    }
    let Ok(below_home) = path.strip_prefix(env.home()) else {
        return Err("outside your home folder");
    };
    if path.starts_with(env.data_dir()) {
        return Err("inside Deskit's own folder");
    }
    let names: Vec<String> = below_home
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let Some((folder, above)) = names.split_last() else {
        return Err("too close to the top of your home folder");
    };
    // A project is a folder inside home, never home itself.
    if above.is_empty() {
        return Err("too close to the top of your home folder");
    }
    if Kind::named(folder).is_none() {
        return Err("not a known build folder");
    }
    if SYSTEM_TOP
        .iter()
        .any(|top| above[0].eq_ignore_ascii_case(top))
    {
        return Err("inside a system folder");
    }
    for name in above {
        if name.starts_with('.') {
            return Err("inside a hidden folder");
        }
        if Kind::named(name).is_some() {
            return Err("inside another build folder");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::abs;

    #[test]
    fn location_refuses_everything_but_a_build_folder_in_a_project() {
        let env = Env::new(abs("/home/sam"));
        for (path, expected) in [
            ("/home/sam/code/web/node_modules", Ok(())),
            ("/home/sam/Documents/work/api/.venv", Ok(())),
            ("/home/sam/Desktop/tool/target", Ok(())),
            ("relative/node_modules", Err("not a plain absolute path")),
            (
                "/home/sam/code/../../x/node_modules",
                Err("not a plain absolute path"),
            ),
            (
                "/home/other/code/node_modules",
                Err("outside your home folder"),
            ),
            (
                "/home/sammy/code/node_modules",
                Err("outside your home folder"),
            ),
            ("/etc/node_modules", Err("outside your home folder")),
            ("/home/sam", Err("too close to the top of your home folder")),
            (
                "/home/sam/node_modules",
                Err("too close to the top of your home folder"),
            ),
            ("/home/sam/code/web/src", Err("not a known build folder")),
            (
                "/home/sam/code/web/Node_Modules",
                Err("not a known build folder"),
            ),
            (
                "/home/sam/Documents/thesis",
                Err("not a known build folder"),
            ),
            (
                "/home/sam/code/web/node_modules-old",
                Err("not a known build folder"),
            ),
            (
                "/home/sam/Library/x/node_modules",
                Err("inside a system folder"),
            ),
            (
                "/home/sam/library/x/node_modules",
                Err("inside a system folder"),
            ),
            (
                "/home/sam/AppData/Local/x/target",
                Err("inside a system folder"),
            ),
            (
                "/home/sam/.config/x/node_modules",
                Err("inside a hidden folder"),
            ),
            (
                "/home/sam/code/.cache/x/vendor",
                Err("inside a hidden folder"),
            ),
            (
                "/home/sam/code/web/node_modules/pkg/node_modules",
                Err("inside another build folder"),
            ),
            (
                "/home/sam/code/tool/target/package/vendor",
                Err("inside another build folder"),
            ),
        ] {
            assert_eq!(location(&env, &abs(path)), expected, "{path}");
        }
        // Wherever Deskit's own folder is, nothing in it is a project.
        let env = Env::new(abs("/home/sam")).with_var("XDG_DATA_HOME", abs("/home/sam/data"));
        let own = env.data_dir().join("runs/1/items/0/pkg/node_modules");
        if own.starts_with(abs("/home/sam/data")) {
            assert_eq!(location(&env, &own), Err("inside Deskit's own folder"));
        }
    }
}
