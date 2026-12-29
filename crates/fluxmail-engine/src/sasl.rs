//! SASL for the four line protocols (IMAP, POP3, SMTP, ManageSieve): the
//! mechanisms, which one to pick, and a [`Client`] that runs one exchange.
//!
//! A protocol crate frames the exchange (its own commands, base64 and status
//! lines) and hands each server challenge to [`Client::respond`]; this module
//! owns what is inside: `PLAIN` (RFC 4616), `LOGIN`, `CRAM-MD5` (RFC 2195),
//! `SCRAM-SHA-512`, `SCRAM-SHA-256` and `SCRAM-SHA-1` (RFC 5802, 7677), each
//! also bound to the TLS channel as `-PLUS` (RFC 5056, 9266, 5929), `NTLM`
//! (NTLMv2 only, see [`ntlm`]),
//! `EXTERNAL` (RFC 4422), `XOAUTH2` and `OAUTHBEARER` (RFC 7628). `GSSAPI`
//! (Kerberos) is not offered: it needs the system's Kerberos libraries,
//! which the mobile and web builds do not have.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hmac::{Hmac, Mac};
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

use crate::{RemoteError, RemoteErrorKind};

pub mod ntlm;
use ntlm::Ntlm;

/// What the connection is bound to, for a `-PLUS` mechanism: `tls-exporter`
/// (RFC 9266) or `tls-server-end-point` (RFC 5929) and its data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelBinding {
    pub kind: &'static str,
    pub data: Vec<u8>,
}

/// A mechanism a password can sign in with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mechanism {
    ScramSha512Plus,
    ScramSha512,
    ScramSha256Plus,
    ScramSha256,
    ScramSha1Plus,
    ScramSha1,
    Ntlm,
    CramMd5,
    Plain,
    Login,
}

impl Mechanism {
    /// The name the protocols use, such as `SCRAM-SHA-256-PLUS`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::ScramSha512Plus => "SCRAM-SHA-512-PLUS",
            Self::ScramSha512 => "SCRAM-SHA-512",
            Self::ScramSha256Plus => "SCRAM-SHA-256-PLUS",
            Self::ScramSha256 => "SCRAM-SHA-256",
            Self::ScramSha1Plus => "SCRAM-SHA-1-PLUS",
            Self::ScramSha1 => "SCRAM-SHA-1",
            Self::Ntlm => "NTLM",
            Self::CramMd5 => "CRAM-MD5",
            Self::Plain => "PLAIN",
            Self::Login => "LOGIN",
        }
    }

    /// Whether a refusal of this mechanism leaves open that the password is
    /// right, so that sending it as it is gets one try. SCRAM and `NTLM`
    /// need the server to hold a secret of its own, and a server that hands
    /// passwords to another service (Cyrus `saslauthd`) may offer them
    /// without being able to check any. Never where that would expose the
    /// password.
    pub const fn password_may_still_be_right(self, protection: Protection) -> bool {
        protection.encrypted && !matches!(self, Self::CramMd5 | Self::Plain | Self::Login)
    }
}

/// What a connection allows when a mechanism is picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Protection {
    /// The connection is encrypted. Without it nothing sent is secret, so a
    /// mechanism that does not put the password on the wire goes first.
    pub encrypted: bool,
    /// A channel binding is available, so `-PLUS` mechanisms can run.
    pub channel_binding: bool,
}

/// The mechanisms for a password, best first, among those `offered` says the
/// server has.
///
/// Encrypted: SCRAM (SHA-512 before SHA-256 before SHA-1, each bound to the
/// channel when it can be) over `NTLM` over `PLAIN`, over `LOGIN`, over
/// `CRAM-MD5`, whose MD5 and lack of server proof are the weakest. Plain
/// text: everything that keeps the password off the wire first (SCRAM,
/// `CRAM-MD5`), then `PLAIN` and `LOGIN`, which expose it; the person chose
/// an unencrypted connection by hand. `NTLM` is never used there: its
/// responses are MD5-based and rest on a password hash that is as good as
/// the password to anyone who sees it.
pub fn password_mechanisms(
    offered: impl Fn(&str) -> bool,
    protection: Protection,
) -> Vec<Mechanism> {
    use Mechanism::{
        CramMd5, Login, Ntlm, Plain, ScramSha1, ScramSha1Plus, ScramSha256, ScramSha256Plus,
        ScramSha512, ScramSha512Plus,
    };
    let order: &[Mechanism] = match (protection.encrypted, protection.channel_binding) {
        (true, true) => &[
            ScramSha512Plus,
            ScramSha512,
            ScramSha256Plus,
            ScramSha256,
            ScramSha1Plus,
            ScramSha1,
            Ntlm,
            Plain,
            Login,
            CramMd5,
        ],
        (true, false) => &[
            ScramSha512,
            ScramSha256,
            ScramSha1,
            Ntlm,
            Plain,
            Login,
            CramMd5,
        ],
        (false, _) => &[ScramSha512, ScramSha256, ScramSha1, CramMd5, Plain, Login],
    };
    order
        .iter()
        .copied()
        .filter(|mechanism| offered(mechanism.name()))
        .collect()
}

/// The mechanism that sends the password itself, among those `offered` says
/// the server has: `PLAIN`, else `LOGIN`. For the one more try
/// [`Mechanism::password_may_still_be_right`] allows.
pub fn plain_password_mechanism(offered: impl Fn(&str) -> bool) -> Option<Mechanism> {
    [Mechanism::Plain, Mechanism::Login]
        .into_iter()
        .find(|mechanism| offered(mechanism.name()))
}

