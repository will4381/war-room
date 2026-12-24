//! Subsequence matching for the command palette and the task filter.

const MATCH: i32 = 16;
/// The matched character starts a word, as in `rr` for "Request review".
const WORD: i32 = 12;
/// More than a word start less a gap, so that "task" is closer to "New task" than to "Track asks".
const CONSECUTIVE: i32 = 14;
const GAP: i32 = -6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub score: i32,
    /// Byte ranges of the matched characters, for highlighting.
    pub ranges: Vec<std::ops::Range<usize>>,
}

/// Finds the best way to read `query` as a subsequence of `text`, ignoring case and spaces in `query`.
pub fn find(query: &str, text: &str) -> Option<Match> {
    let query: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(fold)
        .collect();
    let text: Vec<(usize, char)> = text.char_indices().collect();
    let (rows, columns) = (query.len(), text.len());
    if rows == 0 {
        return Some(Match {
            score: 0,
            ranges: Vec::new(),
        });
    }
    if rows > columns {
        return None;
    }

    // `best[row][column]`: the best score with query[row] matched at text[column], and where query[row - 1] was.
    let mut best = vec![None::<(i32, usize)>; rows * columns];
    for row in 0..rows {
        // The best end of the previous row that leaves a gap before this column.
        let mut gapped: Option<(i32, usize)> = None;
        for column in row..columns {
            let previous = |column: usize| {
                best[(row - 1) * columns + column].map(|(score, _)| (score, column))
            };
            if row > 0 && column >= 2 {
                gapped = gapped.max(previous(column - 2));
            }
            if fold(text[column].1) != query[row] {
                continue;
            }
            let word = column == 0 || starts_word(text[column - 1].1, text[column].1);
            let own = MATCH + if word { WORD } else { 0 };
            let before = if row == 0 {
                Some((-(column.min(3) as i32), column))
            } else {
                let adjacent = previous(column - 1).map(|(score, at)| (score + CONSECUTIVE, at));
                adjacent.max(gapped.map(|(score, at)| (score + GAP, at)))
            };
            best[row * columns + column] = before.map(|(score, at)| (score + own, at));
        }
    }

    let last = &best[(rows - 1) * columns..];
    let (mut column, score) = (0..columns)
        .filter_map(|c| Some((c, last[c]?.0)))
        .max_by_key(|&(c, score)| (score, std::cmp::Reverse(c)))?;
    let mut ranges = Vec::with_capacity(rows);
    for row in (0..rows).rev() {
        let (start, character) = text[column];
        ranges.push(start..start + character.len_utf8());
        column = best[row * columns + column].expect("on the best path").1;
    }
    ranges.reverse();
    // Among equal matches, the shorter text is the more exact one.
    Some(Match {
        score: score * 64 - columns.min(63) as i32,
        ranges,
    })
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn starts_word(before: char, character: char) -> bool {
    !before.is_alphanumeric() || (before.is_lowercase() && character.is_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matched(query: &str, text: &str) -> Option<String> {
        find(query, text).map(|m| m.ranges.iter().map(|r| &text[r.clone()]).collect())
    }

    #[test]
    fn matches_in_order_and_ignores_case_and_spaces() {
        assert_eq!(
            matched("req rev", "Request review").as_deref(),
            Some("Reqrev")
        );
        assert_eq!(matched("ÉT", "l'été").as_deref(), Some("ét"));
        assert_eq!(matched("wer", "review"), None);
        assert_eq!(matched("toolong", "too"), None);
        assert_eq!(find("", "anything").unwrap().score, 0);
    }

    #[test]
    fn prefers_word_starts_runs_and_short_texts() {
        let ranges = |q, t| find(q, t).unwrap().ranges;
        // Not the "r" inside "Compare".
        assert_eq!(
            ranges("r", "Compare results").as_slice(),
            std::slice::from_ref(&(8..9))
        );
        assert_eq!(ranges("rr", "Request review"), [0..1, 8..9]);
        let score = |q, t| find(q, t).unwrap().score;
        assert!(score("task", "New task") > score("task", "Track asks"));
        assert!(score("inbox", "Inbox") > score("inbox", "Inbox and more"));
    }
}
