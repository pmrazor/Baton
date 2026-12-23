//! GUI apps on macOS (and some Linux launchers) start with a minimal PATH, so
//! `npx`, `dsh`, `claude` etc. installed via Homebrew/nvm are not found.
//! Borrow PATH from the user's login shell once at startup.
//!
//! An agent installed while the app runs adds itself to the shell's (or, on
//! Windows, the registry's) PATH, which this process doesn't see. `refresh_path`
//! reads it again; the result is kept here and handed to every program the app
//! starts, rather than changing the process environment while threads run.

use std::ffi::{OsStr, OsString};
use std::sync::{OnceLock, RwLock};

static REFRESHED: RwLock<Option<OsString>> = RwLock::new(None);

/// Call once at startup, before any other thread exists.
pub fn inherit_login_shell_path() {
    #[cfg(unix)]
    if let Some(path) = read_user_path() {
        std::env::set_var("PATH", path);
    }
}

/// Re-read the user's PATH (after installing an agent).
pub fn refresh_path() {
    if let Some(path) = read_user_path() {
        *REFRESHED.write().unwrap() = Some(path);
    }
}

/// PATH read by `refresh_path`, if it ran: set it on programs the app starts.
pub fn refreshed_path() -> Option<OsString> {
    REFRESHED.read().unwrap().clone()
}

/// The PATH programs are looked up in.
pub fn path() -> Option<OsString> {
    refreshed_path().or_else(|| std::env::var_os("PATH"))
}

/// Run by the login shell: a POSIX `sh` child prints the exported PATH, which
/// is colon-joined in every shell (fish's own `$PATH` is a space-joined list).
#[cfg(unix)]
const PATH_SCRIPT: &str = "/bin/sh -c 'printf \"__BATON_PATH__%s__BATON_PATH__\" \"$PATH\"'";

/// Reject output that cannot be a PATH (no `/`, or fish-style space-joined).
#[cfg(unix)]
fn plausible_path(path: &str) -> bool {
    path.contains('/') && !(path.contains(' ') && !path.contains(':'))
}

#[cfg(unix)]
fn parse_path_output(stdout: &str) -> Option<OsString> {
    let path = stdout.split("__BATON_PATH__").nth(1)?;
    plausible_path(path).then(|| OsString::from(path))
}

#[cfg(unix)]
fn read_user_path() -> Option<OsString> {
    use std::process::Command;

    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let mut cmd = Command::new(&shell);
    cmd.args(["-ilc", PATH_SCRIPT]);
    clean_command(&mut cmd);
    let out = cmd.output().ok()?;
    parse_path_output(&String::from_utf8_lossy(&out.stdout))
}

/// Installers update the machine and user PATH in the registry.
#[cfg(windows)]
fn read_user_path() -> Option<OsString> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    let script = "[Environment]::GetEnvironmentVariable('Path','Machine') + ';' + [Environment]::GetEnvironmentVariable('Path','User')";
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(crate::acp::CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&out.stdout).trim().trim_matches(';').to_string();
    (!path.is_empty()).then(|| OsString::from(path))
}

/// Vars the AppImage runtime (linuxdeploy + GTK plugin) sets for itself only.
const APPIMAGE_VARS: &[&str] = &[
    "LD_LIBRARY_PATH",
    "GDK_PIXBUF_MODULE_FILE",
    "GDK_PIXBUF_MODULEDIR",
    "GIO_MODULE_DIR",
    "GIO_EXTRA_MODULES",
    "GSETTINGS_SCHEMA_DIR",
    "GTK_PATH",
    "GTK_DATA_PREFIX",
    "GTK_EXE_PREFIX",
    "GTK_IM_MODULE_FILE",
    "GTK_THEME",
    "PYTHONHOME",
    "PYTHONPATH",
    "PERLLIB",
    "QT_PLUGIN_PATH",
    "APPIMAGE",
    "APPDIR",
    "ARGV0",
    "OWD",
];

/// Colon lists that get their APPDIR entries dropped, with the fallback if empty.
const APPIMAGE_LISTS: &[(&str, Option<&str>)] =
    &[("PATH", None), ("XDG_DATA_DIRS", Some("/usr/local/share:/usr/share")), ("XDG_CONFIG_DIRS", None)];

/// What a program started from an AppImage should not inherit: `(vars to
/// remove, vars to set)`. Empty unless both `APPIMAGE` and `APPDIR` are set.
/// The app's own environment stays as is (WebKitGTK needs it).
pub fn appimage_child_env(
    vars: impl Iterator<Item = (OsString, OsString)>,
) -> (Vec<OsString>, Vec<(OsString, OsString)>) {
    let vars: Vec<(OsString, OsString)> = vars.collect();
    let get = |k: &str| vars.iter().find(|(n, _)| n == OsStr::new(k)).map(|(_, v)| v.clone());
    let (Some(_), Some(appdir)) = (get("APPIMAGE"), get("APPDIR")) else { return (vec![], vec![]) };
    let appdir = appdir.to_string_lossy().trim_end_matches('/').to_string();
    if appdir.is_empty() {
        return (vec![], vec![]);
    }
    let inside = |p: &str| p == appdir || p.strip_prefix(appdir.as_str()).is_some_and(|r| r.starts_with('/'));

    let mut remove: Vec<OsString> =
        APPIMAGE_VARS.iter().filter(|k| get(k).is_some()).map(OsString::from).collect();
    if get("LD_PRELOAD").is_some_and(|v| v.to_string_lossy().split([':', ' ']).any(&inside)) {
        remove.push("LD_PRELOAD".into());
    }
    let mut set = Vec::new();
    for (name, fallback) in APPIMAGE_LISTS {
        let Some(value) = get(name) else { continue };
        let value = value.to_string_lossy().into_owned();
        let kept: Vec<&str> = value.split(':').filter(|e| !e.is_empty() && !inside(e)).collect();
        if kept.len() == value.split(':').filter(|e| !e.is_empty()).count() {
            continue; // nothing of ours in it
        }
        if !kept.is_empty() {
            set.push((OsString::from(name), OsString::from(kept.join(":"))));
        } else if let Some(fb) = fallback {
            set.push((OsString::from(name), OsString::from(*fb)));
        } else {
            remove.push(OsString::from(name));
        }
    }
    (remove, set)
}

