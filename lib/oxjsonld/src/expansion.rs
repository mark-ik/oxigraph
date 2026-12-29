use crate::context::{
    JsonLdContext, JsonLdContextProcessor, JsonLdLoadDocumentOptions, JsonLdRemoteDocument,
    JsonLdTermDefinition, JsonNode, has_keyword_form, is_keyword, json_node_from_events,
    json_slice_to_node,
};
use crate::context_cache::JsonLdContextCache;
use crate::context_work::ContextWork;
use crate::error::JsonLdErrorCode;
use crate::profile::JsonLdProcessingMode;
use crate::{JsonLdSyntaxError, MAX_CONTEXT_RECURSION};
use json_event_parser::JsonEvent;
use oxiri::{Iri, IriRef};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::error::Error;
use std::mem::{replace, swap, take};
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

#[derive(Clone)]
pub enum JsonLdEvent {
    StartObject,
    EndObject,
    EndRootGraphObject,
    StartProperty {
        name: String,
        reverse: bool,
    },
    EndProperty,
    /// `None` if it means nothing, as `@foo`
    Id(Option<String>),
    Type(String),
    Value {
        value: JsonLdValue,
        r#type: Option<String>,
        language: Option<String>,
        direction: Option<&'static str>,
    },
    Json(Vec<JsonEvent<'static>>),
    StartGraph,
    EndGraph,
    StartList,
    EndList,
    StartSet,
    EndSet,
    StartIncluded,
    EndIncluded,
}

#[derive(Clone)]
pub enum JsonLdValue {
    String(String),
    Number(String),
    Boolean(bool),
}

enum JsonLdExpansionState {
    Element(Element),
    /// An object that is not there up to its end yet
    ObjectOrContainerStart {
        depth: usize,
        object: ObjectStart,
    },
    /// The same in a stream, where it is only read until it is known if a type-scoped context goes on in it
    ObjectStartIsSingleIdOrValue {
        buffer: Vec<JsonEvent<'static>>,
        depth: usize,
        keys: usize,
        has_id: bool,
        object: ObjectStart,
    },
    ObjectStart(ObjectStart),
    /// The value of the `@context` of the [`ObjectStart`](Self::ObjectStart) below
    Context {
        buffer: Vec<JsonEvent<'static>>,
        depth: usize,
    },
    /// The value of the `@type` of the object below
    Type {
        types: Vec<String>,
        is_array: bool,
    },
    /// The value of the `@id` of the object below
    Id,
    Object(Object),
    ReverseStart(Arc<JsonLdContext>),
    Reverse {
        active_context: Arc<JsonLdContext>,
        in_property: bool,
    },
    Value(ValueObject),
    /// The value of the `@value` of the [`Value`](Self::Value) below, as the next ones for its other keywords
    ValueValue {
        nesting: usize,
    },
    ValueLanguage,
    ValueDirection,
    ValueType,
    /// The value of a keyword that says nothing at its place. Only its form is checked.
    Checked(Keyword),
    Graph,
    RootGraph,
    /// After the value of a `@list` or a `@set`
    ListOrSet {
        group: Group,
        active_context: Arc<JsonLdContext>,
    },
    /// Around a value that is in a map, or that gets a list or a graph of its own
    Item {
        map_key: Option<MapKey>,
        container: Container,
        reverse: bool,
        /// Its list or its graph begins only when there is a value
        has_begun: bool,
    },
    IndexContainer(IndexContainer),
    LanguageContainer {
        active_context: Arc<JsonLdContext>,
        direction: Option<&'static str>,
        reverse: bool,
    },
    LanguageContainerValue {
        language: Option<String>,
        direction: Option<&'static str>,
        reverse: bool,
        is_array: bool,
    },
    Included,
    Nest {
        /// The object as it goes on in the `@nest`
        object: Object,
        is_array: bool,
    },
    Json {
        value: Vec<JsonEvent<'static>>,
        nesting: usize,
    },
    Skip {
        is_array: bool,
    },
}

/// Values of a property, of a `@graph` or of an `@included`
#[derive(Clone)]
struct Element {
    active_property: Option<Arc<str>>,
    active_context: Arc<JsonLdContext>,
    /// If it is an array, what ends with it
    array: Option<Group>,
    /// 5.2.2) If it is an array, it is a list in a list or in a set
    array_is_list: bool,
    container: Container,
    /// Neither literals nor lists are allowed
    reverse: bool,
    in_included: bool,
    from_map: bool,
    map_key: Option<MapKey>,
}

/// An object that has not emitted anything yet
struct ObjectStart {
    active_property: Option<Arc<str>>,
    active_context: Arc<JsonLdContext>,
    /// The active context before the ones of the types
    type_scoped_context: Option<Arc<JsonLdContext>>,
    array_is_list: bool,
    container: Container,
    reverse: bool,
    in_included: bool,
    from_map: bool,
    types: Vec<String>,
    /// The key of its last types, if it is a term
    type_alias: Option<String>,
    id: Option<String>,
    seen: Keywords,
}

/// A node after its start
#[derive(Clone)]
struct Object {
    active_context: Arc<JsonLdContext>,
    type_scoped_context: Option<Arc<JsonLdContext>>,
    in_property: bool,
    /// 13.4.11.1) It is not the value of a property, so its `@list` is dropped
    is_free_floating: bool,
    nesting: usize,
    may_unwrap_root_graph: bool,
    seen: Keywords,
}

struct ValueObject {
    active_context: Arc<JsonLdContext>,
    is_free_floating: bool,
    reverse: bool,
    /// The IRIs that its `@type` gives, if there is one
    types: Option<Vec<String>>,
    value: Vec<JsonEvent<'static>>,
    language: Option<String>,
    direction: Option<&'static str>,
}

struct IndexContainer {
    active_property: Arc<str>,
    active_context: Arc<JsonLdContext>,
    by: MapBy,
    has_graphs: bool,
    reverse: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum MapBy {
    Index,
    Id,
    Type,
}

/// What the key of a map says about each of its values
#[derive(Clone)]
enum MapKey {
    /// `None` if it means nothing, as `@foo`
    Id(Option<String>),
    Type(String),
    /// The events of a property with its value
    Property(Vec<JsonLdEvent>),
}

/// What the container of a property makes of a value
#[derive(Clone, Copy, Eq, PartialEq)]
enum Container {
    None,
    Set,
    /// The value is or gets a list
    List,
    /// Each value gets a graph
    Graph,
    /// Each value that is no graph gets one
    GraphInMap,
    Language,
    Map {
        by: MapBy,
        has_graphs: bool,
    },
}

impl Container {
    fn new(mapping: &[&str]) -> Self {
        let has = |keyword| mapping.contains(&keyword);
        let has_graphs = has("@graph");
        if mapping.is_empty() {
            Self::None
        } else if has("@language") {
            Self::Language
        } else if let Some((_, by)) = [
            ("@index", MapBy::Index),
            ("@id", MapBy::Id),
            ("@type", MapBy::Type),
        ]
        .into_iter()
        .find(|(keyword, _)| has(keyword))
        {
            Self::Map { by, has_graphs }
        } else if has_graphs {
            Self::Graph
        } else if has("@list") {
            Self::List
        } else {
            Self::Set
        }
    }
}

/// What the values of an array, of a `@list` or of a `@set` are together
#[derive(Clone, Copy, Eq, PartialEq)]
enum Group {
    None,
    List,
    Set,
}

impl Group {
    fn start(self) -> Option<JsonLdEvent> {
        match self {
            Self::None => None,
            Self::List => Some(JsonLdEvent::StartList),
            Self::Set => Some(JsonLdEvent::StartSet),
        }
    }

