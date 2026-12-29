//! How much memory this computer has.

/// In bytes, if the system says.
pub fn total() -> Option<u64> {
    total_of(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

/// Of what `/proc/meminfo` says.
fn total_of(meminfo: &str) -> Option<u64> {
    let line = meminfo.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    kib.checked_mul(1024)
}

#[cfg(test)]
mod tests {
    use super::total_of;

    #[test]
    fn the_total_is_read_and_nothing_else_is_taken_for_it() {
        let said = "MemTotal:       13286912 kB\nMemFree:         9043000 kB\n";
        assert_eq!(total_of(said), Some(13_286_912 * 1024));
        for other in [
            "",
            "MemFree: 5 kB\n",
            "MemTotal: lots kB\n",
            "MemTotal: 5\n",
            "MemTotal: 99999999999999999999 kB\n",
            "MemTotal: 18446744073709551615 kB\n",
        ] {
            assert_eq!(total_of(other), None, "{other}");
        }
    }
}
