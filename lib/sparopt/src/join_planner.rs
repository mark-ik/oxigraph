use crate::algebra::{
    AggregateExpression, EqualValues, Expression, GraphPattern, JoinAlgorithm, LeftJoinAlgorithm,
    MinusAlgorithm, OrderExpression,
};
use crate::estimate::{Estimate, Estimator, Remembered, Statistics};
use crate::known_values::{conditions, is_applied, is_repeatable, known_value};
#[cfg(feature = "sep-0006")]
use crate::optimizer::is_correct_in_for_loop;
use crate::optimizer::{Optimizer, does_contain_exists};
use crate::type_inference::{VariableTypes, infer_graph_pattern_types};
use oxrdf::GraphName;
use spargebra::term::NamedNodePattern;
use std::cmp::Ordering;
use std::mem::replace;
#[cfg(feature = "sep-0006")]
use std::slice;

/// Up to this cost it does not matter that a hash join has to fill its table before the first solution.
const QUICK_START: f64 = 50_000.;
/// Above it, how many times cheaper it has to be than something that returns its solutions one by one.
const SLOW_START: f64 = 4.;
/// From how many patterns the greedy search starts to keep the best result
const MAX_STARTS: usize = 8;
/// Up to how many patterns the groups of them are compared with each other, it is slower than adding them one by one
const MAX_IN_GROUPS: usize = 64;
/// A pattern might be planned twice, to compare a for loop and a hash join.
/// It might happen at each level of nested patterns, we need a limit to not be exponential.
#[cfg(feature = "sep-0006")]
const MAX_SECOND_PLANS: usize = 32;

/// Chooses the order of the joins and how to do them
pub fn plan_joins(pattern: GraphPattern, statistics: &dyn Statistics) -> GraphPattern {
    let types = VariableTypes::default();
    JoinPlanner {
        estimator: Estimator {
            statistics: &Remembered::new(statistics),
            graph_name: Some(&GraphName::DefaultGraph),
        },
        #[cfg(feature = "sep-0006")]
        second_plans: 0,
    }
    .plan(
        pattern,
        &[],
        Input {
            types: &types,
            global_types: &types,
            solutions: &Estimate::single(),
            one_by_one: true,
        },
    )
}

struct JoinPlanner<'a> {
    estimator: Estimator<'a>,
    #[cfg(feature = "sep-0006")]
    second_plans: usize,
}

/// The solutions for which a pattern is evaluated
#[derive(Clone, Copy)]
struct Input<'a> {
    /// The types of the variables that are already bound
    types: &'a VariableTypes,
    /// The ones of them that the expressions are allowed to use. The other ones are bound because of a for loop.
    global_types: &'a VariableTypes,
    /// Without cost
    solutions: &'a Estimate,
    /// If the first solution can be used before all of them are there
    one_by_one: bool,
}

impl Input<'_> {
    fn all_at_once(self) -> Self {
        Self {
            one_by_one: false,
            ..self
        }
    }
}

/// A filter that is going to be evaluated as soon as its variables are bound
#[derive(Clone)]
struct Filter<'a> {
    expression: &'a Expression,
    variables: Vec<usize>,
    /// The two values it compares, if both depend on the solution
    equal_values: Option<[Side<'a>; 2]>,
}

/// One of the values that a filter compares
#[derive(Clone)]
struct Side<'a> {
    expression: &'a Expression,
    variables: Vec<usize>,
}

/// A filter that compares a value of one part with a value of another one
struct Comparison<'a> {
    left: &'a Expression,
    right: &'a Expression,
    is_same_term: bool,
    /// The pairs of solutions for which they are equal
    share: f64,
}

/// A pattern to join with others
struct Element {
    pattern: GraphPattern,
    /// To plan it again if other joins are better in a for loop
    #[cfg(feature = "sep-0006")]
    unplanned: Option<GraphPattern>,
    part: Part,
}

/// What some elements joined with each other give
#[derive(Clone)]
struct Part {
    types: VariableTypes,
    /// The variables it always binds, without the ones that the input always binds
    keys: Vec<usize>,
    /// Without the input
    alone: Estimate,
    /// For all the solutions of the input
    solutions: Estimate,
    /// The filters already evaluated
    filtered: Vec<bool>,
}

/// Which elements are joined first
enum Order {
    Element(usize),
    Join(Box<Self>, Box<Self>),
}

enum Method {
    #[cfg(feature = "sep-0006")]
    ForLoop,
    HashBuildLeft {
        by_value: bool,
    },
    HashBuildRight {
        by_value: bool,
    },
}

