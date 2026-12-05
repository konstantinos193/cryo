//! Privacy policy: the browser's shields.
//!
//! This context owns the answers to three questions, in one place: what a
//! URL loses before the engine fetches it (campaign parameters, known
//! redirect wrappers, an insecure scheme), which requests a page's scripts
//! may make (known tracker hosts), and what a document may learn about the
//! reader (canvas/WebGL noise, CPU and memory figures, GPC and DNT). The
//! engine is plumbing and never decides any of it: a live view asks
//! [`Shields::rewrite`] before a navigation starts, and the app injects the
//! script [`Shields::page_script`] builds.
//!
//! The settings are a snapshot per document — a page loaded before a switch
//! moved keeps the script it was born with — while navigation rewrites read
//! the current switches, so a change applies to the next link.

mod file;
mod script;
mod trackers;
mod url;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};

/// One switch in Settings → Privacy. The key is the stable name on the
/// settings route and in the wire row the page paints; renaming it is a
/// wire change, not a refactor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Switch {
    Trackers,
    Https,
    Parameters,
    Fingerprint,
    Gpc,
}

impl Switch {
    /// Every switch, in the order the settings page paints them.
    pub const ALL: [Switch; 5] = [
        Switch::Trackers,
        Switch::Https,
        Switch::Parameters,
        Switch::Fingerprint,
        Switch::Gpc,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Switch::Trackers => "trackers",
            Switch::Https => "https",
            Switch::Parameters => "parameters",
            Switch::Fingerprint => "fingerprint",
            Switch::Gpc => "gpc",
        }
    }

    /// The inverse of [`Switch::key`] for a name that reached the app from
    /// the settings route. Unknown names are `None`, never a guess.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }
}

/// What the shields do, as a value. `Copy` on purpose: one snapshot is what
/// a document is built with, and changing a switch never rewrites a live
/// page. Everything defaults on — a privacy browser that starts by asking
/// has already failed the person who did not read the question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    trackers: bool,
    https: bool,
    parameters: bool,
    fingerprint: bool,
    gpc: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            trackers: true,
            https: true,
            parameters: true,
            fingerprint: true,
            gpc: true,
        }
    }
}

impl Settings {
    pub fn get(self, switch: Switch) -> bool {
        match switch {
            Switch::Trackers => self.trackers,
            Switch::Https => self.https,
            Switch::Parameters => self.parameters,
            Switch::Fingerprint => self.fingerprint,
            Switch::Gpc => self.gpc,
        }
    }

    fn set(&mut self, switch: Switch, on: bool) {
        match switch {
            Switch::Trackers => self.trackers = on,
            Switch::Https => self.https = on,
            Switch::Parameters => self.parameters = on,
            Switch::Fingerprint => self.fingerprint = on,
            Switch::Gpc => self.gpc = on,
        }
    }

    /// Whether a document needs the injected script at all. With every
    /// switch involved off, a page pays nothing.
    fn needs_script(self) -> bool {
        self.trackers || self.fingerprint || self.gpc
    }
}

/// A URL the shields changed. The app loads `target` in place of the
/// navigation the engine was about to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rewrite {
    pub target: String,
}

/// What the settings page asked the shields: the current switches, or one
/// switch moved. The route carries a [`Switch`], never a display label or
/// a raw JSON payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Asked,
    Changed { switch: Switch, on: bool },
}

/// What the shields remember for this window, as opposed to what the
/// settings say: hosts whose `http` was upgraded, and hosts that then
/// refused to answer over `https`. Both are session facts.
#[derive(Default)]
struct Session {
    upgraded: HashSet<String>,
    failed: HashSet<String>,
}

/// The live shields: the current switches, the session's upgrade ledger,
/// and the file a change is remembered in (`None` in incognito). One
/// instance per window, passed by `Arc` into live views so a switch change
/// reaches the next navigation without rebuilding them.
pub struct Shields {
    settings: RwLock<Settings>,
    session: Mutex<Session>,
    file: Option<PathBuf>,
    /// Per-window noise seed. A site gets a stable canvas answer within
    /// this window and a different one in the next — which is the whole
    /// point of the deflection.
    seed: u32,
}

impl Shields {
    /// Shields remembered at `file`, or the defaults when there is no file
    /// (incognito) or it is missing, stale or corrupt. A profile that
    /// cannot be read is not a launch failure.
    pub fn open(file: Option<PathBuf>) -> Self {
        let settings = file.as_deref().and_then(file::load).unwrap_or_default();
        Self {
            settings: RwLock::new(settings),
            session: Mutex::new(Session::default()),
            file,
            seed: session_seed(),
        }
    }

