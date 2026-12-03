//! What a server's `401` can ask for besides Basic: the challenges of its
//! `WWW-Authenticate` headers (RFC 9110 section 11.6.1), and `Digest`
//! (RFC 7616) answers to them. `NTLM` rides on the same headers; its
//! messages are those of [`fluxmail_engine::sasl::ntlm`].

use md5::{Digest as _, Md5};
use sha2::Sha256;

/// One challenge: a scheme with a token (`NTLM` and its base64) or
/// parameters (`Digest` and its `realm="…"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Challenge {
    /// The scheme, lowercase.
    pub(crate) scheme: String,
    /// The `token68` after the scheme.
    pub(crate) token: Option<String>,
    /// Parameters, names lowercase, values unquoted.
    params: Vec<(String, String)>,
}

impl Challenge {
    fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// The challenges of every `WWW-Authenticate` header value, in the order the
/// server wrote them: one header may hold several, separated by commas.
pub(crate) fn challenges<'a>(values: impl IntoIterator<Item = &'a str>) -> Vec<Challenge> {
    let mut found = Vec::new();
    for value in values {
        parse(value, &mut found);
    }
    found
}

fn parse(value: &str, found: &mut Vec<Challenge>) {
    let mut cursor = Cursor {
        bytes: value.as_bytes(),
        at: 0,
    };
    // A token that follows a comma and no `=` starts a new challenge; the
    // one that follows the scheme directly is its `token68`.
    let mut after_comma = true;
    loop {
        cursor.skip_while(
            |byte| byte.is_ascii_whitespace() || byte == b',',
            &mut after_comma,
        );
        if cursor.done() {
            return;
        }
        let name =
            cursor.take_while(|byte| !byte.is_ascii_whitespace() && !matches!(byte, b',' | b'='));
        if name.is_empty() {
            // A stray `=`: nothing in it can be understood.
            cursor.at = cursor.at.saturating_add(1);
            continue;
        }
        let lookahead = cursor.clone();
        cursor.skip_spaces();
        let equals = cursor.take_while(|byte| byte == b'=').len();
        let Some(challenge) = found.last_mut() else {
            found.push(Challenge::new(name));
            after_comma = false;
            cursor = lookahead;
            continue;
        };
        if equals == 0 {
            if after_comma {
                found.push(Challenge::new(name));
            } else {
                challenge.token = Some(name);
            }
            after_comma = false;
            cursor = lookahead;
            continue;
        }
        let mut rest = cursor.clone();
        rest.skip_spaces();
        let padding = equals > 1 || rest.done() || rest.peek() == Some(b',');
        if padding && !after_comma && challenge.params.is_empty() && challenge.token.is_none() {
            challenge.token = Some(format!("{name}{}", "=".repeat(equals)));
            cursor = rest;
        } else {
            let value = rest.value();
            challenge.params.push((name.to_ascii_lowercase(), value));
            cursor = rest;
        }
        after_comma = false;
    }
}

impl Challenge {
    fn new(scheme: String) -> Self {
        Self {
            scheme: scheme.to_ascii_lowercase(),
            token: None,
            params: Vec::new(),
        }
    }
}

