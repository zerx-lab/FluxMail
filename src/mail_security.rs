//! Content security, phishing/link inspection, HTML sandboxing and attachment
//! classification for the reading pane.
//!
//! Every piece of untrusted mail content passes through this module before it
//! reaches a native view or the WebView:
//! - Invisible/spoofing Unicode characters (bidi overrides, Unicode tags,
//!   hidden zero-width runs) are removed from displayed text and filenames.
//! - HTML bodies are wrapped in a strict CSP document (`script-src 'none'`,
//!   `default-src 'none'`, HTTPS-only remote images when explicitly allowed,
//!   `fluxmail-cid:` for inline MIME parts), with 1×1 / hidden tracking pixels
//!   stripped and counted.
//! - Links are intercepted by the reader bridge and inspected for phishing
//!   mismatches, cleartext HTTP, Punycode/IDN homographs, embedded userinfo
//!   and raw IP hosts before anything opens externally.
//! - Filenames are sanitized against path traversal and RTLO extension
//!   spoofing, and executable file types are flagged.

use std::collections::{HashMap, HashSet};

use fluxmail_proto::Attachment;
use nsh_core::prelude::Hsla;

/// The custom WebView URL scheme serving inline `cid:` MIME parts from the
/// store without exposing local files or encoding `data:` URIs.
pub(crate) const CID_SCHEME: &str = "fluxmail-cid";

/// Maximum bytes shown in the in-app plain-text / code attachment preview.
pub(crate) const MAX_TEXT_PREVIEW_BYTES: usize = 256 * 1024;

/// Theme colors passed into the sandboxed HTML shell so the message matches
/// the current light or dark appearance without hardcoded colors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ReaderTheme {
    pub background: Hsla,
    pub foreground: Hsla,
    pub muted_foreground: Hsla,
    pub border: Hsla,
    pub link: Hsla,
    pub quote_bg: Hsla,
    pub dark: bool,
}

/// The prepared HTML document ready for `web_view_html`, together with
/// security telemetry and the `cid:` lookup map for `fluxmail-cid://`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedHtml {
    pub document: String,
    /// Number of remote 0×0 / 1×1 tracking pixels stripped during preparation.
    pub trackers_blocked: u32,
    /// Number of CSS-hidden remote images (`display:none`, `visibility:hidden`,
    /// `opacity:0`) stripped during preparation because `<style>` blocks are
    /// removed and keeping them would only leak a request for an invisible image.
    pub hidden_images_blocked: u32,
    /// `part_id`s that were referenced by `cid:` in the HTML body.
    pub referenced_parts: HashSet<String>,
}

/// Category of a remote resource discovered statically in raw HTML.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockedResourceKind {
    /// Remote `<img>` with dimensions ≤ 1×1 px.
    TrackingPixel,
    /// Remote `<img>` hidden via inline CSS (`display:none`, `visibility:hidden`,
    /// `opacity:0`), e.g. dark-mode alternates or responsive fallbacks.
    HiddenRemoteImage,
    RemoteImage,
    RemoteBackground,
    RemoteStylesheet,
    CssResource,
}

impl BlockedResourceKind {
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::TrackingPixel => "mail.reader.inspector_kind_tracker",
            Self::HiddenRemoteImage => "mail.reader.inspector_kind_hidden_image",
            Self::RemoteImage => "mail.reader.inspector_kind_image",
            Self::RemoteBackground => "mail.reader.inspector_kind_background",
            Self::RemoteStylesheet => "mail.reader.inspector_kind_stylesheet",
            Self::CssResource => "mail.reader.inspector_kind_css",
        }
    }
}

/// Whether a remote resource will actually trigger a network request if the
/// user allows remote content ("Load once" / "Always allow").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteResourcePolicy {
    /// Permitted by the engine sanitizer and WebView CSP when remote content is
    /// allowed; the WebView will send an HTTPS request for this URL.
    LoadsWhenAllowed,
    /// Permanently stripped or blocked by the sanitizer or CSP (e.g. tracking
    /// pixels, CSS-hidden images, `<link>`/`<style>` resources, cleartext HTTP,
    /// or protocol-relative URLs); never triggers a network request even when
    /// remote content is allowed.
    AlwaysBlocked,
}

/// One remote resource discovered statically in raw HTML without making any
/// network request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlockedResource {
    pub kind: BlockedResourceKind,
    pub policy: RemoteResourcePolicy,
    pub url: String,
    pub host: Option<String>,
    pub snippet: String,
    pub reason: Option<String>,
}

impl BlockedResource {
    /// Ordering key for the inspector list: highest privacy/network risk first.
    /// 0: suspected tracking pixels, 1: resources that will send HTTPS requests
    /// when allowed, 2: CSS-hidden remote images (always stripped), 3: other
    /// permanently blocked resources (insecure HTTP, `<link>`/`<style>`, etc.).
    fn risk_rank(&self) -> u8 {
        match (self.kind, self.policy) {
            (BlockedResourceKind::TrackingPixel, _) => 0,
            (_, RemoteResourcePolicy::LoadsWhenAllowed) => 1,
            (BlockedResourceKind::HiddenRemoteImage, _) => 2,
            _ => 3,
        }
    }
}

/// Specific risk signals found on a link inside an email.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkWarning {
    PhishingMessage,
    DisplayMismatch,
    InsecureHttp,
    PunycodeHost,
    UserInfo,
    IpAddressHost,
}

impl LinkWarning {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::PhishingMessage => "mail.reader.link_reason_phishing",
            Self::DisplayMismatch => "mail.reader.link_reason_mismatch",
            Self::InsecureHttp => "mail.reader.link_reason_http",
            Self::PunycodeHost => "mail.reader.link_reason_punycode",
            Self::UserInfo => "mail.reader.link_reason_userinfo",
            Self::IpAddressHost => "mail.reader.link_reason_ip",
        }
    }
}

/// Decision for a clicked link in an email body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinkDecision {
    /// Open in the in-app composer (`mailto:`).
    Mailto(String),
    /// Safe `https://` link with no detected warnings.
    Open(String),
    /// Suspicious or cleartext `http://` link requiring user confirmation.
    Confirm {
        url: String,
        warnings: Vec<LinkWarning>,
    },
    /// Dangerous or unsupported scheme (`javascript:`, `file:`, `data:`, etc.).
    Blocked,
}

/// Messages posted by [`READER_BRIDGE_JS`] through `window.nsh.postMessage`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum BridgeMessage {
    Height(f32),
    Link { href: String, text: String },
    Hover(Option<String>),
}

/// Coarse visual category for an attachment card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttachmentKind {
    Pdf,
    Image,
    Video,
    Audio,
    Spreadsheet,
    Document,
    Archive,
    Email,
    Calendar,
    Text,
    Other,
}

/// Sanitized filename with whether spoofing characters were removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SafeFileName {
    pub name: String,
    pub spoofed: bool,
}

