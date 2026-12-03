//! NTLMv2 (MS-NLMP): the three messages of the exchange, for the SASL
//! mechanism `NTLM` and for HTTP's `WWW-Authenticate: NTLM`.
//!
//! Only NTLMv2 is spoken: the response is an HMAC-MD5 over the server's
//! challenge and the client's blob (MS-NLMP 3.3.2). The LM and NTLMv1
//! responses, which are brute-forceable, are never computed, and the
//! LM response is `Z(24)` when the server supplies a timestamp. Extended
//! session security is requested; signing and sealing are not (the
//! protocols above run under TLS), so there is no key exchange and no RC4.
//! When the server's target info carries a timestamp, the client says so
//! with `MsvAvFlags` and adds the MIC over all three messages, which servers
//! that enforce it (Windows since Vista) refuse to log in without.

use hmac::{Hmac, Mac};
use md4::{Digest as _, Md4};
use md5::Md5;

use super::{Nonce, SaslError};

const SIGNATURE: &[u8; 8] = b"NTLMSSP\0";
const NEGOTIATE: u32 = 1;
const CHALLENGE: u32 = 2;
const AUTHENTICATE: u32 = 3;

const UNICODE: u32 = 0x0000_0001;
const REQUEST_TARGET: u32 = 0x0000_0004;
const NTLM: u32 = 0x0000_0200;
const ALWAYS_SIGN: u32 = 0x0000_8000;
const EXTENDED_SESSION_SECURITY: u32 = 0x0008_0000;
const TARGET_INFO: u32 = 0x0080_0000;
const KEY_128: u32 = 0x2000_0000;
const KEY_56: u32 = 0x8000_0000;
/// What the client offers in its first message.
const OFFERED: u32 = UNICODE
    | REQUEST_TARGET
    | NTLM
    | ALWAYS_SIGN
    | EXTENDED_SESSION_SECURITY
    | TARGET_INFO
    | KEY_128
    | KEY_56;

const AV_END: u16 = 0;
const AV_FLAGS: u16 = 6;
const AV_TIMESTAMP: u16 = 7;
/// `MsvAvFlags`: the client's AUTHENTICATE message carries a MIC.
const AV_FLAG_MIC: u32 = 0x0000_0002;

/// The fixed part of an AUTHENTICATE message without (64) and with (88: a
/// version and the MIC) a MIC.
const HEADER: usize = 64;
const HEADER_WITH_MIC: usize = 88;

#[derive(Debug)]
enum Step {
    Start,
    /// The NEGOTIATE message that went, which the MIC covers.
    Negotiated(Vec<u8>),
    Done,
}

/// One NTLMv2 login, from the client's side.
#[derive(Debug)]
pub struct Ntlm {
    user: String,
    domain: String,
    nt_hash: [u8; 16],
    client_challenge: [u8; 8],
    step: Step,
}

impl Ntlm {
    /// A login as `username`: `DOMAIN\user`, a UPN (`user@example.org`, sent
    /// whole with no domain) or a bare name. The client challenge is
    /// random, or the first eight bytes of a fixed [`Nonce`].
    pub fn new(username: &str, password: &str, nonce: Nonce<'_>) -> Result<Self, SaslError> {
        let (domain, user) = username.split_once('\\').unwrap_or(("", username));
        Ok(Self::with_challenge(
            user,
            domain,
            password,
            nonce.eight_bytes()?,
        ))
    }

    fn with_challenge(user: &str, domain: &str, password: &str, client_challenge: [u8; 8]) -> Self {
        Self {
            user: user.to_owned(),
            domain: domain.to_owned(),
            nt_hash: Md4::digest(utf16le(password)).into(),
            client_challenge,
            step: Step::Start,
        }
    }

    /// The next message for the server's `challenge`: the NEGOTIATE message
    /// first (any challenge, an empty one included), then the AUTHENTICATE
    /// message for the server's CHALLENGE message.
    pub fn respond(&mut self, challenge: &[u8]) -> Result<Vec<u8>, SaslError> {
        match std::mem::replace(&mut self.step, Step::Done) {
            Step::Start => {
                let message = negotiate_message();
                self.step = Step::Negotiated(message.clone());
                Ok(message)
            }
            Step::Negotiated(negotiate) => self.authenticate(&negotiate, challenge),
            Step::Done => Err(SaslError::Malformed(
                "the server went on after the NTLM exchange was complete",
            )),
        }
    }

