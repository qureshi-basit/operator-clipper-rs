# Build log

## 2026-12-18 — SRT transcript import for `detect`

**What changed**
- New `src/transcript.rs` with two functions. `parse_srt` turns a SubRip file into
  `Segment { start, end, text }` and handles a UTF-8 BOM, CRLF line endings, a missing
  index line, `.` or `,` before the milliseconds, and cue settings after the end time.
  `text_in` returns the text of every segment that overlaps a time range.
- New `clipper detect … --transcript FILE.srt` flag. When it is given, each JSON window gets
  a `"text"` field with properly escaped JSON (`json_str`, std only). Without the flag the
  output is byte-for-byte the same as before.
- A malformed timing line is an error that names the cue number. It is never skipped
  silently, because dropping speech without a warning would quietly skew the LLM ranking
  later.
- CI now runs `cargo clippy --all-targets -- -D warnings`. The README no longer has the
  stale "not yet compiled" note on M1, and `Cargo.lock` is committed because this crate is
  a binary.

**Why this step.** Both halves of M2 depend on it. Whatever produces the transcript
(whisper.cpp, faster-whisper), the LLM ranker needs "the words said in this window". SRT
is the output format both tools share, so importing it first lets the ranking work start
without tying the project to one Whisper binding. No crates were added.

**Gotcha.** The old CI ran `cargo clippy --all-targets` without `-D warnings`. Clippy then
exits 0 even when it reports lints, so the step can never fail and has guarded nothing.
The first local run with `-D warnings` found two `needless_range_loop` lints in M1's test
code (`for i in 10..13 { loud[i] = … }`) that had shipped unnoticed. The fix is
`loud[10..13].fill(-10.0)`, which is also easier to read. A lint step without `-D warnings`
is only advisory.

**Not verified.** An end-to-end `detect --transcript` run on a real video plus
whisper.cpp output was not done this session. Coverage is the 4 new unit tests plus the
updated JSON test.

**Next step.** Add a `rank` step. It takes the candidate windows with their text, builds
one prompt per window (or a batch), and parses a numeric score from an LLM reply. Start
with a pure, unit-tested prompt builder and reply parser behind a small trait, so tests
need no network.

## 2026-12-18 — LLM ranking of candidate windows (`--rank-cmd`)

**What changed**
- New `src/rank.rs`. It has an `Llm` trait (`complete(prompt) -> reply`), a pure `prompt`
  builder that asks for a `SCORE: N` line, `parse_score`, and `rank`. `rank` scores every
  clip and stable-sorts by that score, so ties keep their loudness order.
- `CommandLlm` is the one real backend. It runs any local command once per window, with the
  prompt on stdin and the reply on stdout (`ollama run llama3.2`, or a wrapper script around
  an HTTP API). It needs no crates and no API keys, and it does not hard-wire a provider.
- `clipper detect … --transcript t.srt --rank-cmd CMD` adds `"llm":N` to each window and
  reorders the output. Without the flag the output is byte-for-byte the same as before.
- 5 new tests: score parsing, the prompt, ranking with a fake model (tie order included),
  the bad-reply error, and a real stdin/stdout round trip through `cat`.

**Why this step.** "LLM ranking" is the second half of M2's title. The trait boundary also
gives later backends (an HTTP client, batching several windows per prompt) a fixed
interface that is already tested.

**Gotcha.** If the prompt says "answer in the form `SCORE: N`", parse the *last* `SCORE:` in
the reply, not the first. A model that echoes the instruction before answering
("SCORE: N … SCORE: 7") would otherwise hit the literal `N`, and a valid answer would be
rejected. A regression test pins this. On the std side, `Child::wait_with_output` closes
the child's stdin before it waits. Without that, a stdin-reading backend like `ollama run`
would block forever waiting for end of input. So "write the prompt, then
`wait_with_output`" is enough, and no manual `drop(stdin)` is needed.

**Not verified.** No run against a real model. A scripted end-to-end check with ffmpeg and
a stub LLM was planned, but it was not run in this session.

**Next step.** Have clipper produce the transcript itself: run `whisper-cli … -osrt` on the
extracted audio when `--transcript` is not given and a `--whisper-model` path is. Then do
one real run with a small local model and record the result.

## 2026-12-18 — Run whisper.cpp from `detect` (`--whisper-model`)

**What changed**
- New `src/whisper.rs`. `transcribe(video, model)` has ffmpeg write the audio track as
  16 kHz mono `pcm_s16le` WAV into a per-process temp dir, runs
  `whisper-cli -m MODEL -f audio.wav -osrt -of <dir>/transcript`, reads `<dir>/transcript.srt`
  and deletes the dir. The argument builders are pure functions with their own test.
