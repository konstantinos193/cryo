//! URL policy at the navigation boundary. Three independent edits, each
//! of which can stand alone: unwrap a redirector whose whole job is to
//! count the click, drop campaign parameters that never change the
//! document, and move an insecure navigation to `https` when the host can
//! plausibly answer it.
//!
//! Nothing here fetches, follows a redirect, or trusts a matching host to
//! be reachable. It answers "what should the engine load instead"; the
//! engine's answer still decides whether that address exists.

use url::Url;

/// Query keys that carry a campaign, a click id, or an email's recipient —
/// never a choice the page's content depends on. Matched after the key is
/// percent-decoded and lowercased, so `utm%5Fsource` is the same key.
const TRACKING_KEYS: &[&str] = &[
    "fbclid",
    "gclid",
    "dclid",
    "gbraid",
    "wbraid",
    "msclkid",
    "twclid",
    "ttclid",
    "yclid",
    "li_fat_id",
    "igshid",
    "mc_cid",
    "mc_eid",
    "mkt_tok",
    "_hsenc",
    "_hsmi",
    "hsctatracking",
    "_openstat",
    "rb_clickid",
    "s_cid",
    "vero_conv",
    "vero_id",
    "wickedid",
    "oly_enc_id",
    "oly_anon_id",
    "elqtrackid",
    "elqtrack",
    "spmailingid",
    "spuserid",
    "spjobid",
    "spreportid",
    "sc_campaign",
    "sc_channel",
    "sc_content",
    "sc_medium",
    "sc_outcome",
    "sc_geo",
    "sc_country",
    "trk",
    "trkcampaign",
    "pk_campaign",
    "pk_kwd",
    "mtm_campaign",
    "mtm_source",
    "mtm_medium",
    "mtm_content",
    "mtm_term",
    "piwik_campaign",
    "matomo_campaign",
];

/// `raw` with known tracking parameters removed, or `None` when there is
/// nothing to remove. Every other byte of the query, and the fragment, is
/// kept as the site wrote it — a signature or a filter value must not be
/// re-encoded on its way past us.
pub fn clean(raw: &str) -> Option<String> {
    let mut parsed = Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let query = parsed.query()?;
    let kept = strip_query(query);
    if kept == query {
        return None;
    }
    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        parsed.set_query(Some(&kept));
    }
    Some(parsed.to_string())
}

fn strip_query(query: &str) -> String {
    let mut kept = Vec::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let key = pair.split('=').next().unwrap_or(pair);
        if is_tracking_key(&decode_key(key)) {
            continue;
        }
        kept.push(pair);
    }
    kept.join("&")
}

fn is_tracking_key(key: &str) -> bool {
    // `utm_*` is a family, not a list: new campaigns invent new suffixes
    // every year and they all mean the same thing.
    key.starts_with("utm_") || TRACKING_KEYS.contains(&key)
}

/// Percent-decode a query key, treating `+` as space. Keys are ASCII in
/// practice; a byte outside ASCII is kept as that byte, never dropped, so
/// an unusual key simply does not match the list.
fn decode_key(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(hi), Some(lo)) => {
                    out.push(char::from(hi * 16 + lo));
                    i += 3;
                }
                _ => {
                    out.push('%');
                    i += 1;
                }
            },
            byte => {
                out.push(char::from(byte));
                i += 1;
            }
        }
    }
    out.to_ascii_lowercase()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// The target hidden inside a link that exists only to count the click.
/// The match is exact about host and path: `google.com/url` is a
/// redirector, `google.com/search` is the search the reader asked for and
/// must keep its `q`.
pub fn unwrap_redirect(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let target = match host.as_str() {
        "l.facebook.com" | "lm.facebook.com" if parsed.path() == "/l.php" => param(&parsed, &["u"]),
        "out.reddit.com" => param(&parsed, &["url"]),
        "href.li" => parsed
            .query_pairs()
            .next()
            .map(|(target, _)| target.into_owned()),
        "www.google.com" | "google.com" if parsed.path() == "/url" => param(&parsed, &["q", "url"]),
        "duckduckgo.com" | "www.duckduckgo.com" if parsed.path() == "/l/" => {
            param(&parsed, &["uddg"])
        }
        "www.youtube.com" | "youtube.com" | "m.youtube.com" if parsed.path() == "/redirect" => {
            param(&parsed, &["q"])
        }
        _ => None,
    }?;
    let target = Url::parse(target.trim()).ok()?;
    matches!(target.scheme(), "http" | "https").then(|| target.to_string())
}

fn param(parsed: &Url, keys: &[&str]) -> Option<String> {
    parsed
        .query_pairs()
        .find(|(key, _)| keys.iter().any(|want| *want == key.as_ref()))
        .map(|(_, value)| value.into_owned())
}

/// `raw` over `https`, or `None` when it is not `http`, its host is one
/// only this machine can answer, or `failed` says this window already
/// watched an upgraded request time out.
pub fn upgrade(raw: &str, failed: impl Fn(&str) -> bool) -> Option<String> {
    let mut parsed = Url::parse(raw).ok()?;
    if parsed.scheme() != "http" {
        return None;
    }
    let host = parsed
        .host_str()?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() || local(&host) || failed(&host) {
        return None;
    }
    if parsed.port() == Some(80) {
        parsed.set_port(None).ok()?;
    }
    parsed.set_scheme("https").ok()?;
    Some(parsed.to_string())
}

