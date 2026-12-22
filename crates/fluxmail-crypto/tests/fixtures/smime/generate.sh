#!/bin/sh
# Regenerates the S/MIME fixtures in this directory. Needs OpenSSL 3.2 or
# newer (AES-GCM AuthEnvelopedData). Run it inside this directory; the tests
# read the files and never run OpenSSL. The CA key is thrown away on purpose.
set -eu
PASS="correct horse"

cat > ext-ca.cnf <<'CNF'
[v3_ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
CNF

openssl req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.pem -days 36500 \
  -subj "/O=FluxMail Test/CN=FluxMail Test CA" -config ext-ca.cnf -extensions v3_ca

# user <name> <address> <common name> <usage> <openssl req key options...>
user() {
  name=$1; email=$2; cn=$3; usage=$4; shift 4
  cat > "ext-$name.cnf" <<CNF
[v3_user]
basicConstraints = CA:FALSE
keyUsage = critical,$usage
extendedKeyUsage = emailProtection
subjectAltName = email:$email
subjectKeyIdentifier = hash
CNF
  openssl req -new "$@" -nodes -keyout "$name.key.tmp" -out "$name.csr" \
    -subj "/CN=$cn/emailAddress=$email" -config ext-ca.cnf
  openssl pkcs8 -topk8 -nocrypt -in "$name.key.tmp" -out "$name.key"
  openssl x509 -req -in "$name.csr" -CA ca.pem -CAkey ca.key -CAcreateserial -out "$name.pem" \
    -sha256 -extfile "ext-$name.cnf" -extensions v3_user ${VALIDITY:--days 36500}
}
user alice alice@example.com "Alice Example" digitalSignature,keyEncipherment -newkey rsa:2048
user bob bob@example.com "Bob Example" digitalSignature,keyEncipherment -newkey rsa:2048
user carol carol@example.com "Carol Example" digitalSignature,keyAgreement -newkey ec -pkeyopt ec_paramgen_curve:P-256
user dave dave@example.com "Dave Example" digitalSignature,keyAgreement -newkey ec -pkeyopt ec_paramgen_curve:P-384
# grace (P-256) and frank (RSA) may only sign; eve's certificate was valid for January 2020.
user grace grace@example.com "Grace Example" digitalSignature -newkey ec -pkeyopt ec_paramgen_curve:P-256
user frank frank@example.com "Frank Example" digitalSignature -newkey rsa:2048
VALIDITY="-not_before 20200101000000Z -not_after 20200201000000Z" \
  user eve eve@example.com "Eve Example" digitalSignature,keyEncipherment -newkey rsa:2048
# Ed25519 (RFC 8419) and P-521 certificates, which are read, and a
# brainpoolP256r1 one, which is not: it shows how an unsupported algorithm is
# reported.
user henry henry@example.com "Henry Example" digitalSignature -newkey ed25519
user ivy ivy@example.com "Ivy Example" digitalSignature,keyAgreement -newkey ec -pkeyopt ec_paramgen_curve:P-521
user jules jules@example.com "Jules Example" digitalSignature -newkey ec -pkeyopt ec_paramgen_curve:brainpoolP256r1

# Other encodings and containers of the same material.
openssl rsa -in alice.key -traditional -out alice.key.pkcs1.pem
openssl ec -in carol.key -out carol.key.sec1.pem
openssl pkcs8 -topk8 -in alice.key -out alice.key.enc.pem -passout "pass:$PASS"
openssl x509 -in alice.pem -outform DER -out alice.der
openssl pkcs12 -export -inkey alice.key -in alice.pem -certfile ca.pem -out alice.p12 \
  -passout "pass:$PASS" -name alice
openssl pkcs12 -export -inkey carol.key -in carol.pem -out carol.p12 -passout "pass:$PASS" -name carol
cat alice.pem alice.key ca.pem > alice.bundle.pem

# The MIME entity every message below protects.
printf 'Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\nHello Bob,\r\nthis is the plain text.\r\n' > inner.txt

sign() { # sign <signer> <out> [extra options]
  s=$1; o=$2; shift 2
  openssl cms -sign -noindef -in inner.txt -signer "$s.pem" -inkey "$s.key" -crlfeol "$@" -out "$o"
}
sign alice signed-detached.eml -md sha256 -certfile ca.pem
sign alice signed-opaque.eml -md sha256 -nodetach -certfile ca.pem
sign alice signed-nocerts.eml -md sha256 -nocerts
sign alice signed-sha1.eml -md sha1
sign carol signed-p256.eml -md sha256
sign dave signed-p384.eml -md sha384
sign ivy signed-p521.eml -md sha512
sign henry signed-ed25519.eml
sign jules signed-brainpool.eml -md sha256
sign alice signed-pss.eml -md sha256 -keyopt rsa_padding_mode:pss
sign alice signed-pss-mgf.eml -md sha256 -keyopt rsa_padding_mode:pss -keyopt rsa_mgf1_md:sha512

openssl cms -encrypt -noindef -in inner.txt -aes-256-cbc -crlfeol -out enveloped-cbc256.eml alice.pem bob.pem
openssl cms -encrypt -noindef -in inner.txt -aes-128-cbc -crlfeol -out enveloped-cbc128.eml alice.pem
openssl cms -encrypt -noindef -in inner.txt -aes-256-cbc -crlfeol -recip alice.pem \
  -keyopt rsa_padding_mode:oaep -out enveloped-oaep.eml
openssl cms -encrypt -noindef -in inner.txt -aes-256-gcm -crlfeol -out enveloped-gcm256.eml alice.pem
openssl cms -encrypt -noindef -in inner.txt -aes-128-gcm -crlfeol -out enveloped-gcm128.eml alice.pem

# ECDH to a P-521 certificate: OpenSSL's default KDF and SHA-512.
openssl cms -encrypt -noindef -in inner.txt -aes-256-cbc -crlfeol -out enveloped-ec-p521.eml ivy.pem
openssl cms -encrypt -noindef -in inner.txt -aes-256-cbc -crlfeol -recip ivy.pem \
  -keyopt ecdh_kdf_md:sha512 -out enveloped-ec-sha512kdf.eml

# ECDH key agreement (RFC 5753) to the EC certificates: P-256 and P-384, the
# default KDF and an explicit one, AES-GCM content encryption, and a message
# for an RSA and two EC recipients at once.
openssl cms -encrypt -noindef -in inner.txt -aes-256-cbc -crlfeol -out enveloped-ec-p256.eml carol.pem
openssl cms -encrypt -noindef -in inner.txt -aes-256-cbc -crlfeol -out enveloped-ec-p384.eml dave.pem
openssl cms -encrypt -noindef -in inner.txt -aes-256-cbc -crlfeol -recip carol.pem \
  -keyopt ecdh_kdf_md:sha256 -out enveloped-ec-sha256kdf.eml
openssl cms -encrypt -noindef -in inner.txt -aes-256-cbc -crlfeol -recip dave.pem \
  -keyopt ecdh_kdf_md:sha384 -out enveloped-ec-sha384kdf.eml
openssl cms -encrypt -noindef -in inner.txt -aes-256-gcm -crlfeol -out enveloped-ec-gcm.eml carol.pem
openssl cms -encrypt -noindef -in inner.txt -aes-256-cbc -crlfeol -keyid -out enveloped-ec-keyid.eml carol.pem
openssl cms -encrypt -noindef -in inner.txt -aes-256-cbc -crlfeol -recip carol.pem \
  -keyopt ecdh_cofactor_mode:1 -out enveloped-ec-cofactor.eml
openssl cms -encrypt -noindef -in inner.txt -aes-256-cbc -crlfeol -out enveloped-mixed.eml alice.pem carol.pem dave.pem

# The same with -stream: BER with indefinite lengths and the content in a
# constructed OCTET STRING. OpenSSL never writes a detached one that way.
openssl cms -sign -stream -in inner.txt -signer alice.pem -inkey alice.key -crlfeol -md sha256 \
  -certfile ca.pem -nodetach -out signed-opaque-ber.eml
openssl cms -encrypt -stream -in inner.txt -aes-256-cbc -crlfeol -out enveloped-cbc256-ber.eml alice.pem
openssl cms -encrypt -stream -in inner.txt -aes-256-gcm -crlfeol -out enveloped-gcm256-ber.eml alice.pem

# Signed first, then enveloped: the signed entity is the envelope's content.
sign alice signed-inner.tmp -md sha256 -certfile ca.pem
openssl cms -encrypt -noindef -in signed-inner.tmp -aes-256-cbc -crlfeol -out signed-enveloped.eml alice.pem bob.pem

rm -f ./*.tmp ./*.csr ./*.srl ext-*.cnf ca.key
