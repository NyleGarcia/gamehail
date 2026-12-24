//! Voices on disk (`src/gamehail/voices.py`, `kokoro.py`). Listing only: downloading stays
//! with the Python settings window and `gamehail get-kokoro`.

use std::path::{Path, PathBuf};

/// The suffix of a Kokoro voice marker file: `af_heart.kokoro`. The file's stem is the
/// voice name; the model and voice data are in `kokoro/` beside it.
pub const KOKORO_SUFFIX: &str = "kokoro";

/// Kokoro's output rate.
pub const KOKORO_SAMPLE_RATE: u32 = 24_000;

/// piper's rate when a voice does not say.
const PIPER_SAMPLE_RATE: u32 = 22_050;

/// Whether a configured voice path is a Kokoro voice (by suffix, the file need not exist).
pub fn is_kokoro(voice: &Path) -> bool {
    voice.extension().is_some_and(|e| e == KOKORO_SUFFIX)
}

/// A piper voice's description file: `<voice>.onnx.json`.
pub(crate) fn sidecar(model: &Path) -> PathBuf {
    let mut name = model.as_os_str().to_owned();
    name.push(".json");
    name.into()
}

/// Every usable voice in `dir`: `*.kokoro` sorted, then each piper `*.onnx` that has its
/// `.onnx.json` sidecar, sorted.
pub fn installed(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let (mut kokoro, mut piper) = (Vec::new(), Vec::new());
    for path in entries.flatten().map(|entry| entry.path()) {
        if is_kokoro(&path) {
            kokoro.push(path);
        } else if path.extension().is_some_and(|e| e == "onnx") && sidecar(&path).is_file() {
            piper.push(path);
        }
    }
    kokoro.sort();
    piper.sort();
    kokoro.append(&mut piper);
    kokoro
}

/// A piper voice's sample rate from its sidecar (`audio.sample_rate`); 22050 when the
/// sidecar is missing or unreadable.
pub fn piper_sample_rate(model: &Path) -> u32 {
    let path = sidecar(model);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return PIPER_SAMPLE_RATE;
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|json| json["audio"]["sample_rate"].as_u64())
        .and_then(|rate| u32::try_from(rate).ok())
        .unwrap_or_else(|| {
            log::warn!("could not read the sample rate from {}", path.display());
            PIPER_SAMPLE_RATE
        })
}

/// `kokoro-v1.0.int8.onnx` or `kokoro-v1.0.onnx` under `<voices dir>/kokoro/`, for
/// `tts.kokoro_model` = `int8` | `full`.
pub fn kokoro_model_path(voices_dir: &Path, precision: &str) -> PathBuf {
    let name = if precision == "full" {
        "kokoro-v1.0.onnx"
    } else {
        "kokoro-v1.0.int8.onnx"
    };
    voices_dir.join("kokoro").join(name)
}

/// `<voices dir>/kokoro/voices-v1.0.bin`: an uncompressed `.npz`, one `(510, 1, 256)` f32
/// array per voice name.
pub fn kokoro_voices_path(voices_dir: &Path) -> PathBuf {
    voices_dir.join("kokoro").join("voices-v1.0.bin")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kokoro_voices_are_listed_before_piper_voices() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "joe.onnx",
            "af_heart.kokoro",
            "no-sidecar.onnx",
            "notes.txt",
        ] {
            std::fs::write(dir.path().join(name), "x").unwrap();
        }
        std::fs::write(
            dir.path().join("joe.onnx.json"),
            r#"{"audio": {"sample_rate": 16000}}"#,
        )
        .unwrap();
        let names: Vec<_> = installed(dir.path())
            .iter()
            .map(|v| v.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["af_heart.kokoro", "joe.onnx"]);
        assert_eq!(piper_sample_rate(&dir.path().join("joe.onnx")), 16_000);
        assert_eq!(piper_sample_rate(&dir.path().join("gone.onnx")), 22_050);
        assert!(installed(&dir.path().join("nowhere")).is_empty());
    }
}
