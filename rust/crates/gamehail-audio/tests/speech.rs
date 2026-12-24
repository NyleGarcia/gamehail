//! The speech queue with fake engines and fake players (`tests/test_tts_fanout.py`,
//! `tests/test_kokoro.py`). Nothing here can reach a sound device: every player is a shell
//! command writing to a temporary directory.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gamehail_audio::{
    AudioError, Pcm,
    playback::Spawn,
    speaker::{Sample, Sampled, Speaker},
    synth::{Renderer, Synth},
};
use gamehail_control::config::{TtsChannel, TtsConfig};

type Log = Arc<Mutex<Vec<(String, String, Option<f64>)>>>;

/// An engine that records what it was asked and answers with fixed audio, or fails.
struct Fake {
    log: Log,
    result: Result<Pcm, &'static str>,
    takes: Duration,
}

impl Synth for Fake {
    fn synth(&mut self, text: &str, voice: &Path, scale: Option<f64>) -> Result<Pcm, AudioError> {
        let stem = voice.file_stem().unwrap().to_string_lossy().into_owned();
        self.log.lock().unwrap().push((text.into(), stem, scale));
        std::thread::sleep(self.takes);
        self.result
            .clone()
            .map_err(|message| AudioError::Unavailable(message.into()))
    }
}

fn pcm(rate: u32, samples: usize) -> Pcm {
    Pcm {
        samples: vec![0x0201; samples],
        rate,
    }
}

fn bytes(pcm: &Pcm) -> Vec<u8> {
    pcm.samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

struct Setup {
    dir: tempfile::TempDir,
    cfg: TtsConfig,
    kokoro: Log,
    piper: Log,
    kokoro_result: Result<Pcm, &'static str>,
    piper_pcm: Pcm,
    synth_takes: Duration,
    /// What a player does before it reads.
    player: &'static str,
}

impl Setup {
    /// Two enabled channels and two installed voices, speaking with piper's `joe`.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in [
            ("af_heart.kokoro", "x"),
            ("joe.onnx", "x"),
            ("joe.onnx.json", r#"{"audio": {"sample_rate": 22050}}"#),
        ] {
            std::fs::write(dir.path().join(name), content).unwrap();
        }
        let channel = |name: &str| TtsChannel {
            name: name.into(),
            ..TtsChannel::default()
        };
        let cfg = TtsConfig {
            voice_model: Some(dir.path().join("joe.onnx")),
            channels: vec![channel("me"), channel("squad")],
            ..TtsConfig::default()
        };
        Self {
            dir,
            cfg,
            kokoro: Log::default(),
            piper: Log::default(),
            kokoro_result: Ok(pcm(24_000, 100)),
            piper_pcm: pcm(22_050, 100_000), // 200 KB, more than a pipe holds
            synth_takes: Duration::ZERO,
            player: "",
        }
    }

    fn voice(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn renderer(&self) -> Renderer {
        let make = |log: &Log, result: Result<Pcm, &'static str>| {
            let (log, takes) = (Arc::clone(log), self.synth_takes);
            Box::new(move |_: &TtsConfig| {
                Box::new(Fake {
                    log: Arc::clone(&log),
                    result: result.clone(),
                    takes,
                }) as Box<dyn Synth>
            })
        };
        Renderer::with_engines(
            self.dir.path().into(),
            make(&self.kokoro, self.kokoro_result.clone()),
            make(&self.piper, Ok(self.piper_pcm.clone())),
        )
    }

    /// Players that append what they receive to `<channel>.raw`, and their rate to
    /// `<channel>.rate`.
    fn spawn(&self) -> Spawn {
        let (dir, before) = (self.dir.path().to_owned(), self.player);
        Arc::new(move |channel, rate| {
            std::fs::write(dir.join(format!("{}.rate", channel.name)), rate.to_string())?;
            let out = dir.join(format!("{}.raw", channel.name));
            Command::new("sh")
                .arg("-c")
                .arg(format!("{before} exec cat >> {}", out.display()))
                .stdin(Stdio::piped())
                .spawn()
        })
    }

    fn speaker(&self) -> Speaker {
        Speaker::with_renderer(self.cfg.clone(), self.spawn(), self.renderer())
    }

    fn heard(&self, channel: &str) -> Vec<u8> {
        std::fs::read(self.voice(&format!("{channel}.raw"))).unwrap_or_default()
    }

    fn said(log: &Log) -> Vec<String> {
        log.lock().unwrap().iter().map(|l| l.0.clone()).collect()
    }
}

