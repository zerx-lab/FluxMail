//! Service discovery by DNS SRV records (RFC 6186, with RFC 8314's
//! preference for implicit TLS).
//!
//! The SRV names come in the order a client should prefer them: IMAP over
//! POP3, and within a protocol the implicit-TLS service (`_imaps`,
//! `_pop3s`, `_submissions`) over the one that upgrades with STARTTLS. A
//! lookup stops at the first service that has a usable record.
//!
//! A service's records are tried in the order RFC 2782 gives: by priority,
//! and within one priority by a draw weighted by each record's weight.
//!
//! SRV answers are not authenticated unless the zone is signed, and they
//! decide where a password goes, so a target outside the address's own
//! registrable domain is taken only from an answer the resolver validated
//! with DNSSEC; the next record in order is used instead.

use fluxmail_proto::Security::{StartTls, Tls};
use fluxmail_proto::{
    Auth, Endpoint, ImapSettings, Pop3Retention, Pop3Settings, Security, ServerSettings,
};

use crate::dns::{Resolver, Srv};
use crate::tally::Tally;
use crate::template::Identity;
use crate::valid;

/// Draws the weighted choice of RFC 2782: a number from 0 to `bound`, both
/// included, every one as likely as another. Injected so that tests are
/// deterministic.
pub(crate) type Random = dyn Fn(u32) -> u32 + Send + Sync;

/// [`Random`] from the operating system. Should the system fail to give
/// randomness, the draw is 0: the records still come in a valid order, only
/// without the load spreading.
pub(crate) fn system_random(bound: u32) -> u32 {
    let draw = getrandom::u64().unwrap_or(0);
    let range = u64::from(bound).saturating_add(1);
    u32::try_from(draw % range).unwrap_or(0)
}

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
    random: &Random,
    tally: &mut Tally,
) -> Option<ServerSettings> {
    let domain = identity.domain();
    let (protocol, incoming) = INCOMING.iter().find_map(|(label, protocol, security)| {
        let (host, port) = target(resolver, label, domain, random, tally)?;
        let endpoint = Endpoint {
            host,
            port,
            security: *security,
        };
        Some((*protocol, endpoint))
    })?;
    let outgoing = SUBMISSION.iter().find_map(|(label, security)| {
        let (host, port) = target(resolver, label, domain, random, tally)?;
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
            retention: Pop3Retention::Keep,
            sieve: None,
        }),
    })
}

/// The CardDAV server of `domain`, as `_carddavs._tcp.domain` names it
/// (RFC 6764): the HTTPS target and port, with the path from the service's
/// TXT record (`path=/…`), defaulting to `/`. Only the implicit-TLS service
/// is used; the connector never sends credentials in clear text.
pub(crate) fn carddav(
    resolver: &Resolver<'_>,
    domain: &str,
    random: &Random,
    tally: &mut Tally,
) -> Option<String> {
    let (host, port) = target(resolver, "_carddavs", domain, random, tally)?;
    let label = format!("_carddavs._tcp.{domain}");
    let path = tally
        .note(resolver.txt(&label))
        .and_then(|answer| {
            answer
                .records
                .into_iter()
                .find_map(|record| carddav_path(&record))
        })
        .unwrap_or_else(|| "/".to_owned());
    let authority = if port == 443 {
        host
    } else {
        format!("{host}:{port}")
    };
    let url = format!("https://{authority}{path}");
    (valid::https_host(&url).is_some()).then_some(url)
}

/// The `path=` value of a CardDAV service TXT record: an absolute path
/// without whitespace or controls.
fn carddav_path(record: &str) -> Option<String> {
    let path = record
        .split_ascii_whitespace()
        .find_map(|field| field.strip_prefix("path="))?;
    (path.starts_with('/')
        && path.len() <= 2048
        && path.bytes().all(|byte| byte.is_ascii_graphic()))
    .then(|| path.to_owned())
}

/// The ManageSieve server of `domain`, as `_sieve._tcp.domain` names it
/// (RFC 5804 §1.8). ManageSieve upgrades to TLS with STARTTLS (RFC 5804
/// §2.2), so the endpoint is never implicit TLS.
pub(crate) fn sieve(
    resolver: &Resolver<'_>,
    domain: &str,
    random: &Random,
    tally: &mut Tally,
) -> Option<Endpoint> {
    let (host, port) = target(resolver, "_sieve", domain, random, tally)?;
    Some(Endpoint {
        host,
        port,
        security: StartTls,
    })
}

