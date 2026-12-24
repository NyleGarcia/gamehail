//! `tests/test_gamemodules.py`, ported. Its pipeline test
//! (`test_switching_module_reconfigures_the_pipeline`) belongs to `gamehaild`.

use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use gamehail_control::games::{self, GameModule};

fn write(directory: &Path, name: &str, body: &str) {
    fs::create_dir_all(directory).unwrap();
    fs::write(directory.join(format!("{name}.toml")), body).unwrap();
}

fn json(path: &Path) -> serde_json::Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// The modules seen by a user whose games directory holds one file.
fn with_user_file(name: &str, body: &str) -> BTreeMap<String, GameModule> {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), name, body);
    games::discover(dir.path())
}

fn processes(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

#[test]
fn bundled_list_matches_the_python_tree() {
    let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../src/gamehail/games");
    let mut files: Vec<(String, String)> = fs::read_dir(tree)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
        .map(|path| {
            let stem = path.file_stem().unwrap().to_str().unwrap().to_owned();
            (stem, fs::read_to_string(path).unwrap())
        })
        .collect();
    files.sort();
    let listed = games::BUNDLED.map(|(stem, text)| (stem.to_owned(), text.to_owned()));
    let names = |list: &[(String, String)]| list.iter().map(|f| f.0.clone()).collect::<Vec<_>>();
    assert_eq!(names(&files), names(&listed));
    assert!(files == listed, "a compiled-in module is stale");
}

#[test]
fn bundled_modules_load() {
    let modules = games::discover(Path::new("/nonexistent"));
    assert!(modules.contains_key("generic"));
    let sc = &modules["star-citizen"];
    assert!(sc.detect.contains(&"StarCitizen.exe".to_owned()));
    assert!(sc.allowed_tools.contains(&"mcp__starorg-codex".to_owned()));
    assert!(sc.vocabulary.contains(&"Laranite".to_owned()));
    // The Python test also wants an MCP server here, but it reads the real user directory:
    // the shipped file names none, on purpose (a server address is the user's own).
    assert!(sc.mcp.is_empty() && sc.mcp_config.is_none());
}

#[test]
fn user_module_overrides_a_bundled_one() {
    let modules = with_user_file(
        "star-citizen",
        r#"
        [game]
        id = "star-citizen"
        name = "Star Citizen (mine)"
        detect = ["StarCitizen.exe"]
        "#,
    );
    assert_eq!(modules["star-citizen"].name, "Star Citizen (mine)");
}

#[test]
fn detection_matches_a_running_process() {
    let modules = with_user_file(
        "othergame",
        r#"
        [game]
        id = "othergame"
        name = "Other Game"
        detect = ["OtherGame.exe"]
        "#,
    );
    let running = processes(&["bash", "othergame.EXE", "kwin_wayland"]);
    assert_eq!(games::detect(&modules, &running).unwrap().id, "othergame");
    assert_eq!(games::detect(&modules, &processes(&["bash"])), None);
}

#[test]
fn running_processes_include_this_one() {
    let own = fs::read_to_string("/proc/self/comm").unwrap();
    assert!(games::running_processes().contains(&own.trim().to_owned()));
}

#[test]
fn resolve_prefers_the_override_then_detection_then_default() {
    let modules = games::discover(Path::new("/nonexistent"));
    let running = processes(&["StarCitizen.exe"]);
    let resolve = |auto, pinned| {
        games::resolve(&modules, &running, "generic", auto, pinned).map(|m| m.id.as_str())
    };
    assert_eq!(resolve(true, Some("generic")), Some("generic"));
    assert_eq!(resolve(true, None), Some("star-citizen"));
    assert_eq!(resolve(true, Some("")), Some("star-citizen"));
    assert_eq!(resolve(true, Some("no-such-game")), Some("star-citizen"));
    assert_eq!(resolve(false, None), Some("generic"));
    assert_eq!(games::resolve(&modules, &[], "gone", true, None), None);
}

#[test]
fn inline_mcp_becomes_a_real_mcp_json() {
    let home = std::env::var("HOME").unwrap();
    let modules = with_user_file(
        "withmcp",
        r#"
        [game]
        id = "withmcp"
        [mcp.thing]
        command = "node"
        args = ["$HOME/src/thing/index.js"]
        "#,
    );
    let work = tempfile::tempdir().unwrap();
    let path = modules["withmcp"]
        .mcp_config_path(&work.path().join("work"))
        .unwrap()
        .unwrap();
    assert_eq!(
        json(&path)["mcpServers"]["thing"]["args"][0],
        format!("{home}/src/thing/index.js")
    );
}

/// The file can hold a bearer token, and the Python daemon leaves one at the same path that
/// everyone can read.
#[test]
fn the_generated_mcp_json_is_private() {
    let modules = with_user_file("gw", "[mcp.a]\nurl = 'https://x/'\nheaders = { A = 'b' }");
    let work = tempfile::tempdir().unwrap();
    let old = work.path().join("mcp-gw.json");
    fs::write(&old, "old").unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o644)).unwrap();
    let reader = fs::File::open(&old).unwrap();

    let path = modules["gw"].mcp_config_path(work.path()).unwrap().unwrap();
    assert_eq!(path, old);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(json(&path)["mcpServers"]["a"]["headers"]["A"], "b");
    // Someone who had the old file open does not get the new content.
    assert_eq!(std::io::read_to_string(reader).unwrap(), "old");
    assert_eq!(
        fs::read_dir(work.path()).unwrap().count(),
        1,
        "temp file left"
    );
}

