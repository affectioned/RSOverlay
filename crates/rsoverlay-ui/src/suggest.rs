//! Word suggestions for the VR keyboard: completions of the word being
//! typed, most frequent first, from a bundled word list (English for now,
//! see `assets/words/`). Words you finish this session rank higher; that
//! boost lives in memory only and is never written anywhere.

use std::collections::HashMap;
use std::sync::OnceLock;

/// Suggestions shown at most.
pub const MAX: usize = 5;

/// en-US: `word<TAB>frequency (0-255)`, most frequent first.
const EN_US: &str = include_str!("../assets/words/en-US.txt");

struct Entry {
    /// Lowercase, for matching.
    key: String,
    /// As written ("I", "English", "don't").
    word: String,
    freq: u16,
}

/// A word list, sorted by `key` for prefix lookups.
pub struct Words {
    list: Vec<Entry>,
}

impl Words {
    pub fn parse(text: &str) -> Self {
        let mut list: Vec<Entry> = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| {
                let (w, f) = l.split_once('\t')?;
                Some(Entry { key: w.to_lowercase(), word: w.to_string(), freq: f.trim().parse().ok()? })
            })
            .collect();
        list.sort_by(|a, b| a.key.cmp(&b.key));
        Self { list }
    }

    /// Up to `n` words starting with `prefix` (any case), longer than it,
    /// best first; `boost` adds to a word's frequency. Spelled to match
    /// the prefix: "Hel" → "Hello", "HEL" → "HELLO".
    pub fn complete(&self, prefix: &str, n: usize, boost: &HashMap<String, u16>) -> Vec<String> {
        let key = prefix.to_lowercase();
        if key.is_empty() {
            return Vec::new();
        }
        let start = self.list.partition_point(|e| e.key.as_str() < key.as_str());
        let mut hits: Vec<(&Entry, u16)> = self.list[start..]
            .iter()
            .take_while(|e| e.key.starts_with(&key))
            .filter(|e| e.key.len() > key.len())
            .map(|e| (e, e.freq + boost.get(&e.key).copied().unwrap_or(0)))
            .collect();
        hits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.key.cmp(&b.0.key)));
        hits.into_iter().take(n).map(|(e, _)| match_case(prefix, &e.word)).collect()
    }

    /// Every word starting with `prefix` (lowercase), as written, with its
    /// frequency.
    pub fn starting_with<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = (&'a str, u16)> + 'a {
        let start = self.list.partition_point(|e| e.key.as_str() < prefix);
        self.list[start..].iter().take_while(move |e| e.key.starts_with(prefix)).map(|e| (e.word.as_str(), e.freq))
    }

    pub fn contains(&self, word: &str) -> bool {
        let key = word.to_lowercase();
        self.list.binary_search_by(|e| e.key.as_str().cmp(key.as_str())).is_ok()
    }
}

/// `word` spelled the way `typed` started it: ALL CAPS stays all caps (two
/// letters or more), a capital first letter stays; otherwise the list's
/// own spelling (names keep their capital).
pub fn match_case(typed: &str, word: &str) -> String {
    let letters: Vec<char> = typed.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.len() >= 2 && letters.iter().all(|c| c.is_uppercase()) {
        return word.to_uppercase();
    }
    if typed.chars().next().is_some_and(char::is_uppercase) {
        let mut c = word.chars();
        return c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default();
    }
    word.to_string()
}

/// The text to type to finish `typed` as `word`: the rest of it and a space.
pub fn rest_of(typed: &str, word: &str) -> String {
    let rest: String = word.chars().skip(typed.chars().count()).collect();
    format!("{rest} ")
}

/// The list for a keyboard language ("en-US", "en-GB" …; empty = unknown,
/// as on Linux, where keys type through a US layout). `None`: no list for
/// that language yet.
pub fn for_language(lang: &str) -> Option<&'static Words> {
    static EN: OnceLock<Words> = OnceLock::new();
    let l = lang.to_ascii_lowercase();
    (l.is_empty() || l.starts_with("en")).then(|| EN.get_or_init(|| Words::parse(EN_US)))
}

/// Can `c` be part of a word being suggested for?
pub fn is_word_char(c: char) -> bool {
    c.is_alphabetic() || c == '\''
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words() -> Words {
        Words::parse("# header\nthe\t222\nthat\t192\nthank\t135\nthanks\t130\nThames\t90\nI\t196\nEnglish\t150\n")
    }

    #[test]
    fn completions_are_ranked_and_never_the_word_itself() {
        let w = words();
        let none = HashMap::new();
        assert_eq!(w.complete("th", 3, &none), ["the", "that", "thank"]);
        assert_eq!(w.complete("thank", 5, &none), ["thanks"]);
        assert!(w.complete("", 5, &none).is_empty());
        assert!(w.complete("xyz", 5, &none).is_empty());
    }

    #[test]
    fn case_follows_what_you_typed_and_names_keep_theirs() {
        let w = words();
        let none = HashMap::new();
        assert_eq!(w.complete("Tha", 2, &none), ["That", "Thank"]);
        assert_eq!(w.complete("THA", 1, &none), ["THAT"]);
        assert_eq!(w.complete("eng", 1, &none), ["English"]);
        assert_eq!(w.complete("tham", 1, &none), ["Thames"]);
    }

    #[test]
    fn words_you_finish_rank_higher() {
        let w = words();
        let boost = HashMap::from([("thanks".to_string(), 100)]);
        assert_eq!(w.complete("th", 1, &boost), ["thanks"]);
    }

    #[test]
    fn the_rest_is_typed_with_a_space() {
        assert_eq!(rest_of("Hel", "Hello"), "lo ");
        assert_eq!(rest_of("don", "don't"), "'t ");
    }

    #[test]
    fn the_bundled_list_loads_for_english_only() {
        let en = for_language("en-US").expect("English list");
        assert!(en.list.len() > 40_000);
        assert!(en.contains("because"));
        assert!(for_language("").is_some(), "Linux: US layout");
        assert!(for_language("de-DE").is_none());
        let none = HashMap::new();
        let s = en.complete("beca", 3, &none);
        assert!(s.iter().any(|w| w == "because"), "{s:?}");
    }
}