/// Why a SASL exchange cannot go on.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SaslError {
    /// The login cannot be expressed in this mechanism.
    #[error("{0}")]
    Unusable(&'static str),
    /// The server's message is not what the mechanism says.
    #[error("the server's SASL message is malformed: {0}")]
    Malformed(&'static str),
    /// The server ended the exchange with an error of its own.
    #[error("the server refused the login: {0}")]
    Refused(String),
    /// The server did not prove that it knows the password.
    #[error("the server did not prove that it knows the password")]
    Unverified,
    /// The system has no random numbers.
    #[error("the system has no random numbers for a SASL nonce")]
    Random,
}

impl From<SaslError> for RemoteError {
    fn from(error: SaslError) -> Self {
        let kind = match error {
            SaslError::Refused(_) | SaslError::Unusable(_) => RemoteErrorKind::Rejected,
            SaslError::Malformed(_) | SaslError::Unverified | SaslError::Random => {
                RemoteErrorKind::Protocol
            }
        };
        RemoteError::new(kind, error.to_string())
    }
}

/// Where a SCRAM client nonce comes from.
#[derive(Debug, Clone, Copy)]
pub enum Nonce<'a> {
    /// Random, as every login must.
    Random,
    /// A given one: the exchanges of an RFC's examples.
    Fixed(&'a str),
}

impl Nonce<'_> {
    /// Eight bytes: the client challenge of NTLM. A fixed nonce gives its
    /// first eight bytes.
    fn eight_bytes(self) -> Result<[u8; 8], SaslError> {
        match self {
            Self::Fixed(nonce) => nonce
                .as_bytes()
                .get(..8)
                .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
                .ok_or(SaslError::Unusable("a fixed NTLM challenge needs 8 bytes")),
            Self::Random => {
                let mut bytes = [0u8; 8];
                getrandom::fill(&mut bytes).map_err(|_| SaslError::Random)?;
                Ok(bytes)
            }
        }
    }

    fn take(self) -> Result<String, SaslError> {
        match self {
            Self::Fixed(nonce) => Ok(nonce.to_owned()),
            Self::Random => {
                let mut bytes = [0u8; 18];
                getrandom::fill(&mut bytes).map_err(|_| SaslError::Random)?;
                Ok(BASE64.encode(bytes))
            }
        }
    }
}

/// The most iterations a server may ask of a SCRAM client: past it, a hostile
/// server could keep the client computing.
const MAX_ITERATIONS: u32 = 2_000_000;

/// One SASL exchange, from the client's side.
///
/// Feed every server challenge (decoded) to [`respond`](Self::respond) and
/// send what it returns; when the server reports success call
/// [`finish`](Self::finish), which fails when the mechanism owes a proof from
/// the server that never came. A mechanism where [the client speaks
/// first](Self::starts_with_client) can have its first message sent with the
/// command: call `respond(b"")` for it.
#[derive(Debug)]
pub struct Client {
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    /// Sends one message, then answers any further challenge (an error
    /// report) with `acknowledgement`.
    Once {
        message: Vec<u8>,
        acknowledgement: &'static [u8],
        sent: bool,
    },
    Login {
        username: String,
        password: String,
        step: u8,
    },
    CramMd5 {
        username: String,
        password: String,
    },
    Scram(Box<Scram>),
    Ntlm(Box<Ntlm>),
}

impl Client {
    /// A password exchange by `mechanism`. A `-PLUS` mechanism needs the
    /// connection's `binding`.
    pub fn password(
        mechanism: Mechanism,
        username: &str,
        password: &str,
        binding: Option<ChannelBinding>,
        nonce: Nonce<'_>,
    ) -> Result<Self, SaslError> {
        if username.contains(unsafe_character) || password.contains(unsafe_character) {
            return Err(SaslError::Unusable(
                "the user name or password contains a NUL or line break character",
            ));
        }
        let kind = match mechanism {
            Mechanism::Plain => Kind::Once {
                message: plain("", username, password),
                acknowledgement: b"",
                sent: false,
            },
            Mechanism::Login => Kind::Login {
                username: username.to_owned(),
                password: password.to_owned(),
                step: 0,
            },
            Mechanism::CramMd5 => Kind::CramMd5 {
                username: username.to_owned(),
                password: password.to_owned(),
            },
            Mechanism::Ntlm => Kind::Ntlm(Box::new(Ntlm::new(username, password, nonce)?)),
            Mechanism::ScramSha256 | Mechanism::ScramSha256Plus => {
                let binding = binding_for(mechanism, binding)?;
                Kind::Scram(Box::new(Scram::new(
                    ScramHash::Sha256,
                    username,
                    password,
                    binding,
                    &nonce.take()?,
                )?))
            }
            Mechanism::ScramSha512 | Mechanism::ScramSha512Plus => {
                let binding = binding_for(mechanism, binding)?;
                Kind::Scram(Box::new(Scram::new(
                    ScramHash::Sha512,
                    username,
                    password,
                    binding,
                    &nonce.take()?,
                )?))
            }
            Mechanism::ScramSha1 | Mechanism::ScramSha1Plus => {
                let binding = binding_for(mechanism, binding)?;
                Kind::Scram(Box::new(Scram::new(
                    ScramHash::Sha1,
                    username,
                    password,
                    binding,
                    &nonce.take()?,
                )?))
            }
        };
        Ok(Self { kind })
    }

