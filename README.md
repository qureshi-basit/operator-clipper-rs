# operator-clipper-rs

[![CI](https://github.com/qureshi-basit/operator-clipper-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/qureshi-basit/operator-clipper-rs/actions/workflows/ci.yml)

A Rust remake of Operator Clipper: an AI stream clipper that finds highlights in a VOD or
stream and posts them as Shorts/Reels. Today it has **no AI**. It finds the loudest moments
and cuts vertical clips.

## What works today

- `clipper detect <video> [--window SECS] [--top N] [--transcript FILE.srt]` (defaults: 30 s windows, top 5)
  runs `ffmpeg -af ebur128=framelog=info`, parses momentary loudness (M) from the log,
  keeps the loudest value per second and scores every window as
  *mean loudness − median loudness of the whole video* (LU). It prints the top N
  non-overlapping windows as JSON:
  `[{"start":120,"end":150,"score":11.42}, ...]` (seconds).
- `--transcript FILE.srt` attaches the spoken text to each window:
  `{"start":120,"end":150,"score":11.42,"text":"no way, that's insane"}`. Every SRT cue
  that overlaps the window counts. The SRT can come from whisper.cpp
  (`whisper-cli -m model.bin -f audio.wav -osrt`) or any tool that writes SubRip. Clipper
  does not run Whisper itself yet. A malformed cue stops it with an error that names the
  cue number.
- `--rank-cmd CMD` (needs `--transcript`) asks a local LLM to rate each window from 0 to 10
  and orders the output by that rating. Ties keep their loudness order:
  `{"start":120,"end":150,"score":11.42,"text":"…","llm":9}`. `CMD` is run once per window
  with the prompt on stdin and must print a reply containing `SCORE: N`, for example
  `--rank-cmd "ollama run llama3.2"`. It is split on whitespace and run without a shell,
  so arguments cannot contain spaces. A reply with no 0-10 score stops the run with an
  error naming the window.
- `clipper cut <video> <start_secs> <end_secs> <out.mp4>` cuts that range, center-crops
  to 9:16 (keeps the full width if the source is already narrower), scales to 1080x1920
  and encodes H.264/AAC.
- Unit tests cover ebur128 log parsing, per-second bucketing, window scoring/selection,
  JSON output (including string escaping), SRT parsing/slicing, the ffmpeg cut
  arguments, and LLM prompt building, reply parsing and ranking (with a fake model, plus a
  stdin round trip through `cat`). Both ffmpeg commands were checked by hand with ffmpeg on
  a synthetic test video. The `--transcript` and `--rank-cmd` paths are unit-tested only.
  They have not been run against real whisper.cpp output or a real local model yet.

Needs `ffmpeg` on `PATH`. Loudness is a crude proxy: crowd noise, music or one loud
sound effect all count as highlights. Only times in plain seconds are accepted.

## Scope

Take a long VOD or live stream, find the parts worth clipping, turn them into captioned
vertical clips and post them.

## Architecture

- `src/main.rs`, std only. The pure functions (`parse_ebur128`, `per_second`, `top_windows`,
  `to_json`, `cut_args`) are what the tests cover. `detect` and `cut` only run ffmpeg
  through `std::process::Command` and wire those functions together.
- `src/transcript.rs`: `parse_srt` (SubRip → `Segment { start, end, text }`) and `text_in`
  (the text overlapping a time range).
- `src/rank.rs`: the `Llm` trait, `CommandLlm` (any local command, prompt on stdin), the pure
  `prompt` and `parse_score` functions, and `rank`, which scores the clips and re-sorts them.
- Binary name: `clipper` (`cargo run -- detect vod.mp4`).

## Milestones

- **M1 — loudness detection + 9:16 cut via ffmpeg (done; built and tested in CI)**
- M2 — transcript (whisper.cpp / faster-whisper) and LLM ranking of candidate windows
  (in progress: SRT transcript import, per-window text and LLM ranking through a local
  command done; running Whisper from clipper and a validated real-model run still to do)
- M3 — burned-in captions (ASS subtitles via ffmpeg), face-aware crop
- M4 — auto-posting to YouTube Shorts (Data API) and Instagram Reels (Graph API)
- M5 — stream ingest: yt-dlp for VODs, live Twitch/YouTube capture with rolling detection
