use crate::error::{JsonLdErrorCode, JsonLdSyntaxError};
use json_event_parser::JsonEvent;

/// Refuses the JSON documents with too many arrays and objects nested in each other.
///
/// The cost of the expansion is proportional to the nesting,
/// and nested contexts and JSON literals are handled with recursive functions.
pub struct JsonNesting {
    current: usize,
    max: usize,
}

impl JsonNesting {
    pub fn new(max: usize) -> Self {
        Self { current: 0, max }
    }

    pub fn check(&mut self, event: &JsonEvent<'_>) -> Result<(), JsonLdSyntaxError> {
        match event {
            JsonEvent::StartArray | JsonEvent::StartObject => {
                if self.current >= self.max {
                    return Err(JsonLdSyntaxError::msg_and_code(
                        format!(
                            "This processor only allows {} nested JSON arrays and objects, threshold exceeded",
                            self.max
                        ),
                        JsonLdErrorCode::LoadingDocumentFailed,
                    ));
                }
                self.current += 1;
            }
            JsonEvent::EndArray | JsonEvent::EndObject => {
                self.current -= 1;
            }
            _ => (),
        }
        Ok(())
    }
}
