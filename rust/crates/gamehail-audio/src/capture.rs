//! Push-to-talk microphone capture (`src/gamehail/capture/audio.py`).
//!
//! Python records through sounddevice (PortAudio). The port records through a `pw-record`
//! child writing raw mono f32 to its stdout: no audio library to link, the same PipeWire
//! routing as playback, and a test can swap the command for one that cats a wav.

use std::{
    io::Read,
    process::{Child, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use gamehail_control::config::SttConfig;

use crate::{Audio, AudioError, lock};

/// How fast the level falls after a peak, and how long the last block counts as live.
const LEVEL_HALF_LIFE_S: f64 = 0.06;
const LEVEL_STALE: Duration = Duration::from_millis(500);

/// How long a recorder gets to flush and exit after SIGTERM before it is killed.
const STOP_GRACE: Duration = Duration::from_millis(500);

/// Records between [`start`](Recorder::start) and [`stop`](Recorder::stop).
pub trait Recorder: Send {
    /// Begin recording. A second `start` while active is ignored.
    fn start(&mut self) -> Result<(), AudioError>;

    /// Stop and return what was captured, truncated to `max_seconds`; empty if never
    /// started or nothing arrived.
    fn stop(&mut self) -> Audio;

    /// Whether a recording is in progress (`status.recording`).
    fn active(&self) -> bool;

    /// Record from this microphone from the next [`start`](Self::start) on;
    /// `stt.input_device`, `""` for the system default.
    fn set_device(&mut self, device: &str) {
        let _ = device;
    }

    /// How loud the microphone is right now, 0..1; `None` while not recording, and until
    /// the first audio arrives: opening a microphone takes a moment.
    ///
    /// The peak of the latest audio, falling off quickly, so a reader polling slower than
    /// the audio arrives does not miss a syllable. Zero when audio has stopped arriving.
    fn level(&self) -> Option<f32> {
        None
    }
}

/// What the reader thread has taken from the recorder so far.
#[derive(Default)]
struct Captured {
    samples: Vec<f32>,
    level: f64,
    level_at: Option<Instant>,
}

struct Recording {
    child: Child,
    captured: Arc<Mutex<Captured>>,
    reader: JoinHandle<()>,
}

/// A [`Recorder`] that runs an external capture command.
pub struct CommandRecorder {
    argv: Vec<String>,
    /// Whether `argv` is [`pipewire_command`]'s and can be pointed at another device.
    is_pipewire: bool,
    rate: u32,
    max_seconds: f64,
    recording: Option<Recording>,
}

impl CommandRecorder {
    /// The real recorder: `pw-record` at `cfg.samplerate`, mono, raw f32 to stdout, with
    /// `--target <input_device>` when one is configured.
    ///
    /// Parity note: `input_device` is a PortAudio device name in Python and a PipeWire node
    /// name here. The empty default means the same thing in both; a non-empty value has to
    /// be re-picked when the user switches daemons (spec, "Known differences").
    pub fn pipewire(cfg: &SttConfig) -> Self {
        let argv = pipewire_command(cfg.samplerate, &cfg.input_device);
        let mut recorder = Self::with_command(argv, cfg.samplerate, cfg.max_seconds);
        recorder.is_pipewire = true;
        recorder
    }

    /// A recorder that runs `argv` instead, which must write raw mono f32 little-endian at
    /// `rate` to stdout until terminated. For tests and for other capture tools.
    pub fn with_command(argv: Vec<String>, rate: u32, max_seconds: f64) -> Self {
        Self {
            argv,
            is_pipewire: false,
            rate,
            max_seconds,
            recording: None,
        }
    }
}

fn pipewire_command(rate: u32, device: &str) -> Vec<String> {
    let mut argv: Vec<String> = ["pw-record", "--raw", "--format", "f32", "--rate"]
        .map(str::to_owned)
        .into();
    argv.push(rate.to_string());
    // The default latency of 100 ms would cost the last syllable before the release.
    argv.extend(["--channels", "1", "--latency", "20ms"].map(str::to_owned));
    if !device.is_empty() {
        argv.extend(["--target", device].map(str::to_owned));
    }
    argv.push("-".to_owned());
    argv
}

/// Drain the recorder until it closes its stdout, keeping the first `max` samples.
fn read_samples(mut out: ChildStdout, captured: &Mutex<Captured>, rate: u32, max: usize) {
    let mut bytes = [0u8; 8192];
    let mut held = 0; // bytes at the front of the buffer: a sample cut by the last read
    loop {
        let count = match out.read(&mut bytes[held..]) {
            Ok(0) => return,
            Ok(count) => held + count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                log::warn!("reading from the recorder failed: {error}");
                return;
            }
        };
        let (samples, rest) = bytes[..count].as_chunks::<4>();
        let block: Vec<f32> = samples.iter().map(|b| f32::from_le_bytes(*b)).collect();
        held = rest.len();
        bytes.copy_within(count - held..count, 0);
        if block.is_empty() {
            continue;
        }

        let peak = block.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let fall = 0.5f64.powf(block.len() as f64 / f64::from(rate) / LEVEL_HALF_LIFE_S);
        let mut captured = lock(captured);
        captured.level = f64::from(peak).max(captured.level * fall);
        captured.level_at = Some(Instant::now());
        let room = max.saturating_sub(captured.samples.len());
        captured.samples.extend(block.iter().take(room));
    }
}

/// SIGTERM, then SIGKILL if that is ignored. `pw-record` buffers its output and only
/// writes the rest out when it is allowed to exit by itself.
fn terminate(child: &mut Child) {
    if let Ok(pid) = i32::try_from(child.id())
        && let Some(pid) = rustix::process::Pid::from_raw(pid)
        && let Ok(None) = child.try_wait()
    {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
    let deadline = Instant::now() + STOP_GRACE;
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    log::warn!("the recorder ignored SIGTERM; killing it");
    let _ = child.kill();
    let _ = child.wait();
}

impl Recorder for CommandRecorder {
    fn start(&mut self) -> Result<(), AudioError> {
        if self.recording.is_some() {
            return Ok(());
        }
        let (program, args) = self
            .argv
            .split_first()
            .ok_or_else(|| AudioError::Unavailable("no capture command".into()))?;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| AudioError::Unavailable(format!("cannot record: {program}: {e}")))?;
        let out = child.stdout.take().expect("stdout is piped");
        let captured = Arc::new(Mutex::new(Captured::default()));
        let (rate, max) = (
            self.rate,
            (f64::from(self.rate) * self.max_seconds) as usize,
        );
        let shared = Arc::clone(&captured);
        let reader = std::thread::Builder::new()
            .name("capture".into())
            .spawn(move || read_samples(out, &shared, rate, max));
        let reader = match reader {
            Ok(reader) => reader,
            Err(error) => {
                terminate(&mut child);
                return Err(error.into());
            }
        };
        self.recording = Some(Recording {
            child,
            captured,
            reader,
        });
        Ok(())
    }

    fn stop(&mut self) -> Audio {
        let mut audio = Audio {
            samples: Vec::new(),
            rate: self.rate,
        };
        let Some(mut recording) = self.recording.take() else {
            return audio;
        };
        if let Ok(Some(status)) = recording.child.try_wait() {
            log::warn!("the recorder had already stopped ({status})");
        }
        terminate(&mut recording.child);
        // The pipe closes with the child, unless something it started still holds it.
        let deadline = Instant::now() + STOP_GRACE;
        while !recording.reader.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        audio.samples = std::mem::take(&mut lock(&recording.captured).samples);
        audio
    }

    fn active(&self) -> bool {
        self.recording.is_some()
    }

    fn set_device(&mut self, device: &str) {
        if self.is_pipewire {
            self.argv = pipewire_command(self.rate, device);
        }
    }

    fn level(&self) -> Option<f32> {
        let captured = lock(&self.recording.as_ref()?.captured);
        Some(if captured.level_at?.elapsed() <= LEVEL_STALE {
            captured.level.min(1.0) as f32
        } else {
            0.0
        })
    }
}

impl Drop for CommandRecorder {
    fn drop(&mut self) {
        self.stop(); // never leave a microphone open
    }
}

/// A capture source PipeWire offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// The node name: what `--target`, and `stt.input_device`, take.
    pub id: String,
    /// What the desktop calls it.
    pub name: String,
}

