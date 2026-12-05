//! The app list and the `dkit uninstall --dry-run` report.

use std::fmt::Write;
use std::path::Path;

use deskit_core::format;
use deskit_core::held::{HOLD_PERIOD, Hold};
use deskit_core::uninstall::{App, Item, Match, Plan, Several};

use super::{Style, columns, dir_mark, plural, squeeze, squeeze_start, tilde};

/// The reason an app is blocked, cut down to fit beside its name.
fn short_reason(app: &App) -> &str {
    match app.blocked.as_deref() {
        None => "",
        Some(_) if app.needs_admin => "needs an administrator",
        Some(reason) if reason.contains("running") => "running",
        Some(reason) => reason.strip_prefix("is ").unwrap_or(reason),
    }
}

/// Why `app` cannot be removed, as `dkit` says it after the app's name:
/// the engine's reason, and for an app only an administrator could remove,
/// that `dkit` does not ask for that and what to do instead.
pub fn why_not(app: &App) -> Option<String> {
    let reason = app.blocked.as_deref()?;
    Some(if app.needs_admin {
        format!("{reason}; dkit does not ask for administrator rights, so remove it from Finder")
    } else {
        reason.to_string()
    })
}

pub fn render_apps(apps: &[App], style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;
    let free = apps.iter().filter(|app| app.blocked.is_none()).count();
    let (title, note) = (
        "Apps",
        format!("{} found · {free} can be removed", apps.len()),
    );
    let _ = writeln!(
        o,
        "\n  {}{}{}\n",
        style.title(title),
        style.gap(title, &note),
        style.dim(&note)
    );
    if apps.is_empty() {
        let _ = writeln!(o, "  {}\n", style.dim("No apps found."));
        return out;
    }

    let name_width = apps
        .iter()
        .map(|app| columns(&app.name))
        .max()
        .unwrap_or(0)
        .min(28);
    // Removable first; within each part the order given, which is by name.
    let (ready, blocked): (Vec<&App>, Vec<&App>) =
        apps.iter().partition(|app| app.blocked.is_none());
    for app in ready.iter().chain(&blocked) {
        let name = squeeze(&app.name, name_width);
        let pad = " ".repeat(name_width - columns(&name));
        let version = app.version.as_deref().unwrap_or("");
        let reason = short_reason(app);
        // 2 indent + name + 2 + 10 version + 2 + id + 2 + reason.
        let room = style
            .width
            .saturating_sub(name_width + 16 + columns(reason) + 2);
        let id = squeeze(&app.bundle_id, room);
        let id_pad = " ".repeat(room.saturating_sub(columns(&id)));
        let line = format!(
            "  {name}{pad}  {:<10}  {}{id_pad}  {}",
            squeeze(version, 10),
            style.dim(&id),
            style.warn(reason)
        );
        let _ = writeln!(o, "{}", line.trim_end());
    }
    let _ = writeln!(o);
    let _ = writeln!(
        o,
        "  {}  {}",
        style.bold(&format!("{:<32}", "dkit uninstall <app> --dry-run")),
        style.dim("see what removing an app would take")
    );
    out
}

pub fn render(plan: &Plan, home: &Path, style: Style) -> String {
    let mut out = String::new();
    heading(&mut out, style);
    app_section(&mut out, plan, home, style);
    if plan.app.blocked.is_none() {
        let what = "The app, its settings and its data";
        held_note(&mut out, std::slice::from_ref(plan), what, style);
    }
    out
}

