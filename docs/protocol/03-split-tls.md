# Protocol 08: Split-socket TLS for pairing

The pairing channel is a TLS 1.2 session carried over **two** TCP connections, one per direction.
Implemented by `openlink-tls` (a sans-IO server), `openlink-server::correlator` (socket roles)
and `openlink-server::listener`.

## The two sockets

The headset opens two connections to the advertised port ([01-discovery.md](01-discovery.md)),
back to back:

- the **client socket**, on which the headset sends its whole side of the handshake and then its
  application data; the PC writes nothing on it except keepalives;
- the **server socket**, on which the headset sends nothing; the PC writes its whole side of the
  handshake and its application data there.

The socket whose first byte is `0x16` (a TLS handshake record) is the client socket; the one that
stays silent is the server socket. Any other first byte closes that connection.

The PC also sends single `0x00` bytes on both sockets from time to time. Receivers must tolerate
them.

## Handshake order

| Step | Socket | Direction | Content |
| --- | --- | --- | --- |
| 1 | client | headset → PC | ClientHello (record version `0x0301`) |
| 2 | server | PC → headset | ServerHello, Certificate, CertificateRequest, ServerHelloDone |
| 3 | client | headset → PC | Certificate, ClientKeyExchange, CertificateVerify, ChangeCipherSpec, Finished |
| 4 | server | PC → headset | NewSessionTicket, ChangeCipherSpec, Finished |
| 5 | both | | Application data: the pairing messages ([04-control-messages.md](04-control-messages.md)) |

The headset often coalesces step 3 into one TCP segment and several handshake messages into one
record, so the reader must keep leftover bytes between reads.

A standard TLS server cannot do this: it expects the ClientHello on the connection it answers.
Waiting for one on the server socket stalls until the headset gives up after about 10 seconds
and resets both connections.

## Parameters

- **Version:** TLS 1.2 only.
- **Suite:** `TLS_RSA_WITH_AES_256_GCM_SHA384` (`0x009d`), static RSA key exchange. The ClientHello
  offers only `0x009d` and the renegotiation SCSV `0x00ff`, with no SNI or ALPN. (rustls does not
  implement static RSA suites.)
- **ServerHello extensions:** `renegotiation_info` (`0xff01`, empty; required by RFC 5746 because
  the client sends the SCSV, and BoringSSL aborts without an alert if it is missing),
  `session_ticket` (`0x0023`, empty) and `extended_master_secret` (`0x0017`, empty).
- **Extended master secret** is used:
  `master = PRF(premaster, "extended master secret", Hash(handshake messages up to ClientKeyExchange))`.
  OpenLink refuses handshakes without it.
- **Key block:** `PRF(master, "key expansion", server_random || client_random)`; AES-256-GCM with a
  4-byte implicit salt and an 8-byte explicit nonce per record. The record type in the
  additional data is the record's actual content type.
- **Finished:** `PRF(master, "client finished" | "server finished", SHA-384(handshake messages), 12)`.
  The NewSessionTicket is part of the transcript for the server Finished.
- **CertificateRequest:** certificate types `rsa_sign`, `dss_sign`, `ecdsa_sign`.
- **Certificate message:** `uint24` lengths for both the list and each certificate.
- **Client certificate:** self-signed, subject `CN=Oculus Air Link`. It is not chain-validated
  (trust is on first use, [02-pairing.md](02-pairing.md)), but its CertificateVerify
  signature must check out.
- **Server certificate:** see [02-pairing.md](02-pairing.md).

Session tickets are sent because the official software sends one; resumption is not supported.

## Testing without a headset

`crates/openlink-server/tests/split_relay.rs` runs a real OpenSSL client through a relay that
splits its single connection into the two sockets, and `crates/openlink-tls/tests/openssl_interop.rs`
checks the TLS server against `openssl s_client`.
