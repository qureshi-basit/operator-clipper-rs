//! LLM ranking for M2. Each candidate window's transcript goes to a language model, which
//! answers with a 0-10 "would this make a good short clip" score. The model sits behind the
//! `Llm` trait so the prompt and reply handling are tested without a network or a model.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::Clip;

/// Anything that turns a prompt into a reply.
pub trait Llm {
    fn complete(&mut self, prompt: &str) -> Result<String, String>;
}

/// Runs a local command once per prompt: prompt on stdin, reply on stdout
/// (for example `ollama run llama3.2`). A call that runs past `timeout` is killed, so a
/// stuck model server fails the run instead of hanging it.
pub struct CommandLlm {
    program: String,
    args: Vec<String>,
    timeout: Duration,
}

impl CommandLlm {
    /// shortcut: splits on whitespace with no shell quoting, so arguments cannot contain
    /// spaces; switch to a real argv list if a backend ever needs that.
    pub fn parse(cmd: &str, timeout: Duration) -> Option<Self> {
        let mut parts = cmd.split_whitespace().map(String::from);
        Some(Self {
            program: parts.next()?,
            args: parts.collect(),
            timeout,
        })
    }
}

/// Drains a pipe on its own thread, so a chatty child cannot block on a full pipe while
/// `complete` is polling it for exit. The bytes arrive on a channel, not a join handle, so
/// the caller can stop waiting at the deadline: a grandchild the command left running in
/// the background keeps the pipe open, and the read only ends when that grandchild does.
fn drain(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    rx
}

