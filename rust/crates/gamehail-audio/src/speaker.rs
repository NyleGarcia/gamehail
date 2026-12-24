//! The streaming speech queue (`tts.Speaker`).
//!
//! The pipeline calls [`begin`](Speaker::begin) once per answer, [`feed`](Speaker::feed)
//! per streamed chunk and [`flush`](Speaker::flush) at the end. Sentences are spoken as
//! soon as they are complete, one at a time, on a worker thread, so speech starts while
//! `claude` is still writing and sentences never overlap.

use std::{
    collections::{BTreeMap, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, PoisonError},
    thread::JoinHandle,
};

use gamehail_control::config::{TtsChannel, TtsConfig};

use crate::{
    AudioError, lock,
    playback::{Playing, Spawn, Ticket, fan_out, limit_peak, system_spawn},
    synth::Renderer,
    text::{SentenceSplitter, respell},
    voices::is_kokoro,
};

/// Shared by the query thread (feed), connection threads (cancel, mute) and the worker.
/// All methods take `&self`. Dropping it is [`close`](Speaker::close).
pub struct Speaker {
    inner: Arc<Inner>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

/// A phrase to try a voice or an output with ([`Speaker::sample`]).
#[derive(Debug, Clone)]
pub struct Sample {
    pub sentences: Vec<String>,
    /// Where to play it; its `voice_model` is the voice, the default one when unset.
    pub channel: TtsChannel,
    /// Instead of the configured ones.
    pub length_scale: Option<f64>,
    pub peak: Option<f64>,
}

/// How a [`Sample`] went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sampled {
    /// Whether any sound reached a player.
    pub played: bool,
    /// Whether it was ended early.
    pub stopped: bool,
}

struct Sentence {
    text: String,
    route: Arc<[String]>,
    ticket: Ticket,
}

#[derive(Default)]
struct Queue {
    splitter: SentenceSplitter,
    route: Arc<[String]>,
    waiting: VecDeque<Sentence>,
    speaking: bool,
    closed: bool,
}

struct Inner {
    cfg: Mutex<Arc<TtsConfig>>,
    /// Set for tests; otherwise players follow the current config.
    spawn: Option<Spawn>,
    renderer: Mutex<Renderer>,
    queue: Mutex<Queue>,
    changed: Condvar,
    playing: Playing,
    /// The players of the latest sample.
    sampling: Mutex<Playing>,
}

impl Speaker {
    /// A speaker that plays through `pw-play` / `aplay` as configured.
    pub fn new(cfg: TtsConfig) -> Self {
        let renderer = Renderer::new(&cfg);
        Self::build(cfg, None, renderer)
    }

    /// A speaker whose players are started by `spawn` (tests, and `gamehaild say --dry`).
    pub fn with_spawn(cfg: TtsConfig, spawn: Spawn) -> Self {
        let renderer = Renderer::new(&cfg);
        Self::build(cfg, Some(spawn), renderer)
    }

    /// [`with_spawn`](Self::with_spawn) with the synthesis engines replaced as well.
    pub fn with_renderer(cfg: TtsConfig, spawn: Spawn, renderer: Renderer) -> Self {
        Self::build(cfg, Some(spawn), renderer)
    }

    fn build(cfg: TtsConfig, spawn: Option<Spawn>, renderer: Renderer) -> Self {
        Self {
            inner: Arc::new(Inner {
                cfg: Mutex::new(Arc::new(cfg)),
                spawn,
                renderer: Mutex::new(renderer),
                queue: Mutex::default(),
                changed: Condvar::new(),
                playing: Playing::default(),
                sampling: Mutex::default(),
            }),
            worker: Mutex::new(None),
        }
    }

    /// Set the destination channels for the answer about to stream and clear the buffer.
    pub fn begin(&self, route: &[String]) {
        let mut queue = lock(&self.inner.queue);
        queue.splitter.clear();
        queue.route = route.into();
    }

    /// Accumulate streamed text and queue each finished sentence for the current route.
    /// Does nothing when speech is unavailable or no route is set.
    pub fn feed(&self, chunk: &str) {
        self.enqueue(|splitter| splitter.feed(chunk));
    }

    /// Queue whatever is left in the buffer.
    pub fn flush(&self) {
        self.enqueue(|splitter| splitter.flush().into_iter().collect());
        lock(&self.inner.queue).splitter.clear();
    }

