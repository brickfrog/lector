//! Book selection, prepared speech and the persistent synthesis contract.
use crate::{
    checkpoint, chunk, fmt_dur,
    frontend::{Frontend, Guide, Preparer, Speech},
    source::{self, Block},
    RenderArgs, WPM,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

const VERSION: u32 = 4;
#[derive(Serialize, Deserialize)]
pub struct Passage {
    pub chapter: usize,
    pub paragraph: usize,
    pub first_word: usize,
    pub speech: Speech,
}

#[derive(Serialize, Deserialize)]
pub struct Plan {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    pub identity: Vec<String>,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub frontend: Option<Frontend>,
    pub units: Vec<String>,
    #[serde(default)]
    pub prepared: Vec<Passage>,
    pub chapters: Vec<(usize, String)>,
    pub title: Option<String>,
    pub author: Option<String>,
    #[serde(default)]
    pub voice: String,
    #[serde(default)]
    pub lang: String,
}

impl Plan {
    pub fn is_current(&self) -> bool {
        self.version == VERSION
    }
    pub fn is_pause(&self, i: usize) -> bool {
        self.prepared
            .get(i)
            .is_some_and(|p| matches!(p.speech.timing, Guide::Pause))
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.units.is_empty()
                && self.chapters.first().is_some_and(|c| c.0 == 0)
                && self.chapters.iter().all(|c| c.0 < self.units.len())
                && self.chapters.windows(2).all(|pair| pair[0].0 < pair[1].0),
            "checkpoint has invalid chapter boundaries"
        );
        if self.version == 0 {
            ensure!(
                self.prepared.is_empty() && self.engine.is_empty(),
                "invalid legacy plan"
            );
            return Ok(());
        }
        ensure!(
            self.is_current()
                && self.prepared.len() == self.units.len()
                && !self.engine.is_empty()
                && self.frontend.is_some(),
            "unsupported or incomplete checkpoint plan"
        );
        for (unit, p) in self.units.iter().zip(&self.prepared) {
            p.speech.validate(unit.split_whitespace().count())?;
        }
        Ok(())
    }

    /// Location and the whole dictionary do not affect already-prepared speech.
    /// Display words and timing guides do, because the cached cues are reused too.
    pub fn unit_key(&self, i: usize) -> Result<String> {
        Ok(checkpoint::hash(&serde_json::to_vec(&(
            &self.engine,
            &self.units[i],
            &self.prepared[i].speech,
        ))?))
    }
}

pub fn list_units(checkpoint: &std::path::Path) -> Result<()> {
    let plan: Plan = serde_json::from_slice(&std::fs::read(checkpoint.join("plan.json"))?)?;
    plan.validate()?;
    ensure!(
        plan.is_current(),
        "legacy checkpoint has no prepared passages"
    );
    for (i, (passage, text)) in plan.prepared.iter().zip(&plan.units).enumerate() {
        let method = match passage.speech.timing {
            Guide::Pause => "pause",
            Guide::Spans(_) => "spans",
            Guide::Weights(_) => "estimated",
        };
        println!(
            "{}  chapter {} paragraph {} word {}  [{method}]  {text}",
            i + 1,
            passage.chapter,
            passage.paragraph,
            passage.first_word
        );
    }
    Ok(())
}

pub struct Chapter {
    pub number: usize,
    title: String,
    pub paras: Vec<String>,
}

/// Group blocks into chapters: h1/h2 break chapters (and are narrated),
/// minor headings just narrate.
fn collect_chapters(blocks: Vec<Block>) -> Vec<(String, Vec<String>)> {
    let mut chapters: Vec<(String, Vec<String>)> = vec![];
    let mut cur_title = String::new();
    let mut cur: Vec<String> = vec![];
    for b in blocks {
        match b {
            Block::Chapter(t) => {
                if !cur.is_empty() {
                    chapters.push((std::mem::take(&mut cur_title), std::mem::take(&mut cur)));
                }
                cur_title = t;
            }
            Block::Heading(level, t) if level <= 2 => {
                if !cur.is_empty() {
                    chapters.push((std::mem::take(&mut cur_title), std::mem::take(&mut cur)));
                }
                cur_title = t.clone();
                cur.push(t); // narrate the heading too
            }
            Block::Heading(_, t) => cur.push(t),
            Block::Para(p) => cur.push(p),
        }
    }
    if !cur.is_empty() {
        chapters.push((cur_title, cur));
    }
    chapters
}

pub fn selection(
    spec: &str,
    count: usize,
    kind: &str,
) -> Result<std::collections::BTreeSet<usize>> {
    let mut set = std::collections::BTreeSet::new();
    for item in spec.split(',') {
        let item = item.trim();
        let (a, b) = item.split_once('-').unwrap_or((item, item));
        let a: usize = a
            .parse()
            .with_context(|| format!("{kind} selection must use numbers or ranges, e.g. 2-5,8"))?;
        let b: usize = b.parse().with_context(|| format!("invalid {kind} range"))?;
        anyhow::ensure!(
            a > 0 && a <= b && b <= count,
            "{kind} range {item} is outside 1-{count}"
        );
        set.extend(a..=b);
    }
    Ok(set)
}

