//! What the palette lists from and what it lists, without the interface.
//!
//! A row is confirmed against the ranking it was drawn from: a background
//! ranking can replace the current one between a frame and the key press,
//! and the press must open the row the owner saw. Closing lets go of both,
//! so the copy of the session list does not outlive the palette.

use std::sync::Arc;

use crate::commands::model::{Choice, Corpus, Ranked};

/// The corpus of the open palette and its current ranking.
#[derive(Debug, Default)]
pub struct Lists {
    corpus: Arc<Corpus>,
    ranked: Arc<Ranked>,
}

/// The rows as one frame drew them.
#[derive(Clone, Debug, Default)]
pub struct Drawn {
    corpus: Arc<Corpus>,
    ranked: Arc<Ranked>,
}

impl Drawn {
    /// The choice of the row at `section`, `row` as drawn.
    pub fn choice(&self, section: usize, row: usize) -> Option<Choice> {
        choice_in(&self.corpus, &self.ranked, section, row)
    }
}

fn choice_in(corpus: &Corpus, ranked: &Ranked, section: usize, row: usize) -> Option<Choice> {
    let hit = ranked.hit(section, row)?;
    Some(corpus.entries.get(hit.entry)?.choice.clone())
}

impl Lists {
    /// A new corpus; nothing ranked yet.
    pub fn open(&mut self, corpus: Corpus) {
        self.corpus = Arc::new(corpus);
        self.ranked = Arc::default();
    }

    /// New entries for the open palette. The ranking stays while it fits
    /// them (the same number of entries, in the same places), so the list
    /// does not blink empty until the new ranking comes.
    pub fn replace(&mut self, corpus: Corpus) {
        if corpus.entries.len() != self.corpus.entries.len() {
            self.ranked = Arc::default();
        }
        self.corpus = Arc::new(corpus);
    }

    /// Lets go of the corpus and the ranking.
    pub fn close(&mut self) {
        self.corpus = Arc::default();
        self.ranked = Arc::default();
    }

    /// A ranking computed from [`Self::corpus_handle`] replaces the current one.
    pub fn set_ranked(&mut self, ranked: Ranked) {
        self.ranked = Arc::new(ranked);
    }

    /// The entries listed from.
    pub fn corpus(&self) -> &Corpus {
        &self.corpus
    }

    /// The corpus to rank on the background executor.
    pub fn corpus_handle(&self) -> Arc<Corpus> {
        Arc::clone(&self.corpus)
    }

    /// What is listed now.
    pub fn ranked(&self) -> &Ranked {
        &self.ranked
    }

    /// The rows as they are about to be drawn; a confirmation from that
    /// frame resolves against them.
    pub fn drawn(&self) -> Drawn {
        Drawn {
            corpus: Arc::clone(&self.corpus),
            ranked: Arc::clone(&self.ranked),
        }
    }

    /// The choice of the row at `section`, `row` of the current ranking.
    pub fn choice(&self, section: usize, row: usize) -> Option<Choice> {
        choice_in(&self.corpus, &self.ranked, section, row)
    }

    /// The choice a press on the row at `section`, `row` of the frame
    /// `drawn` makes: that row's, whatever is ranked now.
    pub fn pressed(&self, drawn: &Drawn, section: usize, row: usize) -> Option<Choice> {
        drawn.choice(section, row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::model::{Entry, Hit, Section, SectionKind};

    fn session(id: &str) -> Entry {
        Entry {
            choice: Choice::Session(id.to_owned()),
            title: id.to_owned(),
            detail: String::new(),
            words: String::new(),
            group: None,
            inert: false,
        }
    }

    /// Sessions `a` and `b`, ranked in the order of `entries`.
    fn ranking(entries: &[usize]) -> Ranked {
        Ranked {
            query: String::new(),
            sections: vec![Section {
                kind: SectionKind::Sessions,
                hits: entries
                    .iter()
                    .map(|&entry| Hit {
                        entry,
                        highlights: Vec::new(),
                        score: 0,
                    })
                    .collect(),
            }],
        }
    }

    #[test]
    fn a_drawn_row_opens_what_was_drawn_after_the_ranking_moved() {
        let mut lists = Lists::default();
        lists.open(Corpus {
            entries: vec![session("a"), session("b")],
        });
        lists.set_ranked(ranking(&[0, 1]));
        let drawn = lists.drawn();
        // A background ranking lands before the next frame.
        lists.set_ranked(ranking(&[1, 0]));
        assert_eq!(
            lists.pressed(&drawn, 0, 0),
            Some(Choice::Session("a".to_owned())),
            "the press opened another session than the row drawn"
        );
        assert_eq!(lists.choice(0, 0), Some(Choice::Session("b".to_owned())));
    }

    #[test]
    fn closing_lets_go_of_the_corpus_and_the_ranking() {
        let mut lists = Lists::default();
        lists.open(Corpus {
            entries: (0..1_000).map(|n| session(&format!("s{n}"))).collect(),
        });
        lists.set_ranked(ranking(&[0, 1]));
        let corpus = lists.corpus_handle();
        assert_eq!(Arc::strong_count(&corpus), 2);
        lists.close();
        assert_eq!(
            Arc::strong_count(&corpus),
            1,
            "the closed palette still holds the session list"
        );
        assert!(lists.corpus().entries.is_empty());
        assert!(lists.ranked().is_empty());
    }
}
