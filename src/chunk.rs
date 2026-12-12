//! Pack prepared sentences inside one paragraph. Preserve every display word.
use crate::frontend::{Guide, Preparer, Speech};
use anyhow::{bail, Result};

const LIMIT: usize = 510;

pub fn terminal(text: &str) -> Option<char> {
    text.trim_end_matches(['"', '\'', '’', '”', ')', ']', '»'])
        .chars()
        .next_back()
}

fn sentence_end(word: &str) -> bool {
    match terminal(word) {
        Some('?' | '!' | '…') => true,
        Some('.') => {
            let word = word
                .trim_matches(['"', '“', '”', '(', ')'])
                .to_ascii_lowercase();
            !matches!(
                word.as_str(),
                "dr."
                    | "mr."
                    | "mrs."
                    | "ms."
                    | "prof."
                    | "sr."
                    | "jr."
                    | "st."
                    | "vs."
                    | "e.g."
                    | "i.e."
                    | "a.m."
                    | "p.m."
            ) && !word
                .split_terminator('.')
                .all(|s| s.len() == 1 && s.chars().all(char::is_alphabetic))
        }
        _ => false,
    }
}

// Prefer a clause near the middle when even a single sentence exceeds the cap.
fn cut(words: &[&str]) -> usize {
    let mid = words.len().div_ceil(2);
    (1..words.len())
        .filter(|&i| matches!(terminal(words[i - 1]), Some(',' | ';' | ':' | '—')))
        .min_by_key(|i| i.abs_diff(mid))
        .unwrap_or(mid)
}

fn prepare_sentence(
    words: &[&str],
    prep: &mut Preparer,
    chapter: usize,
    out: &mut Vec<(String, Speech)>,
) -> Result<()> {
    let mut pending = vec![words];
    while let Some(part) = pending.pop() {
        // Bound the text given to the frontend even on unpunctuated pages.
        if part.len() <= LIMIT {
            let speech = prep.prepare(part, chapter)?;
            if speech.phonemes.chars().count() <= LIMIT {
                out.push((part.join(" "), speech));
                continue;
            }
        }
        if part.len() == 1 {
            bail!(
                "single word exceeds model token limit: {}",
                part[0].chars().take(80).collect::<String>()
            );
        }
        let (left, right) = part.split_at(cut(part));
        pending.push(right);
        pending.push(left);
    }
    Ok(())
}

fn append(out: &mut Vec<(String, Speech)>, text: String, mut speech: Speech) {
    if let Some((prev, last)) = out.last_mut() {
        let shift = last.phonemes.chars().count() + 1;
        let new_turn = prev.ends_with(['”', '"', '»']) && text.starts_with(['“', '"', '«']);
        if !new_turn && shift + speech.phonemes.chars().count() <= LIMIT {
            let merged = match (&mut last.timing, &mut speech.timing) {
                (Guide::Weights(a), Guide::Weights(b)) => {
                    a.append(b);
                    true
                }
                (Guide::Spans(a), Guide::Spans(b)) => {
                    a.extend(b.iter().map(|(s, e)| (s + shift, e + shift)));
                    true
                }
                _ => false,
            };
            if merged {
                prev.push(' ');
                prev.push_str(&text);
                last.phonemes.push(' ');
                last.phonemes.push_str(&speech.phonemes);
                last.spoken.append(&mut speech.spoken);
                return;
            }
        }
    }
    out.push((text, speech));
}

pub fn pack(para: &str, prep: &mut Preparer, chapter: usize) -> Result<Vec<(String, Speech)>> {
    let words: Vec<_> = para.split_whitespace().collect();
    let mut start = 0;
    let mut sentences = vec![];
    for (i, w) in words.iter().enumerate() {
        if sentence_end(w) || i + 1 == words.len() {
            prepare_sentence(&words[start..=i], prep, chapter, &mut sentences)?;
            start = i + 1;
        }
    }
    let mut out = vec![];
    for (text, speech) in sentences {
        append(&mut out, text, speech);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boundaries_and_clauses() {
        assert!(!sentence_end("Dr.") && !sentence_end("U.S.") && !sentence_end("J."));
        assert!(sentence_end("here?”") && sentence_end("“Hello.”") && sentence_end("now!"));
        assert_eq!(cut(&["one,", "two", "three", "four"]), 1);
    }
    fn piece(s: &str, n: usize) -> Speech {
        Speech {
            spoken: vec![s.into()],
            phonemes: "a".repeat(n),
            timing: Guide::Spans(vec![(0, n)]),
        }
    }
    #[test]
    fn pack_by_exact_count_and_split_speakers() {
        let mut out = vec![];
        for (s, n) in [("a", 250), ("b", 259), ("“Hi.”", 5), ("“Bye.”", 6)] {
            append(&mut out, s.into(), piece(s, n));
        }
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].1.phonemes.len(), 510);
        out[0].1.validate(2).unwrap();
    }
}
