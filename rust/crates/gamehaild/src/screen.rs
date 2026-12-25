//! The screenshot for `ask_screen` (`src/gamehail/capture/screen.py`): `spectacle` for the
//! grab, `ffmpeg` to downscale it to a JPEG. External commands, as in Python.

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::Duration,
};

use gamehail_control::config::ScreenConfig;
use log::{error, warn};

use crate::{find_on_path, lock, wait_for};

const GRAB_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNSCALE_TIMEOUT: Duration = Duration::from_secs(20);

/// Takes and prunes screenshots in the work directory.
pub struct Screenshotter {
    cfg: Mutex<ScreenConfig>,
    work_dir: PathBuf,
    spectacle: Option<PathBuf>,
    ffmpeg: Option<PathBuf>,
}

impl Screenshotter {
    pub fn new(cfg: ScreenConfig, work_dir: &Path) -> Self {
        Self::with_commands(
            cfg,
            work_dir,
            find_on_path("spectacle"),
            find_on_path("ffmpeg"),
        )
    }

    /// [`new`](Self::new) with the two programs named, `None` for one that is missing. For
    /// tests: the real spectacle would photograph the user's screen.
    pub fn with_commands(
        cfg: ScreenConfig,
        work_dir: &Path,
        spectacle: Option<PathBuf>,
        ffmpeg: Option<PathBuf>,
    ) -> Self {
        Self {
            cfg: Mutex::new(cfg),
            work_dir: work_dir.to_owned(),
            spectacle,
            ffmpeg,
        }
    }

    /// Settings for the next screenshot (`reload`).
    pub fn set_config(&self, cfg: ScreenConfig) {
        *lock(&self.cfg) = cfg;
    }

    /// Grab the active window (`-a`) or the full screen (`-f`) to
    /// `<work_dir>/shot-<YYYYmmdd-HHMMSS>.png` with `spectacle -b -n`, then downscale to
    /// `max_width` as `.jpg` with ffmpeg `-q:v <quality>` and delete the PNG.
    ///
    /// `None`, with a logged reason, when screenshots are disabled, spectacle is missing,
    /// fails or times out (15 s). A failed downscale (20 s) returns the full-size PNG.
    pub fn capture(&self) -> Option<PathBuf> {
        let cfg = lock(&self.cfg).clone();
        if !cfg.enabled {
            return None;
        }
        let Some(spectacle) = &self.spectacle else {
            error!("spectacle not installed; screenshot capture disabled");
            return None;
        };
        let stamp = jiff::Zoned::now().strftime("%Y%m%d-%H%M%S");
        let raw = self.work_dir.join(format!("shot-{stamp}.png"));
        let flag = if cfg.mode == "active" { "-a" } else { "-f" };
        let grab = [
            "-b".as_ref(),
            "-n".as_ref(),
            flag.as_ref(),
            "-o".as_ref(),
            raw.as_os_str(),
        ];
        if let Err(reason) = run(spectacle, &grab, GRAB_TIMEOUT) {
            error!("spectacle failed: {reason}");
            return None;
        }
        if !raw.exists() {
            error!("spectacle produced no file at {}", raw.display());
            return None;
        }

        let Some(ffmpeg) = &self.ffmpeg else {
            return Some(raw);
        };
        let out = raw.with_extension("jpg");
        let scale = format!("scale='min({},iw)':-2", cfg.max_width);
        let quality = cfg.quality.to_string();
        let downscale = [
            "-y".as_ref(),
            "-loglevel".as_ref(),
            "error".as_ref(),
            "-i".as_ref(),
            raw.as_os_str(),
            "-vf".as_ref(),
            scale.as_ref(),
            "-q:v".as_ref(),
            quality.as_ref(),
            out.as_os_str(),
        ];
        match run(ffmpeg, &downscale, DOWNSCALE_TIMEOUT) {
            Ok(()) => {
                let _ = fs::remove_file(&raw);
                Some(out)
            }
            Err(reason) => {
                warn!("ffmpeg downscale failed, sending full-size PNG: {reason}");
                Some(raw)
            }
        }
    }

