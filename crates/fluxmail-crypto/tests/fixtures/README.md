# Interop fixtures

Material made once by real tools, so the tests check this crate against other
implementations. The tests read the files and never run `gpg` or `openssl`.

The keys and certificates are throw-away test data. Their private keys are
public; never import them anywhere that matters. Passphrase of every
protected file: `correct horse`.

Regenerate a directory by running its script inside that directory:

```sh
cd crates/fluxmail-crypto/tests/fixtures/pgp   && sh generate.sh   # GnuPG 2.5.24
cd crates/fluxmail-crypto/tests/fixtures/smime && sh generate.sh   # OpenSSL 4.1.0
```

A new run makes new keys and new messages: every file changes, and the
fingerprints in the `*.fpr` files with them. Commit the lot, never a mix.

## `pgp/` (GnuPG)

| File | What it is | Made with |
|---|---|---|
| `alice.pub.asc`, `alice.pub.gpg`, `alice.sec.asc` | Ed25519 + X25519 key, no passphrase; armored public, binary public, armored secret | `gpg --quick-generate-key "Alice Example <alice@example.com>" ed25519 cert,sign never`, `gpg --quick-add-key <fpr> cv25519 encr never`, `gpg --export`, `gpg --export-secret-keys` |
| `bob.pub.asc`, `bob.sec.asc` | RSA 3072 key, no passphrase | `gpg --quick-generate-key "Bob Example <bob@example.com>" rsa3072 cert,sign,encr never` |
| `carol.pub.asc`, `carol.sec.asc` | Ed25519 + X25519 key behind a passphrase | as alice, with `--passphrase "correct horse"` |
| `expired.pub.asc`, `expired.sec.asc` | a key made on 2020-01-01 that lasted 30 days | `gpg --faked-system-time 20200101T000000 --quick-generate-key "Expired Example <expired@example.com>" ed25519 cert,sign 30d` and `--quick-add-key ... cv25519 encr 30d` |
| `revoked.pub.asc` | a key with its revocation certificate imported | the certificate GnuPG stores in `openpgp-revocs.d`, imported with `gpg --import` |
| `ring.pub.asc` | the three public keys in one file | `gpg --armor --export alice@example.com bob@example.com carol@example.com` |
| `*.fpr` | primary key fingerprints | `gpg --list-keys --with-colons` |
| `alice.autocrypt.keydata` | the Autocrypt `keydata` of alice | `gpg --export --export-options export-minimal alice@example.com \| base64` |
| `inner.txt` | the MIME entity every `.eml` protects | `printf` |
| `signed.eml` | `multipart/signed` by alice (RFC 3156 section 5) | `gpg --local-user alice@example.com --armor --detach-sign inner.txt` |
| `encrypted.eml` | `multipart/encrypted` to alice and bob | `gpg --armor --encrypt --recipient alice@example.com --recipient bob@example.com` |
| `signed-encrypted.eml` | the same, signed by alice inside | `gpg --armor --sign --local-user alice@example.com --encrypt ...` |
| `encrypted-rsa.eml` | `multipart/encrypted` to bob only | `gpg --armor --encrypt --recipient bob@example.com` |
| `encrypted-ocb.eml` | `multipart/encrypted` to alice with OCB (SEIPDv2) | `gpg --force-ocb --armor --encrypt --recipient alice@example.com` |
| `inline-clearsigned.asc` | inline PGP, cleartext signature | `gpg --clearsign body.txt` |
| `inline-encrypted.asc` | inline PGP, encrypted | `gpg --armor --encrypt --recipient alice@example.com body.txt` |
| `inline-signed-encrypted.asc` | inline PGP, signed then encrypted | `gpg --armor --sign --encrypt ... body.txt` |

The `.eml` files are assembled by the script around the `gpg` output; they
have only the MIME headers of the outer entity, as `Crypto::unprotect` gets
them.

## `smime/` (OpenSSL)

