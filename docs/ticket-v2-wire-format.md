# Mestra Remote ticket, version 2 (wire format for the Go broker)

Version 1 (`internal/remote/ticket.go`) stays valid and unchanged; the host verifies both. Version 2 adds one byte, `flags`, so a
ticket can switch on clipboard, file transfer and the on-screen notice. The broker may keep issuing v1 until it needs a flag.

## Layout

```
ticket    = base64url-nopad( payload || signature )     RawURLEncoding, Go: base64.RawURLEncoding.Strict()
payload   = 83 bytes
signature = 64 bytes, Ed25519 (RFC 8032, pure, deterministic) over  "mestra-remote-ticket-v2" 0x00  ||  payload
```

| Offset | Bytes | Field |
| --- | --- | --- |
| 0 | 1 | version = 2 |
| 1 | 16 | session id (UUID bytes) |
| 17 | 16 | screen id (UUID bytes) |
| 33 | 16 | organisation id (UUID bytes) |
| 49 | 1 | perms: 1 view, 2 control, 4 shell (any other bit is invalid; 0 is invalid) |
| 50 | 8 | not_before, big-endian int64 Unix seconds |
| 58 | 8 | expires, big-endian int64 Unix seconds |
| 66 | 16 | nonce (random, single use) |
| 82 | 1 | **flags** |

Total: 83 + 64 = 147 bytes = **196 characters** (v1: 82 + 64 = 146 bytes = 195 characters).

## Flags

| Bit | Value | Meaning |
| --- | --- | --- |
| 0 | 1 | CLIPBOARD: clipboard text in the desktop session |
| 1 | 2 | FILE: file transfer connections and file clipboard |
| 2 | 4 | NOTICE: show the "being viewed" notice on the screen for this session |
| 3-7 | | reserved, must be 0 |

Rules the host enforces (the broker should never issue a ticket that breaks them; the host refuses it as malformed):
- CLIPBOARD and FILE require the control perm (bit 2 of perms). NOTICE may go with any perm.
- Reserved bits set: refused. v1 tickets have no flags (all off).
- Everything else the host serves stays off whatever the flags say: audio, camera, restart, recording, block input, privacy mode, port forward, RustDesk terminal.
- NOTICE adds to the screen's own signed config: a screen whose config says `notice=off` shows the notice when the ticket asks; `always` and `notice-only` show it regardless.
- Lifetime (`expires - not_before`) at most 3600 seconds, as in v1; the broker issues 5 minutes.
- Version and length must agree: a 146-byte decode must carry version 1 and the v1 domain; a 147-byte decode version 2 and the v2 domain.
  The signature is checked first (as in Go v1), then the version byte, shape and flags.

## Go sketch (do not copy blindly; names follow ticket.go)

```go
const domainV2 = "mestra-remote-ticket-v2\x00"
payload := make([]byte, 83)
payload[0] = 2
copy(payload[1:], session[:]); copy(payload[17:], screen[:]); copy(payload[33:], org[:])
payload[49] = byte(perms)
binary.BigEndian.PutUint64(payload[50:], uint64(notBefore.Unix()))
binary.BigEndian.PutUint64(payload[58:], uint64(expires.Unix()))
copy(payload[66:], nonce[:])
payload[82] = byte(flags)
sig := ed25519.Sign(priv, append([]byte(domainV2), payload...))
ticket := base64.RawURLEncoding.EncodeToString(append(payload, sig...))   // 196 characters
```

## Golden vectors

`mestra-ticket/testdata/ticket_v2_vectors.json`: made by an independent Python implementation, checked by `tests_v2.rs`. Key: seed
`07` x32, public key `ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c`; session `11` x16, screen `22` x16,
organisation `33` x16, not_before 1800000000, expires 1800000300. Three tickets: `view_notice` (perms 1, flags 4),
`control_clipboard_file` (3, 3), `control_all` (3, 7). The Go test should decode each and sign the same payload to the same text.

## Viewer side

`LoginRequest.password` carries the ticket text as before; v2 is 196 bytes. The host accepts 195 or 196 bytes and nothing else
(a 32-byte stock hash and the empty password are refused before the ticket is read).
