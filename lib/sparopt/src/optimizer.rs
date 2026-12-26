#[cfg(feature = "sep-0006")]
use crate::algebra::{AggregateExpression, MinusAlgorithm};
use crate::algebra::{Expression, GraphPattern, OrderExpression};
use crate::estimate::Statistics;
use crate::join_planner::plan_joins;
#[cfg(feature = "sep-0006")]
use crate::known_values::{conditions, split_known_values};
use crate::type_inference::{
    VariableType, VariableTypes, infer_expression_type, infer_graph_pattern_types,
};
use oxrdf::Variable;
use spargebra::algebra::{Function, PropertyPathExpression};
use spargebra::term::{GroundTermPattern, NamedNodePattern};

pub struct Optimizer;

impl Optimizer {
    pub fn optimize_graph_pattern(pattern: GraphPattern) -> GraphPattern {
        Self::optimize_graph_pattern_with_statistics(pattern, &())
    }

    /// Same as [`optimize_graph_pattern`](Self::optimize_graph_pattern) but the data helps to choose the order of the joins.
    pub fn optimize_graph_pattern_with_statistics(
        pattern: GraphPattern,
        statistics: &dyn Statistics,
    ) -> GraphPattern {
        let input_types = VariableTypes::default();
        let pattern = Self::normalize_pattern(pattern, &input_types);
        let pattern = Self::push_graph(pattern, None, &input_types);
        let pattern = plan_joins(pattern, statistics);
        Self::push_filters(pattern, Vec::new(), &input_types)
    }

    /// Normalize the pattern, discarding any join ordering information
    fn normalize_pattern(pattern: GraphPattern, input_types: &VariableTypes) -> GraphPattern {
        match pattern {
            GraphPattern::QuadPattern {
                subject,
                predicate,
                object,
                graph_name,
            } => GraphPattern::QuadPattern {
                subject,
                predicate,
                object,
                graph_name,
            },
            GraphPattern::Path {
                subject,
                path,
                object,
            } => GraphPattern::Path {
                subject,
                path,
                object,
            },
            GraphPattern::Graph { graph_name, inner } => {
                GraphPattern::graph(Self::normalize_pattern(*inner, input_types), graph_name)
            }
            GraphPattern::Join {
                left,
                right,
                algorithm,
            } => GraphPattern::join(
                Self::normalize_pattern(*left, input_types),
                Self::normalize_pattern(*right, input_types),
                algorithm,
            ),
            GraphPattern::LeftJoin {
                left,
                right,
                expression,
                algorithm,
            } => {
                let left = Self::normalize_pattern(*left, input_types);
                let right = Self::normalize_pattern(*right, input_types);
                let expression = if expression.effective_boolean_value().is_some() {
                    expression // No need for type inference
                } else {
                    let mut inner_types = infer_graph_pattern_types(&left, input_types.clone());
                    inner_types
                        .intersect_with(infer_graph_pattern_types(&right, input_types.clone()));
                    Self::normalize_expression(expression, &inner_types)
                };
                GraphPattern::left_join(left, right, expression, algorithm)
            }
            #[cfg(feature = "sep-0006")]
            GraphPattern::Lateral { left, right } => {
                let left = Self::normalize_pattern(*left, input_types);
                let left_types = infer_graph_pattern_types(&left, input_types.clone());
                let right = Self::normalize_pattern(*right, &left_types);
                GraphPattern::lateral(left, right)
            }
            GraphPattern::Filter { inner, expression } => {
                let inner = Self::normalize_pattern(*inner, input_types);
                let inner_types = infer_graph_pattern_types(&inner, input_types.clone());
                let expression = Self::normalize_expression(expression, &inner_types);
                let expression_type = infer_expression_type(&expression, &inner_types);
                if expression_type == VariableType::UNDEF {
                    GraphPattern::empty()
                } else {
                    GraphPattern::filter(inner, expression)
                }
            }
            GraphPattern::Union { inner } => GraphPattern::union_all(
                inner
                    .into_iter()
                    .map(|e| Self::normalize_pattern(e, input_types)),
            ),
            GraphPattern::Extend {
                inner,
                variable,
                expression,
            } => {
                let inner = Self::normalize_pattern(*inner, input_types);
                let inner_types = infer_graph_pattern_types(&inner, input_types.clone());
                let expression = Self::normalize_expression(expression, &inner_types);
                let expression_type = infer_expression_type(&expression, &inner_types);
                if expression_type == VariableType::UNDEF {
                    // TODO: valid?
                    inner
                } else {
                    GraphPattern::extend(inner, variable, expression)
                }
            }
            GraphPattern::Minus {
                left,
                right,
                algorithm,
            } => GraphPattern::minus(
                Self::normalize_pattern(*left, input_types),
                Self::normalize_pattern(*right, input_types),
                algorithm,
            ),
            GraphPattern::Values {
                variables,
                bindings,
            } => GraphPattern::values(variables, bindings),
            GraphPattern::OrderBy { inner, expression } => {
                let inner = Self::normalize_pattern(*inner, input_types);
                let inner_types = infer_graph_pattern_types(&inner, input_types.clone());
                GraphPattern::order_by(
                    inner,
                    expression
                        .into_iter()
                        .map(|e| match e {
                            OrderExpression::Asc(e) => {
                                OrderExpression::Asc(Self::normalize_expression(e, &inner_types))
                            }
                            OrderExpression::Desc(e) => {
                                OrderExpression::Desc(Self::normalize_expression(e, &inner_types))
                            }
                        })
                        .collect(),
                )
            }
            GraphPattern::Project { inner, variables } => GraphPattern::project(
                Self::normalize_pattern(*inner, &input_types.restricted_to(&variables)),
                variables,
            ),
            GraphPattern::Distinct { inner } => {
                distinct_before_sort(Self::normalize_pattern(*inner, input_types))
            }
            GraphPattern::Reduced { inner } => {
                GraphPattern::reduced(Self::normalize_pattern(*inner, input_types))
            }
            GraphPattern::Slice {
                inner,
                start,
                length,
            } => GraphPattern::slice(Self::normalize_pattern(*inner, input_types), start, length),
            GraphPattern::Group {
                inner,
                variables,
                aggregates,
            } => {
                // TODO: min, max and sample don't care about DISTINCT
                GraphPattern::group(
                    Self::normalize_pattern(*inner, input_types),
                    variables,
                    aggregates,
                )
            }
            GraphPattern::Service { .. } => {
                // We leave this problem to the remote SPARQL endpoint
                pattern
            }
        }
    }

