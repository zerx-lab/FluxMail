//! The commands that open one mail transaction, checked against what the
//! server offers before anything goes on the wire.

use std::borrow::Cow;

use fluxmail_engine::{DsnNotify, DsnRequest, DsnReturn, Envelope, RemoteError};
use fluxmail_proto::{DeliverByMode, Priority};

use crate::body::Body;
use crate::capabilities::{Capabilities, PriorityPolicy};
use crate::error::{invalid, protocol, unsupported};
use crate::stamp;

/// `MAIL FROM` and `RCPT TO` of one message.
pub(crate) struct Plan<'a> {
    /// The whole `MAIL FROM` line, line break included.
    pub(crate) mail: String,
    /// Each distinct recipient and its whole `RCPT TO` line.
    pub(crate) recipients: Vec<(&'a str, String)>,
}

impl<'a> Plan<'a> {
    /// Builds the commands for `envelope` and `body`, or says why the server
    /// cannot take the message. `encrypted` tells whether the connection is
    /// encrypted. Nothing here touches the network, so a message refused
    /// here has not been partly sent.
    pub(crate) fn new(
        envelope: &'a Envelope,
        body: &Body<'_>,
        server: &Capabilities,
        encrypted: bool,
    ) -> Result<Self, RemoteError> {
        check_address(&envelope.from, true)?;
        let mut distinct: Vec<&str> = Vec::with_capacity(envelope.recipients.len());
        for recipient in &envelope.recipients {
            check_address(recipient, false)?;
            if !distinct.contains(&recipient.as_str()) {
                distinct.push(recipient);
            }
        }
        if distinct.is_empty() {
            return Err(protocol("the message has no recipients"));
        }

        let sender = wire_address(&envelope.from, server.smtp_utf8)?;
        let mut targets = Vec::with_capacity(distinct.len());
        for &address in &distinct {
            targets.push(wire_address(address, server.smtp_utf8)?);
        }
        let utf8_headers = body.has_utf8_headers();
        if utf8_headers && !server.smtp_utf8 {
            return Err(unsupported(
                "the message has UTF-8 headers and the server does not offer SMTPUTF8",
            ));
        }
        let international =
            utf8_headers || !sender.is_ascii() || targets.iter().any(|address| !address.is_ascii());
        if body.has_nul() && !server.binary() {
            return Err(unsupported(
                "the message has binary content and the server does not offer BINARYMIME with CHUNKING",
            ));
        }
        // BINARYMIME says the most: it is for what 8BITMIME cannot carry
        // (a NUL, an over-long line), and for 8-bit text to a server that
        // offers no 8BITMIME. Plain 8-bit text keeps to 8BITMIME, which every
        // later hop that relays the message can honor.
        let body_type = if server.binary()
            && (body.is_binary() || (body.is_eight_bit() && !server.eight_bit_mime))
        {
            Some("BINARYMIME")
        } else if body.is_eight_bit() {
            if !server.eight_bit_mime {
                return Err(unsupported(
                    "the message has 8-bit content and the server does not offer 8BITMIME",
                ));
            }
            Some("8BITMIME")
        } else {
            None
        };
        if server.limits.rcpt_max.is_some() || server.limits.rcpt_domain_max.is_some() {
            let asked: Vec<String> = distinct.iter().map(|&address| address.to_owned()).collect();
            if server.features().group_len(&asked) < asked.len() {
                return Err(unsupported(format!(
                    "the message has {} recipients and the server takes fewer in one transaction (LIMITS: RCPTMAX {}, RCPTDOMAINMAX {})",
                    asked.len(),
                    server
                        .limits
                        .rcpt_max
                        .map_or_else(|| "none".to_owned(), |n| n.to_string()),
                    server
                        .limits
                        .rcpt_domain_max
                        .map_or_else(|| "none".to_owned(), |n| n.to_string()),
                )));
            }
        }
        if envelope.dsn.is_some() && !server.dsn {
            return Err(unsupported(
                "delivery status notifications were asked for and the server does not offer DSN",
            ));
        }
        if let Some(at) = envelope.hold_until {
            match server.future_release {
                None => {
                    return Err(unsupported(
                        "the message is to be held until a later time (HOLDUNTIL) and the server does not offer FUTURERELEASE",
                    ));
                }
                Some(limit) if at > limit.max_until => {
                    return Err(unsupported(format!(
                        "the message is to be held until {} and the server holds messages until {} at the latest",
                        stamp::format(at),
                        stamp::format(limit.max_until)
                    )));
                }
                Some(_) => {}
            }
        }
        if let Some(by) = envelope.deliver_by {
            match server.deliver_by {
                None => {
                    return Err(unsupported(
                        "the message has a delivery deadline (DELIVERBY) and the server does not offer the extension",
                    ));
                }
                Some(minimum) if by.mode == DeliverByMode::Return && by.seconds < minimum => {
                    return Err(unsupported(format!(
                        "the message must be delivered within {} seconds or be returned and the server returns a message only after {minimum} seconds or more (DELIVERBY)",
                        by.seconds
                    )));
                }
                Some(_) => {}
            }
        }
        if envelope.require_tls {
            // A server offers REQUIRETLS over TLS only (RFC 8689 section 4.1),
            // so on a plain connection the message would go unprotected.
            if !encrypted {
                return Err(unsupported(
                    "the message must travel over TLS all the way (REQUIRETLS) and the connection to the server is not encrypted",
                ));
            }
            if !server.require_tls {
                return Err(unsupported(
                    "the message must travel over TLS all the way (REQUIRETLS) and the server does not offer it",
                ));
            }
        }
        let size = u64::try_from(body.as_bytes().len()).unwrap_or(u64::MAX);
        if let Some(limit) = server.size.filter(|&limit| limit > 0)
            && size > limit
        {
            return Err(protocol(format!(
                "the message is {size} bytes and the server takes at most {limit}"
            )));
        }

        let mut mail = format!("MAIL FROM:<{sender}>");
        if server.size.is_some() {
            mail.push_str(&format!(" SIZE={size}"));
        }
        if let Some(body_type) = body_type {
            mail.push_str(" BODY=");
            mail.push_str(body_type);
        }
        if international {
            mail.push_str(" SMTPUTF8");
        }
        if envelope.require_tls {
            mail.push_str(" REQUIRETLS");
        }
        if let Some(at) = envelope.hold_until {
            mail.push_str(&format!(" HOLDUNTIL={}", stamp::format(at)));
        }
        if let Some(by) = envelope.deliver_by {
            mail.push_str(&format!(
                " BY={};{}{}",
                by.seconds,
                match by.mode {
                    DeliverByMode::Return => 'R',
                    DeliverByMode::Notify => 'N',
                },
                if by.trace { "T" } else { "" }
            ));
        }
        // A server that does not rank its queue by priority ignores it; the
        // message's own header fields still say it.
        if let Some(value) = envelope
            .priority
            .zip(server.mt_priority)
            .and_then(|(priority, policy)| mt_priority(policy, priority))
        {
            mail.push_str(&format!(" MT-PRIORITY={value}"));
        }
        let dsn = envelope.dsn.as_ref();
        if let Some(dsn) = dsn {
            mail.push_str(&mail_dsn(dsn));
        }
        mail.push_str("\r\n");

        let recipients = distinct
            .into_iter()
            .zip(&targets)
            .map(|(address, target)| {
                let parameters = dsn
                    .map(|dsn| rcpt_dsn(dsn, address, server.smtp_utf8))
                    .unwrap_or_default();
                (address, format!("RCPT TO:<{target}>{parameters}\r\n"))
            })
            .collect();
        Ok(Self { mail, recipients })
    }
}

