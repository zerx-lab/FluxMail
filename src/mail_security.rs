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

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

use fluxmail_proto::Attachment;
use nsh_core::desktop::MenuRole;
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

use crate::recipient::recipient_address;

/// The custom WebView URL scheme serving inline `cid:` MIME parts from the
/// store without exposing local files or encoding `data:` URIs.
pub(crate) const CID_SCHEME: &str = "fluxmail-cid";

/// Maximum bytes shown in the in-app plain-text / code attachment preview.
pub(crate) const MAX_TEXT_PREVIEW_BYTES: usize = 256 * 1024;

/// The prepared HTML document ready for `web_view_html`, together with
/// security telemetry and the `cid:` lookup map for `fluxmail-cid://`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedHtml {
    pub document: String,
    /// Where the sanitized message lies in `document`, without its frame.
    message: std::ops::Range<usize>,
    /// Number of remote 0×0 / 1×1 tracking pixels stripped during preparation.
    pub trackers_blocked: u32,
    /// Number of CSS-hidden remote images (`display:none`, `visibility:hidden`,
    /// `opacity:0`) stripped during preparation because `<style>` blocks are
    /// removed and keeping them would only leak a request for an invisible image.
    pub hidden_images_blocked: u32,
    /// `part_id`s that were referenced by `cid:` in the HTML body.
    pub referenced_parts: HashSet<String>,
}

impl PreparedHtml {
    /// The sanitized message alone, for a document with another frame (the
    /// printed page), which must bring a content security policy of its own.
    pub(crate) fn message(&self) -> &str {
        self.document.get(self.message.clone()).unwrap_or_default()
    }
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
    /// The message's sender is not who it claims to be.
    SuspiciousSender,
    /// Whether the sender is who it claims to be is not known yet.
    UncheckedSender,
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
            Self::SuspiciousSender => "mail.reader.link_reason_suspicious",
            Self::UncheckedSender => "mail.reader.link_reason_unchecked",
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
    /// A number to call (`tel:`), which always asks first.
    Phone {
        number: String,
        warnings: Vec<LinkWarning>,
    },
    /// Dangerous or unsupported scheme (`javascript:`, `file:`, `data:`, etc.).
    Blocked,
}

/// How the page is zoomed, sent with the size it has there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ZoomReport {
    pub scale: f32,
    /// The page follows the pane's width; the reader chose no scale.
    pub fitted: bool,
    /// Counts zooms, so each one's shift starts from the offsets it found.
    pub gesture: u32,
    /// How far this zoom has moved its focal point: the native scroll views
    /// follow by as much, which keeps it under the finger or pointer.
    pub shift_x: f32,
    pub shift_y: f32,
}

/// Messages posted by [`reader_bridge`] through `window.nsh.postMessage`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum BridgeMessage {
    /// `complete`: the document and its images finished loading. Before
    /// that, images still loading only add height.
    Layout {
        width: f32,
        height: f32,
        complete: bool,
        /// None while the page shows at its own size and never zoomed.
        zoom: Option<ZoomReport>,
    },
    Link {
        href: String,
        /// What the link shows and, on a line of its own where that differs,
        /// all the text its source holds. A claim in either counts.
        text: String,
    },
    Hover(Option<String>),
    /// A zoom chord pressed while the page has the keyboard.
    Zoom(ZoomStep),
    /// The shortcut of a menu item of the system's, pressed while the page
    /// has the keyboard on macOS.
    Menu(MenuRole),
    /// On the dark theme: whether the message shows as sent, on light paper.
    Paper {
        light: bool,
    },
}

/// A change of the body's zoom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ZoomStep {
    In,
    Out,
    /// Follows the pane's width again.
    Fit,
    /// The size the sender gave it.
    Actual,
}

impl ZoomStep {
    /// Its name in the messages to and from [`reader_bridge`].
    pub(crate) fn word(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
            Self::Fit => "fit",
            Self::Actual => "actual",
        }
    }
}

/// Sanitized filename with whether spoofing characters were removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SafeFileName {
    pub name: String,
    pub spoofed: bool,
}

/// Host-injected script that runs in the WebView to:
/// 1. Fit the sender's layout to the pane, zoom it, and report its rendered
///    size to the native scroll views.
/// 2. Intercept every link click in the capture phase so the WebView never
///    navigates on its own.
/// 3. Report hovered link destinations for the floating URL preview bar.
/// 4. With `mac`, hand the system's shortcuts (Quit, Hide, Minimize, full
///    screen) to the app: WebKit takes a Command key before the menu bar
///    does, and the app's own bindings cannot name these.
/// 5. Fit the message's colors to the dark theme (`mail_colors`).
///
/// With `touch` the page takes double taps and pinches and pans sideways
/// itself: its web view stays as wide as the pane, because Android scales a
/// page anew when its web view grows wider than the page was laid out.
/// Otherwise a native scroll view pans a web view as wide as the page.
/// A zoom that is not under a finger takes `motion_ms` (0: none).
pub(crate) fn reader_bridge(touch: bool, mac: bool, motion_ms: f32) -> String {
    let colors = crate::mail_colors::SCRIPT;
    let blocked = fluxmail_proto::BLOCKED_IMAGE_SRC;
    format!("{READER_BRIDGE_JS}({touch}, {mac}, {motion_ms}, '{blocked}', {colors});")
}