#[derive(Clone)]
struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn done(&self) -> bool {
        self.at >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    /// Skips bytes while `keep` says so; `after_comma` says whether the last
    /// one skipped was a comma.
    fn skip_while(&mut self, keep: impl Fn(u8) -> bool, after_comma: &mut bool) {
        while let Some(byte) = self.peek().filter(|byte| keep(*byte)) {
            if byte == b',' {
                *after_comma = true;
            }
            self.at = self.at.saturating_add(1);
        }
    }

    fn skip_spaces(&mut self) {
        while self.peek().is_some_and(|byte| byte.is_ascii_whitespace()) {
            self.at = self.at.saturating_add(1);
        }
    }

    fn take_while(&mut self, keep: impl Fn(u8) -> bool) -> String {
        let start = self.at;
        while self.peek().is_some_and(&keep) {
            self.at = self.at.saturating_add(1);
        }
        let taken = self.bytes.get(start..self.at).unwrap_or_default();
        String::from_utf8_lossy(taken).into_owned()
    }

    /// A parameter value: a quoted string (with `\` escapes) or a token.
    fn value(&mut self) -> String {
        if self.peek() != Some(b'"') {
            return self.take_while(|byte| !byte.is_ascii_whitespace() && byte != b',');
        }
        self.at = self.at.saturating_add(1);
        let mut value = Vec::new();
        while let Some(byte) = self.peek() {
            self.at = self.at.saturating_add(1);
            match byte {
                b'"' => break,
                b'\\' => {
                    if let Some(escaped) = self.peek() {
                        value.push(escaped);
                        self.at = self.at.saturating_add(1);
                    }
                }
                other => value.push(other),
            }
        }
        String::from_utf8_lossy(&value).into_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Algorithm {
    Md5,
    Md5Sess,
    Sha256,
    Sha256Sess,
}

impl Algorithm {
    fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "md5" => Some(Self::Md5),
            "md5-sess" => Some(Self::Md5Sess),
            "sha-256" => Some(Self::Sha256),
            "sha-256-sess" => Some(Self::Sha256Sess),
            _ => None,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Md5 => "MD5",
            Self::Md5Sess => "MD5-sess",
            Self::Sha256 => "SHA-256",
            Self::Sha256Sess => "SHA-256-sess",
        }
    }

    const fn session(self) -> bool {
        matches!(self, Self::Md5Sess | Self::Sha256Sess)
    }

    /// The lowercase hex of the hash of `data`.
    fn hash(self, data: &str) -> String {
        let digest: Vec<u8> = match self {
            Self::Md5 | Self::Md5Sess => Md5::digest(data).to_vec(),
            Self::Sha256 | Self::Sha256Sess => Sha256::digest(data).to_vec(),
        };
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// A `Digest` challenge taken up, and how many requests it has signed.
#[derive(Debug, Clone)]
pub(crate) struct Digest {
    realm: String,
    nonce: String,
    opaque: Option<String>,
    algorithm: Algorithm,
    /// The server asked for `qop=auth` (RFC 7616 section 3.3); without it
    /// the older RFC 2069 response applies.
    qop: bool,
    /// Requests signed with this nonce.
    count: u32,
}

impl Digest {
    /// The first `Digest` challenge among `challenges` that this client can
    /// answer (MD5 or SHA-256, with `qop=auth` or none, in the order the
    /// server prefers), and whether it says that the nonce it replaces was
    /// merely stale.
    pub(crate) fn pick(challenges: &[Challenge]) -> Option<(Self, bool)> {
        challenges.iter().find_map(|challenge| {
            if challenge.scheme != "digest" {
                return None;
            }
            let algorithm = match challenge.param("algorithm") {
                None => Algorithm::Md5,
                Some(name) => Algorithm::parse(name)?,
            };
            let qop = match challenge.param("qop") {
                None => false,
                Some(offered) => {
                    if !offered
                        .split(',')
                        .any(|option| option.trim().eq_ignore_ascii_case("auth"))
                    {
                        return None;
                    }
                    true
                }
            };
            let stale = challenge
                .param("stale")
                .is_some_and(|stale| stale.eq_ignore_ascii_case("true"));
            Some((
                Self {
                    realm: challenge.param("realm").unwrap_or_default().to_owned(),
                    nonce: challenge.param("nonce")?.to_owned(),
                    opaque: challenge.param("opaque").map(str::to_owned),
                    algorithm,
                    qop,
                    count: 0,
                },
                stale,
            ))
        })
    }

    /// The `Authorization` header value for a request of `method` to
    /// `target` (the request line's target); `cnonce` is the client's nonce.
    /// Each call counts one more request on the server's nonce.
    pub(crate) fn authorization(
        &mut self,
        username: &str,
        password: &str,
        method: &str,
        target: &str,
        cnonce: &str,
    ) -> String {
        self.count = self.count.saturating_add(1);
        let nc = format!("{:08x}", self.count);
        let hash = |data: String| self.algorithm.hash(&data);
        let secret = hash(format!("{username}:{}:{password}", self.realm));
        let key = if self.algorithm.session() {
            hash(format!("{secret}:{}:{cnonce}", self.nonce))
        } else {
            secret
        };
        let request = hash(format!("{method}:{target}"));
        let response = if self.qop {
            hash(format!("{key}:{}:{nc}:{cnonce}:auth:{request}", self.nonce))
        } else {
            hash(format!("{key}:{}:{request}", self.nonce))
        };
        let mut header = format!(
            "Digest username=\"{}\", realm=\"{}\", nonce=\"{}\", uri=\"{}\", algorithm={}, response=\"{response}\"",
            quoted(username),
            quoted(&self.realm),
            quoted(&self.nonce),
            quoted(target),
            self.algorithm.name(),
        );
        if let Some(opaque) = &self.opaque {
            header.push_str(&format!(", opaque=\"{}\"", quoted(opaque)));
        }
        if self.qop {
            header.push_str(&format!(
                ", qop=auth, nc={nc}, cnonce=\"{}\"",
                quoted(cnonce)
            ));
        }
        header
    }
}

/// `text` as the inside of a quoted string.
fn quoted(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(challenge: &str) -> Digest {
        Digest::pick(&challenges([challenge])).unwrap().0
    }

    /// The examples of RFC 7616 section 3.9.1 and 3.9.2.
    #[test]
    fn digest_matches_the_rfc_7616_examples() {
        let mut md5 = digest(
            r#"Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=MD5, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#,
        );
        let header = md5.authorization(
            "Mufasa",
            "Circle of Life",
            "GET",
            "/dir/index.html",
            "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
        );
        assert!(
            header.contains("response=\"8ca523f5e9506fed4657c9700eebdbec\""),
            "{header}"
        );
        assert!(header.contains("nc=00000001"), "{header}");
        assert!(header.contains("algorithm=MD5"), "{header}");
        assert!(
            header.contains("opaque=\"FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS\""),
            "{header}"
        );
        // The next request on the nonce counts on.
        assert!(
            md5.authorization("Mufasa", "Circle of Life", "GET", "/", "x")
                .contains("nc=00000002")
        );

        let mut sha = digest(
            r#"Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=SHA-256, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#,
        );
        let header = sha.authorization(
            "Mufasa",
            "Circle of Life",
            "GET",
            "/dir/index.html",
            "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
        );
        assert!(
            header.contains(
                "response=\"753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1\""
            ),
            "{header}"
        );
    }

    #[test]
    fn the_first_challenge_this_client_can_answer_is_taken() {
        let found = challenges([
            "Basic realm=\"dav\"",
            "Digest realm=\"a\", nonce=\"1\", algorithm=SHA-512-256, qop=auth",
            "Digest realm=\"a\", nonce=\"2\", algorithm=MD5, qop=auth-int",
            "Digest realm=\"a\", nonce=\"3\", algorithm=SHA-256, qop=auth",
            "Digest realm=\"a\", nonce=\"4\"",
        ]);
        let (picked, stale) = Digest::pick(&found).unwrap();
        assert_eq!(picked.nonce, "3");
        assert!(!stale);
        assert!(Digest::pick(&found[..3]).is_none());
        let (old, stale) =
            Digest::pick(&challenges(["Digest realm=\"a\", nonce=\"5\", stale=TRUE"])).unwrap();
        assert!(stale && !old.qop && old.algorithm == Algorithm::Md5);
    }

    #[test]
    fn one_header_can_hold_several_challenges_and_a_token() {
        let found = challenges([
            "Negotiate, NTLM, Basic realm=\"x, y\", charset=\"UTF-8\"",
            "Digest realm=\"r\\\"q\", nonce=\"n\"",
            "NTLM TlRMTVNTUAACAAAA==",
        ]);
        let schemes: Vec<&str> = found.iter().map(|c| c.scheme.as_str()).collect();
        assert_eq!(schemes, ["negotiate", "ntlm", "basic", "digest", "ntlm"]);
        assert_eq!(found[2].param("realm"), Some("x, y"));
        assert_eq!(found[2].param("charset"), Some("UTF-8"));
        assert_eq!(found[3].param("realm"), Some("r\"q"));
        assert_eq!(found[1].token, None);
        assert_eq!(found[4].token.as_deref(), Some("TlRMTVNTUAACAAAA=="));
        // Without padding the token is still the one after the scheme.
        let found = challenges(["NTLM TlRMTVNTUAAC, Basic realm=\"x\""]);
        assert_eq!(found[0].token.as_deref(), Some("TlRMTVNTUAAC"));
        assert_eq!(found[1].scheme, "basic");
        assert!(challenges(["", " , ,= "]).is_empty());
    }
}
