//! ACP "terminal" auth: the client re-runs the agent command with extra args
//! in an interactive terminal so the user can log in there.

use std::process::Command;

fn shell_quote(arg: &str) -> String {
    if cfg!(windows) {
        if arg.chars().any(|c| c.is_whitespace() || c == '"') {
            format!("\"{}\"", arg.replace('"', "\\\""))
        } else {
            arg.to_string()
        }
    } else if !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "-_./@:=+".contains(c)) {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// A shell line that runs `command args…` with `env` set for that command only.
pub fn command_line(command: &str, args: &[String], env: &[(String, String)]) -> String {
    let cmd = std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ");
    if env.is_empty() {
        return cmd;
    }
    if cfg!(windows) {
        let sets: Vec<String> = env.iter().map(|(k, v)| format!("set \"{k}={v}\"")).collect();
        format!("{} && {cmd}", sets.join(" && "))
    } else {
        let vars: Vec<String> = env.iter().map(|(k, v)| format!("{k}={}", shell_quote(v))).collect();
        format!("{} {cmd}", vars.join(" "))
    }
}

/// Linux terminal emulators to try, after `$TERMINAL`.
const LINUX_TERMINALS: &[&str] = &[
    "x-terminal-emulator", "kgx", "ptyxis", "gnome-terminal", "konsole", "xfce4-terminal", "kitty", "alacritty",
    "wezterm", "foot", "ghostty", "xterm",
];

/// Arguments that make `term` run `sh -c <script>`.
fn terminal_args(term: &str, script: &str) -> Vec<String> {
    let name = std::path::Path::new(term).file_name().and_then(|n| n.to_str()).unwrap_or(term);
    let prefix: &[&str] = match name {
        "gnome-terminal" | "kgx" | "ptyxis" => &["--"],
        "xfce4-terminal" => &["-x"],
        "kitty" | "foot" => &[],
        "wezterm" => &["start", "--"],
        _ => &["-e"],
    };
    prefix.iter().copied().chain(["sh", "-c", script]).map(String::from).collect()
}

pub fn open_in_terminal(cmdline: &str) -> Result<(), String> {
    // Terminal.app starts a fresh login shell; elsewhere the terminal inherits
    // this process's environment, so hand it the up-to-date PATH.
    let path = crate::shell_env::refreshed_path();
    let with_path = |mut cmd: Command| {
        if let Some(p) = &path {
            cmd.env("PATH", p);
        }
        cmd
    };
    let result = if cfg!(target_os = "macos") {
        let escaped = cmdline.replace('\\', "\\\\").replace('"', "\\\"");
        Command::new("osascript")
            .args([
                "-e",
                "tell application \"Terminal\" to activate",
                "-e",
                &format!("tell application \"Terminal\" to do script \"{escaped}\""),
            ])
            .spawn()
    } else if cfg!(windows) {
        with_path(Command::new("cmd")).args(["/C", "start", "", "cmd", "/K", cmdline]).spawn()
    } else {
        let script = format!("{cmdline}; printf '\\n완료되면 Enter를 누르세요...'; read _");
        let mut candidates: Vec<String> = std::env::var("TERMINAL").ok().filter(|t| !t.trim().is_empty()).into_iter().collect();
        candidates.extend(LINUX_TERMINALS.iter().map(|t| t.to_string()));
        candidates
            .iter()
            .filter(|term| crate::agents::command_exists(term))
            .find_map(|term| {
                let mut base = Command::new(term);
                crate::shell_env::clean_command(&mut base); // before with_path: keep its PATH
                let mut cmd = with_path(base);
                cmd.args(terminal_args(term, &script));
                cmd.spawn().ok()
            })
            .ok_or_else(|| std::io::Error::other("터미널 프로그램을 찾지 못했습니다"))
    };
    result.map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use super::{command_line, terminal_args};

    #[test]
    fn terminal_argument_forms() {
        let a = |t: &str| terminal_args(t, "S");
        assert_eq!(a("gnome-terminal"), ["--", "sh", "-c", "S"]);
        assert_eq!(a("ptyxis"), ["--", "sh", "-c", "S"]);
        assert_eq!(a("konsole"), ["-e", "sh", "-c", "S"]);
        assert_eq!(a("/usr/bin/xterm"), ["-e", "sh", "-c", "S"]);
        assert_eq!(a("xfce4-terminal"), ["-x", "sh", "-c", "S"]);
        assert_eq!(a("kitty"), ["sh", "-c", "S"]);
        assert_eq!(a("foot"), ["sh", "-c", "S"]);
        assert_eq!(a("wezterm"), ["start", "--", "sh", "-c", "S"]);
        assert_eq!(a("mytermcustom"), ["-e", "sh", "-c", "S"]);
    }

    #[test]
    fn quotes_env_paths_with_spaces() {
        let env = vec![("CLAUDE_CONFIG_DIR".to_string(), "/Users/me/Library/Application Support/x".to_string())];
        let line = command_line("npx", &["-y".into(), "pkg@1.0".into(), "--cli".into()], &env);
        assert_eq!(line, "CLAUDE_CONFIG_DIR='/Users/me/Library/Application Support/x' npx -y pkg@1.0 --cli");
    }

    #[test]
    fn no_env_is_plain_command() {
        assert_eq!(command_line("dsh", &["web".into()], &[]), "dsh web");
    }
}
