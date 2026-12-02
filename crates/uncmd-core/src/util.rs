/// Human-readable size: "999 B", "1.5 KB", "12.3 MB" (1 KB = 1024 B).
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", UNITS[unit])
    } else {
        format!("{v:.0} {}", UNITS[unit])
    }
}

/// A size with more precision (disk space): one decimal below 100 ("32.1 GB",
/// "953 GB"), and never below 1 of a unit ("900 MB", not "0.9 GB").
pub fn format_size_precise(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    // (99.96 would round up to "100.0": show it as "100".)
    if v < 99.95 {
        format!("{v:.1} {}", UNITS[unit])
    } else {
        format!("{v:.0} {}", UNITS[unit])
    }
}

/// Byte count with thousands separators: 1234567 -> "1 234 567".
pub fn format_bytes_exact(bytes: u64) -> String {
    let s = bytes.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(20 * 1024 * 1024), "20 MB");
        const GB: u64 = 1024 * 1024 * 1024;
        assert_eq!(format_size_precise(32 * GB + GB / 10), "32.1 GB");
        assert_eq!(format_size_precise(953 * GB), "953 GB");
        assert_eq!(format_size_precise(900 * 1024 * 1024), "900 MB");
        assert_eq!(format_size_precise(20 * 1024 * 1024), "20.0 MB");
        assert_eq!(format_size_precise(999), "999 B");
        assert_eq!(format_bytes_exact(1234567), "1 234 567");
        assert_eq!(format_bytes_exact(123), "123");
    }
}
