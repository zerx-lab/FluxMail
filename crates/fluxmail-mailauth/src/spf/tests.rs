use std::net::IpAddr;

use super::*;
use crate::tests::Zone;

const NOW: u64 = 1_800_000_000;
const SUITE: &str = include_str!("suite.tsv");

/// Reads the escapes of the suite file: `\\` and `\xNN`.
fn unescape(text: &str) -> String {
    let mut output = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            output.push(ch);
            continue;
        }
        match chars.next() {
            Some('x') => {
                let digits: String = chars.by_ref().take(2).collect();
                output.push(char::from(u8::from_str_radix(&digits, 16).unwrap()));
            }
            Some(other) => output.push(other),
            None => panic!("dangling backslash in {text:?}"),
        }
    }
    output
}

fn name(verdict: SpfVerdict) -> &'static str {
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

fn run(zone: &Zone, ip: &str, helo: &str, sender: &str) -> Evaluation {
    // Section 2.4: a null sender is checked as `postmaster@<helo>`.
    let sender = if sender.is_empty() {
        format!("postmaster@{helo}")
    } else {
        sender.to_owned()
    };
    check_host(
        zone,
        &Subject {
            ip: ip.parse().unwrap(),
            helo,
            sender: &sender,
            receiver: "unknown",
            now: NOW,
        },
    )
}

/// The suite cases whose expected answer needs a DNS name the `Dns` contract
/// refuses to query: it takes names made of letters, digits, `-`, `_` and dots
/// only, so that nothing a record holds reaches the DNS-over-HTTPS URL. The
/// records are valid, the names they expand to are skipped, nothing matches,
/// and the answer is the one of a mechanism that found no address.
const NOT_QUERYABLE: &[(&str, &str)] = &[
    ("a-colon-domain", "neutral"),
    ("a-colon-domain-ip4mapped", "neutral"),
    ("mx-colon-domain", "neutral"),
    ("mx-colon-domain-ip4mapped", "neutral"),
    ("macro-mania-in-domain", "fail"),
];

/// Every case of the OpenSPF test suite for RFC 7208 (release 2014.04), run
/// against a fake resolver built from each section's zone data.
#[test]
fn the_openspf_suite_passes() {
    let mut zone = Zone::default();
    let mut section = String::new();
    let mut failures = Vec::new();
    let mut ran = 0;
    for line in SUITE
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields.as_slice() {
            ["@", description] => {
                zone = Zone::default();
                section = (*description).to_owned();
            }
            ["z", owner, "txt", text] => zone.put(owner, &unescape(text)),
            ["z", owner, "a" | "aaaa", ip] => zone.address(owner, ip),
            ["z", owner, "mx", preference, host] => {
                zone.exchanger(owner, preference.parse().unwrap(), host);
            }
            ["z", owner, "ptr", host] => zone.pointer_at(owner, host),
            ["z", owner, "cname", target] => zone.alias(owner, target),
            ["x", owner] => zone.declare(owner),
            ["o", owner] => zone.time_out(owner, false),
            ["o", owner, "txt"] => zone.time_out(owner, true),
            ["t", case, helo, host, sender, accepted, explanation] => {
                ran += 1;
                let evaluation = run(&zone, host, &unescape(helo), &unescape(sender));
                let got = name(evaluation.verdict);
                let accepted = NOT_QUERYABLE
                    .iter()
                    .find(|(known, _)| known == case)
                    .map_or(*accepted, |(_, answer)| *answer);
                if !accepted.split('|').any(|result| result == got) {
                    failures.push(format!("{section} / {case}: {got}, wanted {accepted}"));
                    continue;
                }
                match *explanation {
                    "-" => {}
                    "DEFAULT" => {
                        if evaluation.explanation.is_some() {
                            failures.push(format!(
                                "{section} / {case}: explanation {:?}, wanted none",
                                evaluation.explanation
                            ));
                        }
                    }
                    wanted => {
                        if evaluation.explanation.as_deref() != Some(&unescape(wanted)) {
                            failures.push(format!(
                                "{section} / {case}: explanation {:?}, wanted {wanted:?}",
                                evaluation.explanation
                            ));
                        }
                    }
                }
            }
            other => panic!("unreadable suite line {other:?}"),
        }
    }
    assert_eq!(ran, 200, "the suite has 200 cases");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// ------------------------------------------------------ beyond the suite