    /// `EXTERNAL` (RFC 4422): the identity is the one the TLS client
    /// certificate proved; `authzid` names the identity to act as, empty for
    /// the certificate's own.
    pub fn external(authzid: &str) -> Result<Self, SaslError> {
        if authzid.contains(unsafe_character) {
            return Err(SaslError::Unusable(
                "the authorization identity contains a NUL or line break character",
            ));
        }
        Ok(Self {
            kind: Kind::Once {
                message: authzid.as_bytes().to_vec(),
                acknowledgement: b"",
                sent: false,
            },
        })
    }

    /// `XOAUTH2` with an OAuth 2.0 access token.
    pub fn xoauth2(username: &str, token: &str) -> Result<Self, SaslError> {
        if username.contains(unsafe_character) || token.contains(unsafe_character) {
            return Err(SaslError::Unusable(
                "the user name or access token contains a NUL, control-A or line break character",
            ));
        }
        Ok(Self {
            kind: Kind::Once {
                message: xoauth2(username, token),
                acknowledgement: b"",
                sent: false,
            },
        })
    }

    /// `OAUTHBEARER` (RFC 7628) with an OAuth 2.0 access token for the
    /// server at `host:port`.
    pub fn oauthbearer(
        username: &str,
        host: &str,
        port: u16,
        token: &str,
    ) -> Result<Self, SaslError> {
        if username.contains(unsafe_character) || token.contains(unsafe_character) {
            return Err(SaslError::Unusable(
                "the user name or access token contains a NUL, control-A or line break character",
            ));
        }
        Ok(Self {
            kind: Kind::Once {
                message: oauthbearer(username, host, port, token),
                // RFC 7628 section 3.2.3: a single control-A.
                acknowledgement: b"\x01",
                sent: false,
            },
        })
    }

    /// Whether the client speaks first: its first message needs no server
    /// challenge, so a protocol that allows it can send it with the command.
    /// `NTLM` does not: servers take its NEGOTIATE message as the answer to
    /// their empty first challenge.
    pub fn starts_with_client(&self) -> bool {
        matches!(self.kind, Kind::Once { .. } | Kind::Scram(_))
    }

    /// The answer to the server's next `challenge`. The first call of a
    /// client that [starts](Self::starts_with_client) takes an empty one.
    pub fn respond(&mut self, challenge: &[u8]) -> Result<Vec<u8>, SaslError> {
        match &mut self.kind {
            Kind::Once {
                message,
                acknowledgement,
                sent,
            } => {
                if std::mem::replace(sent, true) {
                    Ok(acknowledgement.to_vec())
                } else {
                    Ok(message.clone())
                }
            }
            Kind::Login {
                username,
                password,
                step,
            } => {
                let answer = match step {
                    0 => username.as_bytes().to_vec(),
                    1 => password.as_bytes().to_vec(),
                    _ => Vec::new(),
                };
                *step = step.saturating_add(1);
                Ok(answer)
            }
            Kind::CramMd5 { username, password } => {
                let digest = hmac_hex::<Hmac<Md5>>(password.as_bytes(), challenge)?;
                Ok(format!("{username} {digest}").into_bytes())
            }
            Kind::Scram(scram) => scram.respond(challenge),
            Kind::Ntlm(ntlm) => ntlm.respond(challenge),
        }
    }

    /// Ends the exchange after the server reported success.
    pub fn finish(&self) -> Result<(), SaslError> {
        match &self.kind {
            Kind::Scram(scram) => scram.finish(),
            _ => Ok(()),
        }
    }
}

fn binding_for(
    mechanism: Mechanism,
    binding: Option<ChannelBinding>,
) -> Result<Option<ChannelBinding>, SaslError> {
    let bound = matches!(
        mechanism,
        Mechanism::ScramSha512Plus | Mechanism::ScramSha256Plus | Mechanism::ScramSha1Plus
    );
    match (bound, binding) {
        (true, None) => Err(SaslError::Unusable(
            "a -PLUS mechanism needs a TLS channel binding",
        )),
        (true, binding) => Ok(binding),
        (false, _) => Ok(None),
    }
}

/// Characters that cannot travel in a SASL message of this crate: NUL
/// separates the fields of `PLAIN`, so one inside a field would let the name
/// pass as another identity; a line break would end the command; the
/// control-A of XOAUTH2 and OAUTHBEARER separates their fields.
fn unsafe_character(c: char) -> bool {
    matches!(c, '\0' | '\r' | '\n' | '\u{1}')
}

