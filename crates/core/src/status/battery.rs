//! The battery, as the system itself reports it.
//!
//! Every figure here is one the system states. Nothing is worked out from
//! others when the system leaves it out, so a field is absent rather than
//! estimated, and a machine with no battery reports none.
//!
//! - macOS: `pmset -g batt` for the charge, the state and the time the
//!   system shows its user, and the `AppleSmartBattery` entry of `ioreg`
//!   for the cycle count and capacities. Both are read-only and need no
//!   permission.
//! - Linux: the files under `/sys/class/power_supply`, as the kernel
//!   documents them.
//! - Windows: not read. The system call for it cannot be made without
//!   `unsafe`, which this workspace forbids.

use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::program;

const PMSET: &str = "/usr/bin/pmset";
const IOREG: &str = "/usr/sbin/ioreg";
const POWER_SUPPLY: &str = "/sys/class/power_supply";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Battery {
    /// 0–100, as the system shows it.
    pub charge_percent: f32,
    pub state: BatteryState,
    /// Whether the machine is running from the mains. `None` when the
    /// system does not say.
    pub on_mains: Option<bool>,
    /// The system's own estimate, while discharging.
    pub time_to_empty_secs: Option<u64>,
    /// The system's own estimate, while charging.
    pub time_to_full_secs: Option<u64>,
    pub cycle_count: Option<u32>,
    /// What a full charge holds now against what it held when new, as a
    /// percentage. Can read slightly above 100 on a new battery.
    pub health_percent: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BatteryState {
    Charging,
    Discharging,
    /// Full, on the mains.
    Full,
    /// On the mains and holding its charge below full.
    NotCharging,
    /// The system reports a battery but not what it is doing.
    Unknown,
}

/// Reads the battery from this system. `None` when there is none, when the
/// system does not report one, or on a system this cannot read it from.
pub(super) fn read() -> Option<Battery> {
    if cfg!(target_os = "macos") {
        let shown = program::run(PMSET, &["-g", "batt"], None, program::LIMIT).ok()?;
        let mut battery = parse_pmset(&shown.stdout)?;
        let args = ["-r", "-c", "AppleSmartBattery", "-w0"];
        if let Ok(registry) = program::run(IOREG, &args, None, program::LIMIT) {
            add_registry(&mut battery, &registry.stdout);
        }
        Some(battery)
    } else if cfg!(target_os = "linux") {
        read_power_supplies(Path::new(POWER_SUPPLY))
    } else {
        None
    }
}

/// What `pmset -g batt` prints:
///
/// ```text
/// Now drawing from 'Battery Power'
///  -InternalBattery-0 (id=22806627) 58%; discharging; 4:31 remaining present: true
/// ```
///
/// A tab, not a space, separates the name from the figures. A machine
/// without a battery prints the first line only.
pub(super) fn parse_pmset(text: &str) -> Option<Battery> {
    let line = text.lines().find(|line| line.contains("InternalBattery"))?;
    // The fields follow a tab; older systems used spaces.
    let fields = line.split_once('\t').map_or(line, |(_, fields)| fields);
    let mut parts = fields.split(';').map(str::trim);
    let percent = parts.find_map(|part| {
        let digits = part.rsplit(' ').next()?.strip_suffix('%')?;
        digits.parse::<f32>().ok()
    })?;
    if !(0.0..=100.0).contains(&percent) {
        return None;
    }
    let state_text = parts.next().unwrap_or_default();
    let rest: Vec<&str> = parts.collect();
    let state = match state_text {
        "charging" | "finishing charge" => BatteryState::Charging,
        "discharging" => BatteryState::Discharging,
        "charged" => BatteryState::Full,
        "AC attached" => BatteryState::NotCharging,
        _ => BatteryState::Unknown,
    };
    // `0:00 remaining` is printed when there is no figure yet as well as
    // when there is nothing left to wait for, so it is never an estimate.
    let remaining = rest
        .iter()
        .find_map(|part| clock(part.split(" remaining").next()?))
        .filter(|secs| *secs > 0);
    let source = text.lines().next().and_then(|first| {
        let name = first.split('\'').nth(1)?;
        Some(name == "AC Power")
    });
    Some(Battery {
        charge_percent: percent,
        state,
        on_mains: source,
        time_to_empty_secs: remaining.filter(|_| state == BatteryState::Discharging),
        time_to_full_secs: remaining.filter(|_| state == BatteryState::Charging),
        cycle_count: None,
        health_percent: None,
    })
}

/// `4:31` as seconds.
fn clock(text: &str) -> Option<u64> {
    let (hours, minutes) = text.trim().split_once(':')?;
    let (hours, minutes) = (hours.parse::<u64>().ok()?, minutes.parse::<u64>().ok()?);
    (minutes < 60).then_some(hours * 3_600 + minutes * 60)
}

/// Adds what the battery's registry entry says about its wear. The entry is
/// printed as lines of `"Key" = value`.
pub(super) fn add_registry(battery: &mut Battery, text: &str) {
    let number = |key: &str| {
        text.lines().find_map(|line| {
            let rest = line.trim_start().strip_prefix('"')?;
            let (name, value) = rest.split_once("\" = ")?;
            (name == key)
                .then(|| value.trim().parse::<u64>().ok())
                .flatten()
        })
    };
    battery.cycle_count = number("CycleCount").and_then(|count| u32::try_from(count).ok());
    // On Apple silicon `MaxCapacity` is a percentage of itself, always 100,
    // and the real figure is under the other name. On Intel it is the
    // figure, in the same unit as the design capacity.
    let full = number("AppleRawMaxCapacity")
        .or_else(|| number("MaxCapacity").filter(|capacity| *capacity > 100));
    battery.health_percent = health(full, number("DesignCapacity"));
}

fn health(full: Option<u64>, design: Option<u64>) -> Option<f32> {
    let (full, design) = (full?, design?);
    // A gauge that has lost its figures reports zeros; that is not wear.
    (full > 0 && design > 0).then_some((full as f64 / design as f64 * 100.0) as f32)
}

/// Reads the first system battery under `dir`, which is laid out as the
/// kernel lays out `/sys/class/power_supply`: one folder per supply, one
/// small text file per fact.
pub(super) fn read_power_supplies(dir: &Path) -> Option<Battery> {
    let mut supplies: Vec<_> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    supplies.sort();
    let text = |supply: &Path, file: &str| {
        let text = fs::read_to_string(supply.join(file)).ok()?;
        Some(text.trim().to_string())
    };
    let number = |supply: &Path, file: &str| text(supply, file)?.parse::<u64>().ok();
    let kind = |supply: &Path| text(supply, "type").unwrap_or_default();

    let supply = supplies.iter().find(|supply| {
        kind(supply) == "Battery"
            // A mouse or headset reports its own battery here too.
            && text(supply, "scope").as_deref() != Some("Device")
            && number(supply, "capacity").is_some()
    })?;
    let percent = number(supply, "capacity").filter(|percent| *percent <= 100)? as f32;
    let state = match text(supply, "status").as_deref() {
        Some("Charging") => BatteryState::Charging,
        Some("Discharging") => BatteryState::Discharging,
        Some("Full") => BatteryState::Full,
        Some("Not charging") => BatteryState::NotCharging,
        _ => BatteryState::Unknown,
    };
    let mains: Vec<bool> = supplies
        .iter()
        .filter(|supply| ["Mains", "USB"].contains(&kind(supply).as_str()))
        .filter_map(|supply| Some(number(supply, "online")? == 1))
        .collect();
    let on_mains = (!mains.is_empty()).then(|| mains.contains(&true));
    // Capacity is reported as charge or as energy, depending on the driver.
    let full = number(supply, "charge_full").or_else(|| number(supply, "energy_full"));
    let design =
        number(supply, "charge_full_design").or_else(|| number(supply, "energy_full_design"));
    Some(Battery {
        charge_percent: percent,
        state,
        on_mains,
        // Only where the driver states them. Zero means it does not.
        time_to_empty_secs: number(supply, "time_to_empty_now")
            .filter(|secs| *secs > 0 && state == BatteryState::Discharging),
        time_to_full_secs: number(supply, "time_to_full_now")
            .filter(|secs| *secs > 0 && state == BatteryState::Charging),
        // The kernel documents 0 as "not available".
        cycle_count: number(supply, "cycle_count")
            .filter(|count| *count > 0)
            .and_then(|count| u32::try_from(count).ok()),
        health_percent: health(full, design),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured on a MacBook Pro (Apple silicon, macOS 26) on battery.
    const PMSET_DISCHARGING: &str = "Now drawing from 'Battery Power'\n \
        -InternalBattery-0 (id=22806627)\t58%; discharging; 4:31 remaining present: true\n";

    /// The lines of that machine's `ioreg -r -c AppleSmartBattery -w0` that
    /// matter, with a few around them, shortened where they ran long.
    const IOREG_APPLE_SILICON: &str = r#"+-o AppleSmartBattery  <class AppleSmartBattery, id 0x100000b7e, registered, matched, active, busy 0 (1 ms), retain 9>
    {
      "PostChargeWaitSeconds" = 120
      "built-in" = Yes
      "CurrentCapacity" = 58
      "DeviceName" = "bq40z651"
      "TimeRemaining" = 281
      "AppleRawCurrentCapacity" = 3447
      "AvgTimeToFull" = 65535
      "ExternalConnected" = No
      "BatteryData" = {"Ra03"=39,"CycleCount"=36,"MaxCapacity"=100,"DesignCapacity"=6249,"Qmax"=(6707,6676,6725)}
      "BatteryInstalled" = Yes
      "NominalChargeCapacity" = 6388
      "FullyCharged" = No
      "DesignCycleCount9C" = 1000
      "MaxCapacity" = 100
      "Temperature" = 3053
      "IsCharging" = No
      "DesignCapacity" = 6249
      "CycleCount" = 36
      "AppleRawMaxCapacity" = 6236
    }
"#;

    #[test]
    fn reads_what_this_mac_printed_on_battery() {
        let mut battery = parse_pmset(PMSET_DISCHARGING).unwrap();
        assert_eq!(
            battery,
            Battery {
                charge_percent: 58.0,
                state: BatteryState::Discharging,
                on_mains: Some(false),
                time_to_empty_secs: Some(4 * 3_600 + 31 * 60),
                time_to_full_secs: None,
                cycle_count: None,
                health_percent: None,
            }
        );
        add_registry(&mut battery, IOREG_APPLE_SILICON);
        assert_eq!(battery.cycle_count, Some(36));
        let health = battery.health_percent.unwrap();
        assert!((health - 99.79).abs() < 0.01, "{health}");
    }

    #[test]
    fn reads_each_state_pmset_documents() {
        let line = |source: &str, fields: &str| {
            format!(
                "Now drawing from '{source}'\n -InternalBattery-0 (id=1234567)\t{fields} present: true\n"
            )
        };
        for (source, fields, state, mains, empty, full) in [
            (
                "AC Power",
                "80%; charging; 0:45 remaining",
                BatteryState::Charging,
                true,
                None,
                Some(2_700),
            ),
            (
                "AC Power",
                "99%; finishing charge; 0:10 remaining",
                BatteryState::Charging,
                true,
                None,
                Some(600),
            ),
            (
                "AC Power",
                "100%; charged; 0:00 remaining",
                BatteryState::Full,
                true,
                None,
                None,
            ),
            (
                "AC Power",
                "80%; AC attached; not charging",
                BatteryState::NotCharging,
                true,
                None,
                None,
            ),
            (
                "Battery Power",
                "57%; discharging; (no estimate)",
                BatteryState::Discharging,
                false,
                None,
                None,
            ),
            (
                "AC Power",
                "12%; charging; (no estimate)",
                BatteryState::Charging,
                true,
                None,
                None,
            ),
            (
                "Battery Power",
                "3%; discharging; 0:00 remaining",
                BatteryState::Discharging,
                false,
                None,
                None,
            ),
            (
                "Battery Power",
                "41%; something new; 1:05 remaining",
                BatteryState::Unknown,
                false,
                None,
                None,
            ),
        ] {
            let battery = parse_pmset(&line(source, fields)).unwrap();
            assert_eq!(
                (
                    battery.state,
                    battery.on_mains,
                    battery.time_to_empty_secs,
                    battery.time_to_full_secs
                ),
                (state, Some(mains), empty, full),
                "{fields}"
            );
        }
    }

    #[test]
    fn a_machine_with_no_battery_reports_none_and_nonsense_is_not_guessed_at() {
        for text in [
            "Now drawing from 'AC Power'\n",
            "",
            "pmset: command not understood\n",
            // A battery line with no usable charge.
            "Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\tcharging; 0:10 remaining\n",
            "Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t250%; charging;\n",
            // Another kind of supply is not this machine's battery.
            "Now drawing from 'UPS Power'\n -Back-UPS (id=9)\t100%; charging present: true\n",
        ] {
            assert_eq!(parse_pmset(text), None, "{text:?}");
        }
        // No registry entry, or one without the figures, adds nothing.
        let mut battery = parse_pmset(PMSET_DISCHARGING).unwrap();
        for text in [
            "",
            "    {\n      \"MaxCapacity\" = 100\n      \"DesignCapacity\" = 6249\n    }\n",
            "      \"AppleRawMaxCapacity\" = 0\n      \"DesignCapacity\" = 0\n",
            "      \"CycleCount\" = many\n      \"AppleRawMaxCapacity\" = 6000\n",
        ] {
            add_registry(&mut battery, text);
            assert_eq!((battery.cycle_count, battery.health_percent), (None, None));
        }
    }

    #[test]
    fn an_intel_mac_states_its_capacity_under_the_older_name() {
        let mut battery = parse_pmset(PMSET_DISCHARGING).unwrap();
        let text = "      \"MaxCapacity\" = 4816\n      \"DesignCapacity\" = 5088\n      \
                    \"CycleCount\" = 412\n";
        add_registry(&mut battery, text);
        assert_eq!(battery.cycle_count, Some(412));
        let health = battery.health_percent.unwrap();
        assert!((health - 94.65).abs() < 0.01, "{health}");
    }

    /// Builds a folder laid out like `/sys/class/power_supply`.
    fn supplies(entries: &[(&str, &[(&str, &str)])]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (supply, files) in entries {
            let folder = dir.path().join(supply);
            fs::create_dir_all(&folder).unwrap();
            for (file, content) in *files {
                fs::write(folder.join(file), format!("{content}\n")).unwrap();
            }
        }
        dir
    }

    #[test]
    fn reads_a_linux_battery_from_the_files_the_kernel_documents() {
        let dir = supplies(&[
            ("AC", &[("type", "Mains"), ("online", "0")]),
            (
                "BAT0",
                &[
                    ("type", "Battery"),
                    ("status", "Discharging"),
                    ("capacity", "73"),
                    ("cycle_count", "211"),
                    ("energy_full", "45000000"),
                    ("energy_full_design", "50000000"),
                    ("energy_now", "32850000"),
                    ("power_now", "9000000"),
                ],
            ),
            // A wireless mouse, which is not this machine's battery.
            (
                "hidpp_battery_0",
                &[
                    ("type", "Battery"),
                    ("scope", "Device"),
                    ("capacity", "20"),
                    ("status", "Discharging"),
                ],
            ),
        ]);
        assert_eq!(
            read_power_supplies(dir.path()),
            Some(Battery {
                charge_percent: 73.0,
                state: BatteryState::Discharging,
                on_mains: Some(false),
                // The driver gave no time, and none is worked out.
                time_to_empty_secs: None,
                time_to_full_secs: None,
                cycle_count: Some(211),
                health_percent: Some(90.0),
            })
        );

        let dir = supplies(&[
            ("ADP1", &[("type", "Mains"), ("online", "1")]),
            (
                "BAT1",
                &[
                    ("type", "Battery"),
                    ("status", "Charging"),
                    ("capacity", "40"),
                    ("cycle_count", "0"),
                    ("charge_full", "3900000"),
                    ("charge_full_design", "4000000"),
                    ("time_to_full_now", "1800"),
                    ("time_to_empty_now", "0"),
                ],
            ),
        ]);
        let battery = read_power_supplies(dir.path()).unwrap();
        assert_eq!(battery.state, BatteryState::Charging);
        assert_eq!(battery.on_mains, Some(true));
        assert_eq!(
            (battery.time_to_full_secs, battery.time_to_empty_secs),
            (Some(1_800), None)
        );
        assert_eq!(battery.cycle_count, None);
        assert_eq!(battery.health_percent, Some(97.5));
    }

    #[test]
    fn a_linux_machine_with_no_battery_or_half_a_report_is_not_filled_in() {
        // A desktop: mains only, or nothing at all.
        let desktop = supplies(&[("AC", &[("type", "Mains"), ("online", "1")])]);
        assert_eq!(read_power_supplies(desktop.path()), None);
        assert_eq!(read_power_supplies(supplies(&[]).path()), None);
        assert_eq!(read_power_supplies(Path::new("/no/such/folder")), None);
        // Only a peripheral's battery.
        let mouse = supplies(&[(
            "hidpp_battery_0",
            &[("type", "Battery"), ("scope", "Device"), ("capacity", "55")],
        )]);
        assert_eq!(read_power_supplies(mouse.path()), None);
        // A battery that states only its charge.
        let bare = supplies(&[(
            "BAT0",
            &[
                ("type", "Battery"),
                ("capacity", "88"),
                ("status", "Unknown"),
            ],
        )]);
        assert_eq!(
            read_power_supplies(bare.path()),
            Some(Battery {
                charge_percent: 88.0,
                state: BatteryState::Unknown,
                on_mains: None,
                time_to_empty_secs: None,
                time_to_full_secs: None,
                cycle_count: None,
                health_percent: None,
            })
        );
        // A charge that is not a percentage is not a reading.
        let odd = supplies(&[("BAT0", &[("type", "Battery"), ("capacity", "640")])]);
        assert_eq!(read_power_supplies(odd.path()), None);
    }
}
