//! Swipe typing: which words a laser path over the letter keys spells.
//!
//! Our own decoder (shape matching, in the spirit of the published
//! SHARK² approach): every candidate word becomes an ideal path through
//! its letters' key centres; the path you drew and each ideal path are
//! resampled to the same number of points and compared point by point.
//! The closest paths win, nudged by how common the word is.
//!
//! Positions are in **key units** (1.0 = one key's width), so the same
//! tolerances work at any panel size.

use crate::suggest::Words;
use std::collections::HashMap;

/// Points both paths are resampled to.
const N: usize = 32;
/// How far (key units) the path may end from a word's last letter.
const END_SLACK: f32 = 1.6;
/// How far (key units) a word's letter may be from the path at its
/// closest (otherwise the path never went there).
const PASS_SLACK: f32 = 1.4;
/// Path-distance tolerance (key units): smaller trusts the path more,
/// larger trusts word frequency more.
const SIGMA: f32 = 0.45;
/// End-point tolerance (key units): where a swipe stops is aimed, so
/// it counts on its own (else "help" wins over "hello").
const END_SIGMA: f32 = 0.4;
/// Weight of word frequency (0-255 scale) against path distance.
const FREQ_W: f32 = 0.035;

pub type P = (f32, f32);

fn dist(a: P, b: P) -> f32 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

/// `pts` resampled to `n` points equally spaced along its length.
pub fn resample(pts: &[P], n: usize) -> Vec<P> {
    if pts.is_empty() {
        return Vec::new();
    }
    let total: f32 = pts.windows(2).map(|w| dist(w[0], w[1])).sum();
    if total < 1e-4 {
        return vec![pts[0]; n];
    }
    let step = total / (n - 1) as f32;
    let mut out = Vec::with_capacity(n);
    out.push(pts[0]);
    let (mut seg, mut along) = (0usize, 0.0f32);
    for i in 1..n - 1 {
        let want = step * i as f32;
        loop {
            let l = dist(pts[seg], pts[seg + 1]);
            if along + l >= want || seg + 2 >= pts.len() {
                let t = if l > 0.0 { ((want - along) / l).clamp(0.0, 1.0) } else { 0.0 };
                let (a, b) = (pts[seg], pts[seg + 1]);
                out.push((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t));
                break;
            }
            along += l;
            seg += 1;
        }
    }
    out.push(*pts.last().unwrap());
    out
}

/// Total length of a path (key units).
pub fn length(pts: &[P]) -> f32 {
    pts.windows(2).map(|w| dist(w[0], w[1])).sum()
}

/// Key centres of a word, one per letter, repeats merged ("hello" →
/// h e l o); `None` if a letter has no key (apostrophes are skipped).
fn template(word: &str, keys: &HashMap<char, P>) -> Option<Vec<P>> {
    let mut out: Vec<P> = Vec::new();
    let mut last = None;
    for c in word.chars().filter(|c| *c != '\'') {
        if last == Some(c) {
            continue;
        }
        last = Some(c);
        out.push(*keys.get(&c)?);
    }
    Some(out)
}

