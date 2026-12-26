use std::borrow::Cow;
use std::sync::OnceLock;

use glide_shell::i18n::{Lang, language};

use crate::search::{Entry, lower_phrase_score, ranked};

const TABLE: &str = include_str!("../data/emoji.tsv");
const FOUND_LIMIT: usize = 60;

#[derive(Debug)]
pub struct Emoji {
    pub text: &'static str,
    english: &'static str,
    ukrainian: &'static str,
    lower_english: Cow<'static, str>,
    lower_ukrainian: Cow<'static, str>,
    lower_words: Vec<Cow<'static, str>>,
}

impl Emoji {
    #[must_use]
    pub fn name(&self) -> &'static str {
        match language() {
            Lang::Uk => self.ukrainian,
            Lang::En => self.english,
        }
    }

    fn lower_name(&self) -> &str {
        match language() {
            Lang::Uk => &self.lower_ukrainian,
            Lang::En => &self.lower_english,
        }
    }
}

fn lower(text: &'static str) -> Cow<'static, str> {
    let lower = text.to_lowercase();
    if lower == text { Cow::Borrowed(text) } else { Cow::Owned(lower) }
}

pub fn all() -> &'static [Emoji] {
    static ALL: OnceLock<Vec<Emoji>> = OnceLock::new();
    ALL.get_or_init(|| TABLE.lines().filter_map(parse).collect())
}

fn parse(line: &'static str) -> Option<Emoji> {
    let mut fields = line.split('\t');
    let (text, english, ukrainian) = (fields.next()?, fields.next()?, fields.next()?);
    let words = [english, ukrainian].into_iter().chain(fields.next()?.split('|')).filter(|word| !word.is_empty());
    Some(Emoji {
        text,
        english,
        ukrainian,
        lower_english: lower(english),
        lower_ukrainian: lower(ukrainian),
        lower_words: words.map(lower).collect(),
    })
}

#[must_use]
pub fn entries(query: &str, recent: &[String]) -> Vec<Entry> {
    let needle = query.trim().to_lowercase();
    let recent = recent.iter().filter_map(|text| all().iter().position(|emoji| emoji.text == text));
    if needle.is_empty() {
        let mut order: Vec<usize> = recent.collect();
        let rest: Vec<usize> = (0..all().len()).filter(|index| !order.contains(index)).collect();
        order.extend(rest);
        return order.into_iter().map(Entry::Emoji).collect();
    }
    let score = |emoji: &Emoji| lower_phrase_score(emoji.lower_name(), &emoji.lower_words, &needle);
    let found = all().iter().enumerate().map(|(index, emoji)| (index, score(emoji)));
    ranked(found, true, FOUND_LIMIT).into_iter().map(Entry::Emoji).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(query: &str, recent: &[String]) -> Vec<&'static str> {
        entries(query, recent)
            .into_iter()
            .map(|entry| match entry {
                Entry::Emoji(index) => all()[index].text,
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn every_emoji_has_both_names() {
        assert_eq!(all().len(), TABLE.lines().count());
        assert!(all().iter().all(|emoji| !emoji.english.is_empty() && !emoji.ukrainian.is_empty()));
    }

    #[test]
    fn an_emoji_is_found_in_either_language() {
        assert!(texts("рукостискання", &[]).contains(&"🤝"));
        assert!(texts("Handshake", &[]).contains(&"🤝"));
        assert!(texts("україна", &[]).contains(&"🇺🇦"));
        assert!(texts("zzzz", &[]).is_empty());
    }

    #[test]
    fn the_prepared_lowercase_text_ranks_like_the_original() {
        for needle in ["hand", "flag", "рук", "o", "україна", "usa"] {
            for emoji in all() {
                let words = [emoji.english, emoji.ukrainian];
                let lower = words.map(lower);
                assert_eq!(
                    lower_phrase_score(emoji.lower_name(), &lower, needle),
                    crate::search::phrase_score(emoji.name(), &words, needle)
                );
            }
        }
    }

    #[test]
    fn recent_ones_come_first_and_only_once() {
        let shown = texts("", &["🤝".to_string(), "not an emoji".to_string()]);
        assert_eq!(shown[0], "🤝");
        assert_eq!(shown.len(), all().len());
    }
}