/// The `MT-PRIORITY` value (RFC 6710) for `priority` under the server's
/// priority assignment policy; `None` when the policy has no value that
/// says it. High is MIXER's urgent (4) and STANAG 4406's Immediate (2), low
/// MIXER's non-urgent (-4) and STANAG 4406's Routine (-2). NS/EP knows only
/// emergency levels, which an ordinary message must not claim, so only low
/// (its lowest, -2) is sent there.
fn mt_priority(policy: PriorityPolicy, priority: Priority) -> Option<i8> {
    match (policy, priority) {
        (PriorityPolicy::Mixer, Priority::High) => Some(4),
        (PriorityPolicy::Mixer, Priority::Low) => Some(-4),
        (PriorityPolicy::Stanag4406, Priority::High) => Some(2),
        (PriorityPolicy::Stanag4406 | PriorityPolicy::Nsep, Priority::Low) => Some(-2),
        (PriorityPolicy::Nsep, Priority::High) => None,
    }
}

/// The `MAIL` parameters of a DSN request (RFC 3461 section 4.3).
fn mail_dsn(dsn: &DsnRequest) -> String {
    let mut parameters = String::new();
    match dsn.ret {
        Some(DsnReturn::Full) => parameters.push_str(" RET=FULL"),
        Some(DsnReturn::Headers) => parameters.push_str(" RET=HDRS"),
        None => {}
    }
    if let Some(id) = &dsn.envelope_id {
        parameters.push_str(" ENVID=");
        parameters.push_str(&xtext(id));
    }
    parameters
}

