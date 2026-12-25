//! The layered TOML config (`src/gamehail/config.py`).
//!
//! Field names and defaults match the Python dataclasses (`tests/parity.rs` compares them).
//! Python takes any value for a key and fails later, where it is used; here a value of the
//! wrong type is an error at load.
//!
//! Layering, later wins: the config file, its `[profiles.<name>]` table, the
//! `<name>.local.toml` overlay the settings window writes, and that overlay's profile
//! table. The profile is the argument, else `profile` in the overlay, else in the file,
//! else `"default"`.
//!
//! A layer replaces **keys of a section**, not whole sections and not nested values:
//! `[tts] peak = 0.4` in the overlay keeps the file's `tts.voice_model`, but an overlay
//! `[[tts.channels]]` list replaces the file's list entirely, and so does `[tts.routes]`.
//! An unknown key inside a known section is an error naming the section; unknown top-level
//! keys are ignored.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use log::warn;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value as Json};

use crate::paths;

/// Why a config could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A file exists but could not be read.
    #[error("cannot read {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// A file is not valid TOML.
    #[error("{path}: {source}")]
    Toml {
        path: PathBuf,
        source: toml::de::Error,
    },
    /// A section has a key the daemon does not know, or a value of the wrong type.
    /// Python: `unknown keys for BackendConfig: ['modle']`.
    #[error("[{section}] {message}")]
    Section {
        section: &'static str,
        message: String,
    },
}

/// `[backend]`: how the `claude` CLI is run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BackendConfig {
    /// `"persistent"` or `"oneshot"`.
    pub mode: String,
    pub model: String,
    /// Set from the active game module, not by hand. `~` expanded.
    pub mcp_config: Option<PathBuf>,
    /// Used instead of `mcp_config` while its hosted server cannot be reached. It should
    /// give the server the same name, so the prompt and `allowed_tools` fit both.
    pub mcp_fallback: Option<PathBuf>,
    pub system_prompt: String,
    pub allowed_tools: Vec<String>,
    pub permission_mode: String,
    pub restricted: bool,
    pub effort: Option<String>,
    /// `~` expanded. [`load`] appends `work_dir` if it is not already listed.
    pub add_dirs: Vec<PathBuf>,
    pub timeout_s: f64,
    /// Restart the persistent session after this many turns; 0 = never.
    pub max_turns: u32,
    /// Where the child runs, which is a folder its Read may open: `work_dir`. Not a setting.
    #[serde(skip_deserializing)]
    pub cwd: Option<PathBuf>,
    /// The player's notes, which the child opens through an MCP server of ours. Not a
    /// setting: the pipeline takes it from `[advanced.<game>]`.
    #[serde(skip_deserializing)]
    pub notes: Option<PathBuf>,
}

impl Default for BackendConfig {
    fn default() -> Self {
        Self {
            mode: "persistent".into(),
            model: "sonnet".into(),
            mcp_config: None,
            mcp_fallback: None,
            system_prompt: "You are a live in-game assistant. The user is playing and cannot \
                            read long text. Answer in at most 3 short sentences, numbers first, \
                            no preamble, no markdown. Use the game MCP tools for any factual \
                            lookup instead of guessing."
                .into(),
            allowed_tools: vec!["Read".into()],
            permission_mode: "dontAsk".into(),
            restricted: true,
            effort: Some("low".into()),
            add_dirs: Vec::new(),
            timeout_s: 120.0,
            max_turns: 15,
            cwd: None,
            notes: None,
        }
    }
}

/// `[hotkeys]`: evdev hold-to-talk. Parsed in phase 1 so existing files load; the listener
/// itself is phase 2. `min_hold_ms` is used now: it also gates socket-driven presses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HotkeyConfig {
    pub enabled: bool,
    pub ask_voice: String,
    pub ask_screen: String,
    pub ask_broadcast: String,
    pub cancel: String,
    pub devices: Vec<String>,
    pub min_hold_ms: u64,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            ask_voice: "KEY_F13".into(),
            ask_screen: "KEY_F14".into(),
            ask_broadcast: "KEY_F16".into(),
            cancel: "KEY_F15".into(),
            devices: Vec::new(),
            min_hold_ms: 150,
        }
    }
}