    fn normalize_expression(expression: Expression, types: &VariableTypes) -> Expression {
        match expression {
            Expression::NamedNode(node) => node.into(),
            Expression::Literal(literal) => literal.into(),
            Expression::Variable(variable) => variable.into(),
            Expression::Or(inner) => Expression::or_all(
                inner
                    .into_iter()
                    .map(|e| Self::normalize_expression(e, types)),
            ),
            Expression::And(inner) => Expression::and_all(
                inner
                    .into_iter()
                    .map(|e| Self::normalize_expression(e, types)),
            ),
            Expression::Equal(left, right) => {
                let left = Self::normalize_expression(*left, types);
                let left_types = infer_expression_type(&left, types);
                let right = Self::normalize_expression(*right, types);
                let right_types = infer_expression_type(&right, types);
                #[allow(unused_mut, clippy::allow_attributes)]
                let mut must_use_equal = left_types.literal && right_types.literal;
                #[cfg(feature = "sparql-12")]
                {
                    must_use_equal = must_use_equal || left_types.triple && right_types.triple;
                }
                if must_use_equal {
                    Expression::equal(left, right)
                } else {
                    Expression::same_term(left, right)
                }
            }
            Expression::SameTerm(left, right) => Expression::same_term(
                Self::normalize_expression(*left, types),
                Self::normalize_expression(*right, types),
            ),
            Expression::Greater(left, right) => Expression::greater(
                Self::normalize_expression(*left, types),
                Self::normalize_expression(*right, types),
            ),
            Expression::GreaterOrEqual(left, right) => Expression::greater_or_equal(
                Self::normalize_expression(*left, types),
                Self::normalize_expression(*right, types),
            ),
            Expression::Less(left, right) => Expression::less(
                Self::normalize_expression(*left, types),
                Self::normalize_expression(*right, types),
            ),
            Expression::LessOrEqual(left, right) => Expression::less_or_equal(
                Self::normalize_expression(*left, types),
                Self::normalize_expression(*right, types),
            ),
            Expression::Add(left, right) => {
                Self::normalize_expression(*left, types) + Self::normalize_expression(*right, types)
            }
            Expression::Subtract(left, right) => {
                Self::normalize_expression(*left, types) - Self::normalize_expression(*right, types)
            }
            Expression::Multiply(left, right) => {
                Self::normalize_expression(*left, types) * Self::normalize_expression(*right, types)
            }
            Expression::Divide(left, right) => {
                Self::normalize_expression(*left, types) / Self::normalize_expression(*right, types)
            }
            Expression::UnaryPlus(inner) => {
                Expression::unary_plus(Self::normalize_expression(*inner, types))
            }
            Expression::UnaryMinus(inner) => -Self::normalize_expression(*inner, types),
            Expression::Not(inner) => !Self::normalize_expression(*inner, types),
            Expression::Exists(inner) => Expression::exists(Self::normalize_pattern(*inner, types)),
            Expression::Bound(variable) => {
                let t = types.get(&variable);
                if !t.undef {
                    true.into()
                } else if t == VariableType::UNDEF {
                    false.into()
                } else {
                    Expression::Bound(variable)
                }
            }
            Expression::If(cond, then, els) => Expression::if_cond(
                Self::normalize_expression(*cond, types),
                Self::normalize_expression(*then, types),
                Self::normalize_expression(*els, types),
            ),
            Expression::Coalesce(inners) => Expression::coalesce(
                inners
                    .into_iter()
                    .map(|e| Self::normalize_expression(e, types))
                    .collect(),
            ),
            Expression::FunctionCall(name, args) => Expression::call(
                name,
                args.into_iter()
                    .map(|e| Self::normalize_expression(e, types))
                    .collect(),
            ),
        }
    }