/// Host-injected script that runs in the WebView to:
/// 1. Measure document height and notify the native scroll container.
/// 2. Intercept every link click in the capture phase so the WebView never
///    navigates on its own.
/// 3. Report hovered link destinations for the floating URL preview bar.
pub(crate) const READER_BRIDGE_JS: &str = r#"(function () {
  if (window.__fluxmailBridge) return;
  window.__fluxmailBridge = true;
  function post(payload) {
    try {
      if (window.nsh && typeof window.nsh.postMessage === 'function') {
        window.nsh.postMessage(JSON.stringify(payload));
      }
    } catch (_) {}
  }
  var lastHeight = 0;
  var lastAvailWidth = 0;
  var fitting = false;
  function fitWidth() {
    if (fitting) return;
    var root = document.getElementById('fluxmail-root');
    if (!root) return;
    var avail = document.documentElement.clientWidth;
    if (!avail || avail <= 0) return;
    fitting = true;
    try {
      root.style.zoom = '';
      root.style.width = '';
      root.style.maxWidth = '';
      var natural = root.scrollWidth;
      if (natural > avail + 2) {
        var scale = Math.max(0.45, avail / natural);
        root.style.maxWidth = 'none';
        root.style.width = natural + 'px';
        root.style.zoom = String(scale);
      }
      lastAvailWidth = avail;
    } finally {
      fitting = false;
    }
  }
  function reportHeight() {
    var root = document.getElementById('fluxmail-root') || document.body;
    if (!root) return;
    var avail = document.documentElement.clientWidth;
    if (avail > 0 && Math.abs(avail - lastAvailWidth) >= 2) {
      fitWidth();
    }
    var rootH = root.getBoundingClientRect ? root.getBoundingClientRect().height : root.scrollHeight;
    var h = Math.ceil(Math.max(rootH, document.documentElement.scrollHeight));
    if (h > 0 && Math.abs(h - lastHeight) >= 2) {
      lastHeight = h;
      post({ type: 'height', height: h });
    }
  }
  document.addEventListener('click', function (e) {
    var target = e.target;
    while (target && target.nodeType === 1 && target.tagName !== 'A') {
      target = target.parentElement;
    }
    if (target && target.tagName === 'A') {
      var href = target.getAttribute('href') || '';
      e.preventDefault();
      e.stopPropagation();
      if (href && !href.startsWith('#')) {
        post({ type: 'link', href: href, text: (target.textContent || '').trim() });
      }
    }
  }, true);
  var hovered = null;
  document.addEventListener('mouseover', function (e) {
    var target = e.target;
    while (target && target.nodeType === 1 && target.tagName !== 'A') {
      target = target.parentElement;
    }
    var href = target && target.tagName === 'A' ? (target.getAttribute('href') || '') : null;
    if (href && href.startsWith('#')) href = null;
    if (href !== hovered) {
      hovered = href;
      post({ type: 'hover', href: href });
    }
  }, true);
  document.addEventListener('mouseleave', function () {
    if (hovered !== null) {
      hovered = null;
      post({ type: 'hover', href: null });
    }
  }, true);
  if (typeof ResizeObserver !== 'undefined') {
    var ro = new ResizeObserver(reportHeight);
    ro.observe(document.documentElement);
    if (document.body) ro.observe(document.body);
  }
  function syncLayout() {
    fitWidth();
    reportHeight();
  }
  window.addEventListener('load', syncLayout);
  window.addEventListener('resize', syncLayout);
  Array.prototype.forEach.call(document.images || [], function (img) {
    img.addEventListener('load', syncLayout);
    img.addEventListener('error', syncLayout);
  });
  syncLayout();
  setTimeout(syncLayout, 120);
})();"#;

/// Parses a JSON payload emitted by [`READER_BRIDGE_JS`].
pub(crate) fn parse_bridge_message(raw: &str) -> Option<BridgeMessage> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let kind = value.get("type")?.as_str()?;
    match kind {
        "height" => {
            let height = value.get("height")?.as_f64()?;
            if height.is_finite() && height > 0.0 {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "clamped viewport pixel height fits safely in f32"
                )]
                let clamped = height.clamp(24.0, 200_000.0) as f32;
                Some(BridgeMessage::Height(clamped))
            } else {
                None
            }
        }
        "link" => {
            let href = value.get("href")?.as_str()?.to_owned();
            let text = value
                .get("text")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            Some(BridgeMessage::Link { href, text })
        }
        "hover" => {
            let href = value
                .get("href")
                .and_then(serde_json::Value::as_str)
                .and_then(link_destination);
            Some(BridgeMessage::Hover(href))
        }
        _ => None,
    }
}

/// Show the actual origin without credentials, tracking parameters or tokens.
/// Clicks still go through `inspect_link` with the original, unmodified href.
fn link_destination(href: &str) -> Option<String> {
    let url = url::Url::parse(href).ok()?;
    match url.scheme() {
        "http" | "https" => Some(url.origin().ascii_serialization()),
        "mailto" if !url.path().is_empty() => Some(format!("mailto:{}", url.path())),
        _ => None,
    }
}

/// Removes dangerous invisible/spoofing characters (Unicode tags, bidi
/// overrides, invisible preheader fillers) from plain text while preserving
/// readable text and normal newlines.
pub(crate) fn clean_invisible_text(input: &str) -> String {
    if !input.chars().any(is_stripped_invisible) {
        return input.to_owned();
    }
    input
        .chars()
        .filter(|&ch| !is_stripped_invisible(ch))
        .collect()
}

fn is_stripped_invisible(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{200B}'
            | '\u{200C}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'
            | '\u{2066}'..='\u{2069}'
            | '\u{3164}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Sanitizes an attachment filename for display and saving: strips path
/// separators, control characters and bidi spoofing controls.
pub(crate) fn sanitize_filename(raw: Option<&str>, fallback: &str) -> SafeFileName {
    let Some(raw) = raw else {
        return SafeFileName {
            name: fallback.to_owned(),
            spoofed: false,
        };
    };
    let mut spoofed = false;
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(
            ch,
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{E0000}'..='\u{E007F}'
        ) {
            spoofed = true;
            continue;
        }
        if ch.is_control() || is_stripped_invisible(ch) {
            continue;
        }
        if matches!(ch, '/' | '\\' | '\0') {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        SafeFileName {
            name: fallback.to_owned(),
            spoofed,
        }
    } else {
        SafeFileName {
            name: trimmed.to_owned(),
            spoofed,
        }
    }
}

/// Inspects a clicked link and returns whether to open directly, open in the
/// composer, block, or ask the user to confirm with concrete risk reasons.
pub(crate) fn inspect_link(href: &str, display_text: &str, is_phishing: bool) -> LinkDecision {
    let trimmed = href.trim_matches(|ch: char| ch.is_whitespace() || ch.is_control());
    if trimmed.is_empty() {
        return LinkDecision::Blocked;
    }
    if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "mailto:") {
        if rest.trim().is_empty() {
            return LinkDecision::Blocked;
        }
        return LinkDecision::Mailto(trimmed.to_owned());
    }
    let is_https = strip_prefix_ignore_ascii_case(trimmed, "https://").is_some();
    let is_http = strip_prefix_ignore_ascii_case(trimmed, "http://").is_some();
    if !is_https && !is_http {
        return LinkDecision::Blocked;
    }
    let Some(parts) = parse_http_authority(trimmed) else {
        return LinkDecision::Blocked;
    };
    let mut warnings = Vec::new();
    if is_phishing {
        warnings.push(LinkWarning::PhishingMessage);
    }
    if is_http {
        warnings.push(LinkWarning::InsecureHttp);
    }
    if parts.has_userinfo {
        warnings.push(LinkWarning::UserInfo);
    }
    if parts.host.split('.').any(|label| {
        label
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("xn--"))
    }) {
        warnings.push(LinkWarning::PunycodeHost);
    }
    if is_ip_host(&parts.host) {
        warnings.push(LinkWarning::IpAddressHost);
    }
    if let Some(claimed_host) = extract_claimed_host(display_text)
        && !hosts_align(&claimed_host, &parts.host)
    {
        warnings.push(LinkWarning::DisplayMismatch);
    }
    if warnings.is_empty() {
        LinkDecision::Open(trimmed.to_owned())
    } else {
        LinkDecision::Confirm {
            url: trimmed.to_owned(),
            warnings,
        }
    }
}

struct AuthorityParts {
    host: String,
    has_userinfo: bool,
}

fn parse_http_authority(url: &str) -> Option<AuthorityParts> {
    let after_scheme = strip_prefix_ignore_ascii_case(url, "https://")
        .or_else(|| strip_prefix_ignore_ascii_case(url, "http://"))?;
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if authority.is_empty() {
        return None;
    }
    let (has_userinfo, host_port) = match authority.rsplit_once('@') {
        Some((_, right)) => (true, right),
        None => (false, authority),
    };
    let host = if host_port.starts_with('[') {
        let end = host_port.find(']')?;
        host_port.get(1..end)?.to_ascii_lowercase()
    } else {
        host_port
            .split(':')
            .next()
            .unwrap_or_default()
            .trim_end_matches('.')
            .to_ascii_lowercase()
    };
    if host.is_empty() {
        return None;
    }
    Some(AuthorityParts { host, has_userinfo })
}

fn is_ip_host(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_ok()
}