#[test]
fn an_mcp_entry_that_cannot_be_json_is_an_error() {
    let work = tempfile::tempdir().unwrap();
    for body in ["[mcp]\nthing = 'x'", "[mcp.thing]\nsince = 2026-01-01"] {
        let modules = with_user_file("bad", body);
        assert!(modules["bad"].mcp_config_path(work.path()).is_err());
    }
}

#[test]
fn a_broken_module_is_skipped_not_fatal() {
    for body in ["this is not toml {{{", "game = 'x'", "mcp = 3"] {
        let modules = with_user_file("broken", body);
        assert!(!modules.contains_key("broken"));
        assert!(
            modules.contains_key("generic"),
            "one bad file hid the good ones"
        );
    }
}

#[test]
fn user_module_merges_onto_bundled_one_instead_of_replacing_it() {
    let modules = with_user_file(
        "star-citizen",
        r#"
        [mcp.starorg-codex]
        type = "http"
        url = "https://gateway.example/servers/starorg-codex/mcp/"
        "#,
    );
    let sc = &modules["star-citizen"];
    assert_eq!(
        serde_json::to_value(&sc.mcp).unwrap(),
        serde_json::json!({"starorg-codex": {
            "type": "http", "url": "https://gateway.example/servers/starorg-codex/mcp/"}})
    );
    assert!(sc.system_prompt.contains("Star Citizen"));
    assert!(sc.vocabulary.contains(&"Laranite".to_owned()));
    assert_eq!(
        sc.detect,
        ["StarCitizen.exe", "RSI Launcher", "StarCitizen_Launcher"]
    );
}

#[test]
fn user_module_can_override_a_bundled_field_while_keeping_others() {
    let modules = with_user_file("star-citizen", "[game]\nmodel = 'opus'");
    let sc = &modules["star-citizen"];
    assert_eq!(sc.model.as_deref(), Some("opus"));
    assert!(sc.system_prompt.contains("Star Citizen"));
}

#[test]
fn user_mcp_server_is_added_alongside_a_bundled_one_not_instead_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let (bundled, user) = (dir.path().join("bundled"), dir.path().join("user"));
    write(
        &bundled,
        "hasmcp",
        "[game]\nid = 'hasmcp'\n[mcp.second]\ncommand = 'two'",
    );
    write(
        &user,
        "hasmcp",
        "[game]\nid = 'hasmcp'\n[mcp.first]\ncommand = 'one'",
    );
    let modules = games::combine(games::load_dir(&bundled), games::load_dir(&user));
    let servers: Vec<&String> = modules["hasmcp"].mcp.keys().collect();
    assert_eq!(servers, ["second", "first"]);
}

#[test]
fn an_existing_mcp_json_wins_over_inline_servers() {
    let modules = with_user_file(
        "own",
        "[game]\nmcp_config = '~/$NO_SUCH_VARIABLE/mcp.json'\n[mcp.x]\ncommand = 'y'",
    );
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    let path = modules["own"].mcp_config_path(Path::new("/nonexistent"));
    assert_eq!(path.unwrap(), Some(home.join("$NO_SUCH_VARIABLE/mcp.json")));
}

#[test]
fn prewarm_lists_calls_and_skips_what_is_none() {
    let body = r#"
        [game]
        prewarm = [
          ["search", { query = "Gladius" }],
          ["item"],
          "search",
          ["where_mined", { ore = "Quantainium", limit = 1 }],
        ]
    "#;
    let module = &with_user_file("mine", body)["mine"];
    let want = [
        ("search".to_owned(), serde_json::json!({"query": "Gladius"})),
        (
            "where_mined".to_owned(),
            serde_json::json!({"ore": "Quantainium", "limit": 1}),
        ),
    ];
    assert_eq!(module.prewarm, want);
    assert!(with_user_file("other", "")["other"].prewarm.is_empty());
}