    fn end(self) -> Option<JsonLdEvent> {
        match self {
            Self::None => None,
            Self::List => Some(JsonLdEvent::EndList),
            Self::Set => Some(JsonLdEvent::EndSet),
        }
    }
}

/// The keywords that the result of an object can have
#[derive(Clone, Copy, Eq, PartialEq)]
enum Keyword {
    Id,
    Type,
    Index,
    Value,
    Language,
    Direction,
    List,
    Set,
    Graph,
    Reverse,
}

impl Keyword {
    fn new(iri: &str) -> Option<Self> {
        Some(match iri {
            "@id" => Self::Id,
            "@type" => Self::Type,
            "@index" => Self::Index,
            "@value" => Self::Value,
            "@language" => Self::Language,
            "@direction" => Self::Direction,
            "@list" => Self::List,
            "@set" => Self::Set,
            "@graph" => Self::Graph,
            "@reverse" => Self::Reverse,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
struct Keywords(u16);

impl Keywords {
    const NONE: Self = Self(0);

    fn has(self, keyword: Keyword) -> bool {
        self.0 & (1 << keyword as u16) != 0
    }

    /// 13.4.2) Adds a keyword that is not there yet
    fn insert(&mut self, keyword: Keyword, errors: &mut Vec<JsonLdSyntaxError>) {
        if self.has(keyword) && keyword != Keyword::Type {
            errors.push(JsonLdSyntaxError::msg_and_code(
                "An object has the same keyword twice",
                JsonLdErrorCode::CollidingKeywords,
            ));
        }
        self.0 |= 1 << keyword as u16;
    }

    fn without(self, keyword: Keyword) -> Self {
        Self(self.0 & !(1 << keyword as u16))
    }

    fn is_only(self, keyword: Keyword) -> bool {
        self.has(keyword) && self.without(keyword) == Self::NONE
    }
}

impl Element {
    fn new(active_property: Option<Arc<str>>, active_context: Arc<JsonLdContext>) -> Self {
        Self {
            active_property,
            active_context,
            array: None,
            array_is_list: false,
            container: Container::None,
            reverse: false,
            in_included: false,
            from_map: false,
            map_key: None,
        }
    }
}

impl MapKey {
    fn emit(self, results: &mut Vec<JsonLdEvent>) {
        match self {
            Self::Id(id) => results.push(JsonLdEvent::Id(id)),
            Self::Type(r#type) => results.push(JsonLdEvent::Type(r#type)),
            Self::Property(events) => results.extend(events),
        }
    }
}

/// What the definition of a property says about its values
#[derive(Clone, Copy)]
struct Term {
    container: Container,
    is_json: bool,
    is_reverse: bool,
}

impl Term {
    fn new(active_context: &JsonLdContext, key: &str) -> Self {
        let definition = active_context.term_definitions.get(key);
        Self {
            container: definition.map_or(Container::None, |definition| {
                Container::new(definition.container_mapping)
            }),
            is_json: definition.and_then(|definition| definition.type_mapping.as_deref())
                == Some("@json"),
            is_reverse: definition.is_some_and(|definition| definition.reverse_property),
        }
    }
}

/// Applies the [Expansion Algorithm](https://www.w3.org/TR/json-ld-api/#expansion-algorithms)
pub struct JsonLdExpansionConverter {
    state: Vec<JsonLdExpansionState>,
    is_end: bool,
    streaming: bool,
    lenient: bool,
    base_url: Option<Iri<String>>,
    context_processor: JsonLdContextProcessor,
    root_context: Arc<JsonLdContext>,
    /// Context to apply before the first event, not done before because its processing might load documents
    expand_context: Option<Vec<u8>>,
    /// Events of an object that is not at its end yet
    buffer: Vec<JsonEvent<'static>>,
    /// Buffered events that are ready to be converted, the first one at the end
    replay: Vec<JsonEvent<'static>>,
    /// The keys of the object that is about to be converted
    keys: Vec<BufferedKey>,
}

/// A key and its value in the replay. The key is at `end - 1`.
struct BufferedKey {
    rank: u8,
    start: usize,
    end: usize,
}

const TYPE: u8 = 0;
const REMOVED: u8 = u8::MAX;

#[expect(clippy::expect_used)]
impl JsonLdExpansionConverter {
    pub fn new(
        base_url: Option<Iri<String>>,
        streaming: bool,
        lenient: bool,
        processing_mode: JsonLdProcessingMode,
        expand_context: Option<Vec<u8>>,
        max_nesting: usize,
        context_cache: JsonLdContextCache,
        context_budget: Option<Arc<AtomicUsize>>,
    ) -> Self {
        let root_context = Arc::new(JsonLdContext::new_empty(base_url.clone()));
        Self {
            state: vec![JsonLdExpansionState::Element(Element::new(
                None,
                Arc::clone(&root_context),
            ))],
            is_end: false,
            streaming,
            lenient,
            base_url,
            context_processor: JsonLdContextProcessor {
                processing_mode,
                lenient,
                max_context_recursion: MAX_CONTEXT_RECURSION,
                max_nesting,
                open_term_definitions: AtomicUsize::new(0),
                base_iri_uses: AtomicUsize::new(0),
                work: ContextWork::new(context_budget),
                context_cache,
                load_document_callback: None,
            },
            root_context,
            expand_context,
            buffer: Vec::new(),
            replay: Vec::new(),
            keys: Vec::new(),
        }
    }

    pub fn is_end(&self) -> bool {
        self.is_end
    }

    pub fn with_load_document_callback(
        mut self,
        callback: impl Fn(
            &str,
            &JsonLdLoadDocumentOptions,
        ) -> Result<JsonLdRemoteDocument, Box<dyn Error + Send + Sync>>
        + Send
        + Sync
        + UnwindSafe
        + RefUnwindSafe
        + 'static,
    ) -> Self {
        self.context_processor.load_document_callback = Some(Arc::new(callback));
        self
    }

    /// Converts one of the events that have been buffered and are now ready to be converted.
    ///
    /// Returns `false` if there are none. This must be the case before converting a new event with [`Self::convert_event`].
    pub fn replay_event(
        &mut self,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) -> bool {
        let Some(event) = self.replay.pop() else {
            return false;
        };
        self.convert_event(event, results, errors);
        true
    }

    fn apply_expand_context(&mut self, context: &[u8], errors: &mut Vec<JsonLdSyntaxError>) {
        let context = match json_slice_to_node(context, self.context_processor.max_nesting) {
            Ok(JsonNode::Object(mut context)) => context
                .remove("@context")
                .unwrap_or(JsonNode::Object(context)),
            Ok(context) => context,
            Err(e) => {
                errors.push(e);
                return;
            }
        };
        let context = Arc::new(self.context_processor.process_used_context(
            &self.root_context,
            context,
            self.base_url.as_ref(),
            false,
            true,
            errors,
        ));
        if let Some(JsonLdExpansionState::Element(element)) = self.state.last_mut() {
            element.active_context = Arc::clone(&context);
        }
        self.root_context = context;
    }

    pub fn convert_event(
        &mut self,
        event: JsonEvent<'_>,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        if let Some(context) = self.expand_context.take() {
            self.apply_expand_context(&context, errors);
        }
        if event == JsonEvent::Eof {
            self.is_end = true;
            if self.state.is_empty() {
                return;
            }
        }

        if let Some(JsonLdExpansionState::ObjectOrContainerStart { depth, .. }) =
            self.state.last_mut()
        {
            // We have to buffer everything to make sure we get the @context key even if it's at the end
            let event = to_owned_event(event);
            if self.replay.is_empty() {
                match event {
                    JsonEvent::StartArray | JsonEvent::StartObject => *depth += 1,
                    JsonEvent::EndArray | JsonEvent::EndObject => *depth -= 1,
                    _ => (),
                }
                self.buffer.push(event);
                if *depth > 0 {
                    return;
                }
                self.buffer.reverse();
                swap(&mut self.buffer, &mut self.replay);
            } else {
                // The object is in another one, so all of it is already there
                self.replay.push(event);
            }
            self.start_buffered_object(errors);
            return;
        }

        // Large hack to fetch the last state but keep it if we are in an array
        let state = self.state.pop().expect("Empty stack");
        match state {
            JsonLdExpansionState::Element(element) => {
                self.convert_element(element, event, results, errors);
            }
            JsonLdExpansionState::ObjectOrContainerStart { .. } => {
                unreachable!("It has been taken care of before")
            }
            JsonLdExpansionState::ObjectStartIsSingleIdOrValue {
                mut buffer,
                mut depth,
                mut keys,
                mut has_id,
                mut object,
            } => {
                let mut is_single_id_or_value = None;
                match &event {
                    JsonEvent::ObjectKey(key) if depth == 1 => {
                        keys += 1;
                        match self
                            .expand_iri(&object.active_context, key.as_ref().into(), false, true)
                            .as_deref()
                        {
                            Some("@value" | "@language" | "@direction") => {
                                is_single_id_or_value = Some(true);
                            }
                            Some("@id") if keys == 1 => has_id = true,
                            Some("@context" | "@index" | "@type") | None => (),
                            Some(_) => is_single_id_or_value = Some(false),
                        }
                    }
                    JsonEvent::StartArray | JsonEvent::StartObject => depth += 1,
                    JsonEvent::EndArray | JsonEvent::EndObject => depth -= 1,
                    JsonEvent::Eof => unreachable!(),
                    _ => (),
                }
                buffer.push(to_owned_event(event));
                if depth == 0 && is_single_id_or_value.is_none() {
                    is_single_id_or_value = Some(has_id && keys == 1);
                }
                if let Some(is_single_id_or_value) = is_single_id_or_value {
                    self.enter_object(&mut object, !is_single_id_or_value, errors);
                    self.state.push(JsonLdExpansionState::ObjectStart(object));
                    for event in buffer {
                        self.convert_event(event, results, errors);
                    }
                } else {
                    self.state
                        .push(JsonLdExpansionState::ObjectStartIsSingleIdOrValue {
                            buffer,
                            depth,
                            keys,
                            has_id,
                            object,
                        });
                }
            }
            JsonLdExpansionState::ObjectStart(object) => {
                self.convert_object_start(object, event, results, errors);
            }
            JsonLdExpansionState::Context {
                mut buffer,
                mut depth,
            } => {
                match event {
                    JsonEvent::StartArray | JsonEvent::StartObject => depth += 1,
                    JsonEvent::EndArray | JsonEvent::EndObject => depth -= 1,
                    JsonEvent::Eof => unreachable!(),
                    _ => (),
                }
                buffer.push(to_owned_event(event));
                if depth > 0 {
                    self.state
                        .push(JsonLdExpansionState::Context { buffer, depth });
                    return;
                }
                let Some(JsonLdExpansionState::ObjectStart(mut object)) = self.state.pop() else {
                    unreachable!("It is the context of an object")
                };
                object.active_context = self.new_context(&object.active_context, buffer, errors);
                if self.state.is_empty() {
                    self.root_context = Arc::clone(&object.active_context);
                }
                self.state.push(JsonLdExpansionState::ObjectStart(object));
            }
            JsonLdExpansionState::Type {
                mut types,
                is_array,
            } => {
                let is_end = match event {
                    JsonEvent::String(value) => {
                        types.push(value.into());
                        !is_array
                    }
                    JsonEvent::StartArray if !is_array => {
                        self.state.push(JsonLdExpansionState::Type {
                            types,
                            is_array: true,
                        });
                        return;
                    }
                    JsonEvent::EndArray => true,
                    _ => {
                        // 13.4.4.1)
                        errors.push(JsonLdSyntaxError::msg_and_code(
                            "@type value must be a string or an array of strings",
                            JsonLdErrorCode::InvalidTypeValue,
                        ));
                        if is_array {
                            self.state
                                .push(JsonLdExpansionState::Type { types, is_array });
                        }
                        self.skip(event, results, errors);
                        return;
                    }
                };
                if is_end {
                    self.end_types(types, results, errors);
                } else {
                    self.state
                        .push(JsonLdExpansionState::Type { types, is_array });
                }
            }
            JsonLdExpansionState::Id => {
                let JsonEvent::String(id) = event else {
                    // 13.4.3.1)
                    errors.push(JsonLdSyntaxError::msg_and_code(
                        "@id value must be a string",
                        JsonLdErrorCode::InvalidIdValue,
                    ));
                    if let Some(JsonLdExpansionState::ObjectStart(object)) = self.state.last_mut() {
                        // It goes on as an object without one
                        object.seen = object.seen.without(Keyword::Id);
                    }
                    self.skip(event, results, errors);
                    return;
                };
                match self.state.last_mut() {
                    Some(JsonLdExpansionState::ObjectStart(object)) => {
                        // The context of a type might change what it is
                        object.id = Some(id.into());
                    }
                    Some(JsonLdExpansionState::Object(object)) => {
                        let active_context = Arc::clone(&object.active_context);
                        let id = self.expand_iri(&active_context, id, true, false);
                        results.push(JsonLdEvent::Id(id.map(Into::into)));
                    }
                    _ => unreachable!("It is the @id of an object"),
                }
            }
            JsonLdExpansionState::Object(object) => {
                self.convert_object(object, event, results, errors);
            }
            JsonLdExpansionState::ReverseStart(mut active_context) => {
                if !matches!(event, JsonEvent::StartObject) {
                    // 13.4.13.1)
                    errors.push(JsonLdSyntaxError::msg_and_code(
                        "@reverse value must be a JSON object",
                        JsonLdErrorCode::InvalidReverseValue,
                    ));
                    self.skip(event, results, errors);
                    return;
                }
                // 7)
                if let Some(previous_context) = &active_context.previous_context {
                    active_context = Arc::clone(previous_context);
                }
                if !self.streaming {
                    active_context = self.order_buffered_object(active_context, errors);
                }
                self.state.push(JsonLdExpansionState::Reverse {
                    active_context,
                    in_property: false,
                });
            }
            JsonLdExpansionState::Reverse {
                active_context,
                in_property,
            } => {
                if in_property {
                    results.push(JsonLdEvent::EndProperty);
                }
                let JsonEvent::ObjectKey(key) = event else {
                    return; // The end of the object
                };
                let iri = self
                    .expand_iri(&active_context, key.as_ref().into(), false, true)
                    .filter(|iri| has_keyword_form(iri) || iri.contains(':'));
                self.state.push(JsonLdExpansionState::Reverse {
                    active_context: Arc::clone(&active_context),
                    in_property: iri.as_ref().is_some_and(|iri| !has_keyword_form(iri)),
                });
                match iri {
                    Some(iri) if has_keyword_form(&iri) => {
                        // 13.4.1)
                        errors.push(JsonLdSyntaxError::msg_and_code(
                            format!(
                                "@reverse object value cannot contain any keyword, found {iri}"
                            ),
                            JsonLdErrorCode::InvalidReversePropertyMap,
                        ));
                        self.state
                            .push(JsonLdExpansionState::Skip { is_array: false });
                    }
                    Some(iri) => {
                        let term = Term::new(&active_context, &key);
                        results.push(JsonLdEvent::StartProperty {
                            name: iri.into(),
                            // 13.4.13.3) A property that is reversed twice
                            reverse: !term.is_reverse,
                        });
                        self.start_property(&key, term, active_context, true, errors);
                    }
                    None => self
                        .state
                        .push(JsonLdExpansionState::Skip { is_array: false }),
                }
            }
            JsonLdExpansionState::Value(value) => {
                self.convert_value(value, event, results, errors);
            }
            JsonLdExpansionState::ValueValue { mut nesting } => {
                match event {
                    JsonEvent::StartArray | JsonEvent::StartObject => nesting += 1,
                    JsonEvent::EndArray | JsonEvent::EndObject => nesting -= 1,
                    JsonEvent::Eof => unreachable!(),
                    _ => (),
                }
                self.value_object().value.push(to_owned_event(event));
                if nesting > 0 {
                    self.state
                        .push(JsonLdExpansionState::ValueValue { nesting });
                }
            }
            JsonLdExpansionState::ValueLanguage => {
                if let JsonEvent::String(language) = event {
                    self.value_object().language = Some(language.into());
                } else {
                    self.state
                        .push(JsonLdExpansionState::Checked(Keyword::Language));
                    self.convert_event(event, results, errors);
                }
            }
            JsonLdExpansionState::ValueDirection => match &event {
                JsonEvent::String(direction) if direction == "ltr" => {
                    self.value_object().direction = Some("ltr");
                }
                JsonEvent::String(direction) if direction == "rtl" => {
                    self.value_object().direction = Some("rtl");
                }
                _ => {
                    self.state
                        .push(JsonLdExpansionState::Checked(Keyword::Direction));
                    self.convert_event(event, results, errors);
                }
            },
            JsonLdExpansionState::ValueType => {
                if let JsonEvent::String(t) = event {
                    let active_context = Arc::clone(&self.value_object().active_context);
                    let r#type = self.expand_iri(&active_context, t, true, true);
                    self.value_object().types = Some(r#type.map(Into::into).into_iter().collect());
                } else {
                    errors.push(JsonLdSyntaxError::msg_and_code(
                        "@type value must be a string when @value is present",
                        JsonLdErrorCode::InvalidTypedValue,
                    ));
                    self.skip(event, results, errors);
                }
            }
            JsonLdExpansionState::Checked(keyword) => {
                // TODO: properly emit @index if we implement expansion output
                let (is_valid, message, code) = match (keyword, &event) {
                    // 13.4.8.1)
                    (Keyword::Language, value) => (
                        matches!(value, JsonEvent::String(_)),
                        "@language value must be a string",
                        JsonLdErrorCode::InvalidLanguageTaggedString,
                    ),
                    // 13.4.9.2)
                    (Keyword::Direction, value) => (
                        matches!(value, JsonEvent::String(value) if value == "ltr" || value == "rtl"),
                        "@direction value must be 'ltr' or 'rtl'",
                        JsonLdErrorCode::InvalidBaseDirection,
                    ),
                    // 13.4.10.1)
                    (_, value) => (
                        matches!(value, JsonEvent::String(_)),
                        "@index value must be a string",
                        JsonLdErrorCode::InvalidIndexValue,
                    ),
                };
                if !is_valid {
                    errors.push(JsonLdSyntaxError::msg_and_code(message, code));
                    self.skip(event, results, errors);
                }
            }
            JsonLdExpansionState::Graph => {
                results.push(JsonLdEvent::EndGraph);
                self.convert_event(event, results, errors)
            }
            JsonLdExpansionState::RootGraph => match event {
                JsonEvent::ObjectKey(key) => {
                    errors.push(JsonLdSyntaxError::msg_and_code(
                        format!(
                            "@graph must be the last property of the object, found {key} after it"
                        ),
                        JsonLdErrorCode::InvalidStreamingKeyOrder,
                    ));
                    self.state.push(JsonLdExpansionState::RootGraph);
                    self.state
                        .push(JsonLdExpansionState::Skip { is_array: false });
                }
                JsonEvent::EndObject => (),
                _ => unreachable!(),
            },
            JsonLdExpansionState::ListOrSet {
                group,
                active_context,
            } => {
                let JsonEvent::ObjectKey(key) = event else {
                    results.extend(group.end());
                    return;
                };
                let next = match self.expand_key(&active_context, &key).as_deref() {
                    Some("@index") => JsonLdExpansionState::Checked(Keyword::Index),
                    // 13.4.11.1)
                    Some("@list") if group == Group::None => {
                        JsonLdExpansionState::Skip { is_array: false }
                    }
                    Some(_) => {
                        // 17.1)
                        errors.push(JsonLdSyntaxError::msg_and_code(
                            format!("@list or @set must be the only key of an object, {key} found"),
                            JsonLdErrorCode::InvalidSetOrListObject,
                        ));
                        JsonLdExpansionState::Skip { is_array: false }
                    }
                    None => JsonLdExpansionState::Skip { is_array: false },
                };
                self.state.push(JsonLdExpansionState::ListOrSet {
                    group,
                    active_context,
                });
                self.state.push(next);
            }
            JsonLdExpansionState::Item {
                container,
                reverse,
                has_begun,
                ..
            } => {
                if has_begun {
                    if container == Container::List {
                        results.push(JsonLdEvent::EndList);
                        if reverse {
                            errors.push(list_in_reverse_error());
                        }
                    } else {
                        results.push(JsonLdEvent::EndGraph);
                        results.push(JsonLdEvent::EndObject);
                    }
                }
                self.convert_event(event, results, errors);
            }
            JsonLdExpansionState::IndexContainer(map) => {
                let JsonEvent::ObjectKey(key) = event else {
                    return; // The end of the object
                };
                let element = self.new_map_element(&map, &key, errors);
                self.state.push(JsonLdExpansionState::IndexContainer(map));
                self.state.push(JsonLdExpansionState::Element(element));
            }
            JsonLdExpansionState::LanguageContainer {
                active_context,
                direction,
                reverse,
            } => {
                let JsonEvent::ObjectKey(language) = event else {
                    return; // The end of the object
                };
                // 13.7.4.2.4)
                let is_none = self
                    .expand_iri(&active_context, language.as_ref().into(), false, false)
                    .is_some_and(|language| language == "@none");
                self.state.push(JsonLdExpansionState::LanguageContainer {
                    active_context,
                    direction,
                    reverse,
                });
                self.state
                    .push(JsonLdExpansionState::LanguageContainerValue {
                        language: (!is_none).then(|| language.into()),
                        direction,
                        reverse,
                        is_array: false,
                    });
            }
            JsonLdExpansionState::LanguageContainerValue {
                language,
                direction,
                reverse,
                is_array,
            } => {
                if is_array && event != JsonEvent::EndArray
                    || !is_array && event == JsonEvent::StartArray
                {
                    self.state
                        .push(JsonLdExpansionState::LanguageContainerValue {
                            language: language.clone(),
                            direction,
                            reverse,
                            is_array: true,
                        });
                }
                match event {
                    JsonEvent::String(_) => {
                        self.end_scalar(
                            to_owned_event(event),
                            None,
                            language,
                            direction,
                            reverse,
                            results,
                            errors,
                        );
                    }
                    JsonEvent::Null | JsonEvent::EndArray => (),
                    JsonEvent::StartArray if !is_array => (),
                    _ => {
                        // 13.7.4.2.2)
                        errors.push(JsonLdSyntaxError::msg_and_code(
                            "The values in a @language map must be null or strings",
                            JsonLdErrorCode::InvalidLanguageMapValue,
                        ));
                        self.skip(event, results, errors);
                    }
                }
            }
            JsonLdExpansionState::Included => {
                results.push(JsonLdEvent::EndIncluded);
                self.convert_event(event, results, errors)
            }
            JsonLdExpansionState::Nest { object, is_array } => {
                if is_array && event != JsonEvent::EndArray
                    || !is_array && event == JsonEvent::StartArray
                {
                    self.state.push(JsonLdExpansionState::Nest {
                        object: object.clone(),
                        is_array: true,
                    });
                }
                match event {
                    JsonEvent::StartObject => {
                        self.state.push(JsonLdExpansionState::Object(object));
                    }
                    JsonEvent::EndArray => self.end_nest(object.seen),
                    JsonEvent::StartArray if !is_array => (),
                    _ => {
                        // 14.2.1)
                        errors.push(JsonLdSyntaxError::msg_and_code(
                            "@nest value must be a JSON object or an array of them",
                            JsonLdErrorCode::InvalidNestValue,
                        ));
                        self.skip(event, results, errors);
                    }
                }
            }
            JsonLdExpansionState::Json {
                mut value,
                mut nesting,
            } => {
                match event {
                    JsonEvent::StartArray | JsonEvent::StartObject => nesting += 1,
                    JsonEvent::EndArray | JsonEvent::EndObject => nesting -= 1,
                    JsonEvent::Eof => unreachable!(),
                    _ => (),
                }
                value.push(to_owned_event(event));
                if nesting > 0 {
                    self.state
                        .push(JsonLdExpansionState::Json { value, nesting });
                } else {
                    self.begin_item(false, results);
                    results.push(JsonLdEvent::Json(value));
                }
            }
            JsonLdExpansionState::Skip { is_array } => match event {
                JsonEvent::String(_)
                | JsonEvent::Number(_)
                | JsonEvent::Boolean(_)
                | JsonEvent::Null => {
                    if is_array {
                        self.state.push(JsonLdExpansionState::Skip { is_array });
                    }
                }
                JsonEvent::EndArray | JsonEvent::EndObject => (),
                JsonEvent::StartArray => {
                    if is_array {
                        self.state.push(JsonLdExpansionState::Skip { is_array });
                    }
                    self.state
                        .push(JsonLdExpansionState::Skip { is_array: true });
                }
                JsonEvent::StartObject => {
                    if is_array {
                        self.state.push(JsonLdExpansionState::Skip { is_array });
                    }
                    self.state
                        .push(JsonLdExpansionState::Skip { is_array: false });
                }
                JsonEvent::ObjectKey(_) => {
                    self.state
                        .push(JsonLdExpansionState::Skip { is_array: false });
                    self.state
                        .push(JsonLdExpansionState::Skip { is_array: false });
                }
                JsonEvent::Eof => unreachable!(),
            },
        }
    }

    /// Drops the value that begins with an event.
    fn skip(
        &mut self,
        event: JsonEvent<'_>,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        self.state
            .push(JsonLdExpansionState::Skip { is_array: false });
        self.convert_event(event, results, errors);
    }

    fn convert_element(
        &mut self,
        element: Element,
        event: JsonEvent<'_>,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        if let Some(group) = element.array {
            if event == JsonEvent::EndArray {
                results.extend(group.end());
                return;
            }
            self.state
                .push(JsonLdExpansionState::Element(element.clone()));
        }
        let Element {
            active_property,
            active_context,
            array_is_list,
            container,
            reverse,
            in_included,
            from_map,
            mut map_key,
            ..
        } = element;
        match event {
            JsonEvent::Null
            | JsonEvent::String(_)
            | JsonEvent::Number(_)
            | JsonEvent::Boolean(_) => {
                if in_included {
                    // 13.4.6.3)
                    errors.push(JsonLdSyntaxError::msg_and_code(
                        "@included values must be node objects, null and literals are not allowed",
                        JsonLdErrorCode::InvalidIncludedValue,
                    ))
                }
                // 1) and 4.1)
                let (Some(active_property), false) = (active_property, event == JsonEvent::Null)
                else {
                    return;
                };
                self.push_item(map_key, container, reverse);
                // 4.2)
                let scoped_context =
                    self.new_scoped_context(&active_context, &active_property, false, true, errors);
                self.expand_value(
                    &active_property,
                    scoped_context.as_ref().unwrap_or(&active_context),
                    to_owned_event(event),
                    reverse,
                    results,
                    errors,
                );
            }
            JsonEvent::StartArray => {
                // 5)
                let (group, container) = match container {
                    _ if array_is_list || self.is_in_lists() => {
                        self.push_item(map_key.take(), container, reverse);
                        self.begin_list_item(results, errors);
                        (Group::List, Container::None)
                    }
                    // 13.11)
                    Container::List => (Group::List, Container::None),
                    Container::Set => (Group::Set, Container::None),
                    Container::Graph | Container::GraphInMap => (Group::None, container),
                    Container::None | Container::Language | Container::Map { .. } => {
                        (Group::None, Container::None)
                    }
                };
                if group == Group::List && reverse {
                    errors.push(list_in_reverse_error());
                }
                results.extend(group.start());
                self.state.push(JsonLdExpansionState::Element(Element {
                    active_property,
                    active_context,
                    array: Some(group),
                    array_is_list: false,
                    container,
                    reverse,
                    in_included: false, // What is no node object is dropped from an array
                    from_map,
                    map_key,
                }));
            }
            JsonEvent::StartObject => match (container, active_property) {
                (Container::Map { by, has_graphs }, Some(active_property)) => {
                    self.state
                        .push(JsonLdExpansionState::IndexContainer(IndexContainer {
                            active_property,
                            active_context,
                            by,
                            has_graphs,
                            reverse,
                        }));
                }
                (Container::Language, Some(active_property)) => {
                    // 13.7.2) and 13.7.3)
                    let direction = active_context
                        .term_definitions
                        .get(&*active_property)
                        .and_then(|definition| definition.direction_mapping)
                        .unwrap_or(active_context.default_direction);
                    self.state.push(JsonLdExpansionState::LanguageContainer {
                        active_context,
                        direction,
                        reverse,
                    });
                }
                (_, active_property) => {
                    self.push_item(map_key, container, reverse);
                    let mut object = ObjectStart {
                        active_property,
                        active_context,
                        type_scoped_context: None,
                        array_is_list,
                        container,
                        reverse,
                        in_included,
                        from_map,
                        types: Vec::new(),
                        type_alias: None,
                        id: None,
                        seen: Keywords::NONE,
                    };
                    self.state.push(if !self.streaming {
                        JsonLdExpansionState::ObjectOrContainerStart { depth: 1, object }
                    } else if object.active_context.previous_context.is_some() && !from_map {
                        // We need to decide if we go back to the previous context or not
                        JsonLdExpansionState::ObjectStartIsSingleIdOrValue {
                            buffer: Vec::new(),
                            depth: 1,
                            keys: 0,
                            has_id: false,
                            object,
                        }
                    } else {
                        self.enter_object(&mut object, false, errors);
                        JsonLdExpansionState::ObjectStart(object)
                    });
                }
            },
            JsonEvent::EndArray
            | JsonEvent::EndObject
            | JsonEvent::ObjectKey(_)
            | JsonEvent::Eof => unreachable!(),
        }
    }

    fn convert_object_start(
        &mut self,
        mut object: ObjectStart,
        event: JsonEvent<'_>,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        let JsonEvent::ObjectKey(key) = event else {
            self.end_object_start(object, results, errors);
            return;
        };
        let can_be_container = object.seen.without(Keyword::Index) == Keywords::NONE;
        let iri = self.expand_key(&object.active_context, &key);
        let next = match iri.as_deref() {
            // In a stream, a context or a type that comes later could give it a meaning
            None if !self.streaming => JsonLdExpansionState::Skip { is_array: false },
            Some("@context") if can_be_container => JsonLdExpansionState::Context {
                buffer: Vec::new(),
                depth: 0,
            },
            Some("@type") => {
                if object.seen.has(Keyword::Id) && !self.lenient {
                    errors.push(JsonLdSyntaxError::msg_and_code(
                        "@type must be the first key of an object or right after @context",
                        JsonLdErrorCode::InvalidStreamingKeyOrder,
                    ))
                }
                object.type_alias = (key != "@type").then(|| key.into_owned());
                JsonLdExpansionState::Type {
                    types: Vec::new(),
                    is_array: false,
                }
            }
            Some("@id") => {
                object.seen.insert(Keyword::Id, errors);
                JsonLdExpansionState::Id
            }
            Some("@index") => {
                object.seen.insert(Keyword::Index, errors);
                JsonLdExpansionState::Checked(Keyword::Index)
            }
            // If there is an `@value`, it is before them. This is not known in a stream.
            Some("@language") if !self.streaming => {
                object.seen.insert(Keyword::Language, errors);
                JsonLdExpansionState::Checked(Keyword::Language)
            }
            Some("@direction") if !self.streaming => {
                object.seen.insert(Keyword::Direction, errors);
                JsonLdExpansionState::Checked(Keyword::Direction)
            }
            Some("@value" | "@language" | "@direction") => {
                if object.seen.has(Keyword::Id) {
                    errors.push(JsonLdSyntaxError::msg_and_code(
                        "@value and @id are incompatible",
                        JsonLdErrorCode::InvalidValueObject,
                    ));
                }
                if object.in_included {
                    errors.push(JsonLdSyntaxError::msg_and_code(
                        "Literals are not allowed inside of @included",
                        JsonLdErrorCode::InvalidIncludedValue,
                    ));
                }
                let value = ValueObject {
                    is_free_floating: object.active_property.is_none(),
                    active_context: object.active_context,
                    reverse: object.reverse,
                    types: object.seen.has(Keyword::Type).then_some(object.types),
                    value: Vec::new(),
                    language: None,
                    direction: None,
                };
                self.convert_value(value, JsonEvent::ObjectKey(key), results, errors);
                return;
            }
            Some("@list") if object.active_property.is_none() => {
                // 13.4.11.1)
                JsonLdExpansionState::Skip { is_array: false }
            }
            Some("@list") if can_be_container => {
                self.start_list(object, results, errors);
                return;
            }
            Some("@set") if can_be_container => {
                self.start_set(object, results);
                return;
            }
            Some("@graph") if object.seen == Keywords::NONE && self.is_root_object() => {
                // A set around the root object is transparent, unlike an array.
                self.state.push(JsonLdExpansionState::RootGraph);
                self.state.push(JsonLdExpansionState::Element(Element::new(
                    None,
                    object.active_context,
                )));
                return;
            }
            iri => {
                // An object that has only a graph, and maybe an identifier and an index, is a graph object
                let is_graph = iri == Some("@graph")
                    && object.seen.without(Keyword::Id).without(Keyword::Index) == Keywords::NONE;
                let object = self.start_object(object, is_graph, results);
                self.convert_object(object, JsonEvent::ObjectKey(key), results, errors);
                return;
            }
        };
        self.state.push(JsonLdExpansionState::ObjectStart(object));
        self.state.push(next);
    }

    /// The end of an object that has no other keys than `@id`, `@type`, `@index`, `@language` and `@direction`
    fn end_object_start(
        &mut self,
        object: ObjectStart,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        let seen = object.seen;
        // 18)
        let is_null = seen.is_only(Keyword::Language);
        if object.in_included && (is_null || seen.without(Keyword::Id) == Keywords::NONE) {
            // 13.4.6.3) and 19)
            errors.push(JsonLdSyntaxError::msg_and_code(
                "@included values must be node objects that say something",
                JsonLdErrorCode::InvalidIncludedValue,
            ));
        } else if !is_null {
            self.start_object(object, false, results);
            results.push(JsonLdEvent::EndObject);
        }
    }

    fn is_root_object(&self) -> bool {
        self.state.iter().all(|state| {
            matches!(
                state,
                JsonLdExpansionState::ListOrSet {
                    group: Group::None,
                    ..
                }
            )
        })
    }

    fn start_object(
        &mut self,
        object: ObjectStart,
        is_graph: bool,
        results: &mut Vec<JsonLdEvent>,
    ) -> Object {
        let mut seen = object.seen;
        let may_unwrap_root_graph = !self.streaming && self.is_root_object();
        let map_key = self.begin_item(is_graph, results);
        results.push(JsonLdEvent::StartObject);
        if let Some(id) = object.id {
            let id = self.expand_iri(&object.active_context, id.into(), true, false);
            results.push(JsonLdEvent::Id(id.map(Into::into)));
        }
        if let Some(map_key) = map_key {
            if !matches!(map_key, MapKey::Id(_)) {
                map_key.emit(results);
            } else if !seen.has(Keyword::Id) {
                map_key.emit(results);
                seen.insert(Keyword::Id, &mut Vec::new());
            }
        }
        results.extend(object.types.into_iter().map(JsonLdEvent::Type));
        Object {
            active_context: object.active_context,
            type_scoped_context: object.type_scoped_context,
            in_property: false,
            is_free_floating: object.active_property.is_none(),
            nesting: 0,
            may_unwrap_root_graph,
            seen,
        }
    }

    fn start_list(
        &mut self,
        object: ObjectStart,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        if object.reverse {
            errors.push(list_in_reverse_error());
        }
        if let Some(JsonLdExpansionState::Item { container, .. }) = self.state.last_mut() {
            // 13.11) It is already a list
            if *container == Container::List {
                *container = Container::None;
            }
        }
        self.begin_list_item(results, errors);
        results.push(JsonLdEvent::StartList);
        self.state.push(JsonLdExpansionState::ListOrSet {
            group: Group::List,
            active_context: Arc::clone(&object.active_context),
        });
        self.state.push(JsonLdExpansionState::Element(Element {
            reverse: object.reverse,
            ..Element::new(object.active_property, object.active_context)
        }));
    }

    fn start_set(&mut self, object: ObjectStart, results: &mut Vec<JsonLdEvent>) {
        // What is around the set is around each of its values
        let map_key = if matches!(self.state.last(), Some(JsonLdExpansionState::Item { .. })) {
            let Some(JsonLdExpansionState::Item { map_key, .. }) = self.state.pop() else {
                unreachable!("It is the last state")
            };
            map_key
        } else {
            None
        };
        // It is as if its values stood in its place
        let array_is_list = object.array_is_list || self.is_in_lists();
        let group = if object.active_property.is_some() {
            Group::Set
        } else {
            Group::None
        };
        results.extend(group.start());
        self.state.push(JsonLdExpansionState::ListOrSet {
            group,
            active_context: Arc::clone(&object.active_context),
        });
        self.state.push(JsonLdExpansionState::Element(Element {
            array_is_list,
            container: object.container,
            reverse: object.reverse,
            in_included: object.in_included,
            map_key,
            ..Element::new(object.active_property, object.active_context)
        }));
    }

    fn convert_object(
        &mut self,
        mut object: Object,
        event: JsonEvent<'_>,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        if replace(&mut object.in_property, false) {
            results.push(JsonLdEvent::EndProperty);
        }
        let JsonEvent::ObjectKey(key) = event else {
            if object.nesting > 0 {
                self.end_nest(object.seen);
            } else if object.may_unwrap_root_graph && object.seen.is_only(Keyword::Graph) {
                results.push(JsonLdEvent::EndRootGraphObject);
            } else {
                results.push(JsonLdEvent::EndObject);
            }
            return;
        };
        let active_context = Arc::clone(&object.active_context);
        let iri = self.expand_key(&active_context, &key);
        let next = match iri.as_deref() {
            None => JsonLdExpansionState::Skip { is_array: false },
            Some("@id") => {
                object.seen.insert(Keyword::Id, errors);
                JsonLdExpansionState::Id
            }
            Some("@type") => {
                if self.streaming || object.nesting == 0 {
                    errors.push(JsonLdSyntaxError::msg_and_code(
                        "@type must be the first key of an object or right after @context",
                        JsonLdErrorCode::InvalidStreamingKeyOrder,
                    ));
                }
                object.seen.insert(Keyword::Type, errors);
                JsonLdExpansionState::Type {
                    types: Vec::new(),
                    is_array: false,
                }
            }
            Some("@index") => {
                object.seen.insert(Keyword::Index, errors);
                JsonLdExpansionState::Checked(Keyword::Index)
            }
            Some("@language") => {
                object.seen.insert(Keyword::Language, errors);
                JsonLdExpansionState::Checked(Keyword::Language)
            }
            Some("@direction") => {
                object.seen.insert(Keyword::Direction, errors);
                JsonLdExpansionState::Checked(Keyword::Direction)
            }
            Some("@graph") => {
                object.seen.insert(Keyword::Graph, errors);
                self.state.push(JsonLdExpansionState::Object(object));
                results.push(JsonLdEvent::StartGraph);
                self.state.push(JsonLdExpansionState::Graph);
                self.state.push(JsonLdExpansionState::Element(Element::new(
                    None,
                    active_context,
                )));
                return;
            }
            Some("@reverse") => {
                object.seen.insert(Keyword::Reverse, errors);
                JsonLdExpansionState::ReverseStart(active_context)
            }
            Some("@included") => {
                self.state.push(JsonLdExpansionState::Object(object));
                results.push(JsonLdEvent::StartIncluded);
                self.state.push(JsonLdExpansionState::Included);
                self.state.push(JsonLdExpansionState::Element(Element {
                    in_included: true,
                    ..Element::new(None, active_context)
                }));
                return;
            }
            Some("@nest") => {
                let mut nested = object.clone();
                nested.nesting += 1;
                nested.is_free_floating = false;
                if let Some(scoped_context) =
                    self.new_scoped_context(&active_context, &key, true, true, errors)
                {
                    // The types are still the ones of the object
                    nested.type_scoped_context.get_or_insert(active_context);
                    nested.active_context = Arc::new(scoped_context);
                }
                JsonLdExpansionState::Nest {
                    object: nested,
                    is_array: false,
                }
            }
            Some("@context") => {
                // 13.1) The one of a nested object is ignored
                if object.nesting == 0 {
                    errors.push(JsonLdSyntaxError::msg_and_code(
                        "@context must be the first key of an object",
                        JsonLdErrorCode::InvalidStreamingKeyOrder,
                    ));
                }
                JsonLdExpansionState::Skip { is_array: false }
            }
            Some("@list") if object.is_free_floating => {
                // 13.4.11.1)
                JsonLdExpansionState::Skip { is_array: false }
            }
            Some("@list" | "@set") => {
                // 17.1)
                errors.push(JsonLdSyntaxError::msg_and_code(
                    "@list and @set must be the only keys of an object",
                    JsonLdErrorCode::InvalidSetOrListObject,
                ));
                JsonLdExpansionState::Skip { is_array: false }
            }
            Some("@value") => {
                errors.push(if object.nesting > 0 {
                    // 14.2.1)
                    JsonLdSyntaxError::msg_and_code(
                        "@value is not allowed in @nest",
                        JsonLdErrorCode::InvalidNestValue,
                    )
                } else {
                    // 15.1)
                    JsonLdSyntaxError::msg_and_code(
                        "Objects with @value cannot contain properties",
                        JsonLdErrorCode::InvalidValueObject,
                    )
                });
                JsonLdExpansionState::Skip { is_array: false }
            }
            Some(iri) => {
                let term = Term::new(&active_context, &key);
                results.push(JsonLdEvent::StartProperty {
                    name: iri.into(),
                    reverse: term.is_reverse,
                });
                object.in_property = true;
                self.state.push(JsonLdExpansionState::Object(object));
                self.start_property(&key, term, active_context, term.is_reverse, errors);
                return;
            }
        };
        self.state.push(JsonLdExpansionState::Object(object));
        self.state.push(next);
    }

    /// The value of a property comes next.
    fn start_property(
        &mut self,
        key: &str,
        term: Term,
        active_context: Arc<JsonLdContext>,
        reverse: bool,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        // A graph around a literal or a list is a node
        let reverse = reverse && term.container != Container::Graph;
        if term.is_json {
            // 13.6)
            if reverse {
                errors.push(literal_in_reverse_error());
            }
            self.push_item(None, term.container, reverse);
            self.state.push(JsonLdExpansionState::Json {
                value: Vec::new(),
                nesting: 0,
            });
        } else {
            self.state.push(JsonLdExpansionState::Element(Element {
                container: term.container,
                reverse,
                ..Element::new(Some(key.into()), active_context)
            }));
        }
    }

    /// Gives the keywords of a nested object to the one that it is in.
    fn end_nest(&mut self, seen: Keywords) {
        if let Some(
            JsonLdExpansionState::Object(object) | JsonLdExpansionState::Nest { object, .. },
        ) = self.state.last_mut()
        {
            object.seen = seen;
        }
    }

    fn end_types(
        &mut self,
        types: Vec<String>,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        match self.state.pop() {
            Some(JsonLdExpansionState::ObjectStart(mut object)) => {
                let before = object.types.len();
                let mut is_type = true;
                if self.map_types(&mut object, types, errors) && !self.streaming {
                    // The other keys might be keywords now, and theirs none
                    object.active_context =
                        self.order_buffered_object(object.active_context, errors);
                    is_type = object.type_alias.as_ref().is_none_or(|alias| {
                        let iri = self.expand_property(&object.active_context, alias);
                        iri.as_deref() == Some("@type")
                    });
                }
                if is_type {
                    object.seen.insert(Keyword::Type, errors);
                } else {
                    object.types.truncate(before);
                }
                self.state.push(JsonLdExpansionState::ObjectStart(object));
            }
            Some(JsonLdExpansionState::Object(object)) => {
                // 13.4.4.4)
                let type_scoped_context = object
                    .type_scoped_context
                    .as_ref()
                    .unwrap_or(&object.active_context);
                results.extend(types.into_iter().filter_map(|r#type| {
                    let r#type = self.expand_iri(type_scoped_context, r#type.into(), true, true)?;
                    Some(JsonLdEvent::Type(r#type.into()))
                }));
                self.state.push(JsonLdExpansionState::Object(object));
            }
            _ => unreachable!("They are the types of an object"),
        }
    }

    /// Returns if the active context is another one now.
    fn map_types(
        &self,
        object: &mut ObjectStart,
        mut types: Vec<String>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) -> bool {
        let mut has_changed = false;
        types.sort();
        for r#type in types {
            let type_scoped_context = object
                .type_scoped_context
                .as_ref()
                .unwrap_or(&object.active_context);
            // 11.2)
            let scoped_context =
                type_scoped_context
                    .term_definitions
                    .get(&r#type)
                    .and_then(|definition| {
                        self.apply_scoped_context(
                            &object.active_context,
                            definition,
                            false,
                            false,
                            errors,
                        )
                    });
            // 13.4.4.4)
            let r#type = self.expand_iri(type_scoped_context, r#type.into(), true, true);
            object.types.extend(r#type.map(Into::into));
            if let Some(scoped_context) = scoped_context {
                let before = replace(&mut object.active_context, Arc::new(scoped_context));
                object.type_scoped_context.get_or_insert(before);
                has_changed = true;
            }
        }
        has_changed
    }

    fn convert_value(
        &mut self,
        value: ValueObject,
        event: JsonEvent<'_>,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        let JsonEvent::ObjectKey(key) = event else {
            self.end_value(value, results, errors);
            return;
        };
        let iri = self.expand_key(&value.active_context, &key);
        let next = match iri.as_deref() {
            None => JsonLdExpansionState::Skip { is_array: false },
            Some("@value") if value.value.is_empty() => {
                JsonLdExpansionState::ValueValue { nesting: 0 }
            }
            Some("@language") if value.language.is_none() => JsonLdExpansionState::ValueLanguage,
            Some("@direction") if value.direction.is_none() => JsonLdExpansionState::ValueDirection,
            Some("@type") if value.types.is_none() => {
                if !self.lenient {
                    errors.push(JsonLdSyntaxError::msg_and_code(
                        "@type must be the first key of an object or right after @context",
                        JsonLdErrorCode::InvalidStreamingKeyOrder,
                    ))
                }
                JsonLdExpansionState::ValueType
            }
            Some("@index") => JsonLdExpansionState::Checked(Keyword::Index),
            Some("@list") if value.is_free_floating => {
                // 13.4.11.1)
                JsonLdExpansionState::Skip { is_array: false }
            }
            Some(iri) => {
                let (message, code) = match iri {
                    "@value" | "@language" | "@direction" | "@type" => (
                        format!("{iri} cannot be set multiple times"),
                        JsonLdErrorCode::CollidingKeywords,
                    ),
                    "@context" => (
                        "@context must be the first key of an object".into(),
                        JsonLdErrorCode::InvalidStreamingKeyOrder,
                    ),
                    // 15.1)
                    _ => (
                        format!("Objects with @value cannot contain {iri}"),
                        JsonLdErrorCode::InvalidValueObject,
                    ),
                };
                errors.push(JsonLdSyntaxError::msg_and_code(message, code));
                JsonLdExpansionState::Skip { is_array: false }
            }
        };
        self.state.push(JsonLdExpansionState::Value(value));
        self.state.push(next);
    }

    fn end_value(
        &mut self,
        object: ValueObject,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        let ValueObject {
            reverse,
            types,
            mut value,
            language,
            direction,
            ..
        } = object;
        if value.is_empty() {
            return;
        }
        if types.is_some() && (language.is_some() || direction.is_some()) {
            // 15.1)
            errors.push(JsonLdSyntaxError::msg_and_code(
                "@type cannot be used together with @language or @direction",
                JsonLdErrorCode::InvalidValueObject,
            ));
        } else if types.as_ref().is_some_and(|types| types == &["@json"]) && !self.is_1_0() {
            // 15.2)
            if reverse {
                errors.push(literal_in_reverse_error());
            }
            if self.begin_item(false, results).is_some() {
                errors.push(literal_in_map_error());
            }
            results.push(JsonLdEvent::Json(value));
        } else if let (Some(value), true) = (value.pop(), value.is_empty()) {
            if value != JsonEvent::Null && types.as_ref().is_some_and(|types| types.len() != 1) {
                // 15.5)
                errors.push(JsonLdSyntaxError::msg_and_code(
                    "@type must be a single IRI when @value is present",
                    JsonLdErrorCode::InvalidTypedValue,
                ));
                return;
            }
            let r#type = types.into_iter().flatten().next();
            self.end_scalar(value, r#type, language, direction, reverse, results, errors);
        } else {
            // 13.4.7.2)
            errors.push(JsonLdSyntaxError::msg_and_code(
                "@value value must be a string, number, boolean or null",
                JsonLdErrorCode::InvalidValueObjectValue,
            ));
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn end_scalar(
        &mut self,
        value: JsonEvent<'static>,
        r#type: Option<String>,
        language: Option<String>,
        direction: Option<&'static str>,
        reverse: bool,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        let value = match value {
            JsonEvent::String(value) => JsonLdValue::String(value.into()),
            JsonEvent::Number(value) => JsonLdValue::Number(value.into()),
            JsonEvent::Boolean(value) => JsonLdValue::Boolean(value),
            // 15.3)
            _ => return,
        };
        if language.is_some() && !matches!(value, JsonLdValue::String(_)) {
            // 15.4)
            errors.push(JsonLdSyntaxError::msg_and_code(
                "@language can be used only on a string @value",
                JsonLdErrorCode::InvalidLanguageTaggedValue,
            ));
            return;
        }
        if reverse {
            // 13.13.4.1)
            errors.push(literal_in_reverse_error());
            return;
        }
        if let Some(r#type) = &r#type {
            // 15.5)
            if r#type.starts_with("_:") {
                errors.push(JsonLdSyntaxError::msg_and_code(
                    "@type cannot be a blank node",
                    JsonLdErrorCode::InvalidTypedValue,
                ));
                return;
            } else if !self.lenient {
                if let Err(e) = Iri::parse(r#type.as_str()) {
                    errors.push(JsonLdSyntaxError::msg_and_code(
                        format!("@type value '{type}' must be an IRI: {e}"),
                        JsonLdErrorCode::InvalidTypedValue,
                    ));
                    return;
                }
            }
        }
        let r#type = match self.begin_item(false, results) {
            None => r#type,
            // 13.8.3.7.5) There might be no such datatype
            Some(MapKey::Type(key))
                if key.starts_with("_:") || !self.lenient && Iri::parse(key.as_str()).is_err() =>
            {
                return;
            }
            Some(MapKey::Type(key))
                if r#type.is_none() && language.is_none() && direction.is_none() =>
            {
                Some(key)
            }
            Some(_) => {
                errors.push(literal_in_map_error());
                return;
            }
        };
        results.push(JsonLdEvent::Value {
            value,
            r#type,
            language,
            direction,
        });
    }

    /// The [`Value`](JsonLdExpansionState::Value) that the state that has just been taken was on.
    fn value_object(&mut self) -> &mut ValueObject {
        let Some(JsonLdExpansionState::Value(value)) = self.state.last_mut() else {
            unreachable!("It is a part of a value object")
        };
        value
    }

    /// The value of a key of a map
    fn new_map_element(
        &mut self,
        map: &IndexContainer,
        key: &str,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) -> Element {
        // 13.8.3.1) to 13.8.3.3)
        let mut active_context = match &map.active_context.previous_context {
            Some(previous_context) if map.by != MapBy::Index => Arc::clone(previous_context),
            _ => Arc::clone(&map.active_context),
        };
        if map.by == MapBy::Type {
            if let Some(scoped_context) =
                self.new_scoped_context(&active_context, key, false, false, errors)
            {
                active_context = Arc::new(scoped_context);
            }
        }
        Element {
            container: if map.has_graphs {
                Container::GraphInMap
            } else {
                Container::None
            },
            reverse: map.reverse && !map.has_graphs,
            from_map: true,
            map_key: self.new_map_key(map, key, errors),
            ..Element::new(Some(Arc::clone(&map.active_property)), active_context)
        }
    }

    /// 13.8.3.7) What the key of a map says about its values
    fn new_map_key(
        &mut self,
        map: &IndexContainer,
        key: &str,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) -> Option<MapKey> {
        let active_context = &map.active_context;
        let r#type = self.expand_iri(active_context, key.into(), false, true);
        if r#type.as_deref() == Some("@none") {
            return None;
        }
        Some(match map.by {
            MapBy::Id => MapKey::Id(
                self.expand_iri(active_context, key.into(), true, false)
                    .map(Into::into),
            ),
            MapBy::Type => MapKey::Type(r#type?.into()),
            MapBy::Index => {
                // 13.8.3.7.2)
                let index_key = active_context
                    .term_definitions
                    .get(&*map.active_property)?
                    .index_mapping
                    .as_deref()?;
                let Some(name) = self.expand_property(active_context, index_key) else {
                    return Some(MapKey::Property(Vec::new()));
                };
                let mut events = vec![JsonLdEvent::StartProperty {
                    name: name.into(),
                    reverse: false,
                }];
                self.expand_value(
                    index_key,
                    active_context,
                    JsonEvent::String(key.to_owned().into()),
                    false,
                    &mut events,
                    errors,
                );
                events.push(JsonLdEvent::EndProperty);
                MapKey::Property(events)
            }
        })
    }

    /// Keeps what a value gets from its place in a map, in a list or in a graph container.
    fn push_item(&mut self, map_key: Option<MapKey>, container: Container, reverse: bool) {
        if map_key.is_some()
            || matches!(
                container,
                Container::List | Container::Graph | Container::GraphInMap
            )
        {
            self.state.push(JsonLdExpansionState::Item {
                map_key,
                container,
                reverse,
                has_begun: false,
            });
        }
    }

    /// Before each node, literal or list. Its own list or graph begins, and what its map says about it is returned.
    fn begin_item(&mut self, is_graph: bool, results: &mut Vec<JsonLdEvent>) -> Option<MapKey> {
        let Some(JsonLdExpansionState::Item {
            map_key,
            container,
            has_begun,
            ..
        }) = self.state.last_mut()
        else {
            return None;
        };
        let map_key = map_key.take();
        match container {
            // 13.11)
            Container::List => results.push(JsonLdEvent::StartList),
            // 13.12.1) and 13.8.3.7.1)
            Container::Graph | Container::GraphInMap
                if !is_graph || *container == Container::Graph =>
            {
                results.push(JsonLdEvent::StartObject);
                if let Some(map_key) = map_key {
                    map_key.emit(results);
                }
                results.push(JsonLdEvent::StartGraph);
            }
            _ => return map_key,
        }
        *has_begun = true;
        None
    }

    fn begin_list_item(
        &mut self,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        if self.begin_item(false, results).is_some() {
            errors.push(JsonLdSyntaxError::msg_and_code(
                "A list cannot have an @id, a @type or a property",
                JsonLdErrorCode::InvalidSetOrListObject,
            ));
        }
    }

    /// 5.2.2) If the value is in an array, and arrays in it are lists
    fn is_in_lists(&self) -> bool {
        let Some(JsonLdExpansionState::Element(Element {
            active_property: Some(active_property),
            active_context,
            array: Some(_),
            ..
        })) = self.state.last()
        else {
            return false;
        };
        active_context
            .term_definitions
            .get(&**active_property)
            .is_some_and(|definition| definition.container_mapping.contains(&"@list"))
    }

    /// Begins to convert an object of which all events are in the replay.
    fn start_buffered_object(&mut self, errors: &mut Vec<JsonLdSyntaxError>) {
        let Some(JsonLdExpansionState::ObjectOrContainerStart { mut object, .. }) =
            self.state.pop()
        else {
            unreachable!("It is the last state")
        };
        let leaves_scope = object.active_context.previous_context.is_some()
            && !object.from_map
            && !self.is_value_or_reference(&object.active_context);
        self.enter_object(&mut object, leaves_scope, errors);
        object.active_context = self.order_buffered_object(object.active_context, errors);
        self.state.push(JsonLdExpansionState::ObjectStart(object));
    }

    /// 7) If the object that is the next one in the replay has an `@value`, or only an `@id`
    fn is_value_or_reference(&self, active_context: &JsonLdContext) -> bool {
        let mut depth = 1_usize;
        let mut keys = 0_usize;
        let mut has_id = false;
        for event in self.replay.iter().rev() {
            match event {
                JsonEvent::StartArray | JsonEvent::StartObject => depth += 1,
                JsonEvent::EndArray | JsonEvent::EndObject => depth -= 1,
                JsonEvent::ObjectKey(key) if depth == 1 => {
                    keys += 1;
                    match self
                        .expand_iri(active_context, key.as_ref().into(), false, true)
                        .as_deref()
                    {
                        Some("@value") => return true,
                        Some("@id") => has_id = true,
                        _ => (),
                    }
                }
                _ => (),
            }
            if depth == 0 {
                break;
            }
        }
        has_id && keys == 1
    }

    /// Finds the context for the keys of an object.
    fn enter_object(
        &self,
        object: &mut ObjectStart,
        leaves_scope: bool,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        // 3)
        let definition = object
            .active_property
            .as_deref()
            .and_then(|property| object.active_context.term_definitions.get(property));
        // 7)
        let previous_context = object
            .active_context
            .previous_context
            .as_ref()
            .filter(|_| leaves_scope);
        // 8)
        let scoped_context = definition.and_then(|definition| {
            self.apply_scoped_context(
                previous_context.unwrap_or(&object.active_context),
                definition,
                true,
                true,
                errors,
            )
        });
        if let Some(active_context) = scoped_context
            .map(Arc::new)
            .or_else(|| previous_context.cloned())
        {
            object.active_context = active_context;
        }
    }

    /// Processes the `@context` of the object that is the next one in the replay, and puts its other keys in the order
    /// in which they have to be converted.
    fn order_buffered_object(
        &mut self,
        mut active_context: Arc<JsonLdContext>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) -> Arc<JsonLdContext> {
        // The keys as they come, and the end of the object
        let mut keys = take(&mut self.keys);
        keys.clear();
        let mut end = self.replay.len();
        let mut depth = 1_usize;
        while depth > 0 {
            end -= 1;
            match &self.replay[end] {
                JsonEvent::StartArray | JsonEvent::StartObject => depth += 1,
                JsonEvent::EndArray | JsonEvent::EndObject => depth -= 1,
                JsonEvent::ObjectKey(_) if depth == 1 => {
                    if let Some(before) = keys.last_mut() {
                        before.start = end + 1;
                    }
                    keys.push(BufferedKey {
                        rank: REMOVED,
                        start: end,
                        end: end + 1,
                    });
                }
                _ => (),
            }
        }
        if let Some(last) = keys.last_mut() {
            last.start = end + 1;
        }

        if let Some(i) = keys.iter().position(|key| self.key(key) == "@context") {
            let BufferedKey { start, end, .. } = keys.remove(i);
            for before in &mut keys[..i] {
                before.start -= end - start;
                before.end -= end - start;
            }
            let context = self.replay.drain(start..end).rev().skip(1).collect();
            active_context = self.new_context(&active_context, context, errors);
            if self.state.is_empty() {
                self.root_context = Arc::clone(&active_context);
            }
        }

        // First @type and @id, then @value, then the others, then @graph
        let mut seen = Keywords::NONE;
        for key in &mut keys {
            let name = self.key(key);
            let iri = self.expand_property(&active_context, name);
            let keyword = iri.as_deref().and_then(Keyword::new);
            if let (Some(iri), Some(keyword)) = (&iri, keyword) {
                // Two of these are found later
                if keyword != Keyword::Id
                    && keyword != Keyword::Index
                    && !self.says_nothing(&active_context, name, iri, key.end - 1)
                {
                    seen.insert(keyword, errors);
                }
            }
            key.rank = match iri.as_deref() {
                Some("@context") => {
                    errors.push(JsonLdSyntaxError::msg_and_code(
                        "@context is defined twice",
                        JsonLdErrorCode::CollidingKeywords,
                    ));
                    REMOVED
                }
                Some("@type") => TYPE,
                Some("@id") => TYPE + 1,
                Some("@value") => TYPE + 2,
                Some("@graph") => TYPE + 4,
                _ => TYPE + 3,
            };
        }
        // Types are sorted by key
        let compare = |a: &BufferedKey, b: &BufferedKey| {
            a.rank.cmp(&b.rank).then_with(|| {
                if a.rank == TYPE {
                    self.key(a).cmp(self.key(b))
                } else {
                    Ordering::Equal
                }
            })
        };
        if !keys.is_sorted_by(|a, b| compare(a, b).is_le())
            || keys.last().is_some_and(|key| key.rank == REMOVED)
        {
            keys.sort_by(compare);
            let mut events = self.replay.split_off(end + 1);
            for key in keys.iter().rev().filter(|key| key.rank != REMOVED) {
                let events = &mut events[key.start - end - 1..key.end - end - 1];
                self.replay.extend(events.iter_mut().map(take_event));
            }
        }
        self.keys = keys;
        active_context
    }

    fn key(&self, key: &BufferedKey) -> &str {
        let JsonEvent::ObjectKey(key) = &self.replay[key.end - 1] else {
            unreachable!("Only the places of keys are kept")
        };
        key
    }

    fn is_1_0(&self) -> bool {
        self.context_processor.processing_mode == JsonLdProcessingMode::JsonLd1_0
    }

    /// 13.3) A key that is neither an IRI nor a keyword is dropped with its value, as a keyword that says nothing about
    /// an object
    fn expand_property<'a>(
        &self,
        active_context: &JsonLdContext,
        key: &'a str,
    ) -> Option<Cow<'a, str>> {
        self.expand_iri(active_context, key.into(), false, true)
            .filter(|iri| {
                if has_keyword_form(iri) {
                    // 13.4.6.1) and 13.4.9.1)
                    !(self.is_1_0() && matches!(iri.as_ref(), "@included" | "@direction"))
                        && (Keyword::new(iri).is_some()
                            || matches!(iri.as_ref(), "@context" | "@included" | "@nest"))
                } else {
                    iri.contains(':')
                }
            })
    }

    /// The same for a key whose value comes next, if the value says something
    fn expand_key<'a>(&self, active_context: &JsonLdContext, key: &'a str) -> Option<Cow<'a, str>> {
        self.expand_property(active_context, key)
            .filter(|iri| !self.says_nothing(active_context, key, iri, self.replay.len()))
    }

