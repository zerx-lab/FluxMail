//! Microsoft 365 detection by Autodiscover v2.
//!
//! `autodiscover-s.outlook.com` answers an anonymous JSON request for any
//! address: a tenant's mailbox gets the Exchange Online URL back, a domain
//! that is not on Microsoft 365 is redirected to its own Autodiscover host.
//! So an answer naming a Microsoft host marks the domain as Microsoft 365,
//! whose IMAP and SMTP servers accept OAuth 2.0 only.
//!
//! The request carries the whole address to Microsoft, which is why this is
//! the last source asked.

use fluxmail_proto::{OAuthProvider, ServerSettings};
use serde::Deserialize;

use crate::fetch::{Fetch, Request};
use crate::presets;
use crate::tally::Tally;
use crate::template::{Identity, percent_encode};
use crate::valid;

const ENDPOINT: &str = "https://autodiscover-s.outlook.com/autodiscover/autodiscover.json/v1.0";

/// The preset whose servers every Microsoft 365 mailbox uses.
const PRESET: &str = "outlook.com";

#[derive(Deserialize)]
struct Reply {
    #[serde(rename = "Protocol")]
    protocol: String,
    #[serde(rename = "Url")]
    url: String,
}

/// The Microsoft settings for `identity` when its domain is on Microsoft
/// 365, else `None`.
pub(crate) fn discover(
    fetch: &dyn Fetch,
    identity: &Identity<'_>,
    tally: &mut Tally,
) -> Option<ServerSettings> {
    let url = format!(
        "{ENDPOINT}/{}?Protocol=AutodiscoverV1",
        percent_encode(identity.address())
    );
    let request = Request {
        accept: Some("application/json"),
        // A redirect is the answer for a domain that is not on Microsoft.
        follow_redirects: false,
        ..Request::get(&url)
    };
    let response = tally.note(fetch.send(&request))?;
    if response.status != 200 {
        return None;
    }
    let reply: Reply = serde_json::from_str(response.body.as_deref()?).ok()?;
    let host = valid::https_host(&reply.url)?;
    let microsoft = reply.protocol.eq_ignore_ascii_case("AutodiscoverV1")
        && presets::oauth_provider(host) == Some(OAuthProvider::Microsoft);
    if microsoft {
        presets::lookup_domain(PRESET, identity)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{Auth, EmailAddress};

    use super::*;
    use crate::testing::{Reply as Scripted, Script};

    const URL: &str = "https://autodiscover-s.outlook.com/autodiscover/autodiscover.json/v1.0/ann%40example.org?Protocol=AutodiscoverV1";

    fn run(script: &Script) -> Option<ServerSettings> {
        let address = EmailAddress::parse("ann@example.org").unwrap();
        discover(
            script,
            &Identity::new(&address).unwrap(),
            &mut Tally::default(),
        )
    }

    fn json(body: &str) -> Scripted {
        Scripted::Document(body.to_owned())
    }

    #[test]
    fn a_microsoft_365_domain_gets_the_microsoft_servers() {
        let script = Script::default().reply(
            URL,
            json(
                r#"{"Protocol":"AutodiscoverV1","Url":"https://outlook.office365.com/autodiscover/autodiscover.xml"}"#,
            ),
        );
        let Some(ServerSettings::Imap(imap)) = run(&script) else {
            panic!("expected IMAP");
        };
        assert_eq!(imap.incoming.host, "outlook.office365.com");
        assert_eq!(imap.incoming.port, 993);
        assert_eq!(imap.outgoing.host, "smtp-mail.outlook.com");
        assert_eq!(imap.outgoing.port, 587);
        assert_eq!(imap.auth, Auth::OAuth2(OAuthProvider::Microsoft));
        assert_eq!(imap.username, "ann@example.org");
        let asked = script.requests();
        assert_eq!(asked.len(), 1);
        assert!(!asked.first().unwrap().follow_redirects);
    }

    #[test]
    fn other_answers_are_not_microsoft_365() {
        for reply in [
            // An on-premises Exchange names its own host.
            json(
                r#"{"Protocol":"AutodiscoverV1","Url":"https://mail.example.org/autodiscover/autodiscover.xml"}"#,
            ),
            // A lookalike host.
            json(
                r#"{"Protocol":"AutodiscoverV1","Url":"https://outlook.office365.com.evil.net/x"}"#,
            ),
            json(r#"{"Protocol":"AutodiscoverV1","Url":"http://outlook.office365.com/x"}"#),
            json(r#"{"Protocol":"Rest","Url":"https://outlook.office365.com/api"}"#),
            json(r#"{"ErrorCode":"UserNotFound","ErrorMessage":"The given User was not found"}"#),
            json("<html></html>"),
            // A redirect to the domain's own Autodiscover host.
            Scripted::Status {
                status: 302,
                url: None,
                authenticate: None,
                body: None,
            },
            Scripted::Status {
                status: 400,
                url: None,
                authenticate: None,
                body: Some(r#"{"ErrorCode":"InvalidUser"}"#.into()),
            },
            Scripted::Nothing,
        ] {
            let script = Script::default().reply(URL, reply);
            assert_eq!(run(&script), None);
        }
    }

    #[test]
    fn an_unreachable_service_is_none_and_noted() {
        let script = Script::default();
        let address = EmailAddress::parse("ann@example.org").unwrap();
        let mut tally = Tally::default();
        assert_eq!(
            discover(&script, &Identity::new(&address).unwrap(), &mut tally),
            None
        );
        assert!(tally.into_failure().is_some());
    }
}
