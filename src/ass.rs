//! Render timed words to an ASS read-along document (word-timed). Port of the MoonBit core `ass`.

use crate::timing::{fmt_time, Timed};
use anyhow::{ensure, Context, Result};

/// Read the karaoke dialect written by to_ass. A comma can be part of the text.
pub fn read_words(ass: &str) -> Result<Vec<Timed>> {
    fn centiseconds(stamp: &str) -> Result<u64> {
        let (h, rest) = stamp.trim().split_once(':').context("invalid ASS hours")?;
        let (m, rest) = rest.split_once(':').context("invalid ASS minutes")?;
        let (s, cs) = rest.split_once('.').context("invalid ASS seconds")?;
        let (h, m, s, cs) = (
            h.parse::<u64>()?,
            m.parse::<u64>()?,
            s.parse::<u64>()?,
            cs.parse::<u64>()?,
        );
        ensure!(
            h < 1_000_000 && m < 60 && s < 60 && cs < 100,
            "invalid ASS timestamp"
        );
        Ok(((h * 60 + m) * 60 + s) * 100 + cs)
    }
    let mut words: Vec<Timed> = Vec::new();
    for line in ass.lines().filter_map(|l| l.strip_prefix("Dialogue:")) {
        let mut fields = line.splitn(10, ',');
        let mut start = centiseconds(fields.nth(1).context("missing ASS start")?)?;
        let body = fields.nth(7).context("missing ASS text")?;
        ensure!(
            body.starts_with(r"{\kf"),
            "expected a Lector karaoke ASS track"
        );
        // Older Lector releases rounded each word separately, letting the sum
        // spill a few ticks into the next line. Trust the absolute line start.
        if let Some(last) = words.last_mut() {
            let boundary = start as f64 / 100.;
            if last.end_s > boundary && last.end_s <= boundary + 0.1 {
                last.end_s = boundary;
            }
        }
        for segment in body.split(r"{\kf").skip(1) {
            let (duration, text) = segment.split_once('}').context("bad ASS karaoke tag")?;
            let end = start
                .checked_add(duration.parse()?)
                .context("ASS duration overflow")?;
            words.push(Timed {
                text: text.trim().to_owned(),
                start_s: start as f64 / 100.,
                end_s: end as f64 / 100.,
            });
            start = end;
        }
    }
    ensure!(!words.is_empty(), "empty ASS track");
    Ok(words)
}

fn header(font: &str, size: u32) -> String {
    format!("[Script Info]\nScriptType: v4.00+\nPlayResX: 1280\nPlayResY: 720\nWrapStyle: 0\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Read,{font},{size},&H0000FFFF,&H80AAAAAA,&H00000000,&H64000000,0,0,0,0,100,100,0,0,1,2,1,2,80,80,60,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n")
}

pub(crate) fn escape(w: &str) -> String {
    w.chars()
        .map(|c| match c {
            '{' => '(',
            '}' => ')',
            '\n' | '\r' => ' ',
            '\\' => '\u{ff3c}',
            other => other,
        })
        .collect()
}

pub fn to_ass(groups: &[&[Timed]], font: &str, size: u32) -> String {
    let mut out = header(font, size);
    let cs = |sec: f64| (sec * 100.0).round() as i64;
    for line in groups {
        let end = line.last().unwrap().end_s;
        let mut body = String::new();
        for (i, word) in line.iter().enumerate() {
            if i > 0 {
                body.push(' ');
            }
            let next = line.get(i + 1).map_or(end, |w| w.start_s);
            let duration = cs(next) - cs(word.start_s);
            body.push_str(&format!("{{\\kf{duration}}}{}", escape(&word.text)));
        }
        out.push_str(&format!(
            "Dialogue: 0,{},{},Read,,0,0,0,,{}\n",
            fmt_time(line[0].start_s),
            fmt_time(end),
            body
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_karaoke_rounding_respects_the_next_absolute_start() {
        let words = read_words(
            r"Dialogue: 0,0:00:00.28,0:00:01.16,Read,,0,0,0,,{\kf43}Hello, {\kf45}world.
Dialogue: 0,0:00:01.14,0:00:01.55,Read,,0,0,0,,{\kf41}Next!",
        )
        .unwrap();
        assert_eq!(words[0].text, "Hello,");
        assert_eq!(words[1].end_s, 1.14);
        assert_eq!(words[2].start_s, 1.14);
        assert_eq!(words[2].end_s, 1.55);
    }
    #[test]
    fn absolute_rounding_and_hard_breaks() {
        let words =
            [(0., 0.016), (0.016, 0.032), (0.032, 0.05), (1., 2.)].map(|(start_s, end_s)| Timed {
                text: "hello".into(),
                start_s,
                end_s,
            });
        let groups = crate::timing::groups(&words, &[2], 12);
        assert_eq!(groups.len(), 3);
        assert_eq!(crate::timing::to_srt(&groups).matches("-->").count(), 3);
        let ass = to_ass(&groups, "Sans", 40);
        assert!(ass.contains("0:00:00.00,0:00:00.03"));
        assert!(ass.contains("{\\kf2}hello {\\kf1}hello"));
        let decoded = read_words(&ass).unwrap();
        assert_eq!(decoded.len(), 4);
        assert_eq!(decoded[1].end_s, 0.03);
        assert_eq!(decoded[3].start_s, 1.0);
    }
}
