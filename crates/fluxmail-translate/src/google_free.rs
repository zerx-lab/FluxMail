//! Google Translate's public web endpoint (`translate.googleapis.com`).
//!
//! No API key is required. Requests run over HTTPS via [`fluxmail_net::Network`]
//! using `POST` form encoding to `translate_a/t?client=gtx`, which accepts
//! multiple `q=` segments in one request and returns exact 1-to-1 translations
//! (including inline HTML placeholder preservation for webpage-style layout
//! translation).

use std::time::Duration;

use fluxmail_engine::{RemoteError, RemoteErrorKind};
use fluxmail_net::Network;
use fluxmail_proto::{TranslationProvider, TranslationRequest, TranslationResult};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;
use ureq::Agent;

const GOOGLE_FREE_ENDPOINT: &str = "https://translate.googleapis.com/translate_a/t";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BATCH_ITEMS: usize = 64;
const MAX_BATCH_CHARS: usize = 4_000;
const MAX_CHUNK_CHARS: usize = 4_000;
const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;
const USER_AGENT: &str = "FluxMail/0.1";

pub(crate) fn translate(
    network: &Network,
    request: &TranslationRequest,
) -> Result<TranslationResult, RemoteError> {
    translate_with_endpoint(network, GOOGLE_FREE_ENDPOINT, true, request)
}

fn translate_with_endpoint(
    network: &Network,
    endpoint: &str,
    https_only: bool,
    request: &TranslationRequest,
) -> Result<TranslationResult, RemoteError> {
    let source = request
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto");
    let target = request.target.trim();

    let url = format!(
        "{endpoint}?client=gtx&sl={}&tl={}",
        utf8_percent_encode(source, NON_ALPHANUMERIC),
        utf8_percent_encode(target, NON_ALPHANUMERIC),
    );

    let config = Agent::config_builder()
        .https_only(https_only)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(REQUEST_TIMEOUT));
    let agent = fluxmail_net::http::agent(network, None, config);

    let mut translations = request.texts.clone();
    let mut detected_source: Option<String> = None;

    // Collect non-blank segments, splitting any oversized single segment into
    // UTF-8-safe chunks, then pack chunks into minimal HTTP batches.
    let mut pending_indices: Vec<usize> = Vec::new();
    let mut pending_texts: Vec<&str> = Vec::new();
    let mut pending_chars = 0usize;

    let flush = |agent: &Agent,
                 url: &str,
                 indices: &mut Vec<usize>,
                 texts: &mut Vec<&str>,
                 chars: &mut usize,
                 translations: &mut [String],
                 detected_source: &mut Option<String>|
     -> Result<(), RemoteError> {
        if texts.is_empty() {
            return Ok(());
        }
        let (batch_out, detected) = translate_batch(agent, url, texts)?;
        if detected_source.is_none() {
            *detected_source = detected;
        }
        for (slot_idx, translated) in indices.iter().copied().zip(batch_out) {
            if let Some(target_slot) = translations.get_mut(slot_idx) {
                *target_slot = translated;
            }
        }
        indices.clear();
        texts.clear();
        *chars = 0;
        Ok(())
    };

    for (idx, text) in request.texts.iter().enumerate() {
        if text.trim().is_empty() {
            continue;
        }
        let char_len = text.chars().count();
        if char_len > MAX_CHUNK_CHARS {
            flush(
                &agent,
                &url,
                &mut pending_indices,
                &mut pending_texts,
                &mut pending_chars,
                &mut translations,
                &mut detected_source,
            )?;
            let chunks = split_chunks(text, MAX_CHUNK_CHARS);
            let mut combined = String::with_capacity(text.len());
            for chunk in chunks {
                let (mut out, detected) = translate_batch(&agent, &url, &[chunk])?;
                if detected_source.is_none() {
                    detected_source = detected;
                }
                if let Some(piece) = out.pop() {
                    combined.push_str(&piece);
                }
            }
            if let Some(target_slot) = translations.get_mut(idx) {
                *target_slot = combined;
            }
            continue;
        }

        if !pending_texts.is_empty()
            && (pending_texts.len() >= MAX_BATCH_ITEMS
                || pending_chars.saturating_add(char_len) > MAX_BATCH_CHARS)
        {
            flush(
                &agent,
                &url,
                &mut pending_indices,
                &mut pending_texts,
                &mut pending_chars,
                &mut translations,
                &mut detected_source,
            )?;
        }

        pending_indices.push(idx);
        pending_texts.push(text.as_str());
        pending_chars = pending_chars.saturating_add(char_len);
    }

    flush(
        &agent,
        &url,
        &mut pending_indices,
        &mut pending_texts,
        &mut pending_chars,
        &mut translations,
        &mut detected_source,
    )?;

    Ok(TranslationResult {
        provider: TranslationProvider::GoogleFree,
        detected_source,
        translations,
    })
}