const READER_BRIDGE_JS: &str = r#"(function (TOUCH, MAC, MOTION, BLOCKED, mailColors) {
  // Not merely truthy: an element with this `id` answers to the name too.
  if (window.__fluxmailBridge === true) return;
  window.__fluxmailBridge = true;
  function post(payload) {
    try {
      if (window.nsh && typeof window.nsh.postMessage === 'function') {
        window.nsh.postMessage(JSON.stringify(payload));
      }
    } catch (_) {}
  }
  var root = document.getElementById('fluxmail-root');
  if (!root) return;
  var box = root.parentElement, pan = box.parentElement;
  var colors = mailColors(root, BLOCKED, function (light) {
    post({ type: 'paper', light: light });
  });
  // The least a wide page shrinks to on its own. A phone shows it whole, as
  // a double tap enlarges it; a desktop keeps it readable and scrolls.
  var FLOOR = TOUCH ? 0.4 : 0.7;
  var MOST = 3;
  var STEPS = [0.5, 0.67, 0.8, 0.9, 1, 1.1, 1.25, 1.5, 1.75, 2, 2.5, 3];
  // The native viewport stays narrow even when it scrolls a wider WebView.
  // Never feed that expanded WebView width back into the fit calculation.
  var viewport = document.documentElement.clientWidth;
  // `chosen` is the reader's own scale (null: fit the pane). `wrapped` is the
  // scale the text wraps for after a zoom step (null: it wraps at the pane's
  // width, and a pinch only enlarges it).
  var natural = 0, fitted = 1, scale = 1, chosen = null, wrapped = null;
  var start = null, frame = 0, resting = 0, pending = false, lastSent = '';
  var zoom = { gesture: 0, x: 0, y: 0 };
  function bodyHeight() {
    return Math.ceil(Math.max(1, root.getBoundingClientRect().height, root.scrollHeight * scale));
  }
  function reportSize() {
    if (!viewport) return;
    var height = bodyHeight();
    var width = Math.round(natural * scale);
    var wide = width > viewport;
    // The box is what pans: engines count a child's size from before its
    // transform as overflow too, so the root itself would pan too far.
    box.style.width = Math.max(width, viewport) + 'px';
    box.style.height = pan.style.height = height + 'px';
    pan.style.overflowX = TOUCH && wide ? 'auto' : 'hidden';
    if (pending) return;
    var payload = {
      type: 'layout',
      width: wide && !TOUCH ? width : 0,
      height: height,
      // Until its images load, the page is shorter than it will be.
      complete: document.readyState === 'complete'
    };
    if (scale !== 1 || zoom.gesture) {
      payload.zoom = {
        scale: scale, fitted: chosen === null && !start, gesture: zoom.gesture, x: zoom.x, y: zoom.y
      };
    }
    var key = JSON.stringify(payload);
    if (key !== lastSent) {
      lastSent = key;
      post(payload);
    }
  }
  // Styles for narrow screens go by the pane's width. The web view's own is
  // that of a zoomed page, which would switch them back and forth.
  var queries = [];
  function collect(rules) {
    Array.prototype.forEach.call(rules, function (rule) {
      if (rule.media) queries.push({ media: rule.media, text: rule.media.mediaText });
      if (rule.cssRules) collect(rule.cssRules);
    });
  }
  // `max-width: 600px`, `width <= 600px`, `400px < width < 700px`.
  var LENGTH = '([\\d.]+)(px|r?em|pt|pc|in|cm|mm)';
  var WIDTH_FEATURE = new RegExp(
    '\\(\\s*(?:(min|max)-width\\s*:\\s*' + LENGTH
      + '|(?:' + LENGTH + '\\s*([<>]=?)\\s*)?width(?:\\s*([<>]=?)\\s*' + LENGTH + ')?)\\s*\\)',
    'gi'
  );
  var UNITS = { px: 1, em: 16, rem: 16, pt: 4 / 3, pc: 16, 'in': 96, cm: 96 / 2.54, mm: 96 / 25.4 };
  var TURNED = { '<': '>', '<=': '>=', '>': '<', '>=': '<=' };
  function holds(relation, size, unit) {
    var limit = Number(size) * UNITS[unit.toLowerCase()];
    switch (relation) {
      case 'max': case '<=': return viewport <= limit;
      case 'min': case '>=': return viewport >= limit;
      case '<': return viewport < limit;
      default: return viewport > limit;
    }
  }
  function pinQueries() {
    var turned = false;
    queries.forEach(function (query) {
      // A touch screen's web view is always as wide as the pane.
      var text = TOUCH ? query.text : query.text.replace(
        WIDTH_FEATURE,
        function (_, side, size, unit, below, belowUnit, belowSign, sign, above, aboveUnit) {
          var held = side
            ? holds(side.toLowerCase(), size, unit)
            : (!belowSign || holds(TURNED[belowSign], below, belowUnit))
              && (!sign || holds(sign, above, aboveUnit));
          return held ? '(min-width: 0px)' : '(max-width: 0px)';
        }
      );
      if (TOUCH || query.pinned !== text) turned = true;
      query.pinned = text;
    });
    // Puts the queries in force too, answered for the colors that show.
    if (turned) colors.refresh();
  }
  // Lays the page out for `width` and returns the width it takes.
  function measure(width) {
    root.style.width = width + 'px';
    var taken = root.scrollWidth;
    if (taken > width) {
      // Give fixed tables their full background. A percentage wider than
      // 100% must not recursively enlarge its own containing block.
      root.style.width = taken + 'px';
      if (root.scrollWidth > taken) root.style.width = width + 'px';
    }
    return taken;
  }
  function paint() {
    // Not CSS `zoom`: that wraps text anew at every scale, and Android
    // enforces a minimum font size on what it shrinks.
    root.style.transform = scale === 1 ? '' : 'scale(' + scale + ')';
  }
  function layOut() {
    natural = measure(viewport);
    fitted = Math.max(FLOOR, Math.min(1, viewport / natural));
    if (wrapped) natural = measure(Math.floor(viewport / wrapped));
    if (!start) {
      if (TOUCH && chosen !== null && chosen <= fitted) chosen = null;
      scale = chosen === null ? fitted : chosen;
    }
    paint();
  }
  function fit() {
    pending = false;
    if (!viewport) return;
    var left = pan.scrollLeft;
    layOut();
    reportSize();
    if (left) pan.scrollLeft = left;
  }
  function scheduleFit() {
    if (pending) return;
    pending = true;
    requestAnimationFrame(fit);
  }
  // A zoom around `x`, `y` in the page's viewport: `begin`, any number of
  // `apply`, `end`. Everything is relative to where it began, so the native
  // side may lag behind without the error adding up.
  function begin(x, y) {
    cancelAnimationFrame(frame);
    clearTimeout(resting);
    resting = 0;
    if (pending) fit();
    start = { scale: scale, left: pan.scrollLeft, x: x, y: y, at: x };
    zoom = { gesture: zoom.gesture + 1, x: 0, y: 0 };
  }
  function apply(next, x) {
    scale = next;
    start.at = x;
    var grown = scale / start.scale;
    if (!TOUCH) zoom.x = start.x * (grown - 1);
    zoom.y = start.y * (grown - 1);
    paint();
    reportSize();
    if (TOUCH) pan.scrollLeft = (start.left + start.x) * grown - x;
  }
  // Keeps the scale reached, or with `fits` follows the pane again.
  function end(fits) {
    cancelAnimationFrame(frame);
    if (!start) return;
    var y = start.y, before = bodyHeight(), rewraps = fits && wrapped;
    start = null;
    chosen = fits ? null : scale;
    if (fits) wrapped = null;
    if (rewraps) {
      layOut();
      zoom.y = (y + zoom.y) * bodyHeight() / before - y;
    }
    fit();
  }
  function endPinch() {
    if (!start) return;
    var near = Math.abs(scale / fitted - 1) < 0.03;
    if (near) apply(fitted, start.at);
    end(near);
  }
  function pinched(factor) {
    return Math.min(MOST, Math.max(Math.min(fitted, start.scale), start.scale * factor));
  }
  // Zooms to `to`, or to the pane's width when null.
  function glide(to, x, y) {
    begin(x, y);
    var from = scale, target = to === null ? fitted : to, began = null;
    function step(now) {
      if (began === null) began = now;
      var t = MOTION > 0 ? Math.min(1, (now - began) / MOTION) : 1;
      if (t < 1) {
        apply(from * Math.pow(target / from, 1 - Math.pow(1 - t, 3)), x);
        frame = requestAnimationFrame(step);
      } else {
        apply(target, x);
        end(to === null);
      }
    }
    frame = requestAnimationFrame(step);
  }
  // A desktop zoom step wraps the text anew, as a browser's does.
  function wrapAt(next, x, y) {
    begin(x, y);
    start = null;
    var height = bodyHeight(), width = natural * scale;
    chosen = next;
    wrapped = next;
    layOut();
    zoom.x = x * (natural * scale / width - 1);
    zoom.y = y * (bodyHeight() / height - 1);
    reportSize();
  }
  function zoomStep(up, x, y) {
    var least = TOUCH ? fitted : STEPS[0];
    var stops = STEPS.concat(fitted).filter(function (stop) {
      return stop >= least && (up ? stop > scale + 0.01 : stop < scale - 0.01);
    });
    if (!stops.length) return;
    var next = up ? Math.min.apply(null, stops) : Math.max.apply(null, stops);
    if (Math.abs(next - fitted) < 0.01) next = null;
    if (TOUCH) glide(next, x, y);
    else wrapAt(next, x, y);
  }
  window.addEventListener('message', function (event) {
    var words = String(event.data).split(' ');
    var x = Number(words[1]) || 0, y = Number(words[2]) || 0;
    switch (words[0]) {
      case 'in': zoomStep(true, x, y); return;
      case 'out': zoomStep(false, x, y); return;
      case 'actual': glide(1, x, y); return;
      case 'colors':
        colors.set(words[1], words[2], words[3]);
        scheduleFit();
        return;
      case 'pixels':
        colors.describe(words[1], words[2].match(/../g).map(function (byte) {
          return parseInt(byte, 16);
        }));
        return;
      // A step of a pinch or a turn of the wheel, by the factor `x`.
      case 'scale':
        if (!resting) begin(y, Number(words[3]) || 0);
        clearTimeout(resting);
        apply(pinched(scale / start.scale * x), start.x);
        resting = setTimeout(function () {
          resting = 0;
          endPinch();
        }, 200);
        return;
      case 'fit':
        if (wrapped) wrapAt(null, x, y);
        else glide(null, x, y);
        return;
    }
    var width = Math.floor(Number(words[0]));
    if (Number.isFinite(width) && width > 0 && width !== viewport) {
      viewport = width;
      pinQueries();
      // A turned phone starts over; a desktop pane keeps the chosen scale.
      if (TOUCH) {
        cancelAnimationFrame(frame);
        start = chosen = null;
      }
      scheduleFit();
    }
  });
  if (TOUCH) {
    var spread = 0, tap = null, lastTap = null;
    var between = function (touches) {
      var a = touches[0], b = touches[1];
      return {
        x: (a.clientX + b.clientX) / 2,
        y: (a.clientY + b.clientY) / 2,
        spread: Math.max(1, Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY))
      };
    };
    // Other fingers hold the page now: it goes on from where it is.
    var regrip = function (touches) {
      if (!start) return;
      var fingers = between(touches), grown = scale / start.scale;
      spread = fingers.spread / grown;
      start.left = (pan.scrollLeft + fingers.x) / grown - start.x;
      start.at = fingers.x;
    };
    document.addEventListener('touchstart', function (e) {
      tap = null;
      if (spread) {
        regrip(e.touches);
      } else if (e.touches.length > 1) {
        var fingers = between(e.touches);
        lastTap = null;
        spread = fingers.spread;
        begin(fingers.x, fingers.y);
      } else if (e.touches.length === 1) {
        tap = { x: e.touches[0].clientX, y: e.touches[0].clientY, at: e.timeStamp };
      }
    }, { passive: true });
    document.addEventListener('touchmove', function (e) {
      if (spread && e.touches.length > 1) {
        if (e.cancelable) e.preventDefault();
        var fingers = between(e.touches);
        if (start) apply(pinched(fingers.spread / spread), fingers.x);
      } else if (tap && Math.hypot(e.touches[0].clientX - tap.x, e.touches[0].clientY - tap.y) > 10) {
        tap = null;
      }
    }, { passive: false });
    var lifted = function (e) {
      if (spread) {
        if (e.touches.length > 1) {
          regrip(e.touches);
        } else {
          spread = 0;
          endPinch();
        }
        return;
      }
      var done = tap;
      tap = null;
      // A link opens at its first tap; holding selects text.
      if (e.type !== 'touchend' || !done || e.timeStamp - done.at > 250 || e.target.closest('a')) {
        lastTap = null;
        return;
      }
      var twice = lastTap && done.at - lastTap.at < 350
        && Math.hypot(done.x - lastTap.x, done.y - lastTap.y) < 32;
      lastTap = twice ? null : done;
      if (!twice) return;
      e.preventDefault();
      glide(scale > fitted * 1.03 ? null : Math.max(1, fitted * 1.5), done.x, done.y);
    };
    document.addEventListener('touchend', lifted, { passive: false });
    document.addEventListener('touchcancel', lifted);
  } else {
    // A trackpad's pinch on macOS; elsewhere NSH hears it (`scale` above).
    document.addEventListener('gesturestart', function (e) {
      e.preventDefault();
      begin(e.clientX, e.clientY);
    });
    document.addEventListener('gesturechange', function (e) {
      e.preventDefault();
      if (start) apply(pinched(e.scale), start.x);
    });
    document.addEventListener('gestureend', function (e) {
      e.preventDefault();
      endPinch();
    });
    // With the keyboard in the page, a browser engine would take these for
    // a zoom of its own.
    document.addEventListener('keydown', function (e) {
      if (!e.ctrlKey || e.metaKey || e.altKey) return;
      var step = { '+': 'in', '=': 'in', '-': 'out', '_': 'out', '0': 'fit' }[e.key];
      if (!step) return;
      e.preventDefault();
      post({ type: 'zoom', step: step });
    });
  }
  if (MAC) {
    var ROLES = {
      'q': 'quit', 'h': 'hide', 'alt+h': 'hide_others', 'm': 'minimize', 'ctrl+f': 'full_screen'
    };
    window.addEventListener('keydown', function (e) {
      if (!e.isTrusted || !e.metaKey || e.shiftKey) return;
      // Option changes the character a key types.
      var key = e.altKey ? e.code.replace('Key', '') : e.key;
      var role = ROLES[(e.ctrlKey ? 'ctrl+' : '') + (e.altKey ? 'alt+' : '') + key.toLowerCase()];
      if (!role) return;
      // WebKit offers the menu bar only the keys the page leaves, so the
      // shortcut runs once.
      e.preventDefault();
      if (!e.repeat) post({ type: 'menu', role: role });
    }, true);
  }
  // A late image can change scrollWidth without changing the root's height.
  function imageChanged(event) {
    if (event.target.tagName !== 'IMG') return;
    colors.imageLoaded(event.target);
    scheduleFit();
  }
  document.addEventListener('load', imageChanged, true);
  document.addEventListener('error', imageChanged, true);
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
        // What the link shows, and all it holds: the sender can hide parts
        // from the one, and lay parts out apart in the other.
        post({
          type: 'link',
          href: href,
          text: (target.innerText || '').trim(),
          content: (target.textContent || '').trim()
        });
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
    new ResizeObserver(reportSize).observe(root);
  }
  window.addEventListener('load', reportSize);
  window.addEventListener('resize', function () {
    if (viewport) {
      reportSize();
      return;
    }
    viewport = document.documentElement.clientWidth;
    pinQueries();
    scheduleFit();
  });
  Array.prototype.forEach.call(document.styleSheets, function (sheet) {
    collect(sheet.cssRules);
  });
  colors.watch(queries);
  if (viewport) pinQueries();
  // The document waits unseen for its colors (`mail_colors::Look`).
  var page = document.documentElement;
  var opening = page.dataset.colors;
  if (opening) {
    // First: what is unseen does not count as text that must read. Nothing
    // paints before this script ends.
    delete page.dataset.colors;
    colors.set.apply(null, opening.split(' '));
  }
  fit();
})"#;

