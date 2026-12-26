//! What the engine needs from an end-to-end encryption library: OpenPGP
//! (RFC 9580, PGP/MIME RFC 3156, Autocrypt) and S/MIME 4.0 (RFC 8551) over
//! raw MIME bytes. The host passes a [`Crypto`]; tests pass a fake one.
//!
//! The engine never sees a key's internals: it keeps the bytes a [`Crypto`]
//! hands out ([`KeyMaterial`]) and gives them back when a message is
//! protected or opened.

use std::fmt;

use fluxmail_proto::{
    CryptoScheme, KeyAlgorithm, KeyRevocationReason, MessageSecurity, OpenPgpVersion,
    SecretKeyFormat, TrustedCertificate,
};

use crate::Authority;

/// Imports and generates keys, protects outgoing MIME entities and opens
/// received ones. Calls are CPU-bound and may take a while (RSA, key
/// generation); the engine makes them off UI threads.
///
/// Entities are raw RFC 5322 bytes: header lines, an empty line, the body.
/// Canonical line endings are CRLF; inputs with bare LF are accepted.
pub trait Crypto: Send + Sync {
    /// Reads key material from `data`:
    ///
    /// - OpenPGP keys, armored or binary, one or several (a keyring), public
    ///   or secret. A passphrase-protected secret key is unlocked with
    ///   `passphrase`; [`CryptoError::PassphraseRequired`] without one,
    ///   [`CryptoError::WrongPassphrase`] with a wrong one.
    /// - X.509 certificates, PEM or DER, with or without a PEM private key
    ///   (PKCS #8, PKCS #1 RSA, SEC1 EC, or encrypted PKCS #8 opened by
    ///   `passphrase`). Certificate authorities in a bundle are not entries
    ///   of their own: they ride along as the chain of the certificates they
    ///   issued.
    /// - PKCS #12 (`.p12`, `.pfx`) opened with `passphrase`.
    ///
    /// Every entry is self-contained: the secret part is returned unprotected
    /// and the engine keeps it in the secret store.
    fn import(
        &self,
        data: &[u8],
        passphrase: Option<&str>,
    ) -> Result<Vec<KeyMaterial>, CryptoError>;

