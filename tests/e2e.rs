//! End-to-end: runs the built `clipper` binary with real ffmpeg on a synthetic video, with a
//! stand-in LLM and stand-in `whisper-cli` / `whisper-ctranslate2`. Skips (with a message) when ffmpeg is missing.

mod common;

use common::{clipper, ffmpeg_available, make_video, stdout_ok};
use std::process::Command;

const SRT: &str = "1\n00:00:06,000 --> 00:00:08,000\nno way, that's insane\n\n\
                   2\n00:00:21,000 --> 00:00:23,000\nok moving on\n";

/// Prompt on stdin; the window that mentions "insane" is the highlight.
const RANK_SH: &str = "if grep -q insane; then echo 'SCORE: 9'; else echo 'SCORE: 2'; fi\n";

/// One test, so no other thread forks while the stub `whisper-cli` is being written: a fork
/// that inherits the open write handle makes exec fail with ETXTBSY.
#[test]
fn detect_rank_and_cut_end_to_end() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg not on PATH");
        return;
    }
    let dir = std::env::temp_dir().join(format!("clipper-e2e-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let video = make_video(&dir);
    let video = video.to_str().unwrap();
    let srt = dir.join("t.srt");
    std::fs::write(&srt, SRT).unwrap();
    let rank = dir.join("rank.sh");
    std::fs::write(&rank, RANK_SH).unwrap();
    let rank_cmd = format!("sh {}", rank.display());

    // Loudness alone: the 20-25 s burst beats the 5-10 s one.
    let plain = stdout_ok(clipper(
        &["detect", video, "--window", "5", "--top", "2"],
        None,
    ));
    let clips: Vec<&str> = plain.split("},{").collect();
    assert_eq!(clips.len(), 2, "{plain}");
    assert!(clips[0].contains("\"start\":2"), "{plain}");
    assert!(!plain.contains("\"text\""), "{plain}");

    // With the transcript and the stand-in LLM, the quieter but funnier window moves to the top.
    let srt_args = [
        "detect",
        video,
        "--window",
        "5",
        "--top",
        "2",
        "--transcript",
        srt.to_str().unwrap(),
        "--rank-cmd",
        &rank_cmd,
    ];
    let out = clipper(&srt_args, None);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(stderr.contains("llm: rated 2 windows in "), "{stderr}");
    let ranked = stdout_ok(out);
    let clips: Vec<&str> = ranked.split("},{").collect();
    assert_eq!(clips.len(), 2, "{ranked}");
    // loud_rank records that the LLM pulled the top pick up from second place on loudness.
    assert!(
        clips[0].contains("\"text\":\"no way, that's insane\",\"llm\":9,\"loud_rank\":2"),
        "{ranked}"
    );
    assert!(
        clips[1].contains("\"text\":\"ok moving on\",\"llm\":2,\"loud_rank\":1"),
        "{ranked}"
    );

    // --candidates: the LLM rates 2 windows but only 1 is kept, so the quieter window that
    // plain --top 1 would drop is the one that comes out.
    let mut pool_args = srt_args.to_vec();
    pool_args[5] = "1";
    pool_args.extend(["--candidates", "2"]);
    let pooled = stdout_ok(clipper(&pool_args, None));
    assert_eq!(pooled, format!("{}}}]", clips[0]), "{ranked}");

    // --whisper-model: a stand-in whisper-cli checks it got the extracted WAV (`-f`, $4) and
    // writes the same SRT to `-of` ($7) + ".srt", so the output must match the --transcript run.
    let stub = dir.join("bin/whisper-cli");
    let script = format!(
        "#!/bin/sh\ntest -s \"$4\" || {{ echo 'no wav' >&2; exit 3; }}\ncp '{}' \"$7.srt\"\n",
        srt.display()
    );
    std::fs::write(&stub, script).unwrap();
    assert!(Command::new("chmod")
        .arg("+x")
        .arg(&stub)
        .status()
        .unwrap()
        .success());
    let model = dir.join("model.bin");
    std::fs::write(&model, b"").unwrap();
    let path = format!(
        "{}:{}",
        dir.join("bin").display(),
        std::env::var("PATH").unwrap()
    );
    let whisper_args = [
        "detect",
        video,
        "--window",
        "5",
        "--top",
        "2",
        "--whisper-model",
        model.to_str().unwrap(),
        "--rank-cmd",
        &rank_cmd,
    ];
    assert_eq!(stdout_ok(clipper(&whisper_args, Some(&path))), ranked);

    // --faster-whisper: the stand-in whisper-ctranslate2 gets the WAV as $1 and writes
    // <wav stem>.srt into --output_dir ($7), like the real CLI.
    let stub = dir.join("bin/whisper-ctranslate2");
    let script = format!(
        "#!/bin/sh\ntest -s \"$1\" || {{ echo 'no wav' >&2; exit 3; }}\n\
         cp '{}' \"$7/$(basename \"$1\" .wav).srt\"\n",
        srt.display()
    );
    std::fs::write(&stub, script).unwrap();
    assert!(Command::new("chmod")
        .arg("+x")
        .arg(&stub)
        .status()
        .unwrap()
        .success());
    // --save-transcript keeps the engine's SRT, and feeding it back with --transcript (no
    // engine on PATH this time) gives the same ranking: transcribe once, re-rank many times.
    let saved = dir.join("saved.srt");
    let faster_args = [
        "detect",
        video,
        "--window",
        "5",
        "--top",
        "2",
        "--save-transcript",
        saved.to_str().unwrap(),
        "--faster-whisper",
        "tiny.en",
        "--rank-cmd",
        &rank_cmd,
    ];
    assert_eq!(stdout_ok(clipper(&faster_args, Some(&path))), ranked);
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), SRT);
    let mut reuse_args = srt_args.to_vec();
    reuse_args[7] = saved.to_str().unwrap();
    assert_eq!(stdout_ok(clipper(&reuse_args, None)), ranked);

    // cut: the clip comes out as 1080x1920.
    let out = dir.join("clip.mp4");
    stdout_ok(clipper(
        &["cut", video, "6", "9", out.to_str().unwrap()],
        None,
    ));
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
        .args(["stream=width,height", "-of", "csv=p=0"])
        .arg(&out)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "1080,1920");

    std::fs::remove_dir_all(&dir).unwrap();
}
