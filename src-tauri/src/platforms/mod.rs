//! Platform adapters. Every store integration implements [`PlatformAdapter`].
//!
//! Conceptual mapping of the adapter interface:
//! * `detect()`            → [`PlatformAdapter::detect`]
//! * `connect()/disconnect()` → enabling/disabling the adapter (persisted in the
//!   `platforms` table). Account sign-in is always delegated to the platform's
//!   own supported tooling; VANTA never handles passwords or tokens.
//! * `sync_library()` + `discover_installed_games()` → [`PlatformAdapter::discover`]
//! * `launch_game()`       → [`PlatformAdapter::launch_plan`] executed by the launcher
//! * `get_platform_status()` → `detect()` combined with database counters.
//!
//! Adapters are pure with respect to the filesystem paths they are given, so
//! they can be unit-tested against fixture directories.

pub mod desktop;
pub mod epic;
pub mod gog;
pub mod itch;
pub mod local;
pub mod runners;
pub mod steam;

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::models::{DiscoveredGame, Game};

#[derive(Debug, Clone, Default, Serialize)]
pub struct Detection {
    pub detected: bool,
    pub connected: bool,
    pub account: Option<String>,
    pub details: Vec<String>,
    pub help: Option<String>,
}

/// How the launcher should determine when a game session ends.
#[derive(Debug, Clone, PartialEq)]
pub enum Tracking {
    /// The spawned process *is* the game (or waits for it).
    Child,
    /// Launch is handed to the Steam client; find the game by its reaper `AppId=`.
    SteamApp(String),
    /// Launch is handed to another launcher; find processes running from this directory.
    PathMatch(PathBuf),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    pub tracking: Tracking,
    /// Whether profile env vars / wrapper / runner settings can apply.
    pub supports_profile_env: bool,
}

pub trait PlatformAdapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;
    fn detect(&self) -> Detection;
    /// Return every game this platform knows about locally (installed or owned).
    fn discover(&self) -> Result<Vec<DiscoveredGame>, String>;
    /// Build the platform-native launch command for a game.
    fn launch_plan(&self, game: &Game, extra_args: &[String]) -> Result<LaunchPlan, String>;
}

pub fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| home().join(".config"))
}

/// Resolve a program name through `$PATH` without invoking a shell.
pub fn which(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return is_executable(&p).then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| is_executable(p))
}

pub fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Read and parse a JSON file, returning a descriptive error.
pub fn read_json(path: &Path) -> Result<serde_json::Value, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("invalid JSON in {}: {e}", path.display()))
}

/// First key that holds a non-empty string.
///
/// The emptiness check belongs *inside* the search: Heroic's library cache
/// writes empty strings for absent artwork, so an empty `art_square` must not
/// shadow a populated `art_cover` later in the key list.
pub fn str_field<'a>(v: &'a serde_json::Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(|x| x.as_str()).filter(|s| !s.is_empty()))
}

