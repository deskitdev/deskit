//! The graphics processors, as the system reports them.
//!
//! - macOS: the `IOAccelerator` entries of `ioreg`, read-only and without
//!   any permission. On Apple silicon each has the chip's `model` name and
//!   `PerformanceStatistics`, whose `Device Utilization %` is how busy the
//!   GPU is and whose `In use system memory` is the memory taken by the work
//!   it is doing. Both were checked on an M4 Pro by running work on the GPU:
//!   the first went from 0 to 99 and back, and the second grew by the size
//!   of a buffer only while the running work used it.
//! - Linux: the files the `amdgpu` driver documents under
//!   `/sys/class/drm/cardN/device`: `gpu_busy_percent`,
//!   `mem_info_vram_used`, `mem_info_vram_total` and `product_name`. Other
//!   drivers give none of these, so their GPUs are not listed.
//! - Windows: not read.

use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::program;

const IOREG: &str = "/usr/sbin/ioreg";
const DRM: &str = "/sys/class/drm";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Gpu {
    /// As the system names it. `None` when it gives no name.
    pub name: Option<String>,
    /// How busy it is, 0–100.
    pub usage_percent: Option<f32>,
    /// Memory in use by the GPU. On a Mac, the shared memory taken by the
    /// work it is doing; on Linux, video memory in use.
    pub memory_used_bytes: Option<u64>,
    /// Its own video memory. `None` where it shares the machine's memory.
    pub memory_total_bytes: Option<u64>,
}

impl Gpu {
    fn says_something(&self) -> bool {
        self.name.is_some()
            || self.usage_percent.is_some()
            || self.memory_used_bytes.is_some()
            || self.memory_total_bytes.is_some()
    }
}

/// Every GPU this system reports something about. Empty when it reports
/// none.
pub(super) fn read() -> Vec<Gpu> {
    if cfg!(target_os = "macos") {
        let args = ["-r", "-c", "IOAccelerator", "-d", "1", "-w0"];
        program::run(IOREG, &args, None, program::LIMIT)
            .map(|registry| parse_accelerators(&registry.stdout))
            .unwrap_or_default()
    } else if cfg!(target_os = "linux") {
        read_drm(Path::new(DRM))
    } else {
        Vec::new()
    }
}

/// What `ioreg -r -c IOAccelerator -d 1 -w0` prints: one entry per GPU,
/// each as lines of `"Key" = value`, with the statistics as one dictionary
/// of `"Name"=number`.
pub(super) fn parse_accelerators(text: &str) -> Vec<Gpu> {
    text.split("+-o ")
        .skip(1)
        .map(|entry| {
            let property = |key: &str| {
                entry.lines().find_map(|line| {
                    let rest = line.trim_start().strip_prefix('"')?;
                    let (name, value) = rest.split_once("\" = ")?;
                    (name == key).then(|| value.trim())
                })
            };
            let name = property("model")
                .and_then(|value| value.strip_prefix('"')?.strip_suffix('"'))
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string);
            let statistics = property("PerformanceStatistics").unwrap_or_default();
            Gpu {
                name,
                usage_percent: number_in(statistics, "Device Utilization %")
                    .filter(|percent| *percent <= 100)
                    .map(|percent| percent as f32),
                memory_used_bytes: number_in(statistics, "In use system memory"),
                memory_total_bytes: None,
            }
        })
        .filter(Gpu::says_something)
        .collect()
}

/// A whole number in a dictionary `ioreg` prints on one line, as in
/// `{"Device Utilization %"=12,"In use system memory"=990625792}`. The key
/// must match in full: `In use system memory (driver)` is another figure.
fn number_in(dictionary: &str, key: &str) -> Option<u64> {
    let start = dictionary.find(&format!("\"{key}\"="))? + key.len() + 3;
    let digits: &str = &dictionary[start..];
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    digits[..end].parse().ok()
}