    fn authenticate(&self, negotiate: &[u8], message: &[u8]) -> Result<Vec<u8>, SaslError> {
        let challenge = Challenge::parse(message)?;
        if challenge.flags & UNICODE == 0 {
            return Err(SaslError::Unusable(
                "the server's NTLM does not take Unicode names",
            ));
        }
        let flags = challenge.flags & OFFERED;
        let av_pairs = client_av_pairs(challenge.target_info, challenge.timestamp.is_some())?;
        let v2 = V2::compute(
            &self.nt_hash,
            &self.user,
            &self.domain,
            &challenge.server_challenge,
            &self.client_challenge,
            challenge.timestamp.unwrap_or_default(),
            &av_pairs,
        )?;
        // With a server timestamp the LM response is not sent (MS-NLMP 3.1.5.1.2).
        let lm = if challenge.timestamp.is_some() {
            vec![0; 24]
        } else {
            v2.lm_response
        };
        let fields = Fields {
            flags,
            lm: &lm,
            nt: &v2.nt_response,
            domain: &utf16le(&self.domain),
            user: &utf16le(&self.user),
        };
        if challenge.timestamp.is_none() {
            return fields.message(None);
        }
        // MIC = HMAC_MD5(ExportedSessionKey, NEGOTIATE || CHALLENGE || AUTHENTICATE
        // with a zero MIC); without a key exchange the exported key is the
        // session base key.
        let unsigned = fields.message(Some([0; 16]))?;
        let mic = hmac_md5(&v2.session_base_key, &[negotiate, message, &unsigned])?;
        fields.message(Some(mic))
    }
}

fn negotiate_message() -> Vec<u8> {
    let mut message = Vec::with_capacity(32);
    message.extend_from_slice(SIGNATURE);
    message.extend_from_slice(&NEGOTIATE.to_le_bytes());
    message.extend_from_slice(&OFFERED.to_le_bytes());
    // No domain, no workstation: both fields empty, at the end.
    for _ in 0..2 {
        message.extend_from_slice(&0u16.to_le_bytes());
        message.extend_from_slice(&0u16.to_le_bytes());
        message.extend_from_slice(&32u32.to_le_bytes());
    }
    message
}

/// What an AUTHENTICATE message says besides the response keys.
struct Fields<'a> {
    flags: u32,
    lm: &'a [u8],
    nt: &'a [u8],
    domain: &'a [u8],
    user: &'a [u8],
}

impl Fields<'_> {
    /// The message, with `mic` after the version when there is one.
    fn message(&self, mic: Option<[u8; 16]>) -> Result<Vec<u8>, SaslError> {
        let header = if mic.is_some() {
            HEADER_WITH_MIC
        } else {
            HEADER
        };
        let mut message = Vec::with_capacity(header);
        message.extend_from_slice(SIGNATURE);
        message.extend_from_slice(&AUTHENTICATE.to_le_bytes());
        let mut payload = Vec::new();
        // Workstation and the encrypted session key stay empty.
        for field in [self.lm, self.nt, self.domain, self.user, &[], &[]] {
            let length = u16::try_from(field.len())
                .map_err(|_| SaslError::Unusable("a field of the NTLM message is too long"))?;
            let offset = u32::try_from(header.saturating_add(payload.len()))
                .map_err(|_| SaslError::Unusable("the NTLM message is too long"))?;
            message.extend_from_slice(&length.to_le_bytes());
            message.extend_from_slice(&length.to_le_bytes());
            message.extend_from_slice(&offset.to_le_bytes());
            payload.extend_from_slice(field);
        }
        message.extend_from_slice(&self.flags.to_le_bytes());
        if let Some(mic) = mic {
            // The version is not offered, so it is zero.
            message.extend_from_slice(&[0; 8]);
            message.extend_from_slice(&mic);
        }
        message.extend_from_slice(&payload);
        Ok(message)
    }
}

/// The parts of a CHALLENGE message the client uses.
struct Challenge<'a> {
    flags: u32,
    server_challenge: [u8; 8],
    target_info: &'a [u8],
    /// `MsvAvTimestamp` of the target info.
    timestamp: Option<[u8; 8]>,
}

