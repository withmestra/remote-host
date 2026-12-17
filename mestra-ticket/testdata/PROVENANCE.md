# ticket_vectors.json

Copied unchanged from the Mestra server, whose Go code makes and checks the same tickets. The seed in it is a counting pattern
(00 01 02 ...), for tests only. Do not edit here: re-copy when the Go vectors change.

## ticket_v2_vectors.json (16 Dec 2026)

Made by `gen_v2_vectors.py` (Python `cryptography`, `uv run mestra-ticket/testdata/gen_v2_vectors.py > ticket_v2_vectors.json`) from the
layout in `docs/ticket-v2-wire-format.md`, independently of the Rust code; `tests_v2.rs` checks the Rust verifier and signer against
them. The server's own test must reproduce these three tickets too.

## ticket_edge_vectors.json (17 Dec 2026)

Made by `make-edge-vectors.mjs` (Node, from the seed in `ticket_vectors.json`) for the Android port's review: three tickets that a lenient
parser takes and a strict one refuses (the same bytes as a second base64 text, a signature with S plus the group order, and a lifetime that
overflows a subtraction). `tests_v2.rs` (`edge_vectors`) checks that this crate answers `Malformed`, `Signature` and `TooLong`.
