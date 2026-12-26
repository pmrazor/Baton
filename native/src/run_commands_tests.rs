use super::*;
use gpui::TestAppContext;
use serde_json::json;

#[test]
fn default_commands_cover_all_script_languages_on_both_shells() {
    let cases = [
        ("main.py", "python3 'main.py'", "python 'main.py'", "python \"main.py\""),
        ("src/app.js", "node 'src/app.js'", "node 'src/app.js'", "node \"src/app.js\""),
        ("a.mjs", "node 'a.mjs'", "node 'a.mjs'", "node \"a.mjs\""),
        ("b.cjs", "node 'b.cjs'", "node 'b.cjs'", "node \"b.cjs\""),
        ("index.ts", "npx tsx 'index.ts'", "npx tsx 'index.ts'", "npx tsx \"index.ts\""),
        ("a.mts", "npx tsx 'a.mts'", "npx tsx 'a.mts'", "npx tsx \"a.mts\""),
        ("b.cts", "npx tsx 'b.cts'", "npx tsx 'b.cts'", "npx tsx \"b.cts\""),
        ("app.tsx", "npx tsx 'app.tsx'", "npx tsx 'app.tsx'", "npx tsx \"app.tsx\""),
        ("run.sh", "bash 'run.sh'", "bash 'run.sh'", "bash \"run.sh\""),
        ("run.bash", "bash 'run.bash'", "bash 'run.bash'", "bash \"run.bash\""),
        ("run.zsh", "zsh 'run.zsh'", "zsh 'run.zsh'", "zsh \"run.zsh\""),
        ("app.rb", "ruby 'app.rb'", "ruby 'app.rb'", "ruby \"app.rb\""),
        ("index.php", "php 'index.php'", "php 'index.php'", "php \"index.php\""),
        ("game.lua", "lua 'game.lua'", "lua 'game.lua'", "lua \"game.lua\""),
        ("cli.swift", "swift 'cli.swift'", "swift 'cli.swift'", "swift \"cli.swift\""),
        ("Main.java", "java 'Main.java'", "java 'Main.java'", "java \"Main.java\""),
        ("deploy.ps1", "pwsh -File 'deploy.ps1'", "pwsh -File 'deploy.ps1'", "pwsh -File \"deploy.ps1\""),
    ];
    let facts = FileFacts::default();
    for (path, posix, ps, cmd) in cases {
        let u = default_command(path, "", &facts, RunShell::Posix).unwrap();
        assert_eq!((u.command.as_str(), u.cwd.as_str()), (posix, ""), "posix {path}");
        let w_ps = default_command(path, "", &facts, RunShell::PowerShell).unwrap();
        assert_eq!((w_ps.command.as_str(), w_ps.cwd.as_str()), (ps, ""), "ps {path}");
        let w_cmd = default_command(path, "", &facts, RunShell::Cmd).unwrap();
        assert_eq!((w_cmd.command.as_str(), w_cmd.cwd.as_str()), (cmd, ""), "cmd {path}");
    }
    for unknown in ["README.md", "notes.txt", "Makefile", "data.json", "style.css", ""] {
        assert_eq!(default_command(unknown, "", &facts, RunShell::Posix), None, "{unknown}");
    }
}

#[test]
fn quoting_handles_spaces_quotes_dollar_percent_and_korean() {
    let weird = "내 폴더/it's $100 \"hi\" %PATH%.py";
    assert_eq!(
        quote_shell(weird, RunShell::Posix),
        "'내 폴더/it'\\''s $100 \"hi\" %PATH%.py'"
    );
    assert_eq!(
        quote_shell(weird, RunShell::PowerShell),
        "'내 폴더/it''s $100 \"hi\" %PATH%.py'"
    );
    assert_eq!(
        quote_shell(weird, RunShell::Cmd),
        "\"내 폴더/it's $100 \\\"hi\\\" \"^%\"PATH\"^%\".py\""
    );
    // Script default_command uses the quoting rules.
    let cmd = default_command("한글 폴더/my $app's.py", "", &FileFacts::default(), RunShell::Posix).unwrap();
    assert_eq!(cmd.command, "python3 '한글 폴더/my $app'\\''s.py'");
    let win = default_command("한글 폴더/my $app's.py", "", &FileFacts::default(), RunShell::PowerShell).unwrap();
    assert_eq!(win.command, "python '한글 폴더/my $app''s.py'");
}

#[test]
fn go_files_require_package_main_and_skip_tests() {
    let facts = FileFacts::default();
    let main_src = "//go:build linux\n/* comment */\npackage main\nfunc main() {}\n";
    let cmd = default_command("cmd/server/main.go", main_src, &facts, RunShell::Posix).unwrap();
    assert_eq!(cmd, RunCommand { name: "go run .".into(), command: "go run .".into(), cwd: "cmd/server".into() });

    let root_go = default_command("main.go", "package main // entry", &facts, RunShell::Posix).unwrap();
    assert_eq!(root_go.cwd, "");

    assert_eq!(
        default_command_or_reason("cmd/server/main_test.go", main_src, &facts, RunShell::Posix),
        Err("테스트 파일이에요")
    );
    assert_eq!(
        default_command_or_reason("pkg/lib.go", "// package main\npackage pkg\n", &facts, RunShell::Posix),
        Err("package main이 없어요")
    );
    assert_eq!(
        default_command_or_reason("pkg/a.go", "package main2\n", &facts, RunShell::Posix),
        Err("package main이 없어요")
    );
    assert!(has_package_main("\u{feff}  /* a */ package /* b */ main;"));
}