/// The preview for several apps: each as it is shown alone, then what they
/// come to together.
pub fn render_several(several: &Several, home: &Path, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;
    heading(o, style);
    for plan in &several.apps {
        app_section(o, plan, home, style);
    }
    let blocked = several.blocked();
    let room = style.width.saturating_sub(4);
    if blocked.is_empty() {
        let _ = writeln!(
            o,
            "  {}{}\n",
            style.bold(&format!(
                "Together: {} can be freed",
                format::bytes(several.total_bytes)
            )),
            style.dim(&format!(
                " · {} in {}",
                plural(several.item_count, "item", "items"),
                plural(several.apps.len() as u64, "app", "apps")
            ))
        );
        held_note(o, &several.apps, "The apps, their settings and data", style);
    } else {
        let names: Vec<&str> = blocked.iter().map(|(app, _)| app.name.as_str()).collect();
        let text = format!(
            "Nothing would be removed: {} cannot be, and a run with several apps removes all \
             of them or none. Leave {} out to remove the rest.",
            names.join(" and "),
            if names.len() == 1 { "it" } else { "them" }
        );
        for line in super::clean::wrap(&text, room) {
            let _ = writeln!(o, "  {}", style.warn(&line));
        }
    }
    out
}

fn heading(o: &mut String, style: Style) {
    let (title, note) = ("Uninstall preview", "nothing has been removed");
    let _ = writeln!(
        o,
        "\n  {}{}{}\n",
        style.title(title),
        style.gap(title, note),
        style.dim(note)
    );
}

/// What would be held and what freed, for the apps that can be removed.
/// `what` names them: `The app, its settings and its data`.
fn held_note(o: &mut String, plans: &[Plan], what: &str, style: Style) {
    let held: u64 = plans
        .iter()
        .flat_map(|plan| &plan.items)
        .filter(|item| item.selected && Hold::Costly.holds(item.recovery))
        .map(|item| item.bytes)
        .sum();
    let days = HOLD_PERIOD.as_secs() / 86_400;
    let text = format!(
        "{what} ({}) would be held {days} days for undo.",
        format::bytes(held)
    );
    for line in super::clean::wrap(&text, style.width.saturating_sub(4)) {
        let _ = writeln!(o, "  {}", style.dim(&line));
    }
    let _ = writeln!(
        o,
        "  {}",
        style.dim("Caches and logs would be freed at once.")
    );
}

/// One app: its name, what removing it frees or why it cannot be removed,
/// and each item.
fn app_section(o: &mut String, plan: &Plan, home: &Path, style: Style) {
    let app = &plan.app;
    let version = app
        .version
        .as_deref()
        .map(|v| format!(" {v}"))
        .unwrap_or_default();
    let _ = writeln!(
        o,
        "  {}{}",
        style.bold(&format!("{}{version}", app.name)),
        style.dim(&format!(" · {}", app.bundle_id))
    );

    if let Some(reason) = why_not(app) {
        let text = format!("Cannot be removed: {} {reason}.", app.name);
        for line in super::clean::wrap(&text, style.width.saturating_sub(4)) {
            let _ = writeln!(o, "  {}", style.warn(&line));
        }
        let _ = writeln!(o);
    } else {
        let _ = writeln!(
            o,
            "  {}{}\n",
            style.bold(&format!("{} can be freed", format::bytes(plan.total_bytes))),
            style.dim(&format!(" · {}", plural(plan.item_count, "item", "items")))
        );
    }

    let (certain, by_name): (Vec<&Item>, Vec<&Item>) = plan
        .items
        .iter()
        .partition(|item| item.matched != Match::Name);
    for item in &certain {
        row(o, item, home, style);
    }
    if !by_name.is_empty() {
        let (title, note) = ("Found by name only", "not included: the name is not proof");
        let _ = writeln!(
            o,
            "\n  {}{}{}",
            style.bold(title),
            style.gap(title, note),
            style.dim(note)
        );
        for item in &by_name {
            row(o, item, home, style);
        }
    }
    let _ = writeln!(o);

    if !plan.unreadable.is_empty() {
        let _ = writeln!(o, "  {}", style.warn("Could not look inside"));
        for path in &plan.unreadable {
            let _ = writeln!(
                o,
                "  {}",
                squeeze(&tilde(path, home), style.width.saturating_sub(4))
            );
        }
        let _ = writeln!(o);
    }
}

