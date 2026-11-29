//! Manually imported games (native Linux or Windows via Wine/Proton).
//! These live only in VANTA's database; there is nothing to scan.

use std::path::Path;

use super::*;

pub struct LocalAdapter;

impl PlatformAdapter for LocalAdapter {
    fn id(&self) -> &'static str {
        "local"
    }
    fn name(&self) -> &'static str {
        "Local"
    }

    fn detect(&self) -> Detection {
        Detection {
            detected: true,
            connected: true,
            account: None,
            details: vec!["Games you add manually or import from desktop entries".into()],
            help: Some("Use “Add game” to import any executable, script or Windows .exe.".into()),
        }
    }

    fn discover(&self) -> Result<Vec<DiscoveredGame>, String> {
        Ok(vec![])
    }

    fn launch_plan(&self, game: &Game, extra_args: &[String]) -> Result<LaunchPlan, String> {
        let exe = game
            .executable
            .as_deref()
            .ok_or("No executable configured for this game.")?;
        direct_plan(
            Path::new(exe),
            game.install_dir.as_deref().map(Path::new),
            extra_args,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(executable: Option<&str>, install_dir: Option<&str>) -> Game {
        Game {
            id: "local:m1".into(),
            platform: "local".into(),
            external_id: "m1".into(),
            name: "Imported".into(),
            installed: true,
            install_dir: install_dir.map(str::to_string),
            executable: executable.map(str::to_string),
            cover: None,
            hero: None,
            logo: None,
            platform_playtime_min: 0,
            tracked_seconds: 0,
            session_count: 0,
            last_played: None,
            favorite: false,
            description: None,
            tags: vec![],
            source: "manual".into(),
            size_bytes: None,
            added_at: 0,
            platform_data: serde_json::Value::Null,
        }
    }

    #[test]
    fn local_is_always_available_and_has_nothing_to_scan() {
        let a = LocalAdapter;
        assert_eq!(a.id(), "local");
        assert_eq!(a.name(), "Local");
        let d = a.detect();
        assert!(d.detected && d.connected);
        assert!(d.account.is_none(), "there is no account to sign in to");
        assert!(!d.details.is_empty());
        assert!(
            a.discover().unwrap().is_empty(),
            "manual games live only in the database"
        );
    }

    #[test]
    fn launch_plan_needs_an_executable() {
        let err = LocalAdapter
            .launch_plan(&game(None, None), &[])
            .unwrap_err();
        assert!(err.contains("No executable configured"), "{err}");
    }

    #[test]
    fn launch_plan_uses_the_install_dir_as_the_working_directory() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("run.sh");
        std::fs::write(&exe, "#!/bin/sh\n").unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let g = game(exe.to_str(), sub.to_str());
        let plan = LocalAdapter
            .launch_plan(&g, &["--windowed".to_string()])
            .unwrap();
        assert_eq!(plan.program, exe);
        assert_eq!(plan.args, ["--windowed"]);
        assert_eq!(plan.cwd.as_deref(), Some(sub.as_path()));
        assert_eq!(plan.tracking, Tracking::Child);
        assert!(plan.supports_profile_env);

        // Without an install dir it falls back to the executable's folder.
        let plan = LocalAdapter
            .launch_plan(&game(exe.to_str(), None), &[])
            .unwrap();
        assert_eq!(plan.cwd.as_deref(), Some(dir.path()));

        // A relative or missing executable is refused.
        assert!(LocalAdapter
            .launch_plan(&game(Some("run.sh"), None), &[])
            .is_err());
        assert!(LocalAdapter
            .launch_plan(&game(dir.path().join("gone").to_str(), None), &[])
            .is_err());
    }
}
