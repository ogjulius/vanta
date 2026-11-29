//! Integration tests that drive the real platform parsers against golden
//! fixture files captured from (or faithfully modelled on) real Steam, Epic
//! and GOG installations.
//!
//! These run against the crate's *public* API only, which also proves the
//! parsing surface is usable from outside `vanta_lib`.

use std::path::{Path, PathBuf};

use vanta_lib::platforms::{epic, gog, steam, PlatformAdapter};
use vanta_lib::vdf::{self, Vdf};

/// The STEAMID64 of `current_account` in `loginusers.vdf`, minus the
/// STEAMID64 base, which is the directory name Steam uses under `userdata/`.
const USERDATA_ID: &str = "127388593";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn read_fixture(rel: &str) -> String {
    let p = fixtures().join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("missing fixture {}: {e}", p.display()))
}

fn write(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

/// Copy a fixture file verbatim into a scratch tree.
fn place(rel_fixture: &str, dest: &Path) {
    write(dest, &read_fixture(rel_fixture));
}

// ---------------------------------------------------------------------------
// Raw VDF golden files
// ---------------------------------------------------------------------------

#[test]
fn golden_libraryfolders_vdf_structure() {
    let doc = vdf::parse(&read_fixture("steam/libraryfolders.vdf")).unwrap();
    let folders = doc.get("libraryfolders").and_then(Vdf::as_map).unwrap();
    assert_eq!(folders.len(), 2, "two library folders in the fixture");
    assert_eq!(
        doc.path(&["libraryfolders", "1", "label"])
            .and_then(Vdf::as_str),
        Some("Fast NVMe")
    );
    // Nested `apps` block: app id -> size on disk.
    assert_eq!(
        doc.path(&["libraryfolders", "0", "apps", "730"])
            .and_then(Vdf::as_str),
        Some("35651584000")
    );
    // Negative numbers are just strings to the parser.
    assert_eq!(
        doc.path(&["libraryfolders", "0", "contentid"])
            .and_then(Vdf::as_str),
        Some("-4040874264838463647")
    );
    // Empty quoted values survive as empty strings, not as missing keys.
    assert_eq!(
        doc.path(&["libraryfolders", "0", "label"])
            .and_then(Vdf::as_str),
        Some("")
    );
}

#[test]
fn golden_appmanifest_acf_structure() {
    let doc = vdf::parse(&read_fixture("steam/appmanifest_730.acf")).unwrap();
    let app = doc.get("AppState").unwrap();
    assert_eq!(app.str_at("appid"), Some("730"));
    assert_eq!(app.str_at("name"), Some("Counter-Strike 2"));
    assert_eq!(app.str_at("StateFlags"), Some("4"));
    assert_eq!(
        app.str_at("installdir"),
        Some("Counter-Strike Global Offensive")
    );
    // Two levels of nesting below AppState.
    assert_eq!(
        app.path(&["InstalledDepots", "731", "manifest"])
            .and_then(Vdf::as_str),
        Some("1234567890123456789")
    );
    // A map whose values are plain strings, not blocks.
    assert_eq!(
        app.path(&["SharedDepots", "228990"]).and_then(Vdf::as_str),
        Some("228980")
    );
    assert_eq!(
        app.path(&["UserConfig", "BetaKey"]).and_then(Vdf::as_str),
        Some("")
    );
    // Lookups are case insensitive, as Valve's own files are inconsistent.
    assert_eq!(
        app.path(&["userconfig", "LANGUAGE"]).and_then(Vdf::as_str),
        Some("english")
    );
}

#[test]
fn golden_localconfig_vdf_escapes_and_comments() {
    // The fixture opens with a `//` comment line.
    let doc = vdf::parse(&read_fixture("steam/localconfig.vdf")).unwrap();
    let apps = doc
        .path(&["UserLocalConfigStore", "Software", "Valve", "Steam", "apps"])
        .and_then(Vdf::as_map)
        .unwrap();
    assert_eq!(apps.len(), 3);
    assert_eq!(
        apps.get("730").and_then(|a| a.str_at("Playtime")),
        Some("74520")
    );
    // `\\` in the file is a single backslash after parsing.
    assert_eq!(
        doc.path(&[
            "UserLocalConfigStore",
            "system",
            "InGameOverlayScreenshotSaveUncompressedPath"
        ])
        .and_then(Vdf::as_str),
        Some("C:\\Users\\player\\Pictures")
    );
}

#[test]
fn golden_truncated_manifest_is_an_error() {
    // A manifest interrupted mid-write must be reported, never half-parsed.
    assert!(vdf::parse(&read_fixture("steam/appmanifest_truncated.acf")).is_err());
}

// ---------------------------------------------------------------------------
// Steam adapter against a fixture-built Steam tree
// ---------------------------------------------------------------------------

/// Build a two-library Steam installation from the golden fixtures.
fn steam_tree(dir: &Path) -> steam::SteamAdapter {
    let root = dir.join("Steam");
    let lib2 = dir.join("SteamLibrary");

    let libraryfolders = read_fixture("steam/libraryfolders.vdf")
        .replace("__ROOT__", root.to_str().unwrap())
        .replace("__LIB2__", lib2.to_str().unwrap());
    write(&root.join("steamapps/libraryfolders.vdf"), &libraryfolders);

    place(
        "steam/appmanifest_730.acf",
        &root.join("steamapps/appmanifest_730.acf"),
    );
    place(
        "steam/appmanifest_1493710.acf",
        &root.join("steamapps/appmanifest_1493710.acf"),
    );
    place(
        "steam/appmanifest_truncated.acf",
        &root.join("steamapps/appmanifest_truncated.acf"),
    );
    place(
        "steam/appmanifest_1091500.acf",
        &lib2.join("steamapps/appmanifest_1091500.acf"),
    );
    place("steam/loginusers.vdf", &root.join("config/loginusers.vdf"));
    place(
        "steam/localconfig.vdf",
        &root.join(format!("userdata/{USERDATA_ID}/config/localconfig.vdf")),
    );
    write(
        &root.join("appcache/librarycache/730/library_600x900.jpg"),
        "jpeg",
    );
    write(
        &root.join("appcache/librarycache/730/library_hero.jpg"),
        "jpeg",
    );

    steam::SteamAdapter::with_roots(vec![root, dir.join("not-a-steam-install")])
}

#[test]
fn steam_fixture_tree_is_discovered_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let adapter = steam_tree(dir.path());

    assert_eq!(
        adapter.library_dirs().len(),
        2,
        "the extra library from libraryfolders.vdf is followed"
    );

    let mut games = adapter.discover().unwrap();
    games.sort_by(|a, b| a.external_id.cmp(&b.external_id));
    let ids: Vec<&str> = games.iter().map(|g| g.external_id.as_str()).collect();
    assert_eq!(
        ids,
        ["1091500", "730"],
        "Proton Experimental (a tool) and the truncated manifest are both skipped"
    );

    let cs2 = games.iter().find(|g| g.external_id == "730").unwrap();
    assert_eq!(cs2.name, "Counter-Strike 2");
    assert!(cs2.installed, "StateFlags 4 means fully installed");
    assert_eq!(cs2.size_bytes, Some(35_651_584_000));
    assert_eq!(
        cs2.platform_playtime_min,
        Some(74_520),
        "playtime comes from the user's localconfig.vdf"
    );
    assert_eq!(cs2.last_played, Some(1_763_990_000));
    assert!(cs2
        .install_dir
        .as_deref()
        .unwrap()
        .ends_with("steamapps/common/Counter-Strike Global Offensive"));
    assert!(cs2
        .artwork
        .cover_local
        .as_deref()
        .unwrap()
        .ends_with("library_600x900.jpg"));
    assert!(cs2
        .artwork
        .hero_local
        .as_deref()
        .unwrap()
        .ends_with("library_hero.jpg"));
    assert_eq!(
        cs2.artwork.cover_url.as_deref(),
        Some("https://cdn.cloudflare.steamstatic.com/steam/apps/730/library_600x900_2x.jpg")
    );

    let cp = games.iter().find(|g| g.external_id == "1091500").unwrap();
    assert_eq!(cp.name, "Cyberpunk 2077");
    assert!(
        !cp.installed,
        "StateFlags 1026 has no 'fully installed' bit set"
    );
    assert_eq!(
        cp.size_bytes, None,
        "SizeOnDisk 0 is not reported as a size"
    );
    assert_eq!(cp.last_played, None, "LastPlayed 0 is not a real timestamp");
    assert!(cp
        .install_dir
        .as_deref()
        .unwrap()
        .contains("SteamLibrary/steamapps/common/Cyberpunk 2077"));
}