/// If the link's visible text looks like a URL or bare domain (e.g.
/// `https://github.com/login` or `paypal.com`), returns its lowercased host.
fn extract_claimed_host(display_text: &str) -> Option<String> {
    let cleaned = clean_invisible_text(display_text);
    let text = cleaned.trim();
    if text.is_empty() || text.contains(char::is_whitespace) {
        return None;
    }
    if let Some(parts) = parse_http_authority(text) {
        return Some(parts.host);
    }
    // Bare domain-like text such as `github.com/org/repo` or `account.google.com`.
    let candidate = text.split(['/', '?', '#']).next().unwrap_or_default();
    let candidate = candidate.split(':').next().unwrap_or_default();
    if !candidate.contains('.') || candidate.contains('@') {
        return None;
    }
    let labels: Vec<&str> = candidate.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    let valid_labels = labels.iter().all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
    });
    let tld_alpha = labels
        .last()
        .is_some_and(|tld| tld.len() >= 2 && tld.chars().all(|ch| ch.is_ascii_alphabetic()));
    if valid_labels && tld_alpha {
        Some(candidate.to_ascii_lowercase())
    } else {
        None
    }
}

/// Two hosts align when they are equal or one is a subdomain of the other
/// (e.g., `github.com` and `www.github.com`).
fn hosts_align(claimed: &str, actual: &str) -> bool {
    claimed == actual
        || actual
            .strip_suffix(claimed)
            .is_some_and(|prefix| prefix.ends_with('.'))
        || claimed
            .strip_suffix(actual)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// Builds the full sandboxed HTML document from engine-sanitized `safe_html`.
pub(crate) fn build_safe_html_document(
    safe_html: &str,
    attachments: &[Attachment],
    persistent: bool,
    one_view: bool,
    colors: ReaderTheme,
) -> PreparedHtml {
    let cid_map: HashMap<String, String> = attachments
        .iter()
        .filter_map(|att| {
            let cid = att.content_id.as_deref()?;
            let normalized = normalize_cid(cid);
            (!normalized.is_empty()).then(|| (normalized, att.part.0.clone()))
        })
        .collect();

    let (processed_body, trackers_blocked, hidden_images_blocked, referenced_parts) =
        rewrite_html_images(safe_html, &cid_map);
    let processed_body = clean_invisible_text(&processed_body);
    let img_src = fluxmail_proto::reader_image_sources(persistent, one_view);
    let csp = format!(
        "default-src 'none'; img-src {img_src}; style-src 'unsafe-inline'; \
         font-src 'none'; connect-src 'none'; frame-src 'none'; object-src 'none'; \
         media-src 'none'; form-action 'none'; base-uri 'none'; script-src 'none';"
    );

    let bg = hsla_css(colors.background);
    let fg = hsla_css(colors.foreground);
    let muted = hsla_css(colors.muted_foreground);
    let border = hsla_css(colors.border);
    let link = hsla_css(colors.link);
    let quote_bg = hsla_css(colors.quote_bg);
    let scheme = if colors.dark { "dark" } else { "light" };
    let blocked = fluxmail_proto::BLOCKED_IMAGE_SRC;

    let document = format!(
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="{csp}">
<style>
:root {{
  color-scheme: {scheme};
}}
html, body {{
  margin: 0;
  padding: 0;
  background: {bg};
  color: {fg};
  font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "Segoe UI", Roboto, "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei", sans-serif;
  font-size: 14.5px;
  line-height: 1.65;
  -webkit-font-smoothing: antialiased;
  overflow-wrap: break-word;
}}
#fluxmail-root {{
  padding: 0;
  max-width: 100%;
  overflow-x: auto;
}}
a {{
  color: {link};
  text-decoration: underline;
  text-underline-offset: 2px;
  cursor: pointer;
}}
img {{
  max-width: 100%;
}}
/* A blocked image is one transparent pixel stretched to the size its message
   gave it. Given a height, it keeps that box, which the layout may count on.
   Given none, it would be as tall as it is wide, a hole in the message: it
   takes no room instead. Every other image scales with its width. */
img:not([src="{blocked}"]) {{
  height: auto;
}}
img[src="{blocked}"]:not([height]) {{
  display: none;
}}
table {{
  max-width: 100%;
}}
blockquote {{
  margin: 12px 0;
  padding: 8px 14px;
  border-left: 3px solid {border};
  background: {quote_bg};
  border-radius: 0 6px 6px 0;
  color: {muted};
}}
pre, code {{
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 13px;
}}
pre {{
  padding: 12px 14px;
  border-radius: 8px;
  background: {quote_bg};
  overflow-x: auto;
}}
hr {{
  border: none;
  border-top: 1px solid {border};
  margin: 16px 0;
}}
</style>
</head>
<body>
<div id="fluxmail-root">{processed_body}</div>
</body>
</html>"#
    );

    PreparedHtml {
        document,
        trackers_blocked,
        hidden_images_blocked,
        referenced_parts,
    }
}

/// Scans `<img>` tags in sanitized HTML:
/// - Strips remote 0×0 / 1×1 tracking pixels and CSS-hidden remote images
///   (`display:none`, `visibility:hidden`, `opacity:0`) so even when remote
///   HTTPS is allowed they never trigger invisible network requests.
/// - Never strips local `cid:` or `data:` images (e.g. inline spacer GIFs or
///   sanitizer placeholders).
/// - Rewrites `cid:` sources to `fluxmail-cid://part/<encoded_part_id>` and
///   records which attachment parts are inline-referenced.
fn rewrite_html_images(
    html: &str,
    cid_map: &HashMap<String, String>,
) -> (String, u32, u32, HashSet<String>) {
    let mut out = String::with_capacity(html.len());
    let mut trackers = 0u32;
    let mut hidden_images = 0u32;
    let mut referenced = HashSet::new();
    let mut rest = html;

    while let Some(pos) = find_img_tag_start(rest) {
        if let Some(before) = rest.get(..pos) {
            out.push_str(before);
        }
        let from_img = rest.get(pos..).unwrap_or_default();
        let Some(end_rel) = from_img.find('>') else {
            out.push_str(from_img);
            return (out, trackers, hidden_images, referenced);
        };
        let tag = from_img.get(..=end_rel).unwrap_or_default();
        match classify_suppressed_remote_img(tag) {
            Some(SuppressedImg::TrackingPixel(_)) => {
                trackers = trackers.saturating_add(1);
            }
            Some(SuppressedImg::HiddenRemoteImage(_)) => {
                hidden_images = hidden_images.saturating_add(1);
            }
            None => {
                let rewritten = rewrite_cid_in_img_tag(tag, cid_map, &mut referenced);
                out.push_str(&rewritten);
            }
        }
        rest = from_img.get(end_rel + 1..).unwrap_or_default();
    }
    out.push_str(rest);
    (out, trackers, hidden_images, referenced)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SuppressedImg {
    TrackingPixel(String),
    HiddenRemoteImage(String),
}

fn find_img_tag_start(haystack: &str) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let mut idx = 0;
    while idx + 4 <= bytes.len() {
        if bytes.get(idx) == Some(&b'<')
            && bytes
                .get(idx + 1)
                .is_some_and(|b| b.eq_ignore_ascii_case(&b'i'))
            && bytes
                .get(idx + 2)
                .is_some_and(|b| b.eq_ignore_ascii_case(&b'm'))
            && bytes
                .get(idx + 3)
                .is_some_and(|b| b.eq_ignore_ascii_case(&b'g'))
            && bytes
                .get(idx + 4)
                .is_none_or(|b| b.is_ascii_whitespace() || *b == b'/' || *b == b'>')
        {
            return Some(idx);
        }
        idx += 1;
    }
    None
}

/// Classifies a remote `<img>` tag that must be stripped even when remote HTTPS
/// content is allowed. Returns `None` for local (`cid:`, `data:`) or visible
/// non-pixel remote images.
fn classify_suppressed_remote_img(tag: &str) -> Option<SuppressedImg> {
    let src = extract_attr_value_preserve_case(tag, "src")?;
    if !is_remote_resource_url(src.trim()) {
        return None;
    }
    classify_suppressed_img_features(tag)
}

