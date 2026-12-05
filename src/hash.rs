// SPDX-License-Identifier: GPL-3.0-or-later

//! Jenkins one-at-a-time hash, as `tkm::jnkHsh` in LibTaskMonitor.
//!
//! TkmReader uses it for device hashes (address + port as decimal string),
//! and the `Devices.Hash` column of the recording schema stores the result,
//! so it has to match the C++ implementation bit for bit.
//!
//! # See also
//! - Bob Jenkins, "A hash function for hash Table lookup":
//!   <https://burtleburtle.net/bob/hash/doobs.html> (one-at-a-time hash)
//! - [`crate::store`], which writes device hashes to the database.

/// Jenkins one-at-a-time hash of `key`, with 64-bit wrapping arithmetic.
///
/// # Arguments
/// * `key` - Text to hash; its UTF-8 bytes are mixed in order.
///
/// # Returns
/// The 64-bit hash. The empty string hashes to `0`.
///
/// # Examples
/// ```
/// assert_eq!(tkmviewer::hash::jnk_hsh(""), 0);
/// ```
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
///
/// # Arguments
/// * `address` - Host name or IP address as the user typed it.
/// * `port` - TCP port of the TaskMonitor server.
///
/// # Returns
/// [`jnk_hsh`] of `address` followed by the decimal port, as a decimal
/// string (the form stored in `Devices.Hash`).
///
/// # Examples
/// ```
/// assert_eq!(tkmviewer::hash::device_hash("192.168.1.10", 3357), "6139247016990805004");
/// ```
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