- `clipper detect … --whisper-model MODEL.bin` is an alternative to `--transcript`. Its SRT
  goes through the same `parse_srt`, so per-window text and `--rank-cmd` work unchanged.
  Giving both flags is an error, and `--rank-cmd` now accepts either source.
- A missing model file, a failing `whisper-cli` (its stderr is shown) and a `whisper-cli`
  that exits 0 but writes no SRT are each a distinct error. 4 new tests (17 total). No crates
  were added.

**Why this step.** It was the last missing piece of M2's pipeline: `video → transcript →
ranked windows` now runs from one command, with no manual whisper step in between.

**Gotcha.** The test needs a fake `whisper-cli`. The obvious way is to write a shell script
to a temp file, `chmod +x` it and exec it. Under `cargo test`, which runs tests on parallel
threads, that can fail intermittently with `ETXTBSY` ("Text file busy"): another thread can
fork while the script's write handle is still open, and Linux refuses to exec a file that
any process holds open for writing. So `run_whisper` takes a `std::process::Command` instead
of a binary name. Production passes `Command::new("whisper-cli")`, and the test passes
`Command::new("sh").args(["-c", SCRIPT, "sh"])`. The trailing `"sh"` becomes `$0`, so the
real arguments land in `$1..$7` and the script can write to `"$7.srt"`, the `-of` value plus
whisper's own extension. Nothing is written to disk and then executed, so there is no race.

**Not verified.** `whisper-cli` is not installed on this machine, and an end-to-end
`detect --whisper-model` run with real ffmpeg and a stub `whisper-cli` on `PATH` was
not run in this session. The ffmpeg extraction arguments are tested only as arguments.

**Next step.** Install whisper.cpp with a `ggml-tiny.en` model and a small Ollama model, run
`detect --whisper-model … --rank-cmd "ollama run …"` on a real VOD, and record the result
and timings here. That validated run is what closes M2.

## 2026-12-18 — End-to-end test of the whole `detect` pipeline

**What changed**
- New `tests/e2e.rs`. It has ffmpeg build a synthetic 40 s video (test pattern plus a tone
  that is medium at 5-10 s and loud at 20-25 s), then runs the built binary through
  `CARGO_BIN_EXE_clipper` four ways: plain `detect`, `--transcript` + `--rank-cmd`,
  `--whisper-model`, and `cut`.
- The stand-in LLM is `sh rank.sh`, which greps the prompt from stdin and scores the
  "insane" window 9. The test asserts that ranking moves the quieter window above the louder
  one. A stand-in `whisper-cli` placed first on `PATH` checks that it got a non-empty WAV and
  writes the SRT, and the output must match the `--transcript` run byte for byte. `ffprobe`
  confirms the `cut` output is 1080x1920.
- CI now installs ffmpeg so the test runs there. Locally it skips with a message when ffmpeg
  is missing. No crates were added (18 tests in total).

**Why this step.** Every M2 piece so far was tested only as a unit, and the README said
the ffmpeg commands had been "checked by hand". This test covers the wiring between the
pieces (argument parsing, temp dirs, `PATH` lookup, stdin piping, JSON output) on every push.
It also gives the real-model run that closes M2 a known-good baseline to compare against.

**Gotcha.** The last entry avoided writing an executable stub inside unit tests because of
`ETXTBSY`. Here the stub has to be a real file on `PATH`, since the binary looks up
`whisper-cli` by name. This is safe because each file under `tests/` is its own test
binary, so its own process, and this one has a single `#[test]`. No other thread in that
process can fork while the stub's write handle is open. The LLM stand-in needs no exec
bit at all: `--rank-cmd "sh rank.sh"` makes `sh` *read* the script, so stdin stays free for
the prompt.

**Not verified.** Still no run with real whisper.cpp or a real local model. `whisper-cli` is
not installed here, and checking the local Ollama models needed approval that was not given
in this unattended session.

**Next step.** Install whisper.cpp with `ggml-tiny.en` and pull a small Ollama model, run
`detect --whisper-model … --rank-cmd "ollama run …"` on a real VOD, and record the output and
timings here to close M2.

## 2026-12-18 — faster-whisper as a second transcript engine (`--faster-whisper`)

**What changed**
- `src/whisper.rs` has a new `Engine` enum (`Cpp`, `Faster`) in place of the old
  `WHISPER_BIN` constant. `Engine::args(model, wav, dir)` returns the CLI arguments and the
  path of the SRT that engine will write. `transcribe` and `run_whisper` take the engine and
  are otherwise the same code path for both engines.
- New `clipper detect … --faster-whisper MODEL` runs
  `whisper-ctranslate2 audio.wav --model MODEL --output_format srt --output_dir <tmp>`. The
  three transcript flags are mutually exclusive, and `--rank-cmd` accepts any of them.
