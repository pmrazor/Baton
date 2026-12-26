//! Development aid: installs language server extensions of a local registry into a temporary folder and
//! asks the real servers about a small project. `cargo run -p baton-bridge --example lsp_probe -- <index.json> [extension id …]`.
//! Downloads the servers; nothing of the app's own data is touched.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use baton_bridge::{
    Backend,
    lsp::{LspBackend, LspEvent, LspReceiver, ServerSource, types::Position},
};
use baton_core::Dirs;
use futures_executor::block_on;

/// Extension, file, text with an error in it, and the place (line, char column) of a name used in it.
const SAMPLES: &[(&str, &str, &str, (u32, u32))] = &[
    ("lsp-rust", "src/main.rs", "/// 더하기 함수\nfn add(a: i32, b: i32) -> i32 { a + b }\n\nfn main() {\n    let s = \"한글🙂\"; let n = add(1, 2);\n    let x: i32 = \"no\";\n}\n", (4, 32)),
    ("lsp-typescript", "a.ts", "/** 더하기 */\nfunction add(a: number, b: number) { return a + b }\nconst s = \"한글🙂\", n = add(1, 2);\nconst x: number = \"no\";\n", (2, 22)),
    ("lsp-python", "a.py", "def add(a: int, b: int) -> int:\n    \"\"\"더하기\"\"\"\n    return a + b\n\ns = \"한글🙂\"; n = add(1, 2)\nx: int = \"no\"\n", (4, 16)),
    ("lsp-c-cpp", "a.c", "// adds\nint add(int a, int b) { return a + b; }\nint main(void) { return add(1, 2) }\n", (2, 25)),
    ("lsp-web", "package.json", "{\"name\": \"한글\",  , \"x\": 1}\n", (0, 15)),
    ("lsp-yaml", "a.yaml", "a: 1\na: [\n", (0, 0)),
    ("lsp-bash", "a.sh", "add() { echo \"$1\"; }\nadd 1\nif true; then\n", (1, 1)),
    ("lsp-toml", "a.toml", "a = 1\na = = 2\n", (0, 0)),
    ("lsp-lua", "a.lua", "local function add(a, b) return a + b end\nprint(add(1, 2)\n", (1, 7)),
    ("lsp-go", "main.go", "package main\n\nfunc add(a, b int) int { return a + b }\n\nfunc main() { x := add(1, 2) }\n", (4, 20)),
];

fn main() {
    let mut args = std::env::args().skip(1);
    let index = args.next().expect("path of an index.json");
    let wanted: Vec<String> = args.collect();
    let root = std::env::temp_dir().join(format!("baton-lsp-probe-{}", std::process::id()));
    let project = root.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("Cargo.toml"), "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n").unwrap();
    std::fs::write(project.join("go.mod"), "module probe\n\ngo 1.21\n").unwrap();
    let dirs = Dirs { config: root.join("config"), data: root.join("data") };
    let (backend, _events) = Backend::start(dirs, "0.0.0").unwrap();
    let admin = backend.admin();
    let (lsp, events) = backend.lsp();
    let folder = project.canonicalize().unwrap().to_str().unwrap().to_owned();
    for sample in SAMPLES.iter().filter(|s| wanted.is_empty() || wanted.iter().any(|w| w == s.0)) {
        println!("== {}", sample.0);
        let started = Instant::now();
        block_on(admin.install_extension(index.clone(), sample.0.into())).unwrap();
        for status in block_on(admin.language_servers()).unwrap().iter().filter(|s| s.extension == sample.0) {
            println!("  {}: {:?}, blocked {:?}", status.spec.id, status.source, status.blocked);
            if status.can_install && status.blocked.is_none() {
                let result = block_on(admin.install_language_server(sample.0.into(), status.spec.id.clone()));
                println!("  install: {result:?} in {:?}", started.elapsed());
            }
        }
        let servers = block_on(admin.language_servers()).unwrap();
        if servers.iter().any(|s| s.extension == sample.0 && s.source != ServerSource::Missing) {
            lsp.set_servers(servers);
            probe(&lsp, &events, &folder, &project, sample);
        }
    }
    let started = Instant::now();
    backend.shutdown();
    println!("shutdown in {:?}", started.elapsed());
    std::fs::remove_dir_all(root).unwrap();
}

fn probe(
    lsp: &LspBackend,
    events: &LspReceiver,
    folder: &str,
    project: &Path,
    &(_, path, text, (line, character)): &(&str, &str, &str, (u32, u32)),
) {
    std::fs::write(project.join(path), text).unwrap();
    let started = Instant::now();
    lsp.open(folder, path, text);
    let mut diagnosed = false;
    let mut last = String::new();
    while started.elapsed() < Duration::from_secs(40) && !diagnosed {
        for event in events.drain() {
            match event {
                LspEvent::Diagnostics { path: of, items, .. } if of == path => {
                    diagnosed |= !items.is_empty();
                    for item in items {
                        let (at, message) = (item.range.start, item.message.lines().next().unwrap_or_default());
                        println!("  {:?} problem {}:{} {message}", started.elapsed(), at.line, at.character);
                    }
                }
                LspEvent::Diagnostics { .. } => {}
                LspEvent::Status { name, state, .. } => {
                    let state = format!("{name} {state:?}").chars().take(200).collect::<String>();
                    let kind = state.split('(').next().unwrap().to_owned();
                    if kind != last {
                        println!("  {:?} {state}", started.elapsed());
                        last = kind;
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let at = Position::new(line, character);
    println!("  can: {:?}", lsp.capabilities(folder, path));
    println!("  hover: {:?}", block_on(lsp.hover(folder, path, at)));
    println!("  definition: {:?}", block_on(lsp.definition(folder, path, at)));
    let names = |list: &baton_bridge::lsp::types::CompletionList| list.items.iter().take(5).map(|i| i.label.clone()).collect::<Vec<_>>();
    println!("  completion: {:?}", block_on(lsp.completion(folder, path, at, None)).map(|list| list.as_ref().map(names)));
    println!("  symbols: {:?}", block_on(lsp.document_symbols(folder, path)).map(|s| s.map(|s| s.into_iter().map(|s| s.name).collect::<Vec<_>>())));
    lsp.close(folder, path);
}