fn zone(records: &[(&str, &str)]) -> Zone {
    let zone = Zone::default();
    for (owner, text) in records {
        zone.put(owner, text);
    }
    zone
}

fn verdict(zone: &Zone, ip: &str, sender: &str) -> SpfVerdict {
    run(zone, ip, "mail.example.net", sender).verdict
}

#[test]
fn the_tenth_lookup_is_allowed_and_the_eleventh_is_a_permanent_error() {
    for (terms, expected) in [(10, SpfVerdict::Pass), (11, SpfVerdict::PermError)] {
        let zone = Zone::default();
        let mut record = String::from("v=spf1");
        for index in 0..terms {
            record.push_str(&format!(" a:h{index}.example.com"));
            // A record that does not match keeps the evaluation going and is
            // no void lookup.
            zone.address(&format!("h{index}.example.com"), "198.51.100.1");
        }
        record.push_str(" ip4:192.0.2.1 -all");
        zone.put("example.com", &record);
        assert_eq!(
            verdict(&zone, "192.0.2.1", "ada@example.com"),
            expected,
            "{terms} lookups"
        );
    }
}

#[test]
fn a_third_void_lookup_is_a_permanent_error() {
    for (voids, expected) in [(2, SpfVerdict::Pass), (3, SpfVerdict::PermError)] {
        let zone = Zone::default();
        let mut record = String::from("v=spf1");
        for index in 0..voids {
            record.push_str(&format!(" a:none{index}.example.com"));
        }
        record.push_str(" ip4:192.0.2.1 -all");
        zone.put("example.com", &record);
        assert_eq!(
            verdict(&zone, "192.0.2.1", "ada@example.com"),
            expected,
            "{voids} void lookups"
        );
    }
}

#[test]
fn mechanisms_that_match_before_the_limit_never_reach_it() {
    // The match ends the evaluation: later terms are not even looked at.
    let zone = zone(&[(
        "example.com",
        "v=spf1 ip4:192.0.2.0/24 include:a.example.org include:b.example.org \
         include:c.example.org include:d.example.org include:e.example.org \
         include:f.example.org include:g.example.org include:h.example.org \
         include:i.example.org include:j.example.org include:k.example.org -all",
    )]);
    assert_eq!(
        verdict(&zone, "192.0.2.9", "ada@example.com"),
        SpfVerdict::Pass
    );
}

#[test]
fn an_ipv4_mapped_client_is_checked_as_the_ipv4_address() {
    let zone = zone(&[("example.com", "v=spf1 ip4:192.0.2.0/24 -all")]);
    assert_eq!(
        verdict(&zone, "::ffff:192.0.2.7", "ada@example.com"),
        SpfVerdict::Pass
    );
    assert_eq!(
        verdict(&zone, "::ffff:203.0.113.7", "ada@example.com"),
        SpfVerdict::Fail
    );
}

#[test]
fn an_ipv6_client_matches_ip6_and_aaaa_but_never_ip4_or_a_records() {
    let zone = zone(&[("example.com", "v=spf1 ip4:192.0.2.1 a:v6.example.com -all")]);
    zone.address("v6.example.com", "192.0.2.1");
    zone.address("v6.example.com", "2001:db8::25");
    assert_eq!(
        verdict(&zone, "2001:db8::25", "ada@example.com"),
        SpfVerdict::Pass
    );
    assert_eq!(
        verdict(&zone, "2001:db8::26", "ada@example.com"),
        SpfVerdict::Fail
    );
}