#[test]
fn rust_files_require_cargo_package_and_target_layout() {
    let root_pkg = FileFacts { cargo_dir: Some(String::new()) };
    let sub_pkg = FileFacts { cargo_dir: Some("crates/cli".into()) };
    let no_pkg = FileFacts { cargo_dir: None };

    assert_eq!(
        default_command("src/main.rs", "", &root_pkg, RunShell::Posix),
        Some(RunCommand { name: "cargo run".into(), command: "cargo run".into(), cwd: String::new() })
    );
    assert_eq!(
        default_command("crates/cli/src/main.rs", "", &sub_pkg, RunShell::Posix),
        Some(RunCommand { name: "cargo run".into(), command: "cargo run".into(), cwd: "crates/cli".into() })
    );
    assert_eq!(
        default_command("crates/cli/src/bin/tool.rs", "", &sub_pkg, RunShell::Posix),
        Some(RunCommand {
            name: "cargo run --bin tool".into(),
            command: "cargo run --bin tool".into(),
            cwd: "crates/cli".into()
        })
    );
    assert_eq!(
        default_command("src/bin/worker/main.rs", "", &root_pkg, RunShell::Posix),
        Some(RunCommand {
            name: "cargo run --bin worker".into(),
            command: "cargo run --bin worker".into(),
            cwd: String::new()
        })
    );
    assert_eq!(
        default_command("examples/demo.rs", "", &root_pkg, RunShell::Posix),
        Some(RunCommand {
            name: "cargo run --example demo".into(),
            command: "cargo run --example demo".into(),
            cwd: String::new()
        })
    );
    assert_eq!(default_command_or_reason("src/lib.rs", "", &root_pkg, RunShell::Posix), Err("실행 대상이 아니에요"));
    assert_eq!(
        default_command_or_reason("src/bin/worker/helper.rs", "", &root_pkg, RunShell::Posix),
        Err("실행 대상이 아니에요")
    );
    assert_eq!(
        default_command_or_reason("examples/nested/demo.rs", "", &root_pkg, RunShell::Posix),
        Err("실행 대상이 아니에요")
    );
    assert_eq!(default_command_or_reason("src/main.rs", "", &no_pkg, RunShell::Posix), Err("Cargo.toml이 없어요"));

    assert_eq!(
        cargo_toml_candidates("crates/cli/src/main.rs"),
        vec![
            ("crates/cli/src".into(), "crates/cli/src/Cargo.toml".into()),
            ("crates/cli".into(), "crates/cli/Cargo.toml".into()),
            ("crates".into(), "crates/Cargo.toml".into()),
            (String::new(), "Cargo.toml".into()),
        ]
    );
    assert!(cargo_toml_candidates("src/main.py").is_empty());
}

#[test]
fn placeholders_expand_relative_to_cwd_and_quote_once() {
    assert_eq!(
        expand_placeholders("python3 {file} --tag {name}", Some("src/한글 파일.py"), "", RunShell::Posix),
        Ok("python3 'src/한글 파일.py' --tag '한글 파일'".into())
    );
    assert_eq!(
        expand_placeholders("python3 {file} {name}", Some("src/app/main.py"), "src", RunShell::Posix),
        Ok("python3 'app/main.py' 'main'".into())
    );
    assert_eq!(
        expand_placeholders("python3 {file}", Some("src/lib/util.py"), "src/app", RunShell::Posix),
        Ok("python3 '../lib/util.py'".into())
    );
    // Single-pass expansion: a file literally named `{name}.py` does not expand `{name}` inside `{file}`.
    assert_eq!(
        expand_placeholders("cat {file} && echo {name}", Some("dir/{name}.py"), "", RunShell::Posix),
        Ok("cat 'dir/{name}.py' && echo '{name}'".into())
    );
    // Text around the placeholders may be in any language, and other braces stay.
    assert_eq!(
        expand_placeholders("한글 {file}은 {x} {{name}}", Some("a.py"), "", RunShell::Posix),
        Ok("한글 'a.py'은 {x} {'a'}".into())
    );
    // PowerShell and Cmd quoting rules apply to placeholders too.
    assert_eq!(
        expand_placeholders("python {file} {name}", Some("it's $1.py"), "", RunShell::PowerShell),
        Ok("python 'it''s $1.py' 'it''s $1'".into())
    );
    assert_eq!(
        expand_placeholders("python {file}", Some("a %b%.py"), "", RunShell::Cmd),
        Ok("python \"a \"^%\"b\"^%\".py\"".into())
    );
    // Commands without placeholders work even with no open file; commands with them report an error.
    assert_eq!(expand_placeholders("cargo test", None, "", RunShell::Posix), Ok("cargo test".into()));
    assert!(expand_placeholders("python3 {file}", None, "", RunShell::Posix).is_err());
    assert_eq!(file_stem(".env"), ".env");
    assert_eq!(file_stem("src/archive.tar.gz"), "archive.tar");
}

