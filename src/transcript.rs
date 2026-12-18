//! Transcript input for M2. Reads SubRip (`.srt`), which whisper.cpp (`-osrt`) and most
//! faster-whisper front ends write, and slices it to a clip's time range.

#[derive(Debug, PartialEq)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// `HH:MM:SS,mmm` (SRT) or `HH:MM:SS.mmm` to seconds.
fn parse_timestamp(s: &str) -> Option<f64> {
    let mut parts = s.trim().split(':');
    let (h, m, sec) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    let sec: f64 = sec.replace(',', ".").parse().ok()?;
    (m < 60 && (0.0..60.0).contains(&sec))
        .then(|| f64::from(h) * 3600.0 + f64::from(m) * 60.0 + sec)
}

/// Parses SRT cues. Each cue is an optional index line, a `start --> end` line, then text
/// lines (joined with spaces). Cues with no text are dropped; a malformed timing line is an
/// error that names the cue, because silently losing speech would skew ranking later.
pub fn parse_srt(src: &str) -> Result<Vec<Segment>, String> {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let mut out = Vec::new();
    let mut lines = src.lines().map(str::trim).peekable();
    let mut cue = 0;
    loop {
        // Skip blank lines between cues.
        while lines.next_if(|l| l.is_empty()).is_some() {}
        let Some(mut line) = lines.next() else { break };
        cue += 1;
        if !line.contains("-->") {
            line = lines.next().unwrap_or_default();
        }
        let timing = line
            .split_once("-->")
            .and_then(|(a, b)| {
                // Some writers append cue settings after the end time.
                let b = b.split_whitespace().next()?;
                Some((parse_timestamp(a)?, parse_timestamp(b)?))
            })
            .filter(|(s, e)| e >= s);
        let Some((start, end)) = timing else {
            return Err(format!("srt cue {cue}: bad timing line {line:?}"));
        };
        let text: Vec<&str> = std::iter::from_fn(|| lines.next_if(|l| !l.is_empty())).collect();
        if !text.is_empty() {
            out.push(Segment {
                start,
                end,
                text: text.join(" "),
            });
        }
    }
    Ok(out)
}

/// Text of every segment that overlaps `[start, end)`, in order, joined with spaces.
pub fn text_in(segments: &[Segment], start: f64, end: f64) -> String {
    segments
        .iter()
        .filter(|s| s.start < end && s.end > start)
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHISPER_SRT: &str = "\u{feff}1\r\n00:00:00,000 --> 00:00:02,500\r\n Hello chat.\r\n\r\n2\r\n00:00:02,500 --> 00:00:05,000\r\n No way,\r\n that's insane!\r\n\r\n3\r\n00:01:00,000 --> 00:01:01,000\r\n\r\n";

    #[test]
    fn parses_whisper_style_srt() {
        let segs = parse_srt(WHISPER_SRT).unwrap();
        assert_eq!(
            segs,
            vec![
                Segment {
                    start: 0.0,
                    end: 2.5,
                    text: "Hello chat.".into()
                },
                Segment {
                    start: 2.5,
                    end: 5.0,
                    text: "No way, that's insane!".into()
                },
            ]
        );
    }

    #[test]
    fn accepts_missing_index_dot_millis_and_cue_settings() {
        let segs = parse_srt("01:02:03.250 --> 01:02:04.000 align:start\nhi\n").unwrap();
        assert_eq!(
            segs,
            vec![Segment {
                start: 3723.25,
                end: 3724.0,
                text: "hi".into()
            }]
        );
        assert_eq!(parse_srt("").unwrap(), vec![]);
    }

    #[test]
    fn rejects_bad_timing() {
        assert!(parse_srt("1\n00:00:01,000 -> 00:00:02,000\nx\n")
            .unwrap_err()
            .contains("cue 1"));
        assert!(parse_srt("1\n00:00:03,000 --> 00:00:02,000\nx\n").is_err());
        assert!(parse_srt("1\n00:61:00,000 --> 00:62:00,000\nx\n").is_err());
        assert!(parse_timestamp("1:2").is_none());
    }

    #[test]
    fn slices_text_by_overlap() {
        let segs = parse_srt(WHISPER_SRT).unwrap();
        assert_eq!(
            text_in(&segs, 0.0, 10.0),
            "Hello chat. No way, that's insane!"
        );
        // Touching at the boundary is not overlap.
        assert_eq!(text_in(&segs, 2.5, 3.0), "No way, that's insane!");
        assert_eq!(text_in(&segs, 5.0, 60.0), "");
    }
}
