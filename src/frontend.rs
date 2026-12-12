//! Convert display words to model input once, before creating the checkpoint.
use anyhow::{ensure, Context, Result};
use misaki_rs::{fallback::FallbackError, Fallback, Language, G2P};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Clone, Copy, Debug, PartialEq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Frontend {
    Espeak,
    Misaki,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Speech {
    /// One entry per displayed word, even for multiword replacements.
    pub spoken: Vec<String>,
    pub phonemes: String,
    pub timing: Guide,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Guide {
    /// Half-open character ranges in the exact input, excluding BOS and EOS.
    Spans(Vec<(usize, usize)>),
    /// Approximation for eSpeak, which can merge words or expand numbers.
    Weights(Vec<usize>),
    Pause,
}

impl Speech {
    pub fn validate(&self, count: usize) -> Result<()> {
        let n = self.phonemes.chars().count();
        ensure!(
            count > 0 && self.spoken.len() == count && n <= 510,
            "invalid word or token count"
        );
        match &self.timing {
            Guide::Pause => ensure!(n == 0, "unexpected pause tokens"),
            Guide::Weights(ws) => ensure!(n > 0 && ws.len() == count, "invalid timing weights"),
            Guide::Spans(ranges) => {
                ensure!(ranges.len() == count && n > 0, "invalid word span count");
                let mut at = 0;
                for &(a, b) in ranges {
                    ensure!(a == at && b > a && b <= n, "invalid model token span");
                    at = b + 1;
                }
                ensure!(at == n + 1, "incomplete model token spans");
            }
        }
        Ok(())
    }
}

pub struct Preparer {
    vocab: HashMap<char, i64>,
    lang: String,
    misaki: Option<G2P>,
    pronunciations: HashMap<String, String>,
    weights: HashMap<String, usize>,
    warned: HashSet<char>,
}

fn phonemize(text: &str, lang: &str) -> Result<String> {
    // Text must never be interpreted as espeak options. stdin also avoids ARG_MAX.
    let mut child = Command::new("espeak-ng")
        .args(["-q", "--ipa", "-b", "1", "-v", lang, "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("run espeak-ng (is it installed?)")?;
    let mut stdin = child.stdin.take().context("open espeak stdin")?;
    // Drain output concurrently with writing: large passages can fill both pipes.
    // eSpeak NG 1.52 may drop a final multibyte character at EOF even with
    // explicit UTF-8 input. Give its line reader an ASCII terminator.
    let text = format!("{text}\n");
    let writer = std::thread::spawn(move || stdin.write_all(text.as_bytes()));
    let out = child.wait_with_output()?;
    let write_result = writer
        .join()
        .map_err(|_| anyhow::anyhow!("espeak stdin writer failed"))?;
    anyhow::ensure!(
        out.status.success(),
        "espeak-ng failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    write_result.context("write text to espeak-ng")?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" "))
}

fn replace_words(text: &str, map: &HashMap<String, String>) -> String {
    text.split_whitespace()
        .map(|word| {
            if let Some(value) = map.get(word) {
                return value.clone();
            }
            let core = word.trim_matches(|c: char| !c.is_alphanumeric());
            if let Some(value) = map.get(core) {
                let start = word.find(core).unwrap_or(0);
                format!("{}{}{}", &word[..start], value, &word[start + core.len()..])
            } else {
                word.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Misaki can send an entire timestamp to eSpeak as one unknown word,
/// which may read the colon literally. Keep the expansion in one display span.
fn clock_word(word: &str) -> Option<String> {
    let time = word.trim_matches(['“', '”', '"', '(', ')', ',', '.', ';', '?', '!']);
    let (hour, minute) = time.split_once(':')?;
    if !(1..=2).contains(&hour.len())
        || minute.len() != 2
        || !time.chars().all(|c| c.is_ascii_digit() || c == ':')
    {
        return None;
    }
    let hour: u8 = hour.parse().ok()?;
    let minute: u8 = minute.parse().ok()?;
    if hour > 23 || minute > 59 {
        return None;
    }
    let spoken = match minute {
        0 => format!("{hour} o'clock"),
        1..=9 => format!("{hour} oh {minute}"),
        _ => format!("{hour} {minute}"),
    };
    Some(word.replacen(time, &spoken, 1))
}

impl Preparer {
    pub fn new(tokenizer: &Path, lang: &str, frontend: Frontend) -> Result<Self> {
        let data: serde_json::Value = serde_json::from_slice(&std::fs::read(tokenizer)?)?;
        let vocab: HashMap<char, i64> =
            serde_json::from_value(data["model"]["vocab"].clone()).context("invalid tokenizer")?;
        ensure!(vocab.contains_key(&' '), "missing space token");
        let misaki = match frontend {
            Frontend::Espeak => None,
            Frontend::Misaki => {
                let language = match lang {
                    "en-us" => Language::EnglishUS,
                    "en-gb" | "en" => Language::EnglishGB,
                    _ => anyhow::bail!("--frontend misaki requires en-us or en-gb"),
                };
                Some(G2P::with_fallback(
                    language,
                    Some(Box::new(EnglishFallback(lang.into()))),
                ))
            }
        };
        Ok(Self {
            vocab,
            lang: lang.into(),
            misaki,
            weights: HashMap::new(),
            pronunciations: HashMap::new(),
            warned: HashSet::new(),
        })
    }
    pub fn set_pronunciations(&mut self, path: &std::path::Path) -> Result<()> {
        let map: HashMap<String, String> = serde_json::from_slice(&std::fs::read(path)?)
            .context("pronunciations must be a JSON object of written word -> spoken text")?;
        for (key, value) in &map {
            anyhow::ensure!(
                !key.is_empty()
                    && !key.chars().any(char::is_whitespace)
                    && !value.trim().is_empty(),
                "pronunciation keys must be single words and values must be nonempty"
            );
        }
        self.pronunciations = map
            .into_iter()
            .map(|(key, value)| (key, value.split_whitespace().collect::<Vec<_>>().join(" ")))
            .collect();
        self.weights.clear();
        Ok(())
    }

    pub fn ids(&self, speech: &Speech) -> Result<Vec<i64>> {
        speech
            .phonemes
            .chars()
            .map(|c| {
                self.vocab
                    .get(&c)
                    .copied()
                    .with_context(|| format!("unknown model symbol {c:?}"))
            })
            .collect()
    }

    fn filter(&mut self, raw: &str, chapter: usize, text: &str) -> String {
        raw.chars()
            .filter(|c| {
                if self.vocab.contains_key(c) {
                    return true;
                }
                if self.warned.insert(*c) {
                    eprintln!(
                        "warning: chapter {chapter}, unsupported symbol {c:?} near ‘{}’ (omitted)",
                        text.chars().take(65).collect::<String>()
                    );
                }
                false
            })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn prepare(&mut self, words: &[&str], chapter: usize) -> Result<Speech> {
        let spoken: Vec<_> = words
            .iter()
            .map(|w| {
                let replacement = replace_words(w, &self.pronunciations);
                if self.misaki.is_some() && replacement == *w {
                    clock_word(w).unwrap_or(replacement)
                } else {
                    replacement
                }
            })
            .collect();
        let text = spoken.join(" ");
        if text.chars().all(|c| {
            c.is_whitespace() || matches!(c, '*' | '—' | '–' | '-' | '.' | '…' | '•' | '⁂' | '_')
        }) {
            return Ok(Speech {
                spoken,
                phonemes: String::new(),
                timing: Guide::Pause,
            });
        }
        if let Some(g) = &self.misaki {
            let (_, tokens) = g.g2p(&text)?;
            // Subtokens like punctuation share their word's display span. A
            // replacement like "A P I" consumes several spoken words.
            let mut groups = Vec::new();
            let mut current = String::new();
            for token in tokens {
                if let Some(ph) = token.phonemes {
                    current.push_str(&ph);
                } else {
                    eprintln!(
                        "warning: chapter {chapter}, unresolved word {:?}, using eSpeak",
                        token.text
                    );
                    current.push('❓');
                }
                if !token.whitespace.is_empty() {
                    groups.push(std::mem::take(&mut current));
                }
            }
            groups.push(current);
            if groups.len() == text.split_whitespace().count()
                && !groups.iter().any(|g| g.contains('❓'))
            {
                let mut phones = String::new();
                let mut spans = Vec::new();
                let mut groups = groups.into_iter();
                let mut offset = 0;
                for word in &spoken {
                    let ph = groups
                        .by_ref()
                        .take(word.split_whitespace().count())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let ph = self.filter(&ph, chapter, word);
                    if ph.is_empty() {
                        break;
                    }
                    if !phones.is_empty() {
                        phones.push(' ');
                        offset += 1;
                    }
                    let start = offset;
                    offset += ph.chars().count();
                    spans.push((start, offset));
                    phones.push_str(&ph);
                }
                if spans.len() == words.len() {
                    return Ok(Speech {
                        spoken,
                        phonemes: phones,
                        timing: Guide::Spans(spans),
                    });
                }
            }
            eprintln!("warning: chapter {chapter}, ambiguous Misaki word boundaries near ‘{}’, using eSpeak estimates",text.chars().take(65).collect::<String>());
        }
        let mut phonemes = self.filter(&phonemize(&text, &self.lang)?, chapter, &text);
        if phonemes.is_empty() && !text.chars().any(char::is_alphanumeric) {
            return Ok(Speech {
                spoken,
                phonemes,
                timing: Guide::Pause,
            });
        }
        ensure!(!phonemes.is_empty(), "no speakable phonemes for {text:?}");
        // eSpeak's IPA output lacks sentence punctuation.
        if let Some(end @ ('.' | '?' | '!' | '…')) = crate::chunk::terminal(&text) {
            if self.vocab.contains_key(&end) {
                phonemes.push(end);
            }
        }
        let mut weights = Vec::with_capacity(spoken.len());
        for word in &spoken {
            if let Some(&n) = self.weights.get(word) {
                weights.push(n);
                continue;
            }
            let ph = self.filter(&phonemize(word, &self.lang)?, chapter, word);
            let n = crate::timing::stripped_len(&ph).max(1);
            self.weights.insert(word.clone(), n);
            weights.push(n);
        }
        Ok(Speech {
            spoken,
            phonemes,
            timing: Guide::Weights(weights),
        })
    }
}

// Reuse the installed UTF-8 eSpeak executable for unfamiliar English words.
// This avoids linking a second bundled eSpeak and its native audio libraries.
struct EnglishFallback(String);
impl Fallback for EnglishFallback {
    fn phonemize(&self, word: &str) -> std::result::Result<String, FallbackError> {
        if matches!(word, ":" | ";" | "," | "." | "?" | "!" | "—" | "…") {
            return Ok(word.into());
        }
        let mut p = phonemize(word, &self.0).map_err(|e| FallbackError::Espeak {
            word: word.into(),
            error: e.to_string(),
        })?;
        for (from, to) in [
            ("aɪ", "I"),
            ("aʊ", "W"),
            ("dʒ", "ʤ"),
            ("eɪ", "A"),
            ("tʃ", "ʧ"),
            ("ɔɪ", "Y"),
            ("ɚ", "əɹ"),
            ("ɾ", "T"),
            ("ʔ", "t"),
            ("ɐ", "ə"),
            ("l̩", "ᵊl"),
            ("n̩", "ᵊn"),
        ] {
            p = p.replace(from, to);
        }
        Ok(if self.0 == "en-us" {
            p.replace("oʊ", "O").replace("ɜː", "ɜɹ").replace('ː', "")
        } else {
            p.replace("əʊ", "Q").replace("eə", "ɛː").replace("iə", "ɪə")
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_clock_words_conservatively() {
        assert_eq!(clock_word("“6:45,”").unwrap(), "“6 45,”");
        assert_eq!(clock_word("09:05").unwrap(), "9 oh 5");
        for word in ["6:2", "24:00", "5:60", "a6:45", "6:45:01"] {
            assert!(clock_word(word).is_none());
        }
    }
    #[test]
    #[ignore = "requires espeak-ng for fallback"]
    fn english_spans_follow_display_words() {
        let d = tempfile::tempdir().unwrap();
        let tokenizer = d.path().join("tokens");
        let vocab: HashMap<_, _> = (0..=0x2100)
            .filter_map(|i| char::from_u32(i).map(|c| (c, i)))
            .collect();
        std::fs::write(
            &tokenizer,
            serde_json::json!({"model":{"vocab":vocab}}).to_string(),
        )
        .unwrap();
        assert!(Preparer::new(&tokenizer, "es", Frontend::Misaki).is_err());
        for language in ["en-gb", "en-us"] {
            let mut prep = Preparer::new(&tokenizer, language, Frontend::Misaki).unwrap();
            prep.pronunciations.insert("API".into(), "A P I".into());
            for sentence in [
                "At 6:45 a.m., Dr. Reed left.",
                "“I read it twice.”",
                "What did you read?",
                "On July 4, 1998, the API changed.",
            ] {
                let words: Vec<_> = sentence.split_whitespace().collect();
                let speech = prep.prepare(&words, 1).unwrap();
                speech.validate(words.len()).unwrap();
                assert!(matches!(speech.timing, Guide::Spans(_)), "{speech:?}");
                if sentence.contains("API") {
                    assert!(speech.spoken.iter().any(|w| w == "A P I"));
                } else if sentence.contains("6:45") {
                    assert_eq!(speech.spoken[1], "6 45");
                    assert!(!speech.phonemes.contains("Qlən"));
                } else if sentence.contains("twice") {
                    assert!(speech.phonemes.contains("ɹˈɛd"), "{speech:?}");
                }
            }
            assert!(matches!(
                prep.prepare(&["***"], 1).unwrap().timing,
                Guide::Pause
            ));
        }
    }
    #[test]
    fn pronunciations_preserve_punctuation_and_case() {
        let map = HashMap::from([
            ("Ada".into(), "Ay dah".into()),
            ("API".into(), "A P I".into()),
        ]);
        assert_eq!(
            replace_words("Ada, uses (API). ada", &map),
            "Ay dah, uses (A P I). ada"
        );
    }
    #[test]
    #[ignore = "requires espeak-ng; CI runs ignored tool tests separately"]
    fn option_shaped_text_cannot_write_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("must-not-exist");
        let text = format!("--phonout={}", target.display());
        let phonemes = phonemize(&text, "en-gb").unwrap();
        assert!(!phonemes.is_empty());
        assert!(!target.exists());
    }
    #[test]
    #[ignore = "requires espeak-ng; CI runs ignored tool tests separately"]
    fn invalid_language_is_an_error() {
        assert!(phonemize("hello", "lector-nonexistent-language").is_err());
    }
    #[test]
    #[ignore = "requires espeak-ng"]
    fn utf8_endings() {
        for s in [
            "“I read it twice.”",
            "“Yes?”",
            "café",
            "Sam…",
            "He said, “Yes.”",
            "naïve café",
        ] {
            assert_eq!(
                phonemize(s, "en-gb").unwrap(),
                phonemize(&format!("{s}\n"), "en-gb").unwrap(),
                "{s}"
            );
        }
        assert_eq!(
            phonemize("“Yes.”", "en-gb").unwrap(),
            phonemize("Yes.", "en-gb").unwrap()
        );
        assert_ne!(
            phonemize("café", "en-gb").unwrap(),
            phonemize("caf", "en-gb").unwrap()
        );
    }
}
