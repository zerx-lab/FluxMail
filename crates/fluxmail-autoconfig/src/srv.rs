//! Service discovery by DNS SRV records (RFC 6186, with RFC 8314's
//! preference for implicit TLS).
//!
//! The SRV names come in the order a client should prefer them: IMAP over
//! POP3, and within a protocol the implicit-TLS service (`_imaps`,
//! `_pop3s`, `_submissions`) over the one that upgrades with STARTTLS. A
//! lookup stops at the first service that has a usable record.
//!
//! SRV answers are not authenticated unless the zone is signed, and they
//! decide where a password goes, so a target outside the address's own
//! registrable domain is taken only from an answer the resolver validated
//! with DNSSEC.

use fluxmail_proto::Security::{StartTls, Tls};
use fluxmail_proto::{Auth, Endpoint, ImapSettings, Pop3Settings, Security, ServerSettings};

use crate::dns::Resolver;
use crate::tally::Tally;
use crate::template::Identity;
use crate::valid;

#[derive(Clone, Copy)]
enum Protocol {
    Imap,
    Pop3,
}

const INCOMING: [(&str, Protocol, Security); 4] = [
    ("_imaps", Protocol::Imap, Tls),
    ("_imap", Protocol::Imap, StartTls),
    ("_pop3s", Protocol::Pop3, Tls),
    ("_pop3", Protocol::Pop3, StartTls),
];

const SUBMISSION: [(&str, Security); 2] = [("_submissions", Tls), ("_submission", StartTls)];

/// The account `identity`'s domain advertises: an incoming server and a
/// submission server, signed in to with the address and a password. `None`
/// when either is missing.
pub(crate) fn discover(
    resolver: &Resolver<'_>,
    identity: &Identity<'_>,
    tally: &mut Tally,
) -> Option<ServerSettings> {
    let domain = identity.domain();
    let (protocol, incoming) = INCOMING.iter().find_map(|(label, protocol, security)| {
        let (host, port) = target(resolver, label, domain, tally)?;
        let endpoint = Endpoint {
            host,
            port,
            security: *security,
        };
        Some((*protocol, endpoint))
    })?;
    let outgoing = SUBMISSION.iter().find_map(|(label, security)| {
        let (host, port) = target(resolver, label, domain, tally)?;
        Some(Endpoint {
            host,
            port,
            security: *security,
        })
    })?;
    let username = identity.address().to_owned();
    Some(match protocol {
        Protocol::Imap => ServerSettings::Imap(ImapSettings {
            incoming,
            outgoing,
            username,
            auth: Auth::Password,
            sieve: None,
        }),
        Protocol::Pop3 => ServerSettings::Pop3(Pop3Settings {
            incoming,
            outgoing,
            username,
            auth: Auth::Password,
            leave_on_server: true,
        }),
    })
}

