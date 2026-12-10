//! Text translation queries routed through the host-supplied [`Translator`].

use fluxmail_proto::{TranslationRequest, TranslationResult};

use super::Engine;
use crate::Error;

/// Maximum combined UTF-8 byte length accepted in a single translation query.
const MAX_TRANSLATION_BYTES: usize = 256 * 1024;
/// Maximum number of segments accepted in one translation query.
const MAX_TRANSLATION_SEGMENTS: usize = 512;

impl Engine {
    pub(super) fn translate(
        &self,
        mut request: TranslationRequest,
    ) -> Result<TranslationResult, Error> {
        let target = request.target.trim();
        if target.is_empty() || target.len() > 32 || !is_valid_language_tag(target) {
            return Err(Error::InvalidTranslation(
                "target language must be a valid language tag".to_owned(),
            ));
        }
        request.target = target.to_owned();

        if let Some(source) = request.source.take() {
            let trimmed = source.trim();
            if !trimmed.is_empty() {
                if trimmed.len() > 32 || !is_valid_language_tag(trimmed) {
                    return Err(Error::InvalidTranslation(
                        "source language must be a valid language tag".to_owned(),
                    ));
                }
                request.source = Some(trimmed.to_owned());
            }
        }

        if request.texts.len() > MAX_TRANSLATION_SEGMENTS {
            return Err(Error::InvalidTranslation(format!(
                "translation accepts at most {MAX_TRANSLATION_SEGMENTS} segments"
            )));
        }

        let total_bytes: usize = request
            .texts
            .iter()
            .fold(0usize, |acc, text| acc.saturating_add(text.len()));
        if total_bytes > MAX_TRANSLATION_BYTES {
            return Err(Error::InvalidTranslation(format!(
                "translation text exceeds the {MAX_TRANSLATION_BYTES}-byte limit"
            )));
        }

        if request.texts.iter().all(|text| text.trim().is_empty()) {
            return Ok(TranslationResult {
                provider: request.provider,
                detected_source: None,
                translations: request.texts,
            });
        }

        let result = self
            .shared
            .translator
            .translate(&request)
            .map_err(Error::Translation)?;
        if result.translations.len() != request.texts.len() {
            return Err(Error::Translation(crate::RemoteError::new(
                crate::RemoteErrorKind::Protocol,
                "translator returned a different number of segments than requested",
            )));
        }
        Ok(result)
    }
}

fn is_valid_language_tag(tag: &str) -> bool {
    tag.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use fluxmail_proto::{
        FailureKind, Query, Response, TranslationProvider, TranslationRequest, TranslationResult,
    };

    use crate::testing::Fixture;
    use crate::{Engine, EngineOptions, RemoteError, RemoteErrorKind, Translator};

    #[derive(Clone, Default)]
    struct StubTranslator {
        seen: Arc<Mutex<Vec<TranslationRequest>>>,
        reply: Arc<Mutex<Option<Result<TranslationResult, RemoteError>>>>,
    }

    impl Translator for StubTranslator {
        fn translate(
            &self,
            request: &TranslationRequest,
        ) -> Result<TranslationResult, RemoteError> {
            self.seen.lock().unwrap().push(request.clone());
            self.reply.lock().unwrap().take().unwrap_or_else(|| {
                Ok(TranslationResult {
                    provider: request.provider,
                    detected_source: Some("en".to_owned()),
                    translations: request
                        .texts
                        .iter()
                        .map(|t| format!("[{}] {t}", request.target))
                        .collect(),
                })
            })
        }
    }

    fn engine_with(translator: StubTranslator) -> Engine {
        let harness = Fixture::new();
        let mut services = harness.services();
        services.translator = Box::new(translator);
        Engine::new(services, EngineOptions::default())
    }

    #[test]
    fn translate_delegates_to_service_and_trims_tags() {
        let stub = StubTranslator::default();
        let engine = engine_with(stub.clone());
        let Response::Translate(result) = engine
            .query(Query::Translate(TranslationRequest {
                provider: TranslationProvider::GoogleFree,
                source: Some("  ".to_owned()),
                target: " zh-CN ".to_owned(),
                texts: vec!["Hello".to_owned(), "World".to_owned()],
            }))
            .unwrap()
        else {
            panic!("expected Response::Translate");
        };
        assert_eq!(result.detected_source.as_deref(), Some("en"));
        assert_eq!(result.translations, vec!["[zh-CN] Hello", "[zh-CN] World"]);
        let seen = stub.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].source, None);
        assert_eq!(seen[0].target, "zh-CN");
    }

    #[test]
    fn translate_short_circuits_blank_texts() {
        let stub = StubTranslator::default();
        let engine = engine_with(stub.clone());
        let Response::Translate(result) = engine
            .query(Query::Translate(TranslationRequest {
                provider: TranslationProvider::GoogleFree,
                source: None,
                target: "zh-CN".to_owned(),
                texts: vec![String::new(), "   ".to_owned()],
            }))
            .unwrap()
        else {
            panic!("expected Response::Translate");
        };
        assert_eq!(result.translations, vec!["", "   "]);
        assert!(stub.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn translate_rejects_invalid_target_language() {
        let engine = engine_with(StubTranslator::default());
        let err = engine
            .query(Query::Translate(TranslationRequest {
                provider: TranslationProvider::GoogleFree,
                source: None,
                target: "zh CN!".to_owned(),
                texts: vec!["Hello".to_owned()],
            }))
            .unwrap_err();
        let failure = fluxmail_proto::Failure::from(err);
        assert_eq!(failure.kind, FailureKind::InvalidInput);
    }

    #[test]
    fn translate_maps_rate_limit_errors() {
        let stub = StubTranslator::default();
        *stub.reply.lock().unwrap() = Some(Err(RemoteError::new(
            RemoteErrorKind::RateLimited,
            "too many requests",
        )));
        let engine = engine_with(stub);
        let err = engine
            .query(Query::Translate(TranslationRequest {
                provider: TranslationProvider::GoogleFree,
                source: None,
                target: "zh-CN".to_owned(),
                texts: vec!["Hello".to_owned()],
            }))
            .unwrap_err();
        let failure = fluxmail_proto::Failure::from(err);
        assert_eq!(failure.kind, FailureKind::RateLimited);
    }
}
