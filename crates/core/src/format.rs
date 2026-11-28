//! Human-readable formatting shared by every front end.

const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];

/// How many bytes make a KB on this system, and so on up. People check these
/// numbers against what their system shows, and systems disagree: Windows
/// Explorer counts in 1024s, while Finder and the Linux desktops count in
/// 1000s. Tests build sizes from this so they read the same everywhere.
pub const BASE: u64 = if cfg!(windows) { 1024 } else { 1000 };

/// Formats a byte count the way this system's own file manager does.
pub fn bytes(n: u64) -> String {
    bytes_in(n, BASE)
}

fn bytes_in(n: u64, base: u64) -> String {
    if n < base {
        return format!("{n} B");
    }
    let step = base as f64;
    let mut value = n as f64;
    let mut unit = 0;
    while value >= step && unit < UNITS.len() - 1 {
        value /= step;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Formats a duration in seconds as `3d 4h 12m`.
pub fn duration(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let minutes = (secs % 3_600) / 60;
    match (days, hours) {
        (0, 0) => format!("{minutes}m"),
        (0, _) => format!("{hours}h {minutes}m"),
        _ => format!("{days}d {hours}h {minutes}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes() {
        assert_eq!(bytes_in(0, 1024), "0 B");
        assert_eq!(bytes_in(1023, 1024), "1023 B");
        assert_eq!(bytes_in(1024, 1024), "1.0 KB");
        assert_eq!(bytes_in(1536, 1024), "1.5 KB");
        assert_eq!(bytes_in(150 * 1024 * 1024, 1024), "150 MB");
        assert_eq!(bytes_in(u64::MAX, 1024), "16384 PB");

        assert_eq!(bytes_in(999, 1000), "999 B");
        assert_eq!(bytes_in(1000, 1000), "1.0 KB");
        assert_eq!(bytes_in(1500, 1000), "1.5 KB");
        assert_eq!(bytes_in(150_000_000, 1000), "150 MB");
        assert_eq!(bytes_in(u64::MAX, 1000), "18447 PB");
    }

    #[test]
    fn counts_the_way_the_system_does() {
        // The same disk reads 392 GB in Explorer and 421 GB in Finder.
        let free = 421_200_000_000;
        assert_eq!(bytes_in(free, 1024), "392 GB");
        assert_eq!(bytes_in(free, 1000), "421 GB");
        assert_eq!(bytes(BASE.pow(3)), "1.0 GB");
        assert_eq!(BASE, if cfg!(windows) { 1024 } else { 1000 });
    }

    #[test]
    fn formats_duration() {
        assert_eq!(duration(59), "0m");
        assert_eq!(duration(3_660), "1h 1m");
        assert_eq!(duration(90_000), "1d 1h 0m");
    }
}