fn hmac_hex<M: Mac + hmac::digest::KeyInit>(key: &[u8], data: &[u8]) -> Result<String, SaslError> {
    let mut mac = <M as Mac>::new_from_slice(key)
        .map_err(|_| SaslError::Unusable("HMAC rejected the key"))?;
    mac.update(data);
    Ok(mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScramHash {
    Sha1,
    Sha256,
    Sha512,
}

impl ScramHash {
    fn hmac(self, key: &[u8], data: &[u8]) -> Result<Vec<u8>, SaslError> {
        match self {
            Self::Sha1 => hmac_bytes::<Hmac<Sha1>>(key, data),
            Self::Sha256 => hmac_bytes::<Hmac<Sha256>>(key, data),
            Self::Sha512 => hmac_bytes::<Hmac<Sha512>>(key, data),
        }
    }

    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha1 => Sha1::digest(data).to_vec(),
            Self::Sha256 => Sha256::digest(data).to_vec(),
            Self::Sha512 => Sha512::digest(data).to_vec(),
        }
    }

    /// `Hi(password, salt, iterations)`: PBKDF2 with HMAC (RFC 5802 §2.2).
    fn salted(self, password: &[u8], salt: &[u8], iterations: u32) -> Result<Vec<u8>, SaslError> {
        match self {
            Self::Sha1 => hi::<Hmac<Sha1>>(password, salt, iterations),
            Self::Sha256 => hi::<Hmac<Sha256>>(password, salt, iterations),
            Self::Sha512 => hi::<Hmac<Sha512>>(password, salt, iterations),
        }
    }

    /// Whether `signature` is the HMAC of `data` under `key`, compared in
    /// constant time.
    fn verify(self, key: &[u8], data: &[u8], signature: &[u8]) -> bool {
        match self {
            Self::Sha1 => verify::<Hmac<Sha1>>(key, data, signature),
            Self::Sha256 => verify::<Hmac<Sha256>>(key, data, signature),
            Self::Sha512 => verify::<Hmac<Sha512>>(key, data, signature),
        }
    }
}

