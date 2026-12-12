//! Per-phoneme pred_dur -> per-word timestamps. Port of the MoonBit core
//! `timing` (align_words + fmt_time) and `assemble` (merge_timed).

use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct Timed {
    pub text: String,
    pub start_s: f64,
    pub end_s: f64,
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

// count phonemes ignoring spaces + stress marks (move between isolated/in-context)
pub fn stripped_len(s: &str) -> usize {
    s.chars()
        .filter(|&c| c != ' ' && c != '\u{02c8}' && c != '\u{02cc}')
        .count()
}

/// Robust word alignment: exact per-group pred_dur timeline, then place each
/// display word on it by cumulative phoneme-length proportion. An estimate for eSpeak.
pub fn align_words(
    words: &[String],
    weights: &[usize],
    phonemes: &str,
    pred_dur: &[i64],
) -> Vec<Timed> {
    let mut result = vec![];
    let w = words.len();
    if w == 0 || pred_dur.len() < 3 {
        return result;
    }
    let groups: Vec<&str> = phonemes.split_whitespace().collect();
    let g = groups.len();
    if g == 0 {
        return result;
    }

    // exact per-group [start,end] via the kokoro join magic (half-frames, -3 BOS)
    let magic = 80.0f64;
    let base = pred_dur[0] - 3;
    let mut left: i64 = 2 * if base > 0 { base } else { 0 };
    let mut right = left;
    let mut i = 1usize;
    let mut gstart = vec![0f64; g];
    let mut gend = vec![0f64; g];
    let mut timed = 0usize;
    for gi in 0..g {
        if i >= pred_dur.len() - 1 {
            break;
        }
        let glen = char_len(groups[gi]);
        let j = i + glen;
        if j >= pred_dur.len() {
            break;
        }
        let s = left as f64 / magic;
        let dur: i64 = pred_dur[i..j].iter().sum();
        let has_space = gi < g - 1;
        let space = if has_space { pred_dur[j] } else { 0 };
        left = right + 2 * dur + space;
        let e = left as f64 / magic;
        right = left + space;
        i = j + if has_space { 1 } else { 0 };
        gstart[gi] = s;
        gend[gi] = e;
        timed += 1;
    }
    if timed == 0 {
        return result;
    }
    for k in timed..g {
        gstart[k] = gend[timed - 1];
        gend[k] = gend[timed - 1];
    }

    // cumulative stripped-phoneme weights for the time axis
    let mut gcum = vec![0f64; g];
    let mut gw = vec![0f64; g];
    let mut gtot = 0f64;
    for gi in 0..g {
        let l = stripped_len(groups[gi]) as f64;
        let lw = if l > 0.0 { l } else { 1.0 };
        gw[gi] = lw;
        gtot += lw;
        gcum[gi] = gtot;
    }
    let mut wcum = vec![0f64; w + 1];
    let mut wtot = 0f64;
    for wi in 0..w {
        let l = weights[wi] as f64;
        wtot += if l > 0.0 { l } else { 1.0 };
        wcum[wi + 1] = wtot;
    }
    if wtot == 0.0 {
        return result;
    }

    let time_at = |p: f64| -> f64 {
        if p <= 0.0 {
            return gstart[0];
        }
        for gi in 0..g {
            if p <= gcum[gi] || gi == g - 1 {
                let gsp = gcum[gi] - gw[gi];
                let frac = ((p - gsp) / gw[gi]).clamp(0.0, 1.0);
                return gstart[gi] + frac * (gend[gi] - gstart[gi]);
            }
        }
        gend[g - 1]
    };
    for wi in 0..w {
        let p0 = wcum[wi] / wtot * gtot;
        let p1 = wcum[wi + 1] / wtot * gtot;
        result.push(Timed {
            text: words[wi].clone(),
            start_s: time_at(p0),
            end_s: time_at(p1),
        });
    }
    result
}

/// Misaki carries each written word's exact input range, including any spaces
/// inside expansions. Split only the spaces *between* display words in half.
pub fn from_spans(words: &[String], spans: &[(usize, usize)], durations: &[i64]) -> Vec<Timed> {
    let mut left = 2 * (durations[0] - 3).max(0);
    let mut right = left;
    words
        .iter()
        .zip(spans)
        .map(|(text, &(a, b))| {
            let start = left;
            let frames: i64 = durations[a + 1..=b].iter().sum();
            let space = if b + 2 < durations.len() {
                durations[b + 1]
            } else {
                0
            };
            left = right + 2 * frames + space;
            right = left + space;
            Timed {
                text: text.clone(),
                start_s: start as f64 / 80.,
                end_s: left as f64 / 80.,
            }
        })
        .collect()
}

#[test]
fn multiword_replacement_has_one_highlight() {
    let t = from_spans(
        &["API".into(), "here".into()],
        &[(0, 3), (4, 5)],
        &[5, 2, 2, 4, 2, 3, 6],
    );
    assert_eq!(t[0].start_s, 0.05);
    assert_eq!(t[0].end_s, 0.275);
    assert_eq!(t[1].start_s, t[0].end_s);
    assert_eq!(t[1].end_s, 0.375);
}

/// Format seconds as an ASS "H:MM:SS.cc" timestamp.
pub fn fmt_time(t: f64) -> String {
    let total_cs = (t * 100.0 + 0.5) as i64;
    let h = total_cs / 360000;
    let rem = total_cs % 360000;
    let m = rem / 6000;
    let rem2 = rem % 6000;
    let s = rem2 / 100;
    let cs = rem2 % 100;
    format!("{h}:{m:02}:{s:02}.{cs:02}")
}

/// All subtitle formats share the same hard boundaries.
pub fn groups<'a>(words: &'a [Timed], breaks: &[usize], max_words: usize) -> Vec<&'a [Timed]> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, w) in words.iter().enumerate() {
        let n = i + 1 - start;
        let stop = w
            .text
            .trim_end_matches(['"', '\'', '”', '’', ')', ']'])
            .ends_with(['.', '!', '?', ':', ';']);
        if n >= max_words
            || (stop && n >= 4)
            || breaks.binary_search(&(i + 1)).is_ok()
            || words
                .get(i + 1)
                .is_none_or(|next| next.start_s - w.end_s >= 0.75)
        {
            lines.push(&words[start..=i]);
            start = i + 1;
        }
    }
    lines
}

/// Conventional grouped subtitles, useful outside ASS-capable players.
pub fn to_srt(groups: &[&[Timed]]) -> String {
    let stamp = |seconds: f64| {
        let ms = (seconds.max(0.0) * 1000.0).round() as u64;
        format!(
            "{:02}:{:02}:{:02},{:03}",
            ms / 3600000,
            ms / 60000 % 60,
            ms / 1000 % 60,
            ms % 1000
        )
    };
    let mut out = String::new();
    for (i, words) in groups.iter().enumerate() {
        let text = words
            .iter()
            .map(|w| w.text.replace(['\n', '\r'], " "))
            .collect::<Vec<_>>()
            .join(" ");
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            stamp(words[0].start_s),
            stamp(words.last().unwrap().end_s),
            text
        ));
    }
    out
}