    /// Generates a key as `request` asks, created now. An OpenPGP key has
    /// both parts unprotected, as [`KeyMaterial::secret`] says. An S/MIME
    /// request makes a key pair without a certificate: `public` is the DER
    /// `SubjectPublicKeyInfo`, the fingerprint is its SHA-256 and the
    /// addresses and names are the request's; [`Crypto::certificate_request`]
    /// asks a certificate authority for the certificate, and
    /// [`Crypto::certificate_binding`] tells which pair an issued one is for.
    ///
    /// An algorithm the scheme does not offer is [`CryptoError::Unsupported`].
    fn generate(&self, request: &Generate<'_>) -> Result<KeyMaterial, CryptoError>;

    /// Protects an unprotected secret part with `passphrase` for the secret
    /// store; [`Crypto::unseal`] reverses it. OpenPGP: the key's own
    /// passphrase protection; S/MIME: an encrypted PKCS #8 key.
    fn seal(
        &self,
        scheme: CryptoScheme,
        secret: &str,
        passphrase: &str,
    ) -> Result<String, CryptoError>;

    /// Opens a secret part [`Crypto::seal`] protected: the unprotected form,
    /// or [`CryptoError::WrongPassphrase`].
    fn unseal(
        &self,
        scheme: CryptoScheme,
        secret: &str,
        passphrase: &str,
    ) -> Result<String, CryptoError>;

    /// A secret key for backup, protected by `passphrase`: OpenPGP, the
    /// armored secret key, rebuilt from `public` and the unprotected
    /// `secret`; S/MIME, a PKCS #12 file of the key and the certificate chain
    /// in `public`.
    fn export_secret(
        &self,
        scheme: CryptoScheme,
        public: &[u8],
        secret: &str,
        passphrase: &str,
    ) -> Result<SecretExport, CryptoError>;

    /// The PKCS #10 request (PEM) for the S/MIME key pair `secret` for
    /// `name` and `address`.
    fn certificate_request(
        &self,
        name: &str,
        address: &str,
        secret: &str,
    ) -> Result<String, CryptoError>;

    /// For an S/MIME certificate in `public`, the fingerprint a key pair
    /// that [`Crypto::generate`] made for the same public key has; `None`
    /// for anything that is not a certificate.
    fn certificate_binding(&self, public: &[u8]) -> Result<Option<String>, CryptoError>;

    /// What the S/MIME certificate in `public` may be used for, by its key
    /// usage and the kind of its key; its validity period is not looked at.
    /// People have two certificates for one address where each does one.
    fn certificate_usage(&self, public: &[u8]) -> Result<CertificateUsage, CryptoError>;

    /// Whether the S/MIME certificate in `public` is trusted for `address`
    /// now, as a signature made with it would be: the person trusted it for
    /// the address, or it names the address and chains to a trusted
    /// authority. Asks [`KeyLookup::trust`], and [`KeyLookup::fetch`] for an
    /// issuer that is missing. Whether it was revoked is for
    /// [`Crypto::certificate_revocation`].
    fn certificate_trusted(
        &self,
        public: &[u8],
        address: &str,
        keys: &dyn KeyLookup,
    ) -> Result<bool, CryptoError>;

    /// Wraps an outgoing MIME entity in its protective outer entity. See
    /// [`Protect`] for what is produced.
    fn protect(&self, request: &Protect<'_>) -> Result<Vec<u8>, CryptoError>;

    /// Protects one file attached to an inline OpenPGP message, which has
    /// no entity to carry it. See [`ProtectFile`] for what is produced.
    /// S/MIME has no inline form: [`CryptoError::Unsupported`].
    fn protect_file(&self, request: &ProtectFile<'_>) -> Result<Vec<u8>, CryptoError>;

    /// Opens a received message: decrypts what is encrypted, checks what is
    /// signed. `entity` is the message as received; `sender` is the address
    /// of its `From` header, against which a signing key is judged. Keys come
    /// from `keys`.
    ///
    /// `Ok(None)`: the message is neither encrypted nor signed by either
    /// scheme. Detected: PGP/MIME signed and encrypted, inline PGP in a
    /// plain text body (best effort), S/MIME signed (detached and opaque)
    /// and enveloped, either nested in the other.
    fn unprotect(
        &self,
        entity: &[u8],
        sender: Option<&str>,
        keys: &dyn KeyLookup,
    ) -> Result<Option<Unprotected>, CryptoError>;

    /// The value of an `Autocrypt:` header (Autocrypt Level 1) for `address`
    /// and OpenPGP key `public`: `addr`, `prefer-encrypt=mutual` when
    /// `prefer_encrypt`, and the key reduced to what the standard asks for.
    /// Lines are folded with a leading space so the value goes into a header
    /// as it is.
    fn autocrypt_header(
        &self,
        address: &str,
        public: &[u8],
        prefer_encrypt: bool,
    ) -> Result<String, CryptoError>;

    /// Reads the value of a received `Autocrypt:` header and checks that its
    /// key can encrypt.
    fn autocrypt_parse(&self, header: &str) -> Result<AutocryptHeader, CryptoError>;

    /// Reads the OpenPGP public keys in `data` (armored or binary, one or
    /// several) that a Web Key Directory or a keyserver served for
    /// `address`, and keeps those the engine may offer for it: a user id
    /// naming `address` with a valid self-signature, and a key that is
    /// neither revoked nor expired and can encrypt. The answer comes from a
    /// stranger, so each key is cut down to the user ids that name
    /// `address`, and secret keys are ignored. Empty when no key qualifies;
    /// [`CryptoError::Malformed`] when `data` holds no OpenPGP public key.
    fn discovered_keys(&self, data: &[u8], address: &str) -> Result<Vec<KeyMaterial>, CryptoError>;

    /// The OpenPGP message of an Autocrypt Setup Message (Autocrypt Level 1,
    /// section 4): the armored OpenPGP `secret` key (unprotected), marked
    /// with `Autocrypt-Prefer-Encrypt: mutual` when `prefer_encrypt`,
    /// encrypted symmetrically with the Setup Code and armored with
    /// `Passphrase-Format: numeric9x4` and `Passphrase-Begin`. `setup_code`
    /// is the 36 digits, with or without the dashes between the blocks of
    /// four; anything else is [`CryptoError::Malformed`].
    fn autocrypt_setup_seal(
        &self,
        secret: &str,
        prefer_encrypt: bool,
        setup_code: &str,
    ) -> Result<String, CryptoError>;

    /// Opens the armored OpenPGP message of an Autocrypt Setup Message with
    /// its Setup Code. A code that does not open it is
    /// [`CryptoError::WrongPassphrase`]; text that is no Setup Message is
    /// [`CryptoError::Malformed`].
    fn autocrypt_setup_open(
        &self,
        message: &str,
        setup_code: &str,
    ) -> Result<AutocryptSetupKey, CryptoError>;

    /// A public key as it is shared: the armored OpenPGP key, or the PEM of
    /// an S/MIME certificate and its chain.
    fn export(&self, scheme: CryptoScheme, public: &[u8]) -> Result<String, CryptoError>;

    /// Reads the certificate authorities in `data` (PEM or DER, one or
    /// several) as the person adds them for S/MIME. Each must be a CA
    /// certificate (or a self-issued one); anything else is
    /// [`CryptoError::Unusable`], naming it.
    fn authorities(&self, data: &[u8]) -> Result<Vec<Authority>, CryptoError>;

    /// Whether the issuers of the S/MIME certificate (and the chain of
    /// `public`) have revoked it, asked of the responders and distribution
    /// points the certificates name, through [`KeyLookup::fetch`]. A
    /// certificate without revocation information is good; one whose
    /// responders cannot be reached is [`Revocation::Unknown`].
    fn certificate_revocation(
        &self,
        public: &[u8],
        keys: &dyn KeyLookup,
    ) -> Result<Revocation, CryptoError>;

    /// Revokes the OpenPGP key `public` with a revocation signature the
    /// unprotected `secret` makes, dated now. The answer is the key as it is
    /// from now on: the public part with the revocation, and the unprotected
    /// secret part with it, so that [`KeyMaterial::revoked`] is set. A key
    /// that is revoked already is [`CryptoError::Unusable`]; a `secret` that
    /// is not the key's is [`CryptoError::Malformed`].
    fn revoke(
        &self,
        public: &[u8],
        secret: &str,
        revocation: &Revoke<'_>,
    ) -> Result<KeyMaterial, CryptoError>;

    /// Dates the OpenPGP key `public` to expire `expires_in_days` from now,
    /// or never with `None`, by making its self-signatures again with the
    /// unprotected `secret`. This extends a key that expired as well as
    /// shortens one. The answer is the key as it is from now on, both
    /// parts, as [`Crypto::revoke`] has it. A revoked key is
    /// [`CryptoError::Unusable`].
    fn set_expiry(
        &self,
        public: &[u8],
        secret: &str,
        expires_in_days: Option<u32>,
    ) -> Result<KeyMaterial, CryptoError>;

    /// The OpenPGP `secret` part with the self-signatures of `public`, the
    /// same key as it is now: what [`Crypto::revoke`] and
    /// [`Crypto::set_expiry`] changed in the public part, carried over to a
    /// stored secret part, which may be protected by a passphrase (the
    /// protection is kept; nothing is unlocked). A `public` of another key is
    /// [`CryptoError::Malformed`].
    fn update_secret(&self, secret: &str, public: &[u8]) -> Result<String, CryptoError>;

    /// The OpenPGP key `held` with what `received`, a copy of the same key
    /// its owner sent, says that it does not: newer self-signatures (a later
    /// expiry), revocations and subkeys. Nothing `held` says is lost, so an
    /// old copy changes nothing. A user id for an address `held` does not
    /// name is left out: nobody vouched for that one. A `received` that is
    /// another key is [`CryptoError::Malformed`].
    fn renew(&self, held: &[u8], received: &[u8]) -> Result<KeyMaterial, CryptoError>;

    /// The armored revocation certificate of the OpenPGP key `public`: its
    /// primary key and the revocation signature, nothing else, so that it
    /// can be handed to whoever must learn of the revocation. A key that is
    /// not revoked is [`CryptoError::Unusable`].
    fn revocation_certificate(&self, public: &[u8]) -> Result<String, CryptoError>;
}

/// The reason given when the OpenPGP key is revoked ([`Crypto::revoke`]).
#[derive(Debug, Clone, Copy)]
pub struct Revoke<'a> {
    pub reason: KeyRevocationReason,
    /// What readers of the revocation are told; may be empty.
    pub description: &'a str,
}

/// A key to generate.
#[derive(Debug, Clone, Copy)]
pub struct Generate<'a> {
    pub scheme: CryptoScheme,
    /// The person's name; may be empty.
    pub name: &'a str,
    pub address: &'a str,
    /// `None`: the scheme's default.
    pub algorithm: Option<KeyAlgorithm>,
    /// OpenPGP: the key expires this many days from now.
    pub expires_in_days: Option<u32>,
    /// OpenPGP: the key format. S/MIME has no version 6.
    pub version: OpenPgpVersion,
}

/// What a certificate may be used for ([`Crypto::certificate_usage`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CertificateUsage {
    pub sign: bool,
    pub encrypt: bool,
}

