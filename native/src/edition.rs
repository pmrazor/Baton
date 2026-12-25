//! Which app this build is: "Baton Preview", or the one that replaces the Tauri app (`--features shipping`).

/// Existing users of the Tauri app get this build as an update, so its first start brings their data over.
pub const SHIPPING: bool = cfg!(feature = "shipping");
