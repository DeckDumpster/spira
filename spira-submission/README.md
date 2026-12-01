# spira-submission

`spira-submission` lets the operator answer harness mail from an ordinary mail client. The harness keeps its
mail in local maildirs (see [`mail`](../mail/README.md)); a client can read those directly, but sending a
reply needs something that accepts SMTP. This crate is a small SMTP submission listener that accepts mail
from one authenticated user, for local mailboxes only, and hands each message to the `mail` crate's
`sendmail` path. It also provisions what the listener needs: a TLS certificate, a password file and a
firewall rule. In a running system the protocol code is used in-process by the runtime's `submission`
source, and provisioning by a runtime task; the crate's own program offers the same functions by hand.

## Interface

**Program `spira-submission`.**

| Verb | Purpose |
|---|---|
| `serve` (default) | listen and accept mail; parks forever when not configured |
| `health` | connect and expect the greeting; exits 0 when not configured |
| `provision` | obtain or renew the certificate, set empty config values, write the password file, open the firewall |
| `status` | print `key=value` lines describing the listener (read by `doctor`) |
| `check-config` | verify the config keys resolve |

An unknown verb exits 2.

**Library.**

| Entry point | Purpose |
|---|---|
| `smtp::Session` | the protocol as a pure state machine: `start`, `feed`, `verified`, `accepted`, each returning `Step`s (`Send`, `Verify`, `Accept`, `Attempt`, `Close`) |
| `smtp::{Policy, Envelope, Sink, serve_session, attempt_line, refusal_reason}` | policy values, the accepted message, and the trait a host implements to deliver and log |
| `Config::{from_spira, from_spira_fresh, from_values}`, `serve`, `session`, `health` | the blocking listener the program uses |
| `credential::Credential` | the password file: plain text or a `$6$` SHA-512 crypt hash |
| `provision::{Plan, Host, RealHost, provision, status, renew_due, defaults, …}` | provisioning against a `Host` trait |

**Config keys.** `SPIRA_SUBMISSION_ADDR` (empty means not configured; must be a literal address, never a
wildcard), `SPIRA_SUBMISSION_PORT` (1025 to 65535), `SPIRA_SUBMISSION_CERT`, `SPIRA_SUBMISSION_KEY`,
`SPIRA_SUBMISSION_PASSWORD_FILE`, `SPIRA_SUBMISSION_USER`, `SPIRA_SUBMISSION_FROM`,
`SPIRA_SUBMISSION_RCPT_DOMAIN`, and for provisioning `SPIRA_SUBMISSION_USERS_FILE`.

## State it owns

Under `.config/spira/submission` in the service user's home: `cert.pem`, `key.pem` (mode 0600) and
`password` (mode 0600, one line). Provisioning also writes the `spira.submission_*` values into the
configuration layer through `spira-config set`. The listener keeps nothing between connections.

## How it works

**The listener.** TLS starts with the connection (implicit TLS); there is no plaintext phase and `STARTTLS`
is answered `502`. The certificate, key and password file are read for each connection, so a renewed
certificate or changed password takes effect without a restart. Every read and write is bounded by a
five-second timeout.

**The protocol.** `Session` takes bytes in and returns steps, and performs no input or output itself. That
is what lets the runtime drive it on its own event loop and the program drive it on blocking sockets with
the same rules:

| Rule | Reply when broken |
|---|---|
| `MAIL`, `RCPT` and `DATA` require authentication (`AUTH PLAIN` or `AUTH LOGIN`) | `530` |
| three failed authentications | `421`, connection closed |
| `MAIL FROM` must equal the configured sender | `550` |
| each recipient's domain must equal `SPIRA_SUBMISSION_RCPT_DOMAIN`, with a plain local part | `550` relay denied |
| at most 20 recipients | `452` |
| message at most 10 MiB; command line at most 4096 bytes; data line at most 256 KiB | `552` or `500` |

`EHLO` advertises `AUTH PLAIN LOGIN`, `SIZE` and `8BITMIME`. An accepted message is handed to the `Sink`.
The program's sink runs `mail sendmail`; the runtime's sink calls the `mail` library directly, skips a
message whose id is already in a mailbox (a client retrying), and answers `250 2.0.0 queued` only after the
acceptance is recorded in its journal. A failed delivery answers `451 4.3.0 local delivery failed`, which a
client retries.

Every attempt writes one audit line, `ts=… peer=… user=… from=… <outcome>`.

**Provisioning.** `provision` is written against the `Host` trait (run a command, read the clock) so tests
can supply a fake. On the real host it:

1. Reads the machine's private-network address and DNS name. Without one there is nothing to provision.
2. Requests a certificate for that name when none exists or fewer than 30 days remain.
3. Once a certificate exists, sets each still-empty value: certificate and key paths, password file, sender
   address, listen address. An operator's own values are never overwritten.
4. Derives the password file from `SPIRA_SUBMISSION_USERS_FILE` when that is configured and the two differ.
5. Finds the interface that owns the address and opens the port on it in the firewall if it is closed.

Nothing is restarted: the listener picks up files on its next connection and a first configuration on its
next config read. `status` reports `configured`, `tailnet`, `listening`, `addr`, `iface`, `firewall`,
`cert_days` and `password`, and `operator=missing` when the user may not request certificates.

## How it fails

| Trigger | What is seen | What clears it |
|---|---|---|
| address empty | `serve` parks, `health` exits 0, `status` prints `configured=0` | run `provision`, or set the keys |
| address is a wildcard or not an address | refused at start; the listener never binds | a literal address |
| certificate or key unreadable | the connection fails its handshake; logged | provision again |
| password file readable by others | authentication fails for every client | mode 0600 |
| wrong sender or foreign recipient | `550` to the client and an audit line | use the configured sender; local recipients only |
| local delivery failed | `451` to the client, which retries | fix the mailbox |
| user may not request certificates | `provision` notes the one command to run as root | grant the operator role once |
| firewall cannot be read or changed | `provision` reports the exact command to run as root | run it |

## How it is tested

Unit tests drive `Session` with byte strings and check `Credential` parsing and verification.
`tests/provision.rs` runs `provision` and `status` against a fake `Host` with fixture certificates.
`tests/submission.rs` checks that an unconfigured or wildcard address never listens. A real mail client and
a real certificate authority are not exercised here.