fn classify_suppressed_img_features(tag: &str) -> Option<SuppressedImg> {
    let lower = tag.to_ascii_lowercase();
    let mut width = extract_attr_value(&lower, "width").and_then(|v| parse_px_dim(&v));
    let mut height = extract_attr_value(&lower, "height").and_then(|v| parse_px_dim(&v));
    let mut hidden_reason: Option<&'static str> = None;

    if let Some(style) = extract_attr_value(&lower, "style") {
        for (prop, val) in parse_css_declarations(&style) {
            match prop {
                "width" => {
                    if let Some(px_val) = parse_px_dim(val) {
                        width = Some(px_val);
                    }
                }
                "height" => {
                    if let Some(px_val) = parse_px_dim(val) {
                        height = Some(px_val);
                    }
                }
                "display" if val == "none" && hidden_reason.is_none() => {
                    hidden_reason = Some("display:none");
                }
                "visibility"
                    if (val == "hidden" || val == "collapse") && hidden_reason.is_none() =>
                {
                    hidden_reason = Some("visibility:hidden");
                }
                "opacity" if is_zero_opacity(val) && hidden_reason.is_none() => {
                    hidden_reason = Some("opacity:0");
                }
                _ => {}
            }
        }
    }

    if let (Some(w), Some(h)) = (width, height)
        && w <= 1
        && h <= 1
    {
        return Some(SuppressedImg::TrackingPixel(format!("{w}×{h} px")));
    }
    hidden_reason.map(|reason| SuppressedImg::HiddenRemoteImage(reason.to_owned()))
}

/// Splits an inline `style` attribute into `(property, value)` pairs, ignoring
/// semicolons inside quotes or parentheses and stripping `!important`.
fn parse_css_declarations(style: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0u32;
    let mut quote: Option<char> = None;
    for (at, ch) in style.char_indices() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(ch),
            (None, '(') => depth = depth.saturating_add(1),
            (None, ')') => depth = depth.saturating_sub(1),
            (None, ';') if depth == 0 => {
                if let Some(decl) = style.get(start..at).and_then(parse_css_declaration) {
                    out.push(decl);
                }
                start = at.saturating_add(1);
            }
            _ => {}
        }
    }
    if let Some(decl) = style.get(start..).and_then(parse_css_declaration) {
        out.push(decl);
    }
    out
}

fn parse_css_declaration(piece: &str) -> Option<(&str, &str)> {
    let (name, raw_val) = piece.trim().split_once(':')?;
    let prop = name.trim();
    let val = strip_css_important(raw_val.trim());
    (!prop.is_empty() && !val.is_empty()).then_some((prop, val))
}

fn strip_css_important(val: &str) -> &str {
    let trimmed = val.trim();
    let Some(pos) = trimmed.rfind('!') else {
        return trimmed;
    };
    let after = trimmed.get(pos + 1..).unwrap_or_default().trim();
    if after.eq_ignore_ascii_case("important") {
        trimmed.get(..pos).unwrap_or_default().trim_end()
    } else {
        trimmed
    }
}

fn is_zero_opacity(val: &str) -> bool {
    let cleaned = val.trim().trim_end_matches('%').trim();
    cleaned
        .parse::<f32>()
        .is_ok_and(|n| n.is_finite() && n <= 0.0)
}

fn parse_px_dim(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let numeric = trimmed.strip_suffix("px").unwrap_or(trimmed).trim();
    if let Ok(int_val) = numeric.parse::<u32>() {
        return Some(int_val);
    }
    let float_val = numeric.parse::<f32>().ok()?;
    if !float_val.is_finite() || float_val < 0.0 || float_val > 100_000.0 {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "float_val is finite and bounded in 0.0..=100_000.0"
    )]
    Some(float_val.ceil() as u32)
}
fn extract_attr_value(lower_tag: &str, name: &str) -> Option<String> {
    let mut rest = lower_tag;
    while let Some(pos) = rest.find(name) {
        let prev_ok = pos == 0
            || rest
                .as_bytes()
                .get(pos - 1)
                .is_some_and(|b| b.is_ascii_whitespace());
        let after = rest.get(pos + name.len()..).unwrap_or_default();
        if prev_ok {
            let after_ws = after.trim_start();
            if let Some(after_eq) = after_ws.strip_prefix('=') {
                let val_start = after_eq.trim_start();
                if let Some(quote) = val_start.chars().next().filter(|&c| c == '"' || c == '\'') {
                    let inner = val_start.get(1..).unwrap_or_default();
                    let end = inner.find(quote).unwrap_or(inner.len());
                    return inner.get(..end).map(ToOwned::to_owned);
                }
                let end = val_start
                    .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
                    .unwrap_or(val_start.len());
                return val_start.get(..end).map(ToOwned::to_owned);
            }
        }
        rest = after;
    }
    None
}

fn rewrite_cid_in_img_tag(
    tag: &str,
    cid_map: &HashMap<String, String>,
    referenced: &mut HashSet<String>,
) -> String {
    let lower = tag.to_ascii_lowercase();
    let Some(src_pos) = find_attr_in_lower(&lower, "src") else {
        return tag.to_owned();
    };
    let after_name = tag.get(src_pos + 3..).unwrap_or_default();
    let eq_offset = after_name.find('=');
    let Some(eq_offset) = eq_offset else {
        return tag.to_owned();
    };
    let after_eq = after_name.get(eq_offset + 1..).unwrap_or_default();
    let ws_len = after_eq.len() - after_eq.trim_start().len();
    let val_start = after_eq.get(ws_len..).unwrap_or_default();
    let (quote_len, value, end_len) = match val_start.chars().next() {
        Some(q @ ('"' | '\'')) => {
            let inner = val_start.get(1..).unwrap_or_default();
            let Some(end) = inner.find(q) else {
                return tag.to_owned();
            };
            (1usize, inner.get(..end).unwrap_or_default(), end + 1)
        }
        _ => {
            let end = val_start
                .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
                .unwrap_or(val_start.len());
            (0usize, val_start.get(..end).unwrap_or_default(), end)
        }
    };
    let Some(cid_raw) = strip_prefix_ignore_ascii_case(value.trim(), "cid:") else {
        return tag.to_owned();
    };
    let cid_key = normalize_cid(cid_raw);
    let Some(part_id) = cid_map.get(&cid_key) else {
        return tag.to_owned();
    };
    referenced.insert(part_id.clone());
    let encoded_part = encode_url_segment(part_id);
    let replacement = format!("{CID_SCHEME}://part/{encoded_part}");
    let val_abs_start = src_pos + 3 + eq_offset + 1 + ws_len + quote_len;
    let val_abs_end = src_pos + 3 + eq_offset + 1 + ws_len + quote_len + end_len - quote_len;
    let mut rebuilt = String::with_capacity(tag.len() + replacement.len());
    if let Some(prefix) = tag.get(..val_abs_start) {
        rebuilt.push_str(prefix);
    }
    rebuilt.push_str(&replacement);
    if let Some(suffix) = tag.get(val_abs_end..) {
        rebuilt.push_str(suffix);
    }
    rebuilt
}

fn find_attr_in_lower(lower_tag: &str, name: &str) -> Option<usize> {
    let mut offset = 0;
    while let Some(rel) = lower_tag.get(offset..)?.find(name) {
        let abs = offset + rel;
        let prev_ok = abs == 0
            || lower_tag
                .as_bytes()
                .get(abs - 1)
                .is_some_and(|b| b.is_ascii_whitespace());
        let next_ok = lower_tag
            .as_bytes()
            .get(abs + name.len())
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'=');
        if prev_ok && next_ok {
            return Some(abs);
        }
        offset = abs + name.len();
    }
    None
}

const MAX_SNIPPET_CHARS: usize = 320;