    /// If a key is as good as not there. Its value ends the replay up to `end`. In a stream it isn't there yet.
    fn says_nothing(
        &self,
        active_context: &JsonLdContext,
        key: &str,
        iri: &str,
        end: usize,
    ) -> bool {
        let mut value = self.replay[..end].iter().rev();
        match (iri, value.next()) {
            // 13.10)
            (_, Some(JsonEvent::Null)) => {
                !has_keyword_form(iri) && !Term::new(active_context, key).is_json
            }
            ("@reverse", Some(JsonEvent::StartObject)) => {
                // A reverse map starts a new node and leaves the type-scoped context.
                let active_context = active_context
                    .previous_context
                    .as_deref()
                    .unwrap_or(active_context);
                let mut depth = 0;
                for event in value {
                    match event {
                        JsonEvent::ObjectKey(key) if depth == 0 => {
                            if self
                                .expand_iri(active_context, key.as_ref().into(), false, true)
                                .is_some_and(|iri| has_keyword_form(&iri) || iri.contains(':'))
                            {
                                return false;
                            }
                        }
                        JsonEvent::EndObject if depth == 0 => return true,
                        JsonEvent::StartObject | JsonEvent::StartArray => depth += 1,
                        JsonEvent::EndObject | JsonEvent::EndArray => depth -= 1,
                        _ => (),
                    }
                }
                false
            }
            ("@nest", Some(JsonEvent::StartObject | JsonEvent::StartArray)) => matches!(
                value.next(),
                Some(JsonEvent::EndObject | JsonEvent::EndArray)
            ),
            (_, Some(JsonEvent::StartObject)) if !has_keyword_form(iri) => {
                active_context.previous_context.is_none()
                    && active_context.term_definitions.get(key).is_none_or(|term| {
                        term.context.is_none()
                            && matches!(
                                Container::new(term.container_mapping),
                                Container::None
                                    | Container::Graph
                                    | Container::List
                                    | Container::Set
                            )
                            && term.type_mapping.as_deref() != Some("@json")
                    })
                    && self.is_language_only(active_context, value)
            }
            _ => false,
        }
    }