fn translate_batch(
    agent: &Agent,
    url: &str,
    segments: &[&str],
) -> Result<(Vec<String>, Option<String>), RemoteError> {
    let mut form = String::new();
    for (i, segment) in segments.iter().enumerate() {
        if i > 0 {
            form.push('&');
        }
        form.push_str("q=");
        for encoded in utf8_percent_encode(segment, NON_ALPHANUMERIC) {
            form.push_str(encoded);
        }
    }

    let response = agent
        .post(url)
        .header(
            "content-type",
            "application/x-www-form-urlencoded; charset=utf-8",
        )
        .header("user-agent", USER_AGENT)
        .send(form.as_str())
        .map_err(|error| {
            if let Some(untrusted) = fluxmail_net::http::untrusted_certificate(&error) {
                return RemoteError::new(
                    RemoteErrorKind::UntrustedCertificate,
                    untrusted.to_string(),
                );
            }
            RemoteError::new(
                RemoteErrorKind::Unreachable,
                format!("could not reach Google Translate: {error}"),
            )
        })?;

    let status = response.status();
    if status.as_u16() == 429 {
        return Err(RemoteError::new(
            RemoteErrorKind::RateLimited,
            "Google Translate rate limited the request",
        ));
    }
    if status.is_server_error() {
        return Err(RemoteError::new(
            RemoteErrorKind::Unreachable,
            format!("Google Translate returned HTTP {}", status.as_u16()),
        ));
    }
    if !status.is_success() {
        return Err(RemoteError::new(
            RemoteErrorKind::Protocol,
            format!("Google Translate returned HTTP {}", status.as_u16()),
        ));
    }

    let body = response
        .into_body()
        .with_config()
        .limit(MAX_RESPONSE_BYTES)
        .read_to_string()
        .map_err(|error| {
            RemoteError::new(
                RemoteErrorKind::Protocol,
                format!("could not read Google Translate response: {error}"),
            )
        })?;

    parse_batch_response(&body, segments.len())
}