    pub(crate) fn push_filters(
        pattern: GraphPattern,
        mut filters: Vec<Expression>,
        input_types: &VariableTypes,
    ) -> GraphPattern {
        match pattern {
            GraphPattern::QuadPattern { .. }
            | GraphPattern::Path { .. }
            | GraphPattern::Values { .. } => {
                GraphPattern::filter(pattern, Expression::and_all(filters))
            }
            GraphPattern::Join {
                left,
                right,
                algorithm,
            } => {
                if filters.is_empty() {
                    return GraphPattern::join(
                        Self::push_filters(*left, Vec::new(), input_types),
                        Self::push_filters(*right, Vec::new(), input_types),
                        algorithm,
                    );
                }
                let left_types = infer_graph_pattern_types(&left, input_types.clone());
                let right_types = infer_graph_pattern_types(&right, input_types.clone());
                let mut left_filters = Vec::new();
                let mut right_filters = Vec::new();
                let mut final_filters = Vec::new();
                for filter in filters {
                    let push_left = are_all_expression_variables_bound(&filter, &left_types);
                    let push_right = are_all_expression_variables_bound(&filter, &right_types);
                    if push_left {
                        if push_right {
                            left_filters.push(filter.clone());
                            right_filters.push(filter);
                        } else {
                            left_filters.push(filter);
                        }
                    } else if push_right {
                        right_filters.push(filter);
                    } else {
                        final_filters.push(filter);
                    }
                }
                GraphPattern::filter(
                    GraphPattern::join(
                        Self::push_filters(*left, left_filters, input_types),
                        Self::push_filters(*right, right_filters, input_types),
                        algorithm,
                    ),
                    Expression::and_all(final_filters),
                )
            }
            #[cfg(feature = "sep-0006")]
            GraphPattern::Lateral { left, right } => {
                // We flatten the operation to not do again and again the inference on the left side
                let mut first = *left;
                let mut others = vec![*right];
                while let GraphPattern::Lateral { left, right } = first {
                    first = *left;
                    others.push(*right);
                }
                let mut left_types = infer_graph_pattern_types(&first, input_types.clone());
                let (left_filters, mut filters) = filters
                    .into_iter()
                    .partition::<Vec<_>, _>(|f| are_all_expression_variables_bound(f, &left_types));
                let mut output = Self::push_filters(first, left_filters, input_types);
                while let Some(right) = others.pop() {
                    // We filter as soon as all the variables are bound or at the end if some might stay unbound
                    let types = infer_graph_pattern_types(&right, left_types.clone());
                    let (right_filters, remaining_filters) = filters.into_iter().partition(|f| {
                        others.is_empty() || are_all_expression_variables_bound(f, &types)
                    });
                    output = match Self::push_filters(right, right_filters, &left_types) {
                        // We prefer to have filter out of the lateral rather than inside the right part.
                        // But the ones that tell what the right part has to read are only useful there.
                        GraphPattern::Filter { inner, expression }
                            if split_known_values(&inner, &expression).0.is_empty() =>
                        {
                            GraphPattern::filter(GraphPattern::lateral(output, *inner), expression)
                        }
                        right => GraphPattern::lateral(output, right),
                    };
                    filters = remaining_filters;
                    left_types = types;
                }
                output
            }
            GraphPattern::LeftJoin {
                left,
                right,
                expression,
                algorithm,
            } => {
                if filters.is_empty() && expression.effective_boolean_value().is_some() {
                    return GraphPattern::left_join(
                        Self::push_filters(*left, Vec::new(), input_types),
                        Self::push_filters(*right, Vec::new(), input_types),
                        expression,
                        algorithm,
                    );
                }
                let left_types = infer_graph_pattern_types(&left, input_types.clone());
                let right_types = infer_graph_pattern_types(&right, input_types.clone());
                let mut left_filters = Vec::new();
                let mut right_filters = Vec::new();
                let mut final_filters = Vec::new();
                for filter in filters {
                    let push_left = are_all_expression_variables_bound(&filter, &left_types);
                    if push_left {
                        left_filters.push(filter);
                    } else {
                        final_filters.push(filter);
                    }
                }
                let expression = if expression.effective_boolean_value().is_none()
                    && !does_contain_exists_with_minus(&expression)
                    && (are_all_expression_variables_bound(&expression, &right_types)
                        || are_no_expression_variables_bound(&expression, &left_types))
                {
                    right_filters.push(expression);
                    true.into()
                } else {
                    expression
                };
                GraphPattern::filter(
                    GraphPattern::left_join(
                        Self::push_filters(*left, left_filters, input_types),
                        Self::push_filters(*right, right_filters, input_types),
                        expression,
                        algorithm,
                    ),
                    Expression::and_all(final_filters),
                )
            }
            GraphPattern::Minus {
                left,
                right,
                algorithm,
            } => GraphPattern::minus(
                Self::push_filters(*left, filters, input_types),
                Self::push_filters(*right, Vec::new(), input_types),
                algorithm,
            ),
            GraphPattern::Graph { inner, graph_name } => {
                let mut filter_to_push = Vec::with_capacity(filters.len());
                let mut filters_to_write = Vec::with_capacity(filters.len());
                for filter in filters {
                    if !does_contain_exists(&filter)
                        && if let NamedNodePattern::Variable(v) = &graph_name {
                            !filter.used_variables().contains(v)
                        } else {
                            true
                        }
                    {
                        // The graph variable and EXISTS are not used, we can push the EXPRESSION further
                        filter_to_push.push(filter);
                    } else {
                        filters_to_write.push(filter);
                    }
                }
                let mut pattern = GraphPattern::graph(
                    Self::push_filters(*inner, filter_to_push, input_types),
                    graph_name,
                );
                if !filters_to_write.is_empty() {
                    pattern = GraphPattern::filter(pattern, Expression::and_all(filters_to_write));
                }
                pattern
            }
            GraphPattern::Extend {
                inner,
                expression,
                variable,
            } => {
                // TODO: handle the case where the filter overrides an expression variable (should not happen in SPARQL but allowed in the algebra)
                let mut inner_filters = Vec::new();
                let mut final_filters = Vec::new();
                for filter in filters {
                    let extend_variable_used =
                        filter.used_variables().into_iter().any(|v| *v == variable);
                    if extend_variable_used {
                        final_filters.push(filter);
                    } else {
                        inner_filters.push(filter);
                    }
                }
                GraphPattern::filter(
                    GraphPattern::extend(
                        Self::push_filters(*inner, inner_filters, input_types),
                        variable,
                        expression,
                    ),
                    Expression::and_all(final_filters),
                )
            }
            GraphPattern::Filter { inner, expression } => {
                let expressions = if let Expression::And(expressions) = expression {
                    expressions
                } else {
                    vec![expression]
                };
                let (final_filters, inner_filters) = expressions
                    .into_iter()
                    .partition::<Vec<_>, _>(does_contain_exists_with_minus);
                filters.extend(inner_filters);
                GraphPattern::filter(
                    Self::push_filters(*inner, filters, input_types),
                    Expression::and_all(final_filters),
                )
            }
            GraphPattern::Union { inner } => GraphPattern::union_all(
                inner
                    .into_iter()
                    .map(|c| Self::push_filters(c, filters.clone(), input_types)),
            ),
            GraphPattern::Slice {
                inner,
                start,
                length,
            } => GraphPattern::filter(
                GraphPattern::slice(
                    Self::push_filters(*inner, Vec::new(), input_types),
                    start,
                    length,
                ),
                Expression::and_all(filters),
            ),
            GraphPattern::Distinct { inner } => {
                GraphPattern::distinct(Self::push_filters(*inner, filters, input_types))
            }
            GraphPattern::Reduced { inner } => {
                GraphPattern::reduced(Self::push_filters(*inner, filters, input_types))
            }
            GraphPattern::Project { inner, variables } => {
                let mut inner_filters = Vec::new();
                let mut final_filters = Vec::new();
                for filter in filters {
                    if filter
                        .used_variables()
                        .into_iter()
                        .all(|variable| variables.contains(variable))
                    {
                        inner_filters.push(filter);
                    } else {
                        // Variables not projected by a subquery are not in scope outside of it.
                        // Pushing such a filter would make the subquery's hidden bindings visible
                        // to the filter, in particular for correlated EXISTS expressions.
                        final_filters.push(filter);
                    }
                }
                GraphPattern::filter(
                    GraphPattern::project(
                        Self::push_filters(
                            *inner,
                            inner_filters,
                            &input_types.restricted_to(&variables),
                        ),
                        variables,
                    ),
                    Expression::and_all(final_filters),
                )
            }
            GraphPattern::OrderBy { inner, expression } => {
                GraphPattern::order_by(Self::push_filters(*inner, filters, input_types), expression)
            }
            GraphPattern::Service { .. } => {
                // TODO: we can be smart and push some filters
                // But we need to check the behavior of SILENT that can transform no results into a singleton
                GraphPattern::filter(pattern, Expression::and_all(filters))
            }
            GraphPattern::Group {
                inner,
                variables,
                aggregates,
            } => GraphPattern::filter(
                GraphPattern::group(
                    Self::push_filters(*inner, Vec::new(), input_types),
                    variables,
                    aggregates,
                ),
                Expression::and_all(filters),
            ),
        }
    }

