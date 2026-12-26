//! A dataset with estimates that are exact or wrong, to get all the kinds of plans

use oxrdf::{Dataset, Term};
use spareval::{InternalQuad, QuadsEstimate, QueryableDataset, TermsEstimate};
use std::cell::Cell;
use std::collections::HashMap;
use std::convert::Infallible;
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher, Hash};
use std::rc::Rc;

pub type InternalTerm<'a> = <&'a Dataset as QueryableDataset<'a>>::InternalTerm;

#[derive(Clone, Copy, Debug)]
pub enum Estimates {
    Unknown,
    Exact,
    Random(u32),
}

pub struct WithEstimates<'a> {
    pub dataset: &'a Dataset,
    pub estimates: Estimates,
    /// How many quads have been returned
    pub read: Rc<Cell<usize>>,
    /// How many patterns have been read
    pub calls: Rc<Cell<usize>>,
}

impl<'a> WithEstimates<'a> {
    pub fn new(dataset: &'a Dataset, estimates: Estimates) -> Self {
        Self {
            dataset,
            estimates,
            read: Rc::default(),
            calls: Rc::default(),
        }
    }
}

impl<'a> QueryableDataset<'a> for WithEstimates<'a> {
    type InternalTerm = InternalTerm<'a>;
    type Error = Infallible;

    fn internal_quads_for_pattern(
        &self,
        subject: Option<&InternalTerm<'a>>,
        predicate: Option<&InternalTerm<'a>>,
        object: Option<&InternalTerm<'a>>,
        graph_name: Option<Option<&InternalTerm<'a>>>,
    ) -> impl Iterator<Item = Result<InternalQuad<InternalTerm<'a>>, Infallible>> + use<'a> {
        self.calls.set(self.calls.get() + 1);
        let read = Rc::clone(&self.read);
        self.dataset
            .internal_quads_for_pattern(subject, predicate, object, graph_name)
            .inspect(move |_| read.set(read.get() + 1))
    }

    fn internalize_term(&self, term: Term) -> Result<InternalTerm<'a>, Infallible> {
        self.dataset.internalize_term(term)
    }

    fn externalize_term(&self, term: InternalTerm<'a>) -> Result<Term, Infallible> {
        self.dataset.externalize_term(term)
    }

    fn estimate_internal_quads(
        &self,
        subject: Option<&InternalTerm<'a>>,
        predicate: Option<&InternalTerm<'a>>,
        object: Option<&InternalTerm<'a>>,
        graph_name: Option<Option<&InternalTerm<'a>>>,
    ) -> Option<QuadsEstimate> {
        match self.estimates {
            Estimates::Unknown => None,
            Estimates::Exact => {
                let quads = self
                    .dataset
                    .internal_quads_for_pattern(subject, predicate, object, graph_name)
                    .map(|Ok(quad)| quad)
                    .collect::<Vec<_>>();
                Some(QuadsEstimate {
                    quads: quads.len(),
                    subjects: count(quads.iter().map(|quad| &quad.subject)),
                    predicates: count(quads.iter().map(|quad| &quad.predicate)),
                    objects: count(quads.iter().map(|quad| &quad.object)),
                    graph_names: count(quads.iter().map(|quad| &quad.graph_name)),
                })
            }
            Estimates::Random(seed) => {
                // From 0 to a billion, always the same for the same pattern
                let random = |place: u32| {
                    let key = (seed, place, subject, predicate, object, graph_name);
                    let hash = BuildHasherDefault::<DefaultHasher>::default().hash_one(key);
                    (1_usize << (hash % 31)) - 1
                };
                let terms = |place| TermsEstimate {
                    different: random(place).min(random(0)),
                    alike: random(place + 4).min(random(0)),
                };
                Some(QuadsEstimate {
                    quads: random(0),
                    subjects: terms(1),
                    predicates: terms(2),
                    objects: terms(3),
                    graph_names: terms(4),
                })
            }
        }
    }
}

fn count<T: Eq + Hash>(terms: impl Iterator<Item = T>) -> TermsEstimate {
    let mut counts = HashMap::<T, usize>::new();
    for term in terms {
        *counts.entry(term).or_default() += 1;
    }
    let quads = counts.values().sum::<usize>();
    TermsEstimate {
        different: counts.len(),
        alike: counts.values().map(|count| count * count).sum::<usize>() / quads.max(1),
    }
}
