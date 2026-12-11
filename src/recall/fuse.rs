//! Combining keyword and semantic rankings into one.

use std::{collections::HashMap, hash::Hash};

/// The cosine similarity a hit found only by meaning needs to count. Below it, unrelated items
/// would slip into the context of every turn. On the recall evaluation, 0.6 found 25 of 29
/// paraphrases with one more false hit than keyword search; 0.55 doubled the extra hits and 0.65
/// found only 21.
pub(crate) const MIN_SIMILARITY: f32 = 0.6;

/// The usual reciprocal-rank-fusion constant: it keeps one list's top hit from drowning the other.
const RRF_K: f32 = 60.0;

/// Ids ranked by both lists: `keyword` is best first, `semantic` holds each candidate's
/// similarity in any order. Semantic candidates below `min_similarity` are ignored. Each list
/// contributes `1 / (k + rank)`; ties keep keyword order, then semantic order.
pub(crate) fn fuse<T: Clone + Eq + Hash>(
    keyword: &[T],
    semantic: &[(T, f32)],
    min_similarity: f32,
) -> Vec<T> {
    let mut semantic: Vec<&(T, f32)> = semantic
        .iter()
        .filter(|(_, similarity)| *similarity >= min_similarity)
        .collect();
    semantic.sort_by(|left, right| right.1.total_cmp(&left.1));

    let mut order: Vec<T> = Vec::new();
    let mut scores: HashMap<T, f32> = HashMap::new();
    let ranked = keyword
        .iter()
        .enumerate()
        .chain(semantic.iter().map(|(id, _)| id).enumerate());
    for (rank, id) in ranked {
        let score = scores.entry(id.clone()).or_insert_with(|| {
            order.push(id.clone());
            0.0
        });
        *score += 1.0 / (RRF_K + rank as f32 + 1.0);
    }
    // A stable sort keeps first-seen order among equal scores.
    order.sort_by(|left, right| scores[right].total_cmp(&scores[left]));
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_both_lists_agree_on_comes_first() {
        let fused = fuse(&["a", "b"], &[("b", 0.9), ("c", 0.8)], MIN_SIMILARITY);
        assert_eq!(fused, vec!["b", "a", "c"]);
    }

    #[test]
    fn weak_semantic_hits_are_ignored() {
        let fused = fuse(&["a"], &[("z", 0.59), ("y", 0.7)], MIN_SIMILARITY);
        assert_eq!(fused, vec!["a", "y"]);
        assert!(fuse::<&str>(&[], &[("z", 0.1)], MIN_SIMILARITY).is_empty());
    }

    #[test]
    fn semantic_hits_rank_by_similarity_and_keyword_order_breaks_ties() {
        assert_eq!(
            fuse(&[], &[("low", 0.65), ("high", 0.95)], MIN_SIMILARITY),
            vec!["high", "low"]
        );
        // Equal ranks in each list: the keyword hit was seen first.
        assert_eq!(fuse(&["k"], &[("s", 0.9)], MIN_SIMILARITY), vec!["k", "s"]);
    }
}
