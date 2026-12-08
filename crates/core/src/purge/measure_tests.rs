//! The found folders are measured together, once the search is over, and
//! the plan is the one measuring each by itself gave.

use std::fs;
use std::time::Duration;

use super::*;
use crate::fsutil::measure;

const DAY: Duration = Duration::from_secs(86_400);

/// A temporary home by its real path, so links in the temp folder's own
/// path (`/var` on a Mac) play no part.
fn home() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = real_path(dir.path()).unwrap();
    (dir, path)
}

fn file(home: &Path, relative: &str, len: usize) -> PathBuf {
    let path = home.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, vec![1u8; len]).unwrap();
    path
}

fn node_project(home: &Path, relative: &str, len: usize) -> PathBuf {
    file(home, &format!("{relative}/package.json"), 2);
    file(home, &format!("{relative}/node_modules/pkg/index.js"), len);
    home.join(relative).join("node_modules")
}

fn age(path: &Path, now: SystemTime, days: u32) {
    let when = now - DAY * days;
    if path.is_dir() {
        crate::env::set_modified(path, when);
    } else {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }
}

/// Several kinds, a project inside another, a build folder where none may
/// be, one on the keep list, one in a synced folder, an empty one, and a
/// file linked into two of them. Returns the keep list's entry.
fn fixture(home: &Path, now: SystemTime) -> PathBuf {
    let old = node_project(home, "code/web", 40_000);
    file(home, "code/web/.next/build-manifest.json", 3_000);
    file(home, "code/web/.turbo/cache/x", 500);
    for path in [
        old.join("pkg/index.js"),
        home.join("code/web/package.json"),
        home.join("code/web/.next/build-manifest.json"),
        home.join("code/web/.turbo/cache/x"),
    ] {
        age(&path, now, 60);
    }
    file(home, "code/tool/Cargo.toml", 2);
    file(home, "code/tool/target/CACHEDIR.TAG", 2);
    file(home, "code/tool/target/debug/deps/a.rlib", 9_000);
    file(home, "code/tool/target/debug/deps/b.rlib", 7_000);
    file(home, "code/api/.venv/pyvenv.cfg", 2);
    file(home, "code/api/.venv/lib/site.py", 1_200);
    file(home, "code/api/.pytest_cache/CACHEDIR.TAG", 2);
    file(home, "code/shop/composer.json", 2);
    file(home, "code/shop/vendor/autoload.php", 2);
    file(home, "code/shop/vendor/composer/installed.json", 2);
    // A project inside another: both are found.
    node_project(home, "code/mono", 5_000);
    node_project(home, "code/mono/packages/app", 6_000);
    // Installed, with nothing in it yet: measured by its own timestamp.
    file(home, "code/empty/package.json", 2);
    fs::create_dir_all(home.join("code/empty/node_modules")).unwrap();
    age(&home.join("code/empty/package.json"), now, 90);
    age(&home.join("code/empty/node_modules"), now, 90);
    // A file linked into two build folders counts in each.
    let shared = file(home, "code/mono/node_modules/pkg/shared.bin", 8_000);
    fs::hard_link(&shared, home.join("code/tool/target/debug/shared.bin")).unwrap();
    // Refused: too close to the top of the home folder, on the keep list,
    // and in a folder Dropbox keeps in sync.
    file(home, "package.json", 2);
    file(home, "node_modules/pkg/index.js", 1_000);
    node_project(home, "code/kept", 1_000);
    node_project(home, "Dropbox/site", 1_000);
    home.join("code/kept")
}