/// The `RCPT` parameters of a DSN request (RFC 3461 section 4): the
/// outcomes to report, and the recipient as the sender wrote the address,
/// which a report names so that it can be matched to the message. Without
/// outcomes named, or with `NOTIFY=NEVER`, no report needs matching.
fn rcpt_dsn(dsn: &DsnRequest, original: &str, utf8: bool) -> String {
    let mut parameters = notify(dsn.notify);
    if !parameters.is_empty() && dsn.notify != DsnNotify::Never {
        parameters.push_str(&orcpt(original, utf8));
    }
    parameters
}

/// `NOTIFY` (RFC 3461 section 4.1); empty when the request leaves the
/// choice to the server.
fn notify(choice: DsnNotify) -> String {
    match choice {
        DsnNotify::Never => " NOTIFY=NEVER".to_owned(),
        DsnNotify::On {
            success,
            failure,
            delay,
        } => {
            let events: Vec<&str> = [(success, "SUCCESS"), (failure, "FAILURE"), (delay, "DELAY")]
                .into_iter()
                .filter_map(|(set, name)| set.then_some(name))
                .collect();
            if events.is_empty() {
                String::new()
            } else {
                format!(" NOTIFY={}", events.join(","))
            }
        }
    }
}

/// `ORCPT` (RFC 3461 section 4.2): `rfc822;` and the address as `xtext`.
/// An address with non-ASCII characters has no `rfc822` form; it goes as
/// the `utf-8` address type of RFC 6533.
fn orcpt(address: &str, utf8: bool) -> String {
    if address.is_ascii() {
        format!(" ORCPT=rfc822;{}", xtext(address))
    } else {
        format!(" ORCPT=utf-8;{}", unitext(address, utf8))
    }
}

/// `address` as RFC 6533 `utf-8-addr-unitext`: controls, space, `\`, `+` and
/// `=` become `\x{HEX}`, and so do non-ASCII characters unless the server
/// takes them as they are (SMTPUTF8).
fn unitext(address: &str, native: bool) -> String {
    let mut encoded = String::with_capacity(address.len());
    for c in address.chars() {
        let escaped = if c.is_ascii() {
            c.is_ascii_control() || matches!(c, ' ' | '\\' | '+' | '=')
        } else {
            !native
        };
        if escaped {
            encoded.push_str(&format!("\\x{{{:X}}}", u32::from(c)));
        } else {
            encoded.push(c);
        }
    }
    encoded
}