fn row(o: &mut String, item: &Item, home: &Path, style: Style) {
    let mut path = tilde(&item.path, home);
    if item.is_dir {
        path.push(dir_mark(&path));
    }
    // 2 indent + 9 size + 2 + 18 label + 2 = where the path starts.
    let room = style.width.saturating_sub(33);
    let _ = writeln!(
        o,
        "  {:>9}  {}  {}",
        format::bytes(item.bytes),
        style.dim(&format!("{:<18}", item.what)),
        squeeze_start(&path, room)
    );
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use deskit_core::held::Recovery;

    use super::*;

    const MB: u64 = deskit_core::format::BASE.pow(2);

    const OWNER: &str = "was installed for all users and needs an administrator to remove";

    fn app(name: &str, id: &str, blocked: Option<&str>) -> App {
        App {
            name: name.into(),
            bundle_id: id.into(),
            version: Some("2.5".into()),
            path: PathBuf::from(format!("/Applications/{name}.app")),
            blocked: blocked.map(str::to_string),
            needs_admin: blocked == Some(OWNER),
        }
    }

    fn item(path: &str, what: &'static str, matched: Match, bytes: u64) -> Item {
        Item {
            path: PathBuf::from(path),
            what,
            matched,
            recovery: match what {
                "Caches" => Recovery::Automatic,
                "The app" => Recovery::Download,
                _ => Recovery::Never,
            },
            bytes,
            is_dir: !path.ends_with(".plist"),
            selected: matched != Match::Name,
        }
    }

    fn sample(blocked: Option<&str>) -> Plan {
        let items = vec![
            item("/Applications/Chat.app", "The app", Match::App, 300 * MB),
            item(
                "/home/sam/Library/Caches/com.example.chat",
                "Caches",
                Match::Id,
                90 * MB,
            ),
            item(
                "/home/sam/Library/Preferences/com.example.chat.plist",
                "Settings",
                Match::Id,
                MB,
            ),
            item(
                "/home/sam/Library/Application Support/Chat",
                "App data",
                Match::Name,
                70 * MB,
            ),
        ];
        Plan {
            app: app("Chat", "com.example.chat", blocked),
            total_bytes: 391 * MB,
            item_count: 3,
            items,
            unreadable: vec![PathBuf::from("/home/sam/Library/Cookies")],
        }
    }

    #[test]
    fn preview_lists_the_app_then_what_it_left_and_what_is_only_a_name_match() {
        let text = render(&sample(None), Path::new("/home/sam"), Style::plain());
        let position = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in:\n{text}"))
        };
        assert!(position("nothing has been removed") < position("Chat 2.5 · com.example.chat"));
        assert!(text.contains("391 MB can be freed · 3 items"));
        assert!(position("The app") < position("Caches"));
        assert!(text.contains("/Applications/Chat.app/"));
        assert!(text.contains("~/Library/Preferences/com.example.chat.plist\n"));
        assert!(position("Found by name only") > position("Settings"));
        assert!(position("~/Library/Application Support/Chat/") > position("Found by name only"));
        assert!(text.contains("Could not look inside\n  ~/Library/Cookies"));
        assert!(text.contains("(301 MB) would be held 7 days for undo"));
        assert!(text.contains("Caches and logs would be freed at once."));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");
        assert!(text.lines().all(|l| l == l.trim_end()), "{text:?}");
        assert!(!text.contains('\x1b'));
    }

    fn second() -> Plan {
        Plan {
            app: app("Notes", "org.sample.notes", None),
            total_bytes: 50 * MB,
            item_count: 2,
            items: vec![
                item("/Applications/Notes.app", "The app", Match::App, 40 * MB),
                item(
                    "/home/sam/Library/Containers/org.sample.notes",
                    "App data (sandbox)",
                    Match::Id,
                    10 * MB,
                ),
            ],
            unreadable: Vec::new(),
        }
    }

    #[test]
    fn several_apps_are_each_shown_as_alone_and_then_added_up() {
        let several = Several {
            total_bytes: 441 * MB,
            item_count: 5,
            apps: vec![sample(None), second()],
        };
        let text = render_several(&several, Path::new("/home/sam"), Style::plain());
        let position = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in:\n{text}"))
        };
        assert_eq!(text.matches("nothing has been removed").count(), 1);
        assert!(position("Chat 2.5 · com.example.chat") < position("391 MB can be freed"));
        assert!(position("Found by name only") < position("Notes 2.5 · org.sample.notes"));
        assert!(position("50.0 MB can be freed · 2 items") < position("Together:"));
        assert!(text.contains("Together: 441 MB can be freed · 5 items in 2 apps"));
        assert!(text.contains("The apps, their settings and data (351 MB) would be held 7 days"));
        assert_eq!(text.matches("would be freed at once").count(), 1);
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");
        assert!(text.lines().all(|l| l == l.trim_end()), "{text:?}");

        // One that cannot be removed stops the lot, and the preview says so.
        let mut blocked = sample(Some("is running; quit it first"));
        for item in &mut blocked.items {
            item.selected = false;
        }
        let several = Several {
            total_bytes: 50 * MB,
            item_count: 2,
            apps: vec![blocked, second()],
        };
        let text = render_several(&several, Path::new("/home/sam"), Style::plain());
        assert!(text.contains("Cannot be removed: Chat is running; quit it first."));
        assert!(
            text.contains("Nothing would be removed: Chat cannot be"),
            "{text}"
        );
        assert!(text.contains("Leave it out to remove the rest."));
        assert!(!text.contains("Together") && !text.contains("would be held"));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");
    }

    #[test]
    fn a_blocked_app_says_why_and_promises_nothing() {
        let plan = sample(Some("is running; quit it first"));
        let text = render(&plan, Path::new("/home/sam"), Style::plain());
        let long = sample(Some(OWNER));
        let wrapped = render(&long, Path::new("/home/sam"), Style::plain());
        assert!(wrapped.lines().all(|l| columns(l) <= 80), "{wrapped}");
        // The engine says what is in the way; dkit says it will not ask.
        let joined = wrapped.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            joined.contains(
                "Cannot be removed: Chat was installed for all users and needs an \
                 administrator to remove; dkit does not ask for administrator rights, so \
                 remove it from Finder."
            ),
            "{wrapped}"
        );
        assert!(text.contains("Cannot be removed: Chat is running; quit it first."));
        assert!(!text.contains("can be freed") && !text.contains("would be held"));
        assert!(text.contains("The app"));
    }

    #[test]
    fn app_list_puts_removable_apps_first_and_says_why_others_are_not() {
        let apps = [
            app("Safari", "com.apple.Safari", Some("is part of macOS")),
            app("Chat", "com.example.chat", None),
            app(
                "Shared Tool With A Very Long Name Indeed",
                "com.example.a-very-long-identifier.that-goes-on.and-on.tool",
                Some(OWNER),
            ),
            app(
                "Player",
                "org.sample.player",
                Some("is running; quit it first"),
            ),
        ];
        let style = Style::plain();
        let text = render_apps(&apps, style);
        assert!(text.contains("4 found · 1 can be removed"));
        assert!(text.find("Chat").unwrap() < text.find("Safari").unwrap());
        assert!(text.contains("part of macOS"));
        assert!(text.contains("needs an administrator") && text.contains("running"));
        assert!(text.contains("dkit uninstall <app> --dry-run"));
        // The short reason comes from the mark, not from the wording.
        assert_eq!(short_reason(&apps[2]), "needs an administrator");
        assert_eq!(short_reason(&apps[3]), "running");
        assert_eq!(short_reason(&apps[0]), "part of macOS");
        assert_eq!(short_reason(&apps[1]), "");
        assert_eq!(why_not(&apps[1]), None);
        assert_eq!(why_not(&apps[0]).as_deref(), Some("is part of macOS"));
        assert!(text.lines().all(|l| columns(l) <= style.width), "{text}");
        assert!(text.lines().all(|l| l == l.trim_end()), "{text:?}");
        assert!(render_apps(&[], style).contains("No apps found."));
    }
}
