# Protocol 06: Pairing and certificates

What the headset checks during pairing, and the certificate the PC presents. The transport is
described in [03-split-tls.md](03-split-tls.md) and the messages in
[04-control-messages.md](04-control-messages.md). Derived from the headset's Air Link daemon
(`libxrspdhelper.so`, BoringSSL linked statically) and the official PC software's behaviour.

## TLS accepts any server certificate

The headset's TLS context is TLS 1.2 only, with the cipher list `AES256-GCM-SHA384` and
`SSL_VERIFY_PEER` set, but its verify callback logs `preverify_ok` and always returns 1. There is
no chain check, hostname check or pin at the TLS layer. The official PC software's certificate is
self-signed and regenerated, so it could not be pinned anyway.

## Fingerprints and trust on first use

Identity is checked after the handshake, in the pairing messages:

- A certificate fingerprint is the SHA-256 of the certificate's DER.
- Each side learns the other's fingerprint from the TLS session and compares it with the one it
  has stored. On first pairing the headset has none stored, so it accepts and records the PC's
  fingerprint (trust on first use). A later connection with a different PC certificate fails with
  `Certificate fingerprints do not match`.
- The PC does the same with the headset's certificate. OpenLink stores it in the trust record and
  refuses a changed certificate in `openlink run` (re-pair after `openlink forget`).

The PC must therefore keep the same key and certificate across restarts. OpenLink keeps its
server key in the per-user secret store and regenerates the certificate from it.

## Message flow

Handshake messages (`arvr::xrsp::proto::handshake`):

1. headset → PC: `Invite`, carrying a random pairing value;
2. PC → headset: `InviteOk`;
3. headset → PC: `InviteAck`;
4. `CodeGeneration` / `CodeGenerationAck`: both sides derive the six-digit confirmation code
   ([04-control-messages.md](04-control-messages.md) §6.2) and show it;
5. PC → headset: `Pairing`, sent only after the user has confirmed the code on the PC. Sending it
   earlier makes the headset offer its own confirm button before the codes have been compared;
6. headset → PC: `PairingAck`; the session is connected;
7. `Bye` ends a session; `InviteError` rejects one.

The headset's states are named `InviteSent`, `InviteOkSent`, `InviteAckSent`,
`CodeGenerationSent`, `CodeGenerationAckSent`, `PairingSent`, `Connected` and `Disconnected`.

## Server certificate

The official PC certificate, which OpenLink reproduces:

- X.509 **version 1**, no extensions (no SAN);
- serial 1;
- subject and issuer `CN=localhost` (self-signed);
- `sha256WithRSAEncryption`, RSA-2048;
- validity one year from generation.

General X.509 builders emit version 3 with extensions, so `openlink-tls::cert` assembles the DER by
hand. The headset would accept other shapes at the TLS layer; matching the official one avoids
depending on that.
