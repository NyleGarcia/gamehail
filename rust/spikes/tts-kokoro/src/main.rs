//! Spike: Kokoro v1.0 int8 through the `ort` crate, CPU only, with the model and voices
//! the Python daemon already downloaded.
//!
//! ```text
//! tts-kokoro <kokoro dir> <vocab.json> <phonemes.json> <voice> <out dir> [--threads N]
//! ```
//!
//! `phonemes.json` is what kokoro-onnx (espeak-ng via phonemizer) produced for each test
//! sentence; the spike reports whether its own G2P gives the same string, then synthesises
//! from its own phonemes and writes wavs for a listening check (never played here).

use std::{collections::HashMap, env, fs, io::Read, path::{Path, PathBuf}};

use ort::{session::Session, value::Tensor};
use spike_common::{rss_mib, timed, write_wav};

/// One voice's style table from the `.npz`: 510 rows of 256 floats, row n-1 for n tokens.
fn load_voice(npz: &Path, voice: &str) -> Vec<f32> {
    let mut archive = zip::ZipArchive::new(fs::File::open(npz).expect("open voices")).expect("zip");
    let mut entry = archive.by_name(&format!("{voice}.npy")).expect("voice in npz");
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes).expect("read npy");
    // .npy v1: magic(6) version(2) header_len(u16 le) header, then raw little-endian data.
    assert_eq!(&bytes[..6], b"\x93NUMPY");
    let header_len = u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
    let header = String::from_utf8_lossy(&bytes[10..10 + header_len]).into_owned();
    assert!(header.contains("<f4") && header.contains("(510, 1, 256)"), "unexpected npy header: {header}");
    bytes[10 + header_len..]
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

/// phonemizer's default punctuation marks.
#[cfg(feature = "espeak")]
const MARKS: &str = ";:,.!?¡¿—…\"«»“”";

/// espeak-ng drops punctuation from its phoneme output. phonemizer's
/// `preserve_punctuation=True` cuts the text at each run of marks, phonemizes the pieces and
/// puts the marks back; this does the same, so Kokoro still gets its commas and full stops.
#[cfg(feature = "espeak")]
fn phonemize(text: &str, lang: &str) -> String {
    let mut out = String::new();
    let mut piece = String::new();
    let mut flush = |piece: &mut String, out: &mut String| {
        if !piece.trim().is_empty() {
            let ph = espeak_rs::text_to_phonemes(piece.trim(), lang, None).expect("espeak").join(" ");
            out.push_str(&ph.split_whitespace().collect::<Vec<_>>().join(" "));
        }
        piece.clear();
    };
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        // A mark between two digits is part of a number ("7,029", "1.5"), not punctuation.
        let in_number = i > 0
            && i + 1 < chars.len()
            && chars[i - 1].is_ascii_digit()
            && chars[i + 1].is_ascii_digit();
        if MARKS.contains(chars[i]) && !in_number {
            flush(&mut piece, &mut out);
            while i < chars.len() && (MARKS.contains(chars[i]) || chars[i].is_whitespace()) {
                if !(chars[i].is_whitespace() && out.ends_with(' ')) {
                    out.push(if chars[i].is_whitespace() { ' ' } else { chars[i] });
                }
                i += 1;
            }
        } else {
            piece.push(chars[i]);
            i += 1;
        }
    }
    flush(&mut piece, &mut out);
    out.trim().to_owned()
}

#[cfg(all(feature = "misaki", not(feature = "espeak")))]
fn phonemize(text: &str, _lang: &str) -> String {
    let g2p = misaki_rs::G2P::new(misaki_rs::Language::EnglishUS);
    g2p.g2p(text).map(|(p, _)| p).unwrap_or_default()
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let dir = PathBuf::from(&args[0]);
    let vocab: HashMap<String, i64> =
        serde_json::from_str(&fs::read_to_string(&args[1]).expect("vocab")).expect("vocab json");
    let expected: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&args[2]).expect("phonemes")).expect("json");
    let voice = &args[3];
    let out = PathBuf::from(&args[4]);
    let threads: usize = args.iter().position(|a| a == "--threads").map_or(4, |i| args[i + 1].parse().unwrap());
    let lang = if voice.starts_with('b') { "en-gb" } else { "en-us" };
    // espeak-ng has no voice *named* en-gb: British English is the voice file `en`
    // (language en-gb). phonemizer resolves that through espeak_ListVoices.
    let espeak_voice = if lang == "en-gb" { "en" } else { lang };
    fs::create_dir_all(&out).expect("out dir");

    let (mut session, load_s, load_cpu) = timed(|| {
        let environment = ort::init().build().expect("ort env");
        Session::builder(&environment)
            .expect("builder")
            .with_intra_threads(threads)
            .expect("intra")
            .with_inter_threads(1)
            .expect("inter")
            .with_intra_op_spinning(false)
            .expect("spinning")
            .commit_from_file(dir.join("kokoro-v1.0.int8.onnx"))
            .expect("load model")
    });
    let style_table = load_voice(&dir.join("voices-v1.0.bin"), voice);
    let (rss, _) = rss_mib();
    println!("{{\"event\":\"load\",\"threads\":{threads},\"load_s\":{load_s:.3},\"load_cpu_s\":{load_cpu:.2},\"rss_mib\":{rss:.0}}}");

    let sentences: Vec<String> = expected.as_object().expect("object").keys().cloned().collect();
    for pass in 0..2 {
        for (i, sentence) in sentences.iter().enumerate() {
            let (phonemes, g2p_s, _) = timed(|| {
                let raw = phonemize(sentence, espeak_voice);
                raw.chars().filter(|c| vocab.contains_key(&c.to_string())).collect::<String>().trim().to_owned()
            });
            let want = expected[sentence][lang].as_str().unwrap_or("");
            let mut tokens: Vec<i64> = vec![0];
            tokens.extend(phonemes.chars().filter_map(|c| vocab.get(&c.to_string()).copied()));
            tokens.push(0);
            let n = tokens.len() - 2;
            let row = n.min(510) - 1;
            let style = style_table[row * 256..(row + 1) * 256].to_vec();
            let (audio, wall, cpu) = timed(|| {
                let outputs = session
                    .run(ort::inputs![
                        "tokens" => Tensor::from_array(([1usize, tokens.len()], tokens.clone())).expect("tokens"),
                        "style" => Tensor::from_array(([1usize, 256], style.clone())).expect("style"),
                        "speed" => Tensor::from_array(([1usize], vec![1.0f32])).expect("speed"),
                    ])
                    .expect("run");
                let (_, data) = outputs["audio"].try_extract_tensor::<f32>().expect("audio");
                data.to_vec()
            });
            let pcm: Vec<i16> = audio.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16).collect();
            if pass == 1 {
                write_wav(&out.join(format!("{voice}-{i}.wav")), &pcm, 24000);
            }
            let (rss, hwm) = rss_mib();
            println!(
                "{{\"event\":\"synth\",\"pass\":{pass},\"wav\":\"{voice}-{i}\",\"audio_s\":{:.2},\"g2p_s\":{g2p_s:.4},\"wall_s\":{wall:.3},\"cpu_s\":{cpu:.2},\"rss_mib\":{rss:.0},\"hwm_mib\":{hwm:.0},\"vram_mib\":0,\"g2p_matches_python\":{},\"text\":{:?}}}",
                pcm.len() as f64 / 24000.0,
                phonemes == want,
                if phonemes == want { String::new() } else { format!("rust: {phonemes} | python: {want}") }
            );
        }
    }
}