#[test]
fn steam_fixture_tree_reports_user_and_downloads() {
    let dir = tempfile::tempdir().unwrap();
    let adapter = steam_tree(dir.path());

    let det = adapter.detect();
    assert!(det.detected && det.connected);
    assert_eq!(
        det.account.as_deref(),
        Some("Current Player"),
        "the account with MostRecent=1 wins, not the first one in the file"
    );
    assert!(!adapter.is_flatpak());

    let dl = adapter.downloads();
    assert_eq!(dl.len(), 1, "only the mid-update game is a download");
    assert_eq!(dl[0].app_id, "1091500");
    assert_eq!(dl[0].state, "downloading");
    assert_eq!(dl[0].bytes_total, 72_000_000_000);
    assert_eq!(dl[0].bytes_done, 18_000_000_000);
}

// ---------------------------------------------------------------------------
// Epic / Legendary
// ---------------------------------------------------------------------------

fn epic_tree(dir: &Path) -> PathBuf {
    let cfg = dir.join("legendary");
    let game_dir = dir.join("games/Fortnite");
    std::fs::create_dir_all(&game_dir).unwrap();
    write(
        &cfg.join("installed.json"),
        &read_fixture("epic/installed.json").replace("__GAMEDIR__", game_dir.to_str().unwrap()),
    );
    place("epic/user.json", &cfg.join("user.json"));
    for name in [
        "Fortnite",
        "GhostOfATale",
        "UnrealEngine",
        "FortniteSaveTheWorld",
    ] {
        place(
            &format!("epic/metadata/{name}.json"),
            &cfg.join(format!("metadata/{name}.json")),
        );
    }
    cfg
}