    fn push_graph(
        pattern: GraphPattern,
        current_graph: Option<NamedNodePattern>,
        input_types: &VariableTypes,
    ) -> GraphPattern {
        match pattern {
            GraphPattern::QuadPattern {
                subject,
                predicate,
                object,
                graph_name,
            } => {
                if graph_name.is_some() {
                    unreachable!("Already set quad pattern graph name")
                }
                GraphPattern::QuadPattern {
                    subject,
                    predicate,
                    object,
                    graph_name: current_graph,
                }
            }
            GraphPattern::Path { .. } | GraphPattern::Values { .. } => {
                wrap_in_possible_graph(pattern, current_graph)
            }
            GraphPattern::Graph { graph_name, inner } => {
                if let Some(current_graph) = current_graph {
                    if current_graph == graph_name {
                        // Same graph name, no need to keep the outer one
                        Self::push_graph(*inner, Some(graph_name), input_types)
                    } else {
                        GraphPattern::graph(
                            Self::push_graph(*inner, Some(graph_name), input_types),
                            current_graph,
                        )
                    }
                } else {
                    Self::push_graph(*inner, Some(graph_name), input_types)
                }
            }
            GraphPattern::Join {
                left,
                right,
                algorithm,
            } => {
                if matches!(*left, GraphPattern::Values { .. }) {
                    GraphPattern::join(
                        *left,
                        Self::push_graph(*right, current_graph, input_types),
                        algorithm,
                    )
                } else if matches!(*right, GraphPattern::Values { .. }) {
                    GraphPattern::join(
                        Self::push_graph(*left, current_graph, input_types),
                        *right,
                        algorithm,
                    )
                } else {
                    GraphPattern::join(
                        Self::push_graph(*left, current_graph.clone(), input_types),
                        Self::push_graph(*right, current_graph, input_types),
                        algorithm,
                    )
                }
            }
            GraphPattern::Filter { inner, expression } => {
                if !does_contain_exists(&expression)
                    && current_graph.as_ref().is_none_or(|pattern| {
                        if let NamedNodePattern::Variable(v) = pattern {
                            !expression.used_variables().contains(v)
                        } else {
                            true
                        }
                    })
                {
                    // The graph variable is not used, we can push the GRAPH operator further
                    GraphPattern::filter(
                        Self::push_graph(*inner, current_graph, input_types),
                        expression,
                    )
                } else {
                    wrap_in_possible_graph(
                        GraphPattern::filter(
                            Self::push_graph(*inner, None, input_types),
                            expression,
                        ),
                        current_graph,
                    )
                }
            }
            GraphPattern::Union { inner } => GraphPattern::union_all(
                inner
                    .into_iter()
                    .map(|c| Self::push_graph(c, current_graph.clone(), input_types)),
            ),
            GraphPattern::LeftJoin {
                left,
                right,
                expression,
                algorithm,
            } => {
                if !does_contain_exists(&expression)
                    && current_graph.as_ref().is_none_or(|pattern| {
                        if let NamedNodePattern::Variable(v) = pattern {
                            !expression.used_variables().contains(v)
                                && infer_graph_pattern_types(&right, input_types.clone()).get(v)
                                    == VariableType::UNDEF
                        } else {
                            true
                        }
                    })
                {
                    // Expression is safe and the graph variable is not used in right
                    GraphPattern::left_join(
                        Self::push_graph(*left, current_graph.clone(), input_types),
                        Self::push_graph(*right, current_graph, input_types),
                        expression,
                        algorithm,
                    )
                } else {
                    wrap_in_possible_graph(
                        GraphPattern::left_join(
                            Self::push_graph(*left, None, input_types),
                            Self::push_graph(*right, None, input_types),
                            expression,
                            algorithm,
                        ),
                        current_graph,
                    )
                }
            }
            #[cfg(feature = "sep-0006")]
            GraphPattern::Lateral { left, right } => wrap_in_possible_graph(
                GraphPattern::lateral(
                    Self::push_graph(*left, None, input_types),
                    Self::push_graph(*right, None, input_types),
                ),
                current_graph,
            ),
            GraphPattern::Extend {
                inner,
                variable,
                expression,
            } => {
                if !does_contain_exists(&expression)
                    && current_graph.as_ref().is_none_or(|pattern| {
                        if let NamedNodePattern::Variable(v) = pattern {
                            variable != *v && !expression.used_variables().contains(v)
                        } else {
                            true
                        }
                    })
                {
                    // The graph variable is not used, we can push the GRAPH operator further
                    GraphPattern::extend(
                        Self::push_graph(*inner, current_graph, input_types),
                        variable,
                        expression,
                    )
                } else {
                    wrap_in_possible_graph(
                        GraphPattern::extend(
                            Self::push_graph(*inner, None, input_types),
                            variable,
                            expression,
                        ),
                        current_graph,
                    )
                }
            }
            GraphPattern::Minus {
                left,
                right,
                algorithm,
            } => {
                let can_push = if let Some(current_graph) = &current_graph {
                    let right_types = infer_graph_pattern_types(&right, input_types.clone());
                    infer_graph_pattern_types(&left, input_types.clone())
                        .has_common_variables(&right_types, &VariableTypes::default())
                        && if let NamedNodePattern::Variable(v) = current_graph {
                            right_types.get(v) == VariableType::UNDEF
                        } else {
                            true
                        }
                } else {
                    true
                };
                if can_push {
                    // We know we are not in the disjoint case and the graph variable is not used in right, we can propagate
                    GraphPattern::minus(
                        Self::push_graph(*left, current_graph.clone(), input_types),
                        Self::push_graph(*right, current_graph, input_types),
                        algorithm,
                    )
                } else {
                    wrap_in_possible_graph(
                        GraphPattern::minus(
                            Self::push_graph(*left, None, input_types),
                            Self::push_graph(*right, None, input_types),
                            algorithm,
                        ),
                        current_graph,
                    )
                }
            }
            GraphPattern::OrderBy { inner, expression } => wrap_in_possible_graph(
                GraphPattern::order_by(Self::push_graph(*inner, None, input_types), expression),
                current_graph,
            ),
            GraphPattern::Project { inner, variables } => wrap_in_possible_graph(
                GraphPattern::project(
                    Self::push_graph(*inner, None, &input_types.restricted_to(&variables)),
                    variables,
                ),
                current_graph,
            ),
            GraphPattern::Distinct { inner } => {
                GraphPattern::distinct(Self::push_graph(*inner, current_graph, input_types))
            }
            GraphPattern::Reduced { inner } => {
                GraphPattern::distinct(Self::push_graph(*inner, current_graph, input_types))
            }
            GraphPattern::Slice {
                inner,
                start,
                length,
            } => wrap_in_possible_graph(
                GraphPattern::slice(Self::push_graph(*inner, None, input_types), start, length),
                current_graph,
            ),
            GraphPattern::Group {
                inner,
                variables,
                aggregates,
            } => wrap_in_possible_graph(
                GraphPattern::group(
                    Self::push_graph(*inner, None, input_types),
                    variables,
                    aggregates,
                ),
                current_graph,
            ),
            GraphPattern::Service {
                name,
                inner,
                silent,
            } => wrap_in_possible_graph(
                GraphPattern::service(Self::push_graph(*inner, None, input_types), name, silent),
                current_graph,
            ),
        }
    }
}

