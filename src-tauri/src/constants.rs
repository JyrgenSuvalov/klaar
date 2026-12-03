//! Application-wide constants.

/// Minimum driver `CFBundleVersion` the app requires.
///
/// **Bump policy:** Only bump this when the driver changes its ABI (device
/// UID, ring-buffer layout, property table) in a way the app depends on.
/// Do **NOT** bump for cosmetic driver changes — every bump forces existing
/// users through an admin-prompted reinstall.
///
/// Compared against `get_installed_driver_version()` using `util::semver`.
/// Installed `<` MIN → the user must update before using the app.
/// Installed `>=` MIN → accepted. If the driver shipped with the app
/// (`get_bundled_driver_version()`) is newer still, the user is offered an
/// optional update; that is how non-ABI driver fixes reach existing installs.
pub const MIN_DRIVER_VERSION: &str = "1.0.0";

#[cfg(test)]
mod tests {
    use super::MIN_DRIVER_VERSION;
    use crate::util::semver;
    use std::cmp::Ordering;
    use std::path::PathBuf;

    fn driver_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../driver")
    }

    /// `version` from the `[package]` table of `driver/Cargo.toml`.
    fn driver_crate_version() -> String {
        let manifest = std::fs::read_to_string(driver_dir().join("Cargo.toml"))
            .expect("read driver/Cargo.toml");
        let mut in_package = false;
        for line in manifest.lines().map(str::trim) {
            if line.starts_with('[') {
                in_package = line == "[package]";
            } else if in_package {
                if let Some((key, value)) = line.split_once('=') {
                    if key.trim() == "version" {
                        return value.trim().trim_matches('"').to_string();
                    }
                }
            }
        }
        panic!("no [package] version in driver/Cargo.toml");
    }

    fn driver_plist_string(key: &str) -> String {
        let plist = plist::Value::from_file(driver_dir().join("Info.plist"))
            .expect("parse driver/Info.plist");
        plist
            .as_dictionary()
            .and_then(|d| d.get(key))
            .and_then(|v| v.as_string())
            .unwrap_or_else(|| panic!("{key} missing from driver/Info.plist"))
            .to_string()
    }

    #[test]
    fn driver_version_sites_agree() {
        let crate_version = driver_crate_version();
        assert!(semver::parse(&crate_version).is_some(), "unparseable {crate_version}");
        assert_eq!(driver_plist_string("CFBundleVersion"), crate_version);
        assert_eq!(driver_plist_string("CFBundleShortVersionString"), crate_version);
    }

    #[test]
    fn min_driver_version_is_not_newer_than_shipped_driver() {
        // A MIN above the shipped driver would make the update-required screen
        // install a driver that still fails the check.
        let shipped = driver_plist_string("CFBundleVersion");
        assert_ne!(
            semver::compare(MIN_DRIVER_VERSION, &shipped),
            Some(Ordering::Greater),
            "MIN_DRIVER_VERSION {MIN_DRIVER_VERSION} > shipped driver {shipped}"
        );
        assert!(semver::parse(MIN_DRIVER_VERSION).is_some());
    }
}