/// `[stt]`: microphone and speech recognition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SttConfig {
    /// Capture device name; empty = system default. Python hands this to PortAudio.
    pub input_device: String,
    /// A faster-whisper model name (`small.en`). The Rust engine maps it to a model file,
    /// see `gamehail_audio::stt::model_path`.
    pub model: String,
    /// `auto` | `cuda` | `cpu`. The Rust engine has no CUDA: see the spec for the mapping.
    pub device: String,
    pub compute_type: String,
    pub language: String,
    pub samplerate: u32,
    pub max_seconds: f64,
    /// Set from the active game module. Priority order: the prompt keeps a prefix.
    pub vocabulary: Vec<String>,
}

impl Default for SttConfig {
    fn default() -> Self {
        Self {
            input_device: String::new(),
            model: "small.en".into(),
            device: "auto".into(),
            compute_type: "auto".into(),
            language: "en".into(),
            samplerate: 16000,
            max_seconds: 30.0,
            vocabulary: Vec::new(),
        }
    }
}

/// One audio destination for spoken answers: a PipeWire sink plus the `application.name`
/// its stream carries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TtsChannel {
    pub name: String,
    /// PipeWire sink node name, or `"default"`.
    pub target: String,
    pub app_name: String,
    pub volume: f64,
    /// Overrides [`TtsConfig::voice_model`]. `~` expanded.
    pub voice_model: Option<PathBuf>,
    pub enabled: bool,
}

impl Default for TtsChannel {
    fn default() -> Self {
        Self {
            name: "me".into(),
            target: "default".into(),
            app_name: "gamehail".into(),
            volume: 1.0,
            voice_model: None,
            enabled: true,
        }
    }
}

/// `[tts]`: voices, the peak ceiling, channels and routes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TtsConfig {
    pub enabled: bool,
    /// A piper `.onnx` or a Kokoro `.kokoro` marker in the voices directory. `~` expanded.
    pub voice_model: Option<PathBuf>,
    /// piper voice used when Kokoro fails; unset = the first piper voice installed.
    pub fallback_voice: Option<PathBuf>,
    /// `"int8"` or `"full"`.
    pub kokoro_model: String,
    pub kokoro_threads: u32,
    /// Written form -> spoken form. Set from the active game module.
    pub pronounce: BTreeMap<String, String>,
    pub speaker: Option<u32>,
    pub length_scale: Option<f64>,
    /// `"pw-play"` or `"aplay"`.
    pub player: String,
    /// Ceiling applied to every sentence before playback; 0 or >= 1.0 disables it.
    pub peak: f64,
    pub channels: Vec<TtsChannel>,
    /// Action name -> channel names.
    pub routes: BTreeMap<String, Vec<String>>,
}

impl Default for TtsConfig {
    fn default() -> Self {
        let squad = TtsChannel {
            name: "squad".into(),
            target: "openwave_chat_mix".into(),
            app_name: "gamehail-squad".into(),
            enabled: false,
            ..TtsChannel::default()
        };
        let route = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        Self {
            enabled: true,
            voice_model: None,
            fallback_voice: None,
            kokoro_model: "int8".into(),
            kokoro_threads: 4,
            pronounce: BTreeMap::new(),
            speaker: None,
            length_scale: None,
            player: "pw-play".into(),
            peak: 0.5,
            channels: vec![TtsChannel::default(), squad],
            routes: BTreeMap::from([
                ("ask_voice".to_owned(), route(&["me"])),
                ("ask_screen".to_owned(), route(&["me"])),
                ("ask_broadcast".to_owned(), route(&["me", "squad"])),
            ]),
        }
    }
}

/// `[screen]`: the screenshot taken on key-down for `ask_screen`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScreenConfig {
    pub enabled: bool,
    /// `"active"` (the focused window) or `"full"`.
    pub mode: String,
    pub max_width: u32,
    /// ffmpeg `-q:v`; lower is better.
    pub quality: u32,
}