/// A secret key as a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretExport {
    pub format: SecretKeyFormat,
    pub data: Vec<u8>,
}

/// One key or certificate, described for the engine's key list.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyMaterial {
    pub scheme: CryptoScheme,
    /// The OpenPGP fingerprint, or the SHA-256 fingerprint of the
    /// certificate's DER; uppercase hex.
    pub fingerprint: String,
    /// The addresses it is for (user ids, or the certificate's `rfc822Name`
    /// and `emailAddress`), lowercase.
    pub addresses: Vec<String>,
    /// The user ids or the certificate subject, for display.
    pub names: Vec<String>,
    /// Seconds since the Unix epoch.
    pub created: i64,
    pub expires: Option<i64>,
    /// OpenPGP: the key carries a valid revocation signature.
    pub revoked: bool,
    /// The public part, which the engine keeps in its storage. OpenPGP: the
    /// binary transferable public key. S/MIME: the DER certificates
    /// concatenated, the end-entity certificate first, then its chain.
    pub public: Vec<u8>,
    /// The secret part, unprotected, for the secret store. OpenPGP: the
    /// armored transferable secret key. S/MIME: the PEM PKCS #8 private key.
    pub secret: Option<String>,
}

impl fmt::Debug for KeyMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyMaterial")
            .field("scheme", &self.scheme)
            .field("fingerprint", &self.fingerprint)
            .field("addresses", &self.addresses)
            .field("names", &self.names)
            .field("created", &self.created)
            .field("expires", &self.expires)
            .field("revoked", &self.revoked)
            .field("public", &format_args!("{} bytes", self.public.len()))
            .field("secret", &self.secret.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// The two parts of a key the engine stores apart, as they come back from
/// storage.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredKey {
    /// [`KeyMaterial::public`].
    pub public: Vec<u8>,
    /// [`KeyMaterial::secret`]; `None` for a correspondent's key.
    pub secret: Option<String>,
}

