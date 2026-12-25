//! gamehail control plane.
//!
//! Everything a process needs to *configure* and *drive* a gamehail daemon, and nothing that
//! makes sound or talks to `claude`:
//!
//! - [`config`]: the layered TOML config (`config.py`)
//! - [`card`]: the info card beside an answer (`docs/cards.md`)
//! - [`games`]: game modules, their merge rules and detection (`gamemodules.py`)
//! - [`protocol`]: the control socket's commands, replies and events (`ipc.py`)
//! - [`events`]: the event bus a daemon publishes to and `subscribe` clients read from
//! - [`server`]: the Unix socket server; it calls an [`Engine`](server::Engine)
//! - [`client`]: one-shot `send` and the `subscribe` stream (`ipc.send`, `gamehail ctl`)
//! - [`paths`]: XDG locations shared with the Python package
//!
//! The Python sources named in each module are the reference for behaviour. The parity
//! checklist is in `docs/plans/specs/rust-port.md`.

pub mod card;
pub mod client;
pub mod config;
pub mod events;
pub mod games;
pub mod paths;
pub mod protocol;
pub mod server;
