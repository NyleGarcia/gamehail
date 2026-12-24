//! From PCM to the user's ears, and the squad's (`tts.Speaker._limit`, `_player_cmd`,
//! `_say`; `docs/audio-channels.md`).

use std::{
    io::Write,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gamehail_control::config::{TtsChannel, TtsConfig};

use crate::{AudioError, Pcm, lock};

/// A player still running after this long is stuck.
const PLAY_TIMEOUT: Duration = Duration::from_secs(180);

/// How often a playing sentence checks whether its players are done.
const POLL: Duration = Duration::from_millis(10);

/// Pull the peak down to `ceiling`, never up.
///
/// piper renders at full scale and the answer lands in a mix already carrying game audio.
/// Attenuating only keeps quiet sentences quiet instead of pumping the level between them.
/// A ceiling of 0 or >= 1.0, empty PCM, or a peak already at or under the ceiling returns
/// the input unchanged. Peak is `max(|sample|) / 32768`; samples are scaled as f32 and
/// truncated toward zero, as numpy's `astype(int16)` does.
pub fn limit_peak(mut pcm: Pcm, ceiling: f64) -> Pcm {
    if ceiling <= 0.0 || ceiling >= 1.0 {
        return pcm;
    }
    let loudest = pcm.samples.iter().map(|s| s.unsigned_abs()).max();
    let peak = f64::from(loudest.unwrap_or(0)) / 32768.0;
    if peak > ceiling {
        let scale = (ceiling / peak) as f32;
        for sample in &mut pcm.samples {
            *sample = (f32::from(*sample) * scale) as i16;
        }
    }
    pcm
}

/// The command that plays raw s16 mono PCM from stdin on one channel.
///
/// `pw-play`: `--raw --format s16 --rate <rate> --channels 1 --volume <vol>
/// -P '{ application.name = "<app_name>" media.name = "gamehail <name>" }'`, then
/// `--target <target>` unless the target is empty or `default`, then `-`. No
/// `--media-role`: WirePlumber ducks a Notification stream by about 25 dB.
///
/// `aplay` (when `cfg.player == "aplay"`): `-q -r <rate> -f S16_LE -t raw -c 1`; default
/// sink only.
pub fn player_command(cfg: &TtsConfig, channel: &TtsChannel, rate: u32) -> Vec<String> {
    let owned = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
    let rate = rate.to_string();
    if cfg.player == "aplay" {
        return owned(&[
            "aplay", "-q", "-r", &rate, "-f", "S16_LE", "-t", "raw", "-c", "1",
        ]);
    }
    // {:?} writes 1.0 as "1.0", like Python's str().
    let volume = format!("{:?}", channel.volume);
    let properties = format!(
        r#"{{ application.name = "{}" media.name = "gamehail {}" }}"#,
        channel.app_name, channel.name
    );
    let mut command = owned(&[
        "pw-play",
        "--raw",
        "--format",
        "s16",
        "--rate",
        &rate,
        "--channels",
        "1",
        "--volume",
        &volume,
        "-P",
        &properties,
    ]);
    if !channel.target.is_empty() && channel.target != "default" {
        command.extend(owned(&["--target", &channel.target]));
    }
    command.push("-".to_owned());
    command
}

/// Starts a player process for a channel. The real one runs [`player_command`]; tests pass
/// one that runs a recording stub.
pub type Spawn = Arc<dyn Fn(&TtsChannel, u32) -> std::io::Result<Child> + Send + Sync>;

/// The [`Spawn`] that runs [`player_command`] with stdin piped and stderr discarded.
pub fn system_spawn(cfg: &TtsConfig) -> Spawn {
    let cfg = cfg.clone();
    Arc::new(move |channel, rate| {
        let command = player_command(&cfg, channel, rate);
        Command::new(&command[0])
            .args(&command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    })
}

#[derive(Default)]
struct PlayingState {
    /// Goes up with every [`Playing::kill`].
    kills: u64,
    children: Vec<Child>,
}

/// The players of one sentence, so a cancel can kill them mid-playback.
#[derive(Clone, Default)]
pub struct Playing {
    state: Arc<Mutex<PlayingState>>,
}

/// Permission to play, handed out when a sentence is queued and void after the next
/// [`Playing::kill`]: a cancel also stops a sentence that is still being synthesised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket(u64);

impl Playing {
    pub fn ticket(&self) -> Ticket {
        Ticket(lock(&self.state).kills)
    }

    /// Whether nothing was cancelled since the ticket was issued.
    pub fn valid(&self, ticket: Ticket) -> bool {
        self.ticket() == ticket
    }

    /// Kill every player still running and void every ticket.
    pub fn kill(&self) {
        let mut state = lock(&self.state);
        state.kills += 1;
        for child in &mut state.children {
            let _ = child.kill(); // reaped by the fan_out waiting on it
        }
    }
}

/// Play the same PCM on every channel at once and wait for all of them.
///
/// **One writer thread per player.** `pw-play` consumes at playback rate, so writing the
/// channels one after another leaves the second player with an idle stdin for the whole of
/// the first playback: it exits, and the write that finally arrives dies with a broken
/// pipe. A player that cannot be started is logged and skipped; a broken pipe is logged;
/// a player still running after 180 s is killed. Nothing is played on a void ticket.
///
/// Returns whether a player got the sound.
pub fn fan_out(
    pcm: &Pcm,
    channels: &[TtsChannel],
    spawn: &Spawn,
    playing: &Playing,
    ticket: Ticket,
) -> Result<bool, AudioError> {
    if pcm.samples.is_empty() || !playing.valid(ticket) {
        return Ok(false);
    }
    let mut players = Vec::new();
    for channel in channels {
        match spawn(channel, pcm.rate) {
            Ok(child) => players.push((channel.name.clone(), child)),
            Err(error) => {
                log::error!(
                    "could not start the player for channel {}: {error}",
                    channel.name
                );
            }
        }
    }
    let mut played = false;
    let mut inputs = Vec::new();
    for (name, child) in &mut players {
        inputs.push((name.clone(), child.stdin.take()));
    }

    {
        let mut state = lock(&playing.state);
        let cancelled = state.kills != ticket.0;
        played |= !cancelled && !players.is_empty();
        for (_, mut child) in players {
            if cancelled {
                let _ = child.kill();
            }
            state.children.push(child);
        }
    }

    let bytes: Arc<[u8]> = pcm.samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    for (name, input) in inputs {
        let Some(mut input) = input else { continue };
        let (bytes, playing) = (Arc::clone(&bytes), playing.clone());
        // Not joined: after a cancel a writer may still be held up by whatever inherited
        // the pipe, and the next sentence must not wait for that. A player only finishes
        // once its writer has closed the pipe, so waiting for the players is enough.
        std::thread::Builder::new()
            .name("tts-write".into())
            .spawn(move || {
                if let Err(error) = input.write_all(&bytes)
                    && playing.valid(ticket)
                {
                    log::warn!("channel {name}: player write failed: {error}");
                }
            })?;
    }

    let deadline = Instant::now() + PLAY_TIMEOUT;
    loop {
        {
            let mut state = lock(&playing.state);
            if Instant::now() > deadline {
                log::warn!("player did not finish; killing it");
                for child in &mut state.children {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                state.children.clear();
            }
            state
                .children
                .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
            if state.children.is_empty() {
                return Ok(played);
            }
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(samples: &[i16]) -> Pcm {
        Pcm {
            samples: samples.to_vec(),
            rate: 22_050,
        }
    }

    #[test]
    fn limiter_pulls_peaks_down_but_never_up() {
        let loud = pcm(&[32767, -32768, 16000, 0]);
        let limited = limit_peak(loud.clone(), 0.5);
        assert_eq!(limited.samples, [16383, -16384, 8000, 0]);

        let quiet = pcm(&[3000, -2000, 100]);
        assert_eq!(limit_peak(quiet.clone(), 0.5), quiet, "never amplified");
        for off in [0.0, 1.0, 1.5] {
            assert_eq!(limit_peak(loud.clone(), off), loud, "{off} is a no-op");
        }
        assert_eq!(limit_peak(pcm(&[]), 0.5), pcm(&[]));
    }

    #[test]
    fn player_command_lines() {
        let cfg = TtsConfig::default();
        let me = player_command(&cfg, &cfg.channels[0], 24_000);
        assert_eq!(
            me,
            [
                "pw-play",
                "--raw",
                "--format",
                "s16",
                "--rate",
                "24000",
                "--channels",
                "1",
                "--volume",
                "1.0",
                "-P",
                r#"{ application.name = "gamehail" media.name = "gamehail me" }"#,
                "-"
            ]
        );
        let squad = player_command(&cfg, &cfg.channels[1], 24_000);
        assert_eq!(
            squad[squad.len() - 3..],
            ["--target", "openwave_chat_mix", "-"]
        );
        let aplay = TtsConfig {
            player: "aplay".into(),
            ..cfg
        };
        assert_eq!(
            player_command(&aplay, &aplay.channels[1], 22_050).join(" "),
            "aplay -q -r 22050 -f S16_LE -t raw -c 1"
        );
    }
}
