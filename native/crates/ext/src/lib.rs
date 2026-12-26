//! Extensions with code (`extensions/DESIGN.md`). Their JavaScript runs in a helper process, without
//! any way out but the messages of [`protocol`]; they send data ([`page`]) and Baton draws it.

pub mod host;
pub mod manifest;
pub mod page;
pub mod protocol;
pub mod template;
