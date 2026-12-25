//! Local, read-time one-time code detection. Scan the representation the reader
//! uses, never both HTML and its text alternative. No I/O during parsing.

use fluxmail_proto::{CodeExposure, MessageBody, MessageId, VerificationCode};
use regex::Regex;

use crate::Error;
use semantics::Context;

mod candidate;
mod html;
mod semantics;
#[cfg(test)]
mod tests;

const MAX_BYTES: usize = 256 * 1024;
const MAX_CANDIDATES: usize = 32;

fn pattern(source: &str) -> Option<Regex> {
    Regex::new(source)
        .map_err(|error| log::error!("verification regex: {error}"))
        .ok()
}

/// Thresholds are evidence points, not probabilities. Require a clear winner.
pub(crate) fn accept_code(intent: bool, in_body: bool, score: u16, runner_up: u16) -> bool {
    intent && in_body && score >= 60 && score >= runner_up && score - runner_up >= 15
}

#[derive(Debug, Default)]
struct Evidence {
    local_auth: bool,
    /// The words beside it call it a code.
    labelled: bool,
    standalone: bool,
    prominent: bool,
    subject_match: bool,
    grouped: bool,
    excluded: bool,
}

struct Candidate {
    code: String,
    evidence: Evidence,
}

impl Candidate {
    fn score(&self, subject: Context, expiry: bool) -> (bool, u16) {
        let e = &self.evidence;
        if e.excluded || (subject.other && !e.local_auth) {
            return (false, 0);
        }
        // `From May 2025 you need a passcode`, `Use Auth0 to log in`.
        if candidate::is_year_or_name(&self.code) && !(e.labelled || e.standalone || e.grouped) {
            return (false, 0);
        }
        // A prominent isolated group repeated in the subject can identify a
        // code even in a language absent from the vocabulary.
        let structural = e.subject_match && e.standalone && (e.prominent || e.grouped);
        let intent = e.local_auth || subject.auth || structural;
        let base = if self.code.len() == 6 { 15 } else { 10 };
        let score = base
            + 50 * u16::from(e.local_auth)
            + 35 * u16::from(subject.auth)
            + 30 * u16::from(e.subject_match)
            + 15 * u16::from(e.standalone)
            + 10 * u16::from(e.prominent || e.grouped)
            + 5 * u16::from(expiry);
        (intent, score)
    }
}

#[derive(Default)]
struct Scan {
    candidates: Vec<Candidate>,
    previous: Context,
    /// What looked like a code in the line before, when that line announces
    /// one: `Your Auth0 code is:`.
    announced_by: Vec<String>,
    /// Those of them a code on its own line followed: names, never codes.
    names: Vec<String>,
    history: bool,
    overflow: bool,
    expiry: bool,
    deadline: Option<i64>,
    conflicting_deadlines: bool,
}

impl Scan {
    fn line(&mut self, text: &str, prominent: bool) {
        let text = text.trim();
        if self.history || self.overflow || text.is_empty() || text.starts_with('>') {
            return;
        }
        if semantics::history(text) {
            self.history = true;
            return;
        }
        let line = candidate::normalize(text);
        let context = Context::read(&line);
        if context.expiry {
            self.expiry = true;
            if let Some(time) = semantics::deadline(&line) {
                self.conflicting_deadlines |= self.deadline.is_some_and(|prior| prior != time);
                self.deadline = Some(time);
            }
        }
        let announces = context.auth
            && !context.other
            && (line.ends_with([':', '：']) || line.ends_with(" is"));
        let mut announced_by = std::mem::take(&mut self.announced_by);
        let mut found = false;
        candidate::scan(&line, |code, before, after| {
            found = true;
            let alone = before.trim().is_empty() && after.trim().is_empty();
            if alone {
                announced_by.retain(|name| name != code);
                self.names.append(&mut announced_by);
            }
            if announces {
                self.announced_by.push(code.to_owned());
            }
            let local = if alone {
                self.previous
            } else {
                Context::local(before, after)
            };
            let labelled = semantics::labels(before, after);
            let candidate =
                if let Some(existing) = self.candidates.iter_mut().find(|v| v.code == code) {
                    existing
                } else {
                    if self.candidates.len() >= MAX_CANDIDATES {
                        self.overflow = true;
                        return;
                    }
                    self.candidates.push(Candidate {
                        code: code.to_owned(),
                        evidence: Evidence::default(),
                    });
                    let Some(last) = self.candidates.last_mut() else {
                        return;
                    };
                    last
                };
            let e = &mut candidate.evidence;
            e.excluded |= local.other;
            e.local_auth |= local.auth;
            e.labelled |= labelled;
            e.standalone |= alone;
            e.prominent |= prominent;
            e.grouped |= line.len() > before.len() + code.len() + after.len();
        });
        // A label on its own line applies to the following block, not to all
        // later numbers in a receipt or a footer.
        self.previous = if found && !announces {
            Context::default()
        } else {
            context
        };
    }