| File | What it is | Made with |
|---|---|---|
| `ca.pem` | self-signed CA; its key is discarded | `openssl req -x509 -newkey rsa:2048` |
| `alice.*`, `bob.*` | RSA 2048 end-entity certificates (`.pem`), PKCS #8 keys (`.key`) | `openssl req -new`, `openssl x509 -req -CA ca.pem` |
| `carol.*` | EC P-256, `digitalSignature` and `keyAgreement` (signs, and receives through ECDH) | `-newkey ec -pkeyopt ec_paramgen_curve:P-256` |
| `dave.*` | EC P-384, `digitalSignature` and `keyAgreement` | `-pkeyopt ec_paramgen_curve:P-384` |
| `grace.*` | EC P-256, `digitalSignature` only (cannot receive) | `-newkey ec -pkeyopt ec_paramgen_curve:P-256` |
| `frank.*` | RSA 2048, `digitalSignature` only (no `keyEncipherment`) | key usage `digitalSignature` |
| `eve.*` | RSA 2048, valid only in January 2020 | `openssl x509 -req -not_before 20200101000000Z -not_after 20200201000000Z` |
| `alice.der` | alice's certificate in DER | `openssl x509 -outform DER` |
| `alice.key.pkcs1.pem` | alice's key as PKCS #1 RSA | `openssl rsa -traditional` |
| `carol.key.sec1.pem` | carol's key as SEC1 EC | `openssl ec` |
| `alice.key.enc.pem` | alice's key as encrypted PKCS #8 | `openssl pkcs8 -topk8 -passout pass:...` |
| `alice.p12`, `carol.p12` | PKCS #12 (alice's with the CA) | `openssl pkcs12 -export -passout pass:...` |
| `alice.bundle.pem` | certificate, key and CA in one PEM | `cat alice.pem alice.key ca.pem` |
| `inner.txt` | the MIME entity every `.eml` protects | `printf` |
| `signed-detached.eml` | `multipart/signed`, RSA, SHA-256 | `openssl cms -sign -noindef -md sha256 -certfile ca.pem` |
| `signed-opaque.eml` | `application/pkcs7-mime; smime-type=signed-data` | `... -nodetach` |
| `signed-nocerts.eml` | detached, no certificates inside | `... -nocerts` |
| `signed-sha1.eml` | detached, SHA-1 | `... -md sha1` |
| `signed-p256.eml`, `signed-p384.eml` | detached, ECDSA | `-signer carol.pem`, `-signer dave.pem -md sha384` |
| `enveloped-cbc256.eml` | enveloped to alice and bob, AES-256-CBC, RSA PKCS #1 v1.5 | `openssl cms -encrypt -aes-256-cbc alice.pem bob.pem` |
| `enveloped-cbc128.eml` | AES-128-CBC to alice | `-aes-128-cbc` |
| `enveloped-oaep.eml` | RSA-OAEP key transport to alice | `-keyopt rsa_padding_mode:oaep` |
| `enveloped-gcm256.eml`, `enveloped-gcm128.eml` | AES-GCM `AuthEnvelopedData` (RFC 5083) to alice | `-aes-256-gcm`, `-aes-128-gcm` |
| `enveloped-ec-p256.eml`, `enveloped-ec-p384.eml` | ECDH key agreement (RFC 5753 `KeyAgreeRecipientInfo`, OpenSSL's default `dhSinglePass-stdDH-sha1kdf-scheme`, `id-aes256-wrap`) to carol, to dave | `openssl cms -encrypt -aes-256-cbc carol.pem`, `... dave.pem` |
| `enveloped-ec-sha256kdf.eml`, `enveloped-ec-sha384kdf.eml` | the same with SHA-256 and SHA-384 as the KDF hash | `-recip carol.pem -keyopt ecdh_kdf_md:sha256`, `-recip dave.pem -keyopt ecdh_kdf_md:sha384` |
| `enveloped-ec-gcm.eml` | AES-256-GCM `AuthEnvelopedData` to carol (ECDH) | `-aes-256-gcm carol.pem` |
| `enveloped-ec-keyid.eml` | the recipient named by subject key identifier (`rKeyId`) | `-keyid carol.pem` |
| `enveloped-ec-cofactor.eml` | `dhSinglePass-cofactorDH-sha1kdf-scheme` | `-recip carol.pem -keyopt ecdh_cofactor_mode:1` |
| `enveloped-mixed.eml` | one envelope, RSA entry for alice and ECDH entries for carol and dave | `openssl cms -encrypt -aes-256-cbc alice.pem carol.pem dave.pem` |
| `signed-enveloped.eml` | alice's signed entity, enveloped to alice and bob | `openssl cms -sign`, then `openssl cms -encrypt` |
| `signed-opaque-ber.eml` | as `signed-opaque.eml`, in BER with indefinite lengths | `openssl cms -sign -stream -nodetach` |
| `enveloped-cbc256-ber.eml`, `enveloped-gcm256-ber.eml` | to alice, in BER with indefinite lengths and the ciphertext in segments | `openssl cms -encrypt -stream` |
| `henry.*` | Ed25519, `digitalSignature` only (CMS has no key agreement with Ed25519) | `-newkey ed25519` |
| `ivy.*` | EC P-521, `digitalSignature` and `keyAgreement` | `-pkeyopt ec_paramgen_curve:P-521` |
| `jules.*` | EC brainpoolP256r1, `digitalSignature` only: a curve this build does not check | `-newkey ec -pkeyopt ec_paramgen_curve:brainpoolP256r1` |
| `signed-p521.eml`, `signed-ed25519.eml`, `signed-brainpool.eml` | detached, ECDSA P-521 with SHA-512, pure Ed25519, ECDSA brainpoolP256r1 | `-signer ivy.pem -md sha512`, `-signer henry.pem`, `-signer jules.pem -md sha256` |
| `signed-pss.eml` | detached, RSASSA-PSS (RFC 4056), SHA-256 | `-md sha256 -keyopt rsa_padding_mode:pss` |
| `signed-pss-mgf.eml` | RSASSA-PSS whose MGF1 hash (SHA-512) differs from the message digest: not checked | `-keyopt rsa_padding_mode:pss -keyopt rsa_mgf1_md:sha512` |
| `enveloped-ec-p521.eml`, `enveloped-ec-sha512kdf.eml` | ECDH to ivy, OpenSSL's default KDF and SHA-512 | `openssl cms -encrypt -aes-256-cbc ivy.pem`, `-recip ivy.pem -keyopt ecdh_kdf_md:sha512` |