impl Default for ScreenConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: "active".into(),
            max_width: 1280,
            quality: 4,
        }
    }
}

/// `[overlay]`: read by the daemon for one thing only, whether a pinned answer can be
/// pinned ([`OverlayConfig::enabled`]). The rest belongs to the Python UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OverlayConfig {
    pub enabled: bool,
    pub width: u32,
    pub corner: String,
    pub margin: u32,
    pub font_size: u32,
    pub opacity: f64,
    pub hide_after_s: f64,
    /// Whether an info card opens with an answer.
    pub card: bool,
    /// `under` the answer box, or `own`: a place the user drags it to. The UI's to use.
    pub card_place: String,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            width: 620,
            corner: "top-right".into(),
            margin: 24,
            font_size: 15,
            opacity: 0.92,
            hide_after_s: 20.0,
            card: true,
            card_place: "under".into(),
        }
    }
}

/// `[games]`: which game module answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GamesConfig {
    pub auto_switch: bool,
    pub default: String,
    /// Pin one module regardless of what is running; empty = none.
    #[serde(rename = "override")]
    pub override_id: String,
}

impl Default for GamesConfig {
    fn default() -> Self {
        Self {
            auto_switch: true,
            default: "generic".into(),
            override_id: String::new(),
        }
    }
}

/// `[ui]`: parsed so existing files load; unused by the daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
    pub tray: bool,
    pub show_answers_in_tray: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            tray: true,
            show_answers_in_tray: true,
        }
    }
}

/// `[lab]`: how Open Lab Page opens its window (`lab.py`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LabConfig {
    /// Command line for the page; the link replaces `{url}` or goes last. Empty = an app
    /// window of an installed Chromium-family browser, else `xdg-open`.
    pub command: String,
    pub width: u32,
    pub height: u32,
}

impl Default for LabConfig {
    fn default() -> Self {
        Self {
            command: String::new(),
            width: 820,
            height: 900,
        }
    }
}

/// `[obs]`: the pages a streaming program shows as browser sources (`docs/cards.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ObsConfig {
    pub enabled: bool,
    /// On 127.0.0.1, never on the network.
    pub port: u16,
    /// Only answers that were also spoken to the squad.
    pub squad_only: bool,
}

impl Default for ObsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 47811,
            squad_only: false,
        }
    }
}

/// The whole config after layering.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Config {
    /// The main file this was loaded from (it need not exist).
    pub path: PathBuf,
    pub profile: String,
    pub backend: BackendConfig,
    pub hotkeys: HotkeyConfig,
    pub stt: SttConfig,
    pub tts: TtsConfig,
    pub screen: ScreenConfig,
    pub overlay: OverlayConfig,
    pub ui: UiConfig,
    pub games: GamesConfig,
    pub lab: LabConfig,
    /// Game id -> the player's additions, an object as written; `gamehaild`'s `advanced.rs`
    /// reads them. Nothing in here is ever an error.
    pub advanced: Map<String, Json>,
    pub obs: ObsConfig,
    /// Screenshots and generated `mcp-<id>.json` files. Default `/tmp/gamehail`.
    pub work_dir: PathBuf,
}

/// Load `path` (default [`paths::default_config_path`]) with its profile and `.local.toml`
/// layers. Missing files are empty layers, not errors.
///
/// Side effects, as in Python: creates `work_dir` and appends it to `backend.add_dirs`.
pub fn load(path: Option<&Path>, profile: Option<&str>) -> Result<Config, ConfigError> {
    let path = path.map_or_else(paths::default_config_path, Path::to_path_buf);
    let file = read_layer(&path)?;
    let local = read_layer(&paths::local_path_for(&path))?;
    let cfg = from_layers(path, &file, &local, profile)?;
    std::fs::create_dir_all(&cfg.work_dir).map_err(|source| ConfigError::Io {
        path: cfg.work_dir.clone(),
        source,
    })?;
    Ok(cfg)
}