    fn select(mut self, id: MessageId, subject: &str) -> Option<VerificationCode> {
        let subject = candidate::normalize(subject);
        let context = Context::read(&subject);
        let mut subject_code = false;
        let names = std::mem::take(&mut self.names);
        self.candidates.retain(|item| !names.contains(&item.code));
        candidate::scan(&subject, |code, before, after| {
            if names.iter().any(|name| name == code) {
                return;
            }
            let local = Context::local(before, after);
            let labelled = semantics::labels(before, after);
            subject_code |=
                local.auth && !local.other && (labelled || !candidate::is_year_or_name(code));
            if let Some(item) = self.candidates.iter_mut().find(|v| v.code == code) {
                item.evidence.subject_match = true;
                item.evidence.labelled |= labelled;
                item.evidence.grouped |= subject.len() > before.len() + code.len() + after.len();
            }
        });
        let mut winner = None;
        let mut best = 0;
        let mut second = 0;
        for (index, item) in self.candidates.into_iter().enumerate() {
            let (intent, score) = item.score(context, self.expiry);
            log::debug!(
                "message={id:?} candidate={index} length={} evidence={:?} subject={context:?} expiry={} intent={intent} score={score}",
                item.code.len(),
                item.evidence,
                self.expiry
            );
            if score > best {
                second = best;
                best = score;
                winner = Some((index, item, intent));
            } else {
                second = second.max(score);
            }
        }
        let Some((index, item, intent)) = winner else {
            log::debug!("message={id:?} decision=reject reason=excluded_context");
            return None;
        };
        // A code stated explicitly in the subject must also occur in the body.
        let corroborated = !subject_code || item.evidence.subject_match;
        if !accept_code(intent, corroborated, best, second) {
            let reason = if !corroborated {
                "subject_conflict"
            } else if !intent {
                "no_intent"
            } else if best < 60 {
                "low_score"
            } else {
                "ambiguous"
            };
            log::debug!(
                "message={id:?} decision=reject reason={reason} best={best} runner_up={second}"
            );
            return None;
        }
        let expires_at = if self.conflicting_deadlines {
            None
        } else {
            self.deadline
        };
        log::info!(
            "message={id:?} decision=accept candidate={index} score={best} runner_up={second} expires_at={expires_at:?}"
        );
        log::debug!("message={id:?} verification_code={}", item.code);
        Some(VerificationCode {
            code: item.code,
            expires_at,
        })
    }
}

/// Whether `subject` and `preview`, quoted where anyone can read them, could
/// give a code away. [`recognize`] offers a code only when it is sure of it;
/// here every doubt counts, so anything shaped like a code does as soon as
/// the message speaks of codes.
pub(crate) fn exposure(body: &MessageBody, subject: &str, preview: Option<&str>) -> CodeExposure {
    let id = body.id;
    if body.verification_code.is_some() {
        log::debug!("message={id:?} exposure=recognized");
        return CodeExposure::Recognized;
    }
    let (mut candidate, mut context) = (false, false);
    for line in [Some(subject), preview].into_iter().flatten() {
        let line = candidate::normalize(line);
        candidate |= candidate::possible(&line);
        context |= semantics::suggests_code(&line);
    }
    let exposed = candidate && (context || mentions_codes(body));
    log::debug!(
        "message={id:?} exposure={} candidate={candidate} quoted_context={context}",
        if exposed { "possible" } else { "none" }
    );
    if exposed {
        CodeExposure::Possible
    } else {
        CodeExposure::None
    }
}

/// Whether the message's text speaks of one-time codes, or is too long to
/// tell.
fn mentions_codes(body: &MessageBody) -> bool {
    let inner = body
        .protected_headers
        .as_ref()
        .and_then(|headers| headers.subject.as_deref());
    let mut found = inner.is_some_and(|line| semantics::auth(&candidate::normalize(line)));
    let html = body.html.as_deref().map(|html| (html, true));
    let text = body.text.as_deref().map(|text| (text, false));
    for (content, is_html) in [html, text].into_iter().flatten() {
        if found {
            break;
        }
        if content.len() > MAX_BYTES {
            log::debug!("message={:?} exposure reason=body_limit", body.id);
            return true;
        }
        let mut read = |line: &str| {
            found = found || semantics::auth(&candidate::normalize(line));
        };
        if is_html {
            html::blocks(content, |line, _| read(line));
        } else {
            content.lines().for_each(read);
        }
    }
    found
}

pub(crate) fn recognize(
    body: &MessageBody,
    subject: impl FnOnce() -> Result<String, Error>,
) -> Option<VerificationCode> {
    let id = body.id;
    let html = body.html.as_deref();
    let content = html.or(body.text.as_deref()).unwrap_or_default();
    // Character references for decimal digits also contain ASCII digits.
    // Skip both the HTML tree and regexes on messages without any numbers.
    log::debug!(
        "message={id:?} html={} bytes={}",
        html.is_some(),
        content.len()
    );
    if content.len() > MAX_BYTES {
        log::debug!("message={id:?} decision=reject reason=body_limit");
        return None;
    }
    if !content.chars().any(char::is_numeric) {
        log::debug!("message={id:?} decision=reject reason=no_digits");
        return None;
    }
    let mut scan = Scan::default();
    if let Some(html) = html {
        html::blocks(html, |line, prominent| scan.line(line, prominent));
    } else {
        for line in content.lines() {
            scan.line(line, false);
        }
    }
    if scan.overflow || scan.candidates.is_empty() {
        let reason = if scan.overflow {
            "candidate_limit"
        } else {
            "no_candidate"
        };
        log::debug!(
            "message={id:?} decision=reject reason={reason} history={}",
            scan.history
        );
        return None;
    }
    // Don't require an extra storage lookup on mail without a candidate.
    let subject = match body
        .protected_headers
        .as_ref()
        .and_then(|h| h.subject.as_deref())
    {
        Some(inner) => std::borrow::Cow::Borrowed(inner),
        None => match subject() {
            Ok(value) => std::borrow::Cow::Owned(value),
            Err(err) => {
                log::warn!("message={id:?} decision=reject reason=subject_unavailable error={err}");
                return None;
            }
        },
    };
    if subject.len() > 4096 {
        log::debug!("message={id:?} decision=reject reason=subject_limit");
        return None;
    }
    scan.select(id, &subject)
}
