//! Game modules: one TOML file per game (`src/gamehail/gamemodules.py`, `docs/games.md`).
//!
//! Search order, later wins on the same id:
//!
//! 1. the modules shipped with gamehail: [`BUNDLED`], compiled in from
//!    `src/gamehail/games/*.toml` so both daemons answer from the same files
//! 2. `~/.config/gamehail/games/*.toml`
//!
//! A user file of the same id **merges** onto the bundled one, see [`merge_module_data`].

use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use log::{error, warn};
use serde_json::{Map, Value as Json};
use toml::{Table, Value};

use crate::{
    config::parse_toml,
    paths::{expand_user, expand_vars},
};

/// The shipped modules as `(file stem, TOML text)`. Adding a game to
/// `src/gamehail/games/` needs a line here; the test `bundled_list_matches_the_python_tree`
/// fails when the two drift.
pub const BUNDLED: [(&str, &str); 6] = [
    (
        "elden-ring",
        include_str!("../../../../src/gamehail/games/elden-ring.toml"),
    ),
    (
        "elite-dangerous",
        include_str!("../../../../src/gamehail/games/elite-dangerous.toml"),
    ),
    (
        "generic",
        include_str!("../../../../src/gamehail/games/generic.toml"),
    ),
    (
        "minecraft",
        include_str!("../../../../src/gamehail/games/minecraft.toml"),
    ),
    (
        "star-citizen",
        include_str!("../../../../src/gamehail/games/star-citizen.toml"),
    ),
    (
        "world-of-warcraft",
        include_str!("../../../../src/gamehail/games/world-of-warcraft.toml"),
    ),
];

/// One game: its MCP servers, prompt, vocabulary and respellings.
#[derive(Debug, Clone, PartialEq)]
pub struct GameModule {
    /// `[game] id`, else the file stem.
    pub id: String,
    /// `[game] name`, else the file stem.
    pub name: String,
    /// Substrings matched, case-insensitively, against `/proc/<pid>/comm`.
    pub detect: Vec<String>,
    pub system_prompt: String,
    pub allowed_tools: Vec<String>,
    /// `vocabulary`, then `vocabulary_static`, then `vocabulary_generated`: order kept,
    /// duplicates dropped at their later positions.
    pub vocabulary: Vec<String>,
    /// Written form -> spoken form.
    pub pronounce: BTreeMap<String, String>,
    /// `[tool, arguments]` calls that make the MCP server read its slow data early.
    pub prewarm: Vec<(String, Json)>,
    /// MCP tool that lists the current build's names, `""` for none.
    pub names_tool: String,
    /// The top-level `[mcp.<server>]` tables, as written.
    pub mcp: Table,
    /// `[game] mcp_config`: an existing mcp.json used instead of the inline tables. `$VAR`
    /// and `~` expanded. As in Python, a top-level `mcp_config` counts only in a file with
    /// no `[game]` table.
    pub mcp_config: Option<PathBuf>,
    /// `[game] mcp_fallback`: an mcp.json used while `mcp_config`'s hosted server is down.
    /// Expanded in the same way.
    pub mcp_fallback: Option<PathBuf>,
    /// As written; an empty string means "do not change it", like `None`.
    pub model: Option<String>,
    /// As written; an empty string means "do not change it", like `None`.
    pub effort: Option<String>,
    /// Site whose pages the Open Lab Page key opens (https); empty = none.
    pub lab: String,
    /// The file this came from; `None` for a bundled module with no user file.
    pub source: Option<PathBuf>,
}

/// One module file as parsed, before merging.
#[derive(Debug, Clone, PartialEq)]
pub struct RawModule {
    /// The file name without `.toml`: the id and name of a module that sets neither.
    pub stem: String,
    /// `None` for a module compiled in.
    pub source: Option<PathBuf>,
    pub data: Table,
}

impl RawModule {
    /// `[game] id`, else the file stem.
    fn id(&self) -> String {
        text(game_table(&self.data), "id")
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| self.stem.clone())
    }
}

/// `data.get("game", data)`: a file without a `[game]` table is itself the game table.
fn game_table(data: &Table) -> &Table {
    data.get("game").and_then(Value::as_table).unwrap_or(data)
}

