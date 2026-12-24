use crate::algebra::{Expression, GraphPattern};
use oxrdf::Variable;
use spargebra::algebra::{Function, PropertyPathExpression};
use spargebra::term::{GroundTerm, GroundTermPattern, NamedNodePattern};
use std::cell::RefCell;
use std::collections::HashMap;
use std::iter::repeat;
use std::ops::{BitAnd, BitOr};
use std::rc::Rc;

pub fn infer_graph_pattern_types(
    pattern: &GraphPattern,
    mut types: VariableTypes,
) -> VariableTypes {
    match pattern {
        GraphPattern::QuadPattern {
            subject,
            predicate,
            object,
            graph_name,
        } => {
            add_ground_term_pattern_types(subject, &mut types, false);
            if let NamedNodePattern::Variable(v) = predicate {
                types.intersect_variable_with(v, VariableType::NAMED_NODE)
            }
            add_ground_term_pattern_types(object, &mut types, true);
            if let Some(NamedNodePattern::Variable(v)) = graph_name {
                types.intersect_variable_with(v, VariableType::NAMED_NODE)
            }
            types
        }
        GraphPattern::Path {
            subject,
            path,
            object,
            ..
        } => {
            let (starts_at_object, ends_at_object) = path_ends_at_objects(path);
            add_ground_term_pattern_types(subject, &mut types, starts_at_object);
            add_ground_term_pattern_types(object, &mut types, ends_at_object);
            types
        }
        GraphPattern::Graph { graph_name, inner } => {
            let mut types = infer_graph_pattern_types(inner, types);
            if let NamedNodePattern::Variable(v) = graph_name {
                types.intersect_variable_with(v, VariableType::NAMED_NODE)
            }
            types
        }
        GraphPattern::Join { left, right, .. } => {
            let mut output_types = infer_graph_pattern_types(left, types.clone());
            output_types.intersect_with(infer_graph_pattern_types(right, types));
            output_types
        }
        #[cfg(feature = "sep-0006")]
        GraphPattern::Lateral { left, right } => {
            infer_graph_pattern_types(right, infer_graph_pattern_types(left, types))
        }
        GraphPattern::LeftJoin { left, right, .. } => {
            let mut right_types = infer_graph_pattern_types(right, types.clone()); // TODO: expression
            right_types.set_all_undef(); // Right might be unset
            let mut output_types = infer_graph_pattern_types(left, types);
            output_types.intersect_with(right_types);
            output_types
        }
        GraphPattern::Minus { left, .. } => infer_graph_pattern_types(left, types),
        GraphPattern::Union { inner } => inner
            .iter()
            .map(|inner| infer_graph_pattern_types(inner, types.clone()))
            .reduce(|mut a, b| {
                a.union_with(b);
                a
            })
            .unwrap_or(types),
        GraphPattern::Extend {
            inner,
            variable,
            expression,
        } => {
            let mut types = infer_graph_pattern_types(inner, types);
            types.intersect_variable_with(variable, infer_expression_type(expression, &types));
            types
        }
        GraphPattern::Filter { inner, .. } => infer_graph_pattern_types(inner, types),
        GraphPattern::Project { inner, variables } => {
            // Only the projected variables are given to the sub-query and the input bindings are kept
            types.intersect_with(
                infer_graph_pattern_types(inner, types.restricted_to(variables))
                    .restricted_to(variables),
            );
            types
        }
        GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Slice { inner, .. } => infer_graph_pattern_types(inner, types),
        GraphPattern::Group {
            inner,
            variables,
            aggregates,
        } => {
            let mut group_types =
                infer_graph_pattern_types(inner, types.clone()).restricted_to(variables);
            for (v, _) in aggregates {
                group_types.set(v, VariableType::ANY); // TODO: guess from aggregate
            }
            // The input bindings are kept
            types.intersect_with(group_types);
            types
        }
        GraphPattern::Values {
            variables,
            bindings,
        } => {
            for (i, v) in variables.iter().enumerate() {
                let mut t = VariableType::default();
                for binding in bindings {
                    match binding[i] {
                        Some(GroundTerm::NamedNode(_)) => t.named_node = true,
                        Some(GroundTerm::Literal(_)) => t.literal = true,
                        #[cfg(feature = "sparql-12")]
                        Some(GroundTerm::Triple(_)) => t.triple = true,
                        None => t.undef = true,
                    }
                }
                types.intersect_variable_with(v, t)
            }
            types
        }
        GraphPattern::Service {
            name,
            inner,
            silent,
        } => {
            // The remote endpoint does not know the input
            let mut service_types = infer_graph_pattern_types(inner, types.restricted_to(&[]));
            if *silent {
                // On failure, single empty solution
                service_types.set_all_undef();
            } else if let NamedNodePattern::Variable(v) = name {
                service_types.intersect_variable_with(v, VariableType::NAMED_NODE);
            }
            types.intersect_with(service_types);
            types
        }
    }
}