/// The host and port to use for `label._tcp.domain`: the first record, in
/// the order of [`order`], that may be trusted.
pub(crate) fn target(
    resolver: &Resolver<'_>,
    label: &str,
    domain: &str,
    random: &Random,
    tally: &mut Tally,
) -> Option<(String, u16)> {
    let answer = tally.note(resolver.srv(&format!("{label}._tcp.{domain}")))?;
    let authenticated = answer.authenticated;
    order(answer.records, random)
        .into_iter()
        .find(|record| authenticated || valid::same_site(&record.target, domain))
        .map(|record| (record.target, record.port))
}

/// `records` in the order RFC 2782 has a client try them: lowest priority
/// first, and within a priority one record after another drawn by weight.
/// Records of weight 0 lead their priority and are drawn only when the
/// draw is 0, so they are the least likely choice among weighted ones.
fn order(mut records: Vec<Srv>, random: &Random) -> Vec<Srv> {
    records.sort_by_key(|record| (record.priority, record.weight != 0));
    let mut ordered = Vec::with_capacity(records.len());
    let mut pending = records.into_iter().peekable();
    while let Some(priority) = pending.peek().map(|record| record.priority) {
        let mut group = Vec::new();
        while let Some(record) = pending.next_if(|record| record.priority == priority) {
            group.push(record);
        }
        while !group.is_empty() {
            let total: u32 = group.iter().map(|record| u32::from(record.weight)).sum();
            let point = random(total).min(total);
            let mut running = 0u32;
            // The first record whose running sum of weights reaches the draw.
            let index = group
                .iter()
                .position(|record| {
                    running = running.saturating_add(u32::from(record.weight));
                    running >= point
                })
                .unwrap_or(0);
            ordered.push(group.remove(index));
        }
    }
    ordered
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::EmailAddress;

    use super::*;
    use crate::testing::{RESOLVERS, Reply, Script, doh};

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

    /// A draw that always lands on the first record of a priority.
    fn first(_: u32) -> u32 {
        0
    }

    fn run(script: &Script) -> Option<ServerSettings> {
        let address = EmailAddress::parse("ann@example.org").unwrap();
        let identity = Identity::new(&address).unwrap();
        let resolver = Resolver::new(script, RESOLVERS);
        discover(&resolver, &identity, &first, &mut Tally::default())
    }

    /// The draws of `values`, one per call, then the last one again.
    fn draws(values: &[u32]) -> impl Fn(u32) -> u32 + Send + Sync + use<> {
        let values = values.to_vec();
        let next = std::sync::atomic::AtomicUsize::new(0);
        move |_| {
            let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            values
                .get(index)
                .or(values.last())
                .copied()
                .unwrap_or_default()
        }
    }

    fn record(priority: u16, weight: u16, target: &str) -> Srv {
        Srv {
            priority,
            weight,
            port: 993,
            target: target.to_owned(),
        }
    }

    fn targets(records: Vec<Srv>) -> Vec<String> {
        records.into_iter().map(|record| record.target).collect()
    }

    fn own_target(script: &Script, random: &Random) -> Option<(String, u16)> {
        let resolver = Resolver::new(script, RESOLVERS);
        target(
            &resolver,
            "_imaps",
            "example.org",
            random,
            &mut Tally::default(),
        )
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
        assert_eq!(pop3.retention, Pop3Retention::Keep);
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
    fn the_lowest_priority_wins_and_the_weight_decides_within_it() {
        let published = records(
            33,
            false,
            &[
                "20 90 993 backup.example.org.",
                "10 10 993 light.example.org.",
                "10 70 993 heavy.example.org.",
            ],
        );
        let script = Script::default().reply(&srv_url("_imaps"), published);
        let host = |draw: u32| own_target(&script, &move |_| draw).map(|(host, _)| host);
        // The weights 10 and 70 cut the draws 0 to 80 at 10.
        assert_eq!(host(0).as_deref(), Some("light.example.org"));
        assert_eq!(host(10).as_deref(), Some("light.example.org"));
        assert_eq!(host(11).as_deref(), Some("heavy.example.org"));
        assert_eq!(host(80).as_deref(), Some("heavy.example.org"));
    }

    #[test]
    fn records_are_ordered_by_priority_then_by_successive_weighted_draws() {
        let records = || {
            vec![
                record(20, 90, "backup.example.org"),
                record(10, 10, "light.example.org"),
                record(10, 70, "heavy.example.org"),
                record(10, 0, "spare.example.org"),
            ]
        };
        // A draw of 0 takes the first record each time: the weight-0 one
        // leads its priority.
        assert_eq!(
            targets(order(records(), &first)),
            [
                "spare.example.org",
                "light.example.org",
                "heavy.example.org",
                "backup.example.org"
            ]
        );
        // The highest draw lands on the last weighted record each time.
        assert_eq!(
            targets(order(records(), &|bound| bound)),
            [
                "heavy.example.org",
                "light.example.org",
                "spare.example.org",
                "backup.example.org"
            ]
        );
        // A draw in between: 40 of 80 falls in the heavy record's share;
        // the light one is all that is left with a weight, then the spare.
        assert_eq!(
            targets(order(records(), &draws(&[40, 5, 0]))),
            [
                "heavy.example.org",
                "light.example.org",
                "spare.example.org",
                "backup.example.org"
            ]
        );
    }

    #[test]
    fn a_draw_beyond_the_total_weight_is_clamped() {
        let ordered = order(
            vec![record(0, 1, "a.example.org"), record(0, 2, "b.example.org")],
            &|_| u32::MAX,
        );
        assert_eq!(targets(ordered), ["b.example.org", "a.example.org"]);
    }

    #[test]
    fn the_next_record_is_used_when_the_drawn_one_cannot_be_trusted() {
        let published = |authenticated| {
            records(
                33,
                authenticated,
                &["0 100 993 imap.hoster.net.", "0 1 993 imap.example.org."],
            )
        };
        // The draw lands in the foreign record's share of 101.
        let script = Script::default().reply(&srv_url("_imaps"), published(false));
        assert_eq!(
            own_target(&script, &|_| 50),
            Some(("imap.example.org".into(), 993))
        );
        // Signed, the same draw keeps the foreign record.
        let script = Script::default().reply(&srv_url("_imaps"), published(true));
        assert_eq!(
            own_target(&script, &|_| 50),
            Some(("imap.hoster.net".into(), 993))
        );
    }

    #[test]
    fn the_system_draw_stays_within_its_bound() {
        assert_eq!(system_random(0), 0);
        for _ in 0..64 {
            assert!(system_random(7) <= 7);
        }
        let _ = system_random(u32::MAX);
    }

    #[test]
    fn the_carddav_record_names_an_https_url_with_its_txt_path() {
        let carddav_url = |label: &str, kind: &str| doh(&format!("{label}._tcp.example.org"), kind);
        let script = Script::default()
            .reply(
                &carddav_url("_carddavs", "SRV"),
                records(33, false, &["0 1 8443 carddav.example.org."]),
            )
            .reply(
                &carddav_url("_carddavs", "TXT"),
                Reply::Document(
                    r#"{"Status":0,"AD":false,"Answer":[{"name":"x.","type":16,"TTL":60,"data":"\"path=/dav/\""}]}"#
                        .into(),
                ),
            );
        let resolver = Resolver::new(&script, RESOLVERS);
        assert_eq!(
            carddav(&resolver, "example.org", &first, &mut Tally::default()).as_deref(),
            Some("https://carddav.example.org:8443/dav/")
        );

        // Without TXT the root path is used; a foreign target needs DNSSEC.
        let script = Script::default().reply(
            &carddav_url("_carddavs", "SRV"),
            records(33, false, &["0 1 443 carddav.example.org."]),
        );
        let resolver = Resolver::new(&script, RESOLVERS);
        assert_eq!(
            carddav(&resolver, "example.org", &first, &mut Tally::default()).as_deref(),
            Some("https://carddav.example.org/")
        );
        let script = Script::default().reply(
            &carddav_url("_carddavs", "SRV"),
            records(33, false, &["0 1 443 carddav.hoster.net."]),
        );
        let resolver = Resolver::new(&script, RESOLVERS);
        assert_eq!(
            carddav(&resolver, "example.org", &first, &mut Tally::default()),
            None
        );
    }

    #[test]
    fn the_sieve_record_names_a_starttls_endpoint() {
        let script = Script::default().reply(
            &srv_url("_sieve"),
            records(33, false, &["0 1 4190 sieve.example.org."]),
        );
        let resolver = Resolver::new(&script, RESOLVERS);
        let endpoint = sieve(&resolver, "example.org", &first, &mut Tally::default());
        assert_eq!(
            endpoint,
            Some(Endpoint {
                host: "sieve.example.org".into(),
                port: 4190,
                security: StartTls
            })
        );
        // No record, or one that cannot be trusted: no ManageSieve server.
        for reply in [
            Reply::Nothing,
            records(33, false, &["0 1 4190 sieve.hoster.net."]),
        ] {
            let script = Script::default().reply(&srv_url("_sieve"), reply);
            let resolver = Resolver::new(&script, RESOLVERS);
            assert_eq!(
                sieve(&resolver, "example.org", &first, &mut Tally::default()),
                None
            );
        }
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
