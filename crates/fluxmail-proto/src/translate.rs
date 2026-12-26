//! Text translation requests and results.

use serde::{Deserialize, Serialize};

/// The translation service that turns message text into another language.
///
/// More providers (such as DeepL or LLM-backed translators) extend this enum
/// alongside their configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslationProvider {
    /// Google Translate's public web endpoint (`translate.googleapis.com`),
    /// requiring no API key.
    #[default]
    GoogleFree,
}

/// What to translate and where to send it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranslationRequest {
    /// Which translation service to call.
    pub provider: TranslationProvider,
    /// The source language code (for example `"en"` or `"ja"`), or `None` to
    /// let the provider detect it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The target language code (for example `"zh-CN"` or `"en"`).
    pub target: String,
    /// The segments to translate, in order (for example subject and body).
    pub texts: Vec<String>,
}

impl TranslationRequest {
    /// The most segments one request may hold.
    pub const MAX_SEGMENTS: usize = 512;
    /// The most UTF-8 bytes the segments of one request may hold together.
    pub const MAX_BYTES: usize = 256 * 1024;
}

/// The translated segments and any metadata the provider returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranslationResult {
    /// The provider that produced this translation.
    pub provider: TranslationProvider,
    /// The source language the provider detected, when it reported one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_source: Option<String>,
    /// One translated string per input segment in [`TranslationRequest::texts`],
    /// in the same order.
    pub translations: Vec<String>,
}
