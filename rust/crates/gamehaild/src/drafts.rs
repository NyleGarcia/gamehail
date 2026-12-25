//! Settings that are not saved yet: what the prompt would be, and an answer to try them with
//! (`src/gamehail/drafts.py`). Nothing here touches the conversation in progress, speech, the
//! overlay or the last answer.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{RecvTimeoutError, channel},
    },
    time::{Duration, Instant},
};

use gamehail_control::{
    games::GameModule,
    protocol::{Lookup, PromptView, Tried},
};

use crate::{
    advanced::{Advanced, Setup},
    backend::{Backend, Chunk, ToolCall},
    notes::{self, Listing},
};

/// How long an answer may take, starting `claude` included.
pub const TIME_LIMIT: Duration = Duration::from_secs(60);

/// A game with the saved settings and a draft over them.
pub struct Drafted {
    pub module: GameModule,
    pub advanced: Advanced,
    pub setup: Setup,
    pub listing: Option<Listing>,
}

impl Drafted {
    pub fn warnings(&self) -> Vec<String> {
        warnings(&self.advanced, self.listing.as_ref())
    }

    /// The reply to `prompt`.
    pub fn view(self, heard_by_others: Vec<String>) -> PromptView {
        PromptView {
            warnings: self.warnings(),
            game: self.module.id,
            name: self.module.name,
            parts: self.setup.parts,
            notes: self.listing.map_or(0, |listing| listing.files.len()),
            heard_by_others,
        }
    }
}

/// What was cut or left out, `<setting>: <why>`.
pub fn warnings(advanced: &Advanced, listing: Option<&Listing>) -> Vec<String> {
    let folder = listing.into_iter().flat_map(|listing| &listing.problems);
    let folder = folder.map(|problem| format!("knowledge_dir: {problem}"));
    advanced.problems.iter().cloned().chain(folder).collect()
}

/// The lookups that worked, and the notes that were opened.
pub fn used(calls: &[ToolCall]) -> (Vec<Lookup>, Vec<String>) {
    let ours = format!("mcp__{}__", notes::SERVER);
    let (mut lookups, mut files) = (Vec::new(), Vec::new());
    for call in calls {
        match call.name.strip_prefix(&ours) {
            Some("read_note") => {
                let file = call.args["file"].as_str().unwrap_or_default().to_owned();
                if !files.contains(&file) {
                    files.push(file);
                }
            }
            Some(_) => {}
            None => lookups.push(Lookup {
                tool: call.name.rsplit("__").next().unwrap_or_default().to_owned(),
                args: call.args.clone(),
            }),
        }
    }
    (lookups, files)
}

/// Answers one typed question at a time, each in a `claude` session of its own.
#[derive(Default)]
pub struct Trials {
    running: AtomicBool,
    stop: AtomicBool,
}

struct One<'a>(&'a AtomicBool);

impl Drop for One<'_> {
    fn drop(&mut self) {
        self.0.store(false, SeqCst);
    }
}

impl Trials {
    pub fn stop(&self) {
        self.stop.store(true, SeqCst);
    }

    /// The reply to `try`. `start` makes the session; `left` says whether whoever asked has
    /// gone.
    pub fn run(
        &self,
        drafted: impl FnOnce() -> Result<Drafted, String>,
        start: impl FnOnce(&Setup) -> Arc<dyn Backend>,
        question: &str,
        limit: Duration,
        left: &dyn Fn() -> bool,
    ) -> Result<Tried, String> {
        if self.running.swap(true, SeqCst) {
            return Err("a question is already being tried".to_owned());
        }
        let _one = One(&self.running);
        self.stop.store(false, SeqCst);
        let started = Instant::now();
        let drafted = drafted()?;
        let question = drafted.advanced.correct(question);
        let backend = start(&drafted.setup);

        let (tx, chunks) = channel::<Result<Chunk, String>>();
        let asker = Arc::clone(&backend);
        let asked = question.clone();
        let spawned = std::thread::Builder::new()
            .name("try".to_owned())
            .spawn(move || {
                let mut pass_on = |chunk| {
                    let _ = tx.send(Ok(chunk)); // nobody waits for a cancelled one
                };
                if let Err(e) = asker.ask(&asked, &[], &mut pass_on) {
                    let _ = tx.send(Err(e.to_string()));
                }
            });
        let outcome = spawned.map_err(|e| e.to_string()).and_then(|_| {
            let (mut answer, mut calls) = (String::new(), Vec::new());
            loop {
                match chunks.recv_timeout(Duration::from_millis(100)) {
                    Ok(Ok(chunk)) => {
                        if chunk.last
                            && let Some(why) = chunk.text.strip_prefix("[backend error]")
                        {
                            let why = why.trim();
                            let why = if why.is_empty() { "failed" } else { why };
                            return Err(format!("claude: {why}"));
                        }
                        if chunk.last && chunk.text == "[backend timeout]" {
                            return Err("claude did not answer in time".to_owned());
                        }
                        answer.push_str(&chunk.text);
                        calls.extend(chunk.calls);
                        if chunk.last {
                            return Ok((answer, calls));
                        }
                    }
                    Ok(Err(why)) => return Err(why),
                    Err(RecvTimeoutError::Disconnected) => return Err("no answer".to_owned()),
                    Err(RecvTimeoutError::Timeout) => {}
                }
                if self.stop.load(SeqCst) || left() {
                    return Err("cancelled".to_owned());
                }
                if started.elapsed() > limit {
                    let limit = limit.as_secs_f64();
                    return Err(format!("no answer within {limit} seconds"));
                }
            }
        });
        backend.close();
        let (answer, calls) = outcome?;
        let answer = answer.trim().to_owned();
        if answer.is_empty() {
            return Err("no answer".to_owned());
        }
        let (lookups, files) = used(&calls);
        Ok(Tried {
            question,
            answer,
            lookups,
            files,
            seconds: (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
            warnings: drafted.warnings(),
        })
    }
}
