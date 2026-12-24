//! Global hold-to-talk keys read straight from `/dev/input` (`src/gamehail/hotkeys.py`).
//!
//! KDE's own shortcuts fire once on press, which cannot express "hold to talk", and Wayland
//! has no client-side global grab at all. Reading the devices gives both press and release,
//! works while a fullscreen game has focus, and does not steal the key from the game: they
//! are opened for reading and never grabbed.
//!
//! Off unless `[hotkeys] enabled` is set. Needs read access to `/dev/input/event*`, i.e.
//! membership of the `input` group. As in Python the devices are chosen once, at the start:
//! one that is unplugged is dropped, one that is plugged in later is not picked up.
//!
//! What a device is and can send comes from sysfs, which anyone may read, so nothing is
//! opened that has none of the keys and a refusal can name the device it was about.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    thread::{self, JoinHandle},
};

use gamehail_control::{config::HotkeyConfig, protocol::Action};
use log::{debug, error, info, warn};
use rustix::event::{PollFd, PollFlags, poll};

/// Called with the action and whether its key went down, from the listener's thread.
pub type Handler = Arc<dyn Fn(Action, bool) + Send + Sync>;

/// `struct input_event` on a 64-bit kernel: a 16-byte time, then type, code and value.
const EVENT_SIZE: usize = 24;
const EV_KEY: u16 = 1;

/// Key names and codes, as python-evdev has them.
static KEYS: LazyLock<HashMap<&str, u16>> = LazyLock::new(|| {
    let lines = include_str!("../assets/keys.txt").lines();
    let entry = |line: &'static str| {
        let (name, code) = line.split_once(' ')?;
        Some((name, code.parse().ok()?))
    };
    lines.filter_map(entry).collect()
});

/// Where the devices and their descriptions are.
#[derive(Debug, Clone)]
pub struct Sources {
    /// `/dev/input`
    pub devices: PathBuf,
    /// `/sys/class/input`
    pub descriptions: PathBuf,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            devices: "/dev/input".into(),
            descriptions: "/sys/class/input".into(),
        }
    }
}

impl Sources {
    /// A line of `/sys/class/input/<event>/device/<field>`. `path` may be a link such as
    /// `/dev/input/by-id/...-event-kbd`.
    fn describe(&self, path: &Path, field: &str) -> Option<String> {
        let real = path.canonicalize().ok()?;
        let description = self.descriptions.join(real.file_name()?).join("device");
        let text = fs::read_to_string(description.join(field)).ok()?;
        Some(text.trim().to_owned())
    }

    fn name(&self, path: &Path) -> String {
        self.describe(path, "name")
            .unwrap_or_else(|| "unknown device".to_owned())
    }

    /// Whether a device can send one of these keys.
    fn has_key(&self, path: &Path, codes: &HashMap<u16, Action>) -> bool {
        // 64-bit words in hex, the highest first.
        let bits = self
            .describe(path, "capabilities/key")
            .unwrap_or_default()
            .split_whitespace()
            .rev()
            .map(|word| u64::from_str_radix(word, 16).unwrap_or(0))
            .collect::<Vec<_>>();
        codes.keys().any(|code| {
            let word = bits.get(usize::from(code / 64));
            word.is_some_and(|word| word >> (code % 64) & 1 == 1)
        })
    }

    /// Every event device, by number.
    fn list(&self) -> Vec<PathBuf> {
        let mut found: Vec<(u32, PathBuf)> = fs::read_dir(&self.devices)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let number = name.to_str()?.strip_prefix("event")?.parse().ok()?;
                Some((number, entry.path()))
            })
            .collect();
        found.sort();
        found.into_iter().map(|(_, path)| path).collect()
    }
}

/// Every input device and its name, or why it cannot be read (`gamehaild devices`).
pub fn list_input_devices(sources: &Sources) -> Vec<(PathBuf, String)> {
    let describe = |path: PathBuf| {
        let name = match File::open(&path) {
            Ok(_) => sources.name(&path),
            Err(e) => format!("<unreadable: {e}>"),
        };
        (path, name)
    };
    sources.list().into_iter().map(describe).collect()
}

