# Oxigraph 0.6 family fork

## Base and status

`mark-ik/0.6` starts at upstream [b3b209d7](https://github.com/oxigraph/oxigraph/commit/b3b209d73d7d600cc34ec31e77933054c92fb540).
This is a migration candidate, not the published family dependency.
`mark-ik/0.5` remains available with its own history and patch ledger.
Mere's standards and scale plan S12, D33 to D74 governs the migration.

## Differences

The first six entries adapt proposed fixes, not merged releases. Compare
each resolution against the corresponding regression cases before dropping
the local commit. Retain the behavior if an upstream change covers only
part of it.

| Local | Source in oxigraph/oxigraph | Reason |
|---|---|---|
| 781e6ca1 | [2183](https://github.com/oxigraph/oxigraph/pull/2183) at b78eb9c9 | Reject positive 2^63 in float and double to integer conversion; retain the negative bound. |
| 0ace4e19 | [2165](https://github.com/oxigraph/oxigraph/pull/2165) at 429df78e | Truncate decimal products toward zero at 18 places. Reject range overflow. |
| 9853b334 | [1981](https://github.com/oxigraph/oxigraph/pull/1981) at af9eaba2, originally d802cc00 | Ordered comparisons with numeric NaN are false. |
| 51e2e719 | [2086](https://github.com/oxigraph/oxigraph/pull/2086) at 8caa2964 | False effective boolean value for malformed numeric lexical forms. Local lint adjustments. |
| 904aa14c | [2147](https://github.com/oxigraph/oxigraph/pull/2147) at 1ba9e662 | Exclude generated variables from the distinct solution count. |
| 237573d9 | [2151](https://github.com/oxigraph/oxigraph/pull/2151) at 20ad755b | Adapt multiplicity handling for alternative and negated paths to the base evaluator. |
| e1334f13 | Reverses the grammar restriction in 03d22ff3 | Apply solution modifiers to ASK in both SPARQL editions. Retire when upstream accepts and evaluates them. |
| e5a549e9 | Local regression; retains base behavior | GROUP_CONCAT requires explicit STR for non-text inputs. Recheck any change to conversion. |
| df912e5c | 0.5 line bcba8a2e | Finish subject-only N3 statements so they do not replace the outer subject. Retire with equivalent parser behavior and regression coverage. |
| e5165ca5 | Local, replaces the hidden-variable workaround on 0.5 | Scope labelled BNODE to the solution, independently of bindings and distinct counts. Retire with equivalent query, expression and update behavior. |
| 371fd9c6 | Local test harness | Compare a single blank node bijection over all rows, including nested terms. Retire when the upstream checker detects split and merged identities. |
| 8d500b16 | 0.5 reader through 7a813cd6, including 9692b955 | Retain streaming expansion, correct root graph placement, context work limits and caching, direction and expansion options under the 0.6 parser. Retire on independent expansion agreement and equivalent controls. |
| 90a4c2e2 | Local regression; retains base dataset behavior | Preserve written decimal spellings and distinguish calculated decimal zero from 0.0. The binary Store is not the index used for this comparison. |
| bcdb3a36 | Local evaluation extension | Supply active graph, explicit missing arguments, cancellation and a shared clock without exposing a dataset. Keep graph-dependent calls inside their lexical scopes through optimization. Retire with equivalent callback and planning behavior. |
| e684895d | Local adapter for Rudof 9c76d2b5 | Accept expression errors only at explicitly optional positions. Preserve strict callbacks, legal IRI values and execution errors. Retire with equivalent per-position behavior. |
| 05719f9a | 0.5 reader 2553580a | Carry the set of rdf:ID values across fragments of one document. Retire with equivalent duplicate-ID checks across splits. |
| eb5d2077 | Local diagnostics | Keep Unicode columns and unwrapped messages alongside upstream byte offsets and columns. Retire on equivalent structured ranges. |
| 046566f5 | Local query limits and execution | Check lexical nesting and operator chains before recursion. Plan long basic joins in balanced batches and evaluate flat filters and dependent BIND runs without a recursive frame per operation. Retire on native and Wasm parity through cleanup. |
| 3cede022 | Local algebra guard | Balance associative joins, UNION and conditions. Keep ordered OPTIONAL, MINUS and mixed dependencies inside the recursive depth budget without reassociating them. Retire when both planning modes handle the boundary safely. |
| 3351006f | 0.5 line 832346c2 and 035b0ae3, adapted for 0.6 | Share self-checking cancellation across clones, stop ASK on cancellation and propagate errors through OFFSET. Keep 64-bit slice counters on Wasm. Upstream already covers the EXISTS controls. Retire with equivalent behavior. |
| 6588f39a | Local flat sequence limit | Count flat patterns, bindings, alternatives and filters at their own scope. Default to 4,096, separately from nesting and algebra depth. Retire with equivalent configurable controls for queries and updates. |
| 7a86f4ee | Local lexical access for templates | Expose just the variable and keyword tokens with byte ranges. Check SERVICE before prefix resolution and avoid replacing quoted or commented path text. Retire with equivalent lexer access. |
| 60469f4c | Local lexer configuration | The recursive Logos backend can overflow the stack on one Unicode token. Use its iterative backend until the default handles long tokens safely on native and Wasm. |
| 79f0011a | 0.5 line 58002557, adapted for 0.6 | Share confirmed result text, check during GROUP_CONCAT and final copies, and leave room for the OxString header. Retire when the upstream iterator offers bounded cancellation through the last result and shared text. |
| 4323f9f0 | 0.5 line 3ba755af, b629db00 and f530cd3b, adapted for 0.6 | Bound retained bytes and check cancellation within joins, sorts and aggregates. Use value candidates and lazy EXISTS probes. Retire with equivalent limits, multiplicity, read-error behavior and measured plans. |
| 4365cd83 | 0.5 line 1430b243, adapted for 0.6 | Ask the dataset for exact counts, including groups and single-term DISTINCT where safe. Retire when upstream supports the same exact index operations and scope, independently of planning estimates. |
| 8e4d16d4 | Local 0.6 callback compatibility | Avoid value pruning if a caller replaces an operator. Keep the ordinary number of evaluations. Retire with equivalent custom comparison support. |
| 2ecb0bea | 0.5 line f5c07665, 3b7547fc and adf78c8a, adapted for 0.6 | Keep local bindings and the active graph across SERVICE and grouping. Keep the remote query independent of the local input. |
| 24311cfa | 0.5 line a78e30bd | Preserve the projected column order for explicit SELECT *, including chained BINDs. Keep implicit projections sorted. |
| 11c62ed2 | 0.5 line f530cd3b, adapted for 0.6 | Probe fixed terms and batch correlated value lookups, including a filter above LATERAL. Retire when upstream matches index reads, preserves duplicates, cancellation and custom operator calls. |
| b526d18c | Local planner correction | Repeating a volatile binding in a lookup loop can give each duplicate a new UUID. Retire when the same bindings survive all estimates, including missing estimates. |
| 6c024fd5 | Local planner correction | Hide outer bindings not projected by a subquery. Retire when BOUND under LATERAL agrees with unoptimized evaluation for both projected and hidden names. |

Use the three compatible 0.11 digest requirements from upstream
7d2dfd26. The wider Debian ranges in 073f476e (still present at
7e6528bc) allow Cargo to select md-5 and sha1 0.11 but sha2 0.10
in one spareval build. Those crates then disagree on the Digest trait
for SHA256, SHA384 and SHA512. Recheck the Turnstone native build
with both dependency series in the graph before removing this change.

## Comparing the optimizer with b3b209d7

Keep the upstream actions, expected files and strict comparison unchanged.
The raw optimizer suite reports 37 differences in 171 cases. All 37
inputs use `SELECT *`. We keep the input column order for CSV consumers
(24311cfa). Reordering patterns in an expected query can change the
column order implied by its star. Two expectations, `filter_group_key`
and `optional_cost_without_statistics`, spell out another order.

The exceptions on this base are:

`filter_group_key`, `filter_on_bind`, `filter_selectivity_and`,
`filter_selectivity_equality`, `filter_selectivity_fallback`,
`filter_selectivity_no_statistics`, `filter_selectivity_not_equal_selective`,
`filter_selectivity_or`, `filter_selectivity_range`, `filter_selectivity_regex`,
`filter_selectivity_same_term`, `filter_selectivity_string`, `iri_in_class`,
`iri_in_predicate`, `join_enumeration`, `join_enumeration_bound_keys`,
`join_enumeration_bushy_lookup`, `join_enumeration_components`,
`join_enumeration_intermediate`, `join_enumeration_partial_statistics`,
`join_enumeration_single_row`, `lateral_path_sparse`, `lateral_union_reordering`,
`lateral_zero_length_path`, `lift_bind`, `lift_filter`, `lift_filter_bind`,
`lift_optional_right`, `optional_bound_graph_multiple_triples`,
`optional_cost_without_statistics`, `pair_bind`, `same_term_chain`,
`statistics_bound_graph`, `statistics_bound_predicate`,
`statistics_bound_subject`, `statistics_join_order`, `statistics_named_graph`.

For each, require the actual outer projection to have the **input** order
and the same variable multiset as the expected projection. All operations
below it must match exactly with the action's own statistics, including
the absence of statistics. Check this separately from the raw suite.
An exception here does not excuse a different column, operation or answer.

Run with and without optimization on Mere's index. Compare columns,
duplicate rows and the groups sharing each generated ID. Use fixed inputs
for volatile expressions and ordered controls for slices. Adding measured
statistics to queries supplied without a dataset can change join order,
filter placement and the choice between a lookup and a hash join. Record
each change and measure both executions. Do not count those as upstream
fixture mismatches.

## Moving the fork

Keep published commits reachable. On an approved upstream change, compare
the original regressions and the independent answer controls before removing
any patch. Keep bug fixes distinct from the family's execution extensions.

Keep the W3C bnode01, grouped distinct and nested-term controls as
independent checks on the evaluator and the harness. Keep comparing
the N3 subject on either side of an inner subject-only statement.

Qualify against Rudof and Mere locally before moving the supplier branch.
Include rule serialization, host grants, exact counts, cancellation, parser
diagnostics, JSON-LD differential tests, optimizer comparisons, the W3C
gates and the downstream native and Wasm builds. Resolve afresh and repeat
qualification after supplier publication, in dependency order.
