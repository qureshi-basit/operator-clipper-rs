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