#[test]
fn epic_legendary_fixture_dir_is_parsed() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = epic_tree(dir.path());

    let mut games = epic::parse_legendary_dir(&cfg).unwrap();
    games.sort_by(|a, b| a.external_id.cmp(&b.external_id));
    let ids: Vec<&str> = games.iter().map(|g| g.external_id.as_str()).collect();
    assert_eq!(
        ids,
        ["Fortnite", "GhostOfATale"],
        "DLC (mainGameItem) and non-game categories (Unreal Engine) are excluded"
    );

    let fortnite = &games[0];
    assert_eq!(fortnite.name, "Fortnite");
    assert!(fortnite.installed, "install_path exists on disk");
    assert_eq!(fortnite.size_bytes, Some(97_523_175_424));
    assert!(fortnite
        .executable
        .as_deref()
        .unwrap()
        .ends_with("FortniteGame/Binaries/Win64/FortniteClient-Win64-Shipping.exe"));
    assert_eq!(
        fortnite.artwork.cover_url.as_deref(),
        Some("https://cdn1.epicgames.com/offer/fn/fortnite_tall.jpg")
    );
    assert_eq!(
        fortnite.artwork.hero_url.as_deref(),
        Some("https://cdn1.epicgames.com/offer/fn/fortnite_wide.jpg")
    );
    assert_eq!(
        fortnite.artwork.logo_url.as_deref(),
        Some("https://cdn1.epicgames.com/offer/fn/fortnite_logo.png")
    );
    assert_eq!(
        fortnite
            .platform_data
            .get("platform")
            .and_then(|v| v.as_str()),
        Some("Windows")
    );

    let ghost = &games[1];
    assert!(
        !ghost.installed,
        "install_path that does not exist means not installed"
    );
    assert_eq!(
        ghost.artwork.cover_url.as_deref(),
        Some("https://cdn1.epicgames.com/offer/ghost_thumb.jpg"),
        "Thumbnail is the documented fallback when DieselGameBoxTall is absent"
    );
    assert_eq!(
        ghost.artwork.hero_url.as_deref(),
        Some("https://cdn1.epicgames.com/offer/ghost_featured.jpg")
    );
    assert_eq!(ghost.artwork.logo_url, None);
}

#[test]
fn epic_detect_exposes_name_but_never_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = epic_tree(dir.path());
    let adapter = epic::EpicAdapter::with_configs(vec![(cfg, None, "Legendary")]);

    let det = adapter.detect();
    assert!(det.detected && det.connected);
    assert_eq!(det.account.as_deref(), Some("FixturePlayer"));

    let rendered = format!("{det:?}");
    for secret in ["eg1~", "THIS_TOKEN", "ALSO_SECRET", "bearer"] {
        assert!(
            !rendered.contains(secret),
            "detection output leaked '{secret}' from user.json"
        );
    }
}

// ---------------------------------------------------------------------------
// GOG via Heroic + standalone installers
// ---------------------------------------------------------------------------