impl fmt::Debug for StoredKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredKey")
            .field("public", &format_args!("{} bytes", self.public.len()))
            .field("secret", &self.secret.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// An outgoing MIME entity to protect.
///
/// [`Crypto::protect`] returns the outer entity: its own MIME header lines
/// (`Content-Type`, and for S/MIME enveloped data `Content-Transfer-Encoding`
/// and `Content-Disposition`), an empty line and its body, all with CRLF.
/// The caller puts its own message headers (`From`, `To`, `Subject`, `Date`,
/// `Message-ID`, `MIME-Version`) in front of it.
///
/// | `sign` | `encrypt_to` | OpenPGP | S/MIME |
/// |---|---|---|---|
/// | yes | empty | `multipart/signed` + `application/pgp-signature` | `multipart/signed` + `application/pkcs7-signature` |
/// | no | some | `multipart/encrypted` | `application/pkcs7-mime; smime-type=enveloped-data` |
/// | yes | some | `multipart/encrypted` whose payload is signed too | the signed entity, enveloped |
///
/// The sender is among the recipients, so the sent copy stays readable. The
/// signer of an OpenPGP message is added when there is anyone to encrypt to;
/// with `sign` unset the caller adds the sender's own public key to
/// `encrypt_to`. For S/MIME the caller always adds the sender's own
/// certificate, because the one that signs may not be the one that receives.
/// A recipient's certificate whose key usage lacks encipherment or key
/// agreement is refused as [`CryptoError::Unusable`].
///
/// Clear signing (`multipart/signed`) needs a 7-bit entity: quoted-printable
/// or base64 for anything else, otherwise a mail server may rewrite it and
/// break the signature; an entity with 8-bit bytes is refused. Trailing
/// whitespace of lines is dropped and line endings become CRLF before
/// anything is signed or encrypted (RFC 3156 section 3).
#[derive(Debug, Clone, Copy)]
pub struct Protect<'a> {
    pub scheme: CryptoScheme,
    /// The inner entity: the content's MIME headers and body.
    pub entity: &'a [u8],
    /// Sign with this key: it needs both parts, and for S/MIME its
    /// certificate chain rides along in the signature.
    pub sign: Option<&'a StoredKey>,
    /// The public parts of the keys to encrypt to: one per recipient.
    /// Empty, with `hidden_to` empty too: do not encrypt.
    pub encrypt_to: &'a [&'a [u8]],
    /// The keys of the recipients the others must not learn of (`Bcc`).
    /// OpenPGP encrypts to them without naming them (RFC 9580 section
    /// 5.1.8); the number of them still shows. S/MIME has no such thing
    /// and refuses them as [`CryptoError::Unsupported`]: they need a message
    /// of their own.
    pub hidden_to: &'a [&'a [u8]],
    /// OpenPGP only: protect the plain-text body in place (inline PGP)
    /// instead of wrapping the entity. The entity must be a single
    /// `text/plain` part; anything else is [`CryptoError::Unsupported`].
    /// The outer entity is then `text/plain` with the cleartext signature
    /// or the armored message as its body. The files of such a message
    /// are protected one by one, by [`Crypto::protect_file`].
    pub inline: bool,
}