/// Statically scans raw HTML for remote resources and hidden tracking pixels
/// that FluxMail blocks or strips. Runs completely offline on plain text so
/// inspecting it never leaks IP addresses, read status, or DNS queries.
pub(crate) fn inspect_blocked_content(raw_html: &str) -> Vec<BlockedResource> {
    let mut items = Vec::new();
    let mut rest = raw_html;

    while let Some(lt) = rest.find('<') {
        let after_lt = rest.get(lt + 1..).unwrap_or_default();
        if after_lt.starts_with("!--") {
            if let Some(end_comment) = after_lt.find("-->") {
                rest = after_lt.get(end_comment + 3..).unwrap_or_default();
                continue;
            }
            break;
        }
        let Some(gt) = after_lt.find('>') else {
            break;
        };
        let tag = rest.get(lt..=lt + 1 + gt).unwrap_or_default();
        let inner = after_lt.get(..gt).unwrap_or_default().trim();
        let tag_name = inner
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();

        if tag_name == "style" {
            let after_open = after_lt.get(gt + 1..).unwrap_or_default();
            if let Some(close_pos) = find_ascii_case_insensitive(after_open, "</style") {
                let css = after_open.get(..close_pos).unwrap_or_default();
                collect_css_remote_resources(css, &mut items);
                let after_close = after_open.get(close_pos..).unwrap_or_default();
                if let Some(close_gt) = after_close.find('>') {
                    rest = after_close.get(close_gt + 1..).unwrap_or_default();
                    continue;
                }
                break;
            }
        } else if tag_name == "img" {
            if let Some(src) = extract_attr_value_preserve_case(tag, "src") {
                let src_trimmed = src.trim();
                if is_remote_resource_url(src_trimmed) {
                    let insecure_reason = insecure_remote_reason(src_trimmed);
                    match classify_suppressed_img_features(tag) {
                        Some(SuppressedImg::TrackingPixel(reason)) => {
                            items.push(BlockedResource {
                                kind: BlockedResourceKind::TrackingPixel,
                                policy: RemoteResourcePolicy::AlwaysBlocked,
                                url: src_trimmed.to_owned(),
                                host: extract_remote_host(src_trimmed),
                                snippet: truncate_snippet(tag),
                                reason: Some(combine_reason(&reason, insecure_reason)),
                            });
                        }
                        Some(SuppressedImg::HiddenRemoteImage(reason)) => {
                            items.push(BlockedResource {
                                kind: BlockedResourceKind::HiddenRemoteImage,
                                policy: RemoteResourcePolicy::AlwaysBlocked,
                                url: src_trimmed.to_owned(),
                                host: extract_remote_host(src_trimmed),
                                snippet: truncate_snippet(tag),
                                reason: Some(combine_reason(&reason, insecure_reason)),
                            });
                        }
                        None => {
                            let policy = if is_https_resource_url(src_trimmed) {
                                RemoteResourcePolicy::LoadsWhenAllowed
                            } else {
                                RemoteResourcePolicy::AlwaysBlocked
                            };
                            items.push(BlockedResource {
                                kind: BlockedResourceKind::RemoteImage,
                                policy,
                                url: src_trimmed.to_owned(),
                                host: extract_remote_host(src_trimmed),
                                snippet: truncate_snippet(tag),
                                reason: insecure_reason.map(ToOwned::to_owned),
                            });
                        }
                    }
                }
            }
        } else if tag_name == "link" {
            let lower = tag.to_ascii_lowercase();
            let rel = extract_attr_value(&lower, "rel").unwrap_or_default();
            let is_resource_link = rel.contains("stylesheet")
                || rel.contains("preload")
                || rel.contains("icon")
                || rel.contains("preconnect")
                || rel.contains("dns-prefetch");
            if is_resource_link && let Some(href) = extract_attr_value_preserve_case(tag, "href") {
                let href_trimmed = href.trim();
                if is_remote_resource_url(href_trimmed) {
                    items.push(BlockedResource {
                        kind: BlockedResourceKind::RemoteStylesheet,
                        policy: RemoteResourcePolicy::AlwaysBlocked,
                        url: href_trimmed.to_owned(),
                        host: extract_remote_host(href_trimmed),
                        snippet: truncate_snippet(tag),
                        reason: insecure_remote_reason(href_trimmed).map(ToOwned::to_owned),
                    });
                }
            }
        }

        if !tag_name.is_empty() && !tag_name.starts_with('/') {
            if let Some(bg) = extract_attr_value_preserve_case(tag, "background") {
                let bg_trimmed = bg.trim();
                if is_remote_resource_url(bg_trimmed) {
                    // Engine sanitizer only allows `background` on table cells/rows/tables
                    // and only loads HTTPS URLs when remote content is allowed.
                    let kept_tag = matches!(tag_name.as_str(), "table" | "tr" | "td" | "th");
                    let policy = if kept_tag && is_https_resource_url(bg_trimmed) {
                        RemoteResourcePolicy::LoadsWhenAllowed
                    } else {
                        RemoteResourcePolicy::AlwaysBlocked
                    };
                    items.push(BlockedResource {
                        kind: BlockedResourceKind::RemoteBackground,
                        policy,
                        url: bg_trimmed.to_owned(),
                        host: extract_remote_host(bg_trimmed),
                        snippet: truncate_snippet(tag),
                        reason: insecure_remote_reason(bg_trimmed).map(ToOwned::to_owned),
                    });
                }
            }
            if let Some(style_val) = extract_attr_value_preserve_case(tag, "style") {
                collect_inline_style_urls(&style_val, &mut items);
            }
        }

        rest = after_lt.get(gt + 1..).unwrap_or_default();
    }
    items.sort_by_key(BlockedResource::risk_rank);
    items
}

/// Truncates raw HTML source for safe plain-text inspection at
/// [`MAX_TEXT_PREVIEW_BYTES`], returning the display string and an optional
/// formatted byte-limit notice.
pub(crate) fn truncate_source_preview(raw_html: &str) -> (String, Option<String>) {
    if raw_html.len() <= MAX_TEXT_PREVIEW_BYTES {
        return (raw_html.to_owned(), None);
    }
    let mut end = MAX_TEXT_PREVIEW_BYTES;
    while end > 0 && !raw_html.is_char_boundary(end) {
        end -= 1;
    }
    let slice = raw_html.get(..end).unwrap_or_default().to_owned();
    let limit = format_file_size(u64::try_from(MAX_TEXT_PREVIEW_BYTES).unwrap_or(u64::MAX));
    (slice, Some(limit))
}

/// Counts remote 0×0 / 1×1 tracking pixels in raw HTML without parsing CSS or
/// allocating resource entries.
pub(crate) fn count_raw_tracking_pixels(raw_html: &str) -> u32 {
    let mut count = 0u32;
    let mut rest = raw_html;
    while let Some(pos) = find_img_tag_start(rest) {
        let from_img = rest.get(pos..).unwrap_or_default();
        let Some(end_rel) = from_img.find('>') else {
            break;
        };
        let tag = from_img.get(..=end_rel).unwrap_or_default();
        if matches!(
            classify_suppressed_remote_img(tag),
            Some(SuppressedImg::TrackingPixel(_))
        ) {
            count = count.saturating_add(1);
        }
        rest = from_img.get(end_rel + 1..).unwrap_or_default();
    }
    count
}

fn extract_attr_value_preserve_case(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let pos = find_attr_in_lower(&lower, name)?;
    let after_name = tag.get(pos + name.len()..)?;
    let after_ws = after_name.trim_start();
    let after_eq = after_ws.strip_prefix('=')?;
    let val_start = after_eq.trim_start();
    if let Some(quote) = val_start.chars().next().filter(|&c| c == '"' || c == '\'') {
        let inner = val_start.get(1..)?;
        let end = inner.find(quote).unwrap_or(inner.len());
        return inner.get(..end).map(ToOwned::to_owned);
    }
    let end = val_start
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(val_start.len());
    val_start.get(..end).map(ToOwned::to_owned)
}

fn is_https_resource_url(url: &str) -> bool {
    strip_prefix_ignore_ascii_case(url.trim(), "https://").is_some()
}

fn is_remote_resource_url(url: &str) -> bool {
    let trimmed = url.trim();
    strip_prefix_ignore_ascii_case(trimmed, "https://").is_some()
        || strip_prefix_ignore_ascii_case(trimmed, "http://").is_some()
        || trimmed.starts_with("//")
}

fn insecure_remote_reason(url: &str) -> Option<&'static str> {
    let trimmed = url.trim();
    if strip_prefix_ignore_ascii_case(trimmed, "http://").is_some() {
        Some("HTTP")
    } else if trimmed.starts_with("//") {
        Some("//")
    } else {
        None
    }
}

fn combine_reason(base: &str, extra: Option<&str>) -> String {
    match extra {
        Some(e) => format!("{base} · {e}"),
        None => base.to_owned(),
    }
}

fn extract_remote_host(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.starts_with("//") {
        let with_scheme = format!("https:{trimmed}");
        parse_http_authority(&with_scheme).map(|a| a.host)
    } else {
        parse_http_authority(trimmed).map(|a| a.host)
    }
}

fn truncate_snippet(raw: &str) -> String {
    let compact = raw.trim();
    if compact.chars().count() <= MAX_SNIPPET_CHARS {
        return compact.to_owned();
    }
    let mut out: String = compact.chars().take(MAX_SNIPPET_CHARS).collect();
    out.push('…');
    out
}

fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    haystack.to_ascii_lowercase().find(needle_lower)
}