/// If the first and the last node of a path might be the object of a quad, or any node.
fn path_ends_at_objects(path: &PropertyPathExpression) -> (bool, bool) {
    match path {
        PropertyPathExpression::NamedNode(_) | PropertyPathExpression::NegatedPropertySet(_) => {
            (false, true)
        }
        PropertyPathExpression::Reverse(p) => {
            let (start, end) = path_ends_at_objects(p);
            (end, start)
        }
        PropertyPathExpression::Sequence(a, b) => {
            (path_ends_at_objects(a).0, path_ends_at_objects(b).1)
        }
        PropertyPathExpression::Alternative(a, b) => {
            let (a_start, a_end) = path_ends_at_objects(a);
            let (b_start, b_end) = path_ends_at_objects(b);
            (a_start || b_start, a_end || b_end)
        }
        PropertyPathExpression::OneOrMore(p) => path_ends_at_objects(p),
        PropertyPathExpression::ZeroOrMore(_) | PropertyPathExpression::ZeroOrOne(_) => {
            (true, true)
        }
    }
}

fn add_ground_term_pattern_types(
    pattern: &GroundTermPattern,
    types: &mut VariableTypes,
    is_object: bool,
) {
    if let GroundTermPattern::Variable(v) = pattern {
        types.intersect_variable_with(
            v,
            if is_object {
                VariableType::TERM
            } else {
                VariableType::SUBJECT
            },
        )
    }
    #[cfg(feature = "sparql-12")]
    if let GroundTermPattern::Triple(t) = pattern {
        add_ground_term_pattern_types(&t.subject, types, false);
        if let NamedNodePattern::Variable(v) = &t.predicate {
            types.intersect_variable_with(v, VariableType::NAMED_NODE)
        }
        add_ground_term_pattern_types(&t.object, types, true);
    }
}

pub fn infer_expression_type(expression: &Expression, types: &VariableTypes) -> VariableType {
    match expression {
        Expression::NamedNode(_) => VariableType::NAMED_NODE,
        Expression::Literal(_) | Expression::Exists(_) | Expression::Bound(_) => {
            VariableType::LITERAL
        }
        Expression::Variable(v) => types.get(v),
        Expression::FunctionCall(Function::Datatype | Function::Iri, _) => {
            VariableType::NAMED_NODE | VariableType::UNDEF
        }
        #[cfg(feature = "sparql-12")]
        Expression::FunctionCall(Function::Predicate, _) => {
            VariableType::NAMED_NODE | VariableType::UNDEF
        }
        Expression::FunctionCall(Function::BNode, args) => {
            if args.is_empty() {
                VariableType::BLANK_NODE
            } else {
                VariableType::BLANK_NODE | VariableType::UNDEF
            }
        }
        Expression::FunctionCall(
            Function::Rand | Function::Now | Function::Uuid | Function::StrUuid,
            _,
        ) => VariableType::LITERAL,
        Expression::Or(_)
        | Expression::And(_)
        | Expression::Equal(_, _)
        | Expression::Greater(_, _)
        | Expression::GreaterOrEqual(_, _)
        | Expression::Less(_, _)
        | Expression::LessOrEqual(_, _)
        | Expression::Add(_, _)
        | Expression::Subtract(_, _)
        | Expression::Multiply(_, _)
        | Expression::Divide(_, _)
        | Expression::UnaryPlus(_)
        | Expression::UnaryMinus(_)
        | Expression::Not(_)
        | Expression::FunctionCall(
            Function::Str
            | Function::Lang
            | Function::LangMatches
            | Function::Abs
            | Function::Ceil
            | Function::Floor
            | Function::Round
            | Function::Concat
            | Function::SubStr
            | Function::StrLen
            | Function::Replace
            | Function::UCase
            | Function::LCase
            | Function::EncodeForUri
            | Function::Contains
            | Function::StrStarts
            | Function::StrEnds
            | Function::StrBefore
            | Function::StrAfter
            | Function::Year
            | Function::Month
            | Function::Day
            | Function::Hours
            | Function::Minutes
            | Function::Seconds
            | Function::Timezone
            | Function::Tz
            | Function::Md5
            | Function::Sha1
            | Function::Sha256
            | Function::Sha384
            | Function::Sha512
            | Function::StrLang
            | Function::StrDt
            | Function::IsIri
            | Function::IsBlank
            | Function::IsLiteral
            | Function::IsNumeric
            | Function::Regex,
            _,
        ) => VariableType::LITERAL | VariableType::UNDEF,
        #[cfg(feature = "sparql-12")]
        Expression::FunctionCall(
            Function::LangDir | Function::StrLangDir | Function::HasLang | Function::HasLangDir,
            _,
        ) => VariableType::LITERAL | VariableType::UNDEF,
        #[cfg(feature = "sep-0002")]
        Expression::FunctionCall(Function::Adjust, _) => {
            VariableType::LITERAL | VariableType::UNDEF
        }
        #[cfg(feature = "sparql-12")]
        Expression::FunctionCall(Function::IsTriple, _) => {
            VariableType::LITERAL | VariableType::UNDEF
        }
        Expression::SameTerm(left, right) => {
            if infer_expression_type(left, types).undef || infer_expression_type(right, types).undef
            {
                VariableType::LITERAL | VariableType::UNDEF
            } else {
                VariableType::LITERAL
            }
        }
        Expression::If(_, then, els) => {
            // Computing the condition's effective boolean value can also fail.
            infer_expression_type(then, types)
                | infer_expression_type(els, types)
                | VariableType::UNDEF
        }
        Expression::Coalesce(inner) => {
            let mut t = VariableType::UNDEF;
            for e in inner {
                let new = infer_expression_type(e, types);
                t = t | new;
                if !new.undef {
                    t.undef = false;
                    return t;
                }
            }
            t
        }
        #[cfg(feature = "sparql-12")]
        Expression::FunctionCall(Function::Triple, _) => VariableType::TRIPLE | VariableType::UNDEF,
        #[cfg(feature = "sparql-12")]
        Expression::FunctionCall(Function::Subject, _) => {
            VariableType::SUBJECT | VariableType::UNDEF
        }
        #[cfg(feature = "sparql-12")]
        Expression::FunctionCall(Function::Object, _) => VariableType::TERM | VariableType::UNDEF,
        Expression::FunctionCall(Function::Custom(_), _) => VariableType::ANY,
    }
}

