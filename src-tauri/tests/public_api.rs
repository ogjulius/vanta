//! Tests that exercise `vanta_lib`'s public API the way the Tauri commands do,
//! from *outside* the crate. These catch accidental privacy regressions as well
//! as behaviour changes, and they pin the JSON wire format the Svelte frontend
//! depends on.

use vanta_lib::db::{self, Db};
use vanta_lib::error::AppError;
use vanta_lib::launcher;
use vanta_lib::models::{
    now_ts, ArtworkHints, DiscoveredGame, EnvVar, Game, GameProfile, GameQuery, GameUpdate,
    ManualGameInput, PLATFORMS,
};
use vanta_lib::platforms::{self, Tracking};
use vanta_lib::settings::Settings;
use vanta_lib::state::Paths;

fn discovered(platform: &str, ext: &str, name: &str) -> DiscoveredGame {
    DiscoveredGame {
        platform: platform.into(),
        external_id: ext.into(),
        name: name.into(),
        installed: true,
        ..Default::default()
    }
}

fn executable(dir: &std::path::Path, name: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join(name);
    std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p.to_string_lossy().into_owned()
}

// ---------------------------------------------------------------------------
// Library lifecycle through the public API
// ---------------------------------------------------------------------------

#[test]
fn library_lifecycle_is_reachable_from_outside_the_crate() {
    let mut database = Db::open_in_memory().unwrap();
    assert!(database.schema_version().unwrap() > 0);

    let report = database
        .apply_scan(
            "steam",
            &[
                discovered("steam", "730", "Counter-Strike 2"),
                discovered("steam", "570", "Dota 2"),
                // Wrong platform and blank names are refused, not stored.
                discovered("epic", "x", "Smuggled In"),
                discovered("steam", "  ", "Blank Id"),
                discovered("steam", "999", "   "),
            ],
        )
        .unwrap();
    assert_eq!(report.platform, "steam");
    assert_eq!(report.added, 2, "only the two valid Steam games are added");
    assert_eq!(report.updated, 0);
    assert!(report.error.is_none());

    let all = database.query_games(&GameQuery::default()).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(
        all.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(),
        ["Counter-Strike 2", "Dota 2"],
        "the default sort is by name, case insensitively"
    );

    let id = db::game_id("steam", "730");
    assert_eq!(id, "steam:730");
    let cs2 = database.get_game(&id).unwrap();
    assert_eq!(cs2.platform, "steam");
    assert_eq!(cs2.source, "auto");
    assert!(cs2.installed);

    // A second scan updates rather than duplicates, and keeps user data.
    database
        .update_game(
            &id,
            &GameUpdate {
                name: None,
                description: Some("my notes".into()),
                favorite: Some(true),
                executable: None,
                install_dir: None,
            },
        )
        .unwrap();
    let report = database
        .apply_scan("steam", &[discovered("steam", "730", "Counter-Strike 2")])
        .unwrap();
    assert_eq!(report.added, 0);
    assert_eq!(report.updated, 1);
    assert_eq!(
        report.marked_uninstalled, 1,
        "Dota 2 vanished from the scan, so it is marked uninstalled"
    );
    let cs2 = database.get_game(&id).unwrap();
    assert!(cs2.favorite, "a rescan must not clear user flags");
    assert_eq!(cs2.description.as_deref(), Some("my notes"));
    assert!(
        database.get_game(&db::game_id("steam", "570")).is_ok(),
        "missing games are never deleted"
    );

    // Filters.
    let installed_only = database
        .query_games(&GameQuery {
            install_status: Some("installed".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(installed_only.len(), 1);
    let favourites = database
        .query_games(&GameQuery {
            favorites_only: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(favourites.len(), 1);
    // A search term containing LIKE wildcards must be matched literally.
    let wildcard = database
        .query_games(&GameQuery {
            search: Some("%".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(wildcard.is_empty(), "`%` is escaped, not treated as a glob");
    let limited = database
        .query_games(&GameQuery {
            limit: Some(1),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(limited.len(), 1);

    // Tags round-trip.
    let tags = database
        .set_tags(&id, &["Co-op".into(), "FPS".into(), "co-op".into()])
        .unwrap();
    assert!(!tags.is_empty());
    assert!(database.all_tags().unwrap().iter().any(|t| t == "FPS"));
    let tagged = database
        .query_games(&GameQuery {
            tag: Some("fps".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(tagged.len(), 1, "tag filtering is case insensitive");

    // Profiles.
    let mut profile = database.get_profile(&id).unwrap();
    assert_eq!(profile.runner, "default");
    assert_eq!(profile.game_id, id);
    profile.launch_args = "-novid -high".into();
    profile.env = vec![EnvVar {
        key: "DXVK_HUD".into(),
        value: "fps".into(),
    }];
    let saved = database.save_profile(&profile).unwrap();
    assert_eq!(saved.launch_args, "-novid -high");
    assert_eq!(database.get_profile(&id).unwrap(), saved);
    let reset = database.reset_profile(&id).unwrap();
    assert_eq!(reset, GameProfile::default_for(&id));

    // Sessions and statistics.
    let started = now_ts() - 3600;
    let session = database.start_session(&id, started).unwrap();
    let ended = database
        .end_session(session, started + 1800, Some(0), None)
        .unwrap();
    assert_eq!(
        ended.status, "completed",
        "the status is derived from the error, not passed in"
    );
    assert_eq!(ended.duration_s, 1800);
    assert_eq!(ended.exit_code, Some(0));

    let crashed = database.start_session(&id, started).unwrap();
    let crashed = database
        .end_session(crashed, started + 5, Some(139), Some("segfault"))
        .unwrap();
    assert_eq!(crashed.status, "failed");

    let failed = database
        .record_failed_launch(&id, "exec format error")
        .unwrap();
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.duration_s, 0);
    assert_eq!(failed.error.as_deref(), Some("exec format error"));

    let stats = database.statistics().unwrap();
    assert_eq!(
        stats.total_tracked_seconds, 1800,
        "only completed sessions count towards playtime"
    );
    assert_eq!(stats.total_sessions, 1);
    assert_eq!(stats.failed_launches, 2);
    assert_eq!(stats.library_size, 2);
    assert_eq!(stats.installed_count, 1);
    assert_eq!(stats.games_played, 1);
    assert!(stats.per_game.iter().any(|g| g.game_id == id));
    assert_eq!(
        stats.last_7_days.len(),
        7,
        "empty days are filled in so the chart has a stable width"
    );

    assert_eq!(database.game_sessions(&id, 10).unwrap().len(), 3);
    assert_eq!(database.game_sessions(&id, 1).unwrap().len(), 1);

    // Removal tombstones an auto-discovered game instead of deleting it.
    database.remove_game(&id).unwrap();
    assert_eq!(
        database.query_games(&GameQuery::default()).unwrap().len(),
        1
    );
    assert!(database.excluded_games().unwrap().iter().any(|e| e.0 == id));
    database
        .apply_scan("steam", &[discovered("steam", "730", "Counter-Strike 2")])
        .unwrap();
    assert_eq!(
        database.query_games(&GameQuery::default()).unwrap().len(),
        1,
        "a removed game must not be resurrected by a rescan"
    );
    database.restore_game(&id).unwrap();
    assert_eq!(
        database.query_games(&GameQuery::default()).unwrap().len(),
        2
    );

    let export = database.export_config().unwrap();
    assert_eq!(export["app"], "VANTA");
    assert_eq!(export["format"], 1);
    assert_eq!(export["games"].as_array().unwrap().len(), 2);
    assert_eq!(export["profiles"].as_array().unwrap().len(), 2);
    assert!(export["tags"].is_array());
    assert!(export["settings"].is_object());
}

#[test]
fn settings_round_trip_through_the_database() {
    let database = Db::open_in_memory().unwrap();
    assert_eq!(database.load_settings().unwrap(), Settings::default());

    let wanted = Settings {
        theme: "graphite".into(),
        accent: "#22D3EE".into(),
        auto_scan: false,
        monitor_interval_ms: 99,
        ..Default::default()
    };
    let stored = database.save_settings(&wanted).unwrap();
    assert_eq!(stored.accent, "#22d3ee", "colours are normalised");
    assert_eq!(stored.monitor_interval_ms, 500, "intervals are clamped");
    assert_eq!(database.load_settings().unwrap(), stored);

    let rejected = Settings {
        theme: "neon-vaporwave".into(),
        ..Default::default()
    };
    assert!(database.save_settings(&rejected).is_err());
    assert_eq!(
        database.load_settings().unwrap(),
        stored,
        "a rejected save must not corrupt the stored settings"
    );
}

#[test]
fn platform_toggles_hide_games_without_deleting_them() {
    let mut database = Db::open_in_memory().unwrap();
    database
        .apply_scan("steam", &[discovered("steam", "1", "A")])
        .unwrap();
    database.set_platform_enabled("steam", false).unwrap();
    assert!(!database.platform_enabled("steam").unwrap());
    assert!(database
        .query_games(&GameQuery::default())
        .unwrap()
        .is_empty());
    assert!(
        database.get_game("steam:1").is_ok(),
        "disabling an integration keeps its data"
    );
    database.set_platform_enabled("steam", true).unwrap();
    assert_eq!(
        database.query_games(&GameQuery::default()).unwrap().len(),
        1
    );

    database
        .set_platform_sync("steam", Some("legendary exited with 1"))
        .unwrap();
    let (last, err) = database.platform_sync_info("steam").unwrap();
    assert!(last.is_some());
    assert_eq!(err.as_deref(), Some("legendary exited with 1"));
    database.set_platform_sync("steam", None).unwrap();
    assert_eq!(database.platform_sync_info("steam").unwrap().1, None);

    let (total, installed) = database.platform_counts("steam").unwrap();
    assert_eq!((total, installed), (1, 1));
}

#[test]
fn backup_and_restore_round_trips_a_real_file() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("vanta.db");
    let backup = dir.path().join("backup.db");
    let safety = dir.path().join("safety.db");

    let mut database = Db::open(&live).unwrap();
    database
        .apply_scan("steam", &[discovered("steam", "1", "Before Backup")])
        .unwrap();
    database.backup_to(&backup).unwrap();
    assert!(backup.is_file() && std::fs::metadata(&backup).unwrap().len() > 0);

    database
        .apply_scan("steam", &[discovered("steam", "2", "After Backup")])
        .unwrap();
    assert_eq!(
        database.query_games(&GameQuery::default()).unwrap().len(),
        2
    );

    database.restore_from(&backup, &safety).unwrap();
    let games = database.query_games(&GameQuery::default()).unwrap();
    assert_eq!(games.len(), 1);
    assert_eq!(games[0].name, "Before Backup");

    assert!(
        database
            .restore_from(&dir.path().join("nope.db"), &safety)
            .is_err(),
        "restoring a missing file is an error, not a silent wipe"
    );
}

#[test]
fn manual_games_are_validated() {
    let dir = tempfile::tempdir().unwrap();
    let exe = executable(dir.path(), "game.sh");
    let mut database = Db::open_in_memory().unwrap();

    let base = ManualGameInput {
        name: "My Game".into(),
        executable: exe.clone(),
        install_dir: None,
        launch_args: None,
        runner: None,
        platform: None,
        cover: None,
    };
    let game = database.add_manual_game(&base).unwrap();
    assert_eq!(game.platform, "local");
    assert_eq!(game.source, "manual");
    assert!(game.installed);
    assert_eq!(database.get_profile(&game.id).unwrap().runner, "native");

    assert!(
        database.add_manual_game(&base).is_err(),
        "the same executable must not be imported twice"
    );

    for bad in [
        ManualGameInput {
            name: "   ".into(),
            ..base.clone()
        },
        ManualGameInput {
            executable: "relative/path".into(),
            ..base.clone()
        },
        ManualGameInput {
            executable: dir.path().join("missing").to_string_lossy().into(),
            ..base.clone()
        },
        ManualGameInput {
            platform: Some("origin".into()),
            ..base.clone()
        },
        ManualGameInput {
            runner: Some("dosbox".into()),
            ..base.clone()
        },
    ] {
        assert!(
            database.add_manual_game(&bad).is_err(),
            "invalid manual input was accepted: {bad:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Launcher helpers (public, pure)
// ---------------------------------------------------------------------------

#[test]
fn launcher_argument_splitting_is_shell_free() {
    assert_eq!(
        launcher::split_args("--width 1920 --height 1080").unwrap(),
        ["--width", "1920", "--height", "1080"]
    );
    // Nothing is ever expanded: no globs, no variables, no subshells.
    assert_eq!(
        launcher::split_args("$HOME *.txt $(whoami) `id` ~/x").unwrap(),
        ["$HOME", "*.txt", "$(whoami)", "`id`", "~/x"]
    );
    assert_eq!(
        launcher::split_args(r#"'$HOME' "$(id)""#).unwrap(),
        ["$HOME", "$(id)"]
    );
    // Quotes glue onto the surrounding word, as a shell would.
    assert_eq!(
        launcher::split_args(r#"-opt="two words""#).unwrap(),
        ["-opt=two words"]
    );
    // An explicitly empty argument is preserved.
    assert_eq!(launcher::split_args("a '' b").unwrap(), ["a", "", "b"]);
    // Tabs and newlines are ordinary separators.
    assert_eq!(launcher::split_args("a\tb\nc").unwrap(), ["a", "b", "c"]);
    // Inside double quotes exactly four escapes are consumed: \" \\ \$ \`
    assert_eq!(launcher::split_args("\"a\\\"b\"").unwrap(), ["a\"b"]);
    assert_eq!(launcher::split_args("\"a\\\\b\"").unwrap(), ["a\\b"]);
    assert_eq!(launcher::split_args("\"a\\$b\"").unwrap(), ["a$b"]);
    // Anything else keeps its backslash, so `\n` stays two characters.
    assert_eq!(launcher::split_args("\"a\\nb\"").unwrap(), ["a\\nb"]);

    for bad in [
        "'unclosed",
        "\"unclosed",
        "trailing\\",
        "a\u{7}b",
        "nul\0byte",
    ] {
        assert!(
            launcher::split_args(bad).is_err(),
            "{bad:?} should not tokenize"
        );
    }
}

#[test]
fn launcher_sanitizes_ids_for_filesystem_use() {
    assert_eq!(launcher::sanitize_id("steam:730"), "steam_730");
    assert_eq!(launcher::sanitize_id("local-m18f2a"), "local-m18f2a");
    assert_eq!(
        launcher::sanitize_id("../../etc/passwd"),
        "______etc_passwd",
        "path traversal cannot survive sanitization"
    );
    assert_eq!(launcher::sanitize_id(""), "");
    assert_eq!(launcher::sanitize_id("ünïcode"), "_n_code");
}

#[test]
fn launcher_rejects_dangerous_profiles() {
    let mut profile = GameProfile::default_for("steam:730");
    assert!(launcher::validate_profile(&profile).is_ok());

    profile.env = (0..65)
        .map(|i| EnvVar {
            key: format!("VAR_{i}"),
            value: "x".into(),
        })
        .collect();
    assert!(
        launcher::validate_profile(&profile).is_err(),
        "the env var count is capped"
    );

    profile.env = vec![EnvVar {
        key: "PATH=evil".into(),
        value: "x".into(),
    }];
    assert!(launcher::validate_profile(&profile).is_err());

    profile.env = vec![EnvVar {
        key: "OK_NAME".into(),
        value: "has\0nul".into(),
    }];
    assert!(launcher::validate_profile(&profile).is_err());

    profile.env = vec![];
    profile.wine_prefix = Some("not/absolute".into());
    assert!(launcher::validate_profile(&profile).is_err());
    profile.wine_prefix = Some("/tmp/prefix".into());
    assert!(launcher::validate_profile(&profile).is_ok());
}

#[test]
fn direct_launch_plans_require_an_existing_absolute_executable() {
    let dir = tempfile::tempdir().unwrap();
    let exe = executable(dir.path(), "run.sh");
    let exe = std::path::Path::new(&exe);

    let plan = platforms::direct_plan(exe, None, &["--flag".to_string()]).unwrap();
    assert_eq!(plan.program, exe);
    assert_eq!(plan.args, ["--flag"]);
    assert_eq!(plan.cwd.as_deref(), Some(dir.path()));
    assert_eq!(plan.tracking, Tracking::Child);
    assert!(plan.supports_profile_env);

    assert!(platforms::direct_plan(std::path::Path::new("run.sh"), None, &[]).is_err());
    assert!(platforms::direct_plan(&dir.path().join("gone"), None, &[]).is_err());
}

// ---------------------------------------------------------------------------
// Wire format contracts the frontend relies on
// ---------------------------------------------------------------------------

fn sample_game() -> Game {
    Game {
        id: "steam:730".into(),
        platform: "steam".into(),
        external_id: "730".into(),
        name: "Counter-Strike 2".into(),
        installed: true,
        install_dir: Some("/games/cs2".into()),
        executable: None,
        cover: None,
        hero: None,
        logo: None,
        platform_playtime_min: 120,
        tracked_seconds: 600,
        session_count: 3,
        last_played: Some(1_763_990_000),
        favorite: true,
        description: None,
        tags: vec!["FPS".into()],
        source: "auto".into(),
        size_bytes: Some(42),
        added_at: 1_763_000_000,
        platform_data: serde_json::json!({ "appId": "730" }),
    }
}

#[test]
fn game_is_serialized_in_camel_case() {
    let json = serde_json::to_value(sample_game()).unwrap();
    for key in [
        "externalId",
        "installDir",
        "platformPlaytimeMin",
        "trackedSeconds",
        "sessionCount",
        "lastPlayed",
        "sizeBytes",
        "addedAt",
        "platformData",
    ] {
        assert!(json.get(key).is_some(), "missing camelCase key '{key}'");
    }
    assert!(
        json.get("external_id").is_none(),
        "snake_case keys must not appear on the wire"
    );
    // Round-trips byte for byte.
    assert_eq!(serde_json::from_value::<Game>(json).unwrap(), sample_game());
}

#[test]
fn effective_playtime_never_double_counts() {
    let mut game = sample_game();
    // Steam's own counter already includes VANTA's sessions.
    assert_eq!(game.effective_playtime_seconds(), 7200);
    game.tracked_seconds = 9000;
    assert_eq!(game.effective_playtime_seconds(), 9000);
    game.platform_playtime_min = 0;
    assert_eq!(game.effective_playtime_seconds(), 9000);
    game.tracked_seconds = 0;
    assert_eq!(game.effective_playtime_seconds(), 0);
}

#[test]
fn profiles_deserialize_from_partial_frontend_payloads() {
    let p: GameProfile = serde_json::from_str(r#"{"gameId":"steam:730"}"#).unwrap();
    assert_eq!(p, GameProfile::default_for("steam:730"));
    assert_eq!(p.runner, "default", "the runner default is explicit");

    let p: GameProfile =
        serde_json::from_str(r#"{"gameId":"g","runner":"wine","wrapper":"gamemoderun"}"#).unwrap();
    assert_eq!(p.runner, "wine");
    assert_eq!(p.wrapper, "gamemoderun");
    assert!(p.env.is_empty());

    // `gameId` is mandatory; a payload without it must be rejected.
    assert!(serde_json::from_str::<GameProfile>("{}").is_err());
}

#[test]
fn artwork_hints_keep_their_snake_case_keys() {
    // ArtworkHints is stored in the database, not sent to the UI, so unlike
    // Game it deliberately has no camelCase rename. Pinned so a careless
    // `rename_all` does not silently invalidate every stored hint blob.
    let json = serde_json::to_value(ArtworkHints {
        cover_local: Some("/a.png".into()),
        ..Default::default()
    })
    .unwrap();
    assert!(json.get("cover_local").is_some());
    assert!(json.get("coverLocal").is_none());
}

#[test]
fn query_defaults_are_inert() {
    let q = GameQuery::default();
    assert!(q.search.is_none());
    assert!(q.platforms.is_empty());
    assert!(q.install_status.is_none());
    assert!(!q.favorites_only);
    assert!(!q.played_only);
    assert!(q.tag.is_none());
    assert!(q.sort.is_none());
    assert!(q.limit.is_none());
    // Deserializing from an empty object is equivalent.
    assert_eq!(serde_json::from_str::<GameQuery>("{}").unwrap(), q);
}

#[test]
fn platform_list_matches_the_shipped_adapters() {
    let adapters: Vec<&str> = platforms::all_adapters().iter().map(|a| a.id()).collect();
    assert_eq!(adapters, PLATFORMS);
    for id in PLATFORMS {
        let adapter = platforms::adapter_for(id).unwrap();
        assert_eq!(adapter.id(), *id);
        assert!(!adapter.name().is_empty());
    }
    assert!(platforms::adapter_for("origin").is_none());
}

#[test]
fn now_ts_is_a_plausible_unix_timestamp() {
    // Later than 2023-11-14 and before 2100.
    let t = now_ts();
    assert!(t > 1_700_000_000, "{t}");
    assert!(t < 4_102_444_800, "{t}");
}

// ---------------------------------------------------------------------------
// Errors and paths
// ---------------------------------------------------------------------------

#[test]
fn errors_carry_a_stable_kind_and_message() {
    let cases: Vec<(AppError, &str, &str)> = vec![
        (
            AppError::NotFound("game 'x' not found".into()),
            "not_found",
            "game 'x' not found",
        ),
        (
            AppError::Invalid("bad value".into()),
            "invalid",
            "bad value",
        ),
        (
            AppError::Launch("cannot spawn".into()),
            "launch",
            "cannot spawn",
        ),
        (
            AppError::Platform("steam missing".into()),
            "platform",
            "steam missing",
        ),
        (AppError::Other("boom".into()), "other", "boom"),
    ];
    for (err, kind, message) in cases {
        assert_eq!(err.kind(), kind);
        assert_eq!(err.to_string(), message);
        let json = serde_json::to_value(&err).unwrap();
        assert_eq!(json["kind"], kind);
        assert_eq!(json["message"], message);
        assert_eq!(
            json.as_object().unwrap().len(),
            2,
            "the error payload is exactly {{ kind, message }}"
        );
    }
}

#[test]
fn error_conversions_preserve_their_kind() {
    let io: AppError = std::io::Error::new(std::io::ErrorKind::NotFound, "nope").into();
    assert_eq!(io.kind(), "io");
    assert!(io.to_string().starts_with("I/O error:"));

    let json: AppError = serde_json::from_str::<i32>("not json").unwrap_err().into();
    assert_eq!(json.kind(), "serialization");

    let sql: AppError = rusqlite_no_rows().into();
    assert_eq!(sql.kind(), "database");
    assert!(sql.to_string().starts_with("database error:"));

    let other: AppError = anyhow::anyhow!("deep").context("shallow").into();
    assert_eq!(other.kind(), "other");
    assert!(
        other.to_string().contains("deep") && other.to_string().contains("shallow"),
        "the anyhow context chain is kept: {other}"
    );
}

/// A cheap, deterministic `rusqlite::Error` without touching a database.
fn rusqlite_no_rows() -> rusqlite::Error {
    rusqlite::Error::QueryReturnedNoRows
}

#[test]
fn paths_are_derived_from_one_data_directory() {
    let paths = Paths::new("/home/p/.local/share/vanta".into());
    assert_eq!(
        paths.db,
        std::path::Path::new("/home/p/.local/share/vanta/vanta.db")
    );
    assert_eq!(paths.artwork, paths.data.join("artwork"));
    assert_eq!(paths.logs, paths.data.join("logs"));
    assert_eq!(paths.backups, paths.data.join("backups"));
    assert_eq!(paths.prefixes, paths.data.join("prefixes"));
    assert_eq!(
        paths.data,
        std::path::Path::new("/home/p/.local/share/vanta")
    );
}
