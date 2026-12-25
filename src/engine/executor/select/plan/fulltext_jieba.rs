//! Verify Jieba Search candidates on one visible column at a time. Posting
//! offsets count every expansion and are unsuitable for adjacency or distance.
use super::*;
use crate::engine::executor::mem_budget::ScopedCharge;
use crate::storage::fulltext::{
    tokenizer::{visit_jieba_spans, JiebaSpan},
    Tokenizer,
};
use std::{collections::VecDeque, ops::ControlFlow};

pub(super) fn phrase(
    tokenizer: &dyn Tokenizer,
    text: &str,
    words: &[String],
    prefix: Option<&str>,
) -> Result<bool, QueryError> {
    // A frontier entry (end, n) means the first n words end at this boundary.
    // Several paths may end at different boundaries of the same dictionary word.
    let mut frontier = std::collections::BTreeSet::<(usize, usize)>::new();
    let mut advances = Vec::new();
    let mut charge = ScopedCharge::tracked();
    visit_jieba_spans(tokenizer, text, |term, span| {
        while frontier.first().is_some_and(|&(end, _)| end < span.start) {
            frontier.pop_first();
        }
        advances.clear();
        let continuations = frontier
            .range((span.start, 0)..=(span.start, usize::MAX))
            .map(|&(_, n)| n);
        for (i, n) in std::iter::once(0).chain(continuations).enumerate() {
            if i > 0 && i & 1023 == 0 {
                crate::engine::cancel::check_cancelled()?;
            }
            if n == words.len() {
                if span.indexed && prefix.is_some_and(|p| tokenizer.matches_prefix(term, p)) {
                    return Ok(ControlFlow::Break(()));
                }
            } else if words[n] == term {
                if n + 1 == words.len() && prefix.is_none() {
                    return Ok(ControlFlow::Break(()));
                }
                // Reserve for live tree nodes and pending insertions. Distinct
                // paths reaching the same state collapse to a single entry.
                let bytes = (frontier.len() + advances.len() + 1).saturating_mul(96);
                charge.add_non_spillable(bytes.saturating_sub(charge.charged()))?;
                advances.push((span.end, n + 1));
            }
        }
        frontier.extend(advances.iter().copied());
        Ok(ControlFlow::Continue(()))
    })
}

struct Occurrences {
    needed: usize,
    hits: VecDeque<JiebaSpan>,
}

/// Distance counts primary words. Selecting two disjoint subwords of one
/// primary word consumes two slots. Unselected expansions never widen a hit.
pub(super) fn near<'a>(
    tokenizer: &dyn Tokenizer,
    text: &str,
    terms: impl Iterator<Item = (&'a str, usize)>,
    width: u64,
) -> Result<bool, QueryError> {
    let mut required: AhHashMap<_, _> = terms
        .map(|(key, needed)| {
            (
                key,
                Occurrences {
                    needed,
                    hits: VecDeque::new(),
                },
            )
        })
        .collect();
    let count: usize = required.values().map(|v| v.needed).sum();
    if count == 0 || count as u64 > width {
        return Ok(false);
    }
    let mut charge = ScopedCharge::tracked();
    charge.add_non_spillable(count * 256)?;
    let mut work = 0usize;
    visit_jieba_spans(tokenizer, text, |term, span| {
        let Some(list) = required.get_mut(term) else {
            return Ok(ControlFlow::Continue(()));
        };
        if list.hits.len() == list.hits.capacity() {
            let extra = list.hits.capacity().max(4);
            charge.add_non_spillable(extra * std::mem::size_of::<JiebaSpan>())?;
            list.hits.try_reserve_exact(extra).map_err(|_| {
                crate::error::catalog::ER_OUTOFMEMORY.error("Jieba proximity window")
            })?;
        }
        list.hits.push_back(span);
        let mut ready = true;
        for list in required.values_mut() {
            while list
                .hits
                .front()
                .is_some_and(|h| (span.group - h.group) as u64 >= width)
            {
                list.hits.pop_front();
            }
            ready &= list.hits.len() >= list.needed;
        }
        if ready && disjoint_window(&required, width, &mut work)? {
            return Ok(ControlFlow::Break(()));
        }
        Ok(ControlFlow::Continue(()))
    })
}

// Rarest terms first. Repetitions choose strictly increasing occurrences.
// Iterative backtracking avoids native recursion and rejects pathological
// ambiguity explicitly instead of silently dropping possible matches.
fn disjoint_window(
    required: &AhHashMap<&str, Occurrences>,
    width: u64,
    work: &mut usize,
) -> Result<bool, QueryError> {
    let mut groups: Vec<_> = required.iter().collect();
    groups.sort_unstable_by_key(|(key, list)| (list.hits.len() - list.needed, **key));
    let mut slots = Vec::new();
    for (_, list) in groups {
        for i in 0..list.needed {
            slots.push((&list.hits, i, list.needed - i));
        }
    }
    let mut chosen: Vec<JiebaSpan> = Vec::with_capacity(slots.len());
    let mut indices = vec![0; slots.len()];
    loop {
        let depth = chosen.len();
        let (hits, _, remaining) = slots[depth];
        let idx = indices[depth];
        if idx + remaining > hits.len() {
            if chosen.pop().is_none() {
                return Ok(false);
            }
            continue;
        }
        indices[depth] += 1;
        *work += 1;
        if *work > 1_000_000 {
            return Err(crate::error::catalog::ER_NOT_SUPPORTED_YET
                .error("Jieba proximity window has too many overlapping alternatives"));
        }
        if *work & 1023 == 0 {
            crate::engine::cancel::check_cancelled()?;
        }
        let hit = hits[idx];
        if chosen
            .iter()
            .any(|s| s.start < hit.end && hit.start < s.end)
        {
            continue;
        }
        chosen.push(hit);
        if chosen.len() == slots.len() {
            let mut positions: Vec<_> = chosen.iter().map(|s| s.group).collect();
            positions.sort_unstable();
            positions.dedup();
            let distance =
                positions[positions.len() - 1] - positions[0] + 1 + chosen.len() - positions.len();
            if distance as u64 <= width {
                return Ok(true);
            }
            chosen.pop();
        } else {
            indices[depth + 1] = if slots[depth + 1].1 == 0 { 0 } else { idx + 1 };
        }
    }
}
