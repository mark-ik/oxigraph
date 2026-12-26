use crate::JsonLdProcessingMode;
use crate::context::{JsonLdContext, JsonLdContextProcessor, JsonNode};
use oxiri::Iri;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The number of term definitions from which on the processed contexts are forgotten.
/// A document can put remote contexts together in many ways, and each of them could have all their definitions.
const MAX_TERM_DEFINITIONS: usize = if cfg!(test) { 64 } else { 1 << 16 };

/// Remote contexts that have been loaded and processed.
///
/// By default there is one for each document. Parsers that share one load and process each remote context once,
/// which can take a lot longer than parsing a small document that uses it.
/// Their `LoadDocumentCallback`s must return the same documents for the same URLs.
///
/// ```
/// use oxjsonld::{JsonLdContextCache, JsonLdParser, JsonLdRemoteDocument};
/// use std::sync::Arc;
/// use std::sync::atomic::{AtomicUsize, Ordering};
///
/// let loaded = Arc::new(AtomicUsize::new(0));
/// let cache = JsonLdContextCache::default();
/// for name in ["Foo", "Bar"] {
///     let file = format!(r#"{{"@context": "http://example.com/context.jsonld", "name": "{name}"}}"#);
///     let loaded = Arc::clone(&loaded);
///     let quads = JsonLdParser::new()
///         .with_context_cache(cache.clone())
///         .for_slice(&file)
///         .with_load_document_callback(move |url, _options| {
///             loaded.fetch_add(1, Ordering::Relaxed);
///             Ok(JsonLdRemoteDocument {
///                 document: br#"{"@context": {"name": "http://schema.org/name"}}"#.to_vec(),
///                 document_url: url.into(),
///             })
///         })
///         .collect::<Result<Vec<_>, _>>()?;
///     assert_eq!(quads[0].predicate, "http://schema.org/name");
/// }
/// assert_eq!(loaded.load(Ordering::Relaxed), 1);
/// # Result::<_, Box<dyn std::error::Error>>::Ok(())
/// ```
#[derive(Clone, Default)]
pub struct JsonLdContextCache(Arc<Mutex<CachedContexts>>);

#[derive(Clone)]
pub(crate) struct LoadedContext {
    pub base: Option<Iri<String>>,
    pub content: JsonNode,
    /// Of the document, in bytes
    pub length: usize,
}

#[derive(Default)]
struct CachedContexts {
    loaded: HashMap<(String, usize), LoadedContext>,
    processed: HashMap<ProcessedContextKey, JsonLdContext>,
    /// The number of term definitions in `processed`
    term_definitions: usize,
}

/// The remote contexts and the options of the parser that change what they mean
#[derive(PartialEq, Eq, Hash)]
struct ProcessedContextKey {
    remote_contexts: Vec<String>,
    processing_mode: JsonLdProcessingMode,
    lenient: bool,
    max_nesting: usize,
}

impl ProcessedContextKey {
    fn new(remote_contexts: &[String], processor: &JsonLdContextProcessor) -> Self {
        Self {
            remote_contexts: remote_contexts.to_vec(),
            processing_mode: processor.processing_mode,
            lenient: processor.lenient,
            max_nesting: processor.max_nesting,
        }
    }
}

impl JsonLdContextCache {
    fn lock(&self) -> MutexGuard<'_, CachedContexts> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn loaded(
        &self,
        url: &str,
        processor: &JsonLdContextProcessor,
    ) -> Option<LoadedContext> {
        let key = (url.into(), processor.max_nesting);
        self.lock().loaded.get(&key).cloned()
    }

    pub(crate) fn insert_loaded(
        &self,
        url: &str,
        context: &LoadedContext,
        processor: &JsonLdContextProcessor,
    ) {
        let key = (url.into(), processor.max_nesting);
        self.lock().loaded.insert(key, context.clone());
    }

    /// What these remote contexts, one after the other, make out of an empty context.
    /// The caller sets the base IRIs.
    pub(crate) fn processed(
        &self,
        remote_contexts: &[String],
        processor: &JsonLdContextProcessor,
    ) -> Option<JsonLdContext> {
        let key = ProcessedContextKey::new(remote_contexts, processor);
        self.lock().processed.get(&key).cloned()
    }

    pub(crate) fn insert_processed(
        &self,
        context: &JsonLdContext,
        processor: &JsonLdContextProcessor,
    ) {
        let Some(remote_contexts) = &context.remote_contexts else {
            return;
        };
        let key = ProcessedContextKey::new(remote_contexts, processor);
        let mut contexts = self.lock();
        if contexts.processed.contains_key(&key) {
            return;
        }
        contexts.term_definitions += context.term_definitions.len();
        if contexts.term_definitions > MAX_TERM_DEFINITIONS {
            contexts.processed.clear();
            contexts.term_definitions = context.term_definitions.len();
        }
        contexts.processed.insert(key, context.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{JsonLdParser, JsonLdRemoteDocument};

    /// `at_the_same_time`: another parser reads the same document while this one loads the context
    fn read(cache: &JsonLdContextCache, url: &str, terms: usize, at_the_same_time: bool) -> usize {
        let other_cache = cache.clone();
        JsonLdParser::new()
            .with_context_cache(cache.clone())
            .for_slice(&format!(r#"{{"@context": "{url}", "t0": "o"}}"#))
            .with_load_document_callback(move |url, _| {
                if at_the_same_time {
                    read(&other_cache, url, terms, false);
                }
                let terms = (0..terms)
                    .map(|term| format!(r#""t{term}": "http://v/{term}""#))
                    .collect::<Vec<_>>();
                Ok(JsonLdRemoteDocument {
                    document: format!(r#"{{"@context": {{{}}}}}"#, terms.join(",")).into(),
                    document_url: url.into(),
                })
            })
            .count()
    }

    #[test]
    fn processed_contexts_are_used_again() {
        let cache = JsonLdContextCache::default();
        assert_eq!(read(&cache, "http://c/", 2, false), 1);
        for context in cache.lock().processed.values_mut() {
            context.term_definitions = Arc::default();
        }
        assert_eq!(read(&cache, "http://c/", 2, false), 0);
    }

    #[test]
    fn processed_contexts_have_a_limit() {
        const TERMS: usize = MAX_TERM_DEFINITIONS / 2;

        let cache = JsonLdContextCache::default();
        for (url, contexts) in [("http://c/1", 1), ("http://c/2", 2), ("http://c/3", 1)] {
            assert_eq!(read(&cache, url, TERMS, true), 1);
            let cached = cache.lock();
            assert_eq!(cached.processed.len(), contexts);
            assert_eq!(cached.term_definitions, contexts * TERMS);
        }
    }
}