/// Parses a JSON payload emitted by [`reader_bridge`].
pub(crate) fn parse_bridge_message(raw: &str) -> Option<BridgeMessage> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let kind = value.get("type")?.as_str()?;
    match kind {
        "layout" => {
            let width = value.get("width")?.as_f64()?;
            let height = value.get("height")?.as_f64()?;
            let complete = value.get("complete")?.as_bool()?;
            if !width.is_finite() || width < 0.0 || !height.is_finite() || height <= 0.0 {
                return None;
            }
            // Untrusted CSS must not request unbounded native surfaces.
            #[expect(
                clippy::cast_possible_truncation,
                reason = "clamped viewport dimensions fit safely in f32"
            )]
            let layout = BridgeMessage::Layout {
                width: width.min(200_000.0) as f32,
                height: height.clamp(24.0, 200_000.0) as f32,
                complete,
                zoom: value.get("zoom").and_then(parse_zoom),
            };
            Some(layout)
        }
        "link" => {
            let href = value.get("href")?.as_str()?.to_owned();
            let field = |key: &str| {
                value
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
            };
            let (shown, content) = (field("text"), field("content"));
            // Blocks laid out apart may have no space between them in the
            // source, which runs the words at their edges together
            // (`today.Shop`). Only a label that is one word there counts.
            let several = !shown.is_empty()
                && content
                    .trim_matches(|ch: char| ch.is_whitespace() || is_unseen(ch))
                    .contains(char::is_whitespace);
            let text = if content.is_empty() || content == shown || several {
                shown.to_owned()
            } else {
                format!("{shown}\n{content}")
            };
            Some(BridgeMessage::Link { href, text })
        }
        "hover" => {
            let href = value
                .get("href")
                .and_then(serde_json::Value::as_str)
                .and_then(link_destination);
            Some(BridgeMessage::Hover(href))
        }
        "zoom" => {
            let word = value.get("step")?.as_str()?;
            [ZoomStep::In, ZoomStep::Out, ZoomStep::Fit]
                .into_iter()
                .find(|step| step.word() == word)
                .map(BridgeMessage::Zoom)
        }
        "paper" => Some(BridgeMessage::Paper {
            light: value.get("light")?.as_bool()?,
        }),
        "menu" => {
            let role = match value.get("role")?.as_str()? {
                "quit" => MenuRole::Quit,
                "hide" => MenuRole::Hide,
                "hide_others" => MenuRole::HideOthers,
                "minimize" => MenuRole::Minimize,
                "full_screen" => MenuRole::ToggleFullScreen,
                _ => return None,
            };
            Some(BridgeMessage::Menu(role))
        }
        _ => None,
    }
}