#[test]
fn a_dns_failure_is_a_temporary_error_even_after_other_terms() {
    let zone = zone(&[("example.com", "v=spf1 mx:mx.example.com -all")]);
    zone.time_out("mx.example.com", true);
    assert_eq!(
        verdict(&zone, "192.0.2.1", "ada@example.com"),
        SpfVerdict::TempError
    );
}

#[test]
fn the_first_matching_directive_decides_and_qualifiers_map_to_results() {
    let zone = zone(&[
        ("pass.example.com", "v=spf1 ip4:192.0.2.1 -all"),
        ("fail.example.com", "v=spf1 -ip4:192.0.2.1 +all"),
        ("soft.example.com", "v=spf1 ~ip4:192.0.2.1 -all"),
        ("neutral.example.com", "v=spf1 ?ip4:192.0.2.1 -all"),
        ("none.example.com", "v=spf1 ip4:198.51.100.1"),
    ]);
    for (domain, expected) in [
        ("pass.example.com", SpfVerdict::Pass),
        ("fail.example.com", SpfVerdict::Fail),
        ("soft.example.com", SpfVerdict::SoftFail),
        ("neutral.example.com", SpfVerdict::Neutral),
        // No directive matched and there is no redirect: neutral.
        ("none.example.com", SpfVerdict::Neutral),
        // No record at all: none.
        ("nothing.example.com", SpfVerdict::None),
    ] {
        assert_eq!(
            verdict(&zone, "192.0.2.1", &format!("ada@{domain}")),
            expected,
            "{domain}"
        );
    }
}

#[test]
fn a_null_sender_is_checked_as_postmaster_at_the_helo_name() {
    let zone = zone(&[("mail.example.net", "v=spf1 ip4:192.0.2.1 -all")]);
    let evaluation = run(&zone, "192.0.2.1", "mail.example.net", "");
    assert_eq!(evaluation.verdict, SpfVerdict::Pass);
}

#[test]
fn macros_expand_from_the_sender_the_client_and_the_checked_domain() {
    let zone = zone(&[(
        "example.com",
        "v=spf1 exists:%{l}.%{o}.%{ir}.%{v}.%{h}._spf.%{d2} -all",
    )]);
    zone.address(
        "ada.example.com.2.0.0.192.in-addr.mail.example.net._spf.example.com",
        "127.0.0.2",
    );
    // `%{ir}` is the address reversed: 192.0.0.2 -> 2.0.0.192.
    assert_eq!(
        verdict(&zone, "192.0.0.2", "ada@example.com"),
        SpfVerdict::Pass
    );
}

#[test]
fn an_explanation_is_only_given_for_a_failure_and_only_from_a_valid_record() {
    let zone = zone(&[
        ("example.com", "v=spf1 -all exp=why.example.com"),
        ("why.example.com", "%{i} may not send as %{s}"),
        ("soft.example.com", "v=spf1 ~all exp=why.example.com"),
    ]);
    let failed = run(&zone, "192.0.2.1", "mail.example.net", "ada@example.com");
    assert_eq!(failed.verdict, SpfVerdict::Fail);
    assert_eq!(
        failed.explanation.as_deref(),
        Some("192.0.2.1 may not send as ada@example.com")
    );
    let soft = run(
        &zone,
        "192.0.2.1",
        "mail.example.net",
        "ada@soft.example.com",
    );
    assert_eq!(soft.verdict, SpfVerdict::SoftFail);
    assert_eq!(soft.explanation, None);
}

#[test]
fn the_receivers_name_and_the_time_expand_in_an_explanation() {
    let zone = zone(&[
        ("example.com", "v=spf1 -all exp=why.example.com"),
        ("why.example.com", "%{r} at %{t}"),
    ]);
    let evaluation = check_host(
        &zone,
        &Subject {
            ip: "192.0.2.1".parse::<IpAddr>().unwrap(),
            helo: "mail.example.net",
            sender: "ada@example.com",
            receiver: "mx.recv.test",
            now: NOW,
        },
    );
    assert_eq!(
        evaluation.explanation.as_deref(),
        Some("mx.recv.test at 1800000000")
    );
}
