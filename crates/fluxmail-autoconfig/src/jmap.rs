//! JMAP discovery (RFC 8620 §2.2): `https://<domain>/.well-known/jmap`
//! redirects to the session resource, and `_jmap._tcp.<domain>` names the
//! host to ask when the domain's own web server does not serve it.
//!
//! The session resource needs a login, so an anonymous probe sees either
//! the session itself or a `401` that challenges for credentials. Either
//! is taken as proof, but nothing else is: a `401` without a Basic or
//! Bearer challenge, or any other status, is some other server.

use std::collections::HashMap;

use fluxmail_proto::{Auth, JmapSettings, ServerSettings};
use serde::Deserialize;

use crate::dns::Resolver;
use crate::fetch::{Fetch, Request, Response};
use crate::srv::{self, Random};
use crate::tally::Tally;
use crate::template::Identity;
use crate::valid;

/// The capability every session lists (RFC 8620 §2).
const CORE: &str = "urn:ietf:params:jmap:core";

const HTTPS_PORT: u16 = 443;

/// The JMAP account `identity`'s domain offers: through its own
/// `.well-known/jmap`, else through the host its `_jmap._tcp` record names
/// (only when `resolver` is given).
pub(crate) fn discover(
    fetch: &dyn Fetch,
    resolver: Option<&Resolver<'_>>,
    random: &Random,
    identity: &Identity<'_>,
    tally: &mut Tally,
) -> Option<ServerSettings> {
    let domain = identity.domain();
    if let Some(settings) = probe(
        fetch,
        &format!("https://{domain}/.well-known/jmap"),
        identity,
        tally,
    ) {
        return Some(settings);
    }
    let (host, port) = srv::target(resolver?, "_jmap", domain, random, tally)?;
    let url = if port == HTTPS_PORT {
        format!("https://{host}/.well-known/jmap")
    } else {
        format!("https://{host}:{port}/.well-known/jmap")
    };
    probe(fetch, &url, identity, tally)
}

fn probe(
    fetch: &dyn Fetch,
    url: &str,
    identity: &Identity<'_>,
    tally: &mut Tally,
) -> Option<ServerSettings> {
    let request = Request {
        accept: Some("application/json"),
        ..Request::get(url)
    };
    let response = tally.note(fetch.send(&request))?;
    let auth = recognise(&response)?;
    Some(ServerSettings::Jmap(JmapSettings {
        session_url: response.url,
        username: identity.address().to_owned(),
        auth,
        account_id: None,
    }))
}

#[derive(Deserialize)]
struct Session {
    capabilities: HashMap<String, serde_json::Value>,
}

