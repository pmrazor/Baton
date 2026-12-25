//! Fuzzy subsequence matching, a port of `src/commands/fuzzy.ts`. Indices count characters.

use std::ops::Range;

const MAX_DP_TEXT_LEN: usize = 512;
const NEG_INF: f64 = -1e9;

const BONUS_CONSECUTIVE: f64 = 16.;
const BONUS_START: f64 = 14.;
const BONUS_PATH_SEP: f64 = 15.;
const BONUS_WORD_BOUNDARY: f64 = 12.;
const BONUS_CAMEL: f64 = 10.;
const BONUS_BASENAME: f64 = 12.;
const BONUS_EXACT_BASENAME: f64 = 40.;
const BONUS_PREFIX_BASENAME: f64 = 20.;
const BONUS_PREFIX_TEXT: f64 = 10.;
const PENALTY_GAP: f64 = 1.;
const PENALTY_LENGTH: f64 = 0.05;
const PENALTY_SECONDARY: f64 = 25.;

#[derive(Debug, PartialEq)]
pub struct Match {
    pub score: f64,
    /// Sorted.
    pub indices: Vec<usize>,
}

#[derive(Debug)]
pub struct Ranked {
    /// The position of the text among those given.
    pub index: usize,
    pub score: f64,
    pub indices: Vec<usize>,
}

/// One character for one, so indices stay those of the original.
pub fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn char_bonus(text: &[char], index: usize, has_slash: bool, base_start: usize) -> f64 {
    let mut bonus = match index.checked_sub(1).map(|at| text[at]) {
        None => BONUS_START,
        Some('/' | '\\') => BONUS_PATH_SEP,
        Some('-' | '_' | '.' | ' ' | ':' | '(' | '[') => BONUS_WORD_BOUNDARY,
        Some(prev) if text[index].is_ascii_uppercase() && prev.is_ascii_lowercase() => BONUS_CAMEL,
        Some(_) => 0.,
    };
    if has_slash && index >= base_start {
        bonus += BONUS_BASENAME;
    }
    bonus
}