    /// Step 18 drops a language-only object after unknown properties and null values are removed.
    fn is_language_only<'a>(
        &self,
        active_context: &JsonLdContext,
        events: impl Iterator<Item = &'a JsonEvent<'static>>,
    ) -> bool {
        let mut events = events.peekable();
        let mut depth = 0;
        let mut language = false;
        while let Some(event) = events.next() {
            match event {
                JsonEvent::ObjectKey(key) if depth == 0 => {
                    let Some(iri) = self.expand_property(active_context, key) else {
                        continue;
                    };
                    if iri == "@language" && !language {
                        if !matches!(events.next(), Some(JsonEvent::String(_))) {
                            return false;
                        }
                        language = true;
                    } else if !matches!(events.peek(), Some(JsonEvent::Null))
                        || has_keyword_form(&iri)
                        || Term::new(active_context, key).is_json
                    {
                        return false;
                    }
                }
                JsonEvent::EndObject if depth == 0 => return language,
                JsonEvent::StartObject | JsonEvent::StartArray => depth += 1,
                JsonEvent::EndObject | JsonEvent::EndArray => depth -= 1,
                _ => (),
            }
        }
        false
    }

    /// [IRI Expansion](https://www.w3.org/TR/json-ld-api/#iri-expansion)
    ///
    /// `local context` is always `null`
    ///
    /// Warning: take care of synchronizing this implementation with the full one in [`JsonLdContextProcessor`].
    fn expand_iri<'a>(
        &self,
        active_context: &JsonLdContext,
        value: Cow<'a, str>,
        document_relative: bool,
        vocab: bool,
    ) -> Option<Cow<'a, str>> {
        if has_keyword_form(&value) {
            // 1)
            return is_keyword(&value).then_some(value);
        }
        // 4) and 5)
        if let Some(iri_mapping) = active_context
            .term_definitions
            .get(value.as_ref())
            .and_then(|term| term.iri_mapping.as_ref())
            .filter(|iri_mapping| vocab || iri_mapping.as_deref().is_some_and(is_keyword))
        {
            return iri_mapping.clone().map(Into::into);
        }
        // 6.1)
        if let Some((prefix, suffix)) = value.split_once(':') {
            // 6.2)
            if prefix == "_" || suffix.starts_with("//") {
                return Some(value);
            }
            // 6.4)
            if let Some(term_definition) = active_context.term_definitions.get(prefix) {
                if let Some(Some(iri_mapping)) = &term_definition.iri_mapping {
                    if term_definition.prefix_flag {
                        return Some(format!("{iri_mapping}{suffix}").into());
                    }
                }
            }
            // 6.5)
            if Iri::parse(value.as_ref()).is_ok() {
                return Some(value);
            }
        }
        // 7)
        if vocab {
            if let Some(vocabulary_mapping) = &active_context.vocabulary_mapping {
                return Some(format!("{vocabulary_mapping}{value}").into());
            }
        }
        // 8)
        if document_relative {
            // oxiri 0.3: resolution takes an IriRef and absolute IRIs are not resolved (upstream d14ac0b5c)
            if self.lenient {
                let Some(base_iri) = &active_context.base_iri else {
                    return Some(value);
                };
                let iri = IriRef::parse_unchecked(value.as_ref());
                return Some(base_iri.resolve_unchecked(&iri).into_inner().into());
            } else if let Ok(iri) = IriRef::parse(value.as_ref()) {
                if iri.is_absolute() {
                    return Some(value);
                }
                if let Some(base_iri) = &active_context.base_iri {
                    if let Ok(iri) = base_iri.resolve(&iri) {
                        return Some(iri.into_inner().into());
                    }
                }
            }
        }