/// The plan as it was made before the found folders were measured
/// together: each one measured by itself as the search met it.
fn one_by_one(roots: &[PathBuf], env: &Env, options: &Options, now: SystemTime) -> Plan {
    let mut real_roots = Vec::new();
    for path in roots {
        let real = root(env, path).unwrap();
        if !real_roots.contains(&real) {
            real_roots.push(real);
        }
    }
    let mut plan = Plan {
        roots: real_roots.clone(),
        min_idle_days: options.min_idle_days,
        total_bytes: 0,
        item_count: 0,
        found: Vec::new(),
        skipped: Vec::new(),
        unreadable: Vec::new(),
    };
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let cloud = Cloud::detect(env);
    for root in &real_roots {
        let mut pending = vec![(root.clone(), 0usize)];
        while let Some((dir, depth)) = pending.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        plan.unreadable.push(dir);
                    }
                    continue;
                }
            };
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    continue;
                }
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let path = entry.path();
                if let Some(synced) = cloud.covering(&path) {
                    if seen.insert(path.clone()) {
                        plan.skipped.push(Skipped {
                            path,
                            reason: format!("{}, so it was not looked in", synced.reason()),
                            synced_by: Some(synced.service),
                        });
                    }
                    continue;
                }
                if let Some(kind) = Kind::named(&name) {
                    if kind.matches(&path) && seen.insert(path.clone()) {
                        consider_alone(&mut plan, kind, path, env, options, now);
                    }
                    continue;
                }
                let system = dir == env.home() && SYSTEM_TOP.contains(&name.as_ref());
                if name.starts_with('.') || system || depth >= options.max_depth {
                    continue;
                }
                pending.push((path, depth + 1));
            }
        }
    }
    plan.found
        .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    plan.skipped.sort_by(|a, b| a.path.cmp(&b.path));
    plan.unreadable.sort();
    for found in plan.found.iter().filter(|found| found.selected) {
        plan.total_bytes += found.bytes;
        plan.item_count += 1;
    }
    plan
}

fn consider_alone(
    plan: &mut Plan,
    kind: &'static Kind,
    path: PathBuf,
    env: &Env,
    options: &Options,
    now: SystemTime,
) {
    let refused = location(env, &path).err().or_else(|| env.kept(&path));
    if let Some(reason) = refused {
        plan.skipped.push(Skipped {
            path,
            reason: reason.to_string(),
            synced_by: None,
        });
        return;
    }
    let Some(project) = path.parent().map(Path::to_path_buf) else {
        return;
    };
    let measured = measure(&path);
    let idle_days = last_active(&project, measured.newest)
        .map(|active| now.duration_since(active).unwrap_or_default())
        .map(|idle| idle.as_secs() / 86_400);
    let selected = options.min_idle_days == 0
        || idle_days.is_some_and(|days| days >= u64::from(options.min_idle_days));
    plan.found.push(Found {
        kind: kind.id,
        name: kind.name,
        path,
        project,
        recovery: kind.recovery,
        bytes: measured.bytes,
        file_count: measured.file_count,
        idle_days,
        selected,
    });
}

fn measured_here() -> Vec<PathBuf> {
    MEASURED.with_borrow_mut(std::mem::take)
}

#[test]
fn the_plan_is_the_one_measuring_each_folder_alone_gave() {
    let (_dir, home) = home();
    let now = SystemTime::now();
    let kept = fixture(&home, now);
    let env = Env::new(&home).with_keep([kept]);
    let roots = [home.join("code"), home.clone()];

    for min_idle_days in [0, 30] {
        let options = Options {
            min_idle_days,
            ..Options::default()
        };
        let together = plan(&roots, &env, &options, now).unwrap();
        let alone = one_by_one(&roots, &env, &options, now);
        assert_eq!(format!("{together:#?}"), format!("{alone:#?}"));

        // The fixture is what it says: every kind of case is in it.
        let found: Vec<String> = together
            .found
            .iter()
            .map(|f| f.path.strip_prefix(&home).unwrap().display().to_string())
            .collect();
        assert_eq!(found.len(), 10, "{found:?}");
        assert_eq!(together.skipped.len(), 3);
        let empty = together
            .found
            .iter()
            .find(|f| f.path.ends_with("code/empty/node_modules"))
            .unwrap();
        assert_eq!((empty.bytes, empty.file_count), (0, 0));
        assert_eq!(empty.idle_days, Some(90));
        assert!(together.found.iter().any(|f| f.selected));
        if min_idle_days > 0 {
            assert!(together.found.iter().any(|f| !f.selected));
        }
    }
}

