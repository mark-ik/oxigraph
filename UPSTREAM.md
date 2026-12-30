# Oxigraph 0.6 family fork

## Base and status

`mark-ik/0.6` starts at upstream [b3b209d7](https://github.com/oxigraph/oxigraph/commit/b3b209d73d7d600cc34ec31e77933054c92fb540).
This is a migration candidate, not the published family dependency.
`mark-ik/0.5` remains available with its own history and patch ledger.
Mere's standards and scale plan S12, D33 to D53 governs the migration.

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

## Moving the fork

Keep published commits reachable. On an approved upstream change, compare
the original regressions and the independent answer controls before removing
any patch. Keep bug fixes distinct from the family's execution extensions.

The upstream suite alone is insufficient. Its solution matcher compares
blank nodes one row at a time. Check identities across the whole result,
including W3C bnode01 and grouped distinct counts. Also check the subject of
a statement surrounding an N3 formula containing a subject-only statement.
The N3 correction is carried above. Labelled blank node scope and the
whole-result check still need reconciliation.

Qualify against Rudof and Mere locally before moving the supplier branch.
Include rule serialization, host grants, exact counts, cancellation, parser
diagnostics, JSON-LD differential tests, optimizer comparisons, the W3C
gates and the downstream native and Wasm builds. Resolve afresh and repeat
qualification after supplier publication, in dependency order.