fn route(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

fn wait(speaker: &Speaker) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while speaker.busy() {
        assert!(Instant::now() < deadline, "still speaking");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn say(speaker: &Speaker, to: &[&str], text: &str) {
    speaker.begin(&route(to));
    speaker.feed(text);
    speaker.flush();
    wait(speaker);
}

#[test]
fn every_channel_receives_the_whole_sentence_at_the_same_time() {
    let mut setup = Setup::new();
    // A player that does not read immediately is what broke this in Python.
    setup.player = "sleep 0.6;";
    let speaker = setup.speaker();
    let started = Instant::now();
    say(&speaker, &["me", "squad"], "three short sentences.");
    let elapsed = started.elapsed();
    let whole = bytes(&setup.piper_pcm);
    assert!(setup.heard("me") == whole, "me got a truncated stream");
    assert!(
        setup.heard("squad") == whole,
        "squad got a truncated stream"
    );
    // One after the other would be 1.2 s.
    assert!(elapsed < Duration::from_millis(1100), "{elapsed:?}");
    assert_eq!(
        Setup::said(&setup.piper).len(),
        1,
        "one synthesis, two players"
    );
}

#[test]
fn a_player_that_dies_does_not_cost_the_other_channel() {
    let setup = Setup::new();
    let working = setup.spawn();
    let spawn: Spawn = Arc::new(move |channel, rate| match channel.name.as_str() {
        "me" => Command::new("false").stdin(Stdio::piped()).spawn(),
        "gone" => Command::new("/no/such/player").spawn(),
        _ => working(channel, rate),
    });
    let mut cfg = setup.cfg.clone();
    cfg.channels.push(TtsChannel {
        name: "gone".into(),
        ..TtsChannel::default()
    });
    let speaker = Speaker::with_renderer(cfg, spawn, setup.renderer());
    say(&speaker, &["me", "gone", "squad"], "Hello.");
    assert!(setup.heard("squad") == bytes(&setup.piper_pcm));
}

#[test]
fn sentences_are_spoken_in_order_while_the_answer_streams() {
    let mut setup = Setup::new();
    setup.cfg.pronounce = [("aUEC".to_owned(), "Ay U E C".to_owned())].into();
    let speaker = setup.speaker();
    speaker.begin(&route(&["me", "nobody"]));
    speaker.feed("It sells for **7** aU");
    assert!(!speaker.busy(), "nothing complete yet");
    speaker.feed("EC. Go to");
    assert!(
        speaker.busy(),
        "the first sentence does not wait for the second"
    );
    speaker.feed(" Lorville");
    speaker.flush();
    wait(&speaker);
    assert_eq!(
        Setup::said(&setup.piper),
        ["It sells for 7 Ay U E C.", "Go to Lorville"]
    );
    assert_eq!(setup.heard("me").len(), 2 * bytes(&setup.piper_pcm).len());
}

#[test]
fn channels_with_their_own_voice_get_their_own_audio() {
    let mut setup = Setup::new();
    setup.cfg.channels[1].voice_model = Some(setup.voice("af_heart.kokoro"));
    let speaker = setup.speaker();
    say(&speaker, &["me", "squad"], "Hello.");
    assert!(setup.heard("me") == bytes(&setup.piper_pcm));
    assert!(setup.heard("squad") == bytes(&pcm(24_000, 100)));
    let rate = |name: &str| std::fs::read_to_string(setup.voice(name)).unwrap();
    assert_eq!(
        (rate("me.rate"), rate("squad.rate")),
        ("22050".into(), "24000".into())
    );
}

#[test]
fn cancel_kills_the_player_and_drops_the_queue() {
    let mut setup = Setup::new();
    setup.player = "exec sleep 30;";
    let speaker = setup.speaker();
    speaker.begin(&route(&["me"]));
    speaker.feed("One. Two. Three. ");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !setup.voice("me.rate").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(50));
    let started = Instant::now();
    speaker.cancel();
    wait(&speaker);
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(Setup::said(&setup.piper), ["One."]);
}

#[test]
fn cancel_during_synthesis_plays_nothing_and_the_next_answer_speaks() {
    let mut setup = Setup::new();
    setup.synth_takes = Duration::from_millis(200);
    let speaker = setup.speaker();
    speaker.begin(&route(&["me"]));
    speaker.feed("Old answer. ");
    std::thread::sleep(Duration::from_millis(50));
    speaker.cancel();
    wait(&speaker);
    assert!(setup.heard("me").is_empty());
    say(&speaker, &["me"], "New answer.");
    assert!(setup.heard("me") == bytes(&setup.piper_pcm));
}

#[test]
fn mute_and_missing_voices_say_why() {
    let setup = Setup::new();
    let speaker = setup.speaker();
    assert_eq!(speaker.unavailable_reason(), None);

    speaker.set_enabled(false);
    assert!(!speaker.enabled());
    assert_eq!(
        speaker.unavailable_reason().unwrap(),
        "speech is switched off"
    );
    say(&speaker, &["me"], "Quiet.");
    assert!(Setup::said(&setup.piper).is_empty());

    let mut cfg = setup.cfg.clone();
    cfg.voice_model = Some(setup.voice("gone.onnx"));
    speaker.set_config(cfg.clone());
    let reason = speaker.unavailable_reason().unwrap();
    assert!(reason.starts_with("no voice model"), "{reason}");
    for channel in &mut cfg.channels {
        channel.enabled = false;
    }
    speaker.set_config(cfg);
    assert_eq!(
        speaker.unavailable_reason().unwrap(),
        "no output channel is enabled"
    );
}

#[test]
fn warm_up_loads_kokoro_and_plays_nothing() {
    let mut setup = Setup::new();
    setup.speaker().warmup().unwrap();
    assert!(Setup::said(&setup.kokoro).is_empty(), "piper needs none");
    setup.cfg.voice_model = Some(setup.voice("af_heart.kokoro"));
    setup.speaker().warmup().unwrap();
    assert_eq!(Setup::said(&setup.kokoro), ["Ready."]);
    assert!(!setup.voice("me.rate").exists(), "no player was started");
}

fn sample(setup: &Setup, voice: Option<&str>, sentences: &[&str]) -> Sample {
    Sample {
        sentences: route(sentences),
        channel: TtsChannel {
            name: "sample".into(),
            voice_model: voice.map(|name| setup.voice(name)),
            ..TtsChannel::default()
        },
        length_scale: Some(1.5),
        peak: None,
    }
}

#[test]
fn a_sample_is_heard_although_muted_and_beside_an_answer() {
    let mut setup = Setup::new();
    setup.player = "sleep 0.5;";
    let speaker = setup.speaker();
    speaker.begin(&route(&["me"]));
    speaker.feed("An answer. ");
    speaker.set_enabled(false);
    let heard = speaker.sample(&sample(
        &setup,
        Some("af_heart.kokoro"),
        &["This is Heart."],
    ));
    let whole = Sampled {
        played: true,
        stopped: false,
    };
    assert_eq!(heard.unwrap(), whole);
    assert!(setup.heard("sample") == bytes(&pcm(24_000, 100)));
    let asked = setup.kokoro.lock().unwrap()[0].clone();
    assert_eq!(
        asked,
        ("This is Heart.".into(), "af_heart".into(), Some(1.5))
    );
    wait(&speaker);
    assert!(
        setup.heard("me") == bytes(&setup.piper_pcm),
        "not cancelled"
    );
    // No voice named: the default one.
    speaker.sample(&sample(&setup, None, &["Hello."])).unwrap();
    assert_eq!(Setup::said(&setup.piper).last().unwrap(), "Hello.");
}

#[test]
fn a_sample_ends_when_stopped_or_replaced() {
    let mut setup = Setup::new();
    setup.player = "exec sleep 30;";
    let speaker = setup.speaker();
    let stopped = Sampled {
        played: true,
        stopped: true,
    };
    std::thread::scope(|scope| {
        let play = || {
            let _ = std::fs::remove_file(setup.voice("sample.rate"));
            let playing = scope.spawn(|| {
                let long = sample(&setup, None, &["One.", "Two."]);
                speaker.sample(&long).unwrap()
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while !setup.voice("sample.rate").exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(50));
            playing
        };
        let first = play();
        let started = Instant::now();
        let second = play();
        assert_eq!(first.join().unwrap(), stopped);
        speaker.cancel(); // an answer's, not the sample's
        assert!(!second.is_finished());
        speaker.stop_sample();
        assert_eq!(second.join().unwrap(), stopped);
        assert!(started.elapsed() < Duration::from_secs(10));
    });
    assert_eq!(Setup::said(&setup.piper), ["One.", "One."]);
}

#[test]
fn a_sample_is_never_in_another_voice() {
    let mut setup = Setup::new();
    setup.kokoro_result = Err("broken");
    let speaker = setup.speaker();
    let silent = Sampled {
        played: false,
        stopped: false,
    };
    let kokoro = sample(&setup, Some("af_heart.kokoro"), &["Hello."]);
    assert_eq!(speaker.sample(&kokoro).unwrap(), silent);
    assert!(Setup::said(&setup.piper).is_empty());

    let gone = speaker.sample(&sample(&setup, Some("gone.onnx"), &["Hello."]));
    let gone = gone.unwrap_err().to_string();
    assert!(gone.contains("gone.onnx is not there"), "{gone}");
    let mut cfg = setup.cfg.clone();
    cfg.voice_model = None;
    speaker.set_config(cfg);
    let none = speaker.sample(&sample(&setup, None, &["Hello."]));
    assert_eq!(none.unwrap_err().to_string(), "no voice is installed");
    speaker.close();
    assert!(speaker.sample(&kokoro).is_err());
}

#[test]
fn a_closed_speaker_stays_quiet() {
    let setup = Setup::new();
    let speaker = setup.speaker();
    say(&speaker, &["me"], "Hello.");
    speaker.close();
    say(&speaker, &["me"], "Hello again.");
    assert_eq!(Setup::said(&setup.piper), ["Hello."]);
}

#[test]
fn kokoro_voice_is_rendered_by_kokoro() {
    let mut setup = Setup::new();
    setup.cfg.length_scale = Some(1.1);
    let voice = setup.voice("af_heart.kokoro");
    let spoken = setup.renderer().render("Hi.", &voice, &setup.cfg).unwrap();
    assert_eq!(spoken, pcm(24_000, 100));
    assert_eq!(
        *setup.kokoro.lock().unwrap(),
        [("Hi.".into(), "af_heart".into(), Some(1.1))]
    );
}

#[test]
fn kokoro_failure_falls_back_to_piper_at_its_own_rate() {
    let mut setup = Setup::new();
    setup.kokoro_result = Err("model missing");
    let voice = setup.voice("af_heart.kokoro");
    let spoken = setup.renderer().render("Hi.", &voice, &setup.cfg).unwrap();
    assert_eq!(spoken, setup.piper_pcm);
    assert_eq!(setup.piper.lock().unwrap()[0].1, "joe");

    // A configured fallback wins, unless it is a Kokoro voice itself.
    std::fs::write(setup.voice("zoe.onnx"), "x").unwrap();
    for (fallback, speaks) in [("zoe.onnx", "zoe"), ("af_heart.kokoro", "joe")] {
        setup.cfg.fallback_voice = Some(setup.voice(fallback));
        setup.piper.lock().unwrap().clear();
        setup.renderer().render("Hi.", &voice, &setup.cfg).unwrap();
        assert_eq!(setup.piper.lock().unwrap()[0].1, speaks);
    }

    // With no piper voice at all: silence, not an error.
    std::fs::remove_file(setup.voice("joe.onnx")).unwrap();
    setup.cfg.fallback_voice = None;
    let nothing = setup.renderer().render("Hi.", &voice, &setup.cfg).unwrap();
    assert!(nothing.samples.is_empty());
}