const INLINE_STYLE_URL_PROPS: &[&str] = &["background", "background-image", "list-style"];
const DISALLOWED_CSS_FUNCTIONS: &[&str] = &[
    "image-set(",
    "-webkit-image-set(",
    "image(",
    "src(",
    "cross-fade(",
    "element(",
    "paint(",
    "expression(",
];

fn collect_inline_style_urls(style_val: &str, items: &mut Vec<BlockedResource>) {
    for (raw_prop, raw_val) in parse_css_declarations(style_val) {
        let prop_lower = raw_prop.to_ascii_lowercase();
        let val_lower = raw_val.to_ascii_lowercase();
        let prop_allowed = INLINE_STYLE_URL_PROPS.contains(&prop_lower.as_str());
        let decl_blocked_by_sanitizer = raw_val.contains('\\')
            || val_lower.contains("javascript:")
            || DISALLOWED_CSS_FUNCTIONS
                .iter()
                .any(|f| val_lower.contains(f));

        let mut offset = 0usize;
        while let Some(rel) = val_lower.get(offset..).and_then(|s| s.find("url(")) {
            let abs = offset + rel;
            let after = raw_val.get(abs + 4..).unwrap_or_default();
            let Some(close) = after.find(')') else {
                break;
            };
            let raw_inner = after.get(..close).unwrap_or_default().trim();
            let url = raw_inner.trim_matches(|c| c == '"' || c == '\'').trim();
            if is_remote_resource_url(url) {
                let snippet = raw_val.get(abs..=abs + 4 + close).unwrap_or(url);
                let policy =
                    if prop_allowed && !decl_blocked_by_sanitizer && is_https_resource_url(url) {
                        RemoteResourcePolicy::LoadsWhenAllowed
                    } else {
                        RemoteResourcePolicy::AlwaysBlocked
                    };
                items.push(BlockedResource {
                    kind: BlockedResourceKind::CssResource,
                    policy,
                    url: url.to_owned(),
                    host: extract_remote_host(url),
                    snippet: truncate_snippet(&format!("style=\"…{snippet}…\"")),
                    reason: insecure_remote_reason(url).map(ToOwned::to_owned),
                });
            }
            offset = abs + 4 + close + 1;
        }
    }
}

fn collect_css_remote_resources(css: &str, items: &mut Vec<BlockedResource>) {
    let lower = css.to_ascii_lowercase();
    let mut offset = 0usize;
    while let Some(rel) = lower.get(offset..).and_then(|s| s.find("@import")) {
        let abs = offset + rel;
        let after = css.get(abs..).unwrap_or_default();
        let end = after.find([';', '\n']).unwrap_or(after.len());
        let rule = after.get(..end).unwrap_or_default().trim();
        if let Some(url) = extract_css_import_url(rule)
            && is_remote_resource_url(&url)
        {
            let reason = insecure_remote_reason(&url)
                .map(|r| format!("<style> · {r}"))
                .or_else(|| Some("<style>".to_owned()));
            items.push(BlockedResource {
                kind: BlockedResourceKind::RemoteStylesheet,
                policy: RemoteResourcePolicy::AlwaysBlocked,
                host: extract_remote_host(&url),
                reason,
                url,
                snippet: truncate_snippet(rule),
            });
        }
        offset = abs + end.max(7);
    }

    let mut url_offset = 0usize;
    while let Some(rel) = lower.get(url_offset..).and_then(|s| s.find("url(")) {
        let abs = url_offset + rel;
        let after = css.get(abs + 4..).unwrap_or_default();
        let Some(close) = after.find(')') else {
            break;
        };
        let raw_inner = after.get(..close).unwrap_or_default().trim();
        let url = raw_inner.trim_matches(|c| c == '"' || c == '\'').trim();
        if is_remote_resource_url(url)
            && !items.iter().any(|existing| {
                existing.kind == BlockedResourceKind::RemoteStylesheet && existing.url == url
            })
        {
            let snippet = css.get(abs..=abs + 4 + close).unwrap_or(url);
            let reason = insecure_remote_reason(url)
                .map(|r| format!("<style> · {r}"))
                .or_else(|| Some("<style>".to_owned()));
            items.push(BlockedResource {
                kind: BlockedResourceKind::CssResource,
                policy: RemoteResourcePolicy::AlwaysBlocked,
                url: url.to_owned(),
                host: extract_remote_host(url),
                snippet: truncate_snippet(snippet),
                reason,
            });
        }
        url_offset = abs + 4 + close + 1;
    }
}

fn extract_css_import_url(rule: &str) -> Option<String> {
    let lower = rule.to_ascii_lowercase();
    if let Some(pos) = lower.find("url(") {
        let after = rule.get(pos + 4..)?;
        let close = after.find(')')?;
        let inner = after.get(..close)?.trim();
        return Some(
            inner
                .trim_matches(|c| c == '"' || c == '\'')
                .trim()
                .to_owned(),
        );
    }
    let after_kw = rule.get(7..)?.trim_start();
    let quote = after_kw.chars().next().filter(|&c| c == '"' || c == '\'')?;
    let inner = after_kw.get(1..)?;
    let end = inner.find(quote)?;
    Some(inner.get(..end)?.trim().to_owned())
}

/// Decodes a `fluxmail-cid://part/<encoded>` URL back to its MIME `PartId`.
pub(crate) fn decode_cid_request_part(url: &str) -> Option<String> {
    let prefix = format!("{CID_SCHEME}://part/");
    let rest = strip_prefix_ignore_ascii_case(url, &prefix)?;
    let segment = rest.split(['?', '#']).next().unwrap_or(rest);
    if segment.is_empty() {
        return None;
    }
    Some(decode_url_segment(segment))
}

fn normalize_cid(cid: &str) -> String {
    cid.trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim()
        .to_ascii_lowercase()
}

fn encode_url_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(hex_nibble(byte >> 4));
            out.push(hex_nibble(byte & 0x0F));
        }
    }
    out
}

fn decode_url_segment(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes.get(idx) == Some(&b'%')
            && let (Some(&hi), Some(&lo)) = (bytes.get(idx + 1), bytes.get(idx + 2))
            && let (Some(h), Some(l)) = (from_hex(hi), from_hex(lo))
        {
            out.push((h << 4) | l);
            idx += 3;
            continue;
        }
        if let Some(&b) = bytes.get(idx) {
            out.push(b);
        }
        idx += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(n: u8) -> char {
    match n {
        0..=9 => char::from(b'0' + n),
        10..=15 => char::from(b'A' + (n - 10)),
        _ => '0',
    }
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn strip_prefix_ignore_ascii_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    input
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        .then(|| input.get(prefix.len()..))
        .flatten()
}

fn hsla_css(color: Hsla) -> String {
    let h = (color.h * 360.0).clamp(0.0, 360.0);
    let s = (color.s * 100.0).clamp(0.0, 100.0);
    let l = (color.l * 100.0).clamp(0.0, 100.0);
    let a = color.a.clamp(0.0, 1.0);
    format!("hsla({h:.1}, {s:.1}%, {l:.1}%, {a:.3})")
}

/// Which attachments to show in the attachment strip: every non-inline file,
/// plus any inline part that was not embedded via `cid:` in the rendered HTML.
pub(crate) fn visible_attachments<'a>(
    attachments: &'a [Attachment],
    referenced_parts: &HashSet<String>,
    plain_mode: bool,
) -> Vec<&'a Attachment> {
    attachments
        .iter()
        .filter(|att| !att.inline || plain_mode || !referenced_parts.contains(&att.part.0))
        .collect()
}

