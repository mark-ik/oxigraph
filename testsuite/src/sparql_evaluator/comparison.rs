//! Blank node names can change, but the renaming covers the entire result.
#[cfg(feature = "rdf-12")]
use oxigraph::model::NamedOrBlankNode;
use oxigraph::model::{BlankNode, Term, Variable};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

type Row = [(Variable, Term)];

#[derive(Default)]
struct Renaming<'a> {
    forward: HashMap<&'a BlankNode, &'a BlankNode>,
    reverse: HashMap<&'a BlankNode, &'a BlankNode>,
    trail: Vec<(&'a BlankNode, &'a BlankNode)>,
}

impl<'a> Renaming<'a> {
    fn bind(&mut self, left: &'a BlankNode, right: &'a BlankNode) -> bool {
        if let Some(value) = self.forward.get(left) {
            return *value == right;
        }
        if self.reverse.contains_key(right) {
            return false;
        }
        self.forward.insert(left, right);
        self.reverse.insert(right, left);
        self.trail.push((left, right));
        true
    }
    fn rollback(&mut self, mark: usize) {
        for (left, right) in self.trail.drain(mark..) {
            self.forward.remove(left);
            self.reverse.remove(right);
        }
    }
    fn term(&mut self, left: &'a Term, right: &'a Term) -> bool {
        match (left, right) {
            (Term::BlankNode(a), Term::BlankNode(b)) => self.bind(a, b),
            #[cfg(feature = "rdf-12")]
            (Term::Triple(a), Term::Triple(b)) => {
                let subject =
                    if let (NamedOrBlankNode::BlankNode(x), NamedOrBlankNode::BlankNode(y)) =
                        (&a.subject, &b.subject)
                    {
                        self.bind(x, y)
                    } else {
                        a.subject == b.subject
                    };
                subject && a.predicate == b.predicate && self.term(&a.object, &b.object)
            }
            _ => left == right,
        }
    }
    fn row(&mut self, left: &'a Row, right: &'a Row) -> bool {
        left.len() == right.len()
            && left
                .iter()
                .zip(right)
                .all(|((x, a), (y, b))| x == y && self.term(a, b))
    }
}

fn runs(rows: &[Vec<(Variable, Term)>], lax: bool) -> Vec<&Row> {
    let mut result = rows.iter().map(Vec::as_slice).collect::<Vec<_>>();
    if lax {
        result.dedup();
    }
    result
}

fn bag(rows: &[Vec<(Variable, Term)>], lax: bool) -> HashMap<&Row, usize> {
    let mut counts = HashMap::new();
    for row in rows {
        let count = counts.entry(row.as_slice()).or_insert(0);
        if lax {
            *count = 1;
        } else {
            *count += 1;
        }
    }
    counts
}

fn ground(row: &Row) -> bool {
    row.iter()
        .all(|(_, term)| matches!(term, Term::Literal(_) | Term::NamedNode(_)))
}

// Reject incompatible bags before branching on ambiguous blank nodes.
// This key only selects candidates. The full check still compares every term.
fn shape(row: &Row, count: usize) -> u64 {
    let mut key = DefaultHasher::new();
    count.hash(&mut key);
    for (var, term) in row {
        var.hash(&mut key);
        std::mem::discriminant(term).hash(&mut key);
        match term {
            Term::BlankNode(_) => {}
            #[cfg(feature = "rdf-12")]
            Term::Triple(t) => t.predicate.hash(&mut key),
            _ => term.hash(&mut key),
        }
    }
    key.finish()
}

pub(super) fn equivalent(
    left: &[Vec<(Variable, Term)>],
    right: &[Vec<(Variable, Term)>],
    ordered: bool,
    lax: bool,
) -> bool {
    if !lax && left.len() != right.len() {
        return false;
    }
    let mut names = Renaming::default();
    if ordered {
        let left = runs(left, lax);
        let right = runs(right, lax);
        return left.len() == right.len()
            && left.into_iter().zip(right).all(|(a, b)| names.row(a, b));
    }

    // Collapse duplicate rows before searching. A bijection preserves multiplicity.
    let left = bag(left, lax);
    let mut right = bag(right, lax);
    if left.len() != right.len() {
        return false;
    }
    let mut pending = Vec::new();
    for (row, count) in left {
        if ground(row) {
            if right.remove(row) != Some(count) {
                return false;
            }
        } else {
            pending.push((shape(row, count), row, count));
        }
    }
    // A locally valid choice may conflict with a later row. Keep a reversible
    // permutation rather than recursing once per row or cloning the maps.
    let mut available = right
        .into_iter()
        .map(|(row, count)| (shape(row, count), row, count))
        .collect::<Vec<_>>();
    pending.sort_unstable_by_key(|v| v.0);
    available.sort_unstable_by_key(|v| v.0);
    if pending
        .iter()
        .map(|v| v.0)
        .ne(available.iter().map(|v| v.0))
    {
        return false;
    }
    let mut chosen = Vec::new();
    let mut start = 0;
    while let Some(&(key, row, count)) = pending.get(chosen.len()) {
        let depth = chosen.len();
        let mark = names.trail.len();
        if let Some(index) = (start..available.len())
            .take_while(|&i| available[i].0 == key)
            .find(|&i| {
                let (_, candidate, n) = available[i];
                if count == n && names.row(row, candidate) {
                    true
                } else {
                    names.rollback(mark);
                    false
                }
            })
        {
            available.swap(depth, index);
            chosen.push((index, mark));
            start = depth + 1;
        } else if let Some((index, saved)) = chosen.pop() {
            available.swap(chosen.len(), index);
            names.rollback(saved);
            start = index + 1;
        } else {
            return false;
        }
    }
    true
}
