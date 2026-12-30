# mark-ik/oxigraph provenance and patch ledger

`mark-ik/oxigraph` is the family's fork of [Oxigraph](https://github.com/oxigraph/oxigraph),
kept under the upstream licence with the upstream authors. Mere's engine split
rules it (D155, D159): the 0.5 line with upstream's newer `oxiri`, `rand` and
`quick-xml` and its RDF/XML literal fix, so the family holds one version of each.

## Base

- Branch `mark-ik/0.5`, cut from upstream's 0.5 branch tip `8cdb53e6f`, one commit
  past `v0.5.13` (a sparopt correctness fix). `v0.5.14` is merged since `d4d6e9c2`.
- Crate versions and signatures stay on the 0.5 line; the re-exported `oxiri`
  types are 0.3 types.
- Retires when the family moves to an upstream release that carries all of this
  (expected: Oxigraph 0.6).

## Carried commits

Oldest first. Each is a `cherry-pick -x` of the upstream commit named, resolved
by hand where it conflicted with the 0.5 line. "none" means that the change is ours.

| Commit | Upstream | Purpose |
|---|---|---|
| 3556a996 | 8df60614e | rand 0.10 and getrandom 0.4 rows only; that commit's parser changes belong to main's new parser and are not taken. |
| a348ae6f | 7b37e7eb3 | quick-xml 0.39. |
| f1a84355 | 822b7c946 | quick-xml 0.40. |
| de48802b | 348f8e020 | quick-xml 0.42. |
| 9776968c | d14ac0b5c | oxiri 0.3.1, with oxjsonld's `resolve_iri` in its post-79554fa05 form. |
| 8a5240d0 | d4c8140b9 | RDF/XML: stop adding all prefixes to XML literals. |
| ffd2b3c0 | 79554fa05 | The JSON-LD testsuite un-ignores (the code is in 9776968c). |
| 8dad126f | none | Lock update for the moves above. |
| c4575594 | d4c8140b9 | The `testsuite/rdf-tests` submodule half of the RDF/XML fix (to `3d0b0613d`). |
| f33a89c4 | none | Ignored six SPARQL tests the newer rdf-tests adds; the three commits below un-ignore them. |
| 26d0720c | c29be036 (re-expressed) | Boolean keywords match case-insensitively (2 lines on the 0.5 peg parser). |
| 66177af1 | 3a80a8b9 (in part) | The testsuite stops enabling `standard-unicode-escaping`; the 0.5 parser already treats escapes as SPARQL 1.2 says. spargebra keeps the feature, so its features stay those of 0.4.8. |
| cd71d9d7 | c0f77340 (re-expressed) | A SELECT expression binds its variable for the following ones (1 line). |
| e1526eb2 | none | md-5, sha1 and sha2 at 0.11 only; upstream's >=0.10,<0.12 ranges let a graph holding sha2 0.10 split spareval's digests across majors, which does not compile. |
| d4d6e9c2 | v0.5.14 | Merge of the release. |
| 207a758b | 0c076add | GROUP_CONCAT never returns a language tag. |
| 643bda81 | fdc32b5a | `GRAPH ?g { P }`: ?g is not bound inside of P. |
| 6b3c8d5f | 9744f1d4 | Zero-length paths from a term that is not in the graph. |
| c3bad631 | 40474b3a | SPARQL XML results: `\r` and the other line separators survive a round trip. |
| 99fa8846 | 2cd7e99c | JSON-LD: an invalid `@base` is ignored. |
| 72f2dd11 | cb2e5b73 | The `VERSION` line in N-Triples and N-Quads. |
| 87a7d6b2 | 1a297004 | JSON-LD: scoped contexts inside a container. |
| ed118169 | none | JSON-LD: a limit on nesting, see below. |
| 12ca5475 | none | The subject of a triple term expression is an IRI or a variable. |
| fe51704c | none | An aggregate inside an aggregate is a syntax error. |
| a13b4c67 | none | Aggregates in CONSTRUCT, DESCRIBE and ASK. |
| 53df6563 | none | `BNODE(label)` gives one blank node per solution and label. |
| b89b2151 | none | JSON-LD: the `rdfDirection` and `expandContext` options. |
| 4e0ce088 | dc726714 | A limit of 128 nested triple terms in the parsers. |
| 1b7ac300 | none | Function arguments are parsed once, see below. |
| 7a9221d6 | none | SPARQL: limits on nesting and depth, see below. |
| bb149216 | none | A negated property set returns each pair of nodes once. |
| 12254c8b | none | sparopt: the join planner, see below. |
| 10e28260 | 6744b62d | `<` and `<=` are errors on triple terms. |
| 642ec8ba | b6af2598 | Computed floats and doubles are written in their canonical form (`1.0E0`). |
| efe02884 | 1392252f | STR returns the text of a literal as it was written. |
| 9db2fd11 | 6fdbd465 | The `xsd:string` cast follows XPath. |
| e4f7f0cd | d12ec9cc | Very small floats and doubles are written without a failure. |
| f2036e4e | b408687a | Overflow checks when a float or a double is cast to an integer. |
| 6253abac | acbd9c4b | An integer outside the range of its derived type is ill-typed. |
| fceaaad1 | 314ac363 | RDF/XML: namespace prefixes are unescaped. |
| 5fef1c1c | b049f293 | RDF/XML: a predicate without a local part is refused by the serializer. |
| 8c797957 | 6c0063da | RDF/XML: a limit on the size of expanded entities. |
| e7fcdb7b | 86604435 | RDF/XML: an unclosed document is an error. |
| 70d1702d | 2799f720 | SPARQL XML results: whitespace around a literal is kept. |
| 64d0011c | 5e77d401 | SPARQL results: an incomplete boolean result is an error. |
| eeef9581 | 6757cd8f | CONSTRUCT returns the errors met when it reads terms. |
| 40f3114d | c136d16e | The evaluator stops working once there is an error. |
| 95ba3cee | 680e8998 | MINUS returns the errors of its right side. |
| 7a010825 | 5507799d | ORDER BY computes its keys once per solution. |
| e7ba3e8f | 60487fc8 | No intermediate buffer in a cartesian product. |
| a62d430c | 7ce152a1 | A triple that is in several merged graphs is returned once. |
| 541bad3d | 506c6be4 | Loops that do not read the dataset check the cancellation token. |
| ad14201c | 78734be8 | `COUNT(expr)` skips the solutions where `expr` is an error. |
| fe07a1b6 | 49933fd7 | A template without variables is instantiated once. |
| 035b0ae3 | none | The errors in EXISTS and OFFSET are returned, see below. |
| 0501bebc | none | The testsuite handlers of the negative evaluation tests, removed by fdc32b5a. |
| 00d517bd | e0f286b0 (its test only) | Zero-length paths are not used in a for loop join with a bound end. |
| 59fc6c76 | none | The smallest negative floats and doubles are written without a failure; e4f7f0cd left the buffer one byte short. |
| 5cd246b6 | none | CSV results: an IRI with a comma is quoted, and a triple term is written as SPARQL 1.2 says. |
| 832346c2 | none | `CancellationToken::with_check`: a token that cancels itself, for a time limit. |
| f1bcd97b | none | `QuerySolution::into_values`: the values of a row without a copy. |
| a78e30bd | none | `SELECT *` keeps the order in which the query names its variables, as W3C's CSV tests want. |
| 0b80c957 | none | For loop joins check the cancellation token. |
| 68fc8ac0 | none | EXISTS is evaluated after the other operands of `&&` and `\|\|`. |
| 65d33708 | 6b243ab1, 6caac536, aadee626 (in part) | Joins are ordered by their estimated cost, see below. |
| 6cc6bba4 | none | `ExpressionTerm::from_typed_literal`: a value from the text of a literal. |
| f5c07665 | none | GROUP BY and SERVICE keep the variables and the graph of the outer pattern. |
| 3b7547fc | none | GROUP BY keeps the types of the outer variables. |
| 3ba755af | none | Long queries stop at once and can be limited in memory, see below. |
| 3b25ce1a | none | A graph that a query names twice with FROM NAMED is read once. |
| 3998e5fe | none | `COUNT(DISTINCT *)` does not compare the blank nodes of a pattern. |
| b629db00 | none | The hash tables of large results grow in small steps, see "Long queries". |
| 1430b243 | none | Counts and different values without returning each quad, see below. |
| c8e8a74b | 0aaefd78 (in part) | The text of a query or an update keeps its meaning, see below. |
| 5102367e | none | `inf`, `infinity` and `nan` are not read as floats or doubles. |
| 9dd52a0f | none | A duration that ends with its `T` is an error. |
| bd23ab1c | none | The first node of a path such as `:p*` or `^:p` can be a literal. |
| adf78c8a | none | The planner knows that a SERVICE gets no value from the outer pattern. |
| 2627a11b | 7c34c2e0 | RDF/XML: the value of an entity can name an entity that is declared later. |
| 68510a12 | 8f93808d | RDF/XML: `xml:lang=""` means no language. |
| c49f35cc | c14ea928 | RDF/XML: a relative `xml:base` is resolved against the one of its parent. |
| 9f57ee2c | 57d9693c | RDF/XML: `its:dir=""`, and the inherited direction for the text of a property. |
| 48db023c | 56f3f1d0 | RDF/XML: an error names `rdf:about`, not `rdf:resource`. |
| b753e2c2 | 92d67d26 | RDF/XML: other attributes beside `rdf:parseType` are errors. |
| f499056a | 693ee4e2 | RDF/XML: `rdf:resource`, `rdf:datatype` and `rdf:parseType` on a node element are errors. |
| d05d111e | 6dc12128 | RDF/XML: an empty `rdf:parseType="Literal"` is an empty XML literal. |
| 98a658c3 | bda21451 | RDF/XML: tests of unknown values of `rdf:parseType`. |
| d2241e22 | a0f2b4d1 | RDF/XML: `rdf:annotation` with `rdf:annotationNodeID` is an error. |
| 27365685 | 6901b08b | JSON-LD: an absolute IRI whose scheme is also a prefix is written so that it is read back. |
| fe65fd11 | 70783d0d | JSON-LD: a relative IRI that looks like a term set to null. |
| b6011d89 | 4099e2b0 | JSON-LD: whole numbers below 10^21 are `xsd:integer`. |
| bf829bcd | 23876d8c | JSON-LD: a free-floating `@list` does not take the other properties with it. |
| 9fd45ae7 | c122a57b | SPARQL XML results: an incomplete list of solutions is an error. |
| 471f0f72 | 4e1d2efc | A double without a digit before its exponent is an error. |
| d8820ea9 | 3155fb61 | `IN ()` does not need the boolean value of its left side. |
| 5f4023ca | 4c58a12a | The same, through `isIRI` in place of `sameTerm`. |
| e9a3d3e9 | 8fb74a66 (re-expressed) | PREFIX, BASE and VERSION between two updates, see below. |
| 4ef078d2 | 057c5e19 | A duration can be added to a date or a time from the left too. |
| 6c29ed7b | 83f4a05d (re-expressed) | RDFC-1.0 counts each relationship of a blank node. |
| ec9616b3 | c38e710f | Parallel parsers of N-Triples and N-Quads share their blank nodes. |
| ded97afa | none | A test of OPTIONAL accepts the hash join that this branch chooses. |
| 91c89602 | 486233b6 (re-expressed) | `rdf:langString` without a language is an error in every reader, see below. |
| f530cd3b | none | Filters that name a value or compare two of them are look-ups and joins, see below. |
| c80e6496 | 619569d8 (re-expressed) | Turtle, TriG and N3: after an error in a graph, what follows stays in this graph. |
| bcba8a2e | none | N3: a statement with only a subject, as in `{ :a . }`, gave the one around it a wrong subject. |
| 50243669 | 9da8d305 | RDF/XML: no invented namespace for the name of a type such as `1Class`. |
| 5191710b | none | RDF 1.2: a triple term and a reified triple can have a long string, as in `<<( :a :b """c""" )>>`. |
| a32d1cbe | none | RDF 1.2: a graph can end with a reified triple alone, as in `:g { << :a :b :c >> }`. |
| 2553580a | none | RDF/XML: the reader of a part of a file can know the `rdf:ID`s of the parts before it. |
| 4545aed8 | none | JSON-LD: a remote context that names one that can't be loaded is an error, and not a crash. |
| 8ea4af9d | none | JSON-LD: `JsonLdContextCache`, remote contexts that several parsers load and process once. |
| 633907a1 | none | SPARQL: the longest token is taken, so `?a<?b&&?c>?d` has an IRI in it (W3C's syn-bad-26). |
| c1aa2c1e, 8dd6e4fc | none | JSON-LD: a context that asks for too much work is an error, for example one that imports itself, and `JsonLdParser::with_context_budget`. |
| 835c518b | none | JSON-LD: a relative `@vocab` or `@base` without a base IRI is an error. A `@base` with wrong characters is still ignored (99fa8846). |
| f9033fa5 | none | JSON-LD: a context's `@protected`, its address and the right to define protected terms again are also for a term that another one names before its turn. |
| 9692b955 | none | JSON-LD: the expansion is written anew after W3C's algorithm, see below. |

## Re-expressed fixes

Upstream fixed the three SPARQL commits above only on main's rewritten (Chumsky)
parser, so they do not cherry-pick onto 0.5; the fork carries small equivalents
(engine-split D160, D162). At 0.6 they drop: upstream's own fixes replace them.
With them the fork's testsuite runs with no ignores of the family's.

The fork also applies successive type-scoped JSON-LD contexts to the accumulated
active context. This preserves the claims from both types in the W3C EdDSA
Data Integrity Appendix B.2 vector. The type term definitions still come from
the original context, as required by the JSON-LD 1.1 expansion algorithm.
[Expansion algorithm, step 11.2](https://www.w3.org/TR/json-ld11-api/#expansion-algorithm)

## Changes of our own

- Large GROUP_CONCAT cells (Mere standards-scale D24 and D28): grow bounded
  UTF-8 blocks and poll cancellation during assembly. A dataset can share
  plain text at SELECT delivery. The ordinary row cursor copies in bounded
  steps. The optional cell cursor sees only confirmed solutions.

They are here because upstream has not fixed them on the 0.5 line, or at all.
Nothing of it was sent upstream.

**Limits.** The readers and the evaluator call themselves for each level of an
input, so a deep one overflowed the stack, which ends the process.

- `JsonLdParser`: 128 levels, 64 term definitions that wait for each other.
- `SparqlParser::with_max_nesting`: 128 groups, brackets, calls or triple terms.
- `SparqlParser::with_max_depth`: 256 levels of the algebra. The elements that follow
  each other in a group are nested in the algebra, so this also limits their number.
- Up to 32 operands of `UNION`, `||`, `&&`, `|` or `FILTER` keep the left-associative
  form, and more of them are a balanced tree. Mere hashes the text of its rules, so a
  change of the form of short operations would change the identity of its rule packs.

**Parsing time.** The arguments of SUBSTR, REGEX, REPLACE and GROUP_CONCAT were parsed
again for each alternative of the grammar, so the time doubled at each nested level.

**Expansion of JSON-LD.** `lib/oxjsonld/src/expansion.rs` is ours since 9692b955, so what upstream
changes there has to be made again by hand. Upstream's kept what is in an object again for each
object around it, and read some documents in another way than W3C's algorithm. The commit lists
them, and `tests/expansion.rs` has one of each. W3C's test suites have none of them.

- What stands under a key that the context doesn't know is not read (step 13.3 of the algorithm).
- An isolated root graph gives default-graph statements when a set wraps it, when
  `@nest` supplies it, or when sibling values disappear during expansion. An array
  containing the graph object retains its named graph (Expansion steps 14, 17.2 and 18,
  and the `expand()` API's step 8.1).
- Mere compares the reader with `mere-jsonld`, which follows the text of the algorithm, over random
  documents (`crates/graph/jsonld/tests/reader`).
- The reader decides as it reads, so a few documents are still an error for it alone. In them a key
  that says nothing, for example one with `{"@value": null}`, stands beside `@value`, `@list` or
  `@graph`, or a type map has a literal with a type.

**Planning.** `sparopt` can't be cancelled, and its time grew with the 4th power of the
number of joined patterns: 255 patterns with the same subject took 33 s, and take 76 ms
now. The plan could also change the answer, because a pattern in a for loop join sees
the variables of the outer part. `testsuite/oxigraph-tests` has a test for each case
that was found: MINUS, LIMIT, BIND, EXISTS and zero-length paths in a for loop, a FILTER
with a MINUS in an EXISTS, `GRAPH ?g` pushed in a MINUS.

**Order of the joins.** The plan with the lowest estimated cost is taken (`join_planner.rs`
and `estimate.rs` of `sparopt`). Upstream orders joins by a fixed guess for each shape of
pattern and uses a for loop whenever it can.

- A dataset can tell how many quads a pattern has, how many different terms these have in
  each place, and how unevenly they use them (`estimate_internal_quads` of
  `QueryableDataset`). Without it the planner guesses as before.
- A join is a hash join or a for loop, whichever is cheaper, and OPTIONAL too. MINUS becomes
  FILTER NOT EXISTS if its left side is small. Two groups of patterns can be joined before
  they are joined with each other.
- A plan that returns its first solution early is preferred, unless something above it needs
  all the solutions anyway.
- Nested patterns are planned with what the outer ones bind. This follows `6b243ab1`,
  `6caac536` and `aadee626`, which are for the optimizer of 0.6.
- `lib/spareval/tests/plans.rs` evaluates each query without a plan and with plans that come
  from no, exact and random estimates, and compares the solutions. The random ones matter: a
  plan that gives a wrong answer is only found if something chooses it.

**Long queries.** Each solution that a join, a sort or a group kept was an allocation of
its own, and nothing checked the cancellation while they were sorted or freed. A cancelled
sort of 5 million solutions went on for 9 s, and a group for 1.5 s.

- `rows.rs` copies the solutions in pieces of 1,024. Joins, MINUS, DISTINCT, GROUP BY,
  property paths and CONSTRUCT look them up there. A hash table with 65,536 places is split
  in two when it is full, because making a large one larger took up to 15 ms.
- `sort.rs` writes the keys of ORDER BY as bytes that are in the order of SPARQL, and sorts
  only what is read. With a LIMIT only the solutions that can be returned are kept.
- `aggregate.rs` keeps the states of all the groups of an aggregate together.
- `limits.rs` checks the cancellation in all of them and counts their memory.
  `QueryEvaluator::with_memory_limit` ends a query with `QueryEvaluationError::MemoryLimit`.
  The error is returned before what was kept is freed, because that takes tens of
  milliseconds for millions of solutions.
- A join returns each solution, and a property path each node, as soon as it is found.

**Counts.** A query like `SELECT DISTINCT ?p { ?s ?p ?o }` or
`SELECT ?p (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?p` read each quad, although an index
has the quads with the same predicate next to each other.

- A dataset can implement `count_internal_quads` and `count_internal_quads_by` of
  `QueryableDataset`. Both return `None` by default, and then the quads are read.
- `counting.rs` uses them for COUNT, with or without DISTINCT, for GROUP BY with one variable
  or none, and for SELECT DISTINCT with one variable. The pattern has to be a single quad
  pattern without a repeated variable, over one graph or over all the named ones.
- DISTINCT is applied before ORDER BY if the order only depends on the projected variables.
- `lib/spareval/tests/counting.rs` compares the solutions with those of a dataset that can't
  count, and checks which queries read no quad.

**Equal values.** `?s a ?t FILTER(?t = :Person)` read the type of everything, and two patterns that
only `FILTER(?a = ?b)` connects were compared each with each.

- `known_values.rs` of `sparopt` finds the conditions that tell the value of a variable of a quad
  pattern or a path: a constant, one of several with `IN`, or something that is computed from what is
  known before. `lookup.rs` of `spareval` reads only what has this value.
- `1`, `01`, `1.0` and `1e0` are equal, and so are two texts of the same moment. Where several terms can
  be equal to a value, they are found by a hash of the value (`values.rs`). The filter still decides.
- Two patterns that `=` or `sameTerm` connects are joined by the values, also if these are computed, as in
  `LCASE(?a) = LCASE(?b)`. The planner sees them as connected and takes a hash join
  (`equal_values` of `JoinAlgorithm` and `LeftJoinAlgorithm`) or a for loop (`lookup_join.rs`).
- A condition with `RAND`, `UUID`, `BNODE`, `EXISTS` or a function of the host is only a filter, as before.
- `lib/spareval/tests/equal_values.rs` compares the solutions with those of a filter that tells nothing,
  over terms that are equal without being the same, and says how many quads a query reads.

**The text of a query.** `(?a + ?b) * ?c` was written as `?a + ?b * ?c`. A filter could end up in
the group around its own, the DISTINCT, LIMIT and OFFSET of a nested SELECT were taken for those of
the outer one, and WITH was written as USING, which hides the named graphs.

- Brackets and braces are only added where the text would be read in another way without them.
  Upstream's `0aaefd78` adds them everywhere. Mere hashes the text of its rules, so that would
  change the identity of its rule packs, and so will a move to 0.6.
- The testsuite evaluates each query and each update of W3C a second time, from its text.
- One form is still written with another meaning: inside of an EXISTS or a LATERAL, a SELECT with
  GROUP BY that uses a variable of the outer pattern, does not group by it, and gets it back from
  its VALUES.

**Errors.** An error raised in an EXISTS or skipped by an OFFSET was lost, so a
cancelled query could end like a complete one.

**Updates.** A BASE can stand after each `;` of an update. `Update::operation_base_iri` returns the
one in scope for an operation, and `Update::base_iri` is the one of the last operation. Upstream
keeps it in the operations, which would change `GraphUpdateOperation`. An `Update` has a private
field for it, so a program can no longer build one from its parts. None of the family did.

**Text of a language.** `Literal::try_new_typed_literal` refuses `rdf:langString` and
`rdf:dirLangString`, and every reader uses it unless it is lenient: N-Quads could not be read back
with such a literal. Upstream made `new_typed_literal` itself fallible.

## Corrections of upstream's main

Upstream's main was compared with this branch up to `a0f2b4d1` (2026-12-25). What corrects an error
that this branch had is in the table above. The rest was left out for a reason:

| Upstream | Reason |
|---|---|
| 9f49c798 | The readers of this branch compare the length of their data with the limit, not that of the buffer. |
| 460f8c5b | 035b0ae3 returns the errors in EXISTS already. |
| b0be18d3 | The estimates of this branch count the graphs of a graph variable already. |
| 1d8325a5, 90fa7463, a8b18012 | Errors of main that this branch does not have. |
| 0742adaf | COPY, MOVE and ADD as operations of their own: another `GraphUpdateOperation`. |
| 3439d992, 229581b7 | They change signatures. |
| de12dae9 | The text of a DESCRIBE, which SPARQL doesn't define. |
| 8ee0d5fe, 4d1ba379 | Joins through `sameTerm`, for the planner of 0.6: f530cd3b has them and those through `=`. |
| 4f4577c1 | 3b25ce1a reads a repeated graph once already. |
| cd1a64e5, 973db38e, 1463ac40, b6ed248c, a62bba74 | `spargeo`, which the family does not use. |

## Moving the fork

1. Merge a new 0.5.x tag in `mark-ik/0.5`. It is not a rebase: the resolved locks
   recorded by the consumers name commits of this branch, and a rebase would remove them.
2. Run `cargo check --workspace --all-targets`, each library crate's tests with
   `--all-features`, `cargo test -p oxigraph --no-default-features --features rdf-12`, and
   `cargo test -p oxigraph-testsuite`. A rocksdb build needs `LIBCLANG_PATH` pointing at a
   host clang.
3. Mere's conformance harness is the family's measure: its ledger rows must not move
   backwards.
4. Run the tests in `testsuite/oxigraph-tests` of upstream's newest main over this branch. They
   found errors that W3C's tests don't cover. The wording of messages, the form of plans and the
   commits left out above are known differences.
5. Update this file.