- Tests: unit assertions for the faster-whisper arguments and SRT path, a stand-in engine
  read back through `sh -c`, the new flag conflict, and a stand-in `whisper-ctranslate2` on
  `PATH` in `tests/e2e.rs`. Its output must match the `--transcript` run byte for byte.
  Still 18 tests (new assertions went into the existing ones). No crates were added.

**Why this step.** M2's title names both whisper.cpp and faster-whisper, and only the first
was wired in. faster-whisper is the one many people already have through pip, and it runs
well on CPU, so it widens who can do the real-model run that closes M2. The real run itself
was not possible here: neither engine is installed and checking local tools needed approval
this unattended session did not have.

**Gotcha.** The two CLIs disagree on where the output goes. whisper.cpp's `-of` takes a path
*without* extension and appends `.srt`. whisper-ctranslate2 (like openai-whisper's CLI) takes
an `--output_dir` and names the file after the *input*, so `audio.wav` becomes `audio.srt`.
Hard-coding either rule in the reader breaks the other engine with a confusing
"wrote no transcript.srt" error. So `Engine::args` returns the SRT path together with the
arguments, and the naming rule lives next to the flag that causes it. Second trap: the
whisper.cpp path checks up front that the model *file* exists. faster-whisper models are
usually names like `tiny.en` that are downloaded on first use, so that check would reject
every valid call. It now applies only to `Engine::Cpp`.

**Not verified.** No run with real whisper.cpp, real `whisper-ctranslate2` or a real local
model. The `whisper-ctranslate2` argument names and output naming follow its documented
openai-whisper-compatible CLI, but they are checked only against a stand-in.

**Next step.** On a machine with `pip install whisper-ctranslate2` and a small Ollama model,
run `detect --faster-whisper tiny.en --rank-cmd "ollama run …"` on a real VOD, and record the
output and timings here. That validated run closes M2.

## 2026-12-18 — Wider LLM candidate pool (`--candidates`)

**What changed**
- New `clipper detect … --rank-cmd CMD --candidates K`. `detect` takes the `K` loudest
  non-overlapping windows, has the LLM rate all of them, then keeps the best `--top N`.
  Without the flag `K = N` and the output is byte-for-byte the same as before.
- `--candidates` without `--rank-cmd`, or with `K < N`, is an error. Both checks run before
  the transcript is read or ffmpeg starts. Unit assertions cover them.
- `tests/e2e.rs` runs `--top 1 --candidates 2` with real ffmpeg and the stand-in LLM. The
  single window that comes out is the *quieter* one, which plain `--top 1` drops. No crates
  were added (18 tests).

**Why this step.** Until now the LLM ranked only the N windows loudness had already picked.
It could reorder them but never change which ones were picked, so the "LLM ranking" half
of M2 could not save a funny moment that was not loud. A real-model run of the old code
would have measured that limit and not much else. With a wider pool, the real run that
closes M2 can test whether the model's picks beat loudness alone.

**Gotcha.** Taking the top K and cutting back to N after ranking keeps the no-LLM path
correct for free, because of how the greedy picker works. It takes windows in score order
and skips any that overlap an earlier pick, so the first N picks from a pool of K are
exactly the N picks you get when asking for N. `truncate(top)` is therefore a no-op change
for plain `detect`, and the e2e test's unchanged `--top 2` output confirms it. A picker
that rebalanced or spread windows across the video would not have this property, and the
pool would quietly change unranked results.

**Not verified.** Still no run with a real Whisper engine or a real local model. Neither
`whisper-cli` nor `whisper-ctranslate2` is installed here, and listing Ollama models needed
approval this unattended session did not have.

**Next step.** On a machine with `whisper-ctranslate2` and a small Ollama model, run
`detect --faster-whisper tiny.en --rank-cmd "ollama run …" --top 5 --candidates 20` on a
real VOD. Record the output, the timings, and how many of the 5 picks came from outside the
loudness top 5. That validated run closes M2.

## 2026-12-18 — Measure the ranker: `loud_rank` and LLM timing

**What changed**
- `Clip` has a new `loud_rank` field. `rank::rank` sets it to each window's 1-based place in
  loudness order *before* it re-sorts by LLM score, and `to_json` prints it as
  `"loud_rank":N` after `"llm"`. Without `--rank-cmd` the output is byte-for-byte the same as
  before.
- `detect` times the ranking stage and prints `llm: rated K windows in X.Xs` to stderr. It
  stays off stdout, so `clipper detect … | jq` still gets clean JSON.
- Tests: the fake-model ranking test now asserts `loud_rank` survives the stable sort, the
  JSON test covers the new field, and `tests/e2e.rs` checks that the stand-in LLM's top pick
  carries `"loud_rank":2` and that the timing line is on stderr. No crates were added
  (18 tests).

**Why this step.** The only open M2 item is a real run with a Whisper engine and a local
model, and the last entry said what to record from it: timings, and how many of the top 5
came from outside the loudness top 5. Before this change the second number had to be
worked out by hand, by running `detect` twice and diffing the windows. Now it is a
`jq '[.[] | select(.loud_rank > 5)] | length'` over one run. The real run is still not
possible here (no Whisper engine is installed, and listing Ollama models needed approval
this unattended session did not have), so this step makes that run cheap to read once it
happens.

**Gotcha.** `loud_rank` is *not* "the Nth loudest window". `top_windows` scores every
start second, so the second-loudest raw window is almost always the loudest one shifted by
one second, and the greedy picker skips it because it overlaps. The pool `rank` receives
holds only non-overlapping picks, so `loud_rank: 2` means "the second window loudness would
have picked". That is the right number for "would loudness alone have kept this?", but only
because the rank is taken from the pool's order, not from the raw candidate list. Numbering
before the greedy pass would have produced ranks like 1, 7, 13 that look meaningful and
are not.

**Not verified.** Still no run with real whisper.cpp, real `whisper-ctranslate2` or a real
local model.

**Next step.** Unchanged: on a machine with `whisper-ctranslate2` and a small Ollama model,
run `detect --faster-whisper tiny.en --rank-cmd "ollama run …" --top 5 --candidates 20` on a
real VOD. Record the stderr timing line and the count of picks with `loud_rank > 5`. That
validated run closes M2.

## 2026-12-18 — Opt-in real-model test (`tests/real_models.rs`)

**What changed**
- New `tests/real_models.rs`. It does nothing unless `CLIPPER_REAL_RANK_CMD` is set, so CI
  and plain `cargo test` never need a model. With it set
  (`CLIPPER_REAL_RANK_CMD="ollama run llama3.2:3b" cargo test --test real_models -- --nocapture`),
  it runs the built `clipper detect` on the synthetic video with an SRT that puts a hype line
  ("360 no-scope … chat is going insane") in the *quieter* window and filler ("adjust my
  audio settings") in the louder one. It asserts that the model scores the hype line higher
  and that the top pick has `loud_rank: 2`.
- With `CLIPPER_REAL_VOD` and `CLIPPER_REAL_SOURCE` (for example `--faster-whisper tiny.en`) it
  runs the planned `--top 5 --candidates 20` on a real VOD instead. It checks that every
  window has `llm` ≤ 10 and a `loud_rank`, and that at least one window got transcript text.
  It prints the stderr timing line and the count of picks with `loud_rank > 5`.
- The e2e helpers (`clipper`, `stdout_ok`, `make_video`, `ffmpeg_available`) moved to
  `tests/common/mod.rs` so both test binaries share them. One new unit test covers the small
  JSON number reader (20 tests). No crates were added.

**Why this step.** The only open M2 item is the real run, and every entry so far ended with
"run it by hand and write down the numbers". A manual recipe drifts and checks nothing. Now
the run is one command with assertions, and its numbers come out in the same form every time.
The synthetic case puts the hype line in the quieter window on purpose: a model that just
echoed loudness, or a parser that read the wrong number, cannot pass it.

**Gotcha.** Sharing helpers between integration tests has two traps. `tests/common.rs` is
compiled as its own test binary, so `cargo test` prints an extra empty "running 0 tests"
block for it. `tests/common/mod.rs` is not a test target, and each test file pulls it in with
`mod common;`. Second, every test binary compiles that module separately, so a helper that one
binary does not call is dead code *in that binary*. `pub` does not help, because the test
file is the crate root, and under `clippy -D warnings` that fails the build. The usual fix is a
blanket `#![allow(dead_code)]` on the module. I added one by reflex, then removed it after
clippy passed without it, because both binaries call all four helpers today. A blanket allow
would also hide a helper that *every* binary stopped using.

**Not verified.** The test was *not* run against a real model. `llama3.2:3b` is installed
locally under Ollama, but running `ollama` (directly or through `cargo test` with the env var
set) needed approval this unattended session did not have. No Whisper engine is installed.
Plain `cargo test` passes, and in it the real-model test skips.

**Next step.** Run
`CLIPPER_REAL_RANK_CMD="ollama run llama3.2:3b" cargo test --test real_models -- --nocapture`
and record the timing line and both scores here. Then install `whisper-ctranslate2`, run the
VOD mode on a real stream VOD, and record the `loud_rank > 5` count. That closes M2.

## 2026-12-18 — Tolerant score parsing and one retry per window

**What changed**
- `rank::parse_score` now skips Markdown and bracket decoration between `SCORE:` and the
  number, so `**SCORE:** 7`, `SCORE: **8**`, `SCORE: [6]` and a backticked `5` parse.
  `SCORE: -3` and `**SCORE:** 11` are still rejected.
- `rank::rank` asks the model again, once, with the same prompt, when a reply has no score.
  It prints `llm: window S-E gave no score, asking again` to stderr. A second miss is still a
  hard error, which now says "after one retry".
- Tests: new `parse_score` cases, and the bad-reply test covers both paths. In the first, a
  stray reply is followed by a good one, and the score is used. In the second, two misses
  give an error, and the fake model's empty reply list proves no third call is made. No
  crates were added (20 tests).

**Why this step.** M2's last open item is the real-model run with `--top 5 --candidates 20`,
which makes 20 model calls. Before this change, one off-format reply anywhere in those 20 threw
away the whole run, and Markdown-heavy replies are exactly what small chat models like
`llama3.2:3b` produce. The real run still needed approval this unattended session did not
have, so this step removes the most likely way that run would fail before it gives any numbers.

**Gotcha.** The parser already took the *last* `SCORE:` to survive echoed instructions, and
that looked robust. But `"**SCORE:** 7"` lowercases to `"**score:** 7"`, and the text after
`score:` begins with `**`, not a digit. `trim_start()` strips only whitespace, so the old
parser found no digits and rejected a correct answer. The model bolded the label, and the
closing `**` ended up between the colon and the number. The fix is to trim a small set of
decoration characters (asterisks, underscores, backticks, `[`, `(` and quotes) instead of
whitespace alone. A minus sign is deliberately not in that set, so `-3` stays an error and
does not quietly become 3.

**Not verified.** Still no run against a real model or a real Whisper engine. The decorated
reply formats come from how small chat models commonly answer. They are not a captured
`llama3.2:3b` transcript.

**Next step.** Unchanged: run
`CLIPPER_REAL_RANK_CMD="ollama run llama3.2:3b" cargo test --test real_models -- --nocapture`,
record the timing line, both scores and any "asking again" lines. Then do the real-VOD mode
with `whisper-ctranslate2`. That closes M2.

## 2026-12-18 — Per-call model timeout (`--rank-timeout`)

**What changed**
- `CommandLlm` now takes a `Duration` and kills a model call that runs past it. The run stops
  with `ollama gave no reply within 120s (raise --rank-timeout)`. A timeout is not retried:
  the one-retry rule is for a stray reply, not for a server that is down.
- `detect --rank-timeout SECS` sets it (needs `--rank-cmd`, default 120 s, enough for a cold
  model load on CPU).
- stdout and stderr are now read on their own threads while the main thread polls
  `try_wait` every 50 ms, in place of `wait_with_output`.
- Tests: a `sleep 30` is killed after 200 ms, a 1 MB reply from `head -c` comes back whole,
  and `--rank-timeout` without `--rank-cmd` is rejected. Still std only, no crates (19 unit
  tests).

**Why this step.** The last M2 item is a real run of 20 model calls (`--top 5 --candidates
20`). Before this change, a stuck Ollama server or a reasoning model that never stopped made
`detect` hang with no output and no error. In an unattended run, that is the worst way to
fail. The real run again needed approval this session did not have, so this step makes sure
that when it does run, it ends with either numbers or an error.

**Gotcha.** std's `Child` has `wait` and `try_wait` but no wait-with-timeout. The obvious
fix is a `try_wait` + `sleep` loop, but that is only half of it. `wait_with_output` was
reading the pipes for us. If you poll without reading, a child that prints more than the
pipe buffer (64 KiB on Linux) blocks on its write and never exits. The loop then reports a
working model as timed out. So each pipe gets a reader thread, and the 1 MB test reply is
there to catch that deadlock. On timeout, the reader threads are dropped rather than
joined: if the command forked a grandchild that still holds the pipe, `join` would hang
again.

**Not verified.** Still no run against a real model or a real Whisper engine.

**Next step.** Unchanged: run
`CLIPPER_REAL_RANK_CMD="ollama run llama3.2:3b" cargo test --test real_models -- --nocapture`,
record the timing line and both scores, then the real-VOD mode with `whisper-ctranslate2`.
That closes M2.

## 2026-12-18 — No model call for windows without speech

**What changed**
- `rank::rank` gives a window with no transcript text (missing, or only whitespace)
  `"llm":0` without calling the model, and prints `llm: window S-E has no speech, scored 0`
  to stderr. `loud_rank` is still set, so the window keeps its place in the measurement.
- `rank::prompt` lost its `(no speech)` placeholder branch, since blank text no longer
  reaches it.
- New unit test: of three windows (no text, `"gg"`, whitespace only), the fake model gets
  exactly one prompt, and the two silent windows sort below the spoken one at 0. No crates
  were added (23 tests across the suites).

**Why this step.** The planned run that closes M2 is `--top 5 --candidates 20` on a real
VOD. The 20 loudest windows of a gaming stream often include stretches of loud game audio,
music or alerts with nobody talking. Before this change, each one cost a full model call
(seconds on CPU) to rate the literal text `(no speech)`, and the 0-10 that came back was a
guess that could put a silent window above a spoken one. The real run itself still needed
approval this unattended session did not have (`ollama run` was refused again), so this step
makes that run cheaper and its scores easier to trust.

**Gotcha.** Asking an LLM to rate "(no speech)" looks harmless. A placeholder is better than
an empty prompt, after all. But it hands a sampling model a question with no information in
it, and its answer is noise that drives the ordering. The deterministic 0 says what is known:
the ranker ranks *speech*, and this window has none. Where it lives matters too. The check
sits in `rank`, before the prompt is built, not inside `prompt`, because only `rank` can skip
the call. A smarter placeholder in `prompt` would still pay for the call.

**Not verified.** Still no run against a real model or a real Whisper engine. The claim that
silent windows are common in a real top 20 is an expectation for gaming streams. It was not
measured.

**Next step.** Unchanged: run
`CLIPPER_REAL_RANK_CMD="ollama run llama3.2:3b" cargo test --test real_models -- --nocapture`,
record the timing line and both scores, then run the real-VOD mode with `whisper-ctranslate2`
and count the `has no speech` lines next to the `loud_rank > 5` count. That closes M2.

## 2026-12-18 — Keep the Whisper transcript for re-ranking (`--save-transcript`)

**What changed**
- New `clipper detect … --whisper-model M | --faster-whisper M --save-transcript FILE.srt`.
  It writes the SRT the engine produced to `FILE.srt`, and later runs read it back with
  `--transcript FILE.srt`. Without the flag nothing changes.
- The path is stored on the `Transcript::Whisper` variant, not passed as a new `detect`
  argument. The flag can come before or after the engine flag. Using it with `--transcript` or
  with no source is an error, raised before ffmpeg starts.
- The SRT is written *before* `parse_srt` runs, so a transcript the parser rejects stays on
  disk to inspect instead of disappearing with the temp dir.
- Tests: the flag-conflict unit test covers both misuse cases. `tests/e2e.rs` saves the
  stand-in `whisper-ctranslate2` SRT and checks it byte for byte. It then runs `--transcript`
  on the saved file with no engine on `PATH`, and that run must give the same ranked JSON.
  Still 20 unit tests plus the e2e test. No crates were added.

**Why this step.** The run that closes M2 is `--top 5 --candidates 20` on a real VOD, and the
next thing after it is comparing models and pool sizes. On a multi-hour VOD the Whisper pass
is by far the slowest stage, and before this change every ranking experiment paid for it
again, because the transcript lived only in a temp dir that `detect` deletes. Now you
transcribe once and can re-rank as many times as you like. The real-model run itself was
refused approval again in this unattended session (`cargo test` with `CLIPPER_REAL_RANK_CMD`
set). So this step makes that run cheaper to repeat once it happens.

**Gotcha.** The natural way to add the flag was an eighth parameter on `detect`. That is
exactly where clippy's `too_many_arguments` lint (default limit 7) fails a `-D warnings`
build. The lint pointed at the better design anyway. A save path only means something for a
transcript clipper made itself, so it belongs on the `Whisper` variant and not next to
`--transcript`. Once it is a field there, "`--save-transcript` with `--transcript`" can't be
represented inside `detect`, and only the flag parser has to reject it. One catch: the field
has to be filled *after* the flag loop. If it were set when `--save-transcript` is parsed, it
would depend on whether the engine flag had come first.

**Not verified.** Still no run against a real model or a real Whisper engine. The saved file
is checked only with a stand-in engine.

**Next step.** Unchanged: run
`CLIPPER_REAL_RANK_CMD="ollama run llama3.2:3b" cargo test --test real_models -- --nocapture`
and record the timing line and both scores. Then run the real-VOD mode once with
`--faster-whisper tiny.en --save-transcript vod.srt`, and re-run it from `vod.srt` to compare
`--candidates` sizes. That closes M2.

## 2026-12-18 — Whisper's non-speech tags count as silence

**What changed**
- New `rank::has_speech`. A window has speech only if it has a letter or digit outside
  `[...]` and `(...)`. `rank` uses it in place of `text.trim().is_empty()`, so a window that
  holds only `[BLANK_AUDIO]`, `[Music]`, `(upbeat music)`, `♪` or `...` gets `"llm":0` with no
  model call, like an empty one.
- A window with real words still sends its tags to the model unchanged. `[laughter] no way`
  is a better clip than `no way`, and the model should see that.
- Tests: the no-speech ranking test gets a second case (two tag-only windows, one tagged
  spoken window, exactly one model call), plus a `has_speech` table that includes nested
  and stray brackets and non-ASCII letters. No crates were added (21 unit tests).

**Why this step.** The run that closes M2 (`ollama run llama3.2:3b`) was refused approval
again in this unattended session. The previous step skipped the model for silent windows,
but it checked for *blank* text, and real Whisper output is rarely blank. Engines fill
silence and music with tags. So on the real VOD, the silent windows the skip was built for
would have reached the model anyway, as prompts reading `Transcript: [Music]`. This step
makes the skip work on real engine output, not only on the hand-written SRTs in the tests.

**Gotcha.** "Empty transcript" is an API-shaped idea that speech-to-text output does not
follow. whisper.cpp writes `[BLANK_AUDIO]` for silence, and Whisper models write `[Music]`
or `(upbeat music)` for music, so a test that stands in for the engine with a blank SRT
passes while the real engine sends the model text that looks like speech to a string check.
Dropping the tags on every path would also be wrong: in a window with speech, `[laughter]`
is the best highlight signal in the transcript. So the tags count as nothing when deciding
*whether* to ask the model, and they stay in the text it is asked about.

**Not verified.** Still no run against a real model or a real Whisper engine. The tag
spellings come from what whisper.cpp and Whisper models are known to write. They were not
captured from a run here. An unclosed `(` in real speech hides the words after it from the
check. A window that is only such text would be scored 0, which is rare and not handled.

**Next step.** Unchanged: run
`CLIPPER_REAL_RANK_CMD="ollama run llama3.2:3b" cargo test --test real_models -- --nocapture`
and record the timing line and both scores. Then run the real-VOD mode with
`--faster-whisper tiny.en --save-transcript vod.srt`, and count the `has no speech` lines
next to the `loud_rank > 5` count. That closes M2.

## 2026-12-18 — Read JSON scores (`ollama run --format json`)

**What changed**
- `rank::parse_score` now reads `{"score": 7}` and `{"SCORE" : "4"}` as well as `SCORE: 7`.
  It takes the last `score` whose next non-decoration character is `:`. Quotes, Markdown,
  brackets and whitespace count as decoration.
- That rule also stops `scores` from matching. An echoed `filler scores: low` after the
  real answer no longer hides it.
- README: `--rank-cmd "ollama run llama3.2 --format json"` is documented as the way to get a
  reply that is always machine-readable.
- Tests: four new `parse_score` cases (JSON, quoted number, out-of-range JSON, the `scores`
  echo). Still 21 unit tests plus the e2e test. No crates were added.

**Why this step.** The run that closes M2 (`ollama run llama3.2:3b`) was refused approval
again in this unattended session. The biggest risk to that run is the model wandering off the
`SCORE: N` format: two misses in a row stop a 20-window `--candidates` run. Asking nicely
in the prompt and retrying once are both best-effort. Ollama's `--format json` makes the
model emit JSON, so the format is enforced while it generates instead of hoped for. The
parser was the only thing standing in the way, because `"score": 7` has a quote between the
key and the colon, so `rfind("score:")` never matched it.

**Gotcha.** Widening `rfind("score:")` to `rfind("score")` looks like the obvious fix, and it
is wrong: the prompt itself says "filler scores low", and models echo it. Then the last
`score` is inside `scores`, and the real answer before it is lost. The fix is to search
from the end for a `score` that is actually used as a key (only decoration, then `:`), and
that is what `rmatch_indices` + `find_map` does in one expression. Also, JSON allows
whitespace *before* the colon (`"score" : 4`), which the first draft did not, and a test
case caught it.

**Not verified.** Still no run against a real model or Whisper engine. The JSON shapes come
from what JSON mode can emit. They were not captured from a real Ollama reply.

**Next step.** Unchanged: run
`CLIPPER_REAL_RANK_CMD="ollama run llama3.2:3b --format json" cargo test --test real_models -- --nocapture`
and record the timing line and both scores. Then run the real-VOD mode with
`--faster-whisper tiny.en --save-transcript vod.srt`. That closes M2.

## 2026-12-18 — Blocked: M2 needs a human-approved real-model run

**What changed**
- No code. Only this entry.

**Why this step.** All of M2's code is in place. The only thing left is the validated run with
a real local model and a real Whisper engine. In this unattended session, even `ollama list`
was refused approval, so that run cannot happen here. Running the same model through
`CLIPPER_REAL_RANK_CMD=… cargo test` would get around that refusal instead of respecting it,
so I did not do it. The last nine steps hardened the ranker around this gap (retry, timeout,
JSON scores, no-speech skip). Each was reasonable, but one more would add code that no real
reply has tested yet. Stopping is the honest step.

**Gotcha.** An automated loop that can't reach its real exit test will keep shipping
"defensive" features: each one is small, tested and green, and the milestone never closes.
Once the same "Next step" line appears unchanged in three or more entries, the next step is
a human, not another commit.

**Next step (needs a person at the machine).**
1. `ollama pull llama3.2:3b`, then
   `CLIPPER_REAL_RANK_CMD="ollama run llama3.2:3b --format json" cargo test --test real_models -- --nocapture`.
   Record the timing line and both scores.
2. `pip install whisper-ctranslate2`, then the VOD mode with
   `CLIPPER_REAL_VOD=vod.mp4 CLIPPER_REAL_SOURCE="--faster-whisper tiny.en"`. Record the
   `loud_rank > 5` count and the `has no speech` lines.
3. Fix whatever that run breaks, then mark M2 done in the README.

## 2026-12-19 — The model timeout did not cover writing the prompt

**What changed**
- `CommandLlm::complete` writes the prompt on its own thread. Before, it wrote the whole
  prompt first and only then started the `--rank-timeout` clock.
- A failed prompt write is no longer an error by itself. If the command quit early, the run
  now reports that command's own stderr instead of `Broken pipe`.
- Two new tests send a 1 MB prompt to commands that never read stdin: `sleep 10` must hit a
  200 ms timeout, and `ls /clipper-no-such-dir` must report the missing directory. Both failed
  before the fix. 23 unit tests, no crates added.

**Why this step.** The run that closes M2 still needs a person (`ollama list` was refused
approval again), and the last entry warned against adding more untested hardening. This is
different: it is a bug in shipped code, reproduced here without a model. The README promised
that `--rank-timeout` caps each call, and that was not true. The hidden error matters for the
real run too, because a ranker command that exits at once should say why.

**Gotcha.** The timeout entry above gave stdout and stderr their own threads because a full
pipe blocks the writer, then left stdin as a plain `write_all`. The same rule applies in that
direction: once the pipe buffer is full (64 KiB by default on Linux), *we* are the blocked
writer. With the old code, the 200 ms timeout on `sleep 10` took 10 seconds, and then failed
with `Broken pipe`, not a timeout. The existing timeout test missed it because its prompt was
one byte, which always fits in the buffer. If a child process has three pipes and a deadline,
all three need to be off the thread that watches the clock.

**Not verified.** Still no run against a real model or Whisper engine. A prompt over 64 KiB
needs a very long `--window`, so the hang was unlikely at the default 30 s. If a command exits
but leaves a grandchild holding stdout open, reading the reply can still outlast the timeout.

**Next step.** Unchanged, and it needs a person: the three steps in the previous entry.

## 2026-12-21 — The model timeout stopped at the child, not its pipes

**What changed**
- `drain` now sends the pipe's bytes over an `mpsc` channel instead of returning a join
  handle. After the command exits, `complete` waits for stdout (and stderr on failure) with
  `recv_timeout` until the same `--rank-timeout` deadline, not with an unbounded `join`.
- New test: `sh -c "sleep 10 & echo SCORE: 5"` with a 300 ms timeout must fail with
  `no reply within 300ms` in under 5 s. 24 unit tests, no crates added.

**Why this step.** The run that closes M2 still needs a person: even `command -v ollama`
was refused approval this session. As in the last entry, this is a bug in shipped code,
reproduced without a model, not new hardening. That entry's "Not verified" section named it:
a command that exits but leaves a grandchild holding stdout could outlast the timeout.
Wrapping a model in a shell script (`--rank-cmd ./rank.sh`) is a normal way to call one, and
a stray `&` in that script is all it takes.

**Gotcha.** "The child exited" does not mean "stdout is closed". A background process
inherits the pipe's write end, so `read_to_end` waits for *it*. I checked by putting a
blocking `recv()` back in: the 300 ms timeout took 10.01 s, and then the call *succeeded*
with `SCORE: 5`. So the old code did not just hang. It quietly ignored the timeout.
`try_wait` gives you the child's exit, and only end of file on the pipe tells you the
output is complete. The deadline has to cover both.

**Not verified.** The abandoned grandchild keeps running (killing it needs a process group
and a signal, which std doesn't expose without `unsafe`/libc). Still no run against a real
model or Whisper engine.

**Next step.** Unchanged, and it needs a person: the three steps in the 2026-12-18
"Blocked" entry (real `ollama` ranker run, then the faster-whisper VOD run, then mark M2 done).
