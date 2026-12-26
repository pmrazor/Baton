//! Keeps what authors are given true: the types against the engine and `page.rs`, and the starter example against
//! the real helper process.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use baton_ext::manifest::{Contributions, Place};
use baton_ext::page::{Body, Button, Invoke, OpenView, Page, Row, Section, Target, Tone};
use baton_ext::protocol::{Call, Folder, ToApp, ToHost};
use baton_ext::template;
use serde_json::{Value, json};

/// The helper process with one extension, and a stand-in for Baton that answers what it asks.
struct Host {
    child: Child,
    stdin: ChildStdin,
    messages: mpsc::Receiver<ToApp>,
    calls: u64,
    storage: HashMap<String, Value>,
    /// What the user types into the next input dialog.
    typed: Value,
    /// Requests other than for the storage, in order.
    asked: Vec<(String, Value)>,
}

impl Host {
    fn start(script: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_baton-ext-host"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("the helper starts");
        let (tx, messages) = mpsc::channel();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = tx.send(serde_json::from_str(&line).expect("a message"));
            }
        });
        let stdin = child.stdin.take().unwrap();
        let (storage, asked) = (HashMap::new(), Vec::new());
        let mut host = Self { child, stdin, messages, calls: 0, storage, typed: Value::Null, asked };
        let folder = Some(Folder { name: "my-app".into() });
        host.send(&ToHost::Start { ext: "one".into(), script: script.into(), folder });
        assert_eq!(host.next(), ToApp::Started { ext: "one".into() });
        host
    }

    fn send(&mut self, message: &ToHost) {
        writeln!(self.stdin, "{}", serde_json::to_string(message).unwrap()).unwrap();
        self.stdin.flush().unwrap();
    }

    fn next(&self) -> ToApp {
        self.messages.recv_timeout(Duration::from_secs(10)).expect("a message in time")
    }

    fn call(&mut self, call: Call) -> Value {
        self.calls += 1;
        let call_id = self.calls;
        self.send(&ToHost::Call { id: call_id, ext: "one".into(), call });
        loop {
            match self.next() {
                ToApp::Reply { id, result } if id == call_id => return result.expect("the call succeeds"),
                ToApp::Request { id, method, params, .. } => {
                    let answer = self.answer(method, params);
                    self.send(&ToHost::Reply { id, result: Ok(answer) });
                }
                ToApp::Log { text, level, .. } => assert_eq!(level, baton_ext::protocol::Level::Info, "{text}"),
                other => panic!("unexpected: {other:?}"),
            }
        }
    }

    fn answer(&mut self, method: String, params: Value) -> Value {
        let key = || format!("{}/{}", params["scope"].as_str().unwrap(), params["key"].as_str().unwrap());
        match method.as_str() {
            "storage.get" => return self.storage.get(&key()).cloned().unwrap_or_default(),
            "storage.set" => {
                self.storage.insert(key(), params["value"].clone());
                return Value::Null;
            }
            _ => {}
        }
        let answer = match method.as_str() {
            "ui.input" => self.typed.clone(),
            "ui.confirm" => Value::Bool(true),
            _ => Value::Null,
        };
        self.asked.push((method, params));
        answer
    }

    fn view(&mut self, view: &str, key: &str, params: Value) -> Page {
        let page = self.call(Call::View { view: view.into(), key: key.into(), params });
        Page::read(page).expect("a page")
    }

    fn command(&mut self, invoke: &Invoke) {
        self.call(Call::Command { command: invoke.command.clone(), args: invoke.args.clone() });
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The members of each interface in the declarations: name, whether it is a function, and its type otherwise.
fn interfaces() -> BTreeMap<&'static str, Vec<(&'static str, bool, &'static str)>> {
    let mut all = BTreeMap::new();
    let mut current: Option<(&str, Vec<_>)> = None;
    let mut parents = Vec::new();
    for line in template::TYPES.lines() {
        if let Some(rest) = line.strip_prefix("interface ") {
            let (name, rest) = rest.split_once(' ').unwrap();
            if let Some(parent) = rest.strip_prefix("extends ") {
                parents.push((name, parent.trim_end_matches(" {")));
            }
            current = Some((name, Vec::new()));
        } else if line == "}" {
            all.extend(current.take());
        } else if let (Some((_, members)), Some(member)) = (&mut current, line.strip_prefix("  "))
            && member.starts_with(|c: char| c.is_ascii_alphabetic())
        {
            let member = member.strip_prefix("readonly ").unwrap_or(member);
            let end = member.find(|c: char| !c.is_ascii_alphanumeric()).unwrap();
            let (name, rest) = member.split_at(end);
            let kind = rest.trim_start_matches(['?', ':', ' ']).trim_end_matches(';');
            members.push((name, rest.starts_with(['(', '<']), kind));
        }
    }
    for (name, parent) in parents {
        let inherited: Vec<_> = all[parent].clone();
        all.get_mut(name).unwrap().extend(inherited);
    }
    all
}

