//! Word error rates.
//!
//! - [`word_errors`]: the plain word error rate, the fewest substitutions,
//!   deletions and insertions that turn the hypothesis into the reference,
//!   over the reference's words. Speakers play no part.
//! - [`cp_word_errors`]: the speaker-attributed word error rate, as cpWER
//!   (concatenated minimum-permutation WER, CHiME-6; computed as MeetEval
//!   does). Each true speaker's words, in order, are compared with the words
//!   of the one label they are matched with; the matching is the one with
//!   the fewest errors overall (Hungarian), each label matched to at most one
//!   speaker. A speaker left without a label has every word deleted; a label
//!   left without a speaker has every word inserted. So a word heard right
//!   but shown under the wrong name counts twice (deleted from its speaker,
//!   inserted in another's), and splitting or merging voices costs words.

use std::collections::BTreeMap;

use serde::Serialize;

/// Error counts of one comparison.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Errors {
    pub substitutions: usize,
    pub deletions: usize,
    pub insertions: usize,
    /// Words in the reference.
    pub reference: usize,
}

impl Errors {
    pub fn total(&self) -> usize {
        self.substitutions + self.deletions + self.insertions
    }

    /// Errors over reference words (0 with no reference words and no
    /// errors).
    pub fn rate(&self) -> f64 {
        match self.reference {
            0 if self.total() == 0 => 0.0,
            0 => 1.0,
            words => self.total() as f64 / words as f64,
        }
    }

    fn add(&mut self, other: Errors) {
        self.substitutions += other.substitutions;
        self.deletions += other.deletions;
        self.insertions += other.insertions;
        self.reference += other.reference;
    }
}

/// The plain word error counts of `hypothesis` against `reference`.
pub fn word_errors(reference: &[String], hypothesis: &[String]) -> Errors {
    // Levenshtein over words, each cell keeping the counts of its best path
    // (fewest errors; ties prefer substitutions, then deletions).
    let width = hypothesis.len() + 1;
    let mut previous: Vec<Errors> = (0..width)
        .map(|j| Errors {
            insertions: j,
            ..Errors::default()
        })
        .collect();
    let mut current = vec![Errors::default(); width];
    for (i, word) in reference.iter().enumerate() {
        current[0] = Errors {
            deletions: i + 1,
            ..Errors::default()
        };
        for j in 1..width {
            let diagonal = {
                let mut e = previous[j - 1];
                if hypothesis[j - 1] != *word {
                    e.substitutions += 1;
                }
                e
            };
            let deletion = Errors {
                deletions: previous[j].deletions + 1,
                ..previous[j]
            };
            let insertion = Errors {
                insertions: current[j - 1].insertions + 1,
                ..current[j - 1]
            };
            current[j] = [diagonal, deletion, insertion]
                .into_iter()
                .min_by_key(Errors::total)
                .unwrap_or(diagonal);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    Errors {
        reference: reference.len(),
        ..previous[hypothesis.len()]
    }
}

/// The speaker-attributed result: the counts, and which label each true
/// speaker was matched with.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CpErrors {
    pub errors: Errors,
    /// Each true speaker and the label matched with it, if any.
    pub matched: BTreeMap<String, Option<String>>,
}

/// cpWER of labelled words against each speaker's words (see the module).
pub fn cp_word_errors(
    reference: &BTreeMap<String, Vec<String>>,
    hypothesis: &BTreeMap<String, Vec<String>>,
) -> CpErrors {
    let speakers: Vec<&String> = reference.keys().collect();
    let labels: Vec<&String> = hypothesis.keys().collect();
    let size = speakers.len().max(labels.len());
    // Rows are speakers, columns labels; padding rows and columns stand for
    // "no speaker" and "no label".
    let mut pairs = vec![vec![Errors::default(); size]; size];
    let mut cost = vec![vec![0_i64; size]; size];
    for row in 0..size {
        for column in 0..size {
            let errors = match (speakers.get(row), labels.get(column)) {
                (Some(speaker), Some(label)) => {
                    word_errors(&reference[*speaker], &hypothesis[*label])
                }
                (Some(speaker), None) => Errors {
                    deletions: reference[*speaker].len(),
                    reference: reference[*speaker].len(),
                    ..Errors::default()
                },
                (None, Some(label)) => Errors {
                    insertions: hypothesis[*label].len(),
                    ..Errors::default()
                },
                (None, None) => Errors::default(),
            };
            cost[row][column] = errors.total() as i64;
            pairs[row][column] = errors;
        }
    }
    let assignment = hungarian(&cost);
    let mut errors = Errors::default();
    let mut matched = BTreeMap::new();
    for (row, column) in assignment.into_iter().enumerate() {
        errors.add(pairs[row][column]);
        if let Some(speaker) = speakers.get(row) {
            matched.insert((*speaker).clone(), labels.get(column).map(|l| (*l).clone()));
        }
    }
    CpErrors { errors, matched }
}

/// The column assigned to each row of a square cost matrix, with the least
/// total cost (the Hungarian method, O(n³), with potentials).
pub fn hungarian(cost: &[Vec<i64>]) -> Vec<usize> {
    let n = cost.len();
    if n == 0 {
        return Vec::new();
    }
    const INF: i64 = i64::MAX / 4;
    // 1-based, with column 0 a sentinel.
    let mut u = vec![0_i64; n + 1];
    let mut v = vec![0_i64; n + 1];
    let mut row_of = vec![0_usize; n + 1];
    let mut way = vec![0_usize; n + 1];
    for row in 1..=n {
        row_of[0] = row;
        let mut column = 0;
        let mut least = vec![INF; n + 1];
        let mut used = vec![false; n + 1];
        loop {
            used[column] = true;
            let current = row_of[column];
            let mut delta = INF;
            let mut next = 0;
            for j in 1..=n {
                if !used[j] {
                    let reduced = cost[current - 1][j - 1] - u[current] - v[j];
                    if reduced < least[j] {
                        least[j] = reduced;
                        way[j] = column;
                    }
                    if least[j] < delta {
                        delta = least[j];
                        next = j;
                    }
                }
            }
            for j in 0..=n {
                if used[j] {
                    u[row_of[j]] += delta;
                    v[j] -= delta;
                } else {
                    least[j] -= delta;
                }
            }
            column = next;
            if row_of[column] == 0 {
                break;
            }
        }
        loop {
            let previous = way[column];
            row_of[column] = row_of[previous];
            column = previous;
            if column == 0 {
                break;
            }
        }
    }
    let mut assignment = vec![0; n];
    for j in 1..=n {
        if row_of[j] > 0 {
            assignment[row_of[j] - 1] = j - 1;
        }
    }
    assignment
}