/// A string field. One of another type is logged and treated as absent; Python would carry
/// it along and fail where it is used.
fn text(game: &Table, key: &str) -> Option<String> {
    let value = game.get(key)?;
    let text = value.as_str().map(str::to_owned);
    if text.is_none() {
        warn!(
            "game module: `{key}` should be a string, found {}",
            value.type_str()
        );
    }
    text
}

/// A list-of-strings field, empty when absent. See [`text`] for wrong types.
fn texts(game: &Table, key: &str) -> Vec<String> {
    let Some(value) = game.get(key) else {
        return Vec::new();
    };
    let Some(items) = value.as_array() else {
        warn!(
            "game module: `{key}` should be a list, found {}",
            value.type_str()
        );
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            if !item.is_str() {
                warn!("game module: `{key}` has an entry that is not a string: {item}");
            }
            item.as_str().map(str::to_owned)
        })
        .collect()
}

/// `prewarm = [["search", { query = "Gladius" }], ...]`. An entry of another shape is logged
/// and skipped: it costs a slow first question, nothing else.
fn prewarm_calls(game: &Table) -> Vec<(String, Json)> {
    let entries = game.get("prewarm").and_then(Value::as_array);
    entries
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let call = entry.as_array().and_then(|call| match &call[..] {
                [Value::String(tool), arguments @ Value::Table(_)] => {
                    Some((tool.clone(), to_json(arguments).ok()?))
                }
                _ => None,
            });
            if call.is_none() {
                warn!(
                    "game module: `prewarm` has an entry that is not [tool, {{arguments}}]: {entry}"
                );
            }
            call
        })
        .collect()
}

impl GameModule {
    /// Build a module from a parsed document. `[game]` may be absent, in which case the
    /// top level is read as the game table (`data.get("game", data)`).
    pub fn from_table(data: &Table, stem: &str, source: Option<PathBuf>) -> Self {
        let game = game_table(data);
        let or_stem = |key| {
            text(game, key)
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| stem.to_owned())
        };
        let file = |key| {
            text(game, key)
                .filter(|p| !p.is_empty())
                .map(|p| expand_user(&expand_vars(&p)))
        };
        let mut seen = HashSet::new();
        let vocabulary = ["vocabulary", "vocabulary_static", "vocabulary_generated"]
            .into_iter()
            .flat_map(|key| texts(game, key))
            .filter(|term| seen.insert(term.clone()))
            .collect();
        let pronounce = match game.get("pronounce").and_then(Value::as_table) {
            Some(table) => table
                .keys()
                .filter_map(|written| Some((written.clone(), text(table, written)?)))
                .collect(),
            None => BTreeMap::new(),
        };
        Self {
            id: or_stem("id"),
            name: or_stem("name"),
            detect: texts(game, "detect"),
            system_prompt: text(game, "system_prompt").unwrap_or_default(),
            allowed_tools: texts(game, "allowed_tools"),
            vocabulary,
            pronounce,
            prewarm: prewarm_calls(game),
            names_tool: text(game, "names_tool").unwrap_or_default(),
            mcp: table_at(data, "mcp"),
            mcp_config: file("mcp_config"),
            mcp_fallback: file("mcp_fallback"),
            model: text(game, "model"),
            effort: text(game, "effort"),
            lab: text(game, "lab").unwrap_or_default(),
            source,
        }
    }

    /// Where `claude --mcp-config` should read this module's servers from.
    ///
    /// `mcp_config` wins. Otherwise the inline tables are written to
    /// `<work_dir>/mcp-<id>.json` as `{"mcpServers": {...}}`, with `$VAR` expanded in each
    /// server's `command`, `url` and `args`. `None` when the module names no server.
    ///
    /// The file can hold a bearer token (`headers`, `env`, an expanded variable), so it is
    /// mode `0600` from the moment it exists, and it replaces a readable one that the
    /// Python daemon left at the same path.
    pub fn mcp_config_path(&self, work_dir: &Path) -> io::Result<Option<PathBuf>> {
        if let Some(path) = &self.mcp_config {
            return Ok(Some(path.clone()));
        }
        if self.mcp.is_empty() {
            return Ok(None);
        }
        let mut servers = Map::new();
        for (name, entry) in &self.mcp {
            let Some(entry) = entry.as_table() else {
                return Err(invalid(format!("[mcp] {name} is not a table")));
            };
            let mut server = Map::new();
            for (key, value) in entry {
                let value = match (key.as_str(), value) {
                    ("command" | "url", value) => expanded(value),
                    ("args", Value::Array(args)) => {
                        Json::Array(args.iter().map(expanded).collect())
                    }
                    (_, value) => to_json(value)?,
                };
                server.insert(key.clone(), value);
            }
            servers.insert(name.clone(), Json::Object(server));
        }
        let document = Json::Object(Map::from_iter([(
            "mcpServers".to_owned(),
            Json::Object(servers),
        )]));
        fs::create_dir_all(work_dir)?;
        let out = work_dir.join(format!("mcp-{}.json", self.id));
        write_private(&out, &serde_json::to_vec_pretty(&document)?)?;
        Ok(Some(out))
    }
}

