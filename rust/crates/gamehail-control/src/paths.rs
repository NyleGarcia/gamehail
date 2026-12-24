//! Where gamehail keeps things. Same rules as the Python package, so both daemons read the
//! same files and the deck plugin finds either one.
//!
//! One deliberate difference: an XDG variable that is set but empty counts as unset, as the
//! XDG specification says. Python would look for `gamehail/config.toml` relative to the
//! current directory.

use std::{
    ffi::OsString,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

/// `$XDG_CONFIG_HOME/gamehail/config.toml`, falling back to `~/.config`
/// (`config.DEFAULT_CONFIG_PATH`).
pub fn default_config_path() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config").join("config.toml")
}

/// `$XDG_CONFIG_HOME/gamehail/games`: the user's game modules (`gamemodules.user_dir`).
pub fn user_games_dir() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config").join("games")
}

/// `$XDG_DATA_HOME/gamehail/voices`, falling back to `~/.local/share` (`voices.voices_dir`).
pub fn voices_dir() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", ".local/share").join("voices")
}

/// `$XDG_CACHE_HOME/gamehail`, falling back to `~/.cache`.
pub fn cache_dir() -> PathBuf {
    xdg_dir("XDG_CACHE_HOME", ".cache")
}

/// The control socket: `$GAMEHAIL_SOCKET` if set, else `$XDG_RUNTIME_DIR/gamehail.sock`,
/// else `/run/user/<uid>/gamehail.sock`.
///
/// Python reads `GAMEHAIL_SOCKET` in `ControlServer.start` and in the deck plugin's
/// `client.socket_path`, but not in `ipc.default_socket_path`; here it is one rule for the
/// server, `ctl` and `subscribe`.
pub fn socket_path() -> PathBuf {
    socket_path_from(|name| std::env::var_os(name))
}

fn socket_path_from(env: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    let set = |name| env(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    set("GAMEHAIL_SOCKET").unwrap_or_else(|| {
        set("XDG_RUNTIME_DIR")
            .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", uid())))
            .join("gamehail.sock")
    })
}

/// This process's user id: the owner of its own `/proc` entry (std has no `getuid`).
fn uid() -> u32 {
    std::fs::metadata("/proc/self").map_or(0, |m| m.uid())
}

fn xdg_dir(variable: &str, fallback: &str) -> PathBuf {
    std::env::var_os(variable)
        .filter(|v| !v.is_empty())
        .map_or_else(|| home().join(fallback), PathBuf::from)
        .join("gamehail")
}

/// `$HOME`, else the password database's entry.
fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// `~` and `~/...` expanded against the home directory, like `Path(path).expanduser()`,
/// which also drops repeated slashes, a trailing slash and `.` components. `~user` is not
/// supported and stays as written.
pub fn expand_user(path: &str) -> PathBuf {
    let expanded = match path.strip_prefix('~') {
        Some("") => home(),
        Some(rest) if rest.starts_with('/') => home().join(rest.trim_start_matches('/')),
        _ => PathBuf::from(path),
    };
    let clean: PathBuf = expanded
        .components()
        .filter(|c| *c != Component::CurDir)
        .collect();
    if clean.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        clean
    }
}

/// `$NAME` and `${NAME}` replaced from the environment, like `os.path.expandvars`: a
/// variable that is not set is left in the text as written.
pub fn expand_vars(text: &str) -> String {
    expand_vars_from(text, |name| {
        std::env::var_os(name).map(|v| v.to_string_lossy().into_owned())
    })
}

fn expand_vars_from(text: &str, env: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let after = &rest[1..];
        // (name, length of the whole reference); a lone `$` or an unclosed `${` is text.
        let (name, len) = if let Some(braced) = after.strip_prefix('{') {
            match braced.find('}') {
                Some(end) => (&braced[..end], end + 3),
                None => ("", 1),
            }
        } else {
            let end = after
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(after.len());
            (&after[..end], end + 1)
        };
        // Names std would reject (or panic on) cannot be set.
        let valid = !name.is_empty() && !name.contains(['=', '\0']);
        match valid.then(|| env(name)).flatten() {
            Some(value) => out.push_str(&value),
            None => out.push_str(&rest[..len]),
        }
        rest = &rest[len..];
    }
    out + rest
}

/// `<name>.local.toml` beside a config file: the layer the settings window writes
/// (`config.local_path_for`). The Rust daemon reads it and never writes it.
pub fn local_path_for(path: &Path) -> PathBuf {
    let mut name = path.file_stem().unwrap_or_default().to_os_string();
    name.push(".local");
    if let Some(ext) = path.extension() {
        name.push(".");
        name.push(ext);
    }
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_path_precedence() {
        let with = |vars: &'static [(&str, &str)]| {
            socket_path_from(move |name| {
                vars.iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| OsString::from(v))
            })
        };
        assert_eq!(
            with(&[("GAMEHAIL_SOCKET", "/a/b.sock"), ("XDG_RUNTIME_DIR", "/r")]),
            Path::new("/a/b.sock")
        );
        assert_eq!(
            with(&[("GAMEHAIL_SOCKET", ""), ("XDG_RUNTIME_DIR", "/r")]),
            Path::new("/r/gamehail.sock")
        );
        assert_eq!(
            with(&[]),
            PathBuf::from(format!("/run/user/{}/gamehail.sock", uid()))
        );
    }

    #[test]
    fn variables_expand_like_python() {
        let env = |name: &str| match name {
            "HOST" => Some("gw.example".to_owned()),
            "NEST" => Some("$HOST".to_owned()),
            _ => None,
        };
        for (text, want) in [
            ("https://$HOST/mcp/", "https://gw.example/mcp/"),
            ("${HOST}x $HOSTx", "gw.examplex $HOSTx"),
            ("$NEST", "$HOST"),
            ("$UNSET ${UNSET} ${} $ $", "$UNSET ${UNSET} ${} $ $"),
            ("${HOST", "${HOST"),
            ("a$é$HOST", "a$égw.example"),
            ("${A=B}", "${A=B}"),
        ] {
            assert_eq!(expand_vars_from(text, env), want, "{text}");
        }
    }

    #[test]
    fn local_overlay_sits_beside_the_config() {
        assert_eq!(
            local_path_for(Path::new("/c/config.toml")),
            Path::new("/c/config.local.toml")
        );
    }

    #[test]
    fn home_and_path_clean_up() {
        assert_eq!(expand_user("~"), home());
        assert_eq!(expand_user("~//a/./b/"), home().join("a/b"));
        assert_eq!(expand_user("~other/a"), Path::new("~other/a"));
        assert_eq!(expand_user("./a//b/").to_str(), Some("a/b"));
        assert_eq!(expand_user("").to_str(), Some("."));
    }
}
