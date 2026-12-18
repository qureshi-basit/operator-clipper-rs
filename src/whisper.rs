//! Makes the transcript with whisper.cpp when no SRT file is given: ffmpeg extracts the
//! audio, `whisper-cli` writes SubRip, and the result feeds the same `parse_srt` path as
//! `--transcript`.

use std::path::Path;
use std::process::Command;

/// The whisper.cpp CLI (called `main` in releases before 1.7.4).
pub const WHISPER_BIN: &str = "whisper-cli";

/// ffmpeg args that write the audio track as 16 kHz mono 16-bit WAV, the input whisper.cpp
/// expects.
pub fn extract_args(video: &str, wav: &Path) -> Vec<String> {
    let wav = wav.to_string_lossy();
    [
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-i",
        video,
        "-vn",
        "-ac",
        "1",
        "-ar",
        "16000",
        "-c:a",
        "pcm_s16le",
        &wav,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// whisper-cli args. `-of` sets the output path *without* extension; whisper-cli appends
/// `.srt` itself (and without `-of` it would write `audio.wav.srt`).
pub fn whisper_args(model: &str, wav: &Path, out_base: &Path) -> Vec<String> {
    vec![
        "-m".into(),
        model.into(),
        "-f".into(),
        wav.to_string_lossy().into_owned(),
        "-osrt".into(),
        "-of".into(),
        out_base.to_string_lossy().into_owned(),
    ]
}

/// Runs `cmd` (whisper-cli, or a stand-in in tests) on `wav` and returns the SRT it wrote
/// into `dir`.
fn run_whisper(mut cmd: Command, model: &str, wav: &Path, dir: &Path) -> Result<String, String> {
    let base = dir.join("transcript");
    let out = cmd
        .args(whisper_args(model, wav, &base))
        .output()
        .map_err(|e| format!("could not run {WHISPER_BIN}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{WHISPER_BIN} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let srt = base.with_extension("srt");
    std::fs::read_to_string(&srt)
        .map_err(|e| format!("{WHISPER_BIN} wrote no {}: {e}", srt.display()))
}

/// Transcribes `video` with the whisper.cpp model at `model` and returns SubRip text.
pub fn transcribe(video: &str, model: &str) -> Result<String, String> {
    // Check the model up front: whisper-cli's own error for a bad path is easy to miss.
    if !Path::new(model).is_file() {
        return Err(format!("whisper model not found: {model}"));
    }
    let dir = std::env::temp_dir().join(format!("clipper-{}", std::process::id()));
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let result = (|| {
        let wav = dir.join("audio.wav");
        let out = crate::ffmpeg(&extract_args(video, &wav))?;
        if !out.status.success() {
            return Err(format!(
                "ffmpeg audio extraction failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        run_whisper(Command::new(WHISPER_BIN), model, &wav, &dir)
    })();
    // Best effort: a leftover temp WAV is not worth failing a finished transcription over.
    let _ = std::fs::remove_dir_all(&dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp dir unique to one test, so parallel tests do not share files.
    fn test_dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("clipper-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// `sh -c SCRIPT sh <whisper args>`: the whisper args become `$1..$7`, so `$7` is `-of`'s value.
    fn fake_whisper(script: &str) -> Command {
        let mut c = Command::new("sh");
        c.args(["-c", script, "sh"]);
        c
    }

    #[test]
    fn builds_ffmpeg_and_whisper_args() {
        let a = extract_args("in.mp4", Path::new("/t/a.wav"));
        assert_eq!(&a[4..6], &["-i", "in.mp4"]);
        assert_eq!(&a[7..11], &["-ac", "1", "-ar", "16000"]);
        assert_eq!(a.last().unwrap(), "/t/a.wav");
        let w = whisper_args("m.bin", Path::new("/t/a.wav"), Path::new("/t/out"));
        assert_eq!(
            w,
            ["-m", "m.bin", "-f", "/t/a.wav", "-osrt", "-of", "/t/out"]
        );
    }

    #[test]
    fn reads_the_srt_whisper_wrote() {
        let dir = test_dir("ok");
        let cmd = fake_whisper(r#"printf '1\n00:00:01,000 --> 00:00:02,000\nhello\n' > "$7.srt""#);
        let srt = run_whisper(cmd, "m.bin", Path::new("a.wav"), &dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let segs = crate::transcript::parse_srt(&srt).unwrap();
        assert_eq!(crate::transcript::text_in(&segs, 0.0, 5.0), "hello");
    }

    #[test]
    fn whisper_errors_are_reported() {
        let dir = test_dir("err");
        let failed = run_whisper(
            fake_whisper("echo boom >&2; exit 1"),
            "m",
            Path::new("a"),
            &dir,
        );
        assert!(failed.unwrap_err().contains("boom"));
        let silent = run_whisper(fake_whisper("exit 0"), "m", Path::new("a"), &dir);
        assert!(silent.unwrap_err().contains("wrote no"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(transcribe("in.mp4", "/no/such/model.bin")
            .unwrap_err()
            .contains("model not found"));
    }
}
