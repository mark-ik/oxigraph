//! A dataset with estimates that are exact or wrong, to get all the kinds of plans

use oxrdf::{Dataset, GraphName, NamedNode, Quad, Term};
use spareval::{InternalQuad, Precision, QueryableDataset};
use std::cell::Cell;
use std::collections::HashSet;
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

    fn quad_count(
        &self,
        s: Option<&Term>,
        p: Option<&NamedNode>,
        o: Option<&Term>,
        g: Option<&GraphName>,
    ) -> Precision<u64> {
        self.measure((s, p, o, g), || {
            self.quads(p, g)
                .filter(|q| {
                    s.is_none_or(|s| *s == Term::from(q.subject.clone()))
                        && o.is_none_or(|o| *o == q.object)
                })
                .count()
        })
    }

    fn distinct_subject_count(
        &self,
        p: Option<&NamedNode>,
        g: Option<&GraphName>,
    ) -> Precision<u64> {
        self.measure((1, p, g), || {
            self.quads(p, g)
                .map(|q| q.subject)
                .collect::<HashSet<_>>()
                .len()
        })
    }

    fn distinct_object_count(
        &self,
        p: Option<&NamedNode>,
        g: Option<&GraphName>,
    ) -> Precision<u64> {
        self.measure((2, p, g), || {
            self.quads(p, g)
                .map(|q| q.object)
                .collect::<HashSet<_>>()
                .len()
        })
    }

    fn distinct_predicate_count(&self, g: Option<&GraphName>) -> Precision<u64> {
        self.measure((3, g), || {
            self.quads(None, g)
                .map(|q| q.predicate)
                .collect::<HashSet<_>>()
                .len()
        })
    }

    fn named_graph_count(&self) -> Precision<u64> {
        self.measure(4, || {
            self.quads(None, None)
                .map(|q| q.graph_name)
                .collect::<HashSet<_>>()
                .len()
        })
    }
}
impl WithEstimates<'_> {
    fn quads(&self, p: Option<&NamedNode>, g: Option<&GraphName>) -> impl Iterator<Item = Quad> {
        let named_only = g.is_none();
        self.dataset
            .quads_for_pattern(None, p, None, g)
            .filter(move |q| !named_only || !q.graph_name.is_default_graph())
    }
    fn measure(&self, key: impl Hash, count: impl FnOnce() -> usize) -> Precision<u64> {
        match self.estimates {
            Estimates::Unknown => Precision::Absent,
            Estimates::Exact => Precision::Exact(count() as u64),
            Estimates::Random(seed) => {
                let hash = BuildHasherDefault::<DefaultHasher>::default().hash_one((key, seed));
                Precision::Inexact((1_u64 << (hash % 31)) - 1)
            }
        }
    }
}