/// A byte count that may arrive as a JSON number or as a string.
///
/// Heroic writes `install_size` as a string (`"4823449600"`), Legendary as a
/// number; reading either with `as_i64()` alone silently drops the string form
/// and reports no size at all.
pub fn json_bytes(v: &serde_json::Value) -> Option<i64> {
    match v {
        serde_json::Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        serde_json::Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// Heroic Games Launcher config roots (native and Flatpak).
pub fn heroic_roots() -> Vec<PathBuf> {
    [
        config_dir().join("heroic"),
        home().join(".var/app/com.heroicgameslauncher.hgl/config/heroic"),
    ]
    .into_iter()
    .filter(|p| p.is_dir())
    .collect()
}

/// How to invoke Heroic, if installed.
pub fn heroic_command() -> Option<(PathBuf, Vec<String>)> {
    if let Some(p) = which("heroic") {
        return Some((p, vec![]));
    }
    for p in ["/opt/Heroic/heroic", "/usr/lib/heroic/heroic"] {
        let p = PathBuf::from(p);
        if is_executable(&p) {
            return Some((p, vec![]));
        }
    }
    if home().join(".var/app/com.heroicgameslauncher.hgl").is_dir() {
        if let Some(fp) = which("flatpak") {
            return Some((fp, vec!["run".into(), "com.heroicgameslauncher.hgl".into()]));
        }
    }
    None
}

pub fn all_adapters() -> Vec<Box<dyn PlatformAdapter>> {
    vec![
        Box::new(steam::SteamAdapter::system()),
        Box::new(epic::EpicAdapter::system()),
        Box::new(gog::GogAdapter::system()),
        Box::new(itch::ItchAdapter::system()),
        Box::new(local::LocalAdapter),
    ]
}

pub fn adapter_for(platform: &str) -> Option<Box<dyn PlatformAdapter>> {
    all_adapters().into_iter().find(|a| a.id() == platform)
}

/// Build a plan that runs a resolved executable directly.
pub fn direct_plan(exe: &Path, cwd: Option<&Path>, args: &[String]) -> Result<LaunchPlan, String> {
    if !exe.is_absolute() {
        return Err(format!(
            "executable path must be absolute: {}",
            exe.display()
        ));
    }
    if !exe.is_file() {
        return Err(format!("executable not found: {}", exe.display()));
    }
    Ok(LaunchPlan {
        program: exe.to_path_buf(),
        args: args.to_vec(),
        env: vec![],
        cwd: cwd
            .map(Path::to_path_buf)
            .or_else(|| exe.parent().map(Path::to_path_buf)),
        tracking: Tracking::Child,
        supports_profile_env: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn executable_file(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn base_directories_are_absolute() {
        assert!(home().is_absolute());
        assert!(config_dir().is_absolute());
    }

    #[test]
    fn which_resolves_through_path_without_a_shell() {
        // `sh` is guaranteed by POSIX.
        let sh = which("sh").expect("sh must be on PATH");
        assert!(sh.is_absolute());
        assert!(is_executable(&sh));

        assert_eq!(which("vanta-definitely-not-a-real-binary"), None);
        // A name containing a separator is used as a path, never searched.
        assert_eq!(
            which("./sh"),
            None,
            "a relative path is not searched in PATH"
        );
        assert_eq!(which("/nonexistent/bin/sh"), None);
        assert_eq!(which("/bin/sh").as_deref(), Some(Path::new("/bin/sh")));
    }

    #[test]
    fn is_executable_requires_a_file_with_an_exec_bit() {
        let dir = tempfile::tempdir().unwrap();
        let exe = executable_file(dir.path(), "run.sh");
        assert!(is_executable(&exe));

        let plain = dir.path().join("data.txt");
        std::fs::write(&plain, "hello").unwrap();
        assert!(!is_executable(&plain), "a readable file is not runnable");

        assert!(
            !is_executable(dir.path()),
            "a directory is never an executable, even though it has +x"
        );
        assert!(!is_executable(&dir.path().join("missing")));
    }

    #[test]
    fn read_json_reports_why_it_failed() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent.json");
        let err = read_json(&missing).unwrap_err();
        assert!(err.contains("cannot read"), "{err}");
        assert!(err.contains("absent.json"), "{err}");

        let broken = dir.path().join("broken.json");
        std::fs::write(&broken, "{ not json ").unwrap();
        let err = read_json(&broken).unwrap_err();
        assert!(err.contains("invalid JSON in"), "{err}");

        let good = dir.path().join("good.json");
        std::fs::write(&good, r#"{"a":1}"#).unwrap();
        assert_eq!(read_json(&good).unwrap()["a"], 1);
    }

    #[test]
    fn str_field_picks_the_first_present_key() {
        let v = serde_json::json!({
            "appName": "1207664643",
            "title": "The Witcher",
            "number": 7,
            "nothing": null,
        });
        assert_eq!(str_field(&v, &["app_name", "appName"]), Some("1207664643"));
        assert_eq!(str_field(&v, &["title"]), Some("The Witcher"));
        assert_eq!(str_field(&v, &[]), None);
        assert_eq!(str_field(&v, &["missing"]), None);
        assert_eq!(
            str_field(&v, &["number"]),
            None,
            "a non-string value is not stringified"
        );
        assert_eq!(str_field(&v, &["nothing"]), None);
        assert_eq!(str_field(&v, &["missing", "title"]), Some("The Witcher"));
    }

    #[test]
    fn str_field_skips_an_empty_value_and_tries_the_next_key() {
        // Heroic's library cache really does contain empty `art_square`
        // strings; an empty earlier key must not shadow a populated later one,
        // or those GOG covers go missing.
        let v = serde_json::json!({ "art_square": "", "art_cover": "https://img/c.jpg" });
        assert_eq!(
            str_field(&v, &["art_square", "art_cover"]),
            Some("https://img/c.jpg")
        );
        // Order-independent.
        assert_eq!(
            str_field(&v, &["art_cover", "art_square"]),
            Some("https://img/c.jpg")
        );
        // Every candidate empty still means nothing usable.
        let blank = serde_json::json!({ "art_square": "", "art_cover": "" });
        assert_eq!(str_field(&blank, &["art_square", "art_cover"]), None);
    }

    #[test]
    fn json_bytes_accepts_both_the_number_and_string_forms() {
        use serde_json::json;
        // Legendary writes a number, Heroic writes a string.
        assert_eq!(json_bytes(&json!(12_884_901_888i64)), Some(12_884_901_888));
        assert_eq!(json_bytes(&json!("12884901888")), Some(12_884_901_888));
        assert_eq!(json_bytes(&json!(" 1024 ")), Some(1024));
        assert_eq!(json_bytes(&json!(0)), Some(0));
        // A float size is truncated rather than discarded.
        assert_eq!(json_bytes(&json!(1536.9)), Some(1536));
        // Anything that is not a byte count stays absent.
        assert_eq!(json_bytes(&json!("")), None);
        assert_eq!(json_bytes(&json!("not a number")), None);
        assert_eq!(json_bytes(&json!(null)), None);
        assert_eq!(json_bytes(&json!(true)), None);
        assert_eq!(json_bytes(&json!([1024])), None);
    }

    #[test]
    fn direct_plan_requires_an_existing_absolute_file() {
        let dir = tempfile::tempdir().unwrap();
        let exe = executable_file(dir.path(), "game");

        let plan = direct_plan(&exe, None, &["-w".into(), "1920".into()]).unwrap();
        assert_eq!(plan.program, exe);
        assert_eq!(plan.args, ["-w", "1920"]);
        assert_eq!(plan.env, Vec::<(String, String)>::new());
        assert_eq!(
            plan.cwd.as_deref(),
            Some(dir.path()),
            "the executable's directory is the default working directory"
        );
        assert_eq!(plan.tracking, Tracking::Child);
        assert!(plan.supports_profile_env);

        // An explicit working directory wins.
        let other = dir.path().join("elsewhere");
        let plan = direct_plan(&exe, Some(&other), &[]).unwrap();
        assert_eq!(plan.cwd.as_deref(), Some(other.as_path()));

        let err = direct_plan(Path::new("relative/game"), None, &[]).unwrap_err();
        assert!(err.contains("must be absolute"), "{err}");
        let err = direct_plan(&dir.path().join("gone"), None, &[]).unwrap_err();
        assert!(err.contains("executable not found"), "{err}");
        // A directory is not a launchable file.
        assert!(direct_plan(dir.path(), None, &[]).is_err());
    }

    #[test]
    fn adapters_cover_every_known_platform_exactly_once() {
        let ids: Vec<&str> = all_adapters().iter().map(|a| a.id()).collect();
        assert_eq!(ids, crate::models::PLATFORMS);
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "adapter ids must be unique");

        for id in crate::models::PLATFORMS {
            let a = adapter_for(id).unwrap();
            assert_eq!(a.id(), *id);
            assert!(!a.name().is_empty());
        }
        assert!(adapter_for("origin").is_none());
        assert!(adapter_for("").is_none());
    }

    #[test]
    fn heroic_roots_are_existing_directories() {
        // Depends on the machine, so only the invariant is asserted.
        for r in heroic_roots() {
            assert!(r.is_dir(), "{} should exist", r.display());
        }
    }
}