fn declared_paths(path: &str, interface: &str, out: &mut BTreeSet<String>) {
    for &(name, function, kind) in &interfaces()[interface] {
        let path = format!("{path}.{name}");
        if interfaces().contains_key(kind) {
            declared_paths(&path, kind, out);
        } else {
            out.insert(if function { format!("{path}()") } else { path });
        }
    }
}

#[test]
fn the_types_declare_just_what_scripts_are_given() {
    let mut declared = BTreeSet::new();
    for line in template::TYPES.lines() {
        if let Some(rest) = line.strip_prefix("declare function ") {
            declared.insert(format!("{}()", &rest[..rest.find(['(', '<']).unwrap()]));
        } else if let Some((name, kind)) = line.strip_prefix("declare const ").and_then(|rest| rest.split_once(": ")) {
            declared_paths(name, kind.trim_end_matches(';'), &mut declared);
        }
    }

    // The language's own globals can't be enumerated; what Baton adds can.
    let mut host = Host::start(
        r#"
        const paths = [];
        const walk = (path, value) => {
          if (typeof value === "function") paths.push(path + "()");
          else if (value !== null && typeof value === "object")
            for (const key of Object.getOwnPropertyNames(value)) walk(`${path}.${key}`, value[key]);
          else paths.push(path);
        };
        // `performance` is only this engine's; it isn't promised to anyone.
        for (const name of Object.keys(globalThis)) if (name !== "performance") walk(name, globalThis[name]);
        baton.commands.on("paths", () => paths);
        "#,
    );
    let given = host.call(Call::Command { command: "paths".into(), args: Value::Null });
    let given: BTreeSet<String> = serde_json::from_value(given).unwrap();
    assert_eq!(declared, given);
    assert!(given.contains("baton.storage.workspace.get()") && given.contains("setTimeout()"));
}

/// The names of a type's fields. Leaving one out doesn't compile.
macro_rules! fields {
    ($type:ty, $pattern:path { $($field:ident),* }) => {{
        #[allow(irrefutable_let_patterns, dead_code)]
        fn all(value: $type) {
            if let $pattern { $($field: _),* } = value {}
        }
        vec![$(stringify!($field)),*]
    }};
}

#[test]
fn the_types_have_the_fields_that_pages_are_read_with() {
    let list = fields!(Body, Body::List { rows, sections });
    let message = fields!(Body, Body::Message { text, tone, button });
    let row = fields!(Row, Row {
        id, title, subtitle, detail, icon, file, tone, tooltip, actions, menu, open, command, children, collapsed
    });
    let button = fields!(Button, Button { label, icon, invoke, danger, disabled });
    let invoke = fields!(Invoke, Invoke { command, args });
    let tag = || vec!["type"];
    for (name, fields) in [
        ("Page", fields!(Page, Page { title, toolbar, body })),
        ("ListBody", [tag(), list].concat()),
        ("MessageBody", [tag(), message].concat()),
        ("Section", fields!(Section, Section { id, title, collapsed, rows })),
        ("Row", row),
        // `invoke` is flattened: its fields are written into the button.
        ("Button", button.into_iter().filter(|name| *name != "invoke").chain(invoke.clone()).collect()),
        ("Invoke", invoke),
        ("OpenFile", fields!(Target, Target::File { path, line })),
        ("OpenView", fields!(OpenView, OpenView { view, key, title, params })),
    ] {
        let declared: BTreeSet<_> = interfaces()[name].iter().map(|member| member.0).collect();
        assert_eq!(declared, BTreeSet::from_iter(fields), "{name}");
    }

    let tones = template::TYPES.lines().find_map(|line| line.strip_prefix("type Tone = ")).unwrap();
    let tones: Vec<Tone> = tones.trim_end_matches(';').split(" | ").map(|tone| serde_json::from_str(tone).unwrap()).collect();
    assert_eq!(tones, [Tone::Normal, Tone::Muted, Tone::Accent, Tone::Ok, Tone::Warn, Tone::Danger]);
}