/// `os.path.expandvars(str(value))`.
fn expanded(value: &Value) -> Json {
    Json::String(match value {
        Value::String(text) => expand_vars(text),
        Value::Boolean(true) => "True".to_owned(),
        Value::Boolean(false) => "False".to_owned(),
        other => other.to_string(),
    })
}

/// TOML as JSON. Dates, infinities and NaN have no JSON form and are an error.
fn to_json(value: &Value) -> io::Result<Json> {
    Ok(match value {
        Value::String(v) => Json::from(v.as_str()),
        Value::Integer(v) => Json::from(*v),
        Value::Boolean(v) => Json::from(*v),
        Value::Float(v) if v.is_finite() => Json::from(*v),
        Value::Float(_) | Value::Datetime(_) => {
            return Err(invalid(format!("{value} cannot be written as JSON")));
        }
        Value::Array(items) => Json::Array(items.iter().map(to_json).collect::<Result<_, _>>()?),
        Value::Table(table) => Json::Object(
            table
                .iter()
                .map(|(key, item)| Ok((key.clone(), to_json(item)?)))
                .collect::<io::Result<_>>()?,
        ),
    })
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Replace `path` with a file only its owner can read. Written beside it and renamed, so
/// there is no moment when the content is readable by others or half there, and an existing
/// file's wider mode is not inherited.
fn write_private(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    let tmp = path.with_file_name(name);
    // Left by a killed process that had this pid. `create_new` below needs it gone, and
    // must stay `create_new`: it never opens a file or link someone else put there.
    let _ = fs::remove_file(&tmp);
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut file| file.write_all(content))
        .and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// A sub-table, empty when absent.
fn table_at(data: &Table, key: &str) -> Table {
    data.get(key)
        .and_then(Value::as_table)
        .cloned()
        .unwrap_or_default()
}

/// A user module adds to and overrides the bundled module of the same id; it does not
/// replace it.
///
/// - `[game]`: key by key, the user's value wins
/// - `[mcp]`: server by server, so adding `[mcp.scmcp]` keeps a bundled `[mcp.other]`
/// - top-level `mcp_config`: taken from the user file when present
/// - every other top-level key: the bundled value
pub fn merge_module_data(base: &Table, overlay: &Table) -> Table {
    let mut merged = base.clone();
    for key in ["game", "mcp"] {
        let mut table = table_at(base, key);
        table.extend(table_at(overlay, key));
        if !table.is_empty() {
            merged.insert(key.to_owned(), Value::Table(table));
        }
    }
    if let Some(path) = overlay.get("mcp_config") {
        merged.insert("mcp_config".to_owned(), path.clone());
    }
    merged
}

/// Every module file in a directory, keyed by game id; of two files with the same id the
/// later name wins. A file that does not parse is logged and skipped; a missing directory
/// is empty.
pub fn load_dir(directory: &Path) -> BTreeMap<String, RawModule> {
    let Ok(entries) = fs::read_dir(directory) else {
        return BTreeMap::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.as_os_str().as_encoded_bytes().ends_with(b".toml"))
        .collect();
    paths.sort();
    let mut found = BTreeMap::new();
    for path in paths {
        let parsed = fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|text| parse_module(&text));
        match parsed {
            Ok(data) => {
                let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                let raw = RawModule {
                    stem: stem.into_owned(),
                    source: Some(path),
                    data,
                };
                found.insert(raw.id(), raw);
            }
            Err(reason) => error!("ignoring game module {}: {reason}", path.display()),
        }
    }
    found
}

