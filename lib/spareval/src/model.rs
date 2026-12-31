use crate::error::QueryEvaluationError;
use oxrdf::{Term, Triple, Variable};
pub use sparesults::QuerySolution;
use sparesults::{
    ReaderQueryResultsParserOutput, ReaderSolutionsParser, SliceQueryResultsParserOutput,
    SliceSolutionsParser,
};
use std::io::Read;
use std::sync::Arc;

/// Results of a [SPARQL query](https://www.w3.org/TR/sparql11-query/).
pub enum QueryResults<'a> {
    /// Results of a [SELECT](https://www.w3.org/TR/sparql11-query/#select) query.
    Solutions(QuerySolutionIter<'a>),
    /// Result of a [ASK](https://www.w3.org/TR/sparql11-query/#ask) query.
    Boolean(bool),
    /// Results of a [CONSTRUCT](https://www.w3.org/TR/sparql11-query/#construct) or [DESCRIBE](https://www.w3.org/TR/sparql11-query/#describe) query.
    Graph(QueryTripleIter<'a>),
}

impl<'a> From<QuerySolutionIter<'a>> for QueryResults<'a> {
    #[inline]
    fn from(value: QuerySolutionIter<'a>) -> Self {
        Self::Solutions(value)
    }
}

impl From<bool> for QueryResults<'_> {
    #[inline]
    fn from(value: bool) -> Self {
        Self::Boolean(value)
    }
}

impl<'a> From<QueryTripleIter<'a>> for QueryResults<'a> {
    #[inline]
    fn from(value: QueryTripleIter<'a>) -> Self {
        Self::Graph(value)
    }
}

impl<'a, R: Read + 'a> From<ReaderQueryResultsParserOutput<R>> for QueryResults<'a> {
    #[inline]
    fn from(output: ReaderQueryResultsParserOutput<R>) -> Self {
        match output {
            ReaderQueryResultsParserOutput::Solutions(output) => Self::Solutions(output.into()),
            ReaderQueryResultsParserOutput::Boolean(output) => Self::Boolean(output),
        }
    }
}

impl<'a> From<SliceQueryResultsParserOutput<'a>> for QueryResults<'a> {
    #[inline]
    fn from(output: SliceQueryResultsParserOutput<'a>) -> Self {
        match output {
            SliceQueryResultsParserOutput::Solutions(output) => Self::Solutions(output.into()),
            SliceQueryResultsParserOutput::Boolean(output) => Self::Boolean(output),
        }
    }
}

/// A confirmed binding. Shared text denotes a simple string literal, never an IRI.
#[derive(Clone, Debug)]
pub enum SolutionCell {
    Term(Term),
    // Arc<str> would require another uninterruptible copy of the dictionary entry.
    #[expect(clippy::rc_buffer)]
    Text(Arc<String>),
}

type CellRow = Vec<Option<SolutionCell>>;
type CellSource<'a> = Box<dyn Iterator<Item = Result<CellRow, QueryEvaluationError>> + 'a>;
enum Source<'a> {
    Ready(Box<dyn Iterator<Item = Result<QuerySolution, QueryEvaluationError>> + 'a>),
    Shared(CellSource<'a>, crate::CancellationToken),
}

/// An iterator over [`QuerySolution`]s.
///
/// ```
/// use oxrdf::Dataset;
/// use spareval::{QueryEvaluator, QueryResults};
/// use spargebra::SparqlParser;
///
/// let query = SparqlParser::new().parse_query("SELECT ?s ?o WHERE { ?s ?p ?o }")?;
/// let evaluator = QueryEvaluator::new();
/// if let QueryResults::Solutions(solutions) = evaluator.prepare(&query).execute(&Dataset::new())?
/// {
///     for solution in solutions {
///         println!("{:?}", solution?.get("s"));
///     }
/// }
/// # Result::<_, Box<dyn std::error::Error>>::Ok(())
/// ```
pub struct QuerySolutionIter<'a> {
    variables: Arc<[Variable]>,
    iter: Source<'a>,
}

impl<'a> QuerySolutionIter<'a> {
    pub(crate) fn from_cells(
        variables: Arc<[Variable]>,
        token: crate::CancellationToken,
        iter: CellSource<'a>,
    ) -> Self {
        Self {
            variables,
            iter: Source::Shared(iter, token),
        }
    }

    /// Advances the same cursor as Iterator::next, retaining any shared text.
    pub fn next_cells(
        &mut self,
    ) -> Option<Result<Vec<Option<SolutionCell>>, QueryEvaluationError>> {
        match &mut self.iter {
            Source::Shared(rows, _) => rows.next(),
            Source::Ready(rows) => rows.next().map(|row| {
                row.map(|r| {
                    r.values()
                        .iter()
                        .cloned()
                        .map(|c| c.map(SolutionCell::Term))
                        .collect()
                })
            }),
        }
    }