/// The microphones, for the settings window. Asks `pw-dump`; opens nothing.
pub fn input_devices() -> Result<Vec<Source>, AudioError> {
    let failed = |why: String| {
        AudioError::Unavailable(format!("could not list the microphones: pw-dump: {why}"))
    };
    let dump = Command::new("pw-dump")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| failed(e.to_string()))?;
    if !dump.status.success() {
        return Err(failed(dump.status.to_string()));
    }
    sources(&dump.stdout).map_err(|e| failed(e.to_string()))
}

fn sources(dump: &[u8]) -> serde_json::Result<Vec<Source>> {
    let objects: Vec<serde_json::Value> = serde_json::from_slice(dump)?;
    let found = objects
        .iter()
        .map(|object| &object["info"]["props"])
        .filter(|props| {
            props["media.class"]
                .as_str()
                .is_some_and(|class| class.starts_with("Audio/Source") || class == "Audio/Duplex")
        })
        .filter_map(|props| {
            let text = |key: &str| props[key].as_str().filter(|text| !text.is_empty());
            let id = text("node.name")?;
            let name = text("node.description").or(text("node.nick")).unwrap_or(id);
            Some(Source {
                id: id.to_owned(),
                name: name.to_owned(),
            })
        })
        .collect();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake microphone: writes `count` samples of `value`, then waits to be stopped.
    fn fake(dir: &std::path::Path, value: f32, count: usize, max_seconds: f64) -> CommandRecorder {
        let file = dir.join("mic.f32");
        let bytes: Vec<u8> = std::iter::repeat_n(value.to_le_bytes(), count)
            .flatten()
            .collect();
        std::fs::write(&file, bytes).unwrap();
        let script = format!("cat {}; exec sleep 30", file.display());
        CommandRecorder::with_command(
            ["sh", "-c", &script].map(str::to_owned).into(),
            16_000,
            max_seconds,
        )
    }

    fn wait_for_level(recorder: &CommandRecorder) -> f32 {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(recorder.active());
            let level = recorder.level().unwrap_or(0.0);
            if level > 0.0 || Instant::now() > deadline {
                return level;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn records_between_start_and_stop() {
        let dir = tempfile::tempdir().unwrap();
        let mut recorder = fake(dir.path(), 0.25, 4001, 30.0);
        assert!(!recorder.active());
        assert_eq!(recorder.level(), None);
        assert!(recorder.stop().samples.is_empty(), "never started");

        for _ in 0..2 {
            recorder.start().unwrap();
            recorder.start().unwrap(); // ignored, not a second child
            assert!(recorder.active());
            assert_eq!(wait_for_level(&recorder), 0.25);
            let audio = recorder.stop();
            assert_eq!((audio.samples.len(), audio.rate), (4001, 16_000));
            assert!(!audio.is_dead());
            assert!(!recorder.active());
        }
    }

    #[test]
    fn keeps_no_more_than_max_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let mut recorder = fake(dir.path(), 0.5, 100_000, 0.5);
        recorder.start().unwrap();
        wait_for_level(&recorder);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(recorder.stop().samples.len(), 8000);
    }

    #[test]
    fn output_written_on_sigterm_is_kept() {
        // pw-record holds its last samples in a stdio buffer until it exits.
        let script =
            r#"trap 'printf "\0\0\0\077"; exit 0' TERM; echo -n; while :; do sleep 0.02; done"#;
        let argv = ["bash", "-c", script].map(str::to_owned).into();
        let mut recorder = CommandRecorder::with_command(argv, 16_000, 30.0);
        recorder.start().unwrap();
        std::thread::sleep(Duration::from_millis(300)); // until bash has set the trap
        assert_eq!(recorder.stop().samples, [0.5]);
    }

    #[test]
    fn a_missing_or_failing_recorder_is_no_crash() {
        let mut missing = CommandRecorder::with_command(vec!["/no/such/tool".into()], 16_000, 1.0);
        assert!(missing.start().is_err());
        assert!(!missing.active());
        let mut failing = CommandRecorder::with_command(vec!["false".into()], 16_000, 1.0);
        failing.start().unwrap();
        assert!(failing.stop().is_dead());
    }

    #[test]
    fn pipewire_command_line() {
        let cfg = SttConfig::default();
        let plain = CommandRecorder::pipewire(&cfg).argv.join(" ");
        assert_eq!(
            plain,
            "pw-record --raw --format f32 --rate 16000 --channels 1 --latency 20ms -"
        );
        let cfg = SttConfig {
            input_device: "alsa_input.usb".into(),
            ..cfg
        };
        let mut recorder = CommandRecorder::pipewire(&cfg);
        let chosen = &recorder.argv;
        assert_eq!(
            chosen[chosen.len() - 3..],
            ["--target", "alsa_input.usb", "-"]
        );
        recorder.set_device("");
        assert_eq!(recorder.argv.join(" "), plain);
    }

    #[test]
    fn sources_are_picked_out_of_a_pipewire_dump() {
        let dump = br#"[
            {"id": 1, "info": {"props": {"media.class": "Audio/Sink", "node.name": "out"}}},
            {"id": 2, "info": {"props": {"media.class": "Audio/Source", "node.name": "mic",
                                         "node.description": "Blue Yeti"}}},
            {"id": 3, "info": null},
            {"id": 4, "info": {"props": {"media.class": "Audio/Source/Virtual", "node.name": "fx"}}}
        ]"#;
        let found = sources(dump).unwrap();
        let pairs: Vec<_> = found.iter().map(|s| (&*s.id, &*s.name)).collect();
        assert_eq!(pairs, [("mic", "Blue Yeti"), ("fx", "fx")]);
        assert!(sources(b"not json").is_err());
    }
}
