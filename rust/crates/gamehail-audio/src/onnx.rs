//! ONNX Runtime sessions: always on the CPU, always with a thread cap, never spinning.

use std::{path::Path, sync::Mutex};

use ort::{
    environment::Environment,
    session::{Session, builder::SessionBuilder},
};

use crate::lock;

/// One environment for the process, made on first use.
static ENVIRONMENT: Mutex<Option<Environment>> = Mutex::new(None);

/// Without `allow_spinning = 0` the pool busy-waits between operators and burns the cores
/// the game is using.
fn builder(threads: u32) -> ort::Result<SessionBuilder> {
    let mut environment = lock(&ENVIRONMENT);
    let environment = match &mut *environment {
        Some(environment) => environment,
        empty => empty.insert(ort::init().build()?),
    };
    Ok(Session::builder(environment)?
        .with_intra_threads(threads.max(1) as usize)?
        .with_inter_threads(1)?
        .with_intra_op_spinning(false)?)
}

pub(crate) fn from_file(path: &Path, threads: u32) -> ort::Result<Session> {
    builder(threads)?.commit_from_file(path)
}

pub(crate) fn from_memory(model: &[u8], threads: u32) -> ort::Result<Session> {
    builder(threads)?.commit_from_memory(model)
}