/// A file attached to an inline OpenPGP message, to protect on its own.
///
/// [`Crypto::protect_file`] returns the bytes of a file to attach next to
/// the message body, as the Enigmail and Thunderbird convention has it:
///
/// | `encrypt_to` | `sign` | Result |
/// |---|---|---|
/// | some | no | the file as a binary OpenPGP message (`<name>.pgp`) |
/// | some | yes | the same, signed inside |
/// | empty | yes | a binary detached signature of the file (`<name>.sig`) |
///
/// With neither there is nothing to do: [`CryptoError::Malformed`]. As for
/// [`Protect`], the signer's own key is among the recipients when both are
/// set; with `sign` unset the caller adds it to `encrypt_to`.
#[derive(Debug, Clone, Copy)]
pub struct ProtectFile<'a> {
    pub scheme: CryptoScheme,
    /// The file's bytes as they are.
    pub data: &'a [u8],
    /// Sign with this key: it needs both parts.
    pub sign: Option<&'a StoredKey>,
    /// The public parts of the keys to encrypt to. Empty, with `hidden_to`
    /// empty too: do not encrypt.
    pub encrypt_to: &'a [&'a [u8]],
    /// As [`Protect::hidden_to`].
    pub hidden_to: &'a [&'a [u8]],
}

/// A message [`Crypto::unprotect`] found protected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unprotected {
    /// How it was protected and what was found; what the person sees as the
    /// padlock.
    pub security: MessageSecurity,
    /// The entity to show instead of the message: the decrypted one, or for
    /// a signed message the signed content, without its signature part.
    /// `None` when there is nothing to show: no key opened it, and it holds
    /// nothing else. A message with text or files beside what no key opened
    /// (`security.encrypted` without `security.decrypted`) is shown with
    /// that part as it came.
    pub entity: Option<Vec<u8>>,
    /// The signer's certificate, for an S/MIME signature that verified and
    /// whose certificate the lookup did not hold: the engine keeps it with
    /// `KeyOrigin::Signature`. Keeping it does not trust it: the signature
    /// is valid, and mail is encrypted to it, only when the certificate
    /// chains to a trusted authority or the person trusted it.
    pub learned: Option<KeyMaterial>,
}

/// What a [`Crypto`] asks the engine to look up while opening a message. The
/// engine answers from its storage and secret store.
pub trait KeyLookup {
    /// The secret keys of `scheme` that may open a message for the person:
    /// every account's own, or the account's that received it. Each has
    /// both parts. May be empty.
    fn own(&self, scheme: CryptoScheme) -> Result<Vec<StoredKey>, CryptoError>;

    /// The keys of `scheme` that match `query`: the public parts only need
    /// to be set. Lookup by address finds the keys the engine trusts for it.
    /// Lookup by fingerprint also finds a key whose subkey has that
    /// fingerprint, where the engine knows them. May be empty.
    fn find(
        &self,
        scheme: CryptoScheme,
        query: KeyQuery<'_>,
    ) -> Result<Vec<StoredKey>, CryptoError>;

