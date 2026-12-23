// SPDX-License-Identifier: AGPL-3.0-only
// The host against the real thing, on one machine with no Wayland: the real RustDesk relay servers (hbbs and hbbr), the host built
// with `--features lab` on a fake screen, and the viewer's own handshake code (the viewer repository, read only) as the client.
//
//   MESTRA_VIEWER_DIR=/dir/of/the/viewer/repository MESTRA_RELAY_BINS=/dir/with/hbbs-v2-and-hbbr-v2 \
//   MESTRA_HOST_BIN=target/debug/mestra-remote node tests/e2e/run.mjs
//
// Every wait is for an event (a frame, a close), never for a time to pass.
import { spawn, spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, existsSync, copyFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import net from 'node:net';
import assert from 'node:assert/strict';

const env = (k) => process.env[k] ?? (() => { throw new Error(`set ${k}`); })();
// MESTRA_E2E_EXTERNAL=1: the relay, the host (under systemd, on a cage) and its folder are already running, as on a Linux screen; the run only plays the
// viewer and the Player. It needs MESTRA_RELAY_PORT (the id server's WebSocket port; the relay's is the next), MESTRA_SERVER_KEY, MESTRA_STATE_DIR,
// MESTRA_CTL_SOCK and MESTRA_SCREEN_SIZE (WxH of the real screen). The checks that read the fake screen's input log are not run.
// MESTRA_E2E_PRINT_CONFIG=1 (with MESTRA_SERVER_KEY and MESTRA_RELAY) prints the signed host.conf and the key to give the host as --lab-key, and stops.
const external = process.env.MESTRA_E2E_EXTERNAL === '1' || process.env.MESTRA_E2E_PRINT_CONFIG === '1';
const viewerDir = resolve(env('MESTRA_VIEWER_DIR'));
const hostBin = external ? '' : resolve(env('MESTRA_HOST_BIN'));
const relayBins = external ? '' : resolve(env('MESTRA_RELAY_BINS'));
const req = createRequire(join(viewerDir, 'package.json'));
const nacl = req('tweetnacl');
// Node before 22 has no WebSocket of its own: the viewer's `ws` package stands in.
if (typeof WebSocket === 'undefined') globalThis.WebSocket = req('ws');
const { build } = req('esbuild');

// With MESTRA_E2E_VP9=1 the host is built with `--features gst` and makes real VP9, which is decoded again here with GStreamer (gst-launch-1.0).
const realVp9 = process.env.MESTRA_E2E_VP9 === '1';
// MESTRA_E2E_RATE=1920x1080 runs one measurement instead of the checks: pictures a second and the host's CPU over a stretch of real VP9.
const rate = process.env.MESTRA_E2E_RATE;
const size = rate ?? process.env.MESTRA_SCREEN_SIZE ?? '640x360';
const [SW, SH] = size.split('x').map(Number);
const work = mkdtempSync(join(tmpdir(), 'mestra-e2e-'));
const pids = [];
const b64url = (b) => Buffer.from(b).toString('base64url');
const uuidBytes = (u) => Uint8Array.from(Buffer.from(u.replace(/-/g, ''), 'hex'));
const SCREEN = 'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee';

// ---- the viewer's code, bundled as it is ----
const bundle = join(work, 'viewer.mjs');
writeFileSync(join(work, 'entry.ts'), `
export { handshake } from ${JSON.stringify(join(viewerDir, 'src/handshake.ts'))};
export { detectCodecs } from ${JSON.stringify(join(viewerDir, 'src/codecs.ts'))};
export { hbb } from ${JSON.stringify(join(viewerDir, 'src/proto.js'))};
export { encodeMessage, decodeMessage } from ${JSON.stringify(join(viewerDir, 'src/framing.ts'))};
export { mouseMessage, keyMessage } from ${JSON.stringify(join(viewerDir, 'src/input.ts'))};
export { parseTicketInfo } from ${JSON.stringify(join(viewerDir, 'src/ticket.ts'))};
`);
await build({
  entryPoints: [join(work, 'entry.ts')], outfile: bundle, bundle: true, platform: 'node', format: 'esm', logLevel: 'warning',
  alias: { '@protobufjs/inquire': join(viewerDir, 'scripts/inquire-stub.js') },
  banner: { js: "import{createRequire}from'node:module';const require=createRequire(import.meta.url);" },
  nodePaths: [join(viewerDir, 'node_modules')],
});
const V = await import(bundle);

// ---- keys, config and tickets ----
const ticketKey = nacl.sign.keyPair.fromSeed(new Uint8Array(32).map((_, i) => 100 + i));
function makeTicket(t = {}) {
  const now = Math.floor(Date.now() / 1000);
  const p = new Uint8Array(83); const dv = new DataView(p.buffer);
  p[0] = 2;
  p.set(uuidBytes(t.session ?? crypto.randomUUID()), 1);
  p.set(uuidBytes(t.screen ?? SCREEN), 17);
  p.set(uuidBytes('01234567-89ab-4cde-8f01-23456789abcd'), 33);
  p[49] = t.perms ?? 3;
  dv.setBigInt64(50, BigInt(t.notBefore ?? now - 5)); dv.setBigInt64(58, BigInt(t.expires ?? now + 240));
  p.set(crypto.getRandomValues(new Uint8Array(16)), 66);
  p[82] = t.flags ?? 4; // the notice
  const domain = new TextEncoder().encode('mestra-remote-ticket-v2\0');
  const msg = new Uint8Array(domain.length + p.length); msg.set(domain); msg.set(p, domain.length);
  const sig = nacl.sign.detached(msg, (t.signer ?? ticketKey).secretKey);
  const out = new Uint8Array(p.length + 64); out.set(p); out.set(sig, p.length);
  return b64url(out);
}
function signedConfig(relayKey, relay) {
  const body = ['mestra-remote-config 1', 'serial=1', `screen_id=${SCREEN}`, `relay=${relay}`, `relay_key=${relayKey}`, 'notice=always', 'max_session_secs=600'].join('\n') + '\n';
  const domain = new TextEncoder().encode('mestra-remote-config-v1\0');
  const bytes = new TextEncoder().encode(body);
  const msg = new Uint8Array(domain.length + bytes.length); msg.set(domain); msg.set(bytes, domain.length);
  return body + `sig=${b64url(nacl.sign.detached(msg, ticketKey.secretKey))}\n`;
}

if (process.env.MESTRA_E2E_PRINT_CONFIG === '1') {
  console.log(JSON.stringify({ config: signedConfig(env('MESTRA_SERVER_KEY'), env('MESTRA_RELAY')), labKey: b64url(ticketKey.publicKey) }));
  process.exit(0);
}

// ---- processes ----
function start(cmd, args, opts) {
  const p = spawn(cmd, args, { stdio: ['ignore', 'pipe', 'pipe'], ...opts });
  pids.push(p.pid);
  let log = ''; p.stdout.on('data', (d) => (log += d)); p.stderr.on('data', (d) => (log += d));
  p.log = () => log;
  return p;
}
const stopAll = () => { for (const p of pids) { try { process.kill(p); } catch { /* gone */ } } };
process.on('exit', stopAll);
const waitFor = async (what, f, ms = 20000) => { const end = Date.now() + ms; for (;;) { const v = await f(); if (v) return v; if (Date.now() > end) throw new Error(`gave up waiting for ${what}`); await new Promise((r) => setTimeout(r, 50)); } };
const portOpen = (port) => new Promise((ok) => { const s = net.connect(port, '127.0.0.1'); s.on('connect', () => { s.destroy(); ok(true); }); s.on('error', () => ok(false)); });

let P, serverKey, state, sock, inputLog, hbbs, hbbr, host;
if (external) {
  P = Number(env('MESTRA_RELAY_PORT')) - 2;
  serverKey = env('MESTRA_SERVER_KEY');
  state = env('MESTRA_STATE_DIR');
  sock = env('MESTRA_CTL_SOCK');
} else {
  const relayDir = join(work, 'relay'); mkdirSync(relayDir);
  P = 31116 + (process.pid % 200) * 10; // a free-enough port block for each run
  hbbs = start(join(relayBins, 'hbbs-v2'), ['-p', String(P), '-r', `127.0.0.1:${P + 1}`], { cwd: relayDir });
  hbbr = start(join(relayBins, 'hbbr-v2'), ['-p', String(P + 1)], { cwd: relayDir });
  await waitFor('the relay servers', async () => (await portOpen(P + 2)) && (await portOpen(P + 3)) && existsSync(join(relayDir, 'id_ed25519.pub')));
  serverKey = readFileSync(join(relayDir, 'id_ed25519.pub'), 'utf8').trim();

  state = join(work, 'state'); mkdirSync(state);
  writeFileSync(join(state, 'host.conf'), signedConfig(serverKey, `localhost:${P + 2}`));
  writeFileSync(join(state, 'install.ok'), '');
  sock = join(work, 'ctl.sock');
  inputLog = join(work, 'input.log');
  host = start(hostBin, ['--state-dir', state, '--control-socket', sock, '--player-uid', String(process.getuid()), '--screen', `fake:${size}`, ...(realVp9 ? [] : ['--encoder', 'fake']),
    '--lab-key', b64url(ticketKey.publicKey), '--lab-input-log', inputLog, '--id-url', `ws://127.0.0.1:${P + 2}/ws/id`, '--relay-url', `ws://127.0.0.1:${P + 3}/ws/relay`], {});
  await waitFor('the control socket', () => existsSync(sock));


}
// The Player: a connection that says something every so often, so the host hears it.
const player = net.connect(sock);
let answers = '';
player.on('data', (d) => (answers += d));
const say = async (line) => { const before = answers.length; player.write(line + '\n'); await waitFor(`an answer to ${line}`, () => /(ok|err)\n$/.test(answers.slice(before)) && answers.slice(before)); return answers.slice(before); };
assert.match(await say('CLOCK 0'), /ok\n$/);
const heart = setInterval(() => player.write('CLOCK 0\n'), 3000);
const hostId = SCREEN;
const hostPub = readFileSync(join(state, 'host.pub'), 'utf8').trim();

// ---- the viewer ----
const vp9 = { supported: [{ codec: 'vp9', codecString: 'vp09.00.41.08', hardwareAcceleration: 'no-preference' }] };
const noVp9 = { supported: [{ codec: 'h264', codecString: 'avc1.640033', hardwareAcceleration: 'no-preference' }] };
async function connect(ticket, { mode = 'control', codecs = vp9, timeoutMs = 15000 } = {}) {
  return V.handshake({ idUrl: `ws://127.0.0.1:${P + 2}/ws/id`, relayUrl: `ws://127.0.0.1:${P + 3}/ws/relay`, hostId, serverKey, hostKey: hostPub, credential: ticket, credentialKind: 'ticket', mode, codecs: Promise.resolve(codecs), fps: 30, mark: process.env.E2E_DEBUG ? (n) => console.log('  viewer reached', n) : () => {}, timeoutMs });
}
const send = (s, m) => s.send(V.encodeMessage(m));
// Everything the host sends after login is kept, so a check can look back at what came before it asked.
function feed(s) {
  const msgs = [];
  msgs.times = []; // when anything came, a probe included: the viewer calls the link stalled after two seconds of nothing
  void (async () => {
    for (;;) {
      let m;
      try { m = V.decodeMessage(await s.next(600000)); } catch { return; } // closed
      msgs.times.push(Date.now());
      if (m.test_delay) { try { send(s, { test_delay: { time: m.test_delay.time } }); } catch { /* closing */ } continue; }
      msgs.push(m);
    }
  })();
  return msgs;
}
async function until(msgs, pred, what, ms = 15000, from = 0) {
  const end = Date.now() + ms;
  for (;;) {
    for (const m of msgs.slice(from)) { const v = pred(m); if (v) return v; }
    if (Date.now() > end) throw new Error(`gave up waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 20));
  }
}
// The VP9 the host sent, as an IVF file, through GStreamer's decoder: the picture is the screen's, with the notice band across its top.
async function decodeCheck(msgs) {
  // A still real screen gives a picture about every two seconds (the capture's QUIET), a fake one thirty a second.
  const want = external ? 4 : 12;
  await until(msgs, () => msgs.flatMap((m) => m.video_frame?.vp9s?.frames ?? []).length >= want, `${want} VP9 frames`, external ? 60000 : 15000);
  const all = msgs.flatMap((m) => m.video_frame?.vp9s?.frames ?? []);
  assert.equal(all[0].key, true);
  const ivf = Buffer.alloc(32 + all.reduce((n, f) => n + 12 + f.data.length, 0));
  ivf.write('DKIF', 0); ivf.writeUInt16LE(0, 4); ivf.writeUInt16LE(32, 6); ivf.write('VP90', 8); ivf.writeUInt16LE(SW, 12); ivf.writeUInt16LE(SH, 14);
  ivf.writeUInt32LE(30, 16); ivf.writeUInt32LE(1, 20); ivf.writeUInt32LE(all.length, 24);
  let o = 32; all.forEach((f, i) => { ivf.writeUInt32LE(f.data.length, o); ivf.writeBigUInt64LE(BigInt(i), o + 4); Buffer.from(f.data).copy(ivf, o + 12); o += 12 + f.data.length; });
  writeFileSync(join(work, 'out.ivf'), ivf);
  await new Promise((res, rej) => {
    const g = spawn('gst-launch-1.0', ['-q', 'filesrc', `location=${join(work, 'out.ivf')}`, '!', 'ivfparse', '!', 'vp9dec', '!', 'videoconvert', '!', `video/x-raw,format=RGB,width=${SW},height=${SH}`, '!', 'filesink', `location=${join(work, 'out.rgb')}`], { stdio: 'inherit' });
    g.on('exit', (c) => (c === 0 ? res() : rej(new Error(`gst-launch exited ${c}`))));
  });
  const rgb = readFileSync(join(work, 'out.rgb'));
  const n = rgb.length / (SW * SH * 3);
  assert.ok(n >= (external ? 4 : 12), `${n} decoded pictures`);
  const last = rgb.subarray((n - 1) * SW * SH * 3);
  const px = (x, y) => [last[(y * SW + x) * 3], last[(y * SW + x) * 3 + 1], last[(y * SW + x) * 3 + 2]];
  const band = px(SW - 40, 8); // right of the words, in the band
  assert.ok(Math.abs(band[0] - 180) < 40 && band[1] < 70 && band[2] < 70, `the band's colour at the top: ${band}`);
  const below = px(SW - 40, Math.floor(SH / 2));
  assert.ok(!(Math.abs(below[0] - 180) < 20 && below[1] < 50), `the screen below the band is not the band: ${below}`);
  ok(`real VP9 over the relay decodes to the screen with the notice band across its top (${n} pictures)`);
}
// The viewer is told one word of why it was refused.
const refusedAs = (word) => (e) => e.code === 'TICKET_REFUSED' && e.message.endsWith(`: ${word}`) || (console.error(`wanted ${word}, got`, e.code, e.message), false);
const results = [];
const ok = (name) => { results.push(name); console.log('ok -', name); };

if (rate) {
  try {
    const { stream } = await connect(makeTicket({ perms: 1 }), { mode: 'view' });
    const msgs = feed(stream);
    send(stream, { misc: { refresh_video: true } });
    await until(msgs, (m) => m.video_frame, 'video', 30000);
    const cpu = () => { const t = spawnSync('ps', ['-o', 'cputime=', '-p', String(host.pid)]).stdout.toString().trim(); const [m, sec] = t.split(':'); return Number(m) * 60 + Number(sec); };
    const count = () => msgs.filter((m) => m.video_frame).length;
    const [c0, n0, t0] = [cpu(), count(), Date.now()];
    await new Promise((r) => setTimeout(r, 10000));
    const [c1, n1, t1] = [cpu(), count(), Date.now()];
    const bytes = msgs.slice(n0).reduce((a, m) => a + (m.video_frame?.vp9s?.frames ?? []).reduce((b, f) => b + f.data.length, 0), 0);
    console.log(`RATE ${rate}: ${((n1 - n0) / ((t1 - t0) / 1000)).toFixed(1)} pictures/s, host CPU ${(((c1 - c0) / ((t1 - t0) / 1000)) * 100).toFixed(0)}% of one core (fake screen included), ${(bytes * 8 / 1000 / ((t1 - t0) / 1000)).toFixed(0)} kbps`);
    stream.close();
  } finally { clearInterval(heart); player.destroy(); stopAll(); rmSync(work, { recursive: true, force: true }); }
  process.exit(0);
}
try {
  // 1. A good ticket logs in; the host says it is Linux, shows the screen's size, lets the keyboard through, and sends VP9 key frame first.
  {
    const t = makeTicket();
    const { stream, peerInfo } = await connect(t);
    const msgs = feed(stream);
    assert.equal(peerInfo.platform, 'Linux');
    assert.equal(peerInfo.displays[0].width, SW); assert.equal(peerInfo.displays[0].height, SH);
    assert.equal(peerInfo.displays[0].cursor_embedded, true);
    assert.match(JSON.parse(peerInfo.platform_additions).mestra_commit, /^(uncommitted|[0-9a-f]{40})$/);
    send(stream, { misc: { refresh_video: true } });
    const first = await until(msgs, (m) => m.video_frame?.vp9s?.frames?.length && m.video_frame.vp9s, 'a VP9 frame');
    assert.equal(first.frames[0].key, true);
    assert.ok(first.frames[0].data.length > 0);
    const perm = await until(msgs, (m) => m.misc?.permission_info?.permission === V.hbb.PermissionInfo.Permission.Keyboard && m.misc.permission_info, 'the keyboard permission');
    assert.equal(perm.enabled, true);
    ok('a ticket logs in and VP9 comes, key frame first');
    if (realVp9) await decodeCheck(msgs);

    // 2. Input reaches the screen: a move, a click and a key.
    send(stream, V.mouseMessage({ type: 'move', x: 100, y: 50 }, { x: 0, y: 0 }));
    send(stream, V.mouseMessage({ type: 'down', x: 100, y: 50, button: 'left' }, { x: 0, y: 0 }));
    send(stream, V.mouseMessage({ type: 'up', x: 100, y: 50, button: 'left' }, { x: 0, y: 0 }));
    send(stream, V.keyMessage({ key: 'A', down: true, code: 'KeyA' })); send(stream, V.keyMessage({ key: 'A', down: false, code: 'KeyA' }));
    if (!external) {
      await waitFor('the input at the screen', () => existsSync(inputLog) && readFileSync(inputLog, 'utf8').includes('Key { code: 30, down: false }'));
      const played = readFileSync(inputLog, 'utf8');
      assert.match(played, /Move \{ x: 100, y: 50 \}/);
      assert.match(played, /Button \{ code: 272, down: true \}/);
      assert.match(played, /Key \{ code: 42, down: true \}[\s\S]*Key \{ code: 30, down: true \}[\s\S]*Key \{ code: 30, down: false \}[\s\S]*Key \{ code: 42, down: false \}/);
      ok('moves, clicks and keys reach the screen (Shift held for a capital)');
    }

    // 3. A session ended from the Player closes with the reason.
    const sid = parseTicket(t).session;
    assert.match(await say('STATUS'), new RegExp(`session ${sid}`));
    await say(`END ${sid} ended`);
    const reason = await until(msgs, (m) => m.misc?.close_reason, 'the close reason');
    assert.equal(reason, 'Closed by Mestra: ended');
    if (!external) assert.match(readFileSync(inputLog, 'utf8'), /Key/);
    ok('END from the Player closes the session with its reason');
    stream.close();
  }
  function parseTicket(text) { const i = V.parseTicketInfo(text); return { session: i.sessionId }; }

  // 4. A ticket is single use.
  {
    const t = makeTicket();
    const a = await connect(t); a.stream.close();
    await assert.rejects(connect(t), refusedAs('used'));
    ok('a ticket works once');
  }
  // 5. A ticket for another screen, an expired one and one signed by another key are refused, each with its word.
  {
    const now = Math.floor(Date.now() / 1000);
    const bad = [['screen', makeTicket({ screen: '11111111-2222-4333-8444-555555555555' })], ['expired', makeTicket({ notBefore: now - 900, expires: now - 600 })], ['invalid', makeTicket({ signer: nacl.sign.keyPair() })]];
    for (const [word, t] of bad) await assert.rejects(connect(t), refusedAs(word));
    ok('a wrong screen, an expired ticket and a stranger\'s signature are refused, each with its reason');
  }
  // 6. A viewer-only ticket sees video but cannot type.
  {
    const { stream } = await connect(makeTicket({ perms: 1 }), { mode: 'view' });
    const msgs = feed(stream);
    const perm = await until(msgs, (m) => m.misc?.permission_info?.permission === V.hbb.PermissionInfo.Permission.Keyboard && m.misc.permission_info, 'the keyboard permission');
    assert.equal(perm.enabled, false);
    const before = external ? 0 : readFileSync(inputLog, 'utf8').length;
    const from = msgs.length;
    send(stream, V.mouseMessage({ type: 'move', x: 7, y: 8 }, { x: 0, y: 0 }));
    // The host reads in order: a key frame asked for after the move comes after the move has been dealt with.
    send(stream, { misc: { refresh_video: true } });
    await until(msgs, (m) => m.video_frame?.vp9s?.frames?.some((f) => f.key), 'a key frame after the move', 15000, from + 1);
    if (!external) assert.equal(readFileSync(inputLog, 'utf8').length, before);
    stream.close();
    ok('a view ticket gets video and no input');
  }
  // 7. A viewer that cannot decode VP9 is told so.
  {
    const t = makeTicket();
    await assert.rejects(connect(t, { codecs: noVp9 }), (e) => /VP9/.test(e.message) || e.code === 'REFUSED' || e.code === 'LOGIN_FAILED');
    // It said no before the ticket was looked at: the same ticket still works for a viewer that can show the picture.
    (await connect(t)).stream.close();
    ok('a viewer without VP9 is refused, and its ticket is not spent');
  }
  // 8. HOLD refuses everything until RELEASE.
  {
    const live = await connect(makeTicket());
    const liveMsgs = feed(live.stream);
    const until_ = Math.floor(Date.now() / 1000) + 600;
    await say(`HOLD ${until_}`);
    const reason = await until(liveMsgs, (m) => m.misc?.close_reason, 'the close');
    assert.equal(reason, 'Closed by Mestra: stopped');
    await assert.rejects(connect(makeTicket()), refusedAs('hold'));
    await say('RELEASE');
    (await connect(makeTicket())).stream.close();
    ok('HOLD ends sessions and refuses new ones until RELEASE');
  }
  // 8b. On a screen that does not change the host still says something at least every 1.5 s, so the viewer never calls the link stalled.
  if (external) {
    const { stream } = await connect(makeTicket({ perms: 1 }), { mode: 'view' });
    const msgs = feed(stream);
    await until(msgs, (m) => m.video_frame, 'a picture');
    await new Promise((r) => setTimeout(r, 7000));
    const t = msgs.times.filter((x) => x > Date.now() - 6500);
    const gaps = t.slice(1).map((x, i) => x - t[i]);
    assert.ok(t.length >= 4 && Math.max(...gaps) < 1500, `gaps between what the host sent: ${gaps}`);
    stream.close();
    ok('a still screen is not called stalled: something comes at least every 1.5 s');
  }
  // 8c. A viewer that says it is closing ended the session, and the Player is told so; one whose link only drops did not.
  {
    const gone = async (sid) => waitFor('the session to go', async () => !(await say('STATUS')).includes(sid));
    await say('STATUS ended');
    const closes = makeTicket(); const a = await connect(closes); feed(a.stream);
    send(a.stream, { misc: { close_reason: 'Closed by the viewer' } });
    const closed = parseTicket(closes).session;
    await gone(closed);
    assert.match(await say('STATUS ended'), new RegExp(`ended ${closed} viewer`));
    const drops = makeTicket(); const b = await connect(drops); feed(b.stream); b.stream.close();
    await gone(parseTicket(drops).session);
    assert.doesNotMatch(await say('STATUS ended'), /^ended /m);
    ok('a viewer closing the session is told to the Player as the viewer ending it, and a dropped link is not');
  }
  // 9. Only one connection at a time may send input: a second Control login is refused, and works once the first has gone.
  {
    const a = await connect(makeTicket());
    feed(a.stream);
    const second = makeTicket();
    await assert.rejects(connect(second), refusedAs('busy'));
    a.stream.close();
    let b = null;
    for (let i = 0; i < 100 && !b; i++) { try { b = await connect(second); } catch { await new Promise((r) => setTimeout(r, 50)); } }
    assert.ok(b, 'the refused ticket was not spent: it works once the first has gone');
    b.stream.close();
    ok('one Control session at a time, and the refused ticket still works after');
  }
  console.log(`\n${results.length} checks passed`);
} catch (e) {
  console.error('FAILED:', e);
  console.error('--- host log ---\n' + (host?.log() ?? '(external)').split('\n').slice(-30).join('\n'));
  console.error('--- hbbs ---\n' + (hbbs?.log() ?? '').split('\n').slice(-25).join('\n') + '\n--- hbbr ---\n' + (hbbr?.log() ?? '').split('\n').slice(-10).join('\n'));
  process.exitCode = 1;
} finally {
  clearInterval(heart); player.destroy(); stopAll();
  rmSync(work, { recursive: true, force: true });
}