fn parse_zoom(value: &serde_json::Value) -> Option<ZoomReport> {
    let number = |key: &str| value.get(key)?.as_f64().filter(|number| number.is_finite());
    #[expect(
        clippy::cast_possible_truncation,
        reason = "clamped scales and offsets fit safely in f32"
    )]
    Some(ZoomReport {
        scale: number("scale")?.clamp(0.1, 10.0) as f32,
        fitted: value.get("fitted")?.as_bool()?,
        gesture: u32::try_from(value.get("gesture")?.as_u64()?).ok()?,
        shift_x: number("x")?.clamp(-200_000.0, 200_000.0) as f32,
        shift_y: number("y")?.clamp(-200_000.0, 200_000.0) as f32,
    })
}

/// Show the actual origin without credentials, tracking parameters or tokens.
/// Clicks still go through `inspect_link` with the original, unmodified href.
fn link_destination(href: &str) -> Option<String> {
    if let Some(url) = web_url(href) {
        return Some(url.origin().ascii_serialization());
    }
    if let Some(number) = phone_number(href) {
        return Some(format!("tel:{number}"));
    }
    let recipients =
        mailto_recipients(strip_prefix_ignore_ascii_case(trim_href(href), "mailto:")?)?;
    (!recipients.is_empty()).then(|| format!("mailto:{recipients}"))
}

/// The web address of `href` as a browser reads it. `//host` takes HTTPS: a
/// message has no address of its own whose scheme it could share.
fn web_url(href: &str) -> Option<url::Url> {
    let href = trim_href(href);
    let url = if href.starts_with("//") {
        url::Url::parse(&format!("https:{href}"))
    } else {
        url::Url::parse(href)
    }
    .ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

fn trim_href(href: &str) -> &str {
    href.trim_matches(|ch: char| ch.is_whitespace() || ch.is_control())
}

/// The number a `tel:` link calls, without separators and parameters. `None`
/// for anything but a number: `*` and `#` spell codes that change a phone's
/// settings.
fn phone_number(href: &str) -> Option<String> {
    let rest = strip_prefix_ignore_ascii_case(trim_href(href), "tel:")?;
    let decoded = decode_url_segment(rest);
    let mut number = String::new();
    for ch in decoded.split([';', ',', '?']).next()?.chars() {
        match ch {
            '0'..='9' => number.push(ch),
            '+' if number.is_empty() => number.push(ch),
            '-' | '.' | '(' | ')' | '\u{2010}'..='\u{2013}' => {}
            ch if ch.is_whitespace() => {}
            _ => return None,
        }
    }
    number
        .ends_with(|ch: char| ch.is_ascii_digit())
        .then_some(number)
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

/// Whether `ch` takes no room: Unicode's `Default_Ignorable_Code_Point`, which
/// includes the joiners, marks and selectors that real text in other scripts
/// needs and mail text therefore keeps.
fn is_unseen(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFF8}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

fn review_code(ch: char) -> bool {
    is_unseen(ch)
        || ch.is_control()
        || (ch != ' ' && ch.is_whitespace())
        || ch == '\u{2800}'
        || ch.general_category() == unicode_properties::GeneralCategory::Format
}

pub(crate) fn has_review_codes(text: &str) -> bool {
    text.contains("[U+") || text.chars().any(review_code)
}

/// Show characters that a literal comparison or search will keep. Never use
/// this representation for editing, storage or lookup. Escape a literal marker
/// too, so someone typing "[U+200B]" cannot impersonate a zero-width space.
pub(crate) fn review_text(text: &str) -> String {
    use std::fmt::Write;

    let mut display = String::with_capacity(text.len());
    let mut positions = String::new();
    let mut chars = text.chars();
    let mut at = 0_usize;
    while let Some(ch) = chars.next() {
        at += 1;
        if !(review_code(ch) || ch == '[' && chars.as_str().starts_with("U+")) {
            display.push(ch);
            continue;
        }
        // Separating a joiner from its neighbours can split an emoji or
        // change a word. Keep it in place and identify its scalar position.
        if matches!(ch, '\u{200C}' | '\u{200D}' | '\u{180B}'..='\u{180D}' | '\u{180F}'
            | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
        {
            display.push(ch);
            let _written = write!(positions, " [U+{:04X}@{at}]", u32::from(ch));
        } else {
            let _written = write!(display, "[U+{:04X}]", u32::from(ch));
        }
    }
    display.push_str(&positions);
    display
}

/// Whether Windows takes `name` for a device, whatever its extension.
fn is_windows_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device))
    {
        return true;
    }
    let mut chars = stem.chars();
    let port: String = chars.by_ref().take(3).collect();
    (port.eq_ignore_ascii_case("COM") || port.eq_ignore_ascii_case("LPT"))
        && matches!(chars.next(), Some('1'..='9' | '¹' | '²' | '³'))
        && chars.next().is_none()
}

/// Sanitizes an attachment filename for display and saving: strips control
/// characters and bidi spoofing controls, and replaces path separators and
/// what Windows refuses in a name. Every platform gets the same name, so a
/// saved file can move to a Windows disk or share.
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
        // Direction marks can still reorder how a name reads, but names in
        // right-to-left scripts carry them honestly: dropped, not held against it.
        // The zero width non-joiner spells words, so a name keeps it.
        if ch.is_control()
            || (ch != '\u{200C}' && is_stripped_invisible(ch))
            || matches!(ch, '\u{061C}' | '\u{200E}' | '\u{200F}')
        {
            continue;
        }
        if matches!(ch, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*') {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    // Windows drops dots and spaces at the end of a name.
    let trimmed = cleaned
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(|ch: char| ch == '.' || ch.is_whitespace());
    if trimmed.is_empty() {
        SafeFileName {
            name: fallback.to_owned(),
            spoofed,
        }
    } else {
        SafeFileName {
            name: if is_windows_device(trimmed) {
                format!("_{trimmed}")
            } else {
                trimmed.to_owned()
            },
            spoofed,
        }
    }
}

