// Makes testdata/ticket_edge_vectors.json from the shared vectors' own signing seed: tickets that a strict parser must refuse and a lenient one
// would take. The Rust crates (mestra-ticket) and the Kotlin port read the same file; "expect" is the kind the Rust code answers.
//   node mestra-ticket/testdata/make-edge-vectors.mjs > mestra-ticket/testdata/ticket_edge_vectors.json
import { createPrivateKey, sign } from 'node:crypto';
import { readFileSync } from 'node:fs';
const v = JSON.parse(readFileSync(new URL('./ticket_vectors.json', import.meta.url), 'utf8'));
const key = createPrivateKey({ key: Buffer.concat([Buffer.from('302e020100300506032b657004220420', 'hex'), Buffer.from(v.seed_hex, 'hex')]), format: 'der', type: 'pkcs8' });
const good = v.valid[0];
const raw = Buffer.from(good.ticket, 'base64url');
const out = [];
// 1. The same bytes in a second text: the last character carries 2 spare bits; set them.
const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_';
const last = alphabet.indexOf(good.ticket.at(-1));
const alt = alphabet[(last & ~3) | ((last & 3) ^ 1)];
out.push({ name: 'spare bits set in the last character', ticket: good.ticket.slice(0, -1) + alt, now: good.not_before + 1, skew: 0, stage: 'verify', expect: 'malformed' });
// 2. Non-canonical S: S + L.
const L = (1n << 252n) + 27742317777372353535851937790883648493n;
const sig = raw.subarray(82);
const s = BigInt('0x' + Buffer.from(sig.subarray(32)).reverse().toString('hex'));
const s2 = s + L; const s2b = Buffer.from(s2.toString(16).padStart(64, '0'), 'hex').reverse();
out.push({ name: 'S plus the group order', ticket: Buffer.concat([raw.subarray(0, 82), sig.subarray(0, 32), s2b]).toString('base64url'), now: good.not_before + 1, skew: 0, stage: 'verify', expect: 'signature' });
// 3. A lifetime that overflows a 64-bit subtraction: not_before = i64::MIN, expires = i64::MAX, signed with the real seed.
const p = Buffer.from(raw.subarray(0, 82)); p.writeBigInt64BE(-(1n << 63n), 50); p.writeBigInt64BE((1n << 63n) - 1n, 58);
const sg = sign(null, Buffer.concat([Buffer.from('mestra-remote-ticket-v1\0'), p]), key);
out.push({ name: 'lifetime that overflows a subtraction', ticket: Buffer.concat([p, sg]).toString('base64url'), now: good.not_before + 1, skew: 0, stage: 'admit', screen_id: good.screen_id, expect: 'too_long' });
console.log(JSON.stringify({ spec: 'Tickets a lenient port takes and the Rust crate refuses. Signed with the seed of ticket_vectors.json. stage verify: verify_at; admit: Verifier::admit (screen_id is the verifier\'s).', public_key_hex: v.public_key_hex, vectors: out }, null, 1));
