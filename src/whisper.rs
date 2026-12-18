//! Makes the transcript when no SRT file is given: ffmpeg extracts the audio, a Whisper CLI
//! (whisper.cpp or faster-whisper) writes SubRip, and the result feeds the same `parse_srt`
//! path as `--transcript`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Which Whisper implementation writes the SRT.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Engine {
    /// whisper.cpp's `whisper-cli` (called `main` before 1.7.4); the model is a ggml file.
    Cpp,
    /// faster-whisper through the `whisper-ctranslate2` CLI; the model is a name such as
    /// `tiny.en` (downloaded on first use) or a local CTranslate2 model directory.
    Faster,
}

impl Engine {
    pub fn bin(self) -> &'static str {
        match self {
            Engine::Cpp => "whisper-cli",
            Engine::Faster => "whisper-ctranslate2",
        }
    }

    /// The engine's args for transcribing `wav` into `dir`, and the SRT path it will write.
    pub fn args(self, model: &str, wav: &Path, dir: &Path) -> (Vec<String>, PathBuf) {
        match self {
            Engine::Cpp => {
                let base = dir.join("transcript");
                (whisper_args(model, wav, &base), base.with_extension("srt"))
            }
            Engine::Faster => {
                let args = vec![
                    wav.to_string_lossy().into_owned(),
                    "--model".into(),
                    model.into(),
                    "--output_format".into(),
                    "srt".into(),
                    "--output_dir".into(),
                    dir.to_string_lossy().into_owned(),
                ];
                // Like openai-whisper's CLI, it names the output after the input file.
                let stem = wav.file_stem().unwrap_or_default();
                (args, dir.join(stem).with_extension("srt"))
            }
        }
    }
}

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

/// Runs `cmd` (the engine's CLI, or a stand-in in tests) on `wav` and returns the SRT it
/// wrote into `dir`.
fn run_whisper(
    mut cmd: Command,
    engine: Engine,
    model: &str,
    wav: &Path,
    dir: &Path,
) -> Result<String, String> {
    let bin = engine.bin();
    let (args, srt) = engine.args(model, wav, dir);
    let out = cmd
        .args(args)
        .output()
        .map_err(|e| format!("could not run {bin}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{bin} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    std::fs::read_to_string(&srt).map_err(|e| format!("{bin} wrote no {}: {e}", srt.display()))
}

/// Transcribes `video` with `engine` and `model` and returns SubRip text.
pub fn transcribe(video: &str, engine: Engine, model: &str) -> Result<String, String> {
    // Check a whisper.cpp model up front: whisper-cli's own error for a bad path is easy to
    // miss. faster-whisper models are usually names, so those are left to the engine.
    if engine == Engine::Cpp && !Path::new(model).is_file() {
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
        run_whisper(Command::new(engine.bin()), engine, model, &wav, &dir)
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

    /// `sh -c SCRIPT sh <whisper args>`: the whisper args become `$1..$7`. For whisper.cpp `$7`
    /// is `-of`'s value; for faster-whisper `$1` is the WAV and `$7` the output dir.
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
        let (cpp, srt) = Engine::Cpp.args("m.bin", Path::new("/t/a.wav"), Path::new("/t"));
        assert_eq!(cpp[6], "/t/transcript");
        assert_eq!(srt, PathBuf::from("/t/transcript.srt"));
        let (fw, srt) = Engine::Faster.args("tiny.en", Path::new("/t/a.wav"), Path::new("/t"));
        assert_eq!(
            fw,
            [
                "/t/a.wav",
                "--model",
                "tiny.en",
                "--output_format",
                "srt",
                "--output_dir",
                "/t"
            ]
        );
        assert_eq!(srt, PathBuf::from("/t/a.srt"));
    }

    #[test]
    fn reads_the_srt_whisper_wrote() {
        let dir = test_dir("ok");
        let cmd = fake_whisper(r#"printf '1\n00:00:01,000 --> 00:00:02,000\nhello\n' > "$7.srt""#);
        let srt = run_whisper(cmd, Engine::Cpp, "m.bin", Path::new("a.wav"), &dir).unwrap();
        let segs = crate::transcript::parse_srt(&srt).unwrap();
        assert_eq!(crate::transcript::text_in(&segs, 0.0, 5.0), "hello");
        // faster-whisper writes <wav stem>.srt into --output_dir ($7).
        let cmd = fake_whisper(r#"printf '1\n00:00:01,000 --> 00:00:02,000\nhi\n' > "$7/a.srt""#);
        let srt = run_whisper(cmd, Engine::Faster, "tiny", Path::new("a.wav"), &dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(srt.ends_with("hi\n"), "{srt}");
    }

    #[test]
    fn whisper_errors_are_reported() {
        let dir = test_dir("err");
        let failed = run_whisper(
            fake_whisper("echo boom >&2; exit 1"),
            Engine::Cpp,
            "m",
            Path::new("a"),
            &dir,
        );
        assert!(failed.unwrap_err().contains("boom"));
        let silent = run_whisper(
            fake_whisper("exit 0"),
            Engine::Faster,
            "m",
            Path::new("a"),
            &dir,
        );
        assert!(silent.unwrap_err().contains("wrote no"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(transcribe("in.mp4", Engine::Cpp, "/no/such/model.bin")
            .unwrap_err()
            .contains("model not found"));
    }
}