/// Inspects a clicked link and returns whether to open directly, open in the
/// composer, block, or ask the user to confirm with concrete risk reasons.
/// `sender` is what is wrong with the message as a whole. A web address in
/// the answer is the parsed one, so what opens is what was checked.
pub(crate) fn inspect_link(
    href: &str,
    display_text: &str,
    sender: Option<LinkWarning>,
) -> LinkDecision {
    let trimmed = trim_href(href);
    if trimmed.is_empty() {
        return LinkDecision::Blocked;
    }
    if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "mailto:") {
        if rest.trim().is_empty() {
            return LinkDecision::Blocked;
        }
        return mailto_recipients(rest).map_or(LinkDecision::Blocked, LinkDecision::Mailto);
    }
    let mut warnings: Vec<LinkWarning> = sender.into_iter().collect();
    if let Some(number) = phone_number(trimmed) {
        return LinkDecision::Phone { number, warnings };
    }
    let Some(url) = web_url(trimmed) else {
        return LinkDecision::Blocked;
    };
    let Some(host) = web_host(&url) else {
        return LinkDecision::Blocked;
    };
    if url.scheme() == "http" {
        warnings.push(LinkWarning::InsecureHttp);
    }
    if !url.username().is_empty() || url.password().is_some() {
        warnings.push(LinkWarning::UserInfo);
    }
    match url.host() {
        Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)) => {
            warnings.push(LinkWarning::IpAddressHost);
        }
        // The parser spells every international name in Punycode.
        _ if host.split('.').any(|label| label.starts_with("xn--")) => {
            warnings.push(LinkWarning::PunycodeHost);
        }
        _ => {}
    }
    if claims_other_host(display_text, host) {
        warnings.push(LinkWarning::DisplayMismatch);
    }
    let url = String::from(url);
    if warnings.is_empty() {
        LinkDecision::Open(url)
    } else {
        LinkDecision::Confirm { url, warnings }
    }
}

/// The host of a parsed address, in lowercase and Punycode.
fn web_host(url: &url::Url) -> Option<&str> {
    url.host_str()
        .map(|host| host.trim_end_matches('.'))
        .filter(|host| !host.is_empty())
}

/// The recipients of what follows `mailto:`: the addresses before the query and
/// those of its `to` fields (RFC 6068), joined by commas. Nothing else is filled
/// in, as the person did not see it: not even a display name, which could pose
/// as the recipient. `None` when one is not an address.
fn mailto_recipients(rest: &str) -> Option<String> {
    let rest = rest.split('#').next().unwrap_or_default();
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let fields = query.split('&').filter_map(|field| {
        let (name, value) = field.split_once('=')?;
        decode_url_segment(name)
            .eq_ignore_ascii_case("to")
            .then_some(value)
    });
    let mut recipients = String::new();
    // Split before decoding, so an encoded comma cannot make two recipients.
    for part in std::iter::once(path)
        .chain(fields)
        .flat_map(|list| list.split([',', ';']))
    {
        let decoded = decode_url_segment(part);
        if decoded.trim().is_empty() {
            continue;
        }
        let address = match decoded.trim().strip_suffix('>') {
            Some(named) => named.rsplit_once('<')?.1,
            None => &decoded,
        };
        let address = recipient_address(address)?;
        if !recipients.is_empty() {
            recipients.push(',');
        }
        recipients.push_str(address.as_str());
    }
    Some(recipients)
}

/// Whether the link's visible text names a web address or a bare domain that is
/// not `host`. Every one it names counts, as what surrounds one may be hidden
/// from the reader.
fn claims_other_host(display_text: &str, host: &str) -> bool {
    // What draws nothing must not change what the text reads as.
    let text: Cow<'_, str> = if display_text.contains(is_unseen) {
        display_text.chars().filter(|&ch| !is_unseen(ch)).collect()
    } else {
        display_text.into()
    };
    let spelled = text.match_indices("://").filter_map(|(at, separator)| {
        let scheme = text.get(..at)?.as_bytes();
        let web = [b"http".as_slice(), b"https"].iter().any(|name| {
            scheme
                .len()
                .checked_sub(name.len())
                .and_then(|start| scheme.get(start..))
                .is_some_and(|end| end.eq_ignore_ascii_case(name))
        });
        web.then(|| text.get(at + separator.len()..))
            .flatten()
            .and_then(spelled_host)
    });
    // Words also end at punctuation and symbols that need no space around them.
    let alone = text.trim();
    let bare = text
        .split(|ch: char| ch.is_whitespace() || (!ch.is_ascii() && !is_host_char(ch)))
        .filter_map(|word| bare_domain(word).filter(|name| word == alone || is_site_name(name)));
    spelled
        .chain(bare)
        .any(|claimed| !hosts_align(&claimed, host))
}

/// Whether a host name can hold `ch`: a letter, mark or digit of any script,
/// or `-`, `.` and `_`.
fn is_host_char(ch: char) -> bool {
    matches!(ch, '-' | '.' | '_')
        || matches!(
            ch.general_category_group(),
            GeneralCategoryGroup::Letter
                | GeneralCategoryGroup::Mark
                | GeneralCategoryGroup::Number
        )
}

/// The host that what follows `http(s)://` in a text names, as a browser would
/// read it. `None` when no host follows, which claims nothing.
fn spelled_host(after_scheme: &str) -> Option<String> {
    let mut rest = after_scheme.trim_start_matches(['/', '\\']);
    // Whatever stands before an `@` is a user name, not the host.
    while let Some(after) = rest
        .trim_start_matches(|ch: char| {
            ch.is_ascii_alphanumeric() || "-._~!$&'()*+,;=:%".contains(ch)
        })
        .strip_prefix('@')
    {
        rest = after;
    }
    let host = if rest.starts_with('[') {
        rest.get(..=rest.find(']')?)?
    } else {
        rest.split(|ch| !is_host_char(ch))
            .next()?
            .trim_end_matches(['.', '-', '_'])
    };
    if host.is_empty() {
        return None;
    }
    // A host no browser could read still claims to be one, which no
    // destination matches.
    let read =
        web_url(&format!("https://{host}")).and_then(|url| web_host(&url).map(str::to_owned));
    Some(read.unwrap_or_else(|| host.to_owned()))
}

