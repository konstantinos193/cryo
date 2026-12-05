//! Builds the one script a content document runs before its own code. The
//! script is assembled from three small files so each protection can be
//! read, reviewed and tested on its own, and the tracker list is spliced
//! in from the same file the Rust matcher reads — one list, two consumers,
//! no hand-copied JSON to drift.

use super::{trackers, Settings};

const SIGNALS: &str = include_str!("gpc.js");
const FINGERPRINT: &str = include_str!("fingerprint.js");
const FIREWALL: &str = include_str!("request_firewall.js");

pub(super) fn document(settings: Settings, seed: u32) -> String {
    let hosts = if settings.get(super::Switch::Trackers) {
        serde_json::to_string(trackers::hosts()).expect("a host list serializes as JSON")
    } else {
        "[]".to_string()
    };
    let config = format!("{{\"seed\":{seed},\"trackers\":{hosts}}}");

    let mut js = String::with_capacity(
        config.len() + SIGNALS.len() + FINGERPRINT.len() + FIREWALL.len() + 256,
    );
    js.push_str("(function(){\"use strict\";\nvar CFG = ");
    js.push_str(&config);
    js.push_str(";\n");
    if settings.get(super::Switch::Gpc) {
        js.push_str(SIGNALS);
        js.push('\n');
        js.push_str("installPrivacySignals();\n");
    }
    if settings.get(super::Switch::Fingerprint) {
        js.push_str(FINGERPRINT);
        js.push('\n');
        js.push_str("installFingerprintProtection(CFG);\n");
    }
    if settings.get(super::Switch::Trackers) {
        js.push_str(FIREWALL);
        js.push('\n');
        js.push_str("installRequestFirewall(CFG);\n");
    }
    js.push_str("})();\n");
    js
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::privacy::{Settings, Switch};

    fn settings_only(switch: Switch) -> Settings {
        let mut settings = Settings::default();
        for each in Switch::ALL {
            settings.set(each, each == switch);
        }
        settings
    }

    #[test]
    fn the_script_always_runs_inside_its_own_scope() {
        let js = document(Settings::default(), 7);
        assert!(js.starts_with("(function(){\"use strict\";"));
        assert!(js.trim_end().ends_with("})();"));
        assert!(js.contains("\"seed\":7"));
    }

    #[test]
    fn each_protection_can_be_left_out_by_name() {
        let gpc = document(settings_only(Switch::Gpc), 7);
        assert!(gpc.contains("installPrivacySignals();"));
        assert!(!gpc.contains("installFingerprintProtection("));
        assert!(!gpc.contains("installRequestFirewall("));

        let fingerprint = document(settings_only(Switch::Fingerprint), 7);
        assert!(!fingerprint.contains("installPrivacySignals();"));
        assert!(fingerprint.contains("installFingerprintProtection(CFG);"));

        let trackers = document(settings_only(Switch::Trackers), 7);
        assert!(trackers.contains("installRequestFirewall(CFG);"));
        assert!(trackers.contains("\"doubleclick.net\""));
    }

    #[test]
    fn the_tracker_wire_is_empty_when_the_switch_is_off() {
        let js = document(settings_only(Switch::Gpc), 7);
        assert!(js.contains("\"trackers\":[]"));
        assert!(!js.contains("doubleclick.net"));
    }

    /// The three arm functions are defined by the files the builder
    /// concatenates; a renamed function would leave a call to nothing.
    #[test]
    fn every_armed_function_is_defined_beside_its_call() {
        let js = document(Settings::default(), 7);
        for name in [
            "function installPrivacySignals(",
            "function installFingerprintProtection(",
            "function installRequestFirewall(",
        ] {
            assert!(js.contains(name), "missing {name}");
        }
    }
}