/// The host and port to use for `label._tcp.domain`: of the trusted
/// records, the lowest priority, and among those the heaviest (RFC 2782
/// asks for a weighted draw; a client configuring one account takes the
/// favourite).
pub(crate) fn target(
    resolver: &Resolver<'_>,
    label: &str,
    domain: &str,
    tally: &mut Tally,
) -> Option<(String, u16)> {
    let answer = tally.note(resolver.srv(&format!("{label}._tcp.{domain}")))?;
    let authenticated = answer.authenticated;
    answer
        .records
        .into_iter()
        .filter(|record| authenticated || valid::same_site(&record.target, domain))
        .min_by(|first, second| {
            first
                .priority
                .cmp(&second.priority)
                .then(second.weight.cmp(&first.weight))
        })
        .map(|record| (record.target, record.port))
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::EmailAddress;

    use super::*;
    use crate::testing::{RESOLVER, Reply, Script, doh};

    fn records(kind: u16, authenticated: bool, data: &[&str]) -> Reply {
        let records: Vec<String> = data
            .iter()
            .map(|data| format!(r#"{{"name":"x.","type":{kind},"TTL":60,"data":"{data}"}}"#))
            .collect();
        Reply::Document(format!(
            r#"{{"Status":0,"AD":{authenticated},"Answer":[{}]}}"#,
            records.join(",")
        ))
    }

    fn srv_url(label: &str) -> String {
        doh(&format!("{label}._tcp.example.org"), "SRV")
    }

    fn run(script: &Script) -> Option<ServerSettings> {
        let address = EmailAddress::parse("ann@example.org").unwrap();
        let identity = Identity::new(&address).unwrap();
        let resolver = Resolver::new(script, RESOLVER);
        discover(&resolver, &identity, &mut Tally::default())
    }

    fn imap(settings: Option<ServerSettings>) -> ImapSettings {
        match settings {
            Some(ServerSettings::Imap(imap)) => imap,
            other => panic!("not IMAP: {other:?}"),
        }
    }

    #[test]
    fn implicit_tls_is_preferred_and_the_search_stops_there() {
        let script = Script::default()
            .reply(
                &srv_url("_imaps"),
                records(33, false, &["0 1 993 imap.example.org."]),
            )
            .reply(
                &srv_url("_submissions"),
                records(33, false, &["0 1 465 smtp.example.org."]),
            );
        let settings = imap(run(&script));
        assert_eq!(
            settings.incoming,
            Endpoint {
                host: "imap.example.org".into(),
                port: 993,
                security: Tls
            }
        );
        assert_eq!(
            settings.outgoing,
            Endpoint {
                host: "smtp.example.org".into(),
                port: 465,
                security: Tls
            }
        );
        assert_eq!(settings.username, "ann@example.org");
        assert_eq!(settings.auth, Auth::Password);
        assert_eq!(script.asked(), [srv_url("_imaps"), srv_url("_submissions")]);
    }

    #[test]
    fn starttls_services_fill_in_when_implicit_tls_is_absent() {
        let script = Script::default()
            .reply(
                &srv_url("_imaps"),
                Reply::Document(r#"{"Status":3}"#.into()),
            )
            .reply(
                &srv_url("_imap"),
                records(33, false, &["0 1 143 imap.example.org."]),
            )
            .reply(&srv_url("_submissions"), records(33, false, &["0 0 . "]))
            .reply(
                &srv_url("_submission"),
                records(33, false, &["0 1 587 smtp.example.org."]),
            );
        let settings = imap(run(&script));
        assert_eq!(settings.incoming.security, StartTls);
        assert_eq!(settings.incoming.port, 143);
        assert_eq!(settings.outgoing.security, StartTls);
        assert_eq!(settings.outgoing.port, 587);
    }

    #[test]
    fn pop3_is_used_only_when_there_is_no_imap() {
        let script = Script::default()
            .reply(&srv_url("_imaps"), Reply::Nothing)
            .reply(&srv_url("_imap"), Reply::Nothing)
            .reply(
                &srv_url("_pop3s"),
                records(33, false, &["0 1 995 pop.example.org."]),
            )
            .reply(
                &srv_url("_submissions"),
                records(33, false, &["0 1 465 smtp.example.org."]),
            );
        let Some(ServerSettings::Pop3(pop3)) = run(&script) else {
            panic!("expected POP3");
        };
        assert_eq!(pop3.incoming.host, "pop.example.org");
        assert_eq!(pop3.incoming.security, Tls);
        assert!(pop3.leave_on_server);
        assert_eq!(pop3.username, "ann@example.org");
    }

    #[test]
    fn imap_without_submission_yields_nothing() {
        let script = Script::default()
            .reply(
                &srv_url("_imaps"),
                records(33, false, &["0 1 993 imap.example.org."]),
            )
            .reply(&srv_url("_submissions"), Reply::Nothing)
            .reply(&srv_url("_submission"), Reply::Nothing);
        assert_eq!(run(&script), None);
    }

    #[test]
    fn lowest_priority_then_heaviest_weight_wins() {
        let script = Script::default()
            .reply(
                &srv_url("_imaps"),
                records(
                    33,
                    false,
                    &[
                        "20 90 993 backup.example.org.",
                        "10 10 993 light.example.org.",
                        "10 70 993 heavy.example.org.",
                    ],
                ),
            )
            .reply(
                &srv_url("_submissions"),
                records(33, false, &["0 1 465 smtp.example.org."]),
            );
        assert_eq!(imap(run(&script)).incoming.host, "heavy.example.org");
    }

    #[test]
    fn foreign_targets_need_dnssec() {
        let hosted = "0 1 993 imap.hoster.net.";
        let submission = records(33, false, &["0 1 465 smtp.example.org."]);
        let script = Script::default()
            .reply(&srv_url("_imaps"), records(33, false, &[hosted]))
            .reply(&srv_url("_imap"), Reply::Nothing)
            .reply(&srv_url("_pop3s"), Reply::Nothing)
            .reply(&srv_url("_pop3"), Reply::Nothing)
            .reply(&srv_url("_submissions"), submission.clone());
        assert_eq!(run(&script), None);

        let script = Script::default()
            .reply(&srv_url("_imaps"), records(33, true, &[hosted]))
            .reply(&srv_url("_submissions"), submission);
        assert_eq!(imap(run(&script)).incoming.host, "imap.hoster.net");
    }

    #[test]
    fn an_unsigned_foreign_record_does_not_hide_an_own_one() {
        let script = Script::default()
            .reply(
                &srv_url("_imaps"),
                records(
                    33,
                    false,
                    &["0 100 993 imap.hoster.net.", "10 1 993 imap.example.org."],
                ),
            )
            .reply(
                &srv_url("_submissions"),
                records(33, false, &["0 1 465 smtp.example.org."]),
            );
        assert_eq!(imap(run(&script)).incoming.host, "imap.example.org");
    }

    #[test]
    fn nothing_published_is_none() {
        let script = Script::default()
            .reply(&srv_url("_imaps"), Reply::Nothing)
            .reply(&srv_url("_imap"), Reply::Nothing)
            .reply(&srv_url("_pop3s"), Reply::Nothing)
            .reply(&srv_url("_pop3"), Reply::Nothing);
        assert_eq!(run(&script), None);
        assert_eq!(script.asked().len(), 4);
    }

    #[test]
    fn a_failed_query_does_not_stop_the_next_service() {
        // `_imaps` cannot be asked; `_imap` answers.
        let script = Script::default()
            .reply(
                &srv_url("_imap"),
                records(33, false, &["0 1 143 imap.example.org."]),
            )
            .reply(
                &srv_url("_submissions"),
                records(33, false, &["0 1 465 smtp.example.org."]),
            );
        assert_eq!(imap(run(&script)).incoming.security, StartTls);
    }
}