/// If evaluating the pattern with the variables of an entry solution already bound
/// returns the same solutions as evaluating it without them and then joining with the entry solution.
///
/// `known_conditions` are fulfilled by the joined solutions that are of interest, and filter the pattern already.
/// So they are allowed to use the variables of the entry.
#[cfg(feature = "sep-0006")]
pub fn is_correct_in_for_loop(
    pattern: &GraphPattern,
    global_input_types: &VariableTypes,
    entry_types: &VariableTypes,
    known_conditions: &[&Expression],
) -> bool {
    let is_unbound_in_entry = |v: &Variable| entry_types.get(v) == VariableType::UNDEF;
    match pattern {
        GraphPattern::Values { .. } | GraphPattern::QuadPattern { .. } => true,
        GraphPattern::Path {
            subject,
            path,
            object,
        } => {
            // A zero-length path returns the already bound terms even if they are not in the graph.
            // It is only fine if one of the ends is always known.
            !can_match_zero_length_path(path)
                || is_ground(subject)
                || is_ground(object)
                || all_used_variables(pattern, is_unbound_in_entry)
        }
        GraphPattern::Join { left, right, .. } => {
            is_correct_in_for_loop(left, global_input_types, entry_types, known_conditions)
                && is_correct_in_for_loop(right, global_input_types, entry_types, known_conditions)
        }
        GraphPattern::Lateral { .. } => {
            // We flatten the operation to not do again and again the inference on the left side
            let mut first = pattern;
            let mut others = Vec::new();
            while let GraphPattern::Lateral { left, right } = first {
                first = left;
                others.push(&**right);
            }
            if !is_correct_in_for_loop(first, global_input_types, entry_types, known_conditions) {
                return false;
            }
            let mut input_types = global_input_types.clone();
            for other in others.into_iter().rev() {
                input_types = infer_graph_pattern_types(first, input_types);
                if !is_correct_in_for_loop(other, &input_types, entry_types, known_conditions) {
                    return false;
                }
                first = other;
            }
            true
        }
        GraphPattern::LeftJoin {
            left,
            right,
            expression,
            ..
        } => {
            if !is_correct_in_for_loop(left, global_input_types, entry_types, known_conditions)
                || !is_correct_in_for_loop(right, global_input_types, entry_types, known_conditions)
            {
                return false;
            }
            let mut left_types = infer_graph_pattern_types(left, global_input_types.clone());
            // Keep the global input types for expressions such as BIND(?input AS ?output).
            // Only check variables used by right: other global input bindings pass through unchanged.
            let right_types = infer_graph_pattern_types(right, global_input_types.clone());
            if might_entry_hide_matches(&left_types, right, &right_types, entry_types) {
                return false;
            }
            // We don't forget the final expression
            left_types.intersect_with(right_types);
            is_expression_correct_in_for_loop(expression, &left_types, entry_types)
        }
        GraphPattern::Minus {
            left,
            right,
            algorithm: MinusAlgorithm::HashBuildRightProbeLeft { keys },
        } => {
            // Without keys, we need to know at evaluation time if both sides bind a same variable and the entry variables would count
            (!keys.is_empty() || !entry_types.has_bound_variables())
                && is_correct_in_for_loop(left, global_input_types, entry_types, known_conditions)
                && is_correct_in_for_loop(right, global_input_types, entry_types, known_conditions)
                && !might_entry_hide_matches(
                    &infer_graph_pattern_types(left, global_input_types.clone()),
                    right,
                    &infer_graph_pattern_types(right, global_input_types.clone()),
                    entry_types,
                )
        }
        GraphPattern::Union { inner } => inner
            .iter()
            .all(|i| is_correct_in_for_loop(i, global_input_types, entry_types, known_conditions)),
        GraphPattern::Filter { inner, expression } => {
            let inner_types = infer_graph_pattern_types(inner, global_input_types.clone());
            is_correct_in_for_loop(inner, global_input_types, entry_types, known_conditions)
                && conditions(expression).into_iter().all(|condition| {
                    known_conditions.contains(&condition)
                        || is_expression_correct_in_for_loop(condition, &inner_types, entry_types)
                })
        }
        GraphPattern::Extend {
            inner,
            expression,
            variable,
        } => {
            is_unbound_in_entry(variable)
                && is_correct_in_for_loop(inner, global_input_types, entry_types, known_conditions)
                && is_expression_correct_in_for_loop(
                    expression,
                    &infer_graph_pattern_types(inner, global_input_types.clone()),
                    entry_types,
                )
        }
        GraphPattern::Graph { inner, graph_name } => {
            is_correct_in_for_loop(inner, global_input_types, entry_types, known_conditions)
                && is_named_node_pattern_unbound(graph_name, entry_types)
        }
        GraphPattern::Service { name, .. } => is_named_node_pattern_unbound(name, entry_types),
        GraphPattern::OrderBy { inner, .. } | GraphPattern::Reduced { inner } => {
            is_correct_in_for_loop(inner, global_input_types, entry_types, known_conditions)
        }
        GraphPattern::Distinct { inner } => {
            // Two solutions might become the same if the entry binds a variable that is not always bound
            let inner_types = infer_graph_pattern_types(inner, global_input_types.clone());
            is_correct_in_for_loop(inner, global_input_types, entry_types, known_conditions)
                && all_used_variables(inner, |v| {
                    let t = inner_types.get(v);
                    is_unbound_in_entry(v) || !t.undef || t == VariableType::UNDEF
                })
        }
        GraphPattern::Slice { inner, .. } => {
            is_correct_in_for_loop(inner, global_input_types, entry_types, known_conditions)
                && all_used_variables(inner, is_unbound_in_entry)
        }
        GraphPattern::Project { inner, variables } => {
            // The other variables are not visible from the inner pattern
            is_correct_in_for_loop(
                inner,
                &global_input_types.restricted_to(variables),
                &entry_types.restricted_to(variables),
                known_conditions,
            )
        }
        GraphPattern::Group {
            inner,
            variables,
            aggregates,
        } => {
            // The entry variables can only remove complete groups
            let inner_types = infer_graph_pattern_types(inner, global_input_types.clone());
            is_correct_in_for_loop(inner, global_input_types, entry_types, known_conditions)
                && all_used_variables(inner, |v| {
                    is_unbound_in_entry(v) || variables.contains(v) && !inner_types.get(v).undef
                })
                && aggregates.iter().all(|(variable, aggregate)| {
                    is_unbound_in_entry(variable)
                        && match aggregate {
                            AggregateExpression::CountSolutions { .. } => true,
                            AggregateExpression::FunctionCall { expr, .. } => {
                                is_expression_correct_in_for_loop(expr, &inner_types, entry_types)
                            }
                        }
                })
        }
    }
}

