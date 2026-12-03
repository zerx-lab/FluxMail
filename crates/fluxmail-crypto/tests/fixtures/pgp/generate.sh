#!/bin/sh
# Regenerates the OpenPGP fixtures in this directory. Needs GnuPG 2.4 or
# newer. Run it inside this directory; the tests read the files and never
# run gpg. The keyring lives in a throw-away home directory.
set -eu
PASS="correct horse"
export GNUPGHOME
GNUPGHOME=$(mktemp -d)
trap 'rm -rf "$GNUPGHOME"' EXIT
gpg() { command gpg --batch --yes --pinentry-mode loopback "$@"; }

# alice: Ed25519 + X25519, no passphrase. bob: RSA 3072, no passphrase.
# carol: Ed25519 + X25519 behind a passphrase.
gpg --passphrase '' --quick-generate-key "Alice Example <alice@example.com>" ed25519 cert,sign never
ALICE=$(gpg --list-keys --with-colons alice@example.com | awk -F: '/^fpr/ {print $10; exit}')
gpg --passphrase '' --quick-add-key "$ALICE" cv25519 encr never
gpg --passphrase '' --quick-generate-key "Bob Example <bob@example.com>" rsa3072 cert,sign,encr never
gpg --passphrase "$PASS" --quick-generate-key "Carol Example <carol@example.com>" ed25519 cert,sign never
CAROL=$(gpg --list-keys --with-colons carol@example.com | awk -F: '/^fpr/ {print $10; exit}')
gpg --passphrase "$PASS" --quick-add-key "$CAROL" cv25519 encr never

# expired: made in 2020 with a lifetime of 30 days. revoked: revoked by its owner.
FAKED=20200101T000000
gpg --faked-system-time "$FAKED" --passphrase '' --quick-generate-key "Expired Example <expired@example.com>" ed25519 cert,sign 30d
EXPIRED=$(gpg --list-keys --with-colons expired@example.com | awk -F: '/^fpr/ {print $10; exit}')
gpg --faked-system-time "$FAKED" --passphrase '' --quick-add-key "$EXPIRED" cv25519 encr 30d
gpg --passphrase '' --quick-generate-key "Revoked Example <revoked@example.com>" ed25519 cert,sign never
REVOKED=$(gpg --list-keys --with-colons revoked@example.com | awk -F: '/^fpr/ {print $10; exit}')
gpg --passphrase '' --quick-add-key "$REVOKED" cv25519 encr never
# GnuPG stores a revocation certificate with every new key, disarmed with a
# leading colon so nobody imports it by accident.
sed 's/^:-----BEGIN/-----BEGIN/' "$GNUPGHOME/openpgp-revocs.d/$REVOKED.rev" > revoked.rev
gpg --import revoked.rev

echo "$ALICE" > alice.fpr
echo "$EXPIRED" > expired.fpr
echo "$REVOKED" > revoked.fpr
gpg --list-keys --with-colons bob@example.com | awk -F: '/^fpr/ {print $10; exit}' > bob.fpr
echo "$CAROL" > carol.fpr

gpg --armor --export alice@example.com > alice.pub.asc
gpg --export alice@example.com > alice.pub.gpg
gpg --armor --export-secret-keys alice@example.com > alice.sec.asc
gpg --armor --export bob@example.com > bob.pub.asc
gpg --armor --export-secret-keys bob@example.com > bob.sec.asc
gpg --armor --export carol@example.com > carol.pub.asc
gpg --passphrase "$PASS" --armor --export-secret-keys carol@example.com > carol.sec.asc
gpg --armor --export alice@example.com bob@example.com carol@example.com > ring.pub.asc
gpg --armor --export expired@example.com > expired.pub.asc
gpg --armor --export-secret-keys expired@example.com > expired.sec.asc
gpg --armor --export revoked@example.com > revoked.pub.asc

# Key discovery: multi has three user ids (two of them for other addresses,
# one written with capitals) and an encryption subkey; signonly has no key
# that can encrypt.
gpg --passphrase '' --quick-generate-key "Multi Example <multi@example.com>" ed25519 cert,sign never
MULTI=$(gpg --list-keys --with-colons multi@example.com | awk -F: '/^fpr/ {print $10; exit}')
gpg --passphrase '' --quick-add-key "$MULTI" cv25519 encr never
gpg --passphrase '' --quick-add-uid "$MULTI" "Multi Work <multi@work.example.net>"
gpg --passphrase '' --quick-add-uid "$MULTI" "Multi <Other@Elsewhere.Test>"
gpg --passphrase '' --quick-generate-key "Signer Example <signer@example.com>" ed25519 cert,sign never
echo "$MULTI" > multi.fpr
gpg --armor --export multi@example.com > multi.pub.asc
gpg --armor --export signer@example.com > signonly.pub.asc

# The Autocrypt keydata of alice: the minimal binary key, base64.
gpg --export --export-options export-minimal alice@example.com | base64 | tr -d '\n' > alice.autocrypt.keydata

# The MIME entity every message below protects, in canonical CRLF form.
printf 'Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\nHello Bob,\r\nthis is the plain text.\r\n' > inner.txt

# multipart/signed, signed by alice (RFC 3156 section 5).
gpg --local-user alice@example.com --armor --detach-sign --output inner.sig inner.txt
{
  printf 'Content-Type: multipart/signed; micalg=pgp-sha512;\r\n protocol="application/pgp-signature"; boundary="fixture-boundary"\r\n\r\n'
  printf -- '--fixture-boundary\r\n'
  cat inner.txt
  printf '\r\n--fixture-boundary\r\nContent-Type: application/pgp-signature; name="signature.asc"\r\n\r\n'
  sed 's/$/\r/' inner.sig
  printf -- '--fixture-boundary--\r\n'
} > signed.eml

# multipart/encrypted to alice and bob, signed by alice (RFC 3156 section 4).
encrypted() { # encrypted <out> <gpg options...>
  out=$1; shift
  gpg --armor "$@" --output inner.enc inner.txt
  {
    printf 'Content-Type: multipart/encrypted; protocol="application/pgp-encrypted";\r\n boundary="fixture-boundary"\r\n\r\n'
    printf -- '--fixture-boundary\r\nContent-Type: application/pgp-encrypted\r\n\r\nVersion: 1\r\n\r\n'
    printf -- '--fixture-boundary\r\nContent-Type: application/octet-stream; name="encrypted.asc"\r\n\r\n'
    sed 's/$/\r/' inner.enc
    printf -- '--fixture-boundary--\r\n'
  } > "$out"
}
encrypted encrypted.eml --encrypt --recipient alice@example.com --recipient bob@example.com
encrypted signed-encrypted.eml --sign --local-user alice@example.com --encrypt --recipient alice@example.com --recipient bob@example.com
encrypted encrypted-rsa.eml --encrypt --recipient bob@example.com
encrypted encrypted-ocb.eml --force-ocb --encrypt --recipient alice@example.com

# Inline PGP in a plain text body.
printf 'Hello Bob,\nthis is the plain text.\n' > body.txt
gpg --local-user alice@example.com --clearsign --output inline-clearsigned.asc body.txt
gpg --armor --encrypt --recipient alice@example.com --output inline-encrypted.asc body.txt
gpg --armor --sign --local-user alice@example.com --encrypt --recipient alice@example.com --output inline-signed-encrypted.asc body.txt

rm -f inner.sig inner.enc revoked.rev
