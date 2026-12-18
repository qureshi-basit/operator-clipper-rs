//! Opt-in run against a real local model, and optionally a real Whisper engine on a real VOD.
//! Skips unless `CLIPPER_REAL_RANK_CMD` is set, so CI and plain `cargo test` never need a model:
//!
//! ```text
//! CLIPPER_REAL_RANK_CMD="ollama run llama3.2:3b" cargo test --test real_models -- --nocapture
//! ```
//!
//! By default it uses the synthetic video plus an SRT with one hype line (in the quieter
//! window) and one filler line (in the louder one), and checks that the model rates the hype
//! line higher. With `CLIPPER_REAL_VOD=vod.mp4` and `CLIPPER_REAL_SOURCE="--faster-whisper tiny.en"`
//! (or `--whisper-model m.bin`, `--transcript t.srt`) it runs `--top 5 --candidates 20` on that
//! VOD instead, checks the output shape, and prints how many picks loudness alone would drop.

mod common;

use common::{clipper, ffmpeg_available, make_video, stdout_ok};

const SRT: &str = "1\n00:00:06,000 --> 00:00:08,000\n\
                   NO WAY he just hit a 360 no-scope from across the map, chat is going insane\n\n\
                   2\n00:00:21,000 --> 00:00:23,000\n\
                   ok give me a second, I'm just going to adjust my audio settings real quick\n";

/// The number after `"key":` in one JSON clip object, if present.
fn num(clip: &str, key: &str) -> Option<u32> {
    let pat = format!("\"{key}\":");
    let rest = &clip[clip.find(&pat)? + pat.len()..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Runs `detect` with the real ranker; returns stdout and echoes the stderr timing line.
fn detect(args: &[&str]) -> String {
    let out = clipper(args, None);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(stderr.contains("llm: rated "), "{stderr}");
    eprintln!("{}", stderr.trim());
    let json = stdout_ok(out);
    eprintln!("{json}");
    json
}

#[test]
fn real_local_model_ranks_detect_windows() {
    let Ok(rank_cmd) = std::env::var("CLIPPER_REAL_RANK_CMD") else {
        eprintln!("skipping: set CLIPPER_REAL_RANK_CMD (e.g. \"ollama run llama3.2:3b\")");
        return;
    };
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg not on PATH");
        return;
    }

    if let Ok(vod) = std::env::var("CLIPPER_REAL_VOD") {
        let source = std::env::var("CLIPPER_REAL_SOURCE").expect(
            "CLIPPER_REAL_VOD needs CLIPPER_REAL_SOURCE, e.g. \"--faster-whisper tiny.en\"",
        );
        let mut args = vec!["detect", &vod, "--top", "5", "--candidates", "20"];
        args.extend(source.split_whitespace());
        args.extend(["--rank-cmd", &rank_cmd]);
        let json = detect(&args);
        let clips: Vec<&str> = json.split("},{").collect();
        assert!((1..=5).contains(&clips.len()), "{json}");
        for c in &clips {
            assert!(num(c, "llm").is_some_and(|s| s <= 10), "{c}");
            assert!(num(c, "loud_rank").is_some(), "{c}");
        }
        assert!(
            clips.iter().any(|c| !c.contains("\"text\":\"\"")),
            "no window got any transcript text: {json}"
        );
        let promoted = clips
            .iter()
            .filter(|c| num(c, "loud_rank").is_some_and(|r| r > 5))
            .count();
        eprintln!("picks outside the loudness top 5: {promoted}");
        return;
    }

    let dir = std::env::temp_dir().join(format!("clipper-real-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let video = make_video(&dir);
    let srt = dir.join("t.srt");
    std::fs::write(&srt, SRT).unwrap();
    let json = detect(&[
        "detect",
        video.to_str().unwrap(),
        "--window",
        "5",
        "--top",
        "2",
        "--transcript",
        srt.to_str().unwrap(),
        "--rank-cmd",
        &rank_cmd,
    ]);
    let clips: Vec<&str> = json.split("},{").collect();
    assert_eq!(clips.len(), 2, "{json}");
    let score = |needle: &str| {
        let c = clips.iter().find(|c| c.contains(needle)).expect(needle);
        num(c, "llm").expect("llm score")
    };
    assert!(score("no-scope") > score("audio settings"), "{json}");
    // The model's top pick is the window loudness ranked second.
    assert_eq!(num(clips[0], "loud_rank"), Some(2), "{json}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn num_reads_a_json_field() {
    let c = r#"{"start":6,"end":11,"score":3.1,"text":"x","llm":9,"loud_rank":12"#;
    assert_eq!(num(c, "llm"), Some(9));
    assert_eq!(num(c, "loud_rank"), Some(12));
    assert_eq!(num(c, "missing"), None);
}