/// Types of the variables of an operation.
///
/// The optimizer makes a lot of copies of them.
/// To make it cheap the variables are numbered and only the types are copied.
#[derive(Default, Clone, Debug)]
pub struct VariableTypes {
    ids: Rc<RefCell<VariableIds>>,
    /// The type of each variable by id, `UNDEF` if there are not enough elements
    types: Vec<VariableType>,
}

#[derive(Default, Debug)]
struct VariableIds {
    id_by_variable: HashMap<Variable, usize>,
    variables: Vec<Variable>,
}

impl VariableTypes {
    pub fn get(&self, variable: &Variable) -> VariableType {
        self.ids
            .borrow()
            .id_by_variable
            .get(variable)
            .map_or(VariableType::UNDEF, |id| self.get_by_id(*id))
    }

    pub fn id(&self, variable: &Variable) -> usize {
        self.ids.borrow_mut().get_or_insert(variable)
    }

    /// If the variable with this id is always bound
    pub fn is_bound(&self, id: usize) -> bool {
        !self.get_by_id(id).undef
    }

    /// The ids of the variables that are always bound
    pub fn bound_ids(&self) -> impl Iterator<Item = usize> {
        (0..self.types.len()).filter(|id| self.is_bound(*id))
    }

    fn get_by_id(&self, id: usize) -> VariableType {
        self.types.get(id).copied().unwrap_or(VariableType::UNDEF)
    }

    fn set(&mut self, variable: &Variable, t: VariableType) {
        let id = self.id(variable);
        if id >= self.types.len() {
            self.types.resize(id + 1, VariableType::UNDEF);
        }
        self.types[id] = t;
    }

    /// The variables always bound in both `self` and `other` and that might be unbound in `input_types`
    pub fn common_variables(&self, other: &Self, input_types: &Self) -> Vec<Variable> {
        let ids = self.ids.borrow();
        self.common_variable_ids(other, input_types)
            .map(|id| ids.variables[id].clone())
            .collect()
    }

    pub fn has_common_variables(&self, other: &Self, input_types: &Self) -> bool {
        self.common_variable_ids(other, input_types)
            .next()
            .is_some()
    }

    fn common_variable_ids(&self, other: &Self, input_types: &Self) -> impl Iterator<Item = usize> {
        self.types
            .iter()
            .zip(&other.types)
            .enumerate()
            .filter(|(id, (left, right))| {
                !left.undef && !right.undef && input_types.get_by_id(*id).undef
            })
            .map(|(id, _)| id)
    }

    /// Only keeps the given variables, like a projection does
    pub fn restricted_to(&self, variables: &[Variable]) -> Self {
        let mut result = Self {
            ids: Rc::clone(&self.ids),
            types: Vec::new(),
        };
        for variable in variables {
            result.set(variable, self.get(variable));
        }
        result
    }