/// If a solution of right that is compatible with a solution of left might be missing because it is not compatible with the entry solution.
#[cfg(feature = "sep-0006")]
fn might_entry_hide_matches(
    left_types: &VariableTypes,
    right: &GraphPattern,
    right_types: &VariableTypes,
    entry_types: &VariableTypes,
) -> bool {
    !all_used_variables(right, |v| {
        right_types.get(v) == VariableType::UNDEF
            || !left_types.get(v).undef
            || entry_types.get(v) == VariableType::UNDEF
    })
}

#[cfg(feature = "sep-0006")]
fn all_used_variables(pattern: &GraphPattern, predicate: impl Fn(&Variable) -> bool) -> bool {
    let mut result = true;
    pattern.lookup_used_variables(&mut |v| result = result && predicate(v));
    result
}

#[cfg(feature = "sep-0006")]
fn is_named_node_pattern_unbound(pattern: &NamedNodePattern, types: &VariableTypes) -> bool {
    match pattern {
        NamedNodePattern::NamedNode(_) => true,
        NamedNodePattern::Variable(v) => types.get(v) == VariableType::UNDEF,
    }
}

pub fn can_match_zero_length_path(path: &PropertyPathExpression) -> bool {
    match path {
        PropertyPathExpression::NamedNode(_) | PropertyPathExpression::NegatedPropertySet(_) => {
            false
        }
        PropertyPathExpression::ZeroOrMore(_) | PropertyPathExpression::ZeroOrOne(_) => true,
        PropertyPathExpression::Reverse(p) | PropertyPathExpression::OneOrMore(p) => {
            can_match_zero_length_path(p)
        }
        PropertyPathExpression::Sequence(a, b) => {
            can_match_zero_length_path(a) && can_match_zero_length_path(b)
        }
        PropertyPathExpression::Alternative(a, b) => {
            can_match_zero_length_path(a) || can_match_zero_length_path(b)
        }
    }
}