    pub fn settings(&self) -> Settings {
        *self.settings.read().expect("privacy settings lock")
    }

    /// Move one switch and remember it. A write that fails is reported and
    /// the switch still holds for this window.
    pub fn set(&self, switch: Switch, on: bool) -> Settings {
        let settings = {
            let mut guard = self.settings.write().expect("privacy settings lock");
            guard.set(switch, on);
            *guard
        };
        if let Some(path) = &self.file {
            if let Err(e) = file::save(path, settings) {
                crate::report!("saving privacy settings: {e}");
            }
        }
        settings
    }

    /// What the engine should load instead of `raw`, if anything. One call
    /// applies every enabled protection in order: a known redirect wrapper
    /// first, then campaign parameters on whatever it unwrapped to, then
    /// the insecure scheme. `None` means the navigation is already the one
    /// the reader meant.
    pub fn rewrite(&self, raw: &str) -> Option<Rewrite> {
        let settings = self.settings();
        let mut target = raw.to_string();
        let mut changed = false;

        if settings.trackers {
            if let Some(unwrapped) = url::unwrap_redirect(&target) {
                target = unwrapped;
                changed = true;
            }
        }
        if settings.parameters {
            if let Some(cleaned) = url::clean(&target) {
                target = cleaned;
                changed = true;
            }
        }
        if settings.https {
            let mut session = self.session.lock().expect("privacy session lock");
            if let Some(upgraded) = url::upgrade(&target, |host| session.failed.contains(host)) {
                if let Some(host) = url::host_of(&upgraded) {
                    session.upgraded.insert(host);
                }
                target = upgraded;
                changed = true;
            }
        }

        changed.then_some(Rewrite { target })
    }

    /// The `http` address to retry after an upgraded navigation failed, and
    /// the signal to stop upgrading that host for the rest of the window.
    /// Only a transport failure counts: an answer over `https` (even an
    /// error status) is the site's, and a rejected certificate is a
    /// security answer, not a reason to fall back to plaintext.
    pub fn fallback(&self, failed_url: &str, transport: bool) -> Option<String> {
        if !transport {
            return None;
        }
        let mut parsed = ::url::Url::parse(failed_url).ok()?;
        if parsed.scheme() != "https" {
            return None;
        }
        let host = parsed
            .host_str()?
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let mut session = self.session.lock().expect("privacy session lock");
        if !session.upgraded.remove(&host) {
            return None;
        }
        session.failed.insert(host);
        if parsed.port() == Some(443) {
            parsed.set_port(None).ok()?;
        }
        parsed.set_scheme("http").ok()?;
        Some(parsed.to_string())
    }

    /// The document script this window's switches ask for, or `None` when
    /// every injected protection is off.
    pub fn page_script(&self) -> Option<String> {
        let settings = self.settings();
        settings
            .needs_script()
            .then(|| script::document(settings, self.seed))
    }

    /// Hosts the network layer refuses as third parties: the tracker
    /// list while "Block trackers" is on, nothing otherwise. The same
    /// list the document script matches, so both layers agree.
    pub fn blocked_hosts(&self) -> &'static [&'static str] {
        if self.settings().get(Switch::Trackers) {
            trackers::hosts()
        } else {
            &[]
        }
    }

    /// Cross-site cookies are how a tracker recognises one reader on
    /// every site; refusing them is part of blocking trackers, as Brave's
    /// shields and Tor Browser both do by default.
    pub fn blocks_third_party_cookies(&self) -> bool {
        self.settings().get(Switch::Trackers)
    }

    #[cfg(test)]
    fn with_seed(file: Option<PathBuf>, seed: u32) -> Self {
        let settings = file.as_deref().and_then(file::load).unwrap_or_default();
        Self {
            settings: RwLock::new(settings),
            session: Mutex::new(Session::default()),
            file,
            seed,
        }
    }
}