    /// Construct a new iterator of solutions from an ordered list of solution variables and an iterator of solutions
    pub fn new(
        variables: Arc<[Variable]>,
        iter: impl IntoIterator<Item = Result<QuerySolution, QueryEvaluationError>> + 'a,
    ) -> Self {
        Self {
            variables,
            iter: Source::Ready(Box::new(iter.into_iter())),
        }
    }

    /// Construct a new iterator of solutions from an ordered list of solution variables and an iterator of solution tuples
    /// (each tuple using the same ordering as the variable list such that tuple element 0 is the value for the variable 0...)
    pub fn from_tuples(
        variables: Arc<[Variable]>,
        iter: impl IntoIterator<Item = Result<Vec<Option<Term>>, QueryEvaluationError>> + 'a,
    ) -> Self {
        Self::new(
            Arc::clone(&variables),
            iter.into_iter().map(move |values| {
                Ok(QuerySolution::new_unchecked(
                    Arc::clone(&variables),
                    values?,
                ))
            }),
        )
    }

    /// The variables used in the solutions.
    ///
    /// ```
    /// use oxrdf::{Dataset, Variable};
    /// use spareval::{QueryEvaluator, QueryResults};
    /// use spargebra::SparqlParser;
    ///
    /// let query = SparqlParser::new().parse_query("SELECT ?s ?o WHERE { ?s ?p ?o }")?;
    /// let evaluator = QueryEvaluator::new();
    /// if let QueryResults::Solutions(solutions) = evaluator.prepare(&query).execute(&Dataset::new())?
    /// {
    ///     assert_eq!(
    ///         solutions.variables(),
    ///         &[Variable::new("s")?, Variable::new("o")?]
    ///     );
    /// }
    /// # Result::<_, Box<dyn std::error::Error>>::Ok(())
    /// ```
    #[inline]
    pub fn variables(&self) -> &[Variable] {
        &self.variables
    }
}

impl Iterator for QuerySolutionIter<'_> {
    type Item = Result<QuerySolution, QueryEvaluationError>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.iter {
            Source::Ready(rows) => rows.next(),
            Source::Shared(rows, token) => rows.next().map(|row| {
                let mut values = Vec::with_capacity(self.variables.len());
                for cell in row? {
                    values.push(match cell {
                        None => None,
                        Some(SolutionCell::Term(t)) => Some(t),
                        Some(SolutionCell::Text(text)) => {
                            let mut value = crate::text::buffer(text.len());
                            let mut tail = text.as_str();
                            while !tail.is_empty() {
                                token.ensure_alive()?;
                                let n = tail.floor_char_boundary(crate::text::BLOCK);
                                value.push_str(&tail[..n]);
                                tail = &tail[n..];
                            }
                            token.ensure_alive()?;
                            Some(oxrdf::Literal::from(value).into())
                        }
                    });
                }
                Ok(QuerySolution::new_unchecked(
                    Arc::clone(&self.variables),
                    values,
                ))
            }),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.iter {
            Source::Ready(r) => r.size_hint(),
            Source::Shared(r, _) => r.size_hint(),
        }
    }
}

impl<'a, R: Read + 'a> From<ReaderSolutionsParser<R>> for QuerySolutionIter<'a> {
    #[inline]
    fn from(parser: ReaderSolutionsParser<R>) -> Self {
        Self {
            variables: parser.variables().into(),
            iter: Source::Ready(Box::new(
                parser.map(|r| r.map_err(|e| QueryEvaluationError::Unexpected(e.into()))),
            )),
        }
    }
}

impl<'a> From<SliceSolutionsParser<'a>> for QuerySolutionIter<'a> {
    #[inline]
    fn from(parser: SliceSolutionsParser<'a>) -> Self {
        Self {
            variables: parser.variables().into(),
            iter: Source::Ready(Box::new(
                parser.map(|r| r.map_err(|e| QueryEvaluationError::Unexpected(e.into()))),
            )),
        }
    }
}

/// An iterator over the triples that compose a graph solution.
///
/// ```
/// use oxrdf::Dataset;
/// use spareval::{QueryEvaluator, QueryResults};
/// use spargebra::SparqlParser;
///
/// let query = SparqlParser::new().parse_query("CONSTRUCT WHERE { ?s ?p ?o }")?;
/// let evaluator = QueryEvaluator::new();
/// if let QueryResults::Graph(triples) = evaluator.prepare(&query).execute(&Dataset::new())? {
///     for triple in triples {
///         println!("{}", triple?);
///     }
/// }
/// # Result::<_, Box<dyn std::error::Error>>::Ok(())
/// ```
pub struct QueryTripleIter<'a> {
    iter: Box<dyn Iterator<Item = Result<Triple, QueryEvaluationError>> + 'a>,
}

impl<'a> QueryTripleIter<'a> {
    pub fn new(iter: impl Iterator<Item = Result<Triple, QueryEvaluationError>> + 'a) -> Self {
        Self {
            iter: Box::new(iter),
        }
    }
}

impl Iterator for QueryTripleIter<'_> {
    type Item = Result<Triple, QueryEvaluationError>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.iter.next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }
}