pub fn select(
    blocks: Vec<Block>,
    include: Option<&str>,
    exclude: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<Chapter>> {
    let chapters = collect_chapters(blocks);
    let count = chapters.len();
    let keep = include
        .map(|s| selection(s, count, "chapter"))
        .transpose()?;
    let omit = exclude
        .map(|s| selection(s, count, "chapter"))
        .transpose()?
        .unwrap_or_default();
    let mut remaining = limit.unwrap_or(usize::MAX);
    let mut result = vec![];
    for (i, (title, paras)) in chapters.into_iter().enumerate() {
        let number = i + 1;
        if remaining == 0 {
            break;
        }
        if omit.contains(&number) || keep.as_ref().is_some_and(|set| !set.contains(&number)) {
            continue;
        }
        let mut chosen = vec![];
        for para in paras {
            if remaining == 0 {
                break;
            }
            let words: Vec<_> = para.split_whitespace().take(remaining).collect();
            if words.is_empty() {
                continue;
            }
            remaining -= words.len();
            chosen.push(words.join(" "));
        }
        if !chosen.is_empty() {
            result.push(Chapter {
                number,
                title,
                paras: chosen,
            });
        }
    }
    ensure!(!result.is_empty(), "no readable chapters selected");
    Ok(result)
}

fn selected(blocks: Vec<Block>, cli: &RenderArgs) -> Result<Vec<Chapter>> {
    select(
        blocks,
        cli.chapters.as_deref(),
        cli.exclude_chapters.as_deref(),
        cli.preview_words,
    )
}

pub fn compute(
    input: &str,
    prep: &mut Preparer,
    cli: &RenderArgs,
    identity: Vec<String>,
    engine: String,
) -> Result<Plan> {
    let doc = source::load(input, cli.pdf_outline_depth)?;
    let chapters = selected(doc.blocks, cli)?;
    let mut plan = Plan {
        version: VERSION,
        identity,
        engine,
        units: vec![],
        prepared: vec![],
        chapters: vec![],
        title: doc.title,
        author: doc.author,
        voice: cli.voice.clone(),
        lang: cli.language().into(),
        frontend: Some(cli.frontend()),
    };
    for chapter in chapters {
        let name = if chapter.title.is_empty() {
            plan.title.clone().unwrap_or_else(|| "Start".into())
        } else {
            chapter.title
        };
        plan.chapters.push((plan.units.len(), name));
        for (i, para) in chapter.paras.iter().enumerate() {
            let mut first_word = 1;
            for (text, speech) in chunk::pack(para, prep, chapter.number).with_context(|| {
                format!(
                    "chapter {}, paragraph {} near ‘{}’",
                    chapter.number,
                    i + 1,
                    para.chars().take(65).collect::<String>()
                )
            })? {
                let count = speech.spoken.len();
                plan.units.push(text);
                plan.prepared.push(Passage {
                    chapter: chapter.number,
                    paragraph: i + 1,
                    first_word,
                    speech,
                });
                first_word += count;
            }
        }
    }
    plan.validate()?;
    println!(
        "{} chapters -> {} units",
        plan.chapters.len(),
        plan.units.len()
    );
    Ok(plan)
}

pub fn dry_run(input: &str, cli: &RenderArgs) -> Result<()> {
    let doc = source::load(input, cli.pdf_outline_depth)?;
    let chapters = selected(doc.blocks, cli)?;
    let speed = cli.speed;
    if let Some(t) = &doc.title {
        println!("title:  {t}");
    }
    if let Some(a) = &doc.author {
        println!("author: {a}");
    }
    let mut total_words = 0usize;
    println!();
    for Chapter {
        number,
        title,
        paras,
    } in &chapters
    {
        let words: usize = paras.iter().map(|p| p.split_whitespace().count()).sum();
        total_words += words;
        let name = if title.is_empty() {
            "(untitled)"
        } else {
            title
        };
        println!(
            "  {:>3}. {name}  ({words} words, ~{})",
            number,
            fmt_dur(words as f64 / WPM * 60.0 / speed)
        );
    }
    println!(
        "\n{} chapters, {total_words} words, ~{} at {speed}x (dry run; nothing rendered)",
        chapters.len(),
        fmt_dur(total_words as f64 / WPM * 60.0 / speed)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chapter_ranges_and_preview_preserve_numbers() {
        let blocks = vec![
            Block::Heading(1, "one".into()),
            Block::Heading(1, "two".into()),
            Block::Heading(1, "three four".into()),
        ];
        let result = select(blocks, Some("1-3"), Some("2"), Some(2)).unwrap();
        assert_eq!(result[1].number, 3);
        assert_eq!(result[1].paras, ["three"]);
        for bad in ["0", "3-1", "1-4"] {
            assert!(selection(bad, 3, "chapter").is_err());
        }
    }
}
