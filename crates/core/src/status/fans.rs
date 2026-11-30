//! Fan speeds, where the system gives them without special rights.
//!
//! - Linux: the kernel's `hwmon` sensors, `fanN_input` in revolutions per
//!   minute, with `fanN_label` where the driver names the fan, as the
//!   kernel's hwmon sysfs documentation describes them.
//! - macOS: not read. The speeds are kept by the system management
//!   controller, which is reached only through a system call this workspace
//!   cannot make without `unsafe`, or through `powermetrics`, which needs
//!   administrator rights. No `ioreg` entry carries them.
//! - Windows: not read.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

const HWMON: &str = "/sys/class/hwmon";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fan {
    /// The fan, as the system names it.
    pub label: String,
    pub rpm: u32,
}

pub(super) fn read() -> Vec<Fan> {
    if cfg!(target_os = "linux") {
        read_hwmon(Path::new(HWMON))
    } else {
        Vec::new()
    }
}

/// Reads every fan under `dir`, laid out as the kernel lays out
/// `/sys/class/hwmon`: one `hwmonN` folder per chip with its `name`, and its
/// readings there or, for older drivers, in its `device` folder. Each is
/// labelled `<chip> <label>`, or `<chip> fanN` where the driver gives no
/// label, the way the temperatures from the same chips are named.
pub(super) fn read_hwmon(dir: &Path) -> Vec<Fan> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut chips: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let number = entry
                .file_name()
                .to_str()?
                .strip_prefix("hwmon")?
                .parse::<u32>()
                .ok()?;
            Some((number, entry.path()))
        })
        .collect();
    chips.sort();
    let text = |folder: &Path, file: &str| {
        let text = fs::read_to_string(folder.join(file)).ok()?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    };

    let mut fans = Vec::new();
    for (number, chip) in &chips {
        let chip_name = text(chip, "name").unwrap_or_else(|| format!("hwmon{number}"));
        for folder in [chip.clone(), chip.join("device")] {
            let Ok(files) = fs::read_dir(&folder) else {
                continue;
            };
            let mut inputs: Vec<u32> = files
                .flatten()
                .filter_map(|file| {
                    let name = file.file_name();
                    name.to_str()?
                        .strip_prefix("fan")?
                        .strip_suffix("_input")?
                        .parse::<u32>()
                        .ok()
                })
                .collect();
            inputs.sort_unstable();
            for fan in inputs {
                let Some(rpm) = text(&folder, &format!("fan{fan}_input"))
                    .and_then(|rpm| rpm.parse::<u32>().ok())
                else {
                    continue;
                };
                // The driver can say a reading is not to be trusted.
                if text(&folder, &format!("fan{fan}_fault")).as_deref() == Some("1") {
                    continue;
                }
                let label = text(&folder, &format!("fan{fan}_label"))
                    .unwrap_or_else(|| format!("fan{fan}"));
                fans.push(Fan {
                    label: format!("{chip_name} {label}"),
                    rpm,
                });
            }
        }
    }
    fans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("{content}\n")).unwrap();
        }
        dir
    }

    fn fan(label: &str, rpm: u32) -> Fan {
        Fan {
            label: label.into(),
            rpm,
        }
    }

    #[test]
    fn reads_fans_from_the_files_the_kernel_documents() {
        let dir = tree(&[
            ("hwmon0/name", "acpitz"),
            ("hwmon0/temp1_input", "27800"),
            ("hwmon2/name", "thinkpad"),
            ("hwmon2/fan1_input", "2105"),
            ("hwmon2/fan2_input", "0"),
            ("hwmon2/fan2_label", "Fan 2"),
            ("hwmon10/name", "nct6798"),
            ("hwmon10/fan10_input", "640"),
            ("hwmon10/fan2_input", "1180"),
            ("hwmon10/fan3_input", "3900"),
            ("hwmon10/fan3_fault", "1"),
            ("hwmon10/fan4_input", "unreadable"),
            // An older driver that keeps its readings one folder down.
            ("hwmon3/name", "dell_smm"),
            ("hwmon3/device/fan1_input", "4300"),
            ("hwmon3/device/fan1_label", "Processor Fan"),
        ]);
        assert_eq!(
            read_hwmon(dir.path()),
            [
                fan("thinkpad fan1", 2105),
                // A fan that has stopped is a reading of zero.
                fan("thinkpad Fan 2", 0),
                fan("dell_smm Processor Fan", 4300),
                fan("nct6798 fan2", 1180),
                fan("nct6798 fan10", 640),
            ]
        );
    }

    #[test]
    fn a_machine_whose_sensors_name_no_fan_has_none() {
        let dir = tree(&[("hwmon0/name", "coretemp"), ("hwmon0/temp1_input", "45000")]);
        assert!(read_hwmon(dir.path()).is_empty());
        assert!(read_hwmon(Path::new("/no/such/folder")).is_empty());
        // A chip with no name is still named by its folder.
        let unnamed = tree(&[("hwmon5/fan1_input", "900")]);
        assert_eq!(read_hwmon(unnamed.path()), [fan("hwmon5 fan1", 900)]);
    }
}
