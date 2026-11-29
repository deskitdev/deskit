//! Where an installer file may be, judged by its path alone.

use std::path::{Component, Path, PathBuf};

use super::kinds::Kind;
use crate::env::Env;

/// The folders directly under home where downloaded installers end up.
/// Nothing below their top level is ever looked at.
const FOLDERS: &[&str] = &["Downloads", "Desktop"];

/// The folders installers are looked for in.
pub(super) fn folders(env: &Env) -> Vec<PathBuf> {
    FOLDERS.iter().map(|name| env.home().join(name)).collect()
}

/// Whether `path` is somewhere an installer file can be taken from, judged
/// by the path alone: directly in Downloads or Desktop, not hidden, and with
/// the name of a known kind. `path` must already have symlinks in its parent
/// folders resolved.
pub(crate) fn location(env: &Env, path: &Path) -> std::result::Result<(), &'static str> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err("not a plain absolute path");
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err("not a plain absolute path");
    };
    if !folders(env).iter().any(|folder| folder == parent) {
        return Err("not directly in your Downloads or Desktop folder");
    }
    let name = name.to_string_lossy();
    if name.starts_with('.') {
        return Err("a hidden file");
    }
    if Kind::named(&name).is_none() {
        return Err("not a known kind of installer");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::abs;

    #[test]
    fn location_refuses_everything_but_an_installer_at_the_top_of_two_folders() {
        let env = Env::new(abs("/home/sam"));
        let elsewhere = Err("not directly in your Downloads or Desktop folder");
        let unknown = Err("not a known kind of installer");
        for (path, expected) in [
            ("/home/sam/Downloads/Editor.dmg", Ok(())),
            ("/home/sam/Desktop/tool.pkg", Ok(())),
            ("/home/sam/Downloads/setup.MSI", Ok(())),
            ("Downloads/Editor.dmg", Err("not a plain absolute path")),
            (
                "/home/sam/Downloads/../Documents/Editor.dmg",
                Err("not a plain absolute path"),
            ),
            ("/", Err("not a plain absolute path")),
            ("/home/sam/Downloads/old/Editor.dmg", elsewhere),
            ("/home/sam/Documents/Editor.dmg", elsewhere),
            ("/home/sam/Editor.dmg", elsewhere),
            ("/home/sam/downloads/Editor.dmg", elsewhere),
            ("/home/sam/Downloads-old/Editor.dmg", elsewhere),
            ("/home/other/Downloads/Editor.dmg", elsewhere),
            ("/home/sammy/Downloads/Editor.dmg", elsewhere),
            ("/Downloads/Editor.dmg", elsewhere),
            ("/tmp/Editor.dmg", elsewhere),
            // The folders themselves, and what is not an installer.
            ("/home/sam/Downloads", elsewhere),
            ("/home/sam/Desktop", elsewhere),
            ("/home/sam/Downloads/thesis.pdf", unknown),
            ("/home/sam/Downloads/setup.exe", unknown),
            ("/home/sam/Downloads/Tool.AppImage", unknown),
            ("/home/sam/Downloads/system.iso", unknown),
            ("/home/sam/Downloads/Editor.dmg.download", unknown),
            ("/home/sam/Desktop/dmg", unknown),
            ("/home/sam/Downloads/.Editor.dmg", Err("a hidden file")),
            ("/home/sam/Downloads/.dmg", Err("a hidden file")),
        ] {
            assert_eq!(location(&env, &abs(path)), expected, "{path}");
        }
    }
}