/// Which key does what. An empty key name disables that action.
fn key_map(cfg: &HotkeyConfig) -> Result<HashMap<u16, Action>, String> {
    let mut codes = HashMap::new();
    for (name, action) in [
        (&cfg.ask_voice, Action::AskVoice),
        (&cfg.ask_screen, Action::AskScreen),
        (&cfg.ask_broadcast, Action::AskBroadcast),
        (&cfg.cancel, Action::Cancel),
    ] {
        if name.is_empty() {
            continue;
        }
        let code = KEYS.get(name.as_str()).ok_or_else(|| {
            format!("unknown key name in config: '{name}' (expected e.g. KEY_F13)")
        })?;
        codes.insert(*code, action);
    }
    if codes.is_empty() {
        return Err("no hotkey is configured".to_owned());
    }
    Ok(codes)
}

struct Device {
    path: PathBuf,
    name: String,
    file: File,
}

/// Open the configured devices, or every one that has a hotkey.
fn open_devices(
    cfg: &HotkeyConfig,
    sources: &Sources,
    codes: &HashMap<u16, Action>,
) -> Result<Vec<Device>, String> {
    let candidates: Vec<PathBuf> = if cfg.devices.is_empty() {
        let mut all = sources.list();
        all.retain(|path| sources.has_key(path, codes));
        all
    } else {
        cfg.devices.iter().map(PathBuf::from).collect()
    };
    let mut found = Vec::new();
    let mut refused = Vec::new();
    let mut denied = false;
    for path in candidates {
        let name = sources.name(&path);
        match File::open(&path) {
            Ok(file) => {
                info!("listening on {} ({name})", path.display());
                found.push(Device { path, name, file });
            }
            Err(e) => {
                debug!("skip {}: {e}", path.display());
                denied |= e.kind() == io::ErrorKind::PermissionDenied;
                refused.push(format!("{} ({name}): {e}", path.display()));
            }
        }
    }
    if !found.is_empty() {
        return Ok(found);
    }
    let mut why = if refused.is_empty() {
        "no input device exposes the configured hotkeys. Check `gamehaild devices`.".to_owned()
    } else {
        format!(
            "cannot read the input devices that have the hotkeys: {}.",
            refused.join("; ")
        )
    };
    if denied {
        why.push_str(
            " You are not in the `input` group: `sudo usermod -aG input $USER`, then log out \
             and in again.",
        );
    }
    Err(why)
}

/// `(code, value)` of the key events in what was read.
fn key_events(bytes: &[u8]) -> impl Iterator<Item = (u16, i32)> {
    let (events, _) = bytes.as_chunks::<EVENT_SIZE>();
    events.iter().filter_map(|event| {
        let [.., t0, t1, c0, c1, v0, v1, v2, v3] = *event;
        let is_key = u16::from_ne_bytes([t0, t1]) == EV_KEY;
        is_key.then(|| {
            let value = i32::from_ne_bytes([v0, v1, v2, v3]);
            (u16::from_ne_bytes([c0, c1]), value)
        })
    })
}

/// Read keys until `stop` hangs up or no device is left.
fn listen(
    mut devices: Vec<Device>,
    stop: &UnixStream,
    codes: &HashMap<u16, Action>,
    handler: &Handler,
) -> io::Result<()> {
    let mut buffer = [0u8; EVENT_SIZE * 64];
    // Keys now down, with the device each is on.
    let mut down: Vec<(PathBuf, Action)> = Vec::new();
    while !devices.is_empty() {
        // `stop` first, then the devices in order. No timeout: an idle keyboard costs nothing.
        let mut polled = vec![PollFd::new(stop, PollFlags::IN)];
        polled.extend(devices.iter().map(|d| PollFd::new(&d.file, PollFlags::IN)));
        match poll(&mut polled, None) {
            Err(rustix::io::Errno::INTR) => continue,
            polled => polled?,
        };
        let ready: Vec<bool> = polled.iter().map(|fd| !fd.revents().is_empty()).collect();
        drop(polled);
        if ready[0] {
            return Ok(());
        }
        let mut ready = ready.into_iter().skip(1);
        devices.retain_mut(|device| {
            if ready.next() != Some(true) {
                return true;
            }
            let read = match device.file.read(&mut buffer) {
                Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
                read => read,
            };
            let count = match read {
                Ok(count) => count,
                Err(e) => {
                    warn!(
                        "input device {} ({}) dropped: {e}",
                        device.path.display(),
                        device.name
                    );
                    // Its keys will not come up any more; do not record for ever.
                    down.retain(|(path, action)| {
                        let gone = *path == device.path;
                        if gone {
                            handler(*action, false);
                        }
                        !gone
                    });
                    return false;
                }
            };
            for (code, value) in key_events(&buffer[..count]) {
                let Some(&action) = codes.get(&code) else {
                    continue;
                };
                if value == 2 {
                    continue; // autorepeat
                }
                let pressed = value == 1;
                down.retain(|held| *held != (device.path.clone(), action));
                if pressed {
                    down.push((device.path.clone(), action));
                }
                handler(action, pressed);
            }
            true
        });
    }
    error!("no input device is left; hotkeys are off until a restart");
    Ok(())
}

