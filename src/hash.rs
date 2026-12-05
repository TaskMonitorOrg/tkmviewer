//! Jenkins one-at-a-time hash, as `tkm::jnkHsh` in LibTaskMonitor.
//! TkmReader uses it for device hashes (address + port as decimal string).

pub fn jnk_hsh(key: &str) -> u64 {
    let mut hash: u64 = 0;
    for b in key.bytes() {
        // C++ adds `(uint64_t) key[i]` where key is `const char*`: on the
        // platforms TaskMonitor targets char is signed on x86 and unsigned on
        // ARM. Device addresses are ASCII so both agree.
        hash = hash.wrapping_add(b as u64);
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash = hash.wrapping_add(hash << 15);
    hash
}

/// Device hash exactly as TkmReader's `Dispatcher::hashForDevice`.
pub fn device_hash(address: &str, port: u16) -> String {
    jnk_hsh(&format!("{address}{port}")).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_zero() {
        assert_eq!(jnk_hsh(""), 0);
    }

    #[test]
    fn matches_libtaskmonitor() {
        // Reference values printed by LibTaskMonitor 1.1.3's tkm::jnkHsh.
        assert_eq!(jnk_hsh("192.168.1.103357"), 6139247016990805004);
        assert_eq!(jnk_hsh("TkmViewerDEADBEEF"), 16677591180581631839);
        assert_eq!(device_hash("192.168.1.10", 3357), "6139247016990805004");
    }
}