/// Categorizes an attachment by MIME type and filename extension.
pub(crate) fn attachment_kind(attachment: &Attachment) -> AttachmentKind {
    if let Some(ext) = extension(attachment.name.as_deref()) {
        let by_ext = match ext.as_str() {
            "pdf" => Some(AttachmentKind::Pdf),
            "ofd" | "docx" | "docm" | "odt" | "pptx" | "pptm" | "epub" => {
                Some(AttachmentKind::Document)
            }
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "heic" | "heif" | "avif"
            | "tif" | "tiff" | "ico" => Some(AttachmentKind::Image),
            "mp4" | "m4v" | "mov" | "webm" | "mkv" | "avi" => Some(AttachmentKind::Video),
            "mp3" | "m4a" | "aac" | "wav" | "ogg" | "flac" | "opus" => Some(AttachmentKind::Audio),
            "csv" | "tsv" | "xlsx" | "xlsm" | "ods" => Some(AttachmentKind::Spreadsheet),
            "zip" | "tar" | "gz" | "tgz" | "7z" | "rar" | "bz2" | "xz" => {
                Some(AttachmentKind::Archive)
            }
            "eml" => Some(AttachmentKind::Email),
            "ics" => Some(AttachmentKind::Calendar),
            "txt" | "md" | "markdown" | "json" | "xml" | "yaml" | "yml" | "toml" | "rs" | "py"
            | "js" | "ts" | "tsx" | "jsx" | "go" | "java" | "swift" | "c" | "cpp" | "diff"
            | "patch" | "log" | "html" | "htm" | "vcf" => Some(AttachmentKind::Text),
            _ => None,
        };
        if let Some(kind) = by_ext {
            return kind;
        }
    }
    let mime = attachment.mime_type.to_ascii_lowercase();
    if mime == "application/pdf" {
        return AttachmentKind::Pdf;
    }
    if mime == "application/ofd" {
        return AttachmentKind::Document;
    }
    if mime.starts_with("image/") {
        return AttachmentKind::Image;
    }
    if mime.starts_with("video/") {
        return AttachmentKind::Video;
    }
    if mime.starts_with("audio/") {
        return AttachmentKind::Audio;
    }
    if mime == "message/rfc822" {
        return AttachmentKind::Email;
    }
    if matches!(mime.as_str(), "text/calendar" | "application/ics") {
        return AttachmentKind::Calendar;
    }
    if matches!(
        mime.as_str(),
        "text/csv"
            | "text/tab-separated-values"
            | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            | "application/vnd.ms-excel.sheet.macroenabled.12"
            | "application/vnd.oasis.opendocument.spreadsheet"
    ) {
        return AttachmentKind::Spreadsheet;
    }
    if matches!(
        mime.as_str(),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            | "application/vnd.ms-word.document.macroenabled.12"
            | "application/vnd.oasis.opendocument.text"
            | "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            | "application/epub+zip"
    ) {
        return AttachmentKind::Document;
    }
    if matches!(
        mime.as_str(),
        "application/zip"
            | "application/x-zip-compressed"
            | "application/gzip"
            | "application/x-tar"
            | "application/x-7z-compressed"
            | "application/vnd.rar"
            | "application/x-rar-compressed"
    ) {
        return AttachmentKind::Archive;
    }
    if mime.starts_with("text/")
        || matches!(
            mime.as_str(),
            "application/json" | "application/xml" | "application/javascript"
        )
    {
        return AttachmentKind::Text;
    }
    AttachmentKind::Other
}

/// Whether an attachment has an executable or script extension that warrants a
/// caution badge before opening in an external application.
pub(crate) fn is_dangerous_attachment(attachment: &Attachment) -> bool {
    let safe = sanitize_filename(attachment.name.as_deref(), "");
    if safe.spoofed {
        return true;
    }
    let Some(ext) = extension(Some(&safe.name)) else {
        return false;
    };
    matches!(
        ext.as_str(),
        "exe"
            | "bat"
            | "cmd"
            | "com"
            | "scr"
            | "msi"
            | "sh"
            | "command"
            | "app"
            | "dmg"
            | "pkg"
            | "js"
            | "jse"
            | "vbs"
            | "vbe"
            | "ps1"
            | "jar"
            | "apk"
            | "hta"
            | "lnk"
            | "reg"
    )
}

fn extension(name: Option<&str>) -> Option<String> {
    let name = name?;
    let (_, ext) = name.rsplit_once('.')?;
    (!ext.is_empty()).then(|| ext.to_ascii_lowercase())
}

