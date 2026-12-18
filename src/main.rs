//! clipper: loudness-based highlight detection + 9:16 cutting, both by shelling out to ffmpeg. std-only.

mod rank;
mod transcript;
mod whisper;

use std::process::{exit, Command};
use std::time::Duration;

const USAGE: &str = "usage:\n  clipper detect <video> [--window SECS] [--top N] [--transcript FILE.srt | --whisper-model MODEL.bin | --faster-whisper MODEL [--save-transcript FILE.srt]] [--rank-cmd CMD [--candidates K] [--rank-timeout SECS]]\n  clipper cut <video> <start_secs> <end_secs> <out.mp4>";

/// Where `detect` gets the spoken text from.
enum Transcript<'a> {
    Srt(&'a str),
    Whisper {
        engine: whisper::Engine,
        model: &'a str,
        /// `--save-transcript`: where to keep the SRT, so later runs can pass `--transcript`.
        save: Option<&'a str>,
    },
}

#[derive(Debug, PartialEq)]
pub struct Clip {
    pub start: usize,
    pub end: usize,
    /// Mean momentary loudness of the window minus the whole video's median, in LU.
    pub score: f64,
    /// Transcript text overlapping the window, when a transcript was given.
    pub text: Option<String>,
    /// 0-10 LLM highlight score, when `--rank-cmd` was given.
    pub llm: Option<u8>,
    /// 1-based position in loudness order before the LLM reordered it, when `--rank-cmd` was given.
    pub loud_rank: Option<usize>,
}

/// Pulls (t, M) pairs from ffmpeg `ebur128=framelog=info` stderr lines like
/// `[Parsed_ebur128_0 @ 0x..] t: 0.299977   TARGET:-23 LUFS    M:-120.7 S:-120.7 ...`.
pub fn parse_ebur128(log: &str) -> Vec<(f64, f64)> {
    fn field(line: &str, key: &str) -> Option<f64> {
        let rest = &line[line.find(key)? + key.len()..];
        rest.split_whitespace().next()?.parse().ok()
    }
    log.lines()
        .filter_map(|l| Some((field(l, " t:")?, field(l, " M:")?)))
        .collect()
}

/// Loudest momentary value in each whole second; seconds with no sample get -120 (silence).
pub fn per_second(samples: &[(f64, f64)]) -> Vec<f64> {
    let len = samples
        .iter()
        .map(|&(t, _)| t as usize + 1)
        .max()
        .unwrap_or(0);
    let mut out: Vec<f64> = vec![-120.0; len];
    for &(t, m) in samples {
        let s = &mut out[t as usize];
        *s = (*s).max(m);
    }
    out
}

/// Greedy top-N non-overlapping windows by mean loudness above the median.
pub fn top_windows(loud: &[f64], window: usize, n: usize) -> Vec<Clip> {
    if window == 0 || loud.len() < window {
        return Vec::new();
    }
    let mut sorted = loud.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let median = sorted[sorted.len() / 2];
    let mut cands: Vec<Clip> = (0..=loud.len() - window)
        .map(|s| Clip {
            start: s,
            end: s + window,
            score: loud[s..s + window].iter().sum::<f64>() / window as f64 - median,
            text: None,
            llm: None,
            loud_rank: None,
        })
        .collect();
    cands.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut picked: Vec<Clip> = Vec::new();
    for c in cands {
        if picked.len() == n {
            break;
        }
        if picked.iter().all(|p| c.end <= p.start || c.start >= p.end) {
            picked.push(c);
        }
    }
    picked
}