        Some(value)
    }

    /// [Value Expansion](https://www.w3.org/TR/json-ld-api/#value-expansion)
    fn expand_value(
        &mut self,
        active_property: &str,
        active_context: &JsonLdContext,
        value: JsonEvent<'static>,
        reverse: bool,
        results: &mut Vec<JsonLdEvent>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) {
        let definition = active_context.term_definitions.get(active_property);
        let type_mapping = definition.and_then(|definition| definition.type_mapping.as_deref());
        let value = match (type_mapping, value) {
            // 1) and 2)
            (Some(type_mapping @ ("@id" | "@vocab")), JsonEvent::String(value)) => {
                let is_vocab = type_mapping == "@vocab";
                let id = self.expand_iri(active_context, value, true, is_vocab);
                let map_key = self.begin_item(false, results);
                results.push(JsonLdEvent::StartObject);
                results.push(JsonLdEvent::Id(id.map(Into::into)));
                if let Some(map_key) = map_key.filter(|key| !matches!(key, MapKey::Id(_))) {
                    map_key.emit(results);
                }
                results.push(JsonLdEvent::EndObject);
                return;
            }
            (_, value) => value,
        };
        // 4)
        let r#type = type_mapping
            .filter(|type_mapping| !matches!(*type_mapping, "@id" | "@vocab" | "@none"))
            .map(ToOwned::to_owned);
        // 5)
        let mut language = None;
        let mut direction = None;
        if r#type.is_none() && matches!(value, JsonEvent::String(_)) {
            language = definition
                .and_then(|definition| definition.language_mapping.clone())
                .unwrap_or_else(|| active_context.default_language.clone());
            direction = definition
                .and_then(|definition| definition.direction_mapping)
                .unwrap_or(active_context.default_direction);
        }
        if r#type.as_deref() == Some("@json") {
            if reverse {
                errors.push(literal_in_reverse_error());
            }
            if self.begin_item(false, results).is_some() {
                errors.push(literal_in_map_error());
            }
            results.push(JsonLdEvent::Json(vec![value]));
        } else {
            self.end_scalar(value, r#type, language, direction, reverse, results, errors);
        }
    }

    fn new_context(
        &mut self,
        active_context: &JsonLdContext,
        context_content: Vec<JsonEvent<'static>>,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) -> Arc<JsonLdContext> {
        Arc::new(self.context_processor.process_used_context(
            active_context,
            json_node_from_events(context_content.into_iter().map(Ok)).unwrap(),
            self.base_url.as_ref(),
            false,
            true,
            errors,
        ))
    }

    fn new_scoped_context(
        &self,
        active_context: &JsonLdContext,
        active_property: &str,
        override_protected: bool,
        propagate: bool,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) -> Option<JsonLdContext> {
        self.apply_scoped_context(
            active_context,
            active_context.term_definitions.get(active_property)?,
            override_protected,
            propagate,
            errors,
        )
    }

    fn apply_scoped_context(
        &self,
        active_context: &JsonLdContext,
        term_definition: &JsonLdTermDefinition,
        override_protected: bool,
        propagate: bool,
        errors: &mut Vec<JsonLdSyntaxError>,
    ) -> Option<JsonLdContext> {
        Some(self.context_processor.process_used_context(
            active_context,
            term_definition.context.clone()?,
            term_definition.base_url.as_ref().or(self.base_url.as_ref()),
            override_protected,
            propagate,
            errors,
        ))
    }

    pub fn active_context(&self) -> &JsonLdContext {
        for state in self.state.iter().rev() {
            match state {
                JsonLdExpansionState::Element(Element { active_context, .. })
                | JsonLdExpansionState::ObjectOrContainerStart {
                    object: ObjectStart { active_context, .. },
                    ..
                }
                | JsonLdExpansionState::ObjectStartIsSingleIdOrValue {
                    object: ObjectStart { active_context, .. },
                    ..
                }
                | JsonLdExpansionState::ObjectStart(ObjectStart { active_context, .. })
                | JsonLdExpansionState::Object(Object { active_context, .. })
                | JsonLdExpansionState::ReverseStart(active_context)
                | JsonLdExpansionState::Reverse { active_context, .. }
                | JsonLdExpansionState::Value(ValueObject { active_context, .. })
                | JsonLdExpansionState::ListOrSet { active_context, .. }
                | JsonLdExpansionState::IndexContainer(IndexContainer { active_context, .. })
                | JsonLdExpansionState::LanguageContainer { active_context, .. }
                | JsonLdExpansionState::Nest {
                    object: Object { active_context, .. },
                    ..
                } => {
                    return active_context;
                }
                JsonLdExpansionState::Context { .. }
                | JsonLdExpansionState::Type { .. }
                | JsonLdExpansionState::Id
                | JsonLdExpansionState::ValueValue { .. }
                | JsonLdExpansionState::ValueLanguage
                | JsonLdExpansionState::ValueDirection
                | JsonLdExpansionState::ValueType
                | JsonLdExpansionState::Checked(_)
                | JsonLdExpansionState::Graph
                | JsonLdExpansionState::RootGraph
                | JsonLdExpansionState::Item { .. }
                | JsonLdExpansionState::LanguageContainerValue { .. }
                | JsonLdExpansionState::Included
                | JsonLdExpansionState::Json { .. }
                | JsonLdExpansionState::Skip { .. } => (),
            }
        }
        &self.root_context
    }
}