/// Up to `n` words the path `path` spells, best first, lowercase as in the
/// list (the caller matches the case). `keys`: lowercase letter → key
/// centre; `first`: the letter the swipe started on (always the word's
/// first letter, as on phone keyboards); `boost` as in [`Words::complete`].
pub fn decode(words: &Words, keys: &HashMap<char, P>, path: &[P], first: char, n: usize, boost: &HashMap<String, u16>) -> Vec<String> {
    if path.len() < 2 {
        return Vec::new();
    }
    let drawn = resample(path, N);
    let end = *path.last().unwrap();
    let mut scored: Vec<(f32, &str)> = Vec::new();
    let first: String = first.to_lowercase().collect();
    for (word, freq) in words.starting_with(&first) {
        if word.chars().filter(|c| c.is_alphabetic()).count() < 2 {
            continue;
        }
        let Some(t) = template(word, keys) else { continue };
        // Cheap filters first: the path ends near the last letter and
        // passes near every letter.
        if dist(*t.last().unwrap(), end) > END_SLACK {
            continue;
        }
        if t.iter().any(|k| drawn.iter().map(|p| dist(*p, *k)).fold(f32::MAX, f32::min) > PASS_SLACK) {
            continue;
        }
        let ideal = resample(&t, N);
        let d = drawn.iter().zip(&ideal).map(|(a, b)| dist(*a, *b)).sum::<f32>() / N as f32;
        let f = freq + boost.get(&word.to_lowercase()).copied().unwrap_or(0);
        let e = dist(*t.last().unwrap(), end);
        let score = -(d * d) / (2.0 * SIGMA * SIGMA) - (e * e) / (2.0 * END_SIGMA * END_SIGMA) + FREQ_W * f as f32;
        scored.push((score, word));
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.into_iter().take(n).map(|(_, w)| w.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// QWERTY letter centres in key units (row stagger as on the board).
    pub(crate) fn qwerty() -> HashMap<char, P> {
        let mut m = HashMap::new();
        for (row, (letters, x0)) in [("qwertyuiop", 1.5f32), ("asdfghjkl", 1.75), ("zxcvbnm", 2.25)].into_iter().enumerate() {
            for (i, c) in letters.chars().enumerate() {
                m.insert(c, (x0 + i as f32, 1.0 + row as f32));
            }
        }
        m
    }

    /// A sloppy hand-drawn swipe: the ideal path, with points in between,
    /// pushed off-centre by a repeatable wobble.
    fn swipe(word: &str, wobble: f32) -> Vec<P> {
        let t = template(word, &qwerty()).unwrap();
        let fine = resample(&t, 60);
        fine.iter().enumerate().map(|(i, p)| (p.0 + wobble * (i as f32 * 1.7).sin(), p.1 + wobble * (i as f32 * 2.3).cos())).collect()
    }

    fn top(word: &str, wobble: f32) -> Vec<String> {
        let en = crate::suggest::for_language("en-US").unwrap();
        decode(en, &qwerty(), &swipe(word, wobble), word.chars().next().unwrap(), 5, &HashMap::new())
    }

    #[test]
    fn resampling_keeps_the_ends_and_spacing() {
        let r = resample(&[(0.0, 0.0), (10.0, 0.0)], 11);
        assert_eq!(r.len(), 11);
        assert_eq!(r[0], (0.0, 0.0));
        assert_eq!(r[10], (10.0, 0.0));
        assert!((r[3].0 - 3.0).abs() < 1e-4);
        let r = resample(&[(0.0, 0.0), (0.0, 0.0)], 4);
        assert_eq!(r, vec![(0.0, 0.0); 4]);
    }

    #[test]
    fn clean_swipes_read_as_their_word() {
        // Not "typing": t-y-p and t-o-p are the same straight line, so it
        // ties with "topping" (the bar offers both).
        for w in ["hello", "the", "keyboard", "because", "people", "world", "thanks", "question", "great", "would", "game", "music"] {
            let got = top(w, 0.0);
            assert_eq!(got.first().map(String::as_str), Some(w), "{w}: {got:?}");
        }
    }

    #[test]
    fn sloppy_swipes_still_find_the_word_in_the_top_three() {
        let mut misses = Vec::new();
        for w in ["hello", "the", "keyboard", "because", "people", "world", "thanks", "question", "great", "typing", "overlay", "window", "friends", "playing", "tonight"] {
            let got = top(w, 0.3);
            if !got.iter().take(3).any(|g| g == w) {
                misses.push(format!("{w}: {got:?}"));
            }
        }
        assert!(misses.is_empty(), "{misses:#?}");
    }

    /// Accuracy over the most common words (run by hand when tuning:
    /// `cargo test -p rsoverlay-ui swipe_accuracy -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn swipe_accuracy() {
        let text = include_str!("../assets/words/en-US.txt");
        let common: Vec<&str> = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| l.split('\t').next())
            .filter(|w| w.len() >= 2 && w.chars().all(|c| c.is_ascii_lowercase()))
            .take(3000)
            .collect();
        for wobble in [0.0, 0.2, 0.35] {
            let (mut t1, mut t3) = (0, 0);
            let t0 = std::time::Instant::now();
            for w in &common {
                let got = top(w, wobble);
                t1 += usize::from(got.first().map(String::as_str) == Some(w));
                t3 += usize::from(got.iter().take(3).any(|g| g == *w));
            }
            let n = common.len() as f32;
            println!("wobble {wobble}: top-1 {:.1}%  top-3 {:.1}%  ({:.2} ms/word)", 100.0 * t1 as f32 / n, 100.0 * t3 as f32 / n, t0.elapsed().as_secs_f32() * 1000.0 / n);
        }
    }

    #[test]
    fn a_path_nowhere_near_a_word_finds_nothing() {
        let en = crate::suggest::for_language("en-US").unwrap();
        // q → p along the top row: no English word starts at q and ends at p that way.
        let got = decode(en, &qwerty(), &[(1.5, 1.0), (10.5, 1.0)], 'q', 5, &HashMap::new());
        assert!(got.iter().all(|w| w.starts_with('q')), "{got:?}");
    }
}