/// JSON string literal for `s` (quotes, backslashes and control characters escaped).
fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn to_json(clips: &[Clip]) -> String {
    let items: Vec<String> = clips
        .iter()
        .map(|c| {
            let text = c
                .text
                .as_deref()
                .map(|t| format!(",\"text\":{}", json_str(t)))
                .unwrap_or_default();
            let llm = c.llm.map(|n| format!(",\"llm\":{n}")).unwrap_or_default();
            let loud = c
                .loud_rank
                .map(|n| format!(",\"loud_rank\":{n}"))
                .unwrap_or_default();
            format!(
                "{{\"start\":{},\"end\":{},\"score\":{:.2}{text}{llm}{loud}}}",
                c.start, c.end, c.score
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

/// ffmpeg args for a vertical 1080x1920 cut, center crop (keeps full width if already narrower than 9:16).
pub fn cut_args(video: &str, start: f64, end: f64, out: &str) -> Vec<String> {
    let dur = format!("{}", end - start);
    let ss = format!("{start}");
    [
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-ss",
        ss.as_str(),
        "-i",
        video,
        "-t",
        dur.as_str(),
        "-vf",
        "crop=min(iw\\,ih*9/16):ih,scale=1080:1920",
        "-c:v",
        "libx264",
        "-c:a",
        "aac",
        out,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn ffmpeg(args: &[String]) -> Result<std::process::Output, String> {
    Command::new("ffmpeg")
        .args(args)
        .output()
        .map_err(|e| format!("could not run ffmpeg: {e}"))
}

fn detect(
    video: &str,
    window: usize,
    top: usize,
    source: Option<Transcript>,
    rank_cmd: Option<&str>,
    candidates: Option<usize>,
    rank_timeout: Option<usize>,
) -> Result<String, String> {
    if rank_cmd.is_some() && source.is_none() {
        return Err(
            "--rank-cmd needs --transcript, --whisper-model or --faster-whisper: \
             the LLM ranks what was said"
                .into(),
        );
    }
    // The LLM rates `pool` loudness windows and the best `top` are kept, so a quieter but
    // better window can still make the cut.
    let pool = match candidates {
        None => top,
        Some(_) if rank_cmd.is_none() => return Err("--candidates needs --rank-cmd".into()),
        Some(k) if k < top => return Err(format!("--candidates {k} is less than --top {top}")),
        Some(k) => k,
    };
    if rank_timeout.is_some() && rank_cmd.is_none() {
        return Err("--rank-timeout needs --rank-cmd".into());
    }
    // Two minutes covers a cold model load on CPU; a hung server fails instead of hanging.
    let timeout = Duration::from_secs(rank_timeout.unwrap_or(120) as u64);
    let mut llm = rank_cmd
        .map(|c| rank::CommandLlm::parse(c, timeout).ok_or("--rank-cmd is empty"))
        .transpose()?;
    // Get the transcript first so a bad path fails before the slow loudness pass.
    let segments = source
        .map(|s| {
            let (name, src) = match s {
                Transcript::Srt(p) => (
                    p,
                    std::fs::read_to_string(p).map_err(|e| format!("could not read {p}: {e}"))?,
                ),
                Transcript::Whisper {
                    engine,
                    model,
                    save,
                } => {
                    let srt = whisper::transcribe(video, engine, model)?;
                    // Saved before parsing, so an SRT the parser rejects is still there to inspect.
                    if let Some(p) = save {
                        std::fs::write(p, &srt).map_err(|e| format!("could not write {p}: {e}"))?;
                    }
                    (engine.bin(), srt)
                }
            };
            transcript::parse_srt(&src).map_err(|e| format!("{name}: {e}"))
        })
        .transpose()?;
    let args: Vec<String> = [
        "-hide_banner",
        "-nostats",
        "-i",
        video,
        "-vn",
        "-af",
        "ebur128=framelog=info",
        "-f",
        "null",
        "-",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let out = ffmpeg(&args)?;
    let log = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return Err(format!("ffmpeg failed:\n{log}"));
    }
    let loud = per_second(&parse_ebur128(&log));
    let mut clips = top_windows(&loud, window, pool);
    if let Some(segs) = &segments {
        for c in &mut clips {
            c.text = Some(transcript::text_in(segs, c.start as f64, c.end as f64));
        }
    }
    if let Some(llm) = &mut llm {
        let started = std::time::Instant::now();
        rank::rank(llm, &mut clips)?;
        // stderr, so the JSON on stdout stays machine-readable.
        eprintln!(
            "llm: rated {} windows in {:.1}s",
            clips.len(),
            started.elapsed().as_secs_f64()
        );
    }
    clips.truncate(top);
    Ok(to_json(&clips))
}

fn run(args: &[String]) -> Result<(), String> {
    match args {
        [cmd, video, rest @ ..] if cmd.as_str() == "detect" => {
            let (mut window, mut top, mut source, mut rank_cmd) = (30, 5, None, None);
            let (mut candidates, mut rank_timeout, mut save_to) = (None, None, None);
            let mut it = rest.iter();
            while let Some(flag) = it.next() {
                let val = it.next().ok_or(USAGE)?;
                let num = || val.parse::<usize>().map_err(|_| USAGE.to_string());
                let mut set_source = |s| match source.replace(s) {
                    Some(_) => {
                        Err("give only one of --transcript, --whisper-model and --faster-whisper")
                    }
                    None => Ok(()),
                };
                match flag.as_str() {
                    "--window" => window = num()?,
                    "--top" => top = num()?,
                    "--transcript" => set_source(Transcript::Srt(val))?,
                    "--whisper-model" => set_source(Transcript::Whisper {
                        engine: whisper::Engine::Cpp,
                        model: val,
                        save: None,
                    })?,
                    "--faster-whisper" => set_source(Transcript::Whisper {
                        engine: whisper::Engine::Faster,
                        model: val,
                        save: None,
                    })?,
                    "--save-transcript" => save_to = Some(val.as_str()),
                    "--rank-cmd" => rank_cmd = Some(val.as_str()),
                    "--candidates" => candidates = Some(num()?),
                    "--rank-timeout" => rank_timeout = Some(num()?),
                    _ => return Err(USAGE.into()),
                }
            }
            // Attached after the loop so the flag may come before or after the engine flag.
            if save_to.is_some() {
                match &mut source {
                    Some(Transcript::Whisper { save, .. }) => *save = save_to,
                    _ => {
                        return Err(
                            "--save-transcript needs --whisper-model or --faster-whisper: \
                                    it keeps the transcript they make"
                                .into(),
                        )
                    }
                }
            }
            println!(
                "{}",
                detect(
                    video,
                    window,
                    top,
                    source,
                    rank_cmd,
                    candidates,
                    rank_timeout
                )?
            );
            Ok(())
        }
        [cmd, video, start, end, out] if cmd.as_str() == "cut" => {
            let (start, end): (f64, f64) = match (start.parse(), end.parse()) {
                (Ok(s), Ok(e)) if e > s && s >= 0.0 => (s, e),
                _ => return Err("start/end must be seconds with end > start >= 0".into()),
            };
            let o = ffmpeg(&cut_args(video, start, end, out))?;
            if !o.status.success() {
                return Err(format!(
                    "ffmpeg failed:\n{}",
                    String::from_utf8_lossy(&o.stderr)
                ));
            }
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("{e}");
        exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ebur128_log() {
        let log = "\
[Parsed_ebur128_0 @ 0x5ca2] t: 0.0999773  TARGET:-23 LUFS    M:-120.7 S:-120.7     I: -70.0 LUFS       LRA:   0.0 LU
some other ffmpeg line
[Parsed_ebur128_0 @ 0x5ca2] t: 1.5        TARGET:-23 LUFS    M: -18.2 S: -20.0     I: -19.0 LUFS       LRA:   0.0 LU";
        assert_eq!(parse_ebur128(log), vec![(0.0999773, -120.7), (1.5, -18.2)]);
    }

    #[test]
    fn buckets_per_second() {
        let s = [(0.1, -30.0), (0.9, -20.0), (2.5, -10.0)];
        assert_eq!(per_second(&s), vec![-20.0, -120.0, -10.0]);
    }

    #[test]
    fn picks_loud_non_overlapping_windows() {
        // Quiet baseline with spikes at 10..13 and 30..33.
        let mut loud = vec![-40.0; 50];
        loud[10..13].fill(-10.0);
        loud[30..33].fill(-15.0);
        let clips = top_windows(&loud, 3, 2);
        assert_eq!((clips[0].start, clips[0].end), (10, 13));
        assert_eq!((clips[1].start, clips[1].end), (30, 33));
        assert!((clips[0].score - 30.0).abs() < 1e-9);
        assert!(top_windows(&loud, 60, 2).is_empty());
    }

    #[test]
    fn json_and_cut_args() {
        assert_eq!(
            to_json(&[Clip {
                start: 1,
                end: 4,
                score: 2.5,
                text: None,
                llm: None,
                loud_rank: None,
            }]),
            r#"[{"start":1,"end":4,"score":2.50}]"#
        );
        let c = Clip {
            start: 0,
            end: 1,
            score: 0.0,
            text: Some("say \"gg\"\\\n\u{1}é".into()),
            llm: Some(8),
            loud_rank: Some(3),
        };
        assert_eq!(
            to_json(&[c]),
            r#"[{"start":0,"end":1,"score":0.00,"text":"say \"gg\"\\\n\u0001é","llm":8,"loud_rank":3}]"#
        );
        let a = cut_args("in.mp4", 1.5, 4.0, "out.mp4");
        assert_eq!(&a[4..10], &["-ss", "1.5", "-i", "in.mp4", "-t", "2.5"]);
        assert_eq!(a.last().unwrap(), "out.mp4");
    }

    #[test]
    fn detect_flag_conflicts_fail_before_ffmpeg() {
        let args = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        let both = run(&args(
            "detect v.mp4 --transcript t.srt --whisper-model m.bin",
        ));
        assert!(both.unwrap_err().contains("only one of"));
        let both = run(&args(
            "detect v.mp4 --faster-whisper tiny --transcript t.srt",
        ));
        assert!(both.unwrap_err().contains("only one of"));
        let unranked = run(&args("detect v.mp4 --rank-cmd cat"));
        assert!(unranked.unwrap_err().contains("--faster-whisper"));
        let pool = run(&args("detect v.mp4 --transcript t.srt --candidates 9"));
        assert_eq!(pool.unwrap_err(), "--candidates needs --rank-cmd");
        let small = run(&args(
            "detect v.mp4 --top 3 --transcript t.srt --rank-cmd cat --candidates 2",
        ));
        assert!(small.unwrap_err().contains("less than --top 3"));
        let timeout = run(&args("detect v.mp4 --rank-timeout 5"));
        assert_eq!(timeout.unwrap_err(), "--rank-timeout needs --rank-cmd");
        // Saving only makes sense for a transcript clipper made itself.
        for cmd in [
            "detect v.mp4 --save-transcript out.srt",
            "detect v.mp4 --transcript t.srt --save-transcript out.srt",
        ] {
            assert!(run(&args(cmd))
                .unwrap_err()
                .contains("--save-transcript needs"));
        }
    }
}