#[test]
fn a_refused_or_synced_folder_is_never_measured() {
    let (_dir, home) = home();
    let now = SystemTime::now();
    let kept = fixture(&home, now);
    let env = Env::new(&home).with_keep([kept]);
    let options = Options {
        min_idle_days: 0,
        ..Options::default()
    };
    measured_here();

    let plan = plan(std::slice::from_ref(&home), &env, &options, now).unwrap();

    let mut measured = measured_here();
    measured.sort();
    let mut found: Vec<PathBuf> = plan.found.iter().map(|f| f.path.clone()).collect();
    found.sort();
    // Each found folder measured once, and nothing else.
    assert_eq!(measured, found);
    for refused in [
        "node_modules",
        "code/kept/node_modules",
        "Dropbox/site/node_modules",
    ] {
        let refused = home.join(refused);
        assert!(!measured.contains(&refused), "{}", refused.display());
    }
    let skipped: Vec<&Path> = plan.skipped.iter().map(|s| s.path.as_path()).collect();
    assert_eq!(
        skipped,
        [
            home.join("Dropbox"),
            home.join("code/kept/node_modules"),
            home.join("node_modules"),
        ]
    );
}

#[test]
fn the_search_is_said_and_then_the_measuring() {
    let (_dir, home) = home();
    let now = SystemTime::now();
    let kept = fixture(&home, now);
    let env = Env::new(&home).with_keep([kept]);
    let options = Options {
        min_idle_days: 0,
        ..Options::default()
    };
    let mut searched = Vec::new();
    let mut measuring = Vec::new();

    let plan = plan_with_steps(
        std::slice::from_ref(&home),
        &env,
        &options,
        now,
        &mut |step| match step {
            Step::Searching(dir) => {
                assert!(measuring.is_empty(), "searching after measuring began");
                searched.push(dir.to_path_buf());
            }
            Step::Measuring { folders, files } => measuring.push((folders, files)),
        },
    )
    .unwrap();

    assert_eq!(searched.first(), Some(&home));
    assert!(searched.contains(&home.join("code/mono/packages/app")));
    // Said at least once, as measuring starts, with only what may be listed.
    assert_eq!(measuring.first(), Some(&(plan.found.len(), 0)));
    assert!(measuring.iter().all(|(folders, _)| *folders == 10));
    assert!(measuring.windows(2).all(|pair| pair[0].1 <= pair[1].1));
    let files: u64 = plan.found.iter().map(|f| f.file_count).sum();
    assert!(measuring.iter().all(|(_, read)| *read <= files));

    // The older form hears the same search and nothing of the measuring.
    let mut dirs = Vec::new();
    plan_with_progress(
        std::slice::from_ref(&home),
        &env,
        &options,
        now,
        &mut |dir| dirs.push(dir.to_path_buf()),
    )
    .unwrap();
    assert_eq!(dirs, searched);
}

#[test]
fn with_nothing_found_nothing_is_measured_or_said_about_measuring() {
    let (_dir, home) = home();
    file(&home, "code/notes/readme.txt", 10);
    // Named like a build folder, without the proof.
    file(&home, "code/notes/node_modules/x.js", 10);
    measured_here();
    let mut steps = Vec::new();

    let plan = plan_with_steps(
        std::slice::from_ref(&home),
        &Env::new(&home),
        &Options::default(),
        SystemTime::now(),
        &mut |step| {
            if let Step::Measuring { folders, files } = step {
                steps.push((folders, files));
            }
        },
    )
    .unwrap();

    assert!(plan.found.is_empty());
    assert!(steps.is_empty());
    assert!(measured_here().is_empty());
}