impl JoinPlanner<'_> {
    fn plan(
        &mut self,
        pattern: GraphPattern,
        filters: &[Filter<'_>],
        input: Input<'_>,
    ) -> GraphPattern {
        match pattern {
            GraphPattern::QuadPattern { .. } | GraphPattern::Path { .. } => {
                with_known_values(&pattern, filters, input.types).unwrap_or(pattern)
            }
            GraphPattern::Values { .. } => pattern,
            GraphPattern::Service { .. } => {
                // We don't do join reordering inside of SERVICE calls, we don't know about cardinalities
                pattern
            }
            GraphPattern::Join { left, right, .. } => self.plan_join(*left, *right, filters, input),
            #[cfg(feature = "sep-0006")]
            GraphPattern::Lateral { left, right } => self.plan_lateral(*left, *right, input),
            GraphPattern::LeftJoin {
                left,
                right,
                expression,
                ..
            } => self.plan_left_join(*left, *right, expression, filters, input),
            GraphPattern::Minus { left, right, .. } => {
                self.plan_minus(*left, *right, filters, input)
            }
            GraphPattern::Graph { graph_name, inner } => {
                self.plan_graph(*inner, graph_name, filters, input)
            }
            GraphPattern::Extend {
                inner,
                mut expression,
                variable,
            } => {
                let id = input.types.id(&variable);
                let filters = (filters.iter())
                    .filter(|filter| !filter.variables.contains(&id))
                    .cloned()
                    .collect::<Vec<_>>();
                let inner = self.plan(*inner, &filters, input);
                self.plan_exists(&mut expression, &inner, input);
                GraphPattern::extend(inner, variable, expression)
            }
            GraphPattern::Filter {
                inner,
                mut expression,
            } => {
                let inner = {
                    let mut filters = filters.to_vec();
                    filters.extend(split_filter(&expression, input.types));
                    self.plan(*inner, &filters, input)
                };
                self.plan_exists(&mut expression, &inner, input);
                GraphPattern::filter(inner, expression)
            }
            GraphPattern::Union { inner } => {
                GraphPattern::union_all(inner.into_iter().map(|c| self.plan(c, filters, input)))
            }
            GraphPattern::Slice {
                inner,
                start,
                length,
            } => GraphPattern::slice(self.plan(*inner, &[], input), start, length),
            GraphPattern::Distinct { inner } => {
                GraphPattern::distinct(self.plan(*inner, filters, input))
            }
            GraphPattern::Reduced { inner } => {
                GraphPattern::reduced(self.plan(*inner, filters, input))
            }
            GraphPattern::Project { inner, variables } => {
                let ids = variables
                    .iter()
                    .map(|v| input.types.id(v))
                    .collect::<Vec<_>>();
                let filters = filters
                    .iter()
                    .filter(|f| f.variables.iter().all(|v| ids.contains(v)))
                    .cloned()
                    .collect::<Vec<_>>();
                let inner = self.plan(
                    *inner,
                    &filters,
                    Input {
                        types: &input.types.restricted_to(&variables),
                        global_types: &input.global_types.restricted_to(&variables),
                        solutions: &input.solutions.restricted_to(&ids),
                        ..input
                    },
                );
                GraphPattern::project(inner, variables)
            }
            GraphPattern::OrderBy {
                inner,
                mut expression,
            } => {
                let inner = self.plan(*inner, filters, input.all_at_once());
                for e in &mut expression {
                    let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = e;
                    self.plan_exists(e, &inner, input);
                }
                GraphPattern::order_by(inner, expression)
            }
            GraphPattern::Group {
                inner,
                variables,
                mut aggregates,
            } => {
                let inner = self.plan(*inner, &[], input.all_at_once());
                for (_, aggregate) in &mut aggregates {
                    if let AggregateExpression::FunctionCall { expr, .. } = aggregate {
                        self.plan_exists(expr, &inner, input);
                    }
                }
                GraphPattern::group(inner, variables, aggregates)
            }
        }
    }

    fn plan_graph(
        &mut self,
        inner: GraphPattern,
        graph_name: NamedNodePattern,
        filters: &[Filter<'_>],
        input: Input<'_>,
    ) -> GraphPattern {
        let name = match &graph_name {
            NamedNodePattern::NamedNode(name) => Some(GraphName::from(name.clone())),
            NamedNodePattern::Variable(_) => None,
        };
        let mut planner = JoinPlanner {
            estimator: Estimator {
                graph_name: name.as_ref(),
                ..self.estimator
            },
            #[cfg(feature = "sep-0006")]
            second_plans: self.second_plans,
        };
        let inner = planner.plan(inner, filters, input);
        #[cfg(feature = "sep-0006")]
        {
            self.second_plans = planner.second_plans;
        }
        GraphPattern::graph(inner, graph_name)
    }

    #[cfg(feature = "sep-0006")]
    fn plan_lateral(
        &mut self,
        left: GraphPattern,
        right: GraphPattern,
        input: Input<'_>,
    ) -> GraphPattern {
        let left = self.plan(left, &[], input);
        let types = infer_graph_pattern_types(&left, input.types.clone());
        let right = self.plan(
            right,
            &[],
            Input {
                types: &types,
                global_types: &infer_graph_pattern_types(&left, input.global_types.clone()),
                solutions: &self.solutions(&left, &types, input),
                ..input
            },
        );
        GraphPattern::lateral(left, right)
    }

    /// Plans the patterns of the EXISTS that are inside of an expression evaluated on the solutions of `pattern`
    fn plan_exists(
        &mut self,
        expression: &mut Expression,
        pattern: &GraphPattern,
        input: Input<'_>,
    ) {
        if does_contain_exists(expression) {
            let types = infer_graph_pattern_types(pattern, input.types.clone());
            self.plan_exists_with(
                expression,
                Input {
                    types: &types,
                    global_types: &infer_graph_pattern_types(pattern, input.global_types.clone()),
                    solutions: &self.solutions(pattern, &types, input),
                    ..input
                },
            );
        }
    }

    fn plan_exists_with(&mut self, expression: &mut Expression, input: Input<'_>) {
        let mut patterns = Vec::new();
        lookup_exists(expression, &mut patterns);
        // The first solution is enough
        let input = Input {
            one_by_one: true,
            ..input
        };
        for pattern in patterns {
            let planned = self.plan(replace(pattern, GraphPattern::empty()), &[], input);
            *pattern = Optimizer::push_filters(planned, Vec::new(), input.types);
        }
    }

    fn plan_join(
        &mut self,
        left: GraphPattern,
        right: GraphPattern,
        filters: &[Filter<'_>],
        input: Input<'_>,
    ) -> GraphPattern {
        // We flatten the join operation
        let mut patterns = Vec::new();
        let mut todo = vec![right, left];
        while let Some(pattern) = todo.pop() {
            if let GraphPattern::Join { left, right, .. } = pattern {
                todo.push(*right);
                todo.push(*left);
            } else {
                patterns.push(pattern);
            }
        }
        #[cfg(feature = "sep-0006")]
        let filters = &without_conditions_of(&patterns, filters);

        let mut elements = Vec::with_capacity(patterns.len());
        for pattern in patterns {
            #[cfg(feature = "sep-0006")]
            let unplanned = (contains_joins(&pattern)
                || !is_quad_pattern_or_path(&pattern)
                    && filters.iter().any(|filter| filter.equal_values.is_some()))
            .then(|| pattern.clone());
            let pattern = self.plan(pattern, filters, input);
            let part = self.part(&pattern, filters, input);
            elements.push(Element {
                pattern,
                #[cfg(feature = "sep-0006")]
                unplanned: unplanned
                    .filter(|unplanned| contains_joins(unplanned) || part.is_compared(filters)),
                part,
            });
        }

        // The patterns that do not share any variable require a cartesian product, we do it at the end
        let mut orders = Vec::new();
        for component in split_components(&elements, filters) {
            orders.push(self.choose_order(&elements, component, filters, input));
        }
        let mut elements = elements.into_iter().map(Some).collect::<Vec<_>>();
        let mut components = Vec::new();
        for order in orders {
            components.extend(self.join_in_order(order, &mut elements, filters, input));
        }
        components.sort_by(|a, b| a.part.solutions.size.total_cmp(&b.part.solutions.size));
        let mut components = components.into_iter();
        let Some(mut joined) = components.next() else {
            return GraphPattern::empty_singleton();
        };
        for component in components {
            joined = self.join_elements(joined, component, filters, input);
        }
        joined.pattern
    }

    fn part(&self, pattern: &GraphPattern, filters: &[Filter<'_>], input: Input<'_>) -> Part {
        let types = infer_graph_pattern_types(pattern, input.types.clone());
        let mut part = Part {
            keys: types
                .bound_ids()
                .filter(|id| !input.types.is_bound(*id))
                .collect(),
            alone: self
                .estimator
                .estimate(&Estimate::single(), pattern, &types),
            solutions: self.estimator.estimate(input.solutions, pattern, &types),
            types,
            filtered: filters
                .iter()
                .map(|filter| is_applied(pattern, filter.expression))
                .collect(),
        };
        part.filter(filters);
        part
    }

    /// The solutions of a planned pattern
    fn solutions(
        &self,
        pattern: &GraphPattern,
        types: &VariableTypes,
        input: Input<'_>,
    ) -> Estimate {
        self.estimator
            .estimate(input.solutions, pattern, types)
            .without_cost()
    }

    fn choose_order(
        &self,
        elements: &[Element],
        component: Vec<usize>,
        filters: &[Filter<'_>],
        input: Input<'_>,
    ) -> Order {
        let (one_by_one, one_by_one_cost) =
            self.join_one_by_one(elements, &component, filters, input);
        // With three patterns there is always one that is added to a group of two
        if (4..=MAX_IN_GROUPS).contains(&component.len()) {
            let (in_groups, in_groups_cost) =
                self.join_in_groups(elements, component, filters, input);
            if in_groups_cost < one_by_one_cost {
                return in_groups;
            }
        }
        one_by_one
    }

    /// Greedy join reordering: always the element that gives the fewest solutions, from a few starts
    fn join_one_by_one(
        &self,
        elements: &[Element],
        component: &[usize],
        filters: &[Filter<'_>],
        input: Input<'_>,
    ) -> (Order, f64) {
        let mut starts = component.to_vec();
        starts.sort_by(|a, b| {
            let size = |i: usize| elements[i].part.solutions.size;
            size(*a).total_cmp(&size(*b))
        });
        starts.truncate(MAX_STARTS);

        let mut best_cost = f64::INFINITY;
        let mut best_order = component.to_vec();
        'starts: for start in starts {
            let mut joined = elements[start].part.clone();
            let mut order = vec![start];
            let mut others = component.to_vec();
            others.retain(|i| *i != start);
            while let Some((position, _)) = others
                .iter()
                .enumerate()
                .filter(|(_, i)| joined.is_connected_to(&elements[**i].part, filters))
                .map(|(position, i)| (position, joined.size_with(&elements[*i].part, filters)))
                .min_by(|(_, a), (_, b)| a.total_cmp(b))
            {
                let next = others.remove(position);
                let right = &elements[next];
                (_, joined) = self.join(&joined, &right.part, Some(&right.pattern), filters, input);
                order.push(next);
                if joined.solutions.cost >= best_cost {
                    continue 'starts;
                }
            }
            best_cost = joined.solutions.cost;
            best_order = order;
        }
        let order = best_order
            .into_iter()
            .map(Order::Element)
            .reduce(|left, right| Order::Join(Box::new(left), Box::new(right)));
        (order.unwrap_or(Order::Element(0)), best_cost)
    }

    /// Greedy join reordering: always the two groups of elements that give the fewest solutions
    fn join_in_groups(
        &self,
        elements: &[Element],
        component: Vec<usize>,
        filters: &[Filter<'_>],
        input: Input<'_>,
    ) -> (Order, f64) {
        let mut groups = component
            .into_iter()
            .map(|i| Some((Order::Element(i), elements[i].part.clone())))
            .collect::<Vec<_>>();
        let sizes_with = |groups: &[Option<(Order, Part)>], right: usize| {
            let mut sizes = Vec::new();
            if let Some((_, part)) = &groups[right] {
                for (left, group) in groups[..right].iter().enumerate() {
                    if let Some((_, other)) = group {
                        if other.is_connected_to(part, filters) {
                            sizes.push((other.size_with(part, filters), left, right));
                        }
                    }
                }
            }
            sizes
        };
        let mut sizes = (0..groups.len())
            .flat_map(|right| sizes_with(&groups, right))
            .collect::<Vec<_>>();
        while let Some((_, left, right)) = sizes
            .iter()
            .copied()
            .min_by(|(a, ..), (b, ..)| a.total_cmp(b))
        {
            sizes.retain(|(_, a, b)| ![*a, *b].iter().any(|i| *i == left || *i == right));
            let (Some(left), Some(right)) = (groups[left].take(), groups[right].take()) else {
                continue;
            };
            let join = |(_, left): &(Order, Part), (order, right): &(Order, Part)| {
                let pattern = match order {
                    Order::Element(i) => Some(&elements[*i].pattern),
                    Order::Join(..) => None,
                };
                self.join(left, right, pattern, filters, input).1
            };
            let (forward, backward) = (join(&left, &right), join(&right, &left));
            let (left, right, joined) = if forward.solutions.cost <= backward.solutions.cost {
                (left, right, forward)
            } else {
                (right, left, backward)
            };
            groups.push(Some((
                Order::Join(Box::new(left.0), Box::new(right.0)),
                joined,
            )));
            sizes.extend(sizes_with(&groups, groups.len() - 1));
        }
        let mut groups = groups.into_iter().flatten();
        match (groups.next(), groups.next()) {
            (Some((order, part)), None) => (order, part.solutions.cost),
            _ => (Order::Element(0), f64::INFINITY),
        }
    }

    /// Chooses how to do a join. A for loop needs the pattern of the right side.
    #[cfg_attr(not(feature = "sep-0006"), expect(clippy::unused_self))]
    fn join(
        &self,
        left: &Part,
        right: &Part,
        right_pattern: Option<&GraphPattern>,
        filters: &[Filter<'_>],
        input: Input<'_>,
    ) -> (Method, Part) {
        #[cfg(not(feature = "sep-0006"))]
        let _: Option<&GraphPattern> = right_pattern;
        let mut solutions = left.solutions.clone();
        solutions.join(&right.alone);

        let has_keys = right.has_key_in(&left.types);
        let comparison = left.comparison_with(right, filters);
        let hash_join = |build: &Estimate, probe: &Estimate| {
            hash_join_cost(
                build,
                probe,
                solutions.size,
                has_keys,
                comparison.as_ref(),
                input,
            )
        };
        let (mut cost, by_value) = hash_join(&left.solutions, &right.solutions);
        let mut method = Method::HashBuildLeft { by_value };
        let (other_cost, by_value) = hash_join(&right.solutions, &left.solutions);
        if other_cost.compare(&cost, input).is_lt() {
            (method, cost) = (Method::HashBuildRight { by_value }, other_cost);
        }
        #[cfg(feature = "sep-0006")]
        if let Some(for_loop_cost) = right_pattern
            .and_then(|pattern| self.for_loop_cost(pattern, left, filters, input))
            .filter(|for_loop_cost| for_loop_cost.compare(&cost, input).is_le())
        {
            (method, cost) = (Method::ForLoop, for_loop_cost);
        }

        solutions.cost = cost.total;
        let mut types = left.types.clone();
        match (&method, right_pattern) {
            #[cfg(feature = "sep-0006")]
            (Method::ForLoop, Some(pattern)) => types = infer_graph_pattern_types(pattern, types),
            _ => types.intersect_with(right.types.clone()),
        }
        let mut alone = left.alone.clone();
        alone.join(&right.alone);
        let mut keys = left.keys.clone();
        keys.extend(right.keys.iter().filter(|id| !left.keys.contains(id)));
        let mut joined = Part {
            types,
            keys,
            alone,
            solutions,
            filtered: (left.filtered.iter().zip(&right.filtered))
                .map(|(left, right)| *left || *right)
                .collect(),
        };
        joined.filter(filters);
        (method, joined)
    }

    /// Returns `None` if the elements are already joined, it does not happen
    fn join_in_order(
        &mut self,
        order: Order,
        elements: &mut [Option<Element>],
        filters: &[Filter<'_>],
        input: Input<'_>,
    ) -> Option<Element> {
        match order {
            Order::Element(i) => elements[i].take(),
            Order::Join(left, right) => {
                let left = self.join_in_order(*left, elements, filters, input)?;
                let right = self.join_in_order(*right, elements, filters, input)?;
                Some(self.join_elements(left, right, filters, input))
            }
        }
    }

    fn join_elements(
        &mut self,
        left: Element,
        right: Element,
        filters: &[Filter<'_>],
        input: Input<'_>,
    ) -> Element {
        #[cfg(feature = "sep-0006")]
        let in_for_loop = right
            .unplanned
            .and_then(|pattern| self.plan_for_loop(pattern, filters, &left.part, input));
        #[cfg(not(feature = "sep-0006"))]
        let in_for_loop = None::<GraphPattern>;
        let for_loop_pattern = in_for_loop.as_ref().unwrap_or(&right.pattern);
        let (method, part) = self.join(
            &left.part,
            &right.part,
            Some(for_loop_pattern),
            filters,
            input,
        );
        let algorithm =
            |build: &Part, probe: &Part, by_value: bool| JoinAlgorithm::HashBuildLeftProbeRight {
                keys: (build.types).common_variables(&probe.types, input.types),
                equal_values: by_value
                    .then(|| build.comparison_with(probe, filters))
                    .flatten()
                    .map(Into::into),
            };
        let pattern = match method {
            #[cfg(feature = "sep-0006")]
            Method::ForLoop => {
                let right = in_for_loop.unwrap_or(right.pattern);
                GraphPattern::lateral(
                    left.pattern,
                    with_known_values(&right, filters, &left.part.types).unwrap_or(right),
                )
            }
            Method::HashBuildLeft { by_value } => {
                let algorithm = algorithm(&left.part, &right.part, by_value);
                GraphPattern::join(left.pattern, right.pattern, algorithm)
            }
            Method::HashBuildRight { by_value } => {
                let algorithm = algorithm(&right.part, &left.part, by_value);
                GraphPattern::join(right.pattern, left.pattern, algorithm)
            }
        };
        Element {
            pattern,
            #[cfg(feature = "sep-0006")]
            unplanned: None,
            part,
        }
    }

    /// Plans a pattern to evaluate it for each of the solutions of other ones
    #[cfg(feature = "sep-0006")]
    fn plan_for_loop(
        &mut self,
        pattern: GraphPattern,
        filters: &[Filter<'_>],
        left: &Part,
        input: Input<'_>,
    ) -> Option<GraphPattern> {
        if self.second_plans >= MAX_SECOND_PLANS {
            return None;
        }
        self.second_plans += 1;
        let planned = self.plan(
            pattern,
            filters,
            Input {
                types: &left.types,
                global_types: input.global_types,
                solutions: &left.solutions.without_cost(),
                ..input
            },
        );
        is_correct_in_for_loop(
            &planned,
            input.global_types,
            &left.types,
            &expressions(filters),
        )
        .then_some(planned)
    }

    /// `None` if a for loop would not give the same solutions
    #[cfg(feature = "sep-0006")]
    fn for_loop_cost(
        &self,
        right: &GraphPattern,
        left: &Part,
        filters: &[Filter<'_>],
        input: Input<'_>,
    ) -> Option<Cost> {
        is_correct_in_for_loop(
            right,
            input.global_types,
            &left.types,
            &expressions(filters),
        )
        .then(|| {
            let with_known_values = with_known_values(right, filters, &left.types);
            let right = with_known_values.as_ref().unwrap_or(right);
            Cost {
                total: self
                    .estimator
                    .estimate(&left.solutions, right, &left.types)
                    .cost,
                start: 0.,
            }
        })
    }

    fn plan_left_join(
        &mut self,
        left: GraphPattern,
        right: GraphPattern,
        expression: Expression,
        filters: &[Filter<'_>],
        input: Input<'_>,
    ) -> GraphPattern {
        // We flatten the OPTIONALs that follow each other to not do again and again the inference on the left side
        let mut first = left;
        let mut rights = vec![(right, expression)];
        while let GraphPattern::LeftJoin {
            left,
            right,
            expression,
            ..
        } = first
        {
            rights.push((*right, expression));
            first = *left;
        }

        let mut output = self.plan(first, filters, input);
        let mut left = self.part(&output, filters, input);
        while let Some((right, mut expression)) = rights.pop() {
            // What is on the right side and does not fulfil the conditions is not joined
            let condition = expression.clone();
            let filters = split_filter(&condition, input.types);
            #[cfg(feature = "sep-0006")]
            let filters = without_conditions_of(slice::from_ref(&right), &filters);
            left.filtered = vec![false; filters.len()];
            #[cfg(feature = "sep-0006")]
            let in_for_loop = self.plan_for_loop(right.clone(), &filters, &left, input);
            let right_pattern = self.plan(right, &filters, input);
            let right = self.part(&right_pattern, &filters, input);
            let comparison = left.comparison_with(&right, &filters);
            let mut solutions = left.solutions.clone();
            solutions.left_join(&right.alone, left.share_with(&right, &filters));
            let (hash_join, by_value) = hash_join_cost(
                &right.solutions,
                &left.solutions,
                left.solutions.size_with(&right.alone),
                right.has_key_in(&left.types),
                comparison.as_ref(),
                input,
            );
            let equal_values = comparison.filter(|_| by_value).map(Into::into);
            #[cfg(feature = "sep-0006")]
            let in_for_loop = in_for_loop
                .and_then(|pattern| {
                    Some((
                        self.for_loop_cost(&pattern, &left, &filters, input)?,
                        pattern,
                    ))
                })
                .filter(|(cost, _)| cost.compare(&hash_join, input).is_le());
            #[cfg(feature = "sep-0006")]
            if let Some((cost, in_for_loop)) = in_for_loop {
                self.plan_exists(
                    &mut expression,
                    &in_for_loop,
                    Input {
                        types: &left.types,
                        global_types: &infer_graph_pattern_types(
                            &output,
                            input.global_types.clone(),
                        ),
                        solutions: &left.solutions.without_cost(),
                        ..input
                    },
                );
                let right = GraphPattern::left_join(
                    GraphPattern::empty_singleton(),
                    in_for_loop,
                    expression,
                    LeftJoinAlgorithm::default(),
                );
                left.types = infer_graph_pattern_types(&right, left.types);
                left.solutions = solutions;
                left.solutions.cost = cost.total;
                output = GraphPattern::lateral(output, right);
                continue;
            }
            if does_contain_exists(&expression) {
                let mut types = left.types.clone();
                types.intersect_with(right.types.clone());
                let global_types =
                    |pattern| infer_graph_pattern_types(pattern, input.global_types.clone());
                let mut both_global_types = global_types(&output);
                both_global_types.intersect_with(global_types(&right_pattern));
                let mut joined = left.solutions.without_cost();
                joined.join(&right.alone);
                self.plan_exists_with(
                    &mut expression,
                    Input {
                        types: &types,
                        global_types: &both_global_types,
                        solutions: &joined,
                        ..input
                    },
                );
            }
            let keys = left.types.common_variables(&right.types, input.types);
            let mut right_types = right.types;
            right_types.set_all_undef(); // Right might be unset
            left.types.intersect_with(right_types);
            left.solutions = solutions;
            left.solutions.cost = hash_join.total;
            output = GraphPattern::left_join(
                output,
                right_pattern,
                expression,
                LeftJoinAlgorithm::HashBuildRightProbeLeft { keys, equal_values },
            );
        }
        output
    }

    fn plan_minus(
        &mut self,
        left: GraphPattern,
        right: GraphPattern,
        filters: &[Filter<'_>],
        input: Input<'_>,
    ) -> GraphPattern {
        let left_pattern = self.plan(left, filters, input);
        let left = self.part(&left_pattern, filters, input);
        #[cfg(feature = "sep-0006")]
        let in_for_loop = self.plan_for_loop(right.clone(), &[], &left, input);
        let right_pattern = self.plan(right, &[], input.all_at_once());
        let right = self.part(&right_pattern, &[], input);
        let keys = left.types.common_variables(&right.types, input.types);
        #[cfg(feature = "sep-0006")]
        if let Some(in_for_loop) = in_for_loop.filter(|_| !keys.is_empty()) {
            // With keys it is the same as FILTER NOT EXISTS
            let hash_join = Cost {
                total: (right.solutions).hash_join_cost(&left.solutions, input.solutions, true),
                start: right.solutions.hash_join_start(input.solutions),
            };
            if self
                .for_loop_cost(&in_for_loop, &left, &[], input)
                .is_some_and(|cost| cost.compare(&hash_join, input).is_le())
            {
                let right = Optimizer::push_filters(in_for_loop, Vec::new(), &left.types);
                return GraphPattern::filter(left_pattern, !Expression::exists(right));
            }
        }
        GraphPattern::minus(
            left_pattern,
            right_pattern,
            MinusAlgorithm::HashBuildRightProbeLeft { keys },
        )
    }
}

impl Part {
    fn has_key_in(&self, types: &VariableTypes) -> bool {
        self.keys.iter().any(|id| types.is_bound(*id))
    }

    /// If they share a variable or if a filter compares a value of each of them
    fn is_connected_to(&self, other: &Self, filters: &[Filter<'_>]) -> bool {
        other.has_key_in(&self.types) || self.comparisons_with(other, filters).next().is_some()
    }

    /// If a filter compares one of the variables with something that this part does not have
    #[cfg(feature = "sep-0006")]
    fn is_compared(&self, filters: &[Filter<'_>]) -> bool {
        filters
            .iter()
            .zip(&self.filtered)
            .any(|(filter, filtered)| {
                !filtered
                    && filter.equal_values.as_ref().is_some_and(|sides| {
                        sides.iter().any(|side| {
                            matches!(side.expression, Expression::Variable(_))
                                && self.has_value(side)
                        })
                    })
            })
    }

    fn has_value(&self, side: &Side<'_>) -> bool {
        side.variables.iter().all(|id| self.types.is_bound(*id))
    }

    /// The filters that the join makes possible
    fn filters_with<'a, 'b>(
        &self,
        right: &Self,
        filters: &'a [Filter<'b>],
    ) -> impl Iterator<Item = &'a Filter<'b>> {
        filters
            .iter()
            .zip(self.filtered.iter().zip(&right.filtered))
            .filter(|(filter, (left_filtered, right_filtered))| {
                !**left_filtered
                    && !**right_filtered
                    && (filter.variables.iter())
                        .all(|id| self.types.is_bound(*id) || right.types.is_bound(*id))
            })
            .map(|(filter, _)| filter)
    }

    /// The filters that compare a value of this part with one of the other part, which are returned in this order
    fn comparisons_with<'a, 'b>(
        &self,
        right: &Self,
        filters: &'a [Filter<'b>],
    ) -> impl Iterator<Item = (&'a Filter<'b>, &'a Side<'b>, &'a Side<'b>)> {
        filters
            .iter()
            .zip(self.filtered.iter().zip(&right.filtered))
            .filter_map(|(filter, (left_filtered, right_filtered))| {
                let [a, b] = filter.equal_values.as_ref()?;
                if *left_filtered || *right_filtered {
                    None
                } else if self.has_value(a) && right.has_value(b) {
                    Some((filter, a, b))
                } else if self.has_value(b) && right.has_value(a) {
                    Some((filter, b, a))
                } else {
                    None
                }
            })
    }

    /// The one of these filters that is true for the fewest solutions
    fn comparison_with<'a>(&self, right: &Self, filters: &[Filter<'a>]) -> Option<Comparison<'a>> {
        self.comparisons_with(right, filters)
            .map(|(filter, a, b)| {
                let values = self.solutions.values_of(a.expression, &self.types);
                let other_values = right.alone.values_of(b.expression, &right.types);
                Comparison {
                    left: a.expression,
                    right: b.expression,
                    is_same_term: matches!(filter.expression, Expression::SameTerm(..)),
                    share: values.share_of_join(other_values),
                }
            })
            .min_by(|a, b| a.share.total_cmp(&b.share))
    }

    /// The share of the joined solutions that stay with the filters that the join makes possible
    fn share_with(&self, right: &Self, filters: &[Filter<'_>]) -> f64 {
        self.filters_with(right, filters)
            .map(|filter| {
                let left_share = self.solutions.share(filter.expression, &self.types);
                let right_share = right.alone.share(filter.expression, &right.types);
                left_share.min(right_share)
            })
            .product()
    }

    /// How many solutions the join gives, with the filters that it makes possible
    fn size_with(&self, right: &Self, filters: &[Filter<'_>]) -> f64 {
        self.solutions.size_with(&right.alone) * self.share_with(right, filters)
    }

    fn filter(&mut self, filters: &[Filter<'_>]) {
        for (filter, filtered) in filters.iter().zip(&mut self.filtered) {
            if !*filtered && filter.variables.iter().all(|id| self.types.is_bound(*id)) {
                *filtered = true;
                for solutions in [&mut self.solutions, &mut self.alone] {
                    let share = solutions.share(filter.expression, &self.types);
                    solutions.keep(share);
                }
            }
        }
    }
}

impl From<Comparison<'_>> for Box<EqualValues> {
    fn from(comparison: Comparison<'_>) -> Self {
        Self::new(EqualValues {
            left: comparison.left.clone(),
            right: comparison.right.clone(),
            is_same_term: comparison.is_same_term,
        })
    }
}

/// The cost of a hash join, and if the solutions should also be found by the values that a filter compares.
///
/// `size` is how many solutions there are without the filters.
fn hash_join_cost(
    build: &Estimate,
    probe: &Estimate,
    size: f64,
    has_keys: bool,
    comparison: Option<&Comparison<'_>>,
    input: Input<'_>,
) -> (Cost, bool) {
    let start = build.hash_join_start(input.solutions);
    let by_keys = Cost {
        total: build.hash_join_cost(probe, input.solutions, has_keys) + size,
        start,
    };
    if let Some(comparison) = comparison {
        let by_value = Cost {
            total: build.hash_join_cost(probe, input.solutions, true)
                + build.values_cost(probe)
                + size * comparison.share,
            start,
        };
        if by_value.compare(&by_keys, input).is_lt() {
            return (by_value, true);
        }
    }
    (by_keys, false)
}

struct Cost {
    total: f64,
    /// Before the first solution
    start: f64,
}

impl Cost {
    fn compare(&self, other: &Self, input: Input<'_>) -> Ordering {
        self.weighted(input).total_cmp(&other.weighted(input))
    }

    fn weighted(&self, input: Input<'_>) -> f64 {
        if input.one_by_one && self.start > QUICK_START {
            self.total * SLOW_START
        } else {
            self.total
        }
    }
}

/// Groups the elements that are connected by the variables they share or by the filters that compare their values
fn split_components(elements: &[Element], filters: &[Filter<'_>]) -> Vec<Vec<usize>> {
    let mut others = (0..elements.len()).collect::<Vec<_>>();
    let mut components = Vec::new();
    while !others.is_empty() {
        let mut component = vec![others.remove(0)];
        let mut position = 0;
        while let Some(element) = component.get(position).map(|i| &elements[*i]) {
            let (connected, not_connected) = others.into_iter().partition::<Vec<_>, _>(|i| {
                element.part.is_connected_to(&elements[*i].part, filters)
            });
            component.extend(connected);
            others = not_connected;
            position += 1;
        }
        component.sort_unstable();
        components.push(component);
    }
    components
}

fn split_filter<'a>(expression: &'a Expression, types: &VariableTypes) -> Vec<Filter<'a>> {
    let side = |expression: &'a Expression| Side {
        expression,
        variables: (expression.used_variables().into_iter())
            .map(|v| types.id(v))
            .collect(),
    };
    conditions(expression)
        .into_iter()
        .map(|expression| {
            let equal_values = match expression {
                Expression::Equal(a, b) | Expression::SameTerm(a, b)
                    if is_repeatable(a) && is_repeatable(b) =>
                {
                    Some([side(a), side(b)])
                        .filter(|sides| sides.iter().all(|side| !side.variables.is_empty()))
                }
                _ => None,
            };
            Filter {
                expression,
                variables: side(expression).variables,
                equal_values,
            }
        })
        .collect()
}

#[cfg(feature = "sep-0006")]
fn expressions<'a>(filters: &[Filter<'a>]) -> Vec<&'a Expression> {
    filters.iter().map(|filter| filter.expression).collect()
}

/// Without the filters that one of the patterns also has inside.
/// There it is another one: it can't use the variables that are only bound outside, even in a for loop.
#[cfg(feature = "sep-0006")]
fn without_conditions_of<'a>(patterns: &[GraphPattern], filters: &[Filter<'a>]) -> Vec<Filter<'a>> {
    filters
        .iter()
        .filter(|filter| !(patterns.iter()).any(|p| has_condition(p, filter.expression)))
        .cloned()
        .collect()
}

fn is_quad_pattern_or_path(pattern: &GraphPattern) -> bool {
    matches!(
        pattern,
        GraphPattern::QuadPattern { .. } | GraphPattern::Path { .. }
    )
}

/// Adds the filters that tell the value of a variable of a quad pattern or of a path if this value is already known,
/// so that only what has this value is read. `types` are the ones of the variables that are already bound.
///
/// `None` if there is no such filter.
fn with_known_values(
    pattern: &GraphPattern,
    filters: &[Filter<'_>],
    types: &VariableTypes,
) -> Option<GraphPattern> {
    let (inner, old_conditions) = match pattern {
        GraphPattern::Filter { inner, expression } => (&**inner, conditions(expression)),
        _ => (pattern, Vec::new()),
    };
    if !is_quad_pattern_or_path(inner) {
        return None;
    }
    let is_bound = |variable| types.is_bound(types.id(variable));
    let new_conditions = filters
        .iter()
        .map(|filter| filter.expression)
        .filter(|condition| {
            !old_conditions.contains(condition)
                && known_value(inner, condition).is_some_and(|known| {
                    !is_bound(known.variable)
                        && known
                            .values
                            .iter()
                            .all(|value| value.used_variables().into_iter().all(is_bound))
                })
        })
        .collect::<Vec<_>>();
    if new_conditions.is_empty() {
        return None;
    }
    Some(GraphPattern::filter(
        inner.clone(),
        Expression::and_all(old_conditions.into_iter().chain(new_conditions).cloned()),
    ))
}

/// If one of the filters inside of the pattern has this condition
#[cfg(feature = "sep-0006")]
fn has_condition(pattern: &GraphPattern, condition: &Expression) -> bool {
    match pattern {
        GraphPattern::Values { .. }
        | GraphPattern::QuadPattern { .. }
        | GraphPattern::Path { .. }
        | GraphPattern::Service { .. } => false,
        GraphPattern::Filter { inner, expression } => {
            conditions(expression).contains(&condition) || has_condition(inner, condition)
        }
        GraphPattern::LeftJoin {
            left,
            right,
            expression,
            ..
        } => {
            conditions(expression).contains(&condition)
                || has_condition(left, condition)
                || has_condition(right, condition)
        }
        GraphPattern::Join { left, right, .. }
        | GraphPattern::Lateral { left, right }
        | GraphPattern::Minus { left, right, .. } => {
            has_condition(left, condition) || has_condition(right, condition)
        }
        GraphPattern::Union { inner } => inner.iter().any(|i| has_condition(i, condition)),
        GraphPattern::Extend { inner, .. }
        | GraphPattern::Graph { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Group { inner, .. } => has_condition(inner, condition),
    }
}

/// If there are several ways to evaluate the pattern
#[cfg(feature = "sep-0006")]
fn contains_joins(pattern: &GraphPattern) -> bool {
    match pattern {
        GraphPattern::Values { .. }
        | GraphPattern::QuadPattern { .. }
        | GraphPattern::Path { .. }
        | GraphPattern::Service { .. } => false,
        GraphPattern::Join { .. }
        | GraphPattern::Lateral { .. }
        | GraphPattern::LeftJoin { .. }
        | GraphPattern::Minus { .. } => true,
        GraphPattern::Union { inner } => inner.iter().any(contains_joins),
        GraphPattern::Filter { inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::Graph { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Group { inner, .. } => contains_joins(inner),
    }
}

fn lookup_exists<'a>(expression: &'a mut Expression, patterns: &mut Vec<&'a mut GraphPattern>) {
    match expression {
        Expression::NamedNode(_)
        | Expression::Literal(_)
        | Expression::Variable(_)
        | Expression::Bound(_) => (),
        Expression::Exists(pattern) => patterns.push(pattern),
        Expression::Or(inner)
        | Expression::And(inner)
        | Expression::Coalesce(inner)
        | Expression::FunctionCall(_, inner) => {
            for e in inner {
                lookup_exists(e, patterns);
            }
        }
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
            lookup_exists(a, patterns);
            lookup_exists(b, patterns);
        }
        Expression::UnaryPlus(e) | Expression::UnaryMinus(e) | Expression::Not(e) => {
            lookup_exists(e, patterns);
        }
        Expression::If(a, b, c) => {
            lookup_exists(a, patterns);
            lookup_exists(b, patterns);
            lookup_exists(c, patterns);
        }
    }
}