type ChildEnv = (Vec<OsString>, Vec<(OsString, OsString)>);

fn child_env_plan() -> &'static ChildEnv {
    static PLAN: OnceLock<ChildEnv> = OnceLock::new();
    PLAN.get_or_init(|| appimage_child_env(std::env::vars_os()))
}

/// Keep the AppImage's environment out of a program the app starts.
pub fn clean_command(cmd: &mut std::process::Command) {
    let (remove, set) = child_env_plan();
    for k in remove {
        cmd.env_remove(k);
    }
    for (k, v) in set {
        cmd.env(k, v);
    }
}

/// Same for a PTY command.
pub fn clean_pty_command(cmd: &mut portable_pty::CommandBuilder) {
    let (remove, set) = child_env_plan();
    for k in remove {
        cmd.env_remove(k);
    }
    for (k, v) in set {
        cmd.env(k, v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(list: &[(&str, &str)]) -> impl Iterator<Item = (OsString, OsString)> {
        list.iter().map(|(k, v)| (OsString::from(k), OsString::from(v))).collect::<Vec<_>>().into_iter()
    }

    fn names(v: &[OsString]) -> Vec<String> {
        v.iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn inactive_outside_appimage() {
        let (r, s) = appimage_child_env(vars(&[("LD_LIBRARY_PATH", "/x"), ("PATH", "/usr/bin")]));
        assert!(r.is_empty() && s.is_empty());
        let (r, s) = appimage_child_env(vars(&[("APPIMAGE", "/a.AppImage"), ("LD_LIBRARY_PATH", "/x")]));
        assert!(r.is_empty() && s.is_empty());
    }

    #[test]
    fn removes_runtime_vars_and_filters_lists() {
        let (r, s) = appimage_child_env(vars(&[
            ("APPIMAGE", "/home/u/Baton.AppImage"),
            ("APPDIR", "/tmp/.mount_Baton"),
            ("LD_LIBRARY_PATH", "/tmp/.mount_Baton/usr/lib"),
            ("GTK_PATH", "/tmp/.mount_Baton/usr/lib/gtk"),
            ("PATH", "/tmp/.mount_Baton/usr/bin:/usr/bin:/tmp/.mount_Baton2/bin:/bin"),
            ("XDG_DATA_DIRS", "/tmp/.mount_Baton/usr/share/"),
            ("XDG_CONFIG_DIRS", "/tmp/.mount_Baton/etc/xdg"),
            ("HOME", "/home/u"),
        ]));
        let r = names(&r);
        for k in ["APPIMAGE", "APPDIR", "LD_LIBRARY_PATH", "GTK_PATH", "XDG_CONFIG_DIRS"] {
            assert!(r.contains(&k.to_string()), "{k}");
        }
        assert!(!r.contains(&"HOME".to_string()) && !r.contains(&"PATH".to_string()));
        assert!(s.contains(&("PATH".into(), "/usr/bin:/tmp/.mount_Baton2/bin:/bin".into())));
        assert!(s.contains(&("XDG_DATA_DIRS".into(), "/usr/local/share:/usr/share".into())));
    }

    #[test]
    fn ld_preload_only_when_inside_appdir() {
        let base = [("APPIMAGE", "/a"), ("APPDIR", "/tmp/m")];
        let mut v = base.to_vec();
        v.push(("LD_PRELOAD", "/tmp/m/lib/x.so"));
        assert!(names(&appimage_child_env(vars(&v)).0).contains(&"LD_PRELOAD".to_string()));
        let mut v = base.to_vec();
        v.push(("LD_PRELOAD", "/usr/lib/libfoo.so"));
        assert!(!names(&appimage_child_env(vars(&v)).0).contains(&"LD_PRELOAD".to_string()));
    }

    #[test]
    fn untouched_lists_are_not_set() {
        let (r, s) = appimage_child_env(vars(&[
            ("APPIMAGE", "/a"),
            ("APPDIR", "/tmp/m"),
            ("PATH", "/usr/bin:/bin"),
        ]));
        assert!(s.is_empty());
        assert!(!names(&r).contains(&"PATH".to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn path_sanity_check() {
        assert!(plausible_path("/usr/bin:/bin"));
        assert!(plausible_path("/usr/bin"));
        assert!(!plausible_path("/usr/bin /usr/local/bin"));
        assert!(!plausible_path("usr"));
        assert!(!plausible_path(""));
    }

    #[cfg(unix)]
    #[test]
    fn parses_marked_output() {
        assert_eq!(
            parse_path_output("noise__BATON_PATH__/usr/bin:/bin__BATON_PATH__\n"),
            Some(OsString::from("/usr/bin:/bin"))
        );
        assert_eq!(parse_path_output("nothing"), None);
    }

    #[cfg(unix)]
    #[test]
    fn script_prints_path_under_a_shell() {
        let out = std::process::Command::new("/bin/sh").args(["-ilc", PATH_SCRIPT]).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let path = parse_path_output(&text).unwrap_or_else(|| panic!("no PATH in {text:?}"));
        let path = path.to_string_lossy();
        assert!(path.contains(':') || path.contains('/'));
    }
}
