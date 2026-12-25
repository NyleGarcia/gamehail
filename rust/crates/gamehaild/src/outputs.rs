//! Which audio channels other people can hear (`src/gamehail/outputs.py`, which the settings
//! window goes by as well).

use std::{
    collections::HashSet,
    io::Read,
    process::{Command, Stdio},
    time::Duration,
};

use gamehail_control::config::{TtsChannel, TtsConfig};

use crate::{terminate, wait_for};

/// What OpenWave hands to the voice app.
pub const CHAT_SINK: &str = "openwave_chat_mix";

/// The outputs of this desktop, as far as `pactl` can tell.
#[derive(Debug, Clone, Default)]
pub struct Desk {
    pub default: String,
    /// Empty when unknown.
    pub sinks: HashSet<String>,
}

impl Desk {
    pub fn look() -> Self {
        let sinks = pactl(&["list", "short", "sinks"]);
        let names = sinks.lines().filter_map(|line| line.split('\t').nth(1));
        Self {
            default: pactl(&["get-default-sink"]).trim().to_owned(),
            sinks: names.map(str::to_owned).collect(),
        }
    }
}

/// What it prints; nothing when it fails or takes too long.
fn pactl(args: &[&str]) -> String {
    let child = Command::new("pactl")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return String::new();
    };
    let mut text = String::new();
    if wait_for(&mut child, Duration::from_secs(5)) {
        // A list of outputs fits the pipe, so it could end without being read.
        let _ = child
            .stdout
            .take()
            .map(|mut out| out.read_to_string(&mut text));
    } else {
        terminate(&mut child, Duration::from_millis(200));
    }
    text
}

/// The names of the channels that others can hear.
///
/// A channel is taken to be heard by others if it plays on the chat mix, is called `squad`, or
/// is only used when asking for the squad; whatever else shares its output is too. Routing done
/// elsewhere, such as a mixer that sends the player's own mix on to the voice app, cannot be
/// seen from here.
pub fn shared_channels<'a>(tts: &'a TtsConfig, desk: &Desk) -> Vec<&'a str> {
    let sink = |target: &String| -> String {
        // pw-play moves to the default output when the target is not there.
        let missing = !desk.sinks.is_empty() && !desk.sinks.contains(target);
        if tts.player == "aplay" || target == "default" || missing {
            desk.default.clone()
        } else {
            target.clone()
        }
    };
    let on = |route: &str, name: &String| tts.routes.get(route).is_some_and(|r| r.contains(name));
    let for_others = tts.channels.iter().filter(|c| {
        sink(&c.target) == CHAT_SINK
            || c.name == "squad"
            || (on("ask_broadcast", &c.name) && !on("ask_voice", &c.name))
    });
    let names: HashSet<&str> = for_others.clone().map(|c| c.name.as_str()).collect();
    let mut heard: HashSet<String> = for_others.map(|c| sink(&c.target)).collect();
    heard.insert(CHAT_SINK.to_owned());
    let shared =
        |c: &&TtsChannel| names.contains(c.name.as_str()) || heard.contains(&sink(&c.target));
    tts.channels
        .iter()
        .filter(shared)
        .map(|c| c.name.as_str())
        .collect()
}

/// Whether an answer on these channels is heard by anyone but the player. A channel that is
/// switched off is not. The desk is looked at only if one of them is spoken on.
pub fn others_hear(tts: &TtsConfig, route: &[String], desk: impl FnOnce() -> Desk) -> bool {
    let spoken = |name: &str| {
        let mut channels = tts.channels.iter();
        channels.any(|c| c.enabled && c.name == name && route.contains(&c.name))
    };
    if !tts.channels.iter().any(|c| spoken(&c.name)) {
        return false;
    }
    shared_channels(tts, &desk()).into_iter().any(spoken)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tts(channels: &[(&str, &str, bool)]) -> TtsConfig {
        let channel = |(name, target, enabled): &(&str, &str, bool)| TtsChannel {
            name: (*name).to_owned(),
            target: (*target).to_owned(),
            enabled: *enabled,
            ..TtsChannel::default()
        };
        TtsConfig {
            channels: channels.iter().map(channel).collect(),
            ..TtsConfig::default()
        }
    }

    #[test]
    fn who_hears_a_channel() {
        let desk = |default: &str| Desk {
            default: default.to_owned(),
            sinks: ["speakers", "mine", CHAT_SINK].map(str::to_owned).into(),
        };
        let usual = tts(&[("me", "mine", true), ("squad", CHAT_SINK, true)]);
        assert_eq!(shared_channels(&usual, &desk("speakers")), ["squad"]);
        // The desktop's own output is what voice chat hears.
        let default = tts(&[("me", "default", true), ("squad", CHAT_SINK, true)]);
        assert_eq!(shared_channels(&default, &desk("speakers")), ["squad"]);
        assert_eq!(shared_channels(&default, &desk(CHAT_SINK)), ["me", "squad"]);
        // An output that is gone plays on the default one.
        let gone = tts(&[("me", "unplugged", true)]);
        assert_eq!(shared_channels(&gone, &desk(CHAT_SINK)), ["me"]);
        // Not called squad, but only used for it; and another on the same output.
        let mut renamed = tts(&[
            ("me", "mine", true),
            ("org", "null", true),
            ("tv", "null", true),
        ]);
        renamed
            .routes
            .insert("ask_broadcast".to_owned(), vec!["org".to_owned()]);
        assert_eq!(shared_channels(&renamed, &Desk::default()), ["org", "tv"]);

        let route = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        let hear =
            |tts: &TtsConfig, names: &[&str]| others_hear(tts, &route(names), || desk("speakers"));
        assert!(hear(&usual, &["me", "squad"]) && !hear(&usual, &["me"]));
        assert!(!hear(&usual, &["nobody"]) && !hear(&usual, &[]));
        let off = tts(&[("me", "mine", true), ("squad", CHAT_SINK, false)]);
        assert!(!hear(&off, &["me", "squad"]));
    }
}
