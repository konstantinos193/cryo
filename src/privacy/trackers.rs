//! The compiled-in tracker host list. One file, one question: which hosts
//! belong to companies whose business is watching people across sites?
//!
//! The list is a small curated set, not EasyPrivacy. It is what the
//! request firewall and the redirect unwrapper can act on honestly without
//! the engine exposing subresource interception; see `privacy/script.rs`.
//! The matching itself lives in the document script (`request_firewall.js`)
//! because that is where the requests are refused.

use std::sync::OnceLock;

/// Comments and blank lines are the file's own; `#` never names a host.
const LIST: &str = include_str!("trackers.txt");

/// Every host, for the document script's wire form. Built once: the file
/// is compiled in, so this is parsing a constant, not a load.
pub(super) fn hosts() -> &'static [&'static str] {
    static HOSTS: OnceLock<Vec<&'static str>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        LIST.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| line.trim_end_matches('.'))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_sorted_unique_and_free_of_wire_noise() {
        let hosts = hosts();
        assert!(hosts.len() > 50, "the list stopped being a list");
        let mut sorted = hosts.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, hosts, "the list is not sorted and unique");
        for host in hosts {
            assert!(!host.contains(' ') && !host.contains('/'), "{host}");
            assert!(!host.starts_with('.') && !host.starts_with('#'), "{host}");
        }
    }
}