#[test]
fn prefs_parsing_tolerates_broken_data_and_enforces_limits() {
    assert!(parse_all(&Value::Null).is_empty());
    assert!(parse_all(&json!("broken")).is_empty());

    let too_long = "x".repeat(MAX_COMMAND_CHARS + 1);
    let exact_max = "y".repeat(MAX_COMMAND_CHARS);
    let mut many = Vec::new();
    for i in 0..60 {
        many.push(json!({ "id": format!("c{i}"), "name": format!("Cmd {i}"), "command": "echo ok", "cwd": "" }));
    }
    let broken = json!({
        "": { "commands": [{ "id": "a", "name": "n", "command": "ls", "cwd": "" }] },
        "/bad-shape": 123,
        "/folder": {
            "commands": [
                "not-an-object",
                { "id": "", "name": "no id", "command": "ls" },
                { "id": "ok1", "name": "Valid", "command": exact_max, "cwd": "sub/./dir/" },
                { "id": "ok1", "name": "Duplicate id", "command": "ls", "cwd": "" },
                { "id": "too-long", "name": "Long", "command": too_long, "cwd": "" },
                { "id": "escape", "name": "Escape", "command": "ls", "cwd": "../outside" },
                { "id": "abs", "name": "Abs", "command": "ls", "cwd": "/etc" },
                { "id": "drive", "name": "Drive", "command": "ls", "cwd": "C:foo" },
                { "id": "ok2", "name": "Default cwd", "command": "npm test" }
            ],
            "selected": "missing-id"
        },
        "/many": {
            "commands": many,
            "selected": "c49"
        }
    });
    let parsed = parse_all(&broken);
    assert_eq!(parsed.len(), 2);
    let f = &parsed["/folder"];
    assert_eq!(f.commands.len(), 2);
    assert_eq!(f.commands[0].id, "ok1");
    assert_eq!(f.commands[0].cwd, "sub/dir");
    assert_eq!(f.commands[1].id, "ok2");
    assert_eq!(f.commands[1].cwd, "");
    assert_eq!(f.selected, None, "dangling selected is cleared");

    let m = &parsed["/many"];
    assert_eq!(m.commands.len(), MAX_COMMANDS_PER_FOLDER);
    assert_eq!(m.selected.as_deref(), Some("c49"));
}

#[gpui::test]
fn prefs_round_trip_per_folder_survives_restart(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("baton-run-prefs-{}", std::process::id()));
    let path = dir.join("prefs.json");
    let entry_a = FolderCommands {
        commands: vec![SavedCommand {
            id: "cmd-1".into(),
            name: "서버".into(),
            command: "cargo run".into(),
            cwd: "backend".into(),
        }],
        selected: Some("cmd-1".into()),
    };
    let entry_b = FolderCommands {
        commands: vec![SavedCommand {
            id: "cmd-1".into(),
            name: "테스트".into(),
            command: "npm test".into(),
            cwd: String::new(),
        }],
        selected: None,
    };
    cx.update(|cx| {
        Prefs::load(path.clone(), cx);
        save_folder("/a", &entry_a, cx);
        save_folder("/b", &entry_b, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        Prefs::load(path, cx);
        assert_eq!(load_folder("/a", cx), entry_a);
        assert_eq!(load_folder("/b", cx), entry_b);
        select_folder("/b", Some("cmd-1".into()), cx);
        assert_eq!(load_folder("/b", cx).selected.as_deref(), Some("cmd-1"));
        save_folder("/a", &FolderCommands::default(), cx);
        assert_eq!(load_folder("/a", cx), FolderCommands::default());
        assert_eq!(load_folder("/b", cx).commands.len(), 1);
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn draft_validation_catches_invalid_inputs() {
    let e = validate_draft("", "", "../out", 50, true);
    assert!(e.name.is_some());
    assert!(e.command.is_some());
    assert!(e.cwd.is_some());
    assert!(e.general.is_some());

    let long = "a".repeat(MAX_COMMAND_CHARS + 1);
    assert!(validate_draft("ok", &long, "", 0, true).command.is_some());
    assert!(!validate_draft("ok", "cargo run", "sub/dir", 50, false).any());
    assert_eq!(validate_rel_cwd(" ./sub\\dir/ "), Ok("sub/dir".into()));
    assert!(validate_rel_cwd("/abs").is_err());
    assert!(validate_rel_cwd("C:\\win").is_err());
    assert!(validate_rel_cwd("a/../b").is_err());
}
