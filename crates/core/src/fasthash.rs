//! Fast-hashing HashMap / HashSet for point coordinates and small keys.
//!
//! SipHash resists HashDoS but is slow. Lookups of in-tile coordinates (line merging etc.) never
//! see attacker-controlled keys, so foldhash is used, with a fixed seed for deterministic
//! iteration order.

pub type HashMap<K, V> = std::collections::HashMap<K, V, foldhash::fast::FixedState>;
pub type HashSet<K> = std::collections::HashSet<K, foldhash::fast::FixedState>;