/// Reads each `cardN` under `dir`, laid out as the kernel lays out
/// `/sys/class/drm`. The connectors beside them (`card0-HDMI-A-1`) and the
/// render nodes are not GPUs of their own.
pub(super) fn read_drm(dir: &Path) -> Vec<Gpu> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut cards: Vec<(u32, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let number = name.to_str()?.strip_prefix("card")?.parse::<u32>().ok()?;
            Some((number, entry.path().join("device")))
        })
        .collect();
    cards.sort();
    let text = |device: &Path, file: &str| {
        let text = fs::read_to_string(device.join(file)).ok()?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    };
    let number = |device: &Path, file: &str| text(device, file)?.parse::<u64>().ok();
    cards
        .iter()
        .map(|(_, device)| Gpu {
            name: text(device, "product_name"),
            usage_percent: number(device, "gpu_busy_percent")
                .filter(|percent| *percent <= 100)
                .map(|percent| percent as f32),
            memory_used_bytes: number(device, "mem_info_vram_used"),
            // A card that states no video memory has none of its own.
            memory_total_bytes: number(device, "mem_info_vram_total").filter(|total| *total > 0),
        })
        .filter(Gpu::says_something)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ioreg -r -c IOAccelerator -d 1 -w0` on a MacBook Pro with an M4 Pro
    /// (macOS 26), with the one very long property cut short.
    const IOREG_M4_PRO: &str = include_str!("fixtures/ioreg-accelerator-m4-pro.txt");

    #[test]
    fn reads_what_this_mac_reported_about_its_gpu() {
        assert_eq!(
            parse_accelerators(IOREG_M4_PRO),
            [Gpu {
                name: Some("Apple M4 Pro".into()),
                usage_percent: Some(0.0),
                memory_used_bytes: Some(968_949_760),
                memory_total_bytes: None,
            }]
        );
    }

    #[test]
    fn a_mac_gpu_states_what_it_states_and_nothing_is_filled_in() {
        let entry = |properties: &str| {
            format!(
                "+-o AGXAcceleratorG99  <class AGXAcceleratorG99, id 0x1, registered>\n    {{\n{properties}    }}\n"
            )
        };
        let busy = entry(
            "      \"PerformanceStatistics\" = {\"In use system memory (driver)\"=0,\"Device Utilization %\"=99,\"Alloc system memory\"=3583852544,\"In use system memory\"=2128592896}\n      \"model\" = \"Apple M4 Pro\"\n",
        );
        assert_eq!(
            parse_accelerators(&busy),
            [Gpu {
                name: Some("Apple M4 Pro".into()),
                usage_percent: Some(99.0),
                memory_used_bytes: Some(2_128_592_896),
                memory_total_bytes: None,
            }]
        );
        // Statistics without a name, and a name without statistics.
        let unnamed = entry("      \"PerformanceStatistics\" = {\"Device Utilization %\"=7}\n");
        assert_eq!(parse_accelerators(&unnamed)[0].name, None);
        assert_eq!(parse_accelerators(&unnamed)[0].memory_used_bytes, None);
        let named = entry("      \"model\" = \"Some GPU\"\n");
        assert_eq!(parse_accelerators(&named)[0].usage_percent, None);
        // Only the figure under the driver's name is not memory in use.
        let driver_only = entry(
            "      \"PerformanceStatistics\" = {\"In use system memory (driver)\"=5,\"Device Utilization %\"=250}\n",
        );
        assert!(parse_accelerators(&driver_only).is_empty());
        // Two GPUs are two entries.
        assert_eq!(parse_accelerators(&format!("{busy}{named}")).len(), 2);
        for text in [
            "",
            "ioreg: no such class\n",
            &entry("      \"IOClass\" = \"X\"\n"),
        ] {
            assert!(parse_accelerators(text).is_empty(), "{text:?}");
        }
    }

    fn drm(cards: &[(&str, &[(&str, &str)])]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (card, files) in cards {
            let device = dir.path().join(card).join("device");
            fs::create_dir_all(&device).unwrap();
            for (file, content) in *files {
                fs::write(device.join(file), format!("{content}\n")).unwrap();
            }
        }
        dir
    }

    #[test]
    fn reads_the_files_the_amdgpu_driver_documents() {
        let dir = drm(&[
            (
                "card1",
                &[
                    ("gpu_busy_percent", "37"),
                    ("mem_info_vram_used", "1073741824"),
                    ("mem_info_vram_total", "8573157376"),
                    ("product_name", ""),
                ],
            ),
            // A connector and a card whose driver says nothing.
            ("card1-DP-1", &[("status", "connected")]),
            ("card0", &[("vendor", "0x8086")]),
            ("renderD128", &[("gpu_busy_percent", "5")]),
        ]);
        assert_eq!(
            read_drm(dir.path()),
            [Gpu {
                name: None,
                usage_percent: Some(37.0),
                memory_used_bytes: Some(1_073_741_824),
                memory_total_bytes: Some(8_573_157_376),
            }]
        );
        let named = drm(&[(
            "card0",
            &[
                ("product_name", "Example Pro W1"),
                ("gpu_busy_percent", "120"),
            ],
        )]);
        assert_eq!(
            read_drm(named.path()),
            [Gpu {
                name: Some("Example Pro W1".into()),
                usage_percent: None,
                memory_used_bytes: None,
                memory_total_bytes: None,
            }]
        );
        assert!(read_drm(drm(&[]).path()).is_empty());
        assert!(read_drm(Path::new("/no/such/folder")).is_empty());
    }
}
