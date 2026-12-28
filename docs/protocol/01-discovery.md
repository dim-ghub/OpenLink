# Protocol 01: Discovery (mDNS)

How a Quest on December 2026 firmware finds the PC. Implemented by `openlink-proto::mdns` (codec),
`openlink-server::discovery` (responder) and `openlink-server::mdns_io` (sockets).

Addresses below are documentation examples (RFC 5737).

## Overview

The **PC** advertises; the headset browses. Headsets do not advertise themselves, so there is no
headset list for the PC to discover.

1. The headset sends PTR queries for `_metaal_sp_v1._tcp.local` to `224.0.0.251:5353`.
2. The PC answers with the PTR answer plus SRV, TXT, A and NSEC records. The TXT keys
   (`tt`, `etn`, `etv`, `ein`, `eiu`, `ovrservice_version`, `vpn_detected`) are listed in
   [08-disco.md](08-disco.md), step 1; the headset needs them.
3. The headset connects over TCP to the host and port named in the SRV record
   ([08-disco.md](08-disco.md), step 2).

Headsets on this firmware do not list PCs that only advertise the older `_oculusal_sp_v2` or
`_oculusal_sp` services.

Entries the headset remembers from earlier pairings may appear in its Link list even when no PC
is advertising them; selecting one then fails immediately.

## Response layout

One message per queried service, sent to `224.0.0.251:5353` from port 5353 with IP TTL 1.
Header counts: 1 question, 1 answer, 0 authority, 4 additional. Record class `0x0001` (cache-flush
bit clear). Records in this order:

| Section | Record | Name | Content | TTL (s) |
| --- | --- | --- | --- | --- |
| Question | PTR | `<service>` | echo of the query | |
| Answer | PTR | `<service>` | `<instance>.<service>` | 4500 |
| Additional | SRV | `<instance>.<service>` | priority 0, weight 0, port, target `<host>.local` | 120 |
| Additional | TXT | `<instance>.<service>` | the endpoint keys | 4500 |
| Additional | A | `<host>.local` | PC IPv4 address | 60 |
| Additional | NSEC | `<host>.local` | next `<host>.local`, type bitmap AAAA | 60 |

The official software uses the PC's display name for the instance and its host name for the
target. OpenLink always uses the instance `OpenLink` and the host `openlink.local`, so the
machine's name is never broadcast.

## Ports

The official software listens on a different port per session and advertises it in the SRV
record. Nothing should assume a fixed port. OpenLink:

1. binds the listener to port 0 (unless `--port` is given) and reads back the port it got;
2. starts the responder afterwards and advertises that port;
3. sends an unsolicited announcement on start;
4. sends a goodbye (all TTLs 0) on shutdown or port change, so headsets drop a stale port.

## Socket setup

Other services (Avahi, systemd-resolved, browsers, Steam) often already hold UDP port 5353, so the
responder must share it:

- bind `0.0.0.0:5353` with `SO_REUSEADDR` (and `SO_REUSEPORT` where needed);
- join `224.0.0.251` on the chosen interface address (`IP_ADD_MEMBERSHIP`);
- set `IP_MULTICAST_IF` to that address, `IP_MULTICAST_TTL` to 1 and multicast loopback off.

Binding to a specific interface address instead of `0.0.0.0` does not receive multicast on every
platform. With loopback off, a query sent from the same machine never reaches the responder, so
testing needs a second device on the LAN.