/// [`load`] without the filesystem: `file` and `local` are the two parsed documents. This
/// is the function the layering tests exercise; it creates no directory.
pub fn from_layers(
    path: PathBuf,
    file: &toml::Table,
    local: &toml::Table,
    profile: Option<&str>,
) -> Result<Config, ConfigError> {
    fn named(layer: &toml::Table) -> Option<&str> {
        layer.get("profile")?.as_str().filter(|p| !p.is_empty())
    }
    let profile = profile
        .filter(|p| !p.is_empty())
        .or_else(|| named(local))
        .or_else(|| named(file))
        .unwrap_or("default")
        .to_owned();
    let profile_layer = |doc: &'_ toml::Table| -> toml::Table {
        doc.get("profiles")
            .and_then(|t| t.get(&profile))
            .and_then(toml::Value::as_table)
            .cloned()
            .unwrap_or_default()
    };
    let (file_profile, local_profile) = (profile_layer(file), profile_layer(local));
    let layers = [file, &file_profile, local, &local_profile];

    let mut backend: BackendConfig = section(&layers, "backend")?;
    expand(&mut backend.mcp_config);
    expand(&mut backend.mcp_fallback);
    for dir in &mut backend.add_dirs {
        *dir = expand_path(dir);
    }
    let mut tts: TtsConfig = section(&layers, "tts")?;
    expand(&mut tts.voice_model);
    expand(&mut tts.fallback_voice);
    for channel in &mut tts.channels {
        expand(&mut channel.voice_model);
    }

    let mut work_dir = PathBuf::from("/tmp/gamehail");
    if let Some(value) = layers.iter().rev().find_map(|l| l.get("work_dir")) {
        let text = value.as_str().ok_or_else(|| ConfigError::Section {
            section: "work_dir",
            message: format!("expected a path, found {}", value.type_str()),
        })?;
        work_dir = paths::expand_user(text);
    }
    if !backend.add_dirs.contains(&work_dir) {
        backend.add_dirs.push(work_dir.clone());
    }
    backend.cwd = Some(work_dir.clone());

    Ok(Config {
        path,
        backend,
        hotkeys: section(&layers, "hotkeys")?,
        stt: section(&layers, "stt")?,
        tts,
        screen: section(&layers, "screen")?,
        overlay: section(&layers, "overlay")?,
        ui: section(&layers, "ui")?,
        games: section(&layers, "games")?,
        lab: section(&layers, "lab")?,
        advanced: advanced(&layers),
        obs: section(&layers, "obs")?,
        profile,
        work_dir,
    })
}

/// One section with every layer's keys applied over the defaults, later layers winning.
fn section<T: DeserializeOwned>(
    layers: &[&toml::Table],
    name: &'static str,
) -> Result<T, ConfigError> {
    let error = |message: String| ConfigError::Section {
        section: name,
        message,
    };
    let mut merged = toml::Table::new();
    for value in layers.iter().filter_map(|layer| layer.get(name)) {
        let table = value
            .as_table()
            .ok_or_else(|| error(format!("expected a table, found {}", value.type_str())))?;
        merged.extend(table.clone());
    }
    merged
        .try_into()
        .map_err(|e: toml::de::Error| error(e.to_string().trim_end().to_owned()))
}

/// `[advanced.<game>]`, key by key within a game, as in a section. A table (`mishears`) is one
/// value: with parts of it merged, an entry deleted in the settings window would come back.
fn advanced(layers: &[&toml::Table]) -> Map<String, Json> {
    let mut games = Map::new();
    for value in layers.iter().filter_map(|layer| layer.get("advanced")) {
        let Some(tables) = value.as_table() else {
            warn!("config: [advanced] is not a table, ignored");
            continue;
        };
        for (game, table) in tables {
            let Json::Object(table) = plain(table) else {
                warn!("config: advanced.{game} is not a table, ignored");
                continue;
            };
            match games
                .entry(game)
                .or_insert_with(|| Json::Object(Map::new()))
            {
                Json::Object(known) => known.extend(table),
                _ => unreachable!("only tables are put in"),
            }
        }
    }
    games
}