impl<'a> Challenge<'a> {
    fn parse(message: &'a [u8]) -> Result<Self, SaslError> {
        let malformed = SaslError::Malformed("the server's NTLM challenge is malformed");
        if message.get(..8) != Some(SIGNATURE) || u32_at(message, 8) != Some(CHALLENGE) {
            return Err(malformed);
        }
        let flags = u32_at(message, 20).ok_or_else(|| malformed.clone())?;
        let server_challenge = message
            .get(24..32)
            .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
            .ok_or_else(|| malformed.clone())?;
        // A challenge without target info ends after the challenge itself.
        let target_info = match (u16_at(message, 40), u32_at(message, 44)) {
            (Some(length), Some(offset)) => {
                let start = usize::try_from(offset).map_err(|_| malformed.clone())?;
                let end = start.saturating_add(usize::from(length));
                message.get(start..end).ok_or_else(|| malformed.clone())?
            }
            _ => &[],
        };
        let mut timestamp = None;
        for pair in AvPairs(target_info) {
            let (id, value) = pair.ok_or_else(|| malformed.clone())?;
            if id == AV_TIMESTAMP {
                timestamp = Some(<[u8; 8]>::try_from(value).map_err(|_| malformed.clone())?);
            }
        }
        Ok(Self {
            flags,
            server_challenge,
            target_info,
            timestamp,
        })
    }
}

/// The AV pairs of a target info, up to its end marker; an item is `None`
/// where the list is cut short.
struct AvPairs<'a>(&'a [u8]);

impl<'a> Iterator for AvPairs<'a> {
    type Item = Option<(u16, &'a [u8])>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let item = (|| {
            let id = u16_at(self.0, 0)?;
            let length = usize::from(u16_at(self.0, 2)?);
            let value = self.0.get(4..4usize.saturating_add(length))?;
            Some((id, value, self.0.get(4usize.saturating_add(length)..)?))
        })();
        match item {
            Some((AV_END, _, _)) => {
                self.0 = &[];
                None
            }
            Some((id, value, rest)) => {
                self.0 = rest;
                Some(Some((id, value)))
            }
            None => {
                self.0 = &[];
                Some(None)
            }
        }
    }
}

/// The server's AV pairs as the client sends them back inside the blob: the
/// same, with `MsvAvFlags` saying that a MIC follows when the server gave a
/// timestamp, and the end marker.
fn client_av_pairs(target_info: &[u8], with_mic: bool) -> Result<Vec<u8>, SaslError> {
    let mut out = Vec::with_capacity(target_info.len().saturating_add(16));
    let mut flags_seen = false;
    for pair in AvPairs(target_info) {
        let (id, value) = pair.ok_or(SaslError::Malformed(
            "the server's NTLM target info is cut short",
        ))?;
        let value = if id == AV_FLAGS && with_mic {
            flags_seen = true;
            let flags = <[u8; 4]>::try_from(value)
                .map(u32::from_le_bytes)
                .map_err(|_| SaslError::Malformed("the server's NTLM flags are malformed"))?;
            (flags | AV_FLAG_MIC).to_le_bytes().to_vec()
        } else {
            value.to_vec()
        };
        push_pair(&mut out, id, &value)?;
    }
    if with_mic && !flags_seen {
        push_pair(&mut out, AV_FLAGS, &AV_FLAG_MIC.to_le_bytes())?;
    }
    push_pair(&mut out, AV_END, &[])?;
    Ok(out)
}

fn push_pair(out: &mut Vec<u8>, id: u16, value: &[u8]) -> Result<(), SaslError> {
    let length = u16::try_from(value.len())
        .map_err(|_| SaslError::Malformed("an NTLM target info value is too long"))?;
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&length.to_le_bytes());
    out.extend_from_slice(value);
    Ok(())
}

/// The NTLMv2 responses and key (MS-NLMP 3.3.2).
struct V2 {
    nt_response: Vec<u8>,
    lm_response: Vec<u8>,
    session_base_key: [u8; 16],
}

impl V2 {
    fn compute(
        nt_hash: &[u8; 16],
        user: &str,
        domain: &str,
        server_challenge: &[u8; 8],
        client_challenge: &[u8; 8],
        time: [u8; 8],
        av_pairs: &[u8],
    ) -> Result<Self, SaslError> {
        // NTOWFv2 = HMAC_MD5(NT hash, UTF16LE(UPPER(user) || domain))
        let identity = utf16le(&format!("{}{domain}", user.to_uppercase()));
        let key = hmac_md5(nt_hash, &[&identity])?;
        // The blob: versions, reserved, time, client challenge, reserved,
        // the AV pairs, reserved.
        let mut blob = Vec::with_capacity(av_pairs.len().saturating_add(32));
        blob.extend_from_slice(&[1, 1, 0, 0, 0, 0, 0, 0]);
        blob.extend_from_slice(&time);
        blob.extend_from_slice(client_challenge);
        blob.extend_from_slice(&[0; 4]);
        blob.extend_from_slice(av_pairs);
        blob.extend_from_slice(&[0; 4]);
        let proof = hmac_md5(&key, &[server_challenge, &blob])?;
        let mut nt_response = proof.to_vec();
        nt_response.extend_from_slice(&blob);
        let mut lm_response = hmac_md5(&key, &[server_challenge, client_challenge])?.to_vec();
        lm_response.extend_from_slice(client_challenge);
        Ok(Self {
            nt_response,
            lm_response,
            session_base_key: hmac_md5(&key, &[&proof])?,
        })
    }
}

