//! What the servers that handled a message said about it: the verdict
//! fields spam filters write (SpamAssassin's `X-Spam-*`, Rspamd's
//! `X-Rspamd-*`) and the results of the account's own receiving server
//! (SPF, DKIM and DMARC, from its `Authentication-Results`).
//!
//! The signals are tokens of the Bayesian junk filter, not verdicts: any
//! sender can write `X-Spam-Flag: NO` into a message, and a token a
//! spammer writes is learned as junk like any other. What the filter
//! learns is how much each server's word is worth for this person's mail.
//! Only the results of the receiving infrastructure are passed in
//! (`reported`): `Authentication-Results` fields from anywhere else prove
//! nothing and give no token.

use fluxmail_proto::{AuthVerdict, ReportedAuthentication, SpfVerdict};
use mail_parser::Headers;

use super::fields::field;

/// The most `tests=` names of SpamAssassin and symbols of Rspamd that give
/// a token each.
const MAX_RULES: usize = 24;

/// The tokens for the filter, each starting `server:`.
pub(super) fn signals(headers: &Headers<'_>, reported: &[ReportedAuthentication]) -> Vec<String> {
    let mut tokens = Vec::new();
    if let Some(flag) = field(headers, "X-Spam-Flag") {
        tokens.push(format!("server:spam-flag={}", yes_no(&flag)));
    }
    if let Some(status) = field(headers, "X-Spam-Status") {
        tokens.push(format!("server:spam-status={}", yes_no(&status)));
        if let Some(score) = parameter(&status, "score") {
            tokens.extend(bucket("spam-score", score));
        }
        if let Some(tests) = parameter(&status, "tests") {
            tokens.extend(
                tests
                    .split([',', ' ', '\t'])
                    .filter(|name| !name.is_empty() && name.bytes().all(is_rule_char))
                    .take(MAX_RULES)
                    .map(|name| format!("server:spam-test={}", name.to_ascii_lowercase())),
            );
        }
    }
    if let Some(score) = field(headers, "X-Spam-Score") {
        tokens.extend(bucket("spam-score", &score));
    }
    // Rspamd writes `X-Spam: Yes` next to its own fields.
    if let Some(flag) = field(headers, "X-Spam") {
        tokens.push(format!("server:spam={}", yes_no(&flag)));
    }
    if let Some(score) = field(headers, "X-Rspamd-Score") {
        tokens.extend(bucket("rspamd-score", &score));
    }
    if let Some(action) = field(headers, "X-Rspamd-Action") {
        let action: Vec<&str> = action.split_whitespace().collect();
        tokens.push(format!(
            "server:rspamd-action={}",
            action.join("-").to_ascii_lowercase()
        ));
    }
    if let Some(result) = field(headers, "X-Rspamd-Result") {
        // `default: False [-1.5 / 15.0]; SYMBOL(1.2)[detail]; OTHER(-0.1)`.
        tokens.extend(
            result
                .split(';')
                .filter_map(|part| part.trim().split(['(', '[', ' ']).next())
                .filter(|name| !name.is_empty() && name.bytes().all(is_rule_char))
                .filter(|name| name.bytes().any(|byte| byte == b'_'))
                .take(MAX_RULES)
                .map(|name| format!("server:rspamd-symbol={}", name.to_ascii_lowercase())),
        );
    }
    for results in reported {
        if let Some(spf) = &results.spf {
            tokens.push(format!("server:auth-spf={}", spf_word(spf.result)));
        }
        tokens.extend(
            results
                .dkim
                .iter()
                .map(|dkim| format!("server:auth-dkim={}", verdict_word(dkim.result))),
        );
        if let Some(dmarc) = results.dmarc {
            tokens.push(format!("server:auth-dmarc={}", verdict_word(dmarc)));
        }
    }
    tokens.sort();
    tokens.dedup();
    tokens
}

/// `yes` when the value starts with "yes" or "true" (any case), else `no`.
fn yes_no(value: &str) -> &'static str {
    let word = value
        .trim_start()
        .split(|ch: char| !ch.is_ascii_alphabetic())
        .next()
        .unwrap_or_default();
    if word.eq_ignore_ascii_case("yes") || word.eq_ignore_ascii_case("true") {
        "yes"
    } else {
        "no"
    }
}

/// The value of `name=` in a `name=value name2=value2` list; SpamAssassin
/// separates its parameters with spaces, tab-folded lines and commas inside
/// `tests=`, which therefore reads until the next `word=`.
fn parameter<'v>(value: &'v str, name: &str) -> Option<&'v str> {
    let start = value
        .match_indices(name)
        .find(|(at, _)| {
            let before = value.get(..*at).and_then(|head| head.chars().next_back());
            before.is_none_or(|ch| ch.is_whitespace() || ch == ',')
                && value
                    .get(at + name.len()..)
                    .is_some_and(|rest| rest.starts_with('='))
        })
        .map(|(at, _)| at + name.len() + 1)?;
    let rest = value.get(start..)?;
    // The value ends where the next `word=` begins.
    let end = rest
        .match_indices('=')
        .find_map(|(at, _)| {
            let head = rest.get(..at)?;
            let word_start = head
                .rfind(|ch: char| ch.is_whitespace())
                .map_or(0, |space| space + 1);
            (word_start > 0
                && head
                    .get(word_start..)?
                    .bytes()
                    .all(|b| b.is_ascii_alphabetic()))
            .then_some(word_start)
        })
        .unwrap_or(rest.len());
    let found = rest.get(..end)?.trim().trim_end_matches(',');
    (!found.is_empty()).then_some(found)
}