/// Case-insensitive subsequence match. Prefers basename matches, consecutive runs, and the starts
/// of words and path segments. `None` when `query` is not a subsequence of `text`.
pub fn score(query: &str, text: &str) -> Option<Match> {
    if query.is_empty() {
        return Some(Match { score: 0., indices: Vec::new() });
    }
    // Most texts don't match: find that out before allocating.
    let mut rest = text.chars().map(lower);
    if !query.chars().map(lower).all(|q| rest.any(|c| c == q)) {
        return None;
    }

    let q: Vec<char> = query.chars().map(lower).collect();
    let original: Vec<char> = text.chars().collect();
    let t: Vec<char> = original.iter().copied().map(lower).collect();
    let (q_len, t_len) = (q.len(), t.len());
    let slash = original.iter().rposition(|c| matches!(c, '/' | '\\'));
    let has_slash = slash.is_some();
    let base_start = slash.map_or(0, |at| at + 1);
    let bonus = |at| char_bonus(&original, at, has_slash, base_start);

    let (indices, mut raw) = if t_len > MAX_DP_TEXT_LEN {
        // Greedy for unusually long texts, so memory stays bounded.
        let mut indices: Vec<usize> = Vec::with_capacity(q_len);
        let (mut raw, mut from) = (0., 0);
        for &wanted in &q {
            let at = from + t[from..].iter().position(|&c| c == wanted)?;
            raw += bonus(at);
            if let Some(&prev) = indices.last() {
                raw += if at == prev + 1 { BONUS_CONSECUTIVE } else { -PENALTY_GAP * (at - prev - 1) as f64 };
            }
            indices.push(at);
            from = at + 1;
        }
        (indices, raw)
    } else {
        let bonuses: Vec<f64> = (0..t_len).map(bonus).collect();
        let mut previous = vec![NEG_INF; t_len];
        let mut current = vec![NEG_INF; t_len];
        let mut parent = vec![usize::MAX; q_len * t_len];
        let reachable = |score: f64| score > NEG_INF / 2.;

        // The first row: the query's first character at any place it occurs.
        for j in 0..t_len {
            if t[j] == q[0] {
                let offset = if has_slash && j >= base_start { j - base_start } else { j };
                previous[j] = bonuses[j] - offset as f64 * 0.1;
            }
        }
        for i in 1..q_len {
            current.fill(NEG_INF);
            let (mut best_gap, mut best_gap_at) = (NEG_INF, usize::MAX);
            for j in i..t_len {
                // Age the candidates that aren't adjacent by one step, then admit `j - 2`.
                if reachable(best_gap) {
                    best_gap -= PENALTY_GAP;
                }
                if j >= 2 && reachable(previous[j - 2]) && previous[j - 2] - PENALTY_GAP > best_gap {
                    (best_gap, best_gap_at) = (previous[j - 2] - PENALTY_GAP, j - 2);
                }
                if t[j] != q[i] {
                    continue;
                }
                let (mut best, mut best_at) = (best_gap, best_gap_at);
                if reachable(previous[j - 1]) && previous[j - 1] + BONUS_CONSECUTIVE >= best {
                    (best, best_at) = (previous[j - 1] + BONUS_CONSECUTIVE, j - 1);
                }
                if reachable(best) {
                    current[j] = best + bonuses[j];
                    parent[i * t_len + j] = best_at;
                }
            }
            std::mem::swap(&mut previous, &mut current);
        }

        let (mut end, mut raw) = (usize::MAX, NEG_INF);
        for (j, &total) in previous.iter().enumerate().skip(q_len - 1) {
            if total > raw {
                (end, raw) = (j, total);
            }
        }
        let mut indices = vec![0; q_len];
        for i in (0..q_len).rev() {
            indices[i] = end;
            end = parent[i * t_len + end];
        }
        (indices, raw)
    };

    // Exact and prefix matches and shorter texts win ties.
    let base = &t[base_start..];
    if base == q {
        raw += BONUS_EXACT_BASENAME;
    } else if base.starts_with(&q) {
        raw += BONUS_PREFIX_BASENAME;
    }
    if t.starts_with(&q) {
        raw += BONUS_PREFIX_TEXT;
    }
    raw -= t_len as f64 * PENALTY_LENGTH;
    Some(Match { score: raw, indices })
}

/// The best `limit` matches; equal scores keep the given order. An empty query keeps them all.
pub fn rank<'a>(query: &str, texts: impl IntoIterator<Item = &'a str>, limit: usize) -> Vec<Ranked> {
    rank_with(query, texts.into_iter().map(|text| (text, "")), limit)
}

/// Like [`rank`], for texts with further words: these count less, and have no matched characters.
pub fn rank_with<'a>(query: &str, texts: impl IntoIterator<Item = (&'a str, &'a str)>, limit: usize) -> Vec<Ranked> {
    let query = query.trim();
    let matches = texts.into_iter().enumerate().filter_map(|(index, (text, more))| {
        let secondary = || {
            let found = score(query, more).filter(|_| !more.is_empty())?;
            Some(Match { score: found.score - PENALTY_SECONDARY, indices: Vec::new() })
        };
        let found = score(query, text).or_else(secondary)?;
        Some(Ranked { index, score: found.score, indices: found.indices })
    });
    if query.is_empty() {
        return matches.take(limit).collect();
    }
    let mut ranked: Vec<Ranked> = matches.collect();
    ranked.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.index.cmp(&b.index)));
    ranked.truncate(limit);
    ranked
}

/// The matched characters as byte ranges of `text`, adjacent ones joined, for highlighting.
pub fn byte_ranges(text: &str, indices: &[usize]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut wanted = indices.iter().copied().peekable();
    for (index, (at, c)) in text.char_indices().enumerate() {
        if wanted.next_if_eq(&index).is_some() {
            match ranges.last_mut() {
                Some(last) if last.end == at => last.end += c.len_utf8(),
                _ => ranges.push(at..at + c.len_utf8()),
            }
        }
    }
    ranges
}