impl Llm for CommandLlm {
    fn complete(&mut self, prompt: &str) -> Result<String, String> {
        let mut child = Command::new(&self.program)
            .args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("could not run {}: {e}", self.program))?;
        // Written on its own thread, so a command that never reads a long prompt still hits the
        // timeout below. The handle drops after the write, so the model sees end of input.
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let input = prompt.to_owned();
        thread::spawn(move || {
            // A broken pipe means the command quit early; its exit status and stderr say why.
            let _ = stdin.write_all(input.as_bytes());
        });
        let stdout = drain(child.stdout.take().expect("stdout is piped"));
        let stderr = drain(child.stderr.take().expect("stderr is piped"));
        // std has no wait-with-timeout, so poll; 50 ms is nothing next to a model call.
        let deadline = Instant::now() + self.timeout;
        let timed_out = || {
            format!(
                "{} gave no reply within {:?} (raise --rank-timeout)",
                self.program, self.timeout
            )
        };
        let status = loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|e| format!("{} failed: {e}", self.program))?
            {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(timed_out());
            }
            thread::sleep(Duration::from_millis(50));
        };
        // shortcut: a grandchild still holding the pipe is abandoned, not killed (that needs
        // a process group and a signal); revisit if stray model processes pile up.
        let collect = |rx: mpsc::Receiver<Vec<u8>>| {
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|_| timed_out())
        };
        let out = collect(stdout)?;
        if !status.success() {
            let err = collect(stderr)?;
            return Err(format!(
                "{} failed:\n{}",
                self.program,
                String::from_utf8_lossy(&err)
            ));
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

/// The prompt for one window. Asks for a fixed `SCORE: N` line so the reply is parseable
/// even when the model adds an explanation around it.
pub fn prompt(text: &str, start: usize, end: usize) -> String {
    format!(
        "You pick highlights from a livestream for YouTube Shorts.\n\
         Below is the transcript of seconds {start} to {end}.\n\
         Rate from 0 to 10 how likely it is to work as a standalone short clip\n\
         (funny, surprising, emotional or hype moments score high; filler scores low).\n\
         Answer with one line in the form SCORE: N\n\n\
         Transcript:\n{text}\n"
    )
}

/// Pulls the 0-10 score out of a reply. Uses the last `SCORE:` (any case) so a model that
/// restates the instructions before answering still parses; a bare number also counts.
/// Markdown, quotes or brackets around the key or number (`**SCORE:** 7`, `SCORE: [7]`) are
/// skipped, since small chat models add them even when asked for a plain line. That also
/// reads JSON (`{"score": 7}`), which `ollama run --format json` forces the model to write.
pub fn parse_score(reply: &str) -> Option<u8> {
    let decor = |c: char| c.is_whitespace() || "*_`[(\"'".contains(c);
    let lower = reply.to_ascii_lowercase();
    // The last "score" whose next non-decoration character is ':' (so "scores" is skipped).
    let tail = lower
        .rmatch_indices("score")
        .find_map(|(i, _)| {
            lower[i + "score".len()..]
                .trim_start_matches(decor)
                .strip_prefix(':')
        })
        .unwrap_or(&lower);
    let digits: String = tail
        .trim_start_matches(decor)
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok().filter(|n| *n <= 10)
}

/// True if `text` has a letter or digit outside `[...]`/`(...)`. Whisper marks non-speech
/// that way (`[BLANK_AUDIO]` from whisper.cpp, `[Music]`, `(upbeat music)`), so a window
/// holding only such tags or punctuation has nothing for the model to rate.
pub fn has_speech(text: &str) -> bool {
    let mut depth = 0usize;
    text.chars().any(|c| match c {
        '[' | '(' => {
            depth += 1;
            false
        }
        ']' | ')' => {
            depth = depth.saturating_sub(1);
            false
        }
        c => depth == 0 && c.is_alphanumeric(),
    })
}

/// Scores every clip with the model, then orders clips by that score, highest first.
/// `clips` must arrive in loudness order: each gets its 1-based `loud_rank` before the
/// sort, so the output shows which picks the LLM pulled up from lower down.
/// The sort is stable, so equal LLM scores keep their loudness order.
/// A reply with no score is asked again once, since sampling models stray now and then and
/// one stray reply should not throw away a whole `--candidates` run.
/// A window with no speech (see `has_speech`) scores 0 without a model call: the model would
/// only be guessing, and loud music or game audio with no talking is common in a stream's
/// top 20. Windows with speech keep their tags in the prompt, since `[laughter]` is a signal.
pub fn rank(llm: &mut impl Llm, clips: &mut [Clip]) -> Result<(), String> {
    for (i, c) in clips.iter_mut().enumerate() {
        c.loud_rank = Some(i + 1);
        let text = c.text.as_deref().unwrap_or_default();
        if !has_speech(text) {
            eprintln!("llm: window {}-{} has no speech, scored 0", c.start, c.end);
            c.llm = Some(0);
            continue;
        }
        let p = prompt(text, c.start, c.end);
        let mut reply = llm.complete(&p)?;
        if parse_score(&reply).is_none() {
            eprintln!(
                "llm: window {}-{} gave no score, asking again",
                c.start, c.end
            );
            reply = llm.complete(&p)?;
        }
        // A second miss is an error, not a silent 0, so a misconfigured model shows up.
        let score = parse_score(&reply).ok_or_else(|| {
            format!(
                "window {}-{}: no 0-10 score in LLM reply {:?} (after one retry)",
                c.start,
                c.end,
                reply.trim()
            )
        })?;
        c.llm = Some(score);
    }
    clips.sort_by_key(|c| std::cmp::Reverse(c.llm));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replies from a canned list and records the prompts it was given.
    struct Fake {
        replies: Vec<&'static str>,
        prompts: Vec<String>,
    }

    impl Llm for Fake {
        fn complete(&mut self, prompt: &str) -> Result<String, String> {
            self.prompts.push(prompt.to_string());
            Ok(self.replies.remove(0).to_string())
        }
    }

    fn clip(start: usize, text: &str) -> Clip {
        Clip {
            start,
            end: start + 30,
            score: 1.0,
            text: Some(text.into()),
            llm: None,
            loud_rank: None,
        }
    }

    #[test]
    fn parses_scores() {
        assert_eq!(parse_score("SCORE: 7"), Some(7));
        assert_eq!(parse_score("  9\n"), Some(9));
        assert_eq!(parse_score("Funny bit.\nscore:10"), Some(10));
        // The model may echo the instruction "SCORE: N"; the last one is the answer.
        assert_eq!(parse_score("Format: SCORE: N\nSCORE: 3"), Some(3));
        // Markdown/bracket decoration small chat models add around the number.
        assert_eq!(parse_score("**SCORE:** 7"), Some(7));
        assert_eq!(parse_score("SCORE: **8**"), Some(8));
        assert_eq!(parse_score("SCORE: [6]"), Some(6));
        assert_eq!(parse_score("SCORE: `5`"), Some(5));
        // JSON, as `ollama run --format json` writes it, including a quoted number.
        assert_eq!(parse_score("{\"score\": 7}"), Some(7));
        assert_eq!(parse_score("{\n  \"SCORE\" : \"4\"\n}"), Some(4));
        assert_eq!(parse_score("{\"score\": 12}"), None);
        // An echoed "filler scores low" is not mistaken for the key.
        assert_eq!(parse_score("SCORE: 6\nfiller scores: low"), Some(6));
        assert_eq!(parse_score("**SCORE:** 11"), None);
        assert_eq!(parse_score("SCORE: -3"), None);
        assert_eq!(parse_score("SCORE: 11"), None);
        assert_eq!(parse_score("SCORE: high"), None);
        assert_eq!(parse_score(""), None);
    }

    #[test]
    fn prompt_includes_window_and_text() {
        let p = prompt("no way", 120, 150);
        assert!(p.contains("seconds 120 to 150"));
        assert!(p.ends_with("Transcript:\nno way\n"));
    }

    #[test]
    fn silent_windows_score_zero_without_a_model_call() {
        // Loudest window has no speech (music), the next only whitespace; neither reaches the model.
        let mut clips = vec![clip(0, ""), clip(60, "gg"), clip(120, " \n")];
        clips[0].text = None;
        let mut llm = Fake {
            replies: vec!["SCORE: 3"],
            prompts: Vec::new(),
        };
        rank(&mut llm, &mut clips).unwrap();
        assert_eq!(llm.prompts.len(), 1);
        assert!(llm.prompts[0].contains("Transcript:\ngg\n"));
        let order: Vec<_> = clips.iter().map(|c| (c.start, c.llm)).collect();
        assert_eq!(order, vec![(60, Some(3)), (0, Some(0)), (120, Some(0))]);

        // Whisper's non-speech tags count as silence; a tag next to real words is kept.
        let mut clips = vec![
            clip(0, "[BLANK_AUDIO]"),
            clip(60, "[Music] (upbeat music) ♪ ..."),
            clip(120, "[laughter] no way"),
        ];
        let mut llm = Fake {
            replies: vec!["SCORE: 8"],
            prompts: Vec::new(),
        };
        rank(&mut llm, &mut clips).unwrap();
        assert_eq!(llm.prompts.len(), 1);
        assert!(llm.prompts[0].contains("Transcript:\n[laughter] no way\n"));
        assert_eq!((clips[0].start, clips[0].llm), (120, Some(8)));
    }

    #[test]
    fn speech_ignores_whisper_tags_and_punctuation() {
        for silent in [
            "",
            " \n",
            "[BLANK_AUDIO]",
            "(music) [Applause]",
            "♪ ... ♪",
            "[a [b] c]",
        ] {
            assert!(!has_speech(silent), "{silent:?}");
        }
        for spoken in [
            "gg",
            "[Music] no way",
            "7",
            "(laughs) é",
            "stray ] bracket ok",
        ] {
            assert!(has_speech(spoken), "{spoken:?}");
        }
    }

    #[test]
    fn ranks_by_llm_score_keeping_loudness_order_on_ties() {
        let mut clips = vec![clip(0, "a"), clip(60, "b"), clip(120, "c")];
        let mut llm = Fake {
            replies: vec!["SCORE: 4", "SCORE: 9", "SCORE: 4"],
            prompts: Vec::new(),
        };
        rank(&mut llm, &mut clips).unwrap();
        let order: Vec<_> = clips
            .iter()
            .map(|c| (c.start, c.llm, c.loud_rank))
            .collect();
        assert_eq!(
            order,
            vec![
                (60, Some(9), Some(2)),
                (0, Some(4), Some(1)),
                (120, Some(4), Some(3))
            ]
        );
        assert!(llm.prompts[1].contains("Transcript:\nb\n"));
    }

    #[test]
    fn bad_reply_is_retried_once_then_an_error_naming_the_window() {
        // One stray reply: the retry's score is used, with the same prompt.
        let mut clips = vec![clip(60, "a")];
        let mut llm = Fake {
            replies: vec!["I can't rate this.", "SCORE: 6"],
            prompts: Vec::new(),
        };
        rank(&mut llm, &mut clips).unwrap();
        assert_eq!(clips[0].llm, Some(6));
        assert_eq!(llm.prompts.len(), 2);
        assert_eq!(llm.prompts[0], llm.prompts[1]);

        // Two in a row: an error, and no third call (the Fake would panic on one).
        let mut llm = Fake {
            replies: vec!["I can't rate this.", "Still no."],
            prompts: Vec::new(),
        };
        let err = rank(&mut llm, &mut clips).unwrap_err();
        assert!(err.contains("window 60-90"), "{err}");
        assert!(err.contains("after one retry"), "{err}");
    }

    #[test]
    fn command_llm_pipes_prompt_through_stdin() {
        // `cat` echoes the prompt back, proving it arrived on stdin intact.
        let t = Duration::from_secs(10);
        let mut cat = CommandLlm::parse("cat", t).unwrap();
        assert_eq!(cat.complete("SCORE: 5").unwrap(), "SCORE: 5");
        assert!(CommandLlm::parse("  ", t).is_none());
        let mut missing = CommandLlm::parse("clipper-no-such-binary", t).unwrap();
        assert!(missing.complete("x").unwrap_err().contains("could not run"));
    }

    #[test]
    fn command_llm_is_killed_after_the_timeout() {
        let mut slow = CommandLlm::parse("sleep 30", Duration::from_millis(200)).unwrap();
        let started = Instant::now();
        let err = slow.complete("x").unwrap_err();
        assert!(err.contains("no reply within 200ms"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn command_llm_survives_a_command_that_never_reads_the_prompt() {
        // Bigger than the default pipe buffer, so the write cannot finish unless it is read.
        let prompt = "x".repeat(1_000_000);
        // Exited early: its own stderr is reported, not our broken pipe.
        let mut failing =
            CommandLlm::parse("ls /clipper-no-such-dir", Duration::from_secs(10)).unwrap();
        let err = failing.complete(&prompt).unwrap_err();
        assert!(err.contains("ls failed"), "{err}");
        assert!(err.contains("clipper-no-such-dir"), "{err}");
    }

    #[test]
    fn command_llm_timeout_covers_writing_the_prompt() {
        let prompt = "x".repeat(1_000_000);
        let mut stuck = CommandLlm::parse("sleep 10", Duration::from_millis(200)).unwrap();
        let started = Instant::now();
        let err = stuck.complete(&prompt).unwrap_err();
        assert!(err.contains("no reply within 200ms"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn command_llm_timeout_covers_a_background_process_holding_stdout() {
        // `sh` exits at once, but the backgrounded `sleep` inherits stdout and keeps it open,
        // so the reply never reaches end of file. Built by hand: `parse` cannot quote.
        let mut wrapper = CommandLlm {
            program: "sh".into(),
            args: vec!["-c".into(), "sleep 10 & echo SCORE: 5".into()],
            timeout: Duration::from_millis(300),
        };
        let started = Instant::now();
        let err = wrapper.complete("x").unwrap_err();
        assert!(err.contains("no reply within 300ms"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn command_llm_reads_replies_bigger_than_a_pipe_buffer() {
        // 1 MB of output: would deadlock if stdout were only read after the child exits.
        let cmd = "head -c 1000000 /dev/zero";
        let mut big = CommandLlm::parse(cmd, Duration::from_secs(10)).unwrap();
        assert_eq!(big.complete("").unwrap().len(), 1_000_000);
    }
}
