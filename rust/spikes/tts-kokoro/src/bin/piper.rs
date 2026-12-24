//! Spike: a piper voice (.onnx + .onnx.json) through `ort` with espeak-ng phonemes, i.e. the
//! fallback voice without the `piper` executable.
//!
//! ```text
//! piper <voice.onnx> <out.wav> <text>
//! ```

use std::{collections::HashMap, env, fs, path::PathBuf};

use ort::{session::Session, value::Tensor};
use spike_common::{rss_mib, timed, write_wav};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let model = PathBuf::from(&args[0]);
    let sidecar: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(format!("{}.json", model.display())).expect("sidecar"),
    )
    .expect("json");
    let rate = sidecar["audio"]["sample_rate"].as_u64().expect("rate") as u32;
    let voice = sidecar["espeak"]["voice"].as_str().expect("espeak voice");
    let ids: HashMap<char, Vec<i64>> = sidecar["phoneme_id_map"]
        .as_object()
        .expect("map")
        .iter()
        .filter_map(|(k, v)| {
            let c = k.chars().next()?;
            Some((c, v.as_array()?.iter().filter_map(serde_json::Value::as_i64).collect()))
        })
        .collect();
    let inference = &sidecar["inference"];
    let scales = vec![
        inference["noise_scale"].as_f64().unwrap_or(0.667) as f32,
        inference["length_scale"].as_f64().unwrap_or(1.0) as f32,
        inference["noise_w"].as_f64().unwrap_or(0.8) as f32,
    ];

    let (mut session, load_s, _) = timed(|| {
        let environment = ort::init().build().expect("env");
        Session::builder(&environment)
            .expect("builder")
            .with_intra_threads(4)
            .expect("intra")
            .with_intra_op_spinning(false)
            .expect("spin")
            .commit_from_file(&model)
            .expect("load")
    });

    for pass in 0..2 {
        let ((pcm, phonemes), wall, cpu) = timed(|| {
            let phonemes = espeak_rs::text_to_phonemes(&args[2], voice, None).expect("espeak").join(" ");
            // piper: ^ then each phoneme followed by the pad id, then $.
            let pad = ids[&'_'].clone();
            let mut seq: Vec<i64> = ids[&'^'].clone();
            seq.extend(&pad);
            for c in phonemes.chars() {
                if let Some(id) = ids.get(&c) {
                    seq.extend(id);
                    seq.extend(&pad);
                }
            }
            seq.extend(&ids[&'$']);
            let n = seq.len();
            let outputs = session
                .run(ort::inputs![
                    "input" => Tensor::from_array(([1usize, n], seq)).expect("input"),
                    "input_lengths" => Tensor::from_array(([1usize], vec![n as i64])).expect("len"),
                    "scales" => Tensor::from_array(([3usize], scales.clone())).expect("scales"),
                ])
                .expect("run");
            let (_, audio) = outputs["output"].try_extract_tensor::<f32>().expect("audio");
            let pcm: Vec<i16> = audio.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16).collect();
            (pcm, phonemes)
        });
        let (_, hwm) = rss_mib();
        println!(
            "{{\"event\":\"piper\",\"pass\":{pass},\"load_s\":{load_s:.3},\"audio_s\":{:.2},\"wall_s\":{wall:.3},\"cpu_s\":{cpu:.2},\"hwm_mib\":{hwm:.0},\"rate\":{rate},\"phonemes\":{phonemes:?}}}",
            pcm.len() as f64 / f64::from(rate)
        );
        if pass == 1 {
            write_wav(&PathBuf::from(&args[1]), &pcm, rate);
        }
    }
}