/// A `/` separated path and its matched characters, as the name and the folder.
pub fn split_path<'a>(path: &'a str, indices: &[usize]) -> (&'a str, Vec<usize>, &'a str, Vec<usize>) {
    let Some((dir, name)) = path.rsplit_once('/') else {
        return (path, indices.to_vec(), "", Vec::new());
    };
    let slash = dir.chars().count();
    let in_name = indices.iter().filter(|&&at| at > slash).map(|at| at - slash - 1).collect();
    let in_dir = indices.iter().copied().filter(|&at| at < slash).collect();
    (name, in_name, dir, in_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(query: &str, text: &str) -> f64 {
        score(query, text).unwrap().score
    }

    fn order<'a>(query: &str, texts: &[&'a str]) -> Vec<&'a str> {
        rank(query, texts.iter().copied(), 50).iter().map(|r| texts[r.index]).collect()
    }

    #[test]
    fn matches_subsequences_whatever_the_case() {
        assert_eq!(score("", "src/App.tsx"), Some(Match { score: 0., indices: vec![] }));
        assert_eq!(score("xyz", "src/App.tsx"), None);
        assert_eq!(score("tsxs", "App.tsx"), None);
        assert_eq!(score("a", ""), None);
        assert_eq!(score("app", "src/App.tsx").unwrap().indices, [4, 5, 6]);
        assert_eq!(score("에이전트", "에이전트 모드로 전환").unwrap().indices, [0, 1, 2, 3]);
        assert_eq!(score("cc", "src/components/CommandCenter.tsx").unwrap().indices, [15, 22]);
    }

    #[test]
    fn prefers_names_runs_word_starts_and_short_texts() {
        assert!(value("chat", "src/components/ChatView.tsx") > value("chat", "src/chat/utils.ts"));
        assert!(value("fuzz", "src/commands/fuzzy.ts") > value("fuzz", "src/f_u_z_z.ts"));
        assert!(value("cm", "code_map.ts") > value("cm", "acme.ts"));
        assert!(value("app", "src/App.tsx") > value("app", "src/AppContainerWrapper.tsx"));
        let long = format!("{}/name.rs", "x".repeat(600));
        assert_eq!(score("name", &long).unwrap().indices, [601, 602, 603, 604]);
    }

    #[test]
    fn ranks_the_best_first_up_to_the_limit() {
        let files = [
            "src/components/search/searchHelpers.ts",
            "src/search.ts",
            "src/app/research/notes.md",
            "src/unrelated.ts",
        ];
        assert_eq!(order("search", &files), [files[1], files[0], files[2]]);
        let many: Vec<String> = (0..80).map(|i| format!("file-{i}.ts")).collect();
        let count = |query, limit| rank(query, many.iter().map(String::as_str), limit).len();
        assert_eq!((count("", 50), count("file", 50), count("file", 10)), (50, 50, 10));
        assert_eq!(order("", &["b", "a"]), ["b", "a"]);
    }

    #[test]
    fn splits_and_highlights() {
        let ranges = byte_ranges("CommandCenter", &[0, 1, 7]);
        assert_eq!(ranges, [0..2, 7..8]);
        assert_eq!(byte_ranges("가😀나", &[1, 2]), vec![3..10]);
        let (name, in_name, dir, in_dir) = split_path("src/commands/fuzzy.ts", &[0, 4, 13, 14]);
        assert_eq!((name, dir), ("fuzzy.ts", "src/commands"));
        assert_eq!((in_name, in_dir), (vec![0, 1], vec![0, 4]));
        assert_eq!(split_path("README.md", &[0, 1]), ("README.md", vec![0, 1], "", vec![]));
    }
}