/// The running listener. Dropping it stops it.
pub struct Listener {
    /// Closed to wake the thread.
    stop: Option<UnixStream>,
    thread: Option<JoinHandle<()>>,
}

impl Listener {
    /// Start listening as `cfg` says. The error says, in words, why it cannot.
    pub fn start(cfg: &HotkeyConfig, sources: &Sources, handler: Handler) -> Result<Self, String> {
        let codes = key_map(cfg)?;
        let devices = open_devices(cfg, sources, &codes)?;
        let (stop, stopped) = UnixStream::pair().map_err(|e| e.to_string())?;
        let thread = thread::Builder::new()
            .name("hotkeys".to_owned())
            .spawn(move || {
                if let Err(e) = listen(devices, &stopped, &codes, &handler) {
                    error!("hotkeys stopped: {e}");
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        os::unix::fs::PermissionsExt,
        process::Command,
        sync::mpsc::{Receiver, channel},
        time::Duration,
    };

    use super::*;

    /// Devices made of named pipes, described by an imitation of sysfs.
    struct Rig {
        dir: tempfile::TempDir,
        sources: Sources,
    }

    impl Rig {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let sources = Sources {
                devices: dir.path().join("dev"),
                descriptions: dir.path().join("sys"),
            };
            fs::create_dir(&sources.devices).unwrap();
            Self { dir, sources }
        }

        /// A device with these keys. The returned end sends; dropping it unplugs.
        fn plug(&self, event: &str, name: &str, keys: &[u16]) -> File {
            let path = self.sources.devices.join(event);
            assert!(
                Command::new("mkfifo")
                    .arg(&path)
                    .status()
                    .unwrap()
                    .success()
            );
            let about = self.sources.descriptions.join(event).join("device");
            fs::create_dir_all(about.join("capabilities")).unwrap();
            fs::write(about.join("name"), format!("{name}\n")).unwrap();
            let mut words = [0u64; 12];
            for key in keys {
                words[usize::from(key / 64)] |= 1 << (key % 64);
            }
            let words: Vec<String> = words.iter().rev().map(|w| format!("{w:x}")).collect();
            fs::write(about.join("capabilities/key"), words.join(" ") + "\n").unwrap();
            // Both ways, so that neither side waits for the other to open it.
            File::options().read(true).write(true).open(&path).unwrap()
        }

        fn listen(&self, cfg: &HotkeyConfig) -> (Listener, Receiver<(Action, bool)>) {
            let (tx, rx) = channel();
            let handler: Handler = Arc::new(move |action, pressed| {
                let _ = tx.send((action, pressed));
            });
            let listener = Listener::start(cfg, &self.sources, handler).unwrap();
            (listener, rx)
        }

        fn refusal(&self, cfg: &HotkeyConfig) -> String {
            let started = Listener::start(cfg, &self.sources, Arc::new(|_, _| {}));
            started.err().expect("a refusal")
        }
    }

    fn send(device: &mut File, kind: u16, code: u16, value: i32) {
        let mut event = vec![7u8; 16];
        event.extend(kind.to_ne_bytes());
        event.extend(code.to_ne_bytes());
        event.extend(value.to_ne_bytes());
        assert_eq!(event.len(), EVENT_SIZE);
        device.write_all(&event).unwrap();
    }

    const F13: u16 = 183;
    const F14: u16 = 184;
    const F15: u16 = 185;

    fn next(rx: &Receiver<(Action, bool)>) -> (Action, bool) {
        rx.recv_timeout(Duration::from_secs(10)).unwrap()
    }

    #[test]
    fn a_held_key_is_a_press_and_a_release() {
        let rig = Rig::new();
        let mut keyboard = rig.plug("event3", "Keyboard", &[30, F13, F15]);
        let mut stick = rig.plug("event10", "Stick", &[F14]);
        let _mouse = rig.plug("event4", "Mouse", &[272]);
        let (listener, rx) = rig.listen(&HotkeyConfig::default());
        send(&mut keyboard, EV_KEY, F13, 1);
        send(&mut keyboard, EV_KEY, F13, 2); // autorepeat
        send(&mut keyboard, 0, 0, 0); // SYN_REPORT
        send(&mut keyboard, 2, F13, 1); // not a key event
        send(&mut keyboard, EV_KEY, 30, 1); // some other key
        send(&mut keyboard, EV_KEY, F13, 0);
        assert_eq!(next(&rx), (Action::AskVoice, true));
        assert_eq!(next(&rx), (Action::AskVoice, false));
        send(&mut stick, EV_KEY, F14, 1);
        assert_eq!(next(&rx), (Action::AskScreen, true));
        send(&mut keyboard, EV_KEY, F15, 1);
        assert_eq!(next(&rx), (Action::Cancel, true));
        drop(listener); // returns although nothing is being typed
        assert!(rx.try_recv().is_err());
    }

    /// Named pipes report a hang-up when the last writer goes, as an unplugged device does.
    #[test]
    fn an_unplugged_device_lets_go_of_its_keys_and_the_rest_go_on() {
        let rig = Rig::new();
        let path = rig.sources.devices.join("event1");
        drop(rig.plug("event1", "Wireless", &[F13]));
        let mut other = rig.plug("event2", "Keyboard", &[F13]);
        // Its only writer, opened while the listener opens the reading end.
        let writer = thread::spawn(move || File::options().write(true).open(path).unwrap());
        let (_listener, rx) = rig.listen(&HotkeyConfig::default());
        let mut wireless = writer.join().unwrap();
        send(&mut wireless, EV_KEY, F13, 1);
        assert_eq!(next(&rx), (Action::AskVoice, true));
        drop(wireless);
        assert_eq!(next(&rx), (Action::AskVoice, false));
        send(&mut other, EV_KEY, F13, 1);
        assert_eq!(next(&rx), (Action::AskVoice, true));
    }

    #[test]
    fn configured_devices_are_used_whatever_they_say_they_have() {
        let rig = Rig::new();
        let mut odd = rig.plug("event5", "Odd", &[]);
        let _keyboard = rig.plug("event6", "Keyboard", &[F13]);
        let link = rig.dir.path().join("by-id");
        std::os::unix::fs::symlink(rig.sources.devices.join("event5"), &link).unwrap();
        assert_eq!(rig.sources.name(&link), "Odd");
        let cfg = HotkeyConfig {
            devices: vec![link.display().to_string()],
            ask_voice: "BTN_TRIGGER_HAPPY5".into(),
            ..HotkeyConfig::default()
        };
        let (_listener, rx) = rig.listen(&cfg);
        send(&mut odd, EV_KEY, 708, 1);
        assert_eq!(next(&rx), (Action::AskVoice, true));
    }

    #[test]
    fn why_it_cannot_listen_is_said_in_words() {
        let rig = Rig::new();
        let cfg = HotkeyConfig::default();
        let _mouse = rig.plug("event0", "Mouse", &[272]);
        assert!(rig.refusal(&cfg).starts_with("no input device exposes"));

        let typo = HotkeyConfig {
            ask_voice: "F13".into(),
            ..cfg.clone()
        };
        assert!(
            rig.refusal(&typo)
                .contains("unknown key name in config: 'F13'")
        );
        let off = HotkeyConfig {
            ask_voice: String::new(),
            ask_screen: String::new(),
            ask_broadcast: String::new(),
            cancel: String::new(),
            ..cfg.clone()
        };
        assert_eq!(rig.refusal(&off), "no hotkey is configured");

        // Not in the `input` group: the device is there and has the key.
        let _keyboard = rig.plug("event1", "Keyboard", &[F13]);
        let path = rig.sources.devices.join("event1");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let why = rig.refusal(&cfg);
        assert!(
            why.contains("event1 (Keyboard): Permission denied"),
            "{why}"
        );
        assert!(why.contains("`input` group"), "{why}");
        let listed = list_input_devices(&rig.sources);
        assert_eq!(listed.len(), 2);
        assert!(listed[1].1.starts_with("<unreadable: "), "{listed:?}");
    }
}
