use crate::JsonLdErrorCode;
use crate::error::JsonLdSyntaxError;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The work that a single context can ask for.
const MAX_WORK: usize = if cfg!(test) { 1 << 10 } else { 1 << 20 };
/// The errors of a single context.
const MAX_ERRORS: usize = if cfg!(test) { 1 << 5 } else { 1 << 10 };

/// Counts the work that contexts ask for, in number of term definitions.
///
/// It can be a lot for a small file: remote contexts can name each other many times,
/// and a context is processed again each time that it is used.
pub struct ContextWork {
    /// For the current context, 0 if its processing has been stopped
    left: AtomicUsize,
    budget: Option<Arc<AtomicUsize>>,
}

impl ContextWork {
    pub fn new(budget: Option<Arc<AtomicUsize>>) -> Self {
        Self {
            left: AtomicUsize::new(MAX_WORK),
            budget,
        }
    }

    pub fn start_context(&self) {
        self.left.store(MAX_WORK, Ordering::Relaxed);
    }

    /// Returns `false` if the processing of the current context has to stop.
    /// The error is only added the first time.
    pub fn spend(&self, work: usize, errors: &mut Vec<JsonLdSyntaxError>) -> bool {
        let left = self.left.load(Ordering::Relaxed);
        if left == 0 {
            return false;
        }
        if errors.len() >= MAX_ERRORS {
            self.stop("This context has too many errors".into(), errors);
            return false;
        }
        if left <= work {
            self.stop("This context needs too much work".into(), errors);
            return false;
        }
        if !self.budget.as_ref().is_none_or(|left| take(left, work)) {
            self.stop(
                "The contexts need more work than their budget allows".into(),
                errors,
            );
            return false;
        }
        self.left.store(left - work, Ordering::Relaxed);
        true
    }

    /// Ends the processing of the current context, as the specification asks for on an overflow.
    pub fn stop(&self, message: String, errors: &mut Vec<JsonLdSyntaxError>) {
        self.left.store(0, Ordering::Relaxed);
        errors.push(JsonLdSyntaxError::msg_and_code(
            message,
            JsonLdErrorCode::ContextOverflow,
        ));
    }
}