/// TOML as JSON; what JSON has no form for (a date) is null.
fn plain(value: &toml::Value) -> Json {
    match value {
        toml::Value::String(text) => Json::from(text.as_str()),
        toml::Value::Integer(number) => Json::from(*number),
        toml::Value::Float(number) => Json::from(*number),
        toml::Value::Boolean(on) => Json::from(*on),
        toml::Value::Datetime(_) => Json::Null,
        toml::Value::Array(items) => items.iter().map(plain).collect(),
        toml::Value::Table(table) => {
            let entries = table.iter().map(|(key, item)| (key.clone(), plain(item)));
            Json::Object(entries.collect())
        }
    }
}

/// An empty path means "not set" (`config._expand`).
fn expand(path: &mut Option<PathBuf>) {
    *path = path
        .take()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| expand_path(&p));
}

/// These paths came out of TOML, so they are UTF-8 and the conversion loses nothing.
fn expand_path(path: &Path) -> PathBuf {
    paths::expand_user(&path.to_string_lossy())
}

/// A config file, or an empty table when there is none.
fn read_layer(path: &Path) -> Result<toml::Table, ConfigError> {
    if !path.is_file() {
        return Ok(toml::Table::new());
    }
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    parse_toml(&text).map_err(|source| ConfigError::Toml {
        path: path.to_path_buf(),
        source,
    })
}

/// Parse a document with line endings normalised first, as Python's `read_text` does, so a
/// multi-line prompt saved with CRLF does not carry carriage returns to the model.
pub(crate) fn parse_toml(text: &str) -> Result<toml::Table, toml::de::Error> {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n").parse()
    } else {
        text.parse()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layered(file: &str, local: &str, profile: Option<&str>) -> Result<Config, ConfigError> {
        from_layers(
            PathBuf::from("config.toml"),
            &parse_toml(file).unwrap(),
            &parse_toml(local).unwrap(),
            profile,
        )
    }

    #[test]
    fn later_layers_win_key_by_key() {
        let file = r#"
            [tts]
            voice_model = "/v/file.onnx"
            peak = 0.1
            player = "aplay"
            speaker = 1
            [profiles.quiet.tts]
            peak = 0.2
            speaker = 2
        "#;
        let local = r#"
            profile = "quiet"
            [tts]
            speaker = 3
            kokoro_threads = 3
            [profiles.quiet.tts]
            kokoro_threads = 4
        "#;
        let cfg = layered(file, local, None).unwrap();
        assert_eq!(cfg.profile, "quiet");
        assert_eq!(cfg.tts.voice_model, Some("/v/file.onnx".into()));
        assert_eq!(cfg.tts.player, "aplay");
        assert_eq!(cfg.tts.peak, 0.2);
        assert_eq!(cfg.tts.speaker, Some(3));
        assert_eq!(cfg.tts.kokoro_threads, 4);
        // The argument beats both files, and an unknown profile is an empty layer.
        let cfg = layered(file, local, Some("other")).unwrap();
        assert_eq!((cfg.profile.as_str(), cfg.tts.peak), ("other", 0.1));
    }

    #[test]
    fn an_unknown_key_names_its_section() {
        let err = layered("[backend]\nmodle = 'opus'", "", None).unwrap_err();
        let text = err.to_string();
        assert!(
            text.starts_with("[backend]") && text.contains("modle"),
            "{text}"
        );
        assert!(layered("nonsense = 1\n[whatever]\nx = 2", "", None).is_ok());
        assert!(layered("backend = 'x'", "", None).is_err());
        assert!(layered("work_dir = 3", "", None).is_err());
    }

    #[test]
    fn the_work_dir_is_added_once_and_not_created() {
        let cfg = layered(
            "work_dir = '/nonexistent/w/'\n[backend]\nadd_dirs = ['/nonexistent/w']",
            "",
            None,
        )
        .unwrap();
        assert_eq!(cfg.backend.add_dirs, [PathBuf::from("/nonexistent/w")]);
        assert!(!cfg.work_dir.exists());
    }

    #[test]
    fn load_reports_the_file_that_is_not_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(dir.path().join("config.local.toml"), "not toml {{{").unwrap();
        let err = load(Some(&path), None).unwrap_err();
        assert!(err.to_string().contains("config.local.toml"), "{err}");
    }
}
