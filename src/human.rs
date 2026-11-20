//! Numbers written the way people read them. One spelling everywhere: the command line, the
//! tray, logs and refusals all show a size the same way the web UI does.

/// Sizes the way drives are sold and Finder shows them (1 GB = 1,000,000,000 bytes), so a
/// 500 GB limit reads "500 GB" everywhere instead of "466 GB".
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", UNITS[i])
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_print_the_way_drives_are_sold() {
        assert_eq!(bytes(500_000_000_000), "500 GB");
        assert_eq!(bytes(1_500_000), "1.5 MB");
        assert_eq!(bytes(999), "999 B");
        assert_eq!(bytes(1000), "1.0 KB");
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1_000_000_000_000), "1.0 TB");
        assert_eq!(bytes(2_000_000_000_000_000), "2000 TB");
    }
}