/// Leaves nothing if there is less than `work`.
fn take(left: &AtomicUsize, work: usize) -> bool {
    let mut current = left.load(Ordering::Relaxed);
    loop {
        let next = current.saturating_sub(work);
        match left.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return current >= work,
            Err(other) => current = other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{JsonLdParser, JsonLdRemoteDocument};

    /// The number of quads and the errors, with remote contexts made from their path.
    fn read(
        parser: JsonLdParser,
        context: &str,
        remote: impl Fn(&str) -> String
        + Send
        + Sync
        + std::panic::UnwindSafe
        + std::panic::RefUnwindSafe
        + 'static,
    ) -> (usize, Vec<String>) {
        let mut errors = Vec::new();
        let document = format!(r#"{{"@context": {context}, "http://v/p": "o"}}"#);
        let quads = parser
            .for_slice(&document)
            .with_load_document_callback(move |url, _| {
                let context = remote(&url["http://c/".len()..]);
                Ok(JsonLdRemoteDocument::new(
                    format!(r#"{{"@context": {context}}}"#),
                    url,
                ))
            })
            .filter_map(|quad| quad.map_err(|error| errors.push(error.to_string())).ok())
            .count();
        (quads, errors)
    }

    fn list(item: &str, count: usize) -> String {
        format!("[{}]", vec![item; count].join(","))
    }

    const TOO_MUCH: &str = "This context needs too much work";

    #[test]
    fn contexts_that_name_themselves_end() {
        let itself = |_: &str| list(r#""http://c/""#, 30);
        let context = r#"["http://c/", {"wrong": 1}]"#;
        let (quads, errors) = read(JsonLdParser::new(), context, itself);
        assert_eq!(quads, 1);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("only allows 8 remote context"));

        // These are not named, but imported
        let imports = |_: &str| {
            let term = r#"{"@id": "http://v/a", "@context": {"@import": "http://c/"}}"#;
            format!(r#"{{"a": {term}, "b": {term}}}"#)
        };
        let (quads, errors) = read(JsonLdParser::new(), context, imports);
        assert_eq!(quads, 1);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("only allows 64 term definitions"));
    }

    #[test]
    fn a_context_can_only_ask_for_so_much() {
        // 20 of the next one in each, and 7 levels
        let next = |url: &str| match url.parse::<usize>().unwrap() {
            7 => r#"{"a": "http://v/a"}"#.into(),
            level => list(&format!(r#""http://c/{}""#, level + 1), 20),
        };
        let (quads, errors) = read(JsonLdParser::new(), r#""http://c/1""#, next);
        assert_eq!((quads, errors), (1, vec![TOO_MUCH.to_owned()]));

        // Each of these is enough to go over a limit
        let remote = |url: &str| match url {
            "large" => format!(r#"{{"@vocab": "http://v/{}"}}"#, "a".repeat(1 << 11)),
            _ => "{}".into(),
        };
        for (item, count, message) in [
            ("null", MAX_WORK, TOO_MUCH),
            ("{}", MAX_WORK, TOO_MUCH),
            (r#""http://c/empty""#, MAX_WORK, TOO_MUCH),
            (r#""http://c/large""#, 200, TOO_MUCH),
            ("1", 50, "This context has too many errors"),
        ] {
            let (_, errors) = read(JsonLdParser::new(), &list(item, count), remote);
            assert_eq!(errors.last().map(String::as_str), Some(message), "{item}");
            let (_, errors) = read(JsonLdParser::new(), &list(item, 20), remote);
            assert!(errors.iter().all(|error| error != message), "{item}");
        }

        // The next context has the limit for itself
        let node = format!(r#"{{"@context": {}}}"#, list("{}", MAX_WORK / 2));
        let document = list(&node, 3);
        assert!(
            JsonLdParser::new()
                .for_slice(&document)
                .all(|quad| quad.is_ok())
        );
    }

    #[test]
    fn contexts_can_share_a_budget() {
        let context = r#"{"a": "http://v/a", "b": "http://v/b"}"#;
        let budget = Arc::new(AtomicUsize::new(8));
        let parser = JsonLdParser::new().with_context_budget(Arc::clone(&budget));
        for (left, is_enough) in [(5, true), (2, true), (0, false), (0, false)] {
            let (quads, errors) = read(parser.clone(), context, |_| unreachable!());
            assert_eq!(quads, 1);
            assert_eq!(budget.load(Ordering::Relaxed), left);
            assert_eq!(errors.is_empty(), is_enough, "{errors:?}");
        }
        let (quads, errors) = read(parser, "null", |_| unreachable!());
        assert_eq!((quads, errors.len()), (1, 1));

        // What isn't enough is used up too
        let left = AtomicUsize::new(3);
        assert!(!take(&left, 4));
        assert_eq!(left.into_inner(), 0);
    }

    #[test]
    fn each_kind_of_work_counts() {
        let remote = |url: &str| match url {
            "large" => format!(r#"{{"@vocab": "http://v/{}"}}"#, "a".repeat(1 << 11)),
            _ => "{}".into(),
        };
        let protected = r#"{"@protected": true, "a": "http://v/a", "b": "http://v/b"}"#;
        for (context, work) in [
            // Each context and each definition
            (format!("[{protected}, {{}}]"), 1 + 2 + 1),
            // Looking whether each definition around it is protected
            (
                format!(r#"{protected}, "b": {{"@context": null}}"#),
                1 + 2 + 1 + 2,
            ),
            // The length of a remote one, each time
            (list(r#""http://c/large""#, 1), 1 + 8 + 1),
            (list(r#""http://c/large""#, 2), 2 * (1 + 8 + 1)),
            // Looking for what the same remote ones have given before
            (list(r#""http://c/empty""#, 31), 31 * 2),
            (list(r#""http://c/empty""#, 64), 64 * 2 + 32 + 2),
        ] {
            let budget = Arc::new(AtomicUsize::new(1_000));
            let parser = JsonLdParser::new().with_context_budget(Arc::clone(&budget));
            read(parser, &context, remote);
            assert_eq!(1_000 - budget.load(Ordering::Relaxed), work, "{context}");
        }
    }

    #[test]
    fn copies_of_a_context_count() {
        let terms = (0..320)
            .map(|term| format!(r#""t{term}": "http://v/{term}""#))
            .collect::<Vec<_>>();
        let nodes = [r#"{"@context": {"a": "http://v/a"}, "a": 1}"#; 10].join(",");
        let document = format!(
            r#"{{"@context": {{{}}}, "t1": [{nodes}]}}"#,
            terms.join(",")
        );
        let budget = Arc::new(AtomicUsize::new(10_000));
        let parser = JsonLdParser::new().with_context_budget(Arc::clone(&budget));
        assert_eq!(
            parser
                .for_slice(&document)
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
                .len(),
            20
        );
        // 1 for each context and definition, and 20 for each copy of 320 definitions
        let work = 10_000 - budget.load(Ordering::Relaxed);
        assert_eq!(work, 1 + 320 + 10 * (1 + 1 + 20));
    }
}
