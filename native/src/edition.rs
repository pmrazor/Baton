//! Which app this build is: "Baton Preview", or the one that replaces the Tauri app (`--features shipping`).

use baton_bridge::{Channel, DESKTOP_IDENTIFIER, NATIVE_IDENTIFIER};

/// Existing users of the Tauri app get this build as an update, so its first start brings their data over.
pub const SHIPPING: bool = cfg!(feature = "shipping");

/// What the app calls itself.
pub const APP_NAME: &str = if SHIPPING { "Baton" } else { "Baton Preview" };

/// The bundle id, the Windows AppUserModelID and the Wayland app id / X11 WM class; the packager puts
/// the same one into shortcuts and the desktop file. The data folder is [`NATIVE_IDENTIFIER`] either way.
pub const APP_ID: &str = if SHIPPING { DESKTOP_IDENTIFIER } else { NATIVE_IDENTIFIER };

/// Where people get the app by hand.
pub const RELEASES_URL: &str = if SHIPPING {
    "https://github.com/Baton-IDE/Baton/releases/latest"
} else {
    "https://github.com/Baton-IDE/Baton/releases"
};

/// Where the app looks for newer versions of itself.
pub const UPDATES: Channel = if SHIPPING {
    // The Tauri updater's address: both updaters read the same manifest.
    Channel { endpoint: "https://github.com/Baton-IDE/Baton/releases/latest/download/latest.json", user_agent: "Baton" }
} else {
    Channel {
        endpoint: "https://github.com/Baton-IDE/Baton/releases/download/native-latest/latest.json",
        user_agent: "Baton-Preview",
    }
};

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn the_name_and_the_addresses_fit_the_edition() {
        let tauri: Value = serde_json::from_str(include_str!("../../src-tauri/tauri.conf.json")).unwrap();
        if SHIPPING {
            // What the Tauri app is installed and updated as.
            assert_eq!(tauri["productName"], APP_NAME);
            assert_eq!(tauri["identifier"], APP_ID);
            assert_eq!(tauri["plugins"]["updater"]["endpoints"][0], UPDATES.endpoint);
        } else {
            assert_eq!((APP_NAME, APP_ID), ("Baton Preview", NATIVE_IDENTIFIER));
            assert_ne!(tauri["identifier"], APP_ID, "installs next to Baton");
            assert!(UPDATES.endpoint.contains("/native-latest/"));
        }
    }
}