/// The host a URL names, normalized the way the tracker list is. Used to
/// remember which hosts this window upgraded.
pub fn host_of(raw: &str) -> Option<String> {
    Url::parse(raw)
        .ok()?
        .host_str()
        .map(|host| host.trim_end_matches('.').to_ascii_lowercase())
}

/// Hosts where an `https` attempt says nothing about the public web: this
/// machine's own services, a router's name, and Tor's names.
/// Upgrading them is a broken page with no upside.
fn local(host: &str) -> bool {
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".onion")
    {
        return true;
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    match bare.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            let segments = ip.segments();
            ip.is_loopback()
                || ip.is_unspecified()
                || (segments[0] & 0xfe00) == 0xfc00
                || (segments[0] & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_campaign_family_goes_and_the_content_parameters_stay() {
        let cleaned =
            clean("https://shop.test/item?size=42&utm_source=news&UTM_Campaign=x&fbclid=abc&id=9");
        assert_eq!(
            cleaned.as_deref(),
            Some("https://shop.test/item?size=42&id=9")
        );
    }

    #[test]
    fn the_query_is_rebuilt_from_the_sites_own_bytes() {
        let cleaned = clean("https://shop.test/a?sig=a%2Bb%20c&utm_medium=mail&x=%zz");
        assert_eq!(
            cleaned.as_deref(),
            Some("https://shop.test/a?sig=a%2Bb%20c&x=%zz")
        );
    }

    #[test]
    fn a_percent_encoded_key_is_still_recognised() {
        assert_eq!(
            clean("https://a.test/?utm%5Fsource=x").as_deref(),
            Some("https://a.test/")
        );
        assert_eq!(
            clean("https://a.test/?%55TM_Source=x").as_deref(),
            Some("https://a.test/")
        );
    }

    #[test]
    fn a_query_that_is_only_tracking_loses_its_question_mark() {
        assert_eq!(
            clean("https://a.test/page?utm_source=x#part").as_deref(),
            Some("https://a.test/page#part")
        );
    }

    #[test]
    fn a_url_with_nothing_to_clean_is_left_alone() {
        for url in [
            "https://a.test/",
            "https://a.test/?q=utm_source",
            "https://a.test/#utm_source=x",
            "mailto:a@b.test?subject=utm_source",
            "https://a.test/?a=1&b=2",
        ] {
            assert_eq!(clean(url), None, "changed {url}");
        }
    }

    #[test]
    fn a_duplicate_key_is_removed_in_every_position() {
        assert_eq!(
            clean("https://a.test/?utm_source=a&x=1&utm_source=b").as_deref(),
            Some("https://a.test/?x=1")
        );
    }

    #[test]
    fn the_known_redirectors_hand_back_their_target() {
        for (wrapper, target) in [
            (
                "https://l.facebook.com/l.php?u=https%3A%2F%2Fnews.test%2Fa%3Fb%3D1",
                "https://news.test/a?b=1",
            ),
            (
                "https://out.reddit.com/t3_x?url=https%3A%2F%2Fnews.test%2Fa",
                "https://news.test/a",
            ),
            (
                "https://www.google.com/url?q=https://news.test/a&sa=D",
                "https://news.test/a",
            ),
            (
                "https://duckduckgo.com/l/?uddg=https%3A%2F%2Fnews.test%2Fa",
                "https://news.test/a",
            ),
            (
                "https://www.youtube.com/redirect?q=https://news.test/a",
                "https://news.test/a",
            ),
        ] {
            assert_eq!(
                unwrap_redirect(wrapper).as_deref(),
                Some(target),
                "for {wrapper}"
            );
        }
    }

    #[test]
    fn a_search_or_a_normal_link_is_not_a_redirector() {
        for url in [
            "https://www.google.com/search?q=https://news.test",
            "https://www.youtube.com/watch?v=x&q=https://news.test",
            "https://example.test/?u=https://news.test",
            "https://href.li/",
            "https://l.facebook.com/l.php?u=javascript:alert(1)",
        ] {
            assert_eq!(unwrap_redirect(url), None, "unwrapped {url}");
        }
    }

    #[test]
    fn http_is_upgraded_and_its_port_80_is_dropped() {
        assert_eq!(
            upgrade("http://a.test:80/x?q=1#f", |_| false).as_deref(),
            Some("https://a.test/x?q=1#f")
        );
        assert_eq!(
            upgrade("http://a.test:8080/x", |_| false).as_deref(),
            Some("https://a.test:8080/x")
        );
        assert_eq!(upgrade("https://a.test/x", |_| false), None);
    }

    #[test]
    fn local_and_private_hosts_are_not_upgraded() {
        for url in [
            "http://localhost/",
            "http://app.localhost/",
            "http://router.local/",
            "http://127.0.0.1/",
            "http://192.168.1.1/",
            "http://10.0.0.4/",
            "http://172.16.5.5/",
            "http://169.254.1.1/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://x.onion/",
        ] {
            assert_eq!(upgrade(url, |_| false), None, "upgraded {url}");
        }
        assert!(upgrade("http://8.8.8.8/", |_| false).is_some());
    }

    #[test]
    fn a_host_this_window_already_failed_is_not_upgraded_again() {
        assert_eq!(upgrade("http://a.test/", |host| host == "a.test"), None);
    }

    #[test]
    fn the_host_is_normalized_for_matching() {
        assert_eq!(host_of("https://A.Test./x"), Some("a.test".to_string()));
        assert_eq!(host_of("file:///x"), None);
    }
}