fn are_all_expression_variables_bound(
    expression: &Expression,
    variable_types: &VariableTypes,
) -> bool {
    expression
        .used_variables()
        .into_iter()
        .all(|v| !variable_types.get(v).undef)
}

fn are_no_expression_variables_bound(
    expression: &Expression,
    variable_types: &VariableTypes,
) -> bool {
    expression
        .used_variables()
        .into_iter()
        .all(|v| variable_types.get(v) == VariableType::UNDEF)
}

/// Applies DISTINCT.
///
/// If the solutions are sorted by what only depends on the projected variables,
/// the duplicates are removed first, so there is less to sort.
fn distinct_before_sort(pattern: GraphPattern) -> GraphPattern {
    let GraphPattern::Project {
        inner: projected,
        variables,
    } = pattern
    else {
        return GraphPattern::distinct(pattern);
    };
    let GraphPattern::OrderBy {
        inner: sorted,
        expression,
    } = *projected
    else {
        return GraphPattern::distinct(GraphPattern::project(*projected, variables));
    };
    // The values to sort by are computed right before the sort
    let mut inner = *sorted;
    let mut values = Vec::new();
    loop {
        match inner {
            GraphPattern::Extend {
                inner: extended,
                variable,
                expression,
            } if !variables.contains(&variable)
                && is_same_if_variables_are(&expression, &variables) =>
            {
                values.push((variable, expression));
                inner = *extended;
            }
            other => {
                inner = other;
                break;
            }
        }
    }
    let depends_on_projection = expression.iter().all(|e| {
        let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = e;
        is_same_if_variables_are(e, &variables)
            || matches!(e, Expression::Variable(v) if values.iter().any(|(value, _)| value == v))
    });
    if depends_on_projection {
        inner = GraphPattern::distinct(GraphPattern::project(inner, variables.clone()));
    }
    let has_values = !values.is_empty();
    for (variable, expression) in values.into_iter().rev() {
        inner = GraphPattern::extend(inner, variable, expression);
    }
    inner = GraphPattern::order_by(inner, expression);
    if !depends_on_projection {
        GraphPattern::distinct(GraphPattern::project(inner, variables))
    } else if has_values {
        GraphPattern::project(inner, variables)
    } else {
        inner
    }
}

/// If an expression has the same value in all the solutions in which these variables have the same values.
///
/// It only looks into what ORDER BY is usually applied to.
fn is_same_if_variables_are(expression: &Expression, variables: &[Variable]) -> bool {
    match expression {
        Expression::NamedNode(_) | Expression::Literal(_) => true,
        Expression::Variable(variable) | Expression::Bound(variable) => {
            variables.contains(variable)
        }
        Expression::FunctionCall(function, arguments) => {
            !matches!(
                function,
                Function::Rand
                    | Function::BNode
                    | Function::Uuid
                    | Function::StrUuid
                    | Function::Custom(_)
            ) && (arguments.iter()).all(|argument| is_same_if_variables_are(argument, variables))
        }
        _ => false,
    }
}

