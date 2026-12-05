//! `privacy.json` at the boundary: the versioned DTO and its two
//! operations. The domain's [`Settings`] never derives serde — that would
//! make the file the schema and every switch a migration.

use super::Settings;
use serde::{Deserialize, Serialize};
use std::path::Path;

const CURRENT_VERSION: u32 = 1;

/// The wire shape. `deny_unknown_fields` keeps a typo in a hand-edited file
/// from being silently ignored as "the default".
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsFile {
    version: u32,
    #[serde(rename = "blockTrackers")]
    block_trackers: bool,
    #[serde(rename = "upgradeHttps")]
    upgrade_https: bool,
    #[serde(rename = "stripTrackingParameters")]
    strip_tracking_parameters: bool,
    #[serde(rename = "fingerprintProtection")]
    fingerprint_protection: bool,
    #[serde(rename = "globalPrivacyControl")]
    global_privacy_control: bool,
}

/// The settings in `path`, or nothing when the file is absent, another
/// version, or unreadable. A stale file is not a launch failure: the
/// defaults are the safe answer.
pub(super) fn load(path: &Path) -> Option<Settings> {
    let bytes = crate::read_file(path).ok()??;
    let file: SettingsFile = serde_json::from_slice(&bytes).ok()?;
    if file.version != CURRENT_VERSION {
        return None;
    }
    let mut settings = Settings::default();
    for (switch, on) in [
        (super::Switch::Trackers, file.block_trackers),
        (super::Switch::Https, file.upgrade_https),
        (super::Switch::Parameters, file.strip_tracking_parameters),
        (super::Switch::Fingerprint, file.fingerprint_protection),
        (super::Switch::Gpc, file.global_privacy_control),
    ] {
        settings.set(switch, on);
    }
    Some(settings)
}

pub(super) fn save(path: &Path, settings: Settings) -> Result<(), std::io::Error> {
    let file = SettingsFile {
        version: CURRENT_VERSION,
        block_trackers: settings.get(super::Switch::Trackers),
        upgrade_https: settings.get(super::Switch::Https),
        strip_tracking_parameters: settings.get(super::Switch::Parameters),
        fingerprint_protection: settings.get(super::Switch::Fingerprint),
        global_privacy_control: settings.get(super::Switch::Gpc),
    };
    let bytes = serde_json::to_vec_pretty(&file)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    crate::write_file_atomic(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::privacy::Switch;
    use std::path::PathBuf;

    fn path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("cryo-privacy-file-{name}-{}", std::process::id()))
    }

    #[test]
    fn every_switch_survives_a_write_and_a_read() {
        let path = path("all");
        let mut settings = Settings::default();
        for switch in Switch::ALL {
            settings.set(switch, false);
        }
        save(&path, settings).unwrap();
        assert_eq!(load(&path), Some(settings));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn the_file_names_each_switch_and_carries_the_version() {
        let path = path("names");
        save(&path, Settings::default()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        for name in [
            "\"version\": 1",
            "\"blockTrackers\": true",
            "\"upgradeHttps\": true",
            "\"stripTrackingParameters\": true",
            "\"fingerprintProtection\": true",
            "\"globalPrivacyControl\": true",
        ] {
            assert!(text.contains(name), "missing {name} in\n{text}");
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn an_unknown_field_is_a_bad_file_not_a_silent_drop() {
        let path = path("unknown");
        std::fs::write(
            &path,
            br#"{"version":1,"blockTrackers":false,"upgradeHttps":true,
                 "stripTrackingParameters":true,"fingerprintProtection":true,
                 "globalPrivacyControl":true,"telemetry":true}"#,
        )
        .unwrap();
        assert_eq!(load(&path), None);
        let _ = std::fs::remove_file(path);
    }
}