/// Parses Google Translate's `translate_a/t?client=gtx` JSON array.
///
/// With `sl=auto`, each entry is `[translated_text, detected_source]`.
/// With an explicit `sl`, each entry is `translated_text`.
fn parse_batch_response(
    body: &str,
    expected: usize,
) -> Result<(Vec<String>, Option<String>), RemoteError> {
    let value: Value = serde_json::from_str(body).map_err(|error| {
        RemoteError::new(
            RemoteErrorKind::Protocol,
            format!("Google Translate returned invalid JSON: {error}"),
        )
    })?;

    let root = value.as_array().ok_or_else(|| {
        RemoteError::new(
            RemoteErrorKind::Protocol,
            "Google Translate response was not a JSON array",
        )
    })?;

    if root.len() != expected {
        return Err(RemoteError::new(
            RemoteErrorKind::Protocol,
            format!(
                "Google Translate returned {} segments for {} inputs",
                root.len(),
                expected
            ),
        ));
    }

    let mut translations = Vec::with_capacity(expected);
    let mut detected: Option<String> = None;

    for entry in root {
        match entry {
            Value::String(text) => translations.push(text.clone()),
            Value::Array(pair) => {
                let text = pair.first().and_then(Value::as_str).ok_or_else(|| {
                    RemoteError::new(
                        RemoteErrorKind::Protocol,
                        "Google Translate batch item missed translated text",
                    )
                })?;
                translations.push(text.to_owned());
                if detected.is_none() {
                    detected = pair
                        .get(1)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
            }
            _ => {
                return Err(RemoteError::new(
                    RemoteErrorKind::Protocol,
                    "Google Translate returned an unexpected batch item",
                ));
            }
        }
    }

    Ok((translations, detected))
}

/// Splits `text` into chunks of at most `max_chars` Unicode scalar values,
/// preferring paragraph (`\n\n`), line (`\n`), sentence or space boundaries.
fn split_chunks(text: &str, max_chars: usize) -> Vec<&str> {
    if max_chars == 0 || text.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut remaining = text;

    while !remaining.is_empty() {
        let mut limit_byte = remaining.len();
        for (char_count, (byte_idx, _)) in remaining.char_indices().enumerate() {
            if char_count == max_chars {
                limit_byte = byte_idx;
                break;
            }
        }
        if limit_byte == remaining.len() {
            chunks.push(remaining);
            break;
        }

        let Some(window) = remaining.get(..limit_byte) else {
            chunks.push(remaining);
            break;
        };

        let min_preferred = limit_byte / 2;
        let split_at = find_boundary(window, "\n\n", min_preferred)
            .or_else(|| find_boundary(window, "\n", min_preferred))
            .or_else(|| find_boundary(window, "。", min_preferred))
            .or_else(|| find_boundary(window, ". ", min_preferred))
            .or_else(|| find_boundary(window, " ", min_preferred))
            .unwrap_or(limit_byte);

        let Some(head) = remaining.get(..split_at) else {
            chunks.push(remaining);
            break;
        };
        let Some(tail) = remaining.get(split_at..) else {
            chunks.push(remaining);
            break;
        };
        chunks.push(head);
        remaining = tail;
    }

    chunks
}

fn find_boundary(window: &str, needle: &str, min_byte: usize) -> Option<usize> {
    let idx = window.rfind(needle)?;
    let end = idx.saturating_add(needle.len());
    (end >= min_byte && end > 0).then_some(end)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    #[test]
    fn parses_auto_detected_batch_response() {
        let json = r#"[["你好世界","en"],["查看详情","en"]]"#;
        let (texts, detected) = parse_batch_response(json, 2).unwrap();
        assert_eq!(texts, vec!["你好世界", "查看详情"]);
        assert_eq!(detected.as_deref(), Some("en"));
    }

    #[test]
    fn parses_explicit_source_batch_response() {
        let json = r#"["你好世界","查看详情"]"#;
        let (texts, detected) = parse_batch_response(json, 2).unwrap();
        assert_eq!(texts, vec!["你好世界", "查看详情"]);
        assert_eq!(detected, None);
    }

    #[test]
    fn rejects_mismatched_batch_length() {
        let err = parse_batch_response(r#"[["你好","en"]]"#, 2).unwrap_err();
        assert_eq!(err.kind, RemoteErrorKind::Protocol);
    }

    #[test]
    fn splits_long_utf8_text_without_breaking_characters() {
        let para_a = "你好世界，这是一段测试文本。".repeat(4);
        let para_b = "第二段内容继续测试分块逻辑。".repeat(4);
        let full = format!("{para_a}\n\n{para_b}");
        let chunks = split_chunks(&full, 70);
        assert!(chunks.len() >= 2);
        assert_eq!(chunks.concat(), full);
        assert!(chunks.iter().all(|c| c.chars().count() <= 70));
    }

    #[test]
    fn translates_multiple_segments_in_one_batch_http_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // The head and the body may come in separate reads.
            let expected = "q=Hello%20world&q=View%20details";
            let mut raw = String::new();
            let mut buf = [0u8; 4096];
            while !raw.contains(expected) {
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0, "the request ended early: {raw}");
                raw.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            assert!(raw.starts_with("POST /translate_a/t?client=gtx&sl=auto&tl=zh%2DCN"));
            let body = r#"[["你好世界","en"],["查看详情","en"]]"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });

        let network = Network::new();
        let endpoint = format!("http://{addr}/translate_a/t");
        let result = translate_with_endpoint(
            &network,
            &endpoint,
            false,
            &TranslationRequest {
                provider: TranslationProvider::GoogleFree,
                source: None,
                target: "zh-CN".to_owned(),
                texts: vec![
                    "Hello world".to_owned(),
                    "   ".to_owned(),
                    "View details".to_owned(),
                ],
            },
        )
        .unwrap();

        server.join().unwrap();
        assert_eq!(result.provider, TranslationProvider::GoogleFree);
        assert_eq!(result.detected_source.as_deref(), Some("en"));
        assert_eq!(result.translations, vec!["你好世界", "   ", "查看详情"]);
    }

    #[test]
    fn maps_http_429_to_rate_limited() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _n = stream.read(&mut buf).unwrap();
            let response =
                "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            stream.write_all(response.as_bytes()).unwrap();
        });

        let network = Network::new();
        let endpoint = format!("http://{addr}/translate_a/t");
        let err = translate_with_endpoint(
            &network,
            &endpoint,
            false,
            &TranslationRequest {
                provider: TranslationProvider::GoogleFree,
                source: None,
                target: "zh-CN".to_owned(),
                texts: vec!["Hello".to_owned()],
            },
        )
        .unwrap_err();

        server.join().unwrap();
        assert_eq!(err.kind, RemoteErrorKind::RateLimited);
    }
}
