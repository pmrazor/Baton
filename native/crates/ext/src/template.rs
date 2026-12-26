//! What someone who starts an extension gets: a small working example and the types of the interface.

/// The declarations of all that scripts are given; the only source of them. `tests/authoring.rs` compares it with
/// the engine and with [`crate::page`].
pub const TYPES: &str = include_str!("../types/baton.d.ts");

/// The files of a new extension: path in its folder and contents. It runs as it is, without a build step.
pub fn files(id: &str, name: &str) -> Vec<(&'static str, String)> {
    let json = |text: &str| serde_json::Value::from(text).to_string();
    // The name last: it may contain anything.
    let manifest = include_str!("../template/extension.json")
        .replace("\"__ID__\"", &json(id))
        .replace("\"__NAME__\"", &json(name));
    vec![
        ("extension.json", manifest),
        ("main.js", include_str!("../template/main.js").to_owned()),
        ("baton.d.ts", TYPES.to_owned()),
        ("jsconfig.json", include_str!("../template/jsconfig.json").to_owned()),
        ("README.md", include_str!("../template/README.md").replace("__NAME__", name)),
        (".gitignore", include_str!("../template/.gitignore").to_owned()),
    ]
}