#[cfg(feature = "sep-0006")]
fn is_expression_correct_in_for_loop(
    expression: &Expression,
    input_types: &VariableTypes,
    entry_types: &VariableTypes,
) -> bool {
    match expression {
        Expression::NamedNode(_) | Expression::Literal(_) => true,
        Expression::Variable(v) | Expression::Bound(v) => {
            !input_types.get(v).undef || entry_types.get(v) == VariableType::UNDEF
        }
        Expression::Or(inner)
        | Expression::And(inner)
        | Expression::Coalesce(inner)
        | Expression::FunctionCall(_, inner) => inner
            .iter()
            .all(|e| is_expression_correct_in_for_loop(e, input_types, entry_types)),
        Expression::Equal(a, b)
        | Expression::SameTerm(a, b)
        | Expression::Greater(a, b)
        | Expression::GreaterOrEqual(a, b)
        | Expression::Less(a, b)
        | Expression::LessOrEqual(a, b)
        | Expression::Add(a, b)
        | Expression::Subtract(a, b)
        | Expression::Multiply(a, b)
        | Expression::Divide(a, b) => {
            is_expression_correct_in_for_loop(a, input_types, entry_types)
                && is_expression_correct_in_for_loop(b, input_types, entry_types)
        }
        Expression::UnaryPlus(e) | Expression::UnaryMinus(e) | Expression::Not(e) => {
            is_expression_correct_in_for_loop(e, input_types, entry_types)
        }
        Expression::If(a, b, c) => {
            is_expression_correct_in_for_loop(a, input_types, entry_types)
                && is_expression_correct_in_for_loop(b, input_types, entry_types)
                && is_expression_correct_in_for_loop(c, input_types, entry_types)
        }
        Expression::Exists(inner) => {
            all_used_variables(inner, |v| {
                !input_types.get(v).undef || entry_types.get(v) == VariableType::UNDEF
            }) && is_correct_in_for_loop(inner, input_types, entry_types, &[])
        }
    }
}

pub fn is_ground(pattern: &GroundTermPattern) -> bool {
    match pattern {
        GroundTermPattern::NamedNode(_) | GroundTermPattern::Literal(_) => true,
        GroundTermPattern::Variable(_) => false,
        #[cfg(feature = "sparql-12")]
        GroundTermPattern::Triple(t) => {
            is_ground(&t.subject)
                && matches!(t.predicate, NamedNodePattern::NamedNode(_))
                && is_ground(&t.object)
        }
    }
}

fn wrap_in_possible_graph(
    pattern: GraphPattern,
    graph_name: Option<NamedNodePattern>,
) -> GraphPattern {
    if let Some(graph_name) = graph_name {
        GraphPattern::graph(pattern, graph_name)
    } else {
        pattern
    }
}

pub fn does_contain_exists(expression: &Expression) -> bool {
    does_contain_exists_matching(expression, |_| true)
}

/// MINUS checks if there are variables bound on both sides and it includes the ones bound outside of EXISTS.
/// So, the result might change if the expression is evaluated when less variables are bound, even if they are not used.
fn does_contain_exists_with_minus(expression: &Expression) -> bool {
    does_contain_exists_matching(expression, does_contain_minus)
}

fn does_contain_minus(pattern: &GraphPattern) -> bool {
    match pattern {
        GraphPattern::Values { .. }
        | GraphPattern::QuadPattern { .. }
        | GraphPattern::Path { .. }
        | GraphPattern::Service { .. } => false,
        GraphPattern::Minus { .. } => true,
        GraphPattern::Join { left, right, .. } => {
            does_contain_minus(left) || does_contain_minus(right)
        }
        #[cfg(feature = "sep-0006")]
        GraphPattern::Lateral { left, right } => {
            does_contain_minus(left) || does_contain_minus(right)
        }
        GraphPattern::LeftJoin {
            left,
            right,
            expression,
            ..
        } => {
            does_contain_minus(left)
                || does_contain_minus(right)
                || does_contain_exists_with_minus(expression)
        }
        GraphPattern::Union { inner } => inner.iter().any(does_contain_minus),
        GraphPattern::Filter { inner, expression }
        | GraphPattern::Extend {
            inner, expression, ..
        } => does_contain_minus(inner) || does_contain_exists_with_minus(expression),
        GraphPattern::Graph { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Group { inner, .. } => does_contain_minus(inner),
    }
}

fn does_contain_exists_matching(
    expression: &Expression,
    matches: fn(&GraphPattern) -> bool,
) -> bool {
    match expression {
        Expression::Exists(pattern) => matches(pattern),
        Expression::NamedNode(_)
        | Expression::Literal(_)
        | Expression::Variable(_)
        | Expression::Bound(_) => false,
        Expression::Or(e)
        | Expression::And(e)
        | Expression::Coalesce(e)
        | Expression::FunctionCall(_, e) => {
            e.iter().any(|e| does_contain_exists_matching(e, matches))
        }
        Expression::Equal(l, r)
        | Expression::SameTerm(l, r)
        | Expression::Greater(l, r)
        | Expression::GreaterOrEqual(l, r)
        | Expression::Less(l, r)
        | Expression::LessOrEqual(l, r)
        | Expression::Add(l, r)
        | Expression::Subtract(l, r)
        | Expression::Multiply(l, r)
        | Expression::Divide(l, r) => {
            does_contain_exists_matching(l, matches) || does_contain_exists_matching(r, matches)
        }
        Expression::UnaryPlus(e) | Expression::UnaryMinus(e) | Expression::Not(e) => {
            does_contain_exists_matching(e, matches)
        }
        Expression::If(a, b, c) => {
            does_contain_exists_matching(a, matches)
                || does_contain_exists_matching(b, matches)
                || does_contain_exists_matching(c, matches)
        }
    }
}
