use super::*;

const ISSUER: &str = "https://id.example.org/realms/mail";

fn document(extra: &str) -> Vec<u8> {
    format!(
        r#"{{
            "issuer": "{ISSUER}",
            "authorization_endpoint": "{ISSUER}/auth",
            "token_endpoint": "{ISSUER}/token"
            {extra}
        }}"#
    )
    .into_bytes()
}

#[test]
fn the_rfc_8414_document_goes_between_the_host_and_the_issuers_path() {
    let found = metadata_urls("https://id.example.org/realms/mail/").unwrap();
    assert_eq!(found.issuer, ISSUER);
    assert_eq!(
        found.urls,
        [
            "https://id.example.org/.well-known/oauth-authorization-server/realms/mail",
            "https://id.example.org/realms/mail/.well-known/openid-configuration",
        ]
    );
}

#[test]
fn a_bare_host_is_an_https_issuer_with_both_documents_at_the_root() {
    let found = metadata_urls(" accounts.example.com ").unwrap();
    assert_eq!(found.issuer, "https://accounts.example.com");
    assert_eq!(
        found.urls,
        [
            "https://accounts.example.com/.well-known/oauth-authorization-server",
            "https://accounts.example.com/.well-known/openid-configuration",
        ]
    );
}

#[test]
fn an_issuer_that_is_not_a_plain_https_address_is_refused() {
    for issuer in [
        "",
        "http://id.example.org",
        "ftp://id.example.org",
        "https://",
        "https:///path",
        "https://id.example.org?x=1",
        "https://id.example.org#top",
        "https://user@id.example.org",
        "https://id.example .org",
    ] {
        let error = metadata_urls(issuer).unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::Invalid, "{issuer:?}");
    }
}

#[test]
fn a_complete_document_becomes_a_provider_without_a_client() {
    let body = document(
        r#", "revocation_endpoint": "https://id.example.org/realms/mail/revoke",
            "device_authorization_endpoint": "https://id.example.org/realms/mail/device",
            "userinfo_endpoint": "https://id.example.org/realms/mail/userinfo",
            "scopes_supported": ["profile", "email", "offline_access", "openid", "mail"],
            "response_types_supported": ["code", "id_token"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["plain", "S256"],
            "token_endpoint_auth_methods_supported": ["client_secret_post", "client_secret_basic"]"#,
    );
    let provider = parse_metadata(ISSUER, &body).unwrap();
    assert_eq!(provider.issuer.as_deref(), Some(ISSUER));
    assert_eq!(provider.authorization_endpoint, format!("{ISSUER}/auth"));
    assert_eq!(provider.token_endpoint, format!("{ISSUER}/token"));
    assert_eq!(
        provider.revocation_endpoint.as_deref(),
        Some("https://id.example.org/realms/mail/revoke")
    );
    assert_eq!(
        provider.device_authorization_endpoint.as_deref(),
        Some("https://id.example.org/realms/mail/device")
    );
    assert_eq!(
        provider.userinfo_endpoint.as_deref(),
        Some("https://id.example.org/realms/mail/userinfo")
    );
    // Only the identity scopes the server lists; the mailbox's are the caller's.
    assert_eq!(provider.scopes, ["openid", "email", "offline_access"]);
    assert_eq!(provider.client_id, "");
    assert_eq!(provider.client_secret, None);
    assert_eq!(provider.client_auth, OAuthClientAuth::Basic);
}

#[test]
fn a_document_that_says_little_gets_the_rfc_defaults() {
    let provider = parse_metadata(ISSUER, &document("")).unwrap();
    assert_eq!(provider.revocation_endpoint, None);
    assert_eq!(provider.device_authorization_endpoint, None);
    assert_eq!(provider.scopes, Vec::<String>::new());
    // RFC 8414 section 2: no list means HTTP Basic.
    assert_eq!(provider.client_auth, OAuthClientAuth::Basic);
}

#[test]
fn a_server_that_only_takes_the_secret_in_the_body_is_asked_that_way() {
    let body = document(r#", "token_endpoint_auth_methods_supported": ["client_secret_post"]"#);
    assert_eq!(
        parse_metadata(ISSUER, &body).unwrap().client_auth,
        OAuthClientAuth::Post
    );
}

#[test]
fn the_registration_endpoint_and_the_auth_methods_are_kept_for_registering_a_client() {
    let body = document(
        r#", "registration_endpoint": "https://id.example.org/realms/mail/register",
            "token_endpoint_auth_methods_supported": ["none", "client_secret_post"]"#,
    );
    let provider = parse_metadata(ISSUER, &body).unwrap();
    assert_eq!(
        provider.registration_endpoint.as_deref(),
        Some("https://id.example.org/realms/mail/register")
    );
    assert_eq!(
        provider.auth_methods_supported,
        ["none", "client_secret_post"]
    );

    let plain = document(r#", "registration_endpoint": "http://id.example.org/register""#);
    assert_eq!(
        parse_metadata(ISSUER, &plain).unwrap_err().kind,
        AuthErrorKind::Invalid
    );
    let bare = parse_metadata(ISSUER, &document("")).unwrap();
    assert_eq!(bare.registration_endpoint, None);
    assert!(bare.auth_methods_supported.is_empty());
}

#[test]
fn a_document_naming_another_issuer_is_refused() {
    let body = format!(
        r#"{{"issuer":"https://evil.example.net","authorization_endpoint":"{ISSUER}/auth","token_endpoint":"{ISSUER}/token"}}"#
    );
    let error = parse_metadata(ISSUER, body.as_bytes()).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid);
    assert!(error.message.contains("another issuer"), "{error}");
    let nameless = br#"{"authorization_endpoint":"https://id.example.org/a","token_endpoint":"https://id.example.org/t"}"#;
    assert_eq!(
        parse_metadata(ISSUER, nameless).unwrap_err().kind,
        AuthErrorKind::Invalid
    );
}

#[test]
fn an_endpoint_that_is_not_https_or_is_missing_is_refused() {
    for body in [
        r#"{"issuer":"https://id.example.org/realms/mail","authorization_endpoint":"http://id.example.org/a","token_endpoint":"https://id.example.org/t"}"#,
        r#"{"issuer":"https://id.example.org/realms/mail","authorization_endpoint":"https://id.example.org/a"}"#,
        r#"{"issuer":"https://id.example.org/realms/mail","token_endpoint":"https://id.example.org/t"}"#,
        r#"{"issuer":"https://id.example.org/realms/mail","authorization_endpoint":"https://id.example.org/a","token_endpoint":"https://id.example.org/t","revocation_endpoint":"http://id.example.org/r"}"#,
        "not json",
    ] {
        let error = parse_metadata(ISSUER, body.as_bytes()).unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::Invalid, "{body}");
    }
}

#[test]
fn a_server_without_pkce_s256_codes_or_refresh_tokens_is_unsupported() {
    for extra in [
        r#", "code_challenge_methods_supported": ["plain"]"#,
        r#", "response_types_supported": ["token"]"#,
        r#", "grant_types_supported": ["authorization_code"]"#,
    ] {
        let error = parse_metadata(ISSUER, &document(extra)).unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::Unsupported, "{extra}");
    }
}