fn hmac_bytes<M: Mac + hmac::digest::KeyInit>(
    key: &[u8],
    data: &[u8],
) -> Result<Vec<u8>, SaslError> {
    let mut mac = <M as Mac>::new_from_slice(key)
        .map_err(|_| SaslError::Unusable("HMAC rejected the key"))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn verify<M: Mac + hmac::digest::KeyInit>(key: &[u8], data: &[u8], signature: &[u8]) -> bool {
    let Ok(mut mac) = <M as Mac>::new_from_slice(key) else {
        return false;
    };
    mac.update(data);
    mac.verify_slice(signature).is_ok()
}

fn hi<M: Mac + hmac::digest::KeyInit + Clone>(
    password: &[u8],
    salt: &[u8],
    iterations: u32,
) -> Result<Vec<u8>, SaslError> {
    let base = <M as Mac>::new_from_slice(password)
        .map_err(|_| SaslError::Unusable("HMAC rejected the key"))?;
    let mut first = base.clone();
    first.update(salt);
    first.update(&1u32.to_be_bytes());
    let mut block = first.finalize().into_bytes().to_vec();
    let mut result = block.clone();
    for _ in 1..iterations {
        let mut mac = base.clone();
        mac.update(&block);
        block = mac.finalize().into_bytes().to_vec();
        for (out, byte) in result.iter_mut().zip(&block) {
            *out ^= byte;
        }
    }
    Ok(result)
}

#[derive(Debug)]
enum ScramStep {
    /// Nothing sent yet.
    Start,
    /// The client's first message went; the server's first is next.
    ServerFirst,
    /// The client's final message went; the server's signature is next: an
    /// HMAC of `auth_message` under `server_key`.
    ServerFinal {
        auth_message: Vec<u8>,
        server_key: Vec<u8>,
    },
    /// The server's signature checked out.
    Verified,
}

#[derive(Debug)]
struct Scram {
    hash: ScramHash,
    password: String,
    binding: Option<ChannelBinding>,
    nonce: String,
    /// The client's first message without the GS2 header.
    first_bare: String,
    step: ScramStep,
}

impl Scram {
    fn new(
        hash: ScramHash,
        username: &str,
        password: &str,
        binding: Option<ChannelBinding>,
        nonce: &str,
    ) -> Result<Self, SaslError> {
        let username = stringprep::saslprep(username)
            .map_err(|_| SaslError::Unusable("the user name is not valid for SCRAM"))?;
        let password = stringprep::saslprep(password)
            .map_err(|_| SaslError::Unusable("the password is not valid for SCRAM"))?;
        if nonce.is_empty() || nonce.contains(',') {
            return Err(SaslError::Unusable("the SCRAM nonce is unusable"));
        }
        Ok(Self {
            hash,
            password: password.into_owned(),
            binding,
            nonce: nonce.to_owned(),
            first_bare: format!("n={},r={nonce}", sasl_name(&username)),
            step: ScramStep::Start,
        })
    }

    /// The GS2 header (RFC 5802 §7): no authorization identity, and the
    /// channel binding type when there is one.
    fn gs2_header(&self) -> String {
        match &self.binding {
            Some(binding) => format!("p={},,", binding.kind),
            None => "n,,".to_owned(),
        }
    }

    fn respond(&mut self, challenge: &[u8]) -> Result<Vec<u8>, SaslError> {
        match std::mem::replace(&mut self.step, ScramStep::Start) {
            ScramStep::Start => {
                self.step = ScramStep::ServerFirst;
                Ok(format!("{}{}", self.gs2_header(), self.first_bare).into_bytes())
            }
            ScramStep::ServerFirst => {
                let ClientFinal {
                    message,
                    auth_message,
                    server_key,
                } = self.final_message(challenge)?;
                self.step = ScramStep::ServerFinal {
                    auth_message,
                    server_key,
                };
                Ok(message)
            }
            ScramStep::ServerFinal {
                auth_message,
                server_key,
            } => {
                let message = std::str::from_utf8(challenge)
                    .map_err(|_| SaslError::Malformed("the final message is not text"))?;
                if let Some(error) = attribute(message, 'e') {
                    return Err(SaslError::Refused(error.to_owned()));
                }
                let proof = attribute(message, 'v')
                    .and_then(|value| BASE64.decode(value).ok())
                    .ok_or(SaslError::Malformed("the final message has no signature"))?;
                if !self.hash.verify(&server_key, &auth_message, &proof) {
                    return Err(SaslError::Unverified);
                }
                self.step = ScramStep::Verified;
                Ok(Vec::new())
            }
            ScramStep::Verified => Ok(Vec::new()),
        }
    }

    /// The client's final message and what the server's signature must be.
    fn final_message(&self, server_first: &[u8]) -> Result<ClientFinal, SaslError> {
        let server_first = std::str::from_utf8(server_first)
            .map_err(|_| SaslError::Malformed("the first message is not text"))?;
        if let Some(error) = attribute(server_first, 'e') {
            return Err(SaslError::Refused(error.to_owned()));
        }
        if attribute(server_first, 'm').is_some() {
            return Err(SaslError::Malformed(
                "the server requires an extension this client does not know",
            ));
        }
        let nonce = attribute(server_first, 'r')
            .ok_or(SaslError::Malformed("the first message has no nonce"))?;
        if nonce.len() <= self.nonce.len() || !nonce.starts_with(&self.nonce) {
            return Err(SaslError::Malformed(
                "the server's nonce does not extend the client's",
            ));
        }
        let salt = attribute(server_first, 's')
            .and_then(|value| BASE64.decode(value).ok())
            .ok_or(SaslError::Malformed("the first message has no valid salt"))?;
        let iterations: u32 = attribute(server_first, 'i')
            .and_then(|value| value.parse().ok())
            .filter(|count| (1..=MAX_ITERATIONS).contains(count))
            .ok_or(SaslError::Malformed(
                "the first message has no usable iteration count",
            ))?;

        let mut channel = self.gs2_header().into_bytes();
        if let Some(binding) = &self.binding {
            channel.extend_from_slice(&binding.data);
        }
        let without_proof = format!("c={},r={nonce}", BASE64.encode(&channel));
        let auth_message = format!("{},{server_first},{without_proof}", self.first_bare);

        let salted = self
            .hash
            .salted(self.password.as_bytes(), &salt, iterations)?;
        let client_key = self.hash.hmac(&salted, b"Client Key")?;
        let stored_key = self.hash.digest(&client_key);
        let client_signature = self.hash.hmac(&stored_key, auth_message.as_bytes())?;
        let proof: Vec<u8> = client_key
            .iter()
            .zip(&client_signature)
            .map(|(key, signature)| key ^ signature)
            .collect();
        let server_key = self.hash.hmac(&salted, b"Server Key")?;
        let message = format!("{without_proof},p={}", BASE64.encode(proof)).into_bytes();
        Ok(ClientFinal {
            message,
            auth_message: auth_message.into_bytes(),
            server_key,
        })
    }

    fn finish(&self) -> Result<(), SaslError> {
        match self.step {
            ScramStep::Verified => Ok(()),
            _ => Err(SaslError::Unverified),
        }
    }
}

/// What the client sends last in SCRAM, with what the server's signature on
/// it is checked against.
struct ClientFinal {
    message: Vec<u8>,
    auth_message: Vec<u8>,
    server_key: Vec<u8>,
}

/// The value of attribute `key` in a SCRAM message: `a=value,b=value`.
fn attribute(message: &str, key: char) -> Option<&str> {
    message.split(',').find_map(|part| {
        let mut chars = part.chars();
        (chars.next() == Some(key) && chars.next() == Some('=')).then_some(chars.as_str())
    })
}

/// `PLAIN` (RFC 4616): `authzid NUL authcid NUL password`. An empty
/// `authzid` acts as `authcid`.
pub fn plain(authzid: &str, username: &str, password: &str) -> Vec<u8> {
    let mut response = Vec::with_capacity(authzid.len() + username.len() + password.len() + 2);
    response.extend_from_slice(authzid.as_bytes());
    response.push(0);
    response.extend_from_slice(username.as_bytes());
    response.push(0);
    response.extend_from_slice(password.as_bytes());
    response
}

/// `XOAUTH2` (Google, Microsoft, Yahoo):
/// `user=<user>^Aauth=Bearer <token>^A^A`.
pub fn xoauth2(username: &str, token: &str) -> Vec<u8> {
    format!("user={username}\x01auth=Bearer {token}\x01\x01").into_bytes()
}

/// `OAUTHBEARER` (RFC 7628): a GS2 header naming the user, then the host,
/// port and bearer token.
pub fn oauthbearer(username: &str, host: &str, port: u16, token: &str) -> Vec<u8> {
    format!(
        "n,a={},\x01host={host}\x01port={port}\x01auth=Bearer {token}\x01\x01",
        sasl_name(username)
    )
    .into_bytes()
}

/// A GS2 `saslname` (RFC 5801): `,` and `=` escaped.
fn sasl_name(name: &str) -> String {
    let mut escaped = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            ',' => escaped.push_str("=2C"),
            '=' => escaped.push_str("=3D"),
            _ => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_separates_with_nul() {
        assert_eq!(plain("", "ada", "pw"), b"\0ada\0pw");
        assert_eq!(plain("admin", "ada", "pw"), b"admin\0ada\0pw");
    }

    #[test]
    fn xoauth2_matches_the_documented_format() {
        assert_eq!(
            xoauth2("someuser@example.com", "ya29.vF9dft4qmTc2Nvb3RlckBhdHRhdmlzdGEuY29tCg"),
            b"user=someuser@example.com\x01auth=Bearer ya29.vF9dft4qmTc2Nvb3RlckBhdHRhdmlzdGEuY29tCg\x01\x01"
        );
    }

    #[test]
    fn oauthbearer_matches_rfc_7628_and_escapes_the_name() {
        assert_eq!(
            oauthbearer("user@example.com", "server.example.com", 143, "vF9dft4qmTc2Nvb3RlckBhbHRhdmlzdGEuY29tCg=="),
            b"n,a=user@example.com,\x01host=server.example.com\x01port=143\x01auth=Bearer vF9dft4qmTc2Nvb3RlckBhbHRhdmlzdGEuY29tCg==\x01\x01"
        );
        assert!(oauthbearer("a,b=c", "h", 1, "t").starts_with(b"n,a=a=2Cb=3Dc,"));
    }

    fn run(
        mechanism: Mechanism,
        username: &str,
        password: &str,
        nonce: &str,
        replies: &[&str],
    ) -> (Vec<String>, Client) {
        let mut client =
            Client::password(mechanism, username, password, None, Nonce::Fixed(nonce)).unwrap();
        let mut sent = vec![String::from_utf8(client.respond(b"").unwrap()).unwrap()];
        for reply in replies {
            sent.push(String::from_utf8(client.respond(reply.as_bytes()).unwrap()).unwrap());
        }
        (sent, client)
    }

    #[test]
    fn scram_sha_1_matches_the_rfc_5802_exchange() {
        let (sent, client) = run(
            Mechanism::ScramSha1,
            "user",
            "pencil",
            "fyko+d2lbbFgONRv9qkxdawL",
            &[
                "r=fyko+d2lbbFgONRv9qkxdawL3rfcNHYJY1ZVvWVs7j,s=QSXCR+Q6sek8bf92,i=4096",
                "v=rmF9pqV8S7suAoZWja4dJRkFsKQ=",
            ],
        );
        assert_eq!(
            sent,
            [
                "n,,n=user,r=fyko+d2lbbFgONRv9qkxdawL",
                "c=biws,r=fyko+d2lbbFgONRv9qkxdawL3rfcNHYJY1ZVvWVs7j,p=v0X8v3Bz2T0CJGbJQyF0X+HI4Ts=",
                "",
            ]
        );
        client.finish().unwrap();
    }

    #[test]
    fn scram_sha_256_matches_the_rfc_7677_exchange() {
        let (sent, client) = run(
            Mechanism::ScramSha256,
            "user",
            "pencil",
            "rOprNGfwEbeRWgbNEkqO",
            &[
                "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096",
                "v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=",
            ],
        );
        assert_eq!(
            sent,
            [
                "n,,n=user,r=rOprNGfwEbeRWgbNEkqO",
                "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=",
                "",
            ]
        );
        client.finish().unwrap();
    }

    /// The numbers come from an independent PBKDF2/HMAC computation (Python's
    /// `hashlib`) that reproduces RFC 7677's SHA-256 exchange for the same
    /// inputs; RFC 7677 has no SHA-512 example.
    #[test]
    fn scram_sha_512_matches_an_independent_computation() {
        let (sent, client) = run(
            Mechanism::ScramSha512,
            "user",
            "pencil",
            "rOprNGfwEbeRWgbNEkqO",
            &[
                "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096",
                "v=ZQnYEgWQMFmmsM8aQMF0nDDCy/AgCzkwk8CmMZYcMg0vSVlKDanekLtifDSeVGT4+5ZxXnJq199RVG2rR7N7Zw==",
            ],
        );
        assert_eq!(
            sent,
            [
                "n,,n=user,r=rOprNGfwEbeRWgbNEkqO",
                "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=gMGXRcevScNtxZ6/8lQYpGtnsNAc3mGcmNomv+xnoOMw+3R2xNJdMNnzMlTN8PPC6wdp6dybEmDYXYTxwnYPJQ==",
                "",
            ]
        );
        client.finish().unwrap();
    }

    #[test]
    fn scram_sha_512_refuses_a_signature_of_another_hash() {
        let mut client = Client::password(
            Mechanism::ScramSha512,
            "user",
            "pencil",
            None,
            Nonce::Fixed("rOprNGfwEbeRWgbNEkqO"),
        )
        .unwrap();
        client.respond(b"").unwrap();
        client
            .respond(b"r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096")
            .unwrap();
        // The SHA-256 server signature of the same exchange.
        let sha256 = "v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=";
        assert_eq!(
            client.respond(sha256.as_bytes()),
            Err(SaslError::Unverified)
        );
    }

    #[test]
    fn scram_refuses_a_server_that_cannot_prove_the_password() {
        let first = "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
        let mut client = Client::password(
            Mechanism::ScramSha256,
            "user",
            "pencil",
            None,
            Nonce::Fixed("rOprNGfwEbeRWgbNEkqO"),
        )
        .unwrap();
        client.respond(b"").unwrap();
        client.respond(first.as_bytes()).unwrap();
        // A signature made with another password.
        let wrong = "v=7rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=";
        assert_eq!(client.respond(wrong.as_bytes()), Err(SaslError::Unverified));
        assert_eq!(client.finish(), Err(SaslError::Unverified));

        // A server that reports success without ever sending a signature.
        let mut client = Client::password(
            Mechanism::ScramSha256,
            "user",
            "pencil",
            None,
            Nonce::Fixed("rOprNGfwEbeRWgbNEkqO"),
        )
        .unwrap();
        client.respond(b"").unwrap();
        client.respond(first.as_bytes()).unwrap();
        assert_eq!(client.finish(), Err(SaslError::Unverified));
    }

    #[test]
    fn scram_refuses_malformed_server_messages() {
        let start = || {
            let mut client = Client::password(
                Mechanism::ScramSha1,
                "user",
                "pencil",
                None,
                Nonce::Fixed("abc"),
            )
            .unwrap();
            client.respond(b"").unwrap();
            client
        };
        for first in [
            // A nonce that does not extend the client's.
            "r=xyzdef,s=QSXCR+Q6sek8bf92,i=4096",
            "r=abc,s=QSXCR+Q6sek8bf92,i=4096",
            // No salt, a bad iteration count, a mandatory extension.
            "r=abcdef,i=4096",
            "r=abcdef,s=QSXCR+Q6sek8bf92,i=0",
            "r=abcdef,s=QSXCR+Q6sek8bf92,i=999999999",
            "r=abcdef,s=QSXCR+Q6sek8bf92,i=x",
            "m=ext,r=abcdef,s=QSXCR+Q6sek8bf92,i=4096",
        ] {
            let error = start().respond(first.as_bytes()).unwrap_err();
            assert!(
                matches!(error, SaslError::Malformed(_)),
                "{first}: {error:?}"
            );
        }
        let error = start().respond(b"e=other-error").unwrap_err();
        assert_eq!(error, SaslError::Refused("other-error".to_owned()));

        let mut client = start();
        client
            .respond(b"r=abcdef,s=QSXCR+Q6sek8bf92,i=4096")
            .unwrap();
        let error = client.respond(b"e=invalid-proof").unwrap_err();
        assert_eq!(error, SaslError::Refused("invalid-proof".to_owned()));
        let mut client = start();
        client
            .respond(b"r=abcdef,s=QSXCR+Q6sek8bf92,i=4096")
            .unwrap();
        assert!(matches!(
            client.respond(b"nothing useful").unwrap_err(),
            SaslError::Malformed(_)
        ));
    }

    #[test]
    fn scram_escapes_the_user_name_and_prepares_the_password() {
        let mut client = Client::password(
            Mechanism::ScramSha256,
            "a,b=c",
            "pencil",
            None,
            Nonce::Fixed("n0nce"),
        )
        .unwrap();
        assert_eq!(client.respond(b"").unwrap(), b"n,,n=a=2Cb=3Dc,r=n0nce");
        // SASLprep maps a no-break space to a space and refuses controls.
        assert!(
            Client::password(Mechanism::ScramSha1, "u", "p\u{7}w", None, Nonce::Random).is_err()
        );
        let spaced = Client::password(Mechanism::ScramSha1, "u", "a\u{a0}b", None, Nonce::Random);
        assert!(spaced.is_ok());
    }

    #[test]
    fn plus_mechanisms_bind_to_the_channel() {
        for mechanism in [
            Mechanism::ScramSha512Plus,
            Mechanism::ScramSha256Plus,
            Mechanism::ScramSha1Plus,
        ] {
            assert_eq!(
                Client::password(mechanism, "u", "p", None, Nonce::Random).unwrap_err(),
                SaslError::Unusable("a -PLUS mechanism needs a TLS channel binding"),
                "{mechanism:?}"
            );
            let binding = ChannelBinding {
                kind: "tls-exporter",
                data: vec![1, 2, 3],
            };
            let mut client = Client::password(
                mechanism,
                "user",
                "pencil",
                Some(binding),
                Nonce::Fixed("abc"),
            )
            .unwrap();
            assert_eq!(
                client.respond(b"").unwrap(),
                b"p=tls-exporter,,n=user,r=abc",
                "{mechanism:?}"
            );
            let answer = client
                .respond(b"r=abcdef,s=QSXCR+Q6sek8bf92,i=4096")
                .unwrap();
            let answer = String::from_utf8(answer).unwrap();
            // The channel data is the GS2 header followed by the binding.
            let expected = BASE64.encode([b"p=tls-exporter,,".as_slice(), &[1, 2, 3]].concat());
            assert!(
                answer.starts_with(&format!("c={expected},r=abcdef,p=")),
                "{mechanism:?}: {answer}"
            );
        }
    }

    #[test]
    fn cram_md5_matches_the_rfc_2195_example() {
        let mut client = Client::password(
            Mechanism::CramMd5,
            "tim",
            "tanstaaftanstaaf",
            None,
            Nonce::Random,
        )
        .unwrap();
        assert!(!client.starts_with_client());
        assert_eq!(
            client
                .respond(b"<1896.697170952@postoffice.reston.mci.net>")
                .unwrap(),
            b"tim b913a602c7eda7a495b4e6e7334d3890"
        );
        client.finish().unwrap();
    }

    #[test]
    fn login_answers_the_username_then_the_password() {
        let mut client =
            Client::password(Mechanism::Login, "ada", "pw", None, Nonce::Random).unwrap();
        assert!(!client.starts_with_client());
        assert_eq!(client.respond(b"Username:").unwrap(), b"ada");
        assert_eq!(client.respond(b"Password:").unwrap(), b"pw");
    }

    #[test]
    fn one_shot_mechanisms_send_once_then_acknowledge_errors() {
        let mut plain =
            Client::password(Mechanism::Plain, "ada", "pw", None, Nonce::Random).unwrap();
        assert!(plain.starts_with_client());
        assert_eq!(plain.respond(b"").unwrap(), b"\0ada\0pw");
        assert_eq!(plain.respond(b"{\"status\":\"401\"}").unwrap(), b"");

        let mut external = Client::external("").unwrap();
        assert_eq!(external.respond(b"").unwrap(), b"");
        let mut external = Client::external("ada").unwrap();
        assert_eq!(external.respond(b"").unwrap(), b"ada");

        let mut token = Client::xoauth2("ada", "tok").unwrap();
        assert_eq!(
            token.respond(b"").unwrap(),
            b"user=ada\x01auth=Bearer tok\x01\x01"
        );
        assert_eq!(token.respond(b"{\"status\":\"401\"}").unwrap(), b"");
        let mut bearer = Client::oauthbearer("ada", "h", 143, "tok").unwrap();
        assert!(bearer.respond(b"").unwrap().starts_with(b"n,a=ada,"));
        // RFC 7628: an error report is acknowledged with a control-A.
        assert_eq!(bearer.respond(b"{\"status\":\"401\"}").unwrap(), b"\x01");
    }

    #[test]
    fn characters_that_break_the_framing_are_refused() {
        for (username, password) in [
            ("a\0b", "pw"),
            ("alice", "p\0w"),
            ("alice", "pw\r\nA1 LOGOUT"),
            ("al\nice", "pw"),
        ] {
            for mechanism in [
                Mechanism::Plain,
                Mechanism::Login,
                Mechanism::CramMd5,
                Mechanism::ScramSha1,
                Mechanism::ScramSha512,
            ] {
                let error = Client::password(mechanism, username, password, None, Nonce::Random)
                    .unwrap_err();
                assert!(matches!(error, SaslError::Unusable(_)));
                assert_eq!(RemoteError::from(error).kind, RemoteErrorKind::Rejected);
            }
        }
        assert!(Client::xoauth2("alice", "tok\u{1}en").is_err());
        assert!(Client::external("a\nb").is_err());
    }

    #[test]
    fn mechanisms_are_picked_by_where_the_password_goes() {
        use Mechanism::*;
        let all = |_: &str| true;
        let tls = Protection {
            encrypted: true,
            channel_binding: false,
        };
        let bound = Protection {
            encrypted: true,
            channel_binding: true,
        };
        let plain = Protection {
            encrypted: false,
            channel_binding: true,
        };
        assert_eq!(
            password_mechanisms(all, tls),
            [
                ScramSha512,
                ScramSha256,
                ScramSha1,
                Ntlm,
                Plain,
                Login,
                CramMd5
            ]
        );
        assert_eq!(
            password_mechanisms(all, bound),
            [
                ScramSha512Plus,
                ScramSha512,
                ScramSha256Plus,
                ScramSha256,
                ScramSha1Plus,
                ScramSha1,
                Ntlm,
                Plain,
                Login,
                CramMd5
            ]
        );
        // No encryption: no channel to bind to, and the password stays off the wire first.
        assert_eq!(
            password_mechanisms(all, plain),
            [ScramSha512, ScramSha256, ScramSha1, CramMd5, Plain, Login]
        );
        let no_512 = |name: &str| !name.starts_with("SCRAM-SHA-512");
        assert_eq!(
            password_mechanisms(no_512, bound),
            [
                ScramSha256Plus,
                ScramSha256,
                ScramSha1Plus,
                ScramSha1,
                Ntlm,
                Plain,
                Login,
                CramMd5
            ]
        );
        assert_eq!(ScramSha512Plus.name(), "SCRAM-SHA-512-PLUS");
        let some = |name: &str| matches!(name, "CRAM-MD5" | "LOGIN" | "SCRAM-SHA-1");
        assert_eq!(password_mechanisms(some, tls), [ScramSha1, Login, CramMd5]);
        assert_eq!(password_mechanisms(|_| false, tls), []);
        assert_eq!(ScramSha256Plus.name(), "SCRAM-SHA-256-PLUS");
        assert_eq!(Ntlm.name(), "NTLM");
        // Never on a connection that is not encrypted.
        assert_eq!(password_mechanisms(|name| name == "NTLM", plain), []);
        assert_eq!(password_mechanisms(|name| name == "NTLM", tls), [Ntlm]);
    }

    #[test]
    fn ntlm_answers_the_servers_empty_challenge_then_its_challenge_message() {
        let mut client = Client::password(
            Mechanism::Ntlm,
            "CORP\\alice",
            "secret",
            None,
            Nonce::Fixed("abcdefgh"),
        )
        .unwrap();
        assert!(!client.starts_with_client());
        let negotiate = client.respond(b"").unwrap();
        assert_eq!(negotiate.get(..8), Some(&b"NTLMSSP\0"[..]));
        assert_eq!(negotiate.get(8), Some(&1));
        let mut challenge = b"NTLMSSP\0\x02\0\0\0\0\0\0\0\x30\0\0\0".to_vec();
        challenge.extend_from_slice(&0x0000_0001u32.to_le_bytes());
        challenge.extend_from_slice(&[9; 8]);
        challenge.extend_from_slice(&[0; 8]);
        let authenticate = client.respond(&challenge).unwrap();
        assert_eq!(authenticate.get(8), Some(&3));
        client.finish().unwrap();
        assert!(client.respond(b"").is_err());
    }
}
