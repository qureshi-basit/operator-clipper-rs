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