    fn enqueue(&self, take: impl FnOnce(&mut SentenceSplitter) -> Vec<String>) {
        if self.unavailable_reason().is_some() {
            return;
        }
        let mut queue = lock(&self.inner.queue);
        if queue.closed || queue.route.is_empty() {
            return;
        }
        let sentences = take(&mut queue.splitter);
        if sentences.is_empty() {
            return;
        }
        let ticket = self.inner.playing.ticket();
        let route = Arc::clone(&queue.route);
        queue
            .waiting
            .extend(sentences.into_iter().map(|text| Sentence {
                text,
                route: Arc::clone(&route),
                ticket,
            }));
        drop(queue);
        self.ensure_worker();
        self.inner.changed.notify_all();
    }

    fn ensure_worker(&self) {
        let mut worker = lock(&self.worker);
        if worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return;
        }
        let inner = Arc::clone(&self.inner);
        match std::thread::Builder::new()
            .name("tts".into())
            .spawn(move || inner.run())
        {
            Ok(handle) => *worker = Some(handle),
            Err(error) => log::error!("could not start the speech thread: {error}"),
        }
    }

    /// Drop queued speech and kill anything mid-sentence. A key press and `cancel` do this.
    pub fn cancel(&self) {
        let mut queue = lock(&self.inner.queue);
        queue.splitter.clear();
        queue.waiting.clear();
        // Under the queue lock, so no sentence can be queued with a ticket that is voided
        // a moment later.
        self.inner.playing.kill();
    }

    /// Speak a sample and return when it has ended. A newer sample, or
    /// [`stop_sample`](Self::stop_sample), ends it early.
    ///
    /// Apart from the answers: it neither waits for one being spoken nor cancels it, and it
    /// is heard while speech is switched off. It is never spoken in a fallback voice: that
    /// would be a lie about the voice. An error is a reason nothing can be said at all; a
    /// voice that fails on the text is logged and has not `played`.
    pub fn sample(&self, sample: &Sample) -> Result<Sampled, AudioError> {
        let mut cfg = TtsConfig::clone(&self.inner.config());
        cfg.length_scale = sample.length_scale.or(cfg.length_scale);
        cfg.peak = sample.peak.unwrap_or(cfg.peak);
        let voice = voice_for(&cfg, &sample.channel)
            .ok_or_else(|| AudioError::Unavailable("no voice is installed".to_owned()))?;
        if !voice.exists() {
            let message = format!("the voice {} is not there", voice.display());
            return Err(AudioError::Unavailable(message));
        }

        let playing = Playing::default();
        let ticket = playing.ticket();
        std::mem::replace(&mut *lock(&self.inner.sampling), playing.clone()).kill();
        // After taking its place, so that a close() from here on stops this one.
        if lock(&self.inner.queue).closed {
            return Err(AudioError::Unavailable("speech is shut down".to_owned()));
        }

        let spawn = self.inner.spawn(&cfg);
        let mut played = false;
        for sentence in &sample.sentences {
            if !playing.valid(ticket) {
                break;
            }
            let text = respell(sentence, &cfg.pronounce);
            let rendered = lock(&self.inner.renderer).render_exactly(&text, voice, &cfg);
            let result = rendered.and_then(|pcm| {
                let pcm = limit_peak(pcm, cfg.peak);
                let channel = std::slice::from_ref(&sample.channel);
                fan_out(&pcm, channel, &spawn, &playing, ticket)
            });
            match result {
                Ok(heard) => played |= heard,
                Err(error) => {
                    log::error!("voice sample failed: {error}");
                    break;
                }
            }
        }
        Ok(Sampled {
            played,
            stopped: !playing.valid(ticket),
        })
    }

    /// End the sample that is playing, if any.
    pub fn stop_sample(&self) {
        lock(&self.inner.sampling).kill();
    }

    /// Cancel, stop the worker and wait for it (daemon shutdown).
    pub fn close(&self) {
        self.cancel();
        lock(&self.inner.queue).closed = true;
        self.stop_sample();
        self.inner.changed.notify_all();
        let worker = lock(&self.worker).take();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }

    /// Load Kokoro before the first answer needs it: renders `Ready.` in the first enabled
    /// channel's Kokoro voice and discards it. Nothing is played. No-op when speech is off
    /// or no enabled channel uses Kokoro.
    pub fn warmup(&self) {
        let cfg = self.inner.config();
        if !cfg.enabled {
            return;
        }
        let voice = cfg
            .channels
            .iter()
            .filter(|channel| channel.enabled)
            .filter_map(|channel| voice_for(&cfg, channel))
            .find(|voice| is_kokoro(voice));
        if let Some(voice) = voice
            && let Err(error) = lock(&self.inner.renderer).render("Ready.", voice, &cfg)
        {
            log::warn!("speech warm-up failed: {error}");
        }
    }

    /// `mute`: speech on or off without touching the queue (the caller cancels).
    pub fn set_enabled(&self, enabled: bool) {
        Arc::make_mut(&mut lock(&self.inner.cfg)).enabled = enabled;
    }

    pub fn enabled(&self) -> bool {
        self.inner.config().enabled
    }

    /// The respelling table of the active game module.
    pub fn set_pronounce(&self, table: BTreeMap<String, String>) {
        Arc::make_mut(&mut lock(&self.inner.cfg)).pronounce = table;
    }

    /// Replace the whole TTS config (`reload`). Speech already queued goes on; the next
    /// sentence follows the new settings.
    pub fn set_config(&self, cfg: TtsConfig) {
        *lock(&self.inner.cfg) = Arc::new(cfg);
    }

    /// Why speech is off, in words a settings window can show; `None` when it works:
    /// `speech is switched off`, `no output channel is enabled`,
    /// `no voice model — pick one under Get more voices…`.
    pub fn unavailable_reason(&self) -> Option<String> {
        let cfg = self.inner.config();
        let mut enabled = cfg.channels.iter().filter(|c| c.enabled).peekable();
        let reason = if !cfg.enabled {
            "speech is switched off"
        } else if enabled.peek().is_none() {
            "no output channel is enabled"
        } else if enabled.any(|c| voice_for(&cfg, c).is_some_and(Path::exists)) {
            return None;
        } else {
            "no voice model — pick one under Get more voices…"
        };
        Some(reason.to_owned())
    }

    /// True while a sentence is queued or playing (`gamehaild say` waits on this).
    pub fn busy(&self) -> bool {
        let queue = lock(&self.inner.queue);
        queue.speaking || !queue.waiting.is_empty()
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.close();
    }
}