fn parse_module(text: &str) -> Result<Table, String> {
    let data = parse_toml(text).map_err(|e| e.to_string())?;
    for key in ["game", "mcp"] {
        if let Some(value) = data.get(key).filter(|v| !v.is_table()) {
            return Err(format!(
                "`{key}` should be a table, found {}",
                value.type_str()
            ));
        }
    }
    Ok(data)
}

/// [`BUNDLED`], parsed.
fn bundled() -> BTreeMap<String, RawModule> {
    let mut found = BTreeMap::new();
    for (stem, text) in BUNDLED {
        match parse_module(text) {
            Ok(data) => {
                let raw = RawModule {
                    stem: stem.to_owned(),
                    source: None,
                    data,
                };
                found.insert(raw.id(), raw);
            }
            Err(reason) => error!("ignoring bundled game module {stem}: {reason}"),
        }
    }
    found
}

/// All modules: [`BUNDLED`] merged with `user_dir`.
///
/// Ordered by id. Python iterates a set here, so which of two modules with overlapping
/// `detect` strings wins is unspecified there; in Rust the lower id wins.
pub fn discover(user_dir: &Path) -> BTreeMap<String, GameModule> {
    combine(bundled(), load_dir(user_dir))
}

/// [`discover`] on two sets of files already read.
pub fn combine(
    bundled: BTreeMap<String, RawModule>,
    user: BTreeMap<String, RawModule>,
) -> BTreeMap<String, GameModule> {
    let mut all = bundled;
    for (id, mut raw) in user {
        if let Some(base) = all.get(&id) {
            raw.data = merge_module_data(&base.data, &raw.data);
        }
        all.insert(id, raw);
    }
    all.into_iter()
        .map(|(id, raw)| {
            let module = GameModule::from_table(&raw.data, &raw.stem, raw.source);
            (id, module)
        })
        .collect()
}

/// The `comm` of every running process. The kernel cuts these at 15 bytes.
pub fn running_processes() -> Vec<String> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .as_encoded_bytes()
                .iter()
                .all(u8::is_ascii_digit)
        })
        // A process can end between listing and reading.
        .filter_map(|e| fs::read(e.path().join("comm")).ok())
        .map(|comm| String::from_utf8_lossy(&comm).trim().to_owned())
        .collect()
}

/// The module whose game is running: the first module with a `detect` needle that is a
/// case-insensitive substring of a process name.
pub fn detect<'a>(
    modules: &'a BTreeMap<String, GameModule>,
    processes: &[String],
) -> Option<&'a GameModule> {
    let names: Vec<String> = processes.iter().map(|p| p.to_lowercase()).collect();
    modules.values().find(|module| {
        module.detect.iter().any(|needle| {
            let needle = needle.to_lowercase();
            names.iter().any(|name| name.contains(&needle))
        })
    })
}

/// Which module to answer as: `override_id` if it names a module (an unknown id is logged
/// and ignored), then detection when `auto_switch`, then `default_id`.
pub fn resolve<'a>(
    modules: &'a BTreeMap<String, GameModule>,
    processes: &[String],
    default_id: &str,
    auto_switch: bool,
    override_id: Option<&str>,
) -> Option<&'a GameModule> {
    if let Some(id) = override_id.filter(|id| !id.is_empty()) {
        if let Some(module) = modules.get(id) {
            return Some(module);
        }
        let known: Vec<&str> = modules.keys().map(String::as_str).collect();
        error!("unknown game module '{id}'; known: {}", known.join(", "));
    }
    auto_switch
        .then(|| detect(modules, processes))
        .flatten()
        .or_else(|| modules.get(default_id))
}