    /// If some variables might be bound
    #[cfg(feature = "sep-0006")]
    pub fn has_bound_variables(&self) -> bool {
        self.types.iter().any(|t| *t != VariableType::UNDEF)
    }

    /// All the variables might be undefined
    pub fn set_all_undef(&mut self) {
        for t in &mut self.types {
            t.undef = true;
        }
    }

    pub fn intersect_with(&mut self, other: Self) {
        self.combine_with(other, |a, b| a & b)
    }

    fn union_with(&mut self, other: Self) {
        self.combine_with(other, |a, b| a | b)
    }

    fn combine_with(
        &mut self,
        other: Self,
        combine: impl Fn(VariableType, VariableType) -> VariableType,
    ) {
        debug_assert!(Rc::ptr_eq(&self.ids, &other.ids), "Different variable ids");
        if self.types.len() < other.types.len() {
            self.types.resize(other.types.len(), VariableType::UNDEF);
        }
        let other_types = other.types.into_iter().chain(repeat(VariableType::UNDEF));
        for (t, other) in self.types.iter_mut().zip(other_types) {
            *t = combine(*t, other);
        }
    }

    fn intersect_variable_with(&mut self, variable: &Variable, t: VariableType) {
        self.set(variable, self.get(variable) & t);
    }
}

impl VariableIds {
    fn get_or_insert(&mut self, variable: &Variable) -> usize {
        if let Some(id) = self.id_by_variable.get(variable) {
            return *id;
        }
        let id = self.variables.len();
        self.id_by_variable.insert(variable.clone(), id);
        self.variables.push(variable.clone());
        id
    }
}

#[expect(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Eq, PartialEq, Debug, Default)]
pub struct VariableType {
    pub undef: bool,
    pub named_node: bool,
    pub blank_node: bool,
    pub literal: bool,
    #[cfg(feature = "sparql-12")]
    pub triple: bool,
}

impl VariableType {
    const ANY: Self = Self {
        undef: true,
        named_node: true,
        blank_node: true,
        literal: true,
        #[cfg(feature = "sparql-12")]
        triple: true,
    };
    const BLANK_NODE: Self = Self {
        undef: false,
        named_node: false,
        blank_node: true,
        literal: false,
        #[cfg(feature = "sparql-12")]
        triple: false,
    };
    const LITERAL: Self = Self {
        undef: false,
        named_node: false,
        blank_node: false,
        literal: true,
        #[cfg(feature = "sparql-12")]
        triple: false,
    };
    const NAMED_NODE: Self = Self {
        undef: false,
        named_node: true,
        blank_node: false,
        literal: false,
        #[cfg(feature = "sparql-12")]
        triple: false,
    };
    const SUBJECT: Self = Self {
        undef: false,
        named_node: true,
        blank_node: true,
        literal: false,
        #[cfg(feature = "sparql-12")]
        triple: true,
    };
    const TERM: Self = Self {
        undef: false,
        named_node: true,
        blank_node: true,
        literal: true,
        #[cfg(feature = "sparql-12")]
        triple: true,
    };
    #[cfg(feature = "sparql-12")]
    const TRIPLE: Self = Self {
        undef: false,
        named_node: false,
        blank_node: false,
        literal: false,
        triple: true,
    };
    pub const UNDEF: Self = Self {
        undef: true,
        named_node: false,
        blank_node: false,
        literal: false,
        #[cfg(feature = "sparql-12")]
        triple: false,
    };
}

impl BitOr for VariableType {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self {
            undef: self.undef || rhs.undef,
            named_node: self.named_node || rhs.named_node,
            blank_node: self.blank_node || rhs.blank_node,
            literal: self.literal || rhs.literal,
            #[cfg(feature = "sparql-12")]
            triple: self.triple || rhs.triple,
        }
    }
}

impl BitAnd for VariableType {
    type Output = Self;

    #[expect(clippy::nonminimal_bool)]
    fn bitand(self, rhs: Self) -> Self {
        Self {
            undef: self.undef && rhs.undef,
            named_node: self.named_node && rhs.named_node
                || (self.undef && rhs.named_node)
                || (self.named_node && rhs.undef),
            blank_node: self.blank_node && rhs.blank_node
                || (self.undef && rhs.blank_node)
                || (self.blank_node && rhs.undef),
            literal: self.literal && rhs.literal
                || (self.undef && rhs.literal)
                || (self.literal && rhs.undef),
            #[cfg(feature = "sparql-12")]
            triple: self.triple && rhs.triple
                || (self.undef && rhs.triple)
                || (self.triple && rhs.undef),
        }
    }
}
