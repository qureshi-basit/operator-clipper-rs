# operator-clipper-rs

[![CI](https://github.com/qureshi-basit/operator-clipper-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/qureshi-basit/operator-clipper-rs/actions/workflows/ci.yml)

A Rust remake of Operator Clipper: an AI stream clipper that finds highlights in a VOD or
stream and posts them as Shorts/Reels. Today it has **no AI**. It finds the loudest moments
and cuts vertical clips.

## What works today

- `clipper detect <video> [--window SECS] [--top N] [--transcript FILE.srt | --whisper-model MODEL.bin | --faster-whisper MODEL [--save-transcript FILE.srt]] [--rank-cmd CMD [--candidates K] [--rank-timeout SECS]]` (defaults: 30 s windows, top 5)
  runs `ffmpeg -af ebur128=framelog=info`, parses momentary loudness (M) from the log,
  keeps the loudest value per second and scores every window as
  *mean loudness − median loudness of the whole video* (LU). It prints the top N
  non-overlapping windows as JSON:
  `[{"start":120,"end":150,"score":11.42}, ...]` (seconds).
- `--transcript FILE.srt` attaches the spoken text to each window:
  `{"start":120,"end":150,"score":11.42,"text":"no way, that's insane"}`. Every SRT cue
  that overlaps the window counts. The SRT can come from whisper.cpp
  (`whisper-cli -m model.bin -f audio.wav -osrt`) or any tool that writes SubRip. A
  malformed cue stops it with an error that names the cue number.
- `--whisper-model MODEL.bin` (instead of `--transcript`) makes the transcript itself:
  ffmpeg writes the audio as 16 kHz mono WAV to a temp dir, then
  `whisper-cli -m MODEL.bin -f audio.wav -osrt -of <tmp>/transcript` runs and its SRT
  goes through the same parser. Needs whisper.cpp's `whisper-cli` on `PATH`. The temp dir
  is deleted afterwards.
- `--faster-whisper MODEL` does the same with faster-whisper through the
  [`whisper-ctranslate2`](https://github.com/Softcatala/whisper-ctranslate2) CLI:
  `whisper-ctranslate2 audio.wav --model MODEL --output_format srt --output_dir <tmp>`, then
  `<tmp>/audio.srt` is read. `MODEL` is a model name such as `tiny.en` or a local
  CTranslate2 model directory, so it is not checked up front. Needs `whisper-ctranslate2` on
  `PATH` (`pip install whisper-ctranslate2`). Only one of `--transcript`, `--whisper-model`
  and `--faster-whisper` may be given.
- `--save-transcript FILE.srt` (needs `--whisper-model` or `--faster-whisper`) keeps the SRT
  the engine wrote. Later runs can pass it as `--transcript FILE.srt`, so trying another
  `--rank-cmd` or `--candidates` on a long VOD does not transcribe it again. The file is
  written before it is parsed, so an SRT the parser rejects is still there to look at.
- `--rank-cmd CMD` (needs one of the three transcript flags) asks a local LLM to rate each window from 0 to 10
  and orders the output by that rating. Ties keep their loudness order:
  `{"start":120,"end":150,"score":11.42,"text":"…","llm":9,"loud_rank":2}`. `CMD` is run once per window
  with the prompt on stdin and must print a reply containing `SCORE: N`, for example
  `--rank-cmd "ollama run llama3.2"`. It is split on whitespace and run without a shell,
  so arguments cannot contain spaces. Markdown or brackets around the number
  (`**SCORE:** 7`, `SCORE: [7]`) are accepted, and so is JSON (`{"score": 7}`). With Ollama,
  `--rank-cmd "ollama run llama3.2 --format json"` asks Ollama to constrain the reply to JSON
  (not yet tried against a real model here). A reply with no 0-10 score is asked again
  once (noted on stderr). A second miss stops the run with an error naming the window. A
  window with no speech (music, game audio) gets `"llm":0` without a model call,
  noted on stderr as `has no speech`. Text that is only Whisper tags in `[...]` or `(...)`
  (`[BLANK_AUDIO]`, `[Music]`, `(upbeat music)`) or punctuation counts as no speech. A window
  with real words keeps its tags in the prompt, since `[laughter]` is worth rating. Each ranked window also gets `"loud_rank":N`, its 1-based place in
  loudness order before the LLM reordered it, so a pick whose `loud_rank` is above `--top`
  is one loudness alone would have dropped. A line like `llm: rated 5 windows in 3.2s` goes
  to stderr, so stdout stays pure JSON.
- `--candidates K` (needs `--rank-cmd`, `K >= N`) sends the `K` loudest windows to the LLM
  and keeps the `N` it rates highest. Without it the LLM sees only the top `N`, so it can
  reorder them but never bring in a quieter window. `--top 5 --candidates 20` costs 20
  model calls.
- `--rank-timeout SECS` (needs `--rank-cmd`, default 120) caps each model call, including
  the time spent sending the prompt and reading a reply that a leftover background process
  keeps open (that process is left running, not killed). A call that runs longer is killed and the run stops with `… gave no reply within 120s`, so a stuck
  model server fails the run instead of hanging it. A timeout is not retried.
- `clipper cut <video> <start_secs> <end_secs> <out.mp4>` cuts that range, center-crops
  to 9:16 (keeps the full width if the source is already narrower), scales to 1080x1920
  and encodes H.264/AAC.
- Unit tests cover ebur128 log parsing, per-second bucketing, window scoring/selection,
  JSON output (including string escaping), SRT parsing/slicing, the ffmpeg cut
  arguments, and LLM prompt building, reply parsing (including Markdown-decorated and JSON scores),
  ranking, the one-retry rule and the no-speech skip, including Whisper's non-speech tags (with a fake model, plus a
  stdin round trip through `cat`, a `sleep` killed by the per-call timeout, a 1 MB reply
  read without deadlocking on the pipe, a 1 MB prompt to commands that never read it, and an `sh` wrapper whose background `sleep`
  holds stdout open past the timeout), the audio-extraction, `whisper-cli` and
  `whisper-ctranslate2` arguments, reading the SRT back from a stand-in for each engine (an
  `sh -c` script), and the detect flag conflicts.
- An end-to-end test (`tests/e2e.rs`) runs the built `clipper` binary with real ffmpeg on a
  synthetic 40 s video. It checks plain `detect`, `--transcript` + `--rank-cmd` (a stand-in
  `sh` script plays the LLM and reorders the windows; `loud_rank` and the stderr timing line
  are checked), `--top 1 --candidates 2` (the
  quieter window the LLM prefers is the one kept), `--whisper-model` with a stand-in
  `whisper-cli` on `PATH`, `--faster-whisper` with a stand-in `whisper-ctranslate2` (both
  must give the same output as the SRT run), `--save-transcript` (the saved SRT, fed back
  through `--transcript`, gives the same ranking), and that `cut` writes 1080x1920. It skips when
  ffmpeg is missing; CI installs ffmpeg so it runs there.
- An opt-in test (`tests/real_models.rs`) runs `detect` with a real ranker. It skips unless
  `CLIPPER_REAL_RANK_CMD` is set:
  `CLIPPER_REAL_RANK_CMD="ollama run llama3.2:3b" cargo test --test real_models -- --nocapture`.
  On the synthetic video, the model must rate a hype line in the *quieter* window above a
  filler line in the louder one. Add `CLIPPER_REAL_VOD=vod.mp4` and
  `CLIPPER_REAL_SOURCE="--faster-whisper tiny.en"` (or `--whisper-model …`, `--transcript …`)
  to run `--top 5 --candidates 20` on a real VOD instead. That mode checks the output shape and
  prints the timing and how many picks came from outside the loudness top 5. Neither mode has
  been run against a real model or Whisper engine yet.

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
- `src/whisper.rs`: `transcribe` (ffmpeg audio extraction, then the chosen `Engine`:
  `whisper-cli -osrt` or `whisper-ctranslate2 --output_format srt`) plus the pure argument
  builders it uses.
- `src/rank.rs`: the `Llm` trait, `CommandLlm` (any local command, prompt on stdin), the pure
  `prompt` and `parse_score` functions, and `rank`, which scores the clips and re-sorts them.
- Binary name: `clipper` (`cargo run -- detect vod.mp4`).

## Milestones

- **M1 — loudness detection + 9:16 cut via ffmpeg (done; built and tested in CI)**
- M2 — transcript (whisper.cpp / faster-whisper) and LLM ranking of candidate windows
  (in progress: SRT transcript import, per-window text, LLM ranking through a local
  command, a wider LLM candidate pool (`--candidates`), per-window `loud_rank` and LLM
  timing for measuring the ranker, tolerant score parsing (Markdown or JSON replies) with one retry per window, no
  model call for windows without speech (including Whisper's `[BLANK_AUDIO]`/`[Music]` tags), a
  per-call model timeout (`--rank-timeout`) that also covers sending the prompt and a reply held open by a background process, running whisper.cpp (`--whisper-model`) or faster-whisper (`--faster-whisper`)
  from clipper, keeping that transcript for re-ranking runs (`--save-transcript`), and an end-to-end test of the whole pipeline with real ffmpeg and stand-in
  models done, plus an opt-in real-model test (`tests/real_models.rs`) that turns that run into
  one command; actually running it with a real Whisper engine and a real local model is still to do)
- M3 — burned-in captions (ASS subtitles via ffmpeg), face-aware crop
- M4 — auto-posting to YouTube Shorts (Data API) and Instagram Reels (Graph API)
- M5 — stream ingest: yt-dlp for VODs, live Twitch/YouTube capture with rolling detection