/// Human-readable byte size (`420 B`, `12.4 KB`, `3.2 MB`).
pub(crate) fn format_file_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    const GB: u64 = 1024 * 1024 * 1024;
    if bytes < KB {
        return format!("{bytes} B");
    }
    if bytes < MB {
        let whole = bytes / KB;
        let tenth = ((bytes % KB) * 10) / KB;
        return if whole >= 100 || tenth == 0 {
            format!("{whole} KB")
        } else {
            format!("{whole}.{tenth} KB")
        };
    }
    if bytes < GB {
        let whole = bytes / MB;
        let tenth = ((bytes % MB) * 10) / MB;
        return if whole >= 100 || tenth == 0 {
            format!("{whole} MB")
        } else {
            format!("{whole}.{tenth} MB")
        };
    }
    let whole = bytes / GB;
    let tenth = ((bytes % GB) * 10) / GB;
    if tenth == 0 {
        format!("{whole} GB")
    } else {
        format!("{whole}.{tenth} GB")
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::PartId;

    use super::*;

    fn test_theme() -> ReaderTheme {
        ReaderTheme {
            background: Hsla {
                h: 0.0,
                s: 0.0,
                l: 1.0,
                a: 1.0,
            },
            foreground: Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.1,
                a: 1.0,
            },
            muted_foreground: Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.45,
                a: 1.0,
            },
            border: Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.9,
                a: 1.0,
            },
            link: Hsla {
                h: 0.6,
                s: 0.8,
                l: 0.5,
                a: 1.0,
            },
            quote_bg: Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.96,
                a: 1.0,
            },
            dark: false,
        }
    }

    #[test]
    fn link_inspector_catches_phishing_http_punycode_userinfo_and_ip() {
        assert_eq!(
            inspect_link(
                "https://github.com/zerx-lab/FluxMail",
                "View results",
                false
            ),
            LinkDecision::Open("https://github.com/zerx-lab/FluxMail".to_owned())
        );
        assert_eq!(
            inspect_link("mailto:support@example.org", "support", false),
            LinkDecision::Mailto("mailto:support@example.org".to_owned())
        );
        assert_eq!(
            inspect_link("javascript:alert(1)", "click", false),
            LinkDecision::Blocked
        );
        assert_eq!(
            inspect_link("file:///etc/passwd", "file", false),
            LinkDecision::Blocked
        );

        let LinkDecision::Confirm { warnings, .. } = inspect_link(
            "http://github.com@xn--pple-43d.com/login",
            "https://github.com/login",
            true,
        ) else {
            panic!("expected confirm decision");
        };
        assert!(warnings.contains(&LinkWarning::PhishingMessage));
        assert!(warnings.contains(&LinkWarning::InsecureHttp));
        assert!(warnings.contains(&LinkWarning::UserInfo));
        assert!(warnings.contains(&LinkWarning::PunycodeHost));
        assert!(warnings.contains(&LinkWarning::DisplayMismatch));

        let LinkDecision::Confirm { warnings, .. } =
            inspect_link("https://192.168.1.10/admin", "Admin", false)
        else {
            panic!("expected confirm for IP host");
        };
        assert_eq!(warnings, vec![LinkWarning::IpAddressHost]);
    }

    #[test]
    fn html_shell_enforces_csp_rewrites_cid_and_strips_tracking_pixels() {
        let attachments = vec![Attachment {
            part: PartId("1.2".to_owned()),
            name: Some("logo.png".to_owned()),
            mime_type: "image/png".to_owned(),
            size: 1024,
            content_id: Some("logo@flux.example".to_owned()),
            inline: true,
            location: fluxmail_proto::AttachmentLocation::LocalMessage,
        }];
        let html = r#"<p>Hi\u{200B} there</p>
            <img src="cid:logo@flux.example" alt="logo">
            <img src="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7" width="1" height="1">
            <img src="https://track.example/open.gif" width="1" height="1">
            <img src="https://track.example/style-pixel.gif" style="width: 1px; height: 1px !important">
            <img src="https://cdn.example/dark-logo.png" width="90" height="16" style="display: none; max-height: 0">
            <img src="https://cdn.example/visible.png" width="200" height="40">"#
            .replace(r"\u{200B}", "\u{200B}");

        let blocked = build_safe_html_document(&html, &attachments, false, false, test_theme());
        assert_eq!(blocked.trackers_blocked, 2);
        assert_eq!(blocked.hidden_images_blocked, 1);
        assert!(blocked.referenced_parts.contains("1.2"));
        assert!(blocked.document.contains("img-src fluxmail-cid: data:;"));
        assert!(blocked.document.contains("script-src 'none';"));
        assert!(blocked.document.contains("fluxmail-cid://part/1.2"));
        assert!(blocked.document.contains("data:image/gif;base64,"));
        assert!(!blocked.document.contains("track.example"));
        assert!(!blocked.document.contains("dark-logo.png"));
        assert!(blocked.document.contains("visible.png"));
        assert!(!blocked.document.contains('\u{200B}'));

        let allowed = build_safe_html_document(&html, &attachments, true, false, test_theme());
        let once = build_safe_html_document(&html, &attachments, false, true, test_theme());
        assert_eq!(once.document, allowed.document);
        assert_eq!(allowed.trackers_blocked, 2);
        assert_eq!(allowed.hidden_images_blocked, 1);
        assert!(
            allowed
                .document
                .contains("img-src https: fluxmail-cid: data:;")
        );
        assert!(!allowed.document.contains("img-src http:"));
        assert!(!allowed.document.contains("track.example"));
        assert!(!allowed.document.contains("dark-logo.png"));
        assert!(allowed.document.contains("visible.png"));
    }
    #[test]
    fn cid_request_round_trips_encoded_part_ids() {
        let encoded = encode_url_segment("1.2/foo bar");
        let url = format!("{CID_SCHEME}://part/{encoded}");
        assert_eq!(
            decode_cid_request_part(&url).as_deref(),
            Some("1.2/foo bar")
        );
    }

    #[test]
    fn filename_sanitizer_detects_rtlo_spoofing_and_dangerous_extensions() {
        let spoofed = sanitize_filename(Some("invoice_\u{202E}gpj.exe"), "file");
        assert!(spoofed.spoofed);
        assert_eq!(spoofed.name, "invoice_gpj.exe");

        let attachment = Attachment {
            part: PartId("2".to_owned()),
            name: Some("invoice_\u{202E}gpj.exe".to_owned()),
            mime_type: "application/octet-stream".to_owned(),
            size: 512,
            content_id: None,
            inline: false,
            location: fluxmail_proto::AttachmentLocation::Remote,
        };
        assert!(is_dangerous_attachment(&attachment));
    }

    #[test]
    fn file_sizes_format_cleanly() {
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(1536), "1.5 KB");
        assert_eq!(format_file_size(2 * 1024 * 1024), "2 MB");
    }

    #[test]
    fn bridge_messages_parse_safely() {
        assert_eq!(
            parse_bridge_message(r#"{"type":"height","height":420}"#),
            Some(BridgeMessage::Height(420.0))
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"link","href":"https://example.org","text":"Docs"}"#),
            Some(BridgeMessage::Link {
                href: "https://example.org".to_owned(),
                text: "Docs".to_owned(),
            })
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"hover","href":null}"#),
            Some(BridgeMessage::Hover(None))
        );
    }

    #[test]
    fn hover_shows_the_destination_but_click_retains_the_full_link() {
        let href = format!(
            "https://trusted.example@track.example:8443/path?t={}#token",
            "x".repeat(4096)
        );
        let hover = serde_json::json!({"type":"hover", "href":href});
        assert_eq!(
            parse_bridge_message(&hover.to_string()),
            Some(BridgeMessage::Hover(Some(
                "https://track.example:8443".into()
            )))
        );
        let click = serde_json::json!({"type":"link", "href":href});
        assert_eq!(
            parse_bridge_message(&click.to_string()),
            Some(BridgeMessage::Link {
                href,
                text: String::new()
            })
        );
        assert_eq!(
            link_destination("mailto:a@example.org?body=secret").as_deref(),
            Some("mailto:a@example.org")
        );
        assert_eq!(
            link_destination("http://[::1]:8080/a").as_deref(),
            Some("http://[::1]:8080")
        );
        assert_eq!(link_destination("javascript:alert(1)"), None);
    }

    #[test]
    fn inspect_blocked_content_extracts_trackers_images_and_css_without_network() {
        let raw = r#"
            <html>
            <head>
                <link rel="stylesheet" href="https://cdn.example.com/mail.css">
                <style>
                    @import url("https://fonts.example.org/sans.css");
                    .hero { background: url(http://img.example.net/bg.png); }
                </style>
            </head>
            <body background="https://bg.example.com/tile.jpg">
                <table background="https://bg.example.com/cell.jpg"><tr><td>
                <img src="cid:inline-logo" width="1" height="1">
                <img src="data:image/png;base64,AAA=" style="display:none">
                <img src="https://cdn.agenfora.com/HeroBanner.PNG?v=2" width="600">
                <img src="https://track.agenfora.com/open?Token=AbC123" width="1" height="1">
                <img alt="ChatGPT" class="email-wordmark-dark" src="https://persistent.oaistatic.com/wordmark-white.png" width="90" height="16" style="display:none;max-height:0;overflow:hidden;">
                <img src="http://pixel.example.org/p.gif" width="100" height="40">
                <div style="background-image: url('https://assets.example.com/card.webp')">Hi</div>
                </td></tr></table>
            </body>
            </html>
        "#;
        let items = inspect_blocked_content(raw);
        assert_eq!(items.len(), 10);

        // Rank 0: suspected tracking pixels first
        assert_eq!(items[0].kind, BlockedResourceKind::TrackingPixel);
        assert_eq!(items[0].policy, RemoteResourcePolicy::AlwaysBlocked);
        assert_eq!(items[0].url, "https://track.agenfora.com/open?Token=AbC123");
        assert_eq!(items[0].reason.as_deref(), Some("1×1 px"));

        // Rank 1: resources that will actually send HTTPS requests when allowed
        assert_eq!(items[1].kind, BlockedResourceKind::RemoteBackground);
        assert_eq!(items[1].policy, RemoteResourcePolicy::LoadsWhenAllowed);
        assert_eq!(items[1].url, "https://bg.example.com/cell.jpg");

        assert_eq!(items[2].kind, BlockedResourceKind::RemoteImage);
        assert_eq!(items[2].policy, RemoteResourcePolicy::LoadsWhenAllowed);
        assert_eq!(items[2].url, "https://cdn.agenfora.com/HeroBanner.PNG?v=2");
        assert_eq!(items[2].host.as_deref(), Some("cdn.agenfora.com"));

        assert_eq!(items[3].kind, BlockedResourceKind::CssResource);
        assert_eq!(items[3].policy, RemoteResourcePolicy::LoadsWhenAllowed);
        assert_eq!(items[3].url, "https://assets.example.com/card.webp");
        assert_eq!(items[3].host.as_deref(), Some("assets.example.com"));

        // Rank 2: CSS-hidden remote images (always stripped)
        assert_eq!(items[4].kind, BlockedResourceKind::HiddenRemoteImage);
        assert_eq!(items[4].policy, RemoteResourcePolicy::AlwaysBlocked);
        assert_eq!(items[4].reason.as_deref(), Some("display:none"));

        // Rank 3: other permanently blocked resources in source order
        assert_eq!(items[5].kind, BlockedResourceKind::RemoteStylesheet);
        assert_eq!(items[5].policy, RemoteResourcePolicy::AlwaysBlocked);
        assert_eq!(items[5].url, "https://cdn.example.com/mail.css");
        assert_eq!(items[5].host.as_deref(), Some("cdn.example.com"));

        assert_eq!(items[6].kind, BlockedResourceKind::RemoteStylesheet);
        assert_eq!(items[6].policy, RemoteResourcePolicy::AlwaysBlocked);
        assert_eq!(items[6].url, "https://fonts.example.org/sans.css");
        assert_eq!(items[6].reason.as_deref(), Some("<style>"));

        assert_eq!(items[7].kind, BlockedResourceKind::CssResource);
        assert_eq!(items[7].policy, RemoteResourcePolicy::AlwaysBlocked);
        assert_eq!(items[7].url, "http://img.example.net/bg.png");
        assert_eq!(items[7].reason.as_deref(), Some("<style> · HTTP"));

        assert_eq!(items[8].kind, BlockedResourceKind::RemoteBackground);
        assert_eq!(items[8].policy, RemoteResourcePolicy::AlwaysBlocked);
        assert_eq!(items[8].url, "https://bg.example.com/tile.jpg");

        assert_eq!(items[9].kind, BlockedResourceKind::RemoteImage);
        assert_eq!(items[9].policy, RemoteResourcePolicy::AlwaysBlocked);
        assert_eq!(items[9].reason.as_deref(), Some("HTTP"));

        assert_eq!(count_raw_tracking_pixels(raw), 1);
    }
}