#[test]
fn a_new_extension_has_a_valid_manifest_whatever_its_name() {
    for name in ["메모", r#""따옴표" \ __ID__ "__NAME__" {}"#] {
        let files: HashMap<_, _> = template::files("my-notes", name).into_iter().collect();
        let manifest: Value = serde_json::from_str(&files["extension.json"]).unwrap();
        assert_eq!((&manifest["id"], &manifest["name"]), (&json!("my-notes"), &json!(name)));
        let found = Contributions::read(manifest["contributes"].as_object().unwrap()).unwrap().unwrap();
        assert!(files.contains_key(found.code.main.as_str()));
        assert_eq!(found.views[0].title, name);
        assert_eq!(found.views.iter().map(|view| view.place).collect::<Vec<_>>(), [Place::Side, Place::Tab]);
        assert!(files["README.md"].starts_with(&format!("# {name}\n")));
        assert_eq!(files["baton.d.ts"], template::TYPES);
    }
    let script = include_str!("../template/main.js");
    assert!(script.starts_with("// @ts-check\n") && script.lines().count() <= 120);
}

#[test]
fn the_example_does_what_it_shows() {
    let mut host = Host::start(include_str!("../template/main.js"));
    let rows = |page: Page| -> Vec<(String, Row)> {
        let Body::List { sections, .. } = page.body else { panic!("no list: {page:?}") };
        sections.into_iter().flat_map(|s| s.rows.into_iter().map(move |row| (s.id.clone(), row))).collect()
    };

    // Empty at first; the button adds a note, unless its dialog is cancelled.
    let Body::Message { button: Some(add), .. } = host.view("notes", "", Value::Null).body else { panic!() };
    host.command(&add.invoke);
    assert_eq!(host.asked.len(), 1);
    assert!(matches!(host.view("notes", "", Value::Null).body, Body::Message { .. }));
    host.typed = "우유 사기".into();
    host.command(&add.invoke);
    let asked: Vec<_> = host.asked.drain(..).map(|(method, _)| method).collect();
    assert_eq!(asked, ["ui.input", "ui.input", "views.refresh", "views.refresh", "ui.toast"]);
    assert_eq!(host.storage.keys().collect::<Vec<_>>(), ["workspace/notes"]);

    let notes = rows(host.view("notes", "", Value::Null));
    let [(section, row)] = notes.as_slice() else { panic!("{notes:?}") };
    assert_eq!((section.as_str(), row.title.as_str()), ("others", "우유 사기"));
    let Some(Target::View(open)) = &row.open else { panic!() };
    let [edit, pin, remove] = row.menu.as_slice() else { panic!("{row:?}") };
    assert_eq!(row.actions[0].invoke, pin.invoke);

    let tab = host.view(&open.view, &open.key, open.params.clone());
    assert_eq!(tab.title.as_deref(), Some("우유 사기"));
    assert_eq!(tab.toolbar[0].invoke, edit.invoke);

    host.command(&pin.invoke);
    host.typed = "두유 사기".into();
    host.command(&edit.invoke);
    let notes = rows(host.view("notes", "", Value::Null));
    assert_eq!((notes[0].0.as_str(), notes[0].1.title.as_str()), ("pinned", "두유 사기"));

    host.command(&remove.invoke);
    assert!(matches!(host.view("notes", "", Value::Null).body, Body::Message { .. }));
    let tab = host.view(&open.view, &open.key, open.params.clone());
    assert!(matches!(tab.body, Body::Message { .. }));
}