/// `address` as it goes on the wire. A server without SMTPUTF8 takes ASCII
/// only: the domain becomes punycode (IDNA), and a non-ASCII local part
/// cannot be sent at all.
fn wire_address(address: &str, utf8: bool) -> Result<Cow<'_, str>, RemoteError> {
    if utf8 || address.is_ascii() {
        return Ok(Cow::Borrowed(address));
    }
    let Some((local, domain)) = address.rsplit_once('@') else {
        return Err(invalid(format!("{address:?} is not a valid address")));
    };
    if !local.is_ascii() {
        return Err(invalid(format!(
            "{address:?} has non-ASCII characters before the @ and the server does not offer SMTPUTF8"
        )));
    }
    let domain = idna::domain_to_ascii_strict(domain).map_err(|_| {
        invalid(format!(
            "the domain of {address:?} is not a valid internationalized domain name"
        ))
    })?;
    Ok(Cow::Owned(format!("{local}@{domain}")))
}

/// `text` as RFC 3461 `xtext`: `+` and `=` and everything outside printable
/// ASCII become `+` and two hex digits per byte.
fn xtext(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if (b'!'..=b'~').contains(&byte) && byte != b'+' && byte != b'=' {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("+{byte:02X}"));
        }
    }
    encoded
}

/// Refuses an address that would break out of its command: a line break
/// would start a command of the caller's choosing, angle brackets would end
/// the path early. `allow_empty` lets the null sender (`<>`) through.
fn check_address(address: &str, allow_empty: bool) -> Result<(), RemoteError> {
    if address.is_empty() && !allow_empty {
        return Err(invalid("a recipient address is empty"));
    }
    if address
        .chars()
        .any(|c| c.is_control() || c == '<' || c == '>')
    {
        return Err(invalid(format!("{address:?} is not a valid address")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::RemoteErrorKind;

    use super::*;

    fn server(extensions: &[&str]) -> Capabilities {
        let mut lines = vec!["mx".to_owned()];
        lines.extend(extensions.iter().map(|line| (*line).to_owned()));
        Capabilities::parse(&crate::reply::Reply { code: 250, lines })
    }

    fn envelope(from: &str, to: &[&str]) -> Envelope {
        Envelope::new(from, to.iter().map(|a| (*a).to_owned()).collect())
    }

    fn plan_lines(envelope: &Envelope, message: &[u8], extensions: &[&str]) -> Vec<String> {
        let body = Body::new(message);
        let plan = Plan::new(envelope, &body, &server(extensions), true).unwrap();
        let mut lines = vec![plan.mail.clone()];
        lines.extend(plan.recipients.iter().map(|(_, line)| line.clone()));
        lines
    }

    fn refused(
        envelope: &Envelope,
        message: &[u8],
        extensions: &[&str],
        encrypted: bool,
    ) -> RemoteError {
        let body = Body::new(message);
        match Plan::new(envelope, &body, &server(extensions), encrypted) {
            Ok(_) => panic!("the plan was accepted"),
            Err(error) => error,
        }
    }

    fn refusal(envelope: &Envelope, message: &[u8], extensions: &[&str]) -> String {
        refused(envelope, message, extensions, true).message
    }

    #[test]
    fn a_plain_message_needs_only_mail_and_rcpt() {
        let lines = plan_lines(
            &envelope("a@x.org", &["b@y.org", "c@z.org"]),
            b"hi\r\n",
            &[],
        );
        assert_eq!(
            lines,
            [
                "MAIL FROM:<a@x.org>\r\n",
                "RCPT TO:<b@y.org>\r\n",
                "RCPT TO:<c@z.org>\r\n"
            ]
        );
    }

    #[test]
    fn size_is_declared_when_the_server_offers_it() {
        let lines = plan_lines(
            &envelope("a@x.org", &["b@y.org"]),
            b"hello\r\n",
            &["SIZE 1000"],
        );
        assert_eq!(lines.first().unwrap(), "MAIL FROM:<a@x.org> SIZE=7\r\n");
        let unlimited = plan_lines(&envelope("a@x.org", &["b@y.org"]), b"hello\r\n", &["SIZE"]);
        assert_eq!(unlimited.first().unwrap(), "MAIL FROM:<a@x.org> SIZE=7\r\n");
    }

    #[test]
    fn a_message_over_the_limit_is_refused_before_anything_is_sent() {
        let message = [b'x'; 200];
        let error = refusal(&envelope("a@x.org", &["b@y.org"]), &message, &["SIZE 100"]);
        assert!(error.contains("200 bytes"), "{error}");
        assert!(error.contains("at most 100"), "{error}");
    }

    #[test]
    fn eight_bit_content_needs_the_extension() {
        let message = "caf\u{e9}\r\n".as_bytes();
        let to = envelope("a@x.org", &["b@y.org"]);
        assert_eq!(
            plan_lines(&to, message, &["8BITMIME"]).first().unwrap(),
            "MAIL FROM:<a@x.org> BODY=8BITMIME\r\n"
        );
        let error = refused(&to, message, &[], true);
        assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        assert!(error.message.contains("8BITMIME"), "{error}");
    }

    #[test]
    fn international_headers_need_smtputf8_even_with_ascii_envelope() {
        let to = envelope("a@x.org", &["b@y.org"]);
        let message = "Subject: caf\u{e9}\r\n\r\nplain\r\n".as_bytes();
        let error = refused(&to, message, &["8BITMIME"], true);
        assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        assert!(error.message.contains("SMTPUTF8"), "{error}");
        assert_eq!(
            plan_lines(&to, message, &["8BITMIME", "SMTPUTF8"])[0],
            "MAIL FROM:<a@x.org> BODY=8BITMIME SMTPUTF8\r\n"
        );
        let text = "Subject: plain\r\n\r\ncaf\u{e9}\r\n".as_bytes();
        assert_eq!(
            plan_lines(&to, text, &["8BITMIME", "SMTPUTF8"])[0],
            "MAIL FROM:<a@x.org> BODY=8BITMIME\r\n"
        );
    }

    #[test]
    fn international_addresses_go_as_they_are_when_the_server_offers_smtputf8() {
        let to = envelope("a@x.org", &["j\u{fc}rgen@b\u{fc}cher.example"]);
        let lines = plan_lines(&to, b"x\r\n", &["SMTPUTF8"]);
        assert_eq!(lines.first().unwrap(), "MAIL FROM:<a@x.org> SMTPUTF8\r\n");
        assert_eq!(&lines[1], "RCPT TO:<j\u{fc}rgen@b\u{fc}cher.example>\r\n");
    }

    #[test]
    fn without_smtputf8_the_domain_becomes_punycode() {
        let to = envelope(
            "a@b\u{fc}cher.example",
            &["bob@m\u{fc}nchen.example", "Carol@xn--bcher-kva.example"],
        );
        let lines = plan_lines(&to, b"x\r\n", &[]);
        assert_eq!(
            lines,
            [
                "MAIL FROM:<a@xn--bcher-kva.example>\r\n",
                "RCPT TO:<bob@xn--mnchen-3ya.example>\r\n",
                "RCPT TO:<Carol@xn--bcher-kva.example>\r\n",
            ]
        );
    }

    #[test]
    fn a_composed_message_to_an_international_domain_needs_no_smtputf8() {
        use fluxmail_engine::compose::{self, Outgoing};

        let person = |address: &str| fluxmail_proto::Correspondent {
            name: None,
            address: address.to_owned(),
        };
        let outgoing = Outgoing {
            from: person("a@x.org"),
            reply_to: None,
            to: vec![person("bob@b\u{fc}cher.example")],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Hello".to_owned(),
            text: Some("Plain words.".to_owned()),
            html: None,
            files: Vec::new(),
            reply: None,
            date: 1_764_577_800,
            message_id: "id1@x.org".to_owned(),
            request_receipt: false,
            autocrypt: None,
            priority: None,
            sensitivity: None,
            headers: Vec::new(),
            calendar: None,
        };
        let lines = plan_lines(
            &compose::envelope(&outgoing),
            &compose::build(&outgoing),
            &[],
        );
        assert_eq!(
            lines,
            [
                "MAIL FROM:<a@x.org>\r\n",
                "RCPT TO:<bob@xn--bcher-kva.example>\r\n",
            ]
        );
    }

    #[test]
    fn a_non_ascii_local_part_without_smtputf8_is_refused_naming_the_address() {
        let to = envelope("a@x.org", &["j\u{fc}rgen@b\u{fc}cher.example"]);
        let error = refused(&to, b"x\r\n", &["8BITMIME"], true);
        assert_eq!(error.kind, RemoteErrorKind::InvalidInput);
        assert!(
            error.message.contains("j\u{fc}rgen@b\u{fc}cher.example"),
            "{error}"
        );
        assert!(error.message.contains("SMTPUTF8"), "{error}");
        let from = envelope("\u{e9}l\u{e8}ve@x.org", &["b@y.org"]);
        let error = refused(&from, b"x\r\n", &[], true);
        assert_eq!(error.kind, RemoteErrorKind::InvalidInput);
        assert!(error.message.contains("\u{e9}l\u{e8}ve@x.org"), "{error}");
    }

    #[test]
    fn a_domain_that_is_no_internationalized_name_is_refused_naming_the_address() {
        for bad in ["bob@exa mple.\u{fc}", "bob@ex_ample.\u{fc}", "bob\u{fc}"] {
            let to = envelope("a@x.org", &[bad]);
            let error = refused(&to, b"x\r\n", &[], true);
            assert_eq!(error.kind, RemoteErrorKind::InvalidInput, "{bad:?}");
            assert!(error.message.contains(bad), "{bad:?}: {error}");
        }
    }

    #[test]
    fn requiretls_is_a_mail_parameter_and_never_a_downgrade() {
        let to = envelope("a@x.org", &["b@y.org"]).with_require_tls();
        assert_eq!(
            plan_lines(&to, b"x\r\n", &["REQUIRETLS"]),
            [
                "MAIL FROM:<a@x.org> REQUIRETLS\r\n",
                "RCPT TO:<b@y.org>\r\n"
            ]
        );
        let missing = refused(&to, b"x\r\n", &["8BITMIME"], true);
        assert_eq!(missing.kind, RemoteErrorKind::Unsupported);
        assert!(missing.message.contains("REQUIRETLS"), "{missing}");
        // Offered on a connection that is not encrypted: not to be trusted.
        let plain = refused(&to, b"x\r\n", &["REQUIRETLS"], false);
        assert_eq!(plain.kind, RemoteErrorKind::Unsupported);
        assert!(plain.message.contains("not encrypted"), "{plain}");
        // Without the request nothing changes.
        let ordinary = envelope("a@x.org", &["b@y.org"]);
        assert_eq!(
            plan_lines(&ordinary, b"x\r\n", &["REQUIRETLS"])[0],
            "MAIL FROM:<a@x.org>\r\n"
        );
    }

    #[test]
    fn by_is_a_mail_parameter_that_the_server_must_offer() {
        use fluxmail_proto::DeliverBy;
        let by = |seconds, mode, trace| DeliverBy {
            seconds,
            mode,
            trace,
        };
        let returned = envelope("a@x.org", &["b@y.org"]).with_deliver_by(by(
            600,
            DeliverByMode::Return,
            false,
        ));
        assert_eq!(
            plan_lines(&returned, b"x\r\n", &["DELIVERBY 300"]),
            ["MAIL FROM:<a@x.org> BY=600;R\r\n", "RCPT TO:<b@y.org>\r\n"]
        );
        let traced =
            envelope("a@x.org", &["b@y.org"]).with_deliver_by(by(30, DeliverByMode::Notify, true));
        assert_eq!(
            plan_lines(&traced, b"x\r\n", &["DELIVERBY"])[0],
            "MAIL FROM:<a@x.org> BY=30;NT\r\n"
        );
        // The minimum binds only the mode that returns the message.
        assert!(plan_lines(&traced, b"x\r\n", &["DELIVERBY 300"])[0].contains("BY=30;NT"));
        let early =
            envelope("a@x.org", &["b@y.org"]).with_deliver_by(by(60, DeliverByMode::Return, false));
        let too_soon = refused(&early, b"x\r\n", &["DELIVERBY 300"], true);
        assert_eq!(too_soon.kind, RemoteErrorKind::Unsupported);
        assert!(too_soon.message.contains("300 seconds"), "{too_soon}");
        let missing = refused(&early, b"x\r\n", &["8BITMIME"], true);
        assert_eq!(missing.kind, RemoteErrorKind::Unsupported);
        assert!(missing.message.contains("DELIVERBY"), "{missing}");
    }

    #[test]
    fn holduntil_is_a_mail_parameter_within_what_the_server_advertises() {
        let offer = "FUTURERELEASE 604800 2030-01-02T03:04:05Z";
        let hold = envelope("a@x.org", &["b@y.org"]).with_hold_until(1_893_457_800);
        assert_eq!(
            plan_lines(&hold, b"x\r\n", &[offer]),
            [
                "MAIL FROM:<a@x.org> HOLDUNTIL=2030-01-01T00:30:00Z\r\n",
                "RCPT TO:<b@y.org>\r\n"
            ]
        );
        // The last moment the server holds a message is still held.
        let last = envelope("a@x.org", &["b@y.org"]).with_hold_until(1_893_553_445);
        assert!(
            plan_lines(&last, b"x\r\n", &[offer])[0]
                .ends_with("HOLDUNTIL=2030-01-02T03:04:05Z\r\n")
        );
        let late = envelope("a@x.org", &["b@y.org"]).with_hold_until(1_893_553_446);
        let beyond = refused(&late, b"x\r\n", &[offer], true);
        assert_eq!(beyond.kind, RemoteErrorKind::Unsupported);
        assert!(beyond.message.contains("2030-01-02T03:04:05Z"), "{beyond}");
        // A server without the extension never gets the message at once.
        let missing = refused(&hold, b"x\r\n", &["8BITMIME"], true);
        assert_eq!(missing.kind, RemoteErrorKind::Unsupported);
        assert!(missing.message.contains("FUTURERELEASE"), "{missing}");
        // Without a hold nothing changes.
        let ordinary = envelope("a@x.org", &["b@y.org"]);
        assert_eq!(
            plan_lines(&ordinary, b"x\r\n", &[offer])[0],
            "MAIL FROM:<a@x.org>\r\n"
        );
    }

    #[test]
    fn dsn_parameters_follow_rfc_3461() {
        let request = DsnRequest {
            notify: DsnNotify::On {
                success: true,
                failure: true,
                delay: false,
            },
            ret: Some(DsnReturn::Headers),
            envelope_id: Some("id=1+2 x".to_owned()),
        };
        let to = envelope("a@x.org", &["b@y.org", "c+tag@z.org"]).with_dsn(request);
        let lines = plan_lines(&to, b"x\r\n", &["DSN"]);
        assert_eq!(
            lines,
            [
                "MAIL FROM:<a@x.org> RET=HDRS ENVID=id+3D1+2B2+20x\r\n",
                "RCPT TO:<b@y.org> NOTIFY=SUCCESS,FAILURE ORCPT=rfc822;b@y.org\r\n",
                "RCPT TO:<c+tag@z.org> NOTIFY=SUCCESS,FAILURE ORCPT=rfc822;c+2Btag@z.org\r\n"
            ]
        );
        let error = refused(&to, b"x\r\n", &[], true);
        assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        assert!(error.message.contains("DSN"), "{error}");
    }

    fn failure_report() -> DsnRequest {
        DsnRequest {
            notify: DsnNotify::On {
                success: false,
                failure: true,
                delay: false,
            },
            ret: None,
            envelope_id: None,
        }
    }

    #[test]
    fn the_original_recipient_of_a_dsn_is_the_address_as_written() {
        let to = envelope("a@x.org", &["j\u{fc}rgen+a=b@b\u{fc}cher.example"])
            .with_dsn(failure_report());
        // Where the server takes UTF-8 the address goes as it is, but for
        // the characters `ORCPT` cannot carry.
        assert_eq!(
            plan_lines(&to, b"x\r\n", &["DSN", "SMTPUTF8"])[1],
            "RCPT TO:<j\u{fc}rgen+a=b@b\u{fc}cher.example> NOTIFY=FAILURE ORCPT=utf-8;j\u{fc}rgen\\x{2B}a\\x{3D}b@b\u{fc}cher.example\r\n"
        );
        // Otherwise the original is named in its 7-bit form (RFC 6533)
        // while the server is asked for the punycode address.
        let ascii_local =
            envelope("a@x.org", &["bob@b\u{fc}cher.example"]).with_dsn(failure_report());
        assert_eq!(
            plan_lines(&ascii_local, b"x\r\n", &["DSN"])[1],
            "RCPT TO:<bob@xn--bcher-kva.example> NOTIFY=FAILURE ORCPT=utf-8;bob@b\\x{FC}cher.example\r\n"
        );
    }

    #[test]
    fn dsn_never_and_the_default_choice() {
        let never = envelope("a@x.org", &["b@y.org"]).with_dsn(DsnRequest {
            notify: DsnNotify::Never,
            ret: Some(DsnReturn::Full),
            envelope_id: None,
        });
        assert_eq!(
            plan_lines(&never, b"x\r\n", &["DSN"]),
            [
                "MAIL FROM:<a@x.org> RET=FULL\r\n",
                "RCPT TO:<b@y.org> NOTIFY=NEVER\r\n"
            ]
        );
        let server_default = envelope("a@x.org", &["b@y.org"]).with_dsn(DsnRequest {
            notify: DsnNotify::On {
                success: false,
                failure: false,
                delay: false,
            },
            ret: None,
            envelope_id: None,
        });
        assert_eq!(
            plan_lines(&server_default, b"x\r\n", &["DSN"]),
            ["MAIL FROM:<a@x.org>\r\n", "RCPT TO:<b@y.org>\r\n"]
        );
    }

    #[test]
    fn repeated_recipients_are_asked_once() {
        let lines = plan_lines(
            &envelope("a@x.org", &["b@y.org", "c@z.org", "b@y.org"]),
            b"x\r\n",
            &[],
        );
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn a_message_without_recipients_is_refused() {
        assert!(refusal(&envelope("a@x.org", &[]), b"x\r\n", &[]).contains("no recipients"));
    }

    #[test]
    fn addresses_cannot_carry_commands() {
        for bad in [
            "b@y.org>\r\nRSET",
            "b@y.org\nDATA",
            "<b@y.org>",
            "b@\0y.org",
            "",
        ] {
            let to = envelope("a@x.org", &[bad]);
            let body = Body::new(b"x\r\n");
            assert!(
                Plan::new(&to, &body, &server(&[]), true).is_err(),
                "{bad:?}"
            );
        }
        let from = envelope("a@x.org\r\nRSET", &["b@y.org"]);
        assert!(Plan::new(&from, &Body::new(b"x\r\n"), &server(&[]), true).is_err());
    }

    #[test]
    fn the_null_sender_is_allowed() {
        let lines = plan_lines(&envelope("", &["b@y.org"]), b"x\r\n", &[]);
        assert_eq!(lines.first().unwrap(), "MAIL FROM:<>\r\n");
    }

    #[test]
    fn xtext_escapes_plus_equals_and_unprintable_bytes() {
        assert_eq!(xtext("plain-id.42"), "plain-id.42");
        assert_eq!(xtext("a+b=c d"), "a+2Bb+3Dc+20d");
        assert_eq!(xtext("\u{e9}"), "+C3+A9");
    }
}