fn voice_for<'a>(cfg: &'a TtsConfig, channel: &'a TtsChannel) -> Option<&'a Path> {
    channel
        .voice_model
        .as_deref()
        .or(cfg.voice_model.as_deref())
}

impl Inner {
    fn spawn(&self, cfg: &TtsConfig) -> Spawn {
        self.spawn.clone().unwrap_or_else(|| system_spawn(cfg))
    }

    fn config(&self) -> Arc<TtsConfig> {
        Arc::clone(&lock(&self.cfg))
    }

    /// The worker thread: one sentence at a time until closed.
    fn run(&self) {
        loop {
            let sentence = {
                let mut queue = lock(&self.queue);
                queue.speaking = false;
                loop {
                    if queue.closed {
                        return;
                    }
                    if let Some(sentence) = queue.waiting.pop_front() {
                        queue.speaking = true;
                        break sentence;
                    }
                    queue = self
                        .changed
                        .wait(queue)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            // A panic in an engine costs this sentence, not the voice.
            if catch_unwind(AssertUnwindSafe(|| self.say(&sentence))).is_err() {
                log::error!("speaking a sentence panicked");
            }
        }
    }

    /// Speak one sentence on its route and wait until it has been played.
    fn say(&self, sentence: &Sentence) {
        let cfg = self.config();
        let text = respell(&sentence.text, &cfg.pronounce);

        // One synthesis per distinct voice, then the same PCM to every channel using it, so
        // the destinations stay in sync.
        let mut by_voice: Vec<(PathBuf, Vec<TtsChannel>)> = Vec::new();
        for name in sentence.route.iter() {
            let Some(channel) = cfg.channels.iter().find(|c| c.name == *name) else {
                log::warn!("unknown tts channel {name:?}");
                continue;
            };
            if !channel.enabled {
                continue;
            }
            let Some(voice) = voice_for(&cfg, channel).filter(|v| v.exists()) else {
                log::warn!("channel {name} has no usable voice model");
                continue;
            };
            match by_voice.iter_mut().find(|(known, _)| known == voice) {
                Some((_, channels)) => channels.push(channel.clone()),
                None => by_voice.push((voice.to_owned(), vec![channel.clone()])),
            }
        }

        let spawn = self.spawn(&cfg);
        for (voice, channels) in by_voice {
            if !self.playing.valid(sentence.ticket) {
                return;
            }
            let rendered = lock(&self.renderer).render(&text, &voice, &cfg);
            let result = rendered.and_then(|pcm| {
                let pcm = limit_peak(pcm, cfg.peak);
                fan_out(&pcm, &channels, &spawn, &self.playing, sentence.ticket)
            });
            if let Err(error) = result {
                log::error!("could not speak: {error}");
            }
        }
    }
}