fn is_rule_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// A token for how high a spam score is: `negative` below 0, then
/// `low` (under 2), `mid` (under 5), `high` (under 10) and `extreme`.
fn bucket(name: &str, score: &str) -> Option<String> {
    let score: f64 = score.split_whitespace().next()?.parse().ok()?;
    let level = if score < 0.0 {
        "negative"
    } else if score < 2.0 {
        "low"
    } else if score < 5.0 {
        "mid"
    } else if score < 10.0 {
        "high"
    } else {
        "extreme"
    };
    Some(format!("server:{name}={level}"))
}

fn verdict_word(verdict: AuthVerdict) -> &'static str {
    match verdict {
        AuthVerdict::None => "none",
        AuthVerdict::Pass => "pass",
        AuthVerdict::Fail => "fail",
        AuthVerdict::Neutral => "neutral",
        AuthVerdict::TempError => "temperror",
        AuthVerdict::PermError => "permerror",
    }
}

fn spf_word(verdict: SpfVerdict) -> &'static str {
    match verdict {
        SpfVerdict::None => "none",
        SpfVerdict::Pass => "pass",
        SpfVerdict::Fail => "fail",
        SpfVerdict::SoftFail => "softfail",
        SpfVerdict::Neutral => "neutral",
        SpfVerdict::TempError => "temperror",
        SpfVerdict::PermError => "permerror",
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{ReportedDkim, SpfReport};
    use mail_parser::MessageParser;

    use super::*;

    fn signals_of(block: &str, reported: &[ReportedAuthentication]) -> Vec<String> {
        let parsed = MessageParser::new()
            .parse_headers(block.as_bytes())
            .unwrap();
        signals(&parsed.headers(), reported)
    }

    #[test]
    fn spamassassin_fields_give_the_flag_the_score_bucket_and_the_tests() {
        let tokens = signals_of(
            "X-Spam-Flag: YES\r\nX-Spam-Status: Yes, score=7.3 required=5.0\r\n\ttests=BAYES_99,HTML_MESSAGE,URIBL_BLOCKED autolearn=no\r\n\r\n",
            &[],
        );
        assert_eq!(
            tokens,
            [
                "server:spam-flag=yes",
                "server:spam-score=high",
                "server:spam-status=yes",
                "server:spam-test=bayes_99",
                "server:spam-test=html_message",
                "server:spam-test=uribl_blocked",
            ]
        );
        let tokens = signals_of(
            "X-Spam-Flag: NO\r\nX-Spam-Score: -1.9\r\nX-Spam-Status: No, score=-1.9 required=5.0 tests=ALL_TRUSTED\r\n\r\n",
            &[],
        );
        assert!(
            tokens.contains(&"server:spam-flag=no".to_owned()),
            "{tokens:?}"
        );
        assert!(
            tokens.contains(&"server:spam-score=negative".to_owned()),
            "{tokens:?}"
        );
        assert!(
            tokens.contains(&"server:spam-test=all_trusted".to_owned()),
            "{tokens:?}"
        );
    }

    #[test]
    fn rspamd_fields_give_the_action_the_score_and_the_symbols() {
        let tokens = signals_of(
            "X-Spam: Yes\r\nX-Rspamd-Score: 12.4\r\nX-Rspamd-Action: add header\r\nX-Rspamd-Result: default: False [12.40 / 15.00];\r\n\tFORGED_SENDER(0.30)[a@x]; MIME_HTML_ONLY(0.20);\r\n\r\n",
            &[],
        );
        assert_eq!(
            tokens,
            [
                "server:rspamd-action=add-header",
                "server:rspamd-score=extreme",
                "server:rspamd-symbol=forged_sender",
                "server:rspamd-symbol=mime_html_only",
                "server:spam=yes",
            ]
        );
    }

    #[test]
    fn the_receiving_servers_authentication_results_give_tokens() {
        let reported = ReportedAuthentication {
            authserv_id: "mx.example.com".to_owned(),
            spf: Some(SpfReport {
                result: SpfVerdict::SoftFail,
                domain: None,
            }),
            dkim: vec![
                ReportedDkim {
                    result: AuthVerdict::Fail,
                    domain: Some("spam.example".to_owned()),
                    selector: None,
                },
                ReportedDkim {
                    result: AuthVerdict::Pass,
                    domain: None,
                    selector: None,
                },
            ],
            dmarc: Some(AuthVerdict::Fail),
            dmarc_domain: None,
        };
        assert_eq!(
            signals_of("Subject: x\r\n\r\n", &[reported]),
            [
                "server:auth-dkim=fail",
                "server:auth-dkim=pass",
                "server:auth-dmarc=fail",
                "server:auth-spf=softfail",
            ]
        );
    }

    #[test]
    fn a_message_without_any_such_field_gives_no_token() {
        assert!(
            signals_of(
                "Subject: x\r\nAuthentication-Results: mx.evil.example; dmarc=pass\r\n\r\n",
                &[]
            )
            .is_empty()
        );
    }
}