/// A per-window seed for the fingerprint noise. It is not a secret and
/// does not need to be: it only has to differ between windows, so two
/// sites cannot pool their canvases into one stable identifier.
fn session_seed() -> u32 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    (nanos ^ std::process::id().rotate_left(13) ^ 0x9e37_79b9) | 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("cryo-privacy-{name}-{}", std::process::id()))
    }

    fn shields(settings: Settings) -> Shields {
        let shields = Shields::with_seed(None, 7);
        for switch in Switch::ALL {
            shields.set(switch, settings.get(switch));
        }
        shields
    }

    #[test]
    fn switch_keys_round_trip_and_unknown_names_do_not() {
        for switch in Switch::ALL {
            assert_eq!(Switch::from_key(switch.key()), Some(switch));
        }
        assert_eq!(Switch::from_key("Trackers"), None);
        assert_eq!(Switch::from_key(""), None);
        assert_eq!(Switch::from_key("utm"), None);
    }

    #[test]
    fn every_switch_defaults_on_and_can_be_turned_off() {
        let mut settings = Settings::default();
        for switch in Switch::ALL {
            assert!(settings.get(switch), "{} is off by default", switch.key());
            settings.set(switch, false);
            assert!(!settings.get(switch));
        }
    }

    #[test]
    fn a_campaign_parameter_is_stripped_and_the_rest_of_the_url_survives() {
        let shields = shields(Settings::default());
        assert_eq!(
            shields
                .rewrite("https://news.test/a?utm_source=x&id=7#top")
                .map(|r| r.target),
            Some("https://news.test/a?id=7#top".to_string())
        );
        // Nothing to strip: the navigation is already the reader's.
        assert_eq!(shields.rewrite("https://news.test/a?id=7"), None);
    }

    #[test]
    fn a_known_redirect_wrapper_is_unwrapped_before_the_parameters_are_cleaned() {
        let shields = shields(Settings::default());
        let target = shields
            .rewrite("https://l.facebook.com/l.php?u=https%3A%2F%2Fnews.test%2Fa%3Futm_source%3Dfb")
            .expect("the wrapper is rewritten");
        assert_eq!(target.target, "https://news.test/a");
    }

    #[test]
    fn http_is_upgraded_unless_the_host_is_private() {
        let shields = shields(Settings::default());
        assert_eq!(
            shields.rewrite("http://example.test/x").map(|r| r.target),
            Some("https://example.test/x".to_string())
        );
        assert_eq!(
            shields.rewrite("http://localhost:8080/x").map(|r| r.target),
            None
        );
        assert_eq!(shields.rewrite("http://127.0.0.1/x"), None);
    }

    #[test]
    fn a_failed_upgrade_falls_back_once_and_that_host_is_not_upgraded_again() {
        let shields = shields(Settings::default());
        assert_eq!(
            shields.rewrite("http://old.test/x").map(|r| r.target),
            Some("https://old.test/x".to_string())
        );
        assert_eq!(
            shields.fallback("https://old.test/x", true),
            Some("http://old.test/x".to_string())
        );
        assert_eq!(shields.fallback("https://old.test/x", true), None);
        assert_eq!(shields.rewrite("http://old.test/x"), None);
    }

    #[test]
    fn a_certificate_or_an_http_answer_is_not_a_reason_to_downgrade() {
        let shields = shields(Settings::default());
        assert!(shields.rewrite("http://cert.test/").is_some());
        assert_eq!(shields.fallback("https://cert.test/", false), None);
        // The upgrade still stands, so a later reload tries https again.
        assert_eq!(
            shields.rewrite("http://cert.test/").map(|r| r.target),
            Some("https://cert.test/".to_string())
        );
    }

    #[test]
    fn switching_a_protection_off_leaves_that_rewrite_alone() {
        let mut settings = Settings::default();
        settings.set(Switch::Parameters, false);
        settings.set(Switch::Https, false);
        let shields = shields(settings);
        assert_eq!(shields.rewrite("http://news.test/a?utm_source=x"), None);
    }

    #[test]
    fn the_page_script_disappears_when_every_injected_protection_is_off() {
        let mut settings = Settings::default();
        let on = shields(settings);
        assert!(on.page_script().is_some());
        for switch in [Switch::Trackers, Switch::Fingerprint, Switch::Gpc] {
            settings.set(switch, false);
        }
        let off = shields(settings);
        assert!(off.page_script().is_none());
    }

    #[test]
    fn a_setting_survives_the_file_it_is_saved_in() {
        let path = file("roundtrip");
        let shields = Shields::with_seed(Some(path.clone()), 7);
        assert!(shields.settings().get(Switch::Fingerprint));
        shields.set(Switch::Fingerprint, false);
        let reopened = Shields::open(Some(path.clone()));
        assert!(!reopened.settings().get(Switch::Fingerprint));
        assert!(reopened.settings().get(Switch::Https));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_corrupt_or_future_file_leaves_the_defaults() {
        let path = file("corrupt");
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(
            Shields::open(Some(path.clone())).settings(),
            Settings::default()
        );
        std::fs::write(&path, br#"{"version":99}"#).unwrap();
        assert_eq!(
            Shields::open(Some(path.clone())).settings(),
            Settings::default()
        );
        let _ = std::fs::remove_file(path);
    }
}