    /// Delete all but the `keep` newest `shot-*` files (Python keeps 10).
    pub fn prune(&self, keep: usize) {
        let Ok(entries) = fs::read_dir(&self.work_dir) else {
            return;
        };
        let mut shots: Vec<_> = entries
            .flatten()
            .filter(|e| e.file_name().as_encoded_bytes().starts_with(b"shot-"))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        shots.sort();
        shots.truncate(shots.len().saturating_sub(keep));
        for (_, old) in shots {
            let _ = fs::remove_file(old);
        }
    }
}

/// A copy of someone's picture where the assistant may read it: it opens files in the work
/// directory only.
pub fn adopt(work_dir: &Path, image: &Path) -> std::io::Result<PathBuf> {
    let mut name = format!("shot-{}", uuid::Uuid::new_v4());
    if let Some(format) = image.extension().and_then(OsStr::to_str) {
        name.push_str(&format!(".{format}"));
    }
    let copy = work_dir.join(name);
    fs::copy(image, &copy)?;
    Ok(copy)
}

/// Run a program to its end, or kill it after `limit`. The error says what went wrong.
fn run(program: &Path, args: &[&OsStr], limit: Duration) -> Result<(), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    if !wait_for(&mut child, limit) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("timed out after {} seconds", limit.as_secs()));
    }
    match child.wait() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(status.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written by a child: see `script` in `tests/common/mod.rs`.
    fn script(dir: &Path, name: &str, body: &str) -> Option<PathBuf> {
        let path = dir.join(name);
        let written = Command::new("sh")
            .args([
                "-c",
                r#"printf '#!/bin/sh\n%s\n' "$2" > "$1" && chmod 755 "$1""#,
                "sh",
            ])
            .arg(&path)
            .arg(body)
            .status();
        assert!(written.unwrap().success());
        Some(path)
    }

    // The output path is the last argument of both programs.
    const WRITE_LAST: &str = r#"echo "$@" >> "$0.args"; for f; do :; done; echo x > "$f""#;

    fn shots(dir: &Path, spectacle: &str, ffmpeg: &str) -> Screenshotter {
        Screenshotter::with_commands(
            ScreenConfig::default(),
            dir,
            script(dir, "spectacle", spectacle),
            script(dir, "ffmpeg", ffmpeg),
        )
    }

    #[test]
    fn grabs_the_active_window_and_keeps_only_the_jpeg() {
        let dir = tempfile::tempdir().unwrap();
        let shot = shots(dir.path(), WRITE_LAST, WRITE_LAST).capture().unwrap();
        assert_eq!(shot.extension().unwrap(), "jpg");
        assert!(shot.exists() && !shot.with_extension("png").exists());
        let png = shot.with_extension("png");
        let args = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!(
            args("spectacle.args").trim(),
            format!("-b -n -a -o {}", png.display())
        );
        let cfg = ScreenConfig::default();
        assert_eq!(
            args("ffmpeg.args").trim(),
            format!(
                "-y -loglevel error -i {} -vf scale='min({},iw)':-2 -q:v {} {}",
                png.display(),
                cfg.max_width,
                cfg.quality,
                shot.display()
            )
        );
    }

    #[test]
    fn a_failed_downscale_keeps_the_png_and_a_failed_grab_is_no_picture() {
        let dir = tempfile::tempdir().unwrap();
        let png = shots(dir.path(), WRITE_LAST, "exit 1").capture().unwrap();
        assert_eq!(png.extension().unwrap(), "png");
        assert!(png.exists());
        // Elsewhere: within the same second the name is the same.
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(shots(dir.path(), "exit 1", WRITE_LAST).capture(), None);
        assert_eq!(shots(dir.path(), "exit 0", WRITE_LAST).capture(), None);
        let missing = Screenshotter::with_commands(ScreenConfig::default(), dir.path(), None, None);
        assert_eq!(missing.capture(), None);
    }

    #[test]
    fn prune_keeps_the_newest_shots_and_nothing_else_is_touched() {
        let dir = tempfile::tempdir().unwrap();
        let now = std::time::SystemTime::now();
        for age in 0..5u64 {
            let file = fs::File::create(dir.path().join(format!("shot-{age}.jpg"))).unwrap();
            file.set_modified(now - Duration::from_secs(age)).unwrap();
        }
        fs::write(dir.path().join("mcp-x.json"), "{}").unwrap();
        Screenshotter::with_commands(ScreenConfig::default(), dir.path(), None, None).prune(2);
        let mut left: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["mcp-x.json", "shot-0.jpg", "shot-1.jpg"]);
    }
}