    /// Whether the person vouches that the key with this fingerprint
    /// (uppercase hex, as [`KeyMaterial::fingerprint`]) belongs to the
    /// addresses it names: they imported or generated it, or confirmed it
    /// with [`Command::SetKeyVerified`](fluxmail_proto::Command::SetKeyVerified).
    /// A key the engine learned by itself (Autocrypt, Web Key Directory, a
    /// keyserver) is not verified until they do. A signature by a held key
    /// that is not verified reads
    /// [`SignatureStatus::Unverified`](fluxmail_proto::SignatureStatus::Unverified).
    /// Every key by default.
    fn verified(&self, _scheme: CryptoScheme, _fingerprint: &str) -> Result<bool, CryptoError> {
        Ok(true)
    }

    /// What the person decided about S/MIME certificates: the authorities
    /// they added and the certificates they trust for an address. Nothing
    /// by default.
    fn trust(&self) -> Result<CertificateTrust, CryptoError> {
        Ok(CertificateTrust::default())
    }

    /// Fetches what a certificate points to: an issuer certificate, an OCSP
    /// response or a CRL. The library never opens a connection itself; by
    /// default nothing can be fetched, so revocation and missing issuers are
    /// simply not found.
    fn fetch(&self, _request: Fetch<'_>) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::Unsupported(
            "fetching certificates and revocation information".into(),
        ))
    }
}

/// What [`KeyLookup::find`] looks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyQuery<'a> {
    /// Uppercase hex, as [`KeyMaterial::fingerprint`].
    Fingerprint(&'a str),
    /// An address, lowercase.
    Address(&'a str),
}

/// What [`KeyLookup::trust`] answers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CertificateTrust {
    /// The DER of each certificate authority the person added.
    pub authorities: Vec<Vec<u8>>,
    /// The certificates the person trusts for an address.
    pub certificates: Vec<TrustedCertificate>,
}

/// A document [`KeyLookup::fetch`] retrieves. The URLs come from
/// certificates a stranger may have made: the host that fetches them must
/// not reach into the person's own network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetch<'a> {
    /// The certificate (DER, or a PKCS #7 holding certificates) at an
    /// authority information access `caIssuers` URL: GET.
    Issuer { url: &'a str },
    /// The answer of an OCSP responder (RFC 6960) to the DER `request`: POST
    /// as `application/ocsp-request`.
    Ocsp { url: &'a str, request: &'a [u8] },
    /// A certificate revocation list at a distribution point: GET.
    Crl { url: &'a str },
}

/// What the issuers say of a certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Revocation {
    /// Not revoked, or no revocation information to ask.
    Good,
    /// Revoked; what the issuer said.
    Revoked(String),
    /// Nobody could say: why (a responder that did not answer, an unknown
    /// issuer).
    Unknown(String),
}

/// A parsed `Autocrypt:` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocryptHeader {
    /// The `addr` attribute, lowercase. The caller checks it against the
    /// message's `From`.
    pub address: String,
    /// `prefer-encrypt=mutual`; any other value reads as no preference.
    pub prefer_encrypt: bool,
    /// The key, public part only; its `addresses` hold `address`.
    pub key: KeyMaterial,
}

/// What an Autocrypt Setup Message carried.
#[derive(Clone, PartialEq, Eq)]
pub struct AutocryptSetupKey {
    /// The armored OpenPGP secret key, unprotected.
    pub secret: String,
    /// The message's `Autocrypt-Prefer-Encrypt` armor header said `mutual`.
    pub prefer_encrypt: bool,
}

impl fmt::Debug for AutocryptSetupKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AutocryptSetupKey")
            .field("secret", &"<redacted>")
            .field("prefer_encrypt", &self.prefer_encrypt)
            .finish()
    }
}

/// Why a [`Crypto`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    /// The input is not what it claims or what the call needs.
    #[error("{0}")]
    Malformed(String),
    /// The input is well formed but uses what this build does not support.
    #[error("not supported: {0}")]
    Unsupported(String),
    /// A secret key is protected and no passphrase was given.
    #[error("the key is protected by a passphrase")]
    PassphraseRequired,
    /// The passphrase does not open the key or file.
    #[error("the passphrase is wrong")]
    WrongPassphrase,
    /// A key cannot do what was asked: it cannot encrypt, cannot sign, is
    /// expired or revoked. The text names the key.
    #[error("{0}")]
    Unusable(String),
    /// The engine's key lookup failed.
    #[error("key lookup failed: {0}")]
    Lookup(String),
    /// A cryptographic operation failed (random numbers, encoding).
    #[error("{0}")]
    Failed(String),
}