fn list_in_reverse_error() -> JsonLdSyntaxError {
    JsonLdSyntaxError::msg_and_code(
        "Lists are not allowed inside of reverse properties",
        JsonLdErrorCode::InvalidReversePropertyValue,
    )
}

fn literal_in_reverse_error() -> JsonLdSyntaxError {
    JsonLdSyntaxError::msg_and_code(
        "Literals are not allowed inside of reverse properties",
        JsonLdErrorCode::InvalidReversePropertyValue,
    )
}

fn literal_in_map_error() -> JsonLdSyntaxError {
    JsonLdSyntaxError::msg_and_code(
        "A literal cannot have an @id, a second @type or a property",
        JsonLdErrorCode::InvalidValueObject,
    )
}

fn take_event(event: &mut JsonEvent<'static>) -> JsonEvent<'static> {
    replace(event, JsonEvent::Null)
}

fn to_owned_event(event: JsonEvent<'_>) -> JsonEvent<'static> {
    match event {
        JsonEvent::String(s) => JsonEvent::String(Cow::Owned(s.into())),
        JsonEvent::Number(n) => JsonEvent::Number(Cow::Owned(n.into())),
        JsonEvent::Boolean(b) => JsonEvent::Boolean(b),
        JsonEvent::Null => JsonEvent::Null,
        JsonEvent::StartArray => JsonEvent::StartArray,
        JsonEvent::EndArray => JsonEvent::EndArray,
        JsonEvent::StartObject => JsonEvent::StartObject,
        JsonEvent::EndObject => JsonEvent::EndObject,
        JsonEvent::ObjectKey(k) => JsonEvent::ObjectKey(Cow::Owned(k.into())),
        JsonEvent::Eof => JsonEvent::Eof,
    }
}