/// The lowercased host of a word that reads as a domain without a scheme, such
/// as `github.com/org/repo` or `(paypal.com).`.
fn bare_domain(word: &str) -> Option<String> {
    let word = word.trim_matches(|ch: char| !ch.is_alphanumeric());
    let candidate = word.split(['/', '?', '#']).next().unwrap_or_default();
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

/// Whether `name`, in the middle of a sentence, reads as a site rather than
/// as a file, a product or code (`README.md`, `Node.js`, `System.in`): it is
/// under a public suffix, and not under one better known for those unless it
/// starts with `www.`.
fn is_site_name(name: &str) -> bool {
    const OTHER_ENDINGS: [&str; 18] = [
        "ai", "am", "cc", "id", "in", "io", "md", "mov", "name", "pl", "ps", "py", "rs", "run",
        "sh", "so", "tf", "zip",
    ];
    name != "asp.net"
        && psl::suffix(name.as_bytes()).is_some_and(|suffix| suffix.is_known())
        && name
            .rsplit('.')
            .next()
            .is_some_and(|last| name.starts_with("www.") || !OTHER_ENDINGS.contains(&last))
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
        rewrite_html_images(safe_html, &cid_map, persistent || one_view);
    let img_src = fluxmail_proto::reader_image_sources(persistent, one_view);
    let csp = format!(
        "default-src 'none'; img-src {img_src}; style-src 'unsafe-inline'; \
         font-src 'none'; connect-src 'none'; frame-src 'none'; object-src 'none'; \
         media-src 'none'; form-action 'none'; base-uri 'none'; script-src 'none';"
    );

    // Wrap the sanitized fragment, not the raw message. Do not normalize its
    // text or URLs again: joiners, soft hyphens and link targets are meaningful.
    let blocked = fluxmail_proto::BLOCKED_IMAGE_SRC;

    let mut document = format!(
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, minimum-scale=1, maximum-scale=1, user-scalable=no">
<meta http-equiv="Content-Security-Policy" content="{csp}">
<style>
body {{ margin: 0; }}
#fluxmail-pan {{ overflow: hidden; touch-action: pan-x pan-y; }}
#fluxmail-box {{ overflow: hidden; overflow: clip; }}
#fluxmail-root {{ display: flow-root; transform-origin: 0 0; }}
:root {{ color-scheme: only light; }}
[data-colors] #fluxmail-root {{ visibility: hidden; animation: fluxmail-show 0s 2s forwards; }}
@keyframes fluxmail-show {{ to {{ visibility: visible; }} }}
fluxmail-html, fluxmail-body {{ display: block; }}
img[src="{blocked}"]:not([height]) {{ display: none; }}
</style>
</head>
<body>
<div id="fluxmail-pan"><div id="fluxmail-box"><div id="fluxmail-root">"#
    );
    let start = document.len();
    document.push_str(&processed_body);
    let message = start..document.len();
    document.push_str("</div></div></div>\n</body>\n</html>");

    PreparedHtml {
        document,
        message,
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
/// - Unless `loads_remote`, puts the sanitizer's placeholder for the remote
///   images of an allowed sender, which would draw as broken ones.
fn rewrite_html_images(
    html: &str,
    cid_map: &HashMap<String, String>,
    loads_remote: bool,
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
                let rewritten = rewrite_img_src(tag, cid_map, loads_remote, &mut referenced);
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

fn rewrite_img_src(
    tag: &str,
    cid_map: &HashMap<String, String>,
    loads_remote: bool,
    referenced: &mut HashSet<String>,
) -> String {
    let Some((before, value, after)) = split_at_src(tag) else {
        return tag.to_owned();
    };
    let value = value.trim();
    if let Some(cid) = strip_prefix_ignore_ascii_case(value, "cid:") {
        let Some(part) = cid_map.get(&normalize_cid(cid)) else {
            return tag.to_owned();
        };
        referenced.insert(part.clone());
        let part = encode_url_segment(part);
        return format!("{before}{CID_SCHEME}://part/{part}{after}");
    }
    if !loads_remote && is_remote_resource_url(value) {
        let blocked = fluxmail_proto::BLOCKED_IMAGE_SRC;
        return format!("{before}{blocked}{after}");
    }
    tag.to_owned()
}

/// The tag up to the value of its `src`, that value without its quotes, and
/// the rest.
fn split_at_src(tag: &str) -> Option<(&str, &str, &str)> {
    let lower = tag.to_ascii_lowercase();
    let name_end = find_attr_in_lower(&lower, "src")? + "src".len();
    let after_name = tag.get(name_end..)?;
    let after_eq = after_name.get(after_name.find('=')? + 1..)?;
    let quoted = after_eq.trim_start();
    let (value, len) = match quoted.chars().next() {
        Some(quote @ ('"' | '\'')) => {
            let value = quoted.get(1..)?;
            (value, value.find(quote)?)
        }
        _ => {
            let len = quoted
                .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
                .unwrap_or(quoted.len());
            (quoted, len)
        }
    };
    let start = tag.len() - value.len();
    Some((tag.get(..start)?, value.get(..len)?, value.get(len..)?))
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
    web_url(url).and_then(|url| web_host(&url).map(str::to_owned))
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

/// Whether an attachment has an executable or script extension that warrants a
/// caution badge before opening in an external application.
pub(crate) fn is_dangerous_attachment(attachment: &Attachment) -> bool {
    let safe = sanitize_filename(attachment.name.as_deref(), "");
    if safe.spoofed {
        return true;
    }
    extension(Some(&safe.name)).is_some_and(|ext| is_dangerous_extension(&ext))
}

/// Whether a file with the lowercase extension `ext` runs, installs or mounts
/// something when opened, or makes the system follow where it points. Opening
/// one asks first; it is not refused, so script sources belong here too.
pub(crate) fn is_dangerous_extension(ext: &str) -> bool {
    matches!(
        ext,
        "exe"
            | "dll"
            | "bat"
            | "cmd"
            | "com"
            | "scr"
            | "msi"
            | "msp"
            | "msix"
            | "appx"
            | "sh"
            | "command"
            | "tool"
            | "terminal"
            | "app"
            | "dmg"
            | "pkg"
            | "mpkg"
            | "scpt"
            | "scptd"
            | "applescript"
            | "workflow"
            | "action"
            | "prefpane"
            | "saver"
            | "mobileconfig"
            | "fileloc"
            | "inetloc"
            | "webloc"
            | "desktop"
            | "appimage"
            | "deb"
            | "rpm"
            | "iso"
            | "img"
            | "vhd"
            | "vhdx"
            | "js"
            | "jse"
            | "vbs"
            | "vbe"
            | "wsf"
            | "wsh"
            | "ps1"
            | "psm1"
            | "pyw"
            | "pyz"
            | "jar"
            | "jnlp"
            | "apk"
            | "hta"
            | "chm"
            | "lnk"
            | "url"
            | "scf"
            | "pif"
            | "cpl"
            | "msc"
            | "reg"
            | "settingcontent-ms"
            | "library-ms"
            | "search-ms"
            | "searchconnector-ms"
            | "afploc"
            | "ftploc"
            | "vncloc"
            | "sparseimage"
            | "sparsebundle"
            | "cdr"
            | "toast"
            | "shortcut"
            | "caction"
            | "rdp"
            | "xll"
            | "msu"
            | "website"
            | "pyc"
            | "msixbundle"
            | "appxbundle"
            | "appinstaller"
            | "application"
            | "appref-ms"
            | "wsc"
            | "sct"
            | "inf"
            | "diagcab"
            | "iqy"
            | "slk"
            | "run"
            | "flatpakref"
            | "py"
            | "pl"
            | "rb"
            | "bash"
            | "zsh"
            | "csh"
            | "ksh"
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

    #[test]
    fn review_text_shows_hidden_characters_without_breaking_letters_or_emoji() {
        for plain in ["Ada", "团队 A", "فريق", "Budget [Q3]", "2026 年 1 月"] {
            assert!(!has_review_codes(plain));
            assert_eq!(review_text(plain), plain);
        }
        for (input, shown) in [
            ("A\u{200B}da", "A[U+200B]da"),
            ("A[U+200B]da", "A[U+005B]U+200B]da"),
            ("a\u{061C}\u{2066}b\u{2069}", "a[U+061C][U+2066]b[U+2069]"),
            ("a\u{00a0}b\n", "a[U+00A0]b[U+000A]"),
            ("می\u{200C}روم", "می\u{200C}روم [U+200C@3]"),
            ("👩\u{200D}💻", "👩\u{200D}💻 [U+200D@2]"),
            ("✈\u{FE0F}", "✈\u{FE0F} [U+FE0F@2]"),
        ] {
            assert!(has_review_codes(input));
            assert_eq!(review_text(input), shown);
        }
    }

    #[test]
    fn link_inspector_catches_phishing_http_punycode_userinfo_and_ip() {
        assert_eq!(
            inspect_link("https://github.com/zerx-lab/FluxMail", "View results", None),
            LinkDecision::Open("https://github.com/zerx-lab/FluxMail".to_owned())
        );
        assert_eq!(
            inspect_link("mailto:support@example.org", "support", None),
            LinkDecision::Mailto("support@example.org".to_owned())
        );
        assert_eq!(
            inspect_link("javascript:alert(1)", "click", None),
            LinkDecision::Blocked
        );
        assert_eq!(
            inspect_link("file:///etc/passwd", "file", None),
            LinkDecision::Blocked
        );

        let LinkDecision::Confirm { warnings, .. } = inspect_link(
            "http://github.com@xn--pple-43d.com/login",
            "https://github.com/login",
            Some(LinkWarning::PhishingMessage),
        ) else {
            panic!("expected confirm decision");
        };
        assert!(warnings.contains(&LinkWarning::PhishingMessage));
        assert!(warnings.contains(&LinkWarning::InsecureHttp));
        assert!(warnings.contains(&LinkWarning::UserInfo));
        assert!(warnings.contains(&LinkWarning::PunycodeHost));
        assert!(warnings.contains(&LinkWarning::DisplayMismatch));

        let LinkDecision::Confirm { warnings, .. } =
            inspect_link("https://192.168.1.10/admin", "Admin", None)
        else {
            panic!("expected confirm for IP host");
        };
        assert_eq!(warnings, vec![LinkWarning::IpAddressHost]);
    }

    #[test]
    fn a_link_cannot_hide_which_address_its_text_claims() {
        let warned = |text| {
            matches!(
                inspect_link("https://evil.example/", text, None),
                LinkDecision::Confirm { warnings, .. }
                    if warnings == [LinkWarning::DisplayMismatch]
            )
        };
        // Words the reader never sees follow the address.
        assert!(warned("https://paypal.com/login x"));
        assert!(warned("Sign in at https://paypal.com."));
        // So does a character that draws nothing inside it.
        assert!(warned("pay\u{200D}pal.com"));
        assert!(warned("paypal.com\u{2063}"));
        assert_eq!(
            inspect_link(
                "https://example.org/a",
                "Read https://example.org/a, then reply",
                None
            ),
            LinkDecision::Open("https://example.org/a".to_owned())
        );
    }

    /// Clicks a link to `href` as the bridge reports it, with the rendered and
    /// the source text of its label.
    fn click(href: &str, shown: &str, content: &str) -> LinkDecision {
        let message = serde_json::json!({
            "type": "link", "href": href, "text": shown, "content": content,
        });
        let Some(BridgeMessage::Link { href, text }) = parse_bridge_message(&message.to_string())
        else {
            panic!("expected a link message");
        };
        inspect_link(&href, &text, None)
    }

    #[test]
    fn a_disguised_label_still_warns_that_it_names_another_address() {
        let mut labels = vec![
            // Laid out apart, one word in the source.
            ("pay\npal.com", "paypal.com"),
            ("paypal\n.com", "paypal.com"),
            ("paypal\n.com", "paypal.com \u{200B}"),
            ("Visit www.notion.so today", "Visit www.notion.so today"),
            // Apart as laid out, run together in the source.
            ("paypal.com\n1", "paypal.com1"),
            ("paypal.com x", "paypal.com x"),
            ("xhttps://paypal.com/login", "xhttps://paypal.com/login"),
            (
                "https://evil.example https://paypal.com",
                "https://evil.example https://paypal.com",
            ),
        ];
        for label in [
            "(https://paypal.com)",
            "登录：https://paypal.com",
            "paypal.com.",
            "🔒 paypal.com",
            "请访问：paypal.com。",
            "https://user@paypal.com/a",
            "pay\u{E0100}pal.com",
            "pay\u{206A}pal.com",
            "pay\u{180B}pal.com",
            "pay\u{17B4}pal.com",
        ] {
            labels.push((label, label));
        }
        for (shown, content) in labels {
            let decision = click("https://evil.example/x", shown, content);
            assert!(
                matches!(
                    &decision,
                    LinkDecision::Confirm { warnings, .. }
                        if warnings == &[LinkWarning::DisplayMismatch]
                ),
                "{shown:?} / {content:?}: {decision:?}"
            );
        }
    }

    #[test]
    fn punctuation_around_an_honest_address_does_not_warn() {
        for label in [
            "访问 https://example.org，谢谢",
            "官网 https://example.org（中文）",
            "See https://example.org”",
            "See https://example.org's page",
            "See https:// links",
            "See https://… (https://example.org).",
            "View in browser",
            "fix: update README.md and src/main.rs (#12)",
            "Node.js 24 is out",
            "Bump socket.io from 4.7.1 to 4.7.2",
            "Upgrade to ASP.NET Core 9",
            "Fix System.in handling in foo.cc and main.tf",
        ] {
            assert_eq!(
                click("https://example.org/", label, label),
                LinkDecision::Open("https://example.org/".to_owned()),
                "{label:?}"
            );
        }
        // Two blocks with no space between them in the source.
        assert_eq!(
            click(
                "https://example.org/",
                "Ends today.\nShop now",
                "Ends today.Shop now"
            ),
            LinkDecision::Open("https://example.org/".to_owned())
        );
        // An international name is one host, marks included, however far it
        // runs into the punctuation after it.
        for name in ["例子.中国", "हिन्दी.भारत"] {
            let href = format!("https://{name}/");
            let label = format!("https://{name}，欢迎");
            let LinkDecision::Confirm { warnings, .. } = click(&href, &label, &label) else {
                panic!("an international name asks first");
            };
            assert_eq!(warnings, [LinkWarning::PunycodeHost], "{name}");
        }
    }

    #[test]
    fn a_mail_link_fills_in_its_recipients_and_nothing_else() {
        let link = "MailTo:ada%40example.org,grace@example.org?bcc=eve@evil.example&body=hi";
        let LinkDecision::Mailto(to) = inspect_link(link, "Write to us", None) else {
            panic!("expected a compose decision");
        };
        assert_eq!(to, "ada@example.org,grace@example.org");
        assert_eq!(
            inspect_link("mailto:?subject=Look", "Share", None),
            LinkDecision::Mailto(String::new())
        );
        let link =
            "mailto:ada@example.org?TO=grace%40example.org,joan@example.org&cc=eve@evil.example";
        assert_eq!(
            inspect_link(link, "Write to us", None),
            LinkDecision::Mailto("ada@example.org,grace@example.org,joan@example.org".to_owned())
        );
        assert_eq!(
            inspect_link("mailto:?to=ada@example.org", "Write to us", None),
            LinkDecision::Mailto("ada@example.org".to_owned())
        );
        assert_eq!(
            link_destination("mailto:?to=ada@example.org").as_deref(),
            Some("mailto:ada@example.org")
        );
    }

    #[test]
    fn a_mail_link_cannot_disguise_or_multiply_a_recipient() {
        // The name is dropped, the address it would hide is filled in.
        for link in [
            "mailto:service@paypal.com%20%3Ceve@evil.example%3E",
            "mailto:?to=service@paypal.com%20%3Ceve@evil.example%3E",
            "mailto:<eve@evil.example>",
        ] {
            assert_eq!(
                inspect_link(link, "Write to us", None),
                LinkDecision::Mailto("eve@evil.example".to_owned()),
                "{link}"
            );
        }
        for link in [
            "mailto:Eve%20eve@evil.example%3E",
            "mailto:a%2Cb@example.org",
            "mailto:ada@example.org%3Beve@evil.example",
        ] {
            assert_eq!(
                inspect_link(link, "Write to us", None),
                LinkDecision::Blocked,
                "{link}"
            );
        }
    }

    #[test]
    fn a_link_is_judged_and_opened_by_the_host_a_browser_reads() {
        let confirm = |url: &str, warning| LinkDecision::Confirm {
            url: url.to_owned(),
            warnings: vec![warning],
        };
        // The first letter is Cyrillic.
        assert_eq!(
            inspect_link("https://\u{430}pple.com/", "Sign in", None),
            confirm("https://xn--pple-43d.com/", LinkWarning::PunycodeHost)
        );
        assert_eq!(
            inspect_link(r"https://evil.example\.paypal.com/", "paypal.com", None),
            confirm(
                "https://evil.example/.paypal.com/",
                LinkWarning::DisplayMismatch
            )
        );
        assert_eq!(
            inspect_link("https://0x7f.1/", "Status", None),
            confirm("https://127.0.0.1/", LinkWarning::IpAddressHost)
        );
        // An international path is ordinary.
        assert_eq!(
            inspect_link("https://example.org/报价", "https://example.org/报价", None),
            LinkDecision::Open("https://example.org/%E6%8A%A5%E4%BB%B7".to_owned())
        );
    }

    #[test]
    fn a_link_without_a_scheme_takes_https_and_the_usual_checks() {
        assert_eq!(
            inspect_link("//shop.example/x", "Shop", None),
            LinkDecision::Open("https://shop.example/x".to_owned())
        );
        assert_eq!(
            inspect_link("//shop.example/x", "bank.example", None),
            LinkDecision::Confirm {
                url: "https://shop.example/x".to_owned(),
                warnings: vec![LinkWarning::DisplayMismatch],
            }
        );
        assert_eq!(
            link_destination("//shop.example/x").as_deref(),
            Some("https://shop.example")
        );
    }

    #[test]
    fn a_phone_link_asks_with_its_number_and_codes_are_blocked() {
        assert_eq!(
            inspect_link("tel:+1%20(555)%20010-0199;ext=7", "Call us", None),
            LinkDecision::Phone {
                number: "+15550100199".to_owned(),
                warnings: Vec::new(),
            }
        );
        assert_eq!(
            inspect_link(
                "TEL:5550100",
                "Call us",
                Some(LinkWarning::SuspiciousSender)
            ),
            LinkDecision::Phone {
                number: "5550100".to_owned(),
                warnings: vec![LinkWarning::SuspiciousSender],
            }
        );
        for code in [
            "tel:*%2306%23",
            "tel:##002#",
            "tel:",
            "tel:+",
            "tel:alert(1)",
        ] {
            assert_eq!(
                inspect_link(code, "Call us", None),
                LinkDecision::Blocked,
                "{code}"
            );
        }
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

        let blocked = build_safe_html_document(&html, &attachments, false, false);
        assert_eq!(blocked.trackers_blocked, 2);
        assert_eq!(blocked.hidden_images_blocked, 1);
        assert!(blocked.referenced_parts.contains("1.2"));
        assert!(blocked.document.contains("img-src fluxmail-cid: data:;"));
        assert!(blocked.document.contains("script-src 'none';"));
        assert!(blocked.document.contains("fluxmail-cid://part/1.2"));
        assert!(blocked.document.contains("data:image/gif;base64,"));
        assert!(!blocked.document.contains("track.example"));
        assert!(!blocked.document.contains("dark-logo.png"));
        // The place of an image that may not load is kept, not its address.
        assert!(!blocked.document.contains("visible.png"));
        assert!(blocked.document.contains(&format!(
            r#"<img src="{}" width="200" height="40">"#,
            fluxmail_proto::BLOCKED_IMAGE_SRC
        )));
        assert!(blocked.document.contains("Hi\u{200B} there"));

        let allowed = build_safe_html_document(&html, &attachments, true, false);
        let once = build_safe_html_document(&html, &attachments, false, true);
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
        // macOS follows these to any program or server without asking.
        for name in ["invoice.fileloc", "share.inetloc", "setup.terminal"] {
            let attachment = Attachment {
                name: Some(name.to_owned()),
                ..attachment.clone()
            };
            assert!(is_dangerous_attachment(&attachment), "{name}");
        }
    }

    #[test]
    fn direction_marks_leave_a_filename_without_accusing_it() {
        let safe = sanitize_filename(Some("\u{200F}invoice\u{200E}.pdf\u{061C}"), "file");
        assert_eq!(safe.name, "invoice.pdf");
        assert!(!safe.spoofed);
        // Joiners spell words in Persian and Hindi and build emoji.
        for name in ["می\u{200C}شود.txt", "क्\u{200D}ष.txt", "👩\u{200D}💻.png"] {
            assert_eq!(sanitize_filename(Some(name), "file").name, name);
        }
    }

    #[test]
    fn files_that_run_or_mount_ask_before_opening_and_are_not_refused() {
        for extension in "afploc ftploc vncloc sparseimage sparsebundle cdr toast shortcut \
             caction rdp xll msixbundle appxbundle appinstaller application appref-ms wsc sct \
             inf diagcab searchconnector-ms iqy slk run flatpakref py pl rb bash zsh csh ksh"
            .split_whitespace()
        {
            let attachment = Attachment {
                part: PartId("2".to_owned()),
                name: Some(format!("report.{}", extension.to_ascii_uppercase())),
                mime_type: "application/octet-stream".to_owned(),
                size: 512,
                content_id: None,
                inline: false,
                location: fluxmail_proto::AttachmentLocation::Remote,
            };
            assert!(is_dangerous_attachment(&attachment), "{extension}");
            let report = crate::attachment_security::inspect_attachment_metadata(&attachment);
            assert_eq!(
                crate::attachment_security::evaluate_action(
                    &report,
                    fluxmail_proto::AttachmentAction::OpenExternal
                ),
                crate::attachment_security::PolicyDecision::Confirm,
                "{extension}"
            );
        }
    }

    #[test]
    fn attachment_names_are_ones_windows_can_store() {
        let name = |raw: &str| sanitize_filename(Some(raw), "file").name;
        assert_eq!(name("Re: report.eml"), "Re_ report.eml");
        assert_eq!(name("a<b>c\"d|e?f*g/h\\i.txt"), "a_b_c_d_e_f_g_h_i.txt");
        assert_eq!(name("summary. . "), "summary");
        for device in ["CON", "nul.txt", "Com1.tar.gz", "LPT9", "aux .log"] {
            assert_eq!(name(device), format!("_{device}"));
        }
        for plain in ["console.txt", "COM10.txt", "company.pdf", "报价.xlsx"] {
            assert_eq!(name(plain), plain);
        }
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
            parse_bridge_message(r#"{"type":"layout","width":0,"height":420,"complete":false}"#),
            Some(BridgeMessage::Layout {
                width: 0.0,
                height: 420.0,
                complete: false,
                zoom: None,
            })
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"layout","width":1e12,"height":1,"complete":true}"#),
            Some(BridgeMessage::Layout {
                width: 200_000.0,
                height: 24.0,
                complete: true,
                zoom: None,
            })
        );
        assert_eq!(
            parse_bridge_message(
                r#"{"type":"layout","width":0,"height":900,"complete":true,"zoom":{"scale":0.5,"fitted":false,"gesture":2,"x":0,"y":120.5}}"#
            ),
            Some(BridgeMessage::Layout {
                width: 0.0,
                height: 900.0,
                complete: true,
                zoom: Some(ZoomReport {
                    scale: 0.5,
                    fitted: false,
                    gesture: 2,
                    shift_x: 0.0,
                    shift_y: 120.5,
                }),
            })
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"layout","width":-1,"height":420,"complete":true}"#),
            None
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"layout","width":500,"height":0,"complete":true}"#),
            None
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
        assert_eq!(
            parse_bridge_message(r#"{"type":"zoom","step":"out"}"#),
            Some(BridgeMessage::Zoom(ZoomStep::Out))
        );
        assert_eq!(
            parse_bridge_message(r#"{"type":"menu","role":"quit"}"#),
            Some(BridgeMessage::Menu(MenuRole::Quit))
        );
        // Only the system's shortcuts, not every item a menu has.
        assert_eq!(
            parse_bridge_message(r#"{"type":"menu","role":"paste"}"#),
            None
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