fn hmac_md5(key: &[u8], parts: &[&[u8]]) -> Result<[u8; 16], SaslError> {
    let mut mac = <Hmac<Md5> as Mac>::new_from_slice(key)
        .map_err(|_| SaslError::Unusable("HMAC rejected the key"))?;
    for part in parts {
        mac.update(part);
    }
    Ok(mac.finalize().into_bytes().into())
}

fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let end = at.checked_add(2)?;
    bytes
        .get(at..end)
        .and_then(|field| <[u8; 2]>::try_from(field).ok())
        .map(u16::from_le_bytes)
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    bytes
        .get(at..end)
        .and_then(|field| <[u8; 4]>::try_from(field).ok())
        .map(u32::from_le_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// The target info of MS-NLMP 4.2.4: `NbDomainName` Domain, `NbComputerName`
    /// Server.
    fn vector_av_pairs() -> Vec<u8> {
        let mut out = Vec::new();
        push_pair(&mut out, 2, &utf16le("Domain")).unwrap();
        push_pair(&mut out, 1, &utf16le("Server")).unwrap();
        push_pair(&mut out, AV_END, &[]).unwrap();
        out
    }

    /// MS-NLMP 4.2.4: User, Domain, Password, server challenge
    /// `0123456789abcdef`, client challenge `aaaaaaaa`, time zero.
    #[test]
    fn ntlmv2_matches_the_ms_nlmp_test_vectors() {
        let nt_hash: [u8; 16] = Md4::digest(utf16le("Password")).into();
        assert_eq!(hex(&nt_hash), "a4f49c406510bdcab6824ee7c30fd852");
        let v2 = V2::compute(
            &nt_hash,
            "User",
            "Domain",
            &[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef],
            &[0xaa; 8],
            [0; 8],
            &vector_av_pairs(),
        )
        .unwrap();
        assert_eq!(
            hex(&v2.lm_response),
            "86c35097ac9cec102554764a57cccc19aaaaaaaaaaaaaaaa"
        );
        assert_eq!(
            hex(&v2.nt_response[..16]),
            "68cd0ab851e51c96aabc927bebef6a1c"
        );
        assert_eq!(
            hex(&v2.session_base_key),
            "8de40ccadbc14a82f15cb0ad0de95ca3"
        );
        // The blob after the proof, as in 4.2.4.1.3.
        assert_eq!(
            hex(&v2.nt_response[16..]),
            concat!(
                "0101000000000000",
                "0000000000000000",
                "aaaaaaaaaaaaaaaa",
                "00000000",
                "02000c0044006f006d00610069006e00",
                "01000c00530065007200760065007200",
                "00000000",
                "00000000"
            )
        );
        let key = hmac_md5(&nt_hash, &[&utf16le("USERDomain")]).unwrap();
        assert_eq!(hex(&key), "0c868a403bfd7a93a3001ef22ef02e3f");
    }

    fn challenge_message(flags: u32, target_info: &[u8]) -> Vec<u8> {
        let mut message = Vec::new();
        message.extend_from_slice(SIGNATURE);
        message.extend_from_slice(&CHALLENGE.to_le_bytes());
        // Target name: empty.
        message.extend_from_slice(&[0, 0, 0, 0, 48, 0, 0, 0]);
        message.extend_from_slice(&flags.to_le_bytes());
        message.extend_from_slice(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
        message.extend_from_slice(&[0; 8]);
        let length = u16::try_from(target_info.len()).unwrap();
        message.extend_from_slice(&length.to_le_bytes());
        message.extend_from_slice(&length.to_le_bytes());
        message.extend_from_slice(&48u32.to_le_bytes());
        message.extend_from_slice(target_info);
        message
    }

    fn field(message: &[u8], at: usize) -> &[u8] {
        let length = usize::from(u16_at(message, at).unwrap());
        let offset = usize::try_from(u32_at(message, at + 4).unwrap()).unwrap();
        &message[offset..offset + length]
    }

    #[test]
    fn the_exchange_without_a_timestamp_sends_the_vector_response() {
        let mut ntlm = Ntlm::with_challenge("User", "Domain", "Password", [0xaa; 8]);
        let first = ntlm.respond(b"").unwrap();
        assert_eq!(first.get(..12), Some(&b"NTLMSSP\0\x01\0\0\0"[..]));
        let server = challenge_message(0xe288_8233 & !0x0000_0010, &vector_av_pairs());
        let third = ntlm.respond(&server).unwrap();
        assert_eq!(u32_at(&third, 8), Some(AUTHENTICATE));
        // No MIC: the header ends at the flags.
        assert_eq!(field(&third, 12).len(), 24);
        assert_eq!(
            hex(field(&third, 12)),
            "86c35097ac9cec102554764a57cccc19aaaaaaaaaaaaaaaa"
        );
        assert_eq!(
            hex(&field(&third, 20)[..16]),
            "68cd0ab851e51c96aabc927bebef6a1c"
        );
        assert_eq!(field(&third, 28), utf16le("Domain"));
        assert_eq!(field(&third, 36), utf16le("User"));
        assert!(ntlm.respond(b"").is_err());
    }

    #[test]
    fn a_server_timestamp_brings_the_flag_the_mic_and_no_lm_response() {
        let mut target = Vec::new();
        push_pair(&mut target, 2, &utf16le("Domain")).unwrap();
        push_pair(&mut target, AV_FLAGS, &1u32.to_le_bytes()).unwrap();
        push_pair(&mut target, AV_TIMESTAMP, &[7; 8]).unwrap();
        push_pair(&mut target, AV_END, &[]).unwrap();
        let server = challenge_message(0xe288_8233 & !0x0000_0010, &target);
        let mut ntlm = Ntlm::with_challenge("user", "Domain", "Password", [0xaa; 8]);
        let first = ntlm.respond(&[]).unwrap();
        let third = ntlm.respond(&server).unwrap();
        assert_eq!(field(&third, 12), [0u8; 24]);
        let nt = field(&third, 20);
        // The blob carries the server's time and the flags with the MIC bit.
        assert_eq!(nt.get(24..32), Some(&[7u8; 8][..]));
        let flags = AV_FLAGS.to_le_bytes();
        let at = nt.windows(2).position(|window| window == flags).unwrap();
        assert_eq!(nt.get(at + 4..at + 8), Some(&3u32.to_le_bytes()[..]));
        // The MIC is the HMAC of the three messages with the field zeroed,
        // under the session base key.
        let mut zeroed = third.clone();
        let mic = zeroed[72..88].to_vec();
        zeroed[72..88].fill(0);
        let nt_hash: [u8; 16] = Md4::digest(utf16le("Password")).into();
        let key = hmac_md5(&nt_hash, &[&utf16le("USERDomain")]).unwrap();
        let session_key = hmac_md5(&key, &[&nt[..16]]).unwrap();
        let expected = hmac_md5(&session_key, &[&first, &server, &zeroed]).unwrap();
        assert_eq!(mic, expected);
    }

    #[test]
    fn user_names_split_into_domain_and_user() {
        let ntlm = Ntlm::new("CORP\\alice", "pw", Nonce::Fixed("12345678")).unwrap();
        assert_eq!(
            (ntlm.domain.as_str(), ntlm.user.as_str()),
            ("CORP", "alice")
        );
        let ntlm = Ntlm::new("alice@example.org", "pw", Nonce::Fixed("12345678")).unwrap();
        assert_eq!(
            (ntlm.domain.as_str(), ntlm.user.as_str()),
            ("", "alice@example.org")
        );
        assert!(Ntlm::new("alice", "pw", Nonce::Fixed("short")).is_err());
    }

    #[test]
    fn malformed_challenges_are_refused() {
        let mut ntlm = Ntlm::with_challenge("u", "", "p", [0; 8]);
        ntlm.respond(b"").unwrap();
        assert!(ntlm.respond(b"NTLMSSP\0\x02\0\0\0").is_err());
        let mut ntlm = Ntlm::with_challenge("u", "", "p", [0; 8]);
        ntlm.respond(b"").unwrap();
        // A target info that runs past the message.
        let mut cut = challenge_message(UNICODE, &vector_av_pairs());
        cut.truncate(60);
        assert!(ntlm.respond(&cut).is_err());
        let mut ntlm = Ntlm::with_challenge("u", "", "p", [0; 8]);
        ntlm.respond(b"").unwrap();
        // OEM-only servers cannot be answered.
        assert!(ntlm.respond(&challenge_message(0, &[])).is_err());
    }
}