/// How to sign in to the JMAP server that gave `response`; `None` when it
/// is not one. The session URL must be a plain HTTPS URL: a redirect chain
/// that ended anywhere else is refused.
fn recognise(response: &Response) -> Option<Auth> {
    valid::https_host(&response.url)?;
    match response.status {
        200 => {
            let session: Session = serde_json::from_str(response.body.as_deref()?).ok()?;
            session
                .capabilities
                .contains_key(CORE)
                .then_some(Auth::Password)
        }
        401 => {
            let challenge = response.authenticate.as_deref()?.to_ascii_lowercase();
            // Basic takes the person's password; a server that only
            // challenges for a bearer token wants an API token.
            if challenge.contains("basic") {
                Some(Auth::Password)
            } else if challenge.contains("bearer") {
                Some(Auth::Token)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::EmailAddress;

    use super::*;
    use crate::testing::{RESOLVERS, Reply, Script, doh};

    const WELL_KNOWN: &str = "https://example.org/.well-known/jmap";
    const SESSION: &str = "https://jmap.example.org/session";

    fn run(script: &Script, dns: bool) -> Option<ServerSettings> {
        let address = EmailAddress::parse("ann@example.org").unwrap();
        let identity = Identity::new(&address).unwrap();
        let resolver = Resolver::new(script, RESOLVERS);
        discover(
            script,
            dns.then_some(&resolver),
            &|_| 0,
            &identity,
            &mut Tally::default(),
        )
    }

    fn jmap(settings: Option<ServerSettings>) -> JmapSettings {
        match settings {
            Some(ServerSettings::Jmap(jmap)) => jmap,
            other => panic!("not JMAP: {other:?}"),
        }
    }

    fn challenge(url: Option<&str>, header: Option<&str>) -> Reply {
        Reply::Status {
            status: 401,
            url: url.map(str::to_owned),
            authenticate: header.map(str::to_owned),
            body: None,
        }
    }

    #[test]
    fn a_redirect_to_a_challenging_session_resource_is_a_jmap_server() {
        let script = Script::default().reply(
            WELL_KNOWN,
            challenge(Some(SESSION), Some(r#"Basic realm="jmap""#)),
        );
        let found = jmap(run(&script, true));
        assert_eq!(found.session_url, SESSION);
        assert_eq!(found.username, "ann@example.org");
        assert_eq!(found.auth, Auth::Password);
        assert_eq!(script.asked(), [WELL_KNOWN]);
        let asked = script.requests();
        assert!(asked.iter().all(|asked| asked.follow_redirects));
    }

    #[test]
    fn a_bearer_only_challenge_means_an_api_token() {
        let script = Script::default().reply(WELL_KNOWN, challenge(None, Some("Bearer")));
        let found = jmap(run(&script, true));
        assert_eq!(found.session_url, WELL_KNOWN);
        assert_eq!(found.auth, Auth::Token);
    }

    #[test]
    fn a_served_session_is_recognised_by_its_core_capability() {
        let session = Reply::Document(
            r#"{"capabilities":{"urn:ietf:params:jmap:core":{},"urn:ietf:params:jmap:mail":{}},
                "accounts":{}}"#
                .into(),
        );
        let script = Script::default().reply(WELL_KNOWN, session);
        assert_eq!(jmap(run(&script, true)).auth, Auth::Password);

        for body in [
            "<html>welcome</html>",
            r#"{"capabilities":{}}"#,
            r#"{"capabilities":{"urn:ietf:params:jmap:mail":{}}}"#,
            r#"{"other":1}"#,
        ] {
            let script = Script::default()
                .reply(WELL_KNOWN, Reply::Document(body.into()))
                .reply(&doh("_jmap._tcp.example.org", "SRV"), Reply::Nothing);
            assert_eq!(run(&script, true), None, "{body}");
        }
    }

    #[test]
    fn other_servers_are_not_taken_for_jmap() {
        for reply in [
            challenge(None, None),
            challenge(None, Some("Digest realm=x")),
            Reply::Status {
                status: 404,
                url: None,
                authenticate: None,
                body: Some("not found".into()),
            },
            Reply::Status {
                status: 403,
                url: None,
                authenticate: Some("Basic".into()),
                body: None,
            },
            Reply::Nothing,
            Reply::Unreachable,
        ] {
            let script = Script::default().reply(WELL_KNOWN, reply);
            assert_eq!(run(&script, false), None);
        }
    }

    #[test]
    fn a_redirect_that_ends_off_https_or_on_a_private_host_is_refused() {
        for end in [
            "http://jmap.example.org/session",
            "https://127.0.0.1/session",
            "https://user:pw@jmap.example.org/session",
        ] {
            let script = Script::default().reply(WELL_KNOWN, challenge(Some(end), Some("Basic")));
            assert_eq!(run(&script, false), None, "{end}");
        }
    }

    #[test]
    fn the_srv_record_names_the_host_when_the_domain_serves_nothing() {
        let srv = Reply::Document(
            r#"{"Status":0,"Answer":[{"name":"x.","type":33,"TTL":60,"data":"0 1 8443 jmap.example.org."}]}"#
                .into(),
        );
        let probe = "https://jmap.example.org:8443/.well-known/jmap";
        let script = Script::default()
            .reply(WELL_KNOWN, Reply::Nothing)
            .reply(&doh("_jmap._tcp.example.org", "SRV"), srv)
            .reply(probe, challenge(Some(SESSION), Some("Basic")));
        let found = jmap(run(&script, true));
        assert_eq!(found.session_url, SESSION);
        assert_eq!(
            script.asked(),
            [
                WELL_KNOWN.to_owned(),
                doh("_jmap._tcp.example.org", "SRV"),
                probe.to_owned()
            ]
        );
    }

    #[test]
    fn the_default_port_is_left_out_of_the_probe_url() {
        let srv = Reply::Document(
            r#"{"Status":0,"Answer":[{"name":"x.","type":33,"TTL":60,"data":"0 1 443 jmap.example.org."}]}"#
                .into(),
        );
        let script = Script::default()
            .reply(WELL_KNOWN, Reply::Nothing)
            .reply(&doh("_jmap._tcp.example.org", "SRV"), srv)
            .reply(
                "https://jmap.example.org/.well-known/jmap",
                challenge(None, Some("Basic")),
            );
        assert_eq!(
            jmap(run(&script, true)).session_url,
            "https://jmap.example.org/.well-known/jmap"
        );
    }

    #[test]
    fn without_a_resolver_only_the_well_known_url_is_tried() {
        let script = Script::default().reply(WELL_KNOWN, Reply::Nothing);
        assert_eq!(run(&script, false), None);
        assert_eq!(script.asked(), [WELL_KNOWN]);
    }
}