#[test]
fn gog_heroic_fixture_dir_is_parsed() {
    let dir = tempfile::tempdir().unwrap();
    let heroic = dir.path().join("heroic");
    let game_dir = dir.path().join("Games/The Witcher");
    std::fs::create_dir_all(&game_dir).unwrap();

    place(
        "gog/heroic/store_cache/gog_library.json",
        &heroic.join("store_cache/gog_library.json"),
    );
    place(
        "gog/heroic/gog_store/config.json",
        &heroic.join("gog_store/config.json"),
    );
    write(
        &heroic.join("gog_store/installed.json"),
        &read_fixture("gog/heroic/gog_store/installed.json")
            .replace("__GAMEDIR__", game_dir.to_str().unwrap()),
    );

    let mut games = gog::parse_heroic_gog(&heroic);
    games.sort_by(|a, b| a.external_id.cmp(&b.external_id));
    let ids: Vec<&str> = games.iter().map(|g| g.external_id.as_str()).collect();
    assert_eq!(
        ids,
        ["1207664643", "1495134320", "9999999999"],
        "DLC entries and entries without an app name are skipped"
    );

    let witcher = &games[0];
    assert_eq!(witcher.name, "The Witcher: Enhanced Edition");
    assert!(witcher.installed);
    assert_eq!(witcher.install_dir.as_deref(), game_dir.to_str());
    assert_eq!(
        witcher.artwork.cover_url.as_deref(),
        Some("https://images.gog.com/witcher_square.jpg")
    );
    assert_eq!(
        witcher.artwork.hero_url.as_deref(),
        Some("https://images.gog.com/witcher_bg.jpg")
    );
    assert_eq!(
        witcher
            .platform_data
            .get("gamePlatform")
            .and_then(|v| v.as_str()),
        Some("windows")
    );
    // KNOWN LIMITATION: Heroic writes `install_size` as a JSON *string*, and the
    // adapter only accepts a JSON number, so the size is dropped. Asserted so a
    // future fix is a deliberate, visible change.
    assert_eq!(witcher.size_bytes, None);

    // KNOWN LIMITATION: `art_square` is present but empty for this entry, and
    // `platforms::str_field` stops at the first key that exists rather than the
    // first key with a non-empty value, so `art_cover` is never consulted.
    let disco = &games[1];
    assert_eq!(disco.name, "Disco Elysium");
    assert_eq!(disco.artwork.cover_url, None);

    let orphan = &games[2];
    assert!(!orphan.installed, "install_path does not exist");
    assert_eq!(
        orphan.name, "uninstalled-but-listed",
        "an installed-only entry falls back to its directory name"
    );

    let adapter = gog::GogAdapter::with_paths(vec![heroic], vec![]);
    let det = adapter.detect();
    assert!(det.detected && det.connected);
    assert_eq!(det.account.as_deref(), Some("fixture_gog_user"));
}

#[test]
fn gog_standalone_installer_is_parsed() {
    let dir = tempfile::tempdir().unwrap();
    let games_dir = dir.path().join("GOG Games");
    let game = games_dir.join("Stardew Valley");
    place("gog/standalone/gameinfo", &game.join("gameinfo"));
    std::fs::write(game.join("start.sh"), "#!/bin/sh\nexec ./Stardew\n").unwrap();

    // A directory with no gameinfo at all must simply be ignored.
    std::fs::create_dir_all(games_dir.join("not-a-game")).unwrap();
    // ...as must a gameinfo whose first line is blank.
    write(&games_dir.join("blank-title/gameinfo"), "\n1.0\n");

    let mut games = gog::parse_standalone(&games_dir);
    games.sort_by(|a, b| a.external_id.cmp(&b.external_id));
    assert_eq!(games.len(), 1);
    assert_eq!(games[0].name, "Stardew Valley");
    assert_eq!(
        games[0].external_id, "local-stardew-valley",
        "ids are slugified from the folder name"
    );
    assert!(games[0].installed, "start.sh is present");
    assert!(games[0]
        .executable
        .as_deref()
        .unwrap()
        .ends_with("start.sh"));
}

#[test]
fn gog_missing_dirs_are_reported_not_invented() {
    let adapter =
        gog::GogAdapter::with_paths(vec![], vec![PathBuf::from("/nonexistent/GOG Games")]);
    assert!(!adapter.detect().detected);
    assert!(adapter.discover().is_err());
    assert!(gog::parse_standalone(Path::new("/nonexistent/GOG Games")).is_empty());
    assert!(gog::heroic_library_entries(Path::new("/nonexistent/lib.json")).is_empty());
}
