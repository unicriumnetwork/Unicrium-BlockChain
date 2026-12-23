'use strict';
// ESP32 light-client status: devices POST the blocks they verified, signed with their own Ed25519 key;
// the page reads /status. Only devices listed in devices.json ({pubkeyhex: name}) are accepted. Each
// reported block hash is compared with this server's own node. No visitor data is stored.
const http = require('http'), crypto = require('crypto'), fs = require('fs');
const PORT = +process.env.PORT || 8780;
const DIR = process.env.STATE_DIR || '/var/lib/unicrium-esp32';
const RPC = process.env.RPC || 'http://127.0.0.1:8545';
const HISTORY = 60, ONLINE_MS = 45000;
// a node whose unicrium_getStake has windowSigned/windowEligible (liveness from the signer lists in blocks)
const STAKE_RPC = process.env.STAKE_RPC || 'http://127.0.0.1:8545';

const load = (f, d) => { try { return JSON.parse(fs.readFileSync(`${DIR}/${f}`, 'utf8')); } catch { return d; } };
let devices = load('devices.json', {});
const state = load('state.json', {});
fs.watchFile(`${DIR}/devices.json`, { interval: 5000 }, () => { devices = load('devices.json', devices); });
let stakers = load('stakers.json', {}); // {device pubkey: staking address}
fs.watchFile(`${DIR}/stakers.json`, { interval: 5000 }, () => { stakers = load('stakers.json', stakers); });
const stake = {}; // device pubkey -> {jailed, windowSigned, windowEligible, staked, at}
async function pollStakes() {
  for (const [pk, addr] of Object.entries(stakers)) {
    try {
      const r = await fetch(STAKE_RPC, { method: 'POST', headers: { 'content-type': 'application/json' }, signal: AbortSignal.timeout(5000), body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'unicrium_getStake', params: [addr] }) });
      const j = (await r.json()).result;
      if (j && Number.isSafeInteger(j.windowSigned)) stake[pk] = { staker: addr, jailed: !!j.jailed, windowSigned: j.windowSigned, windowEligible: j.windowEligible, staked: (BigInt(j.staked) / 10n ** 18n).toString(), at: Date.now() };
    } catch {}
  }
}
pollStakes(); setInterval(pollStakes, 15000);
function save() {
  fs.writeFileSync(`${DIR}/state.json.tmp`, JSON.stringify(state));
  fs.renameSync(`${DIR}/state.json.tmp`, `${DIR}/state.json`);
}
const keyOf = hex => crypto.createPublicKey({ key: Buffer.concat([Buffer.from('302a300506032b6570032100', 'hex'), Buffer.from(hex, 'hex')]), format: 'der', type: 'spki' });

async function chainHash(n) {
  for (let i = 0; i < 4; i++) {
    try {
      const r = await fetch(RPC, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'eth_getBlockByNumber', params: ['0x' + n.toString(16), false] }) });
      const j = await r.json();
      if (j.result && j.result.hash) return j.result.hash.toLowerCase();
    } catch {}
    await new Promise(r => setTimeout(r, 1500));
  }
  return null;
}

const INT = ['block', 'signed', 'total', 'signers', 'ms', 'uptime', 'rssi', 'heap', 'psram', 'anchor', 'verified', 'rejected'];
function clean(r) {
  const o = {};
  for (const k of INT) { if (!Number.isSafeInteger(r[k])) return null; o[k] = r[k]; }
  if (!/^0x[0-9a-f]{64}$/.test(r.hash) || !/^\d{1,30}\.\d{6}$/.test(r.balance) || !/^0x[0-9a-fA-F]{40}$/.test(r.address)) return null;
  o.hash = r.hash; o.balance = r.balance; o.address = r.address;
  o.fw = String(r.fw || '').slice(0, 32);
  // validator mode (optional)
  if (r.role === 'validator') {
    o.role = 'validator';
    for (const k of ['can_vote', 'prevotes', 'precommits', 'late', 'published', 'refused', 'in_cert']) {
      if (!Number.isSafeInteger(r[k])) return null;
      o[k] = r[k];
    }
    for (const k of ['executed', 'exec_failed', 'exec_ms', 'proposed', 'dry_proposals']) if (Number.isSafeInteger(r[k])) o[k] = r[k];
  }
  return o;
}

function send(res, code, obj) {
  res.writeHead(code, { 'content-type': 'application/json', 'cache-control': 'no-store' });
  res.end(JSON.stringify(obj));
}

http.createServer((req, res) => {
  if (req.method === 'GET' && req.url === '/status') {
    const now = Date.now();
    return send(res, 200, {
      now,
      devices: Object.entries(devices).map(([pk, name]) => {
        const s = state[pk] || { history: [] };
        return { name, pubkey: pk, first_seen: s.first_seen || null, reports: s.reports || 0, online: !!s.history[0] && now - s.history[0].received < ONLINE_MS, stake: stake[pk] || null, history: s.history.slice(0, 30) };
      }),
    });
  }
  if (req.method !== 'POST' || req.url !== '/report') return send(res, 404, { error: 'not found' });
  const pk = String(req.headers['x-device-key'] || '').toLowerCase(), sig = String(req.headers['x-signature'] || '');
  const chunks = []; let size = 0;
  req.on('data', c => { size += c.length; if (size > 4096) req.destroy(); else chunks.push(c); });
  req.on('end', async () => {
    const body = Buffer.concat(chunks);
    if (!/^[0-9a-f]{64}$/.test(pk) || !devices[pk]) return send(res, 403, { error: 'unknown device' });
    if (!/^[0-9a-fA-F]{128}$/.test(sig) || !crypto.verify(null, body, keyOf(pk), Buffer.from(sig, 'hex'))) return send(res, 401, { error: 'bad signature' });
    let r; try { r = clean(JSON.parse(body)); } catch { r = null; }
    if (!r) return send(res, 400, { error: 'bad report' });
    const s = state[pk] || (state[pk] = { first_seen: Date.now(), reports: 0, history: [] });
    if (s.history[0] && r.block <= s.history[0].block) return send(res, 409, { error: 'not newer' });
    r.received = Date.now();
    const h = await chainHash(r.block);
    r.match = h === null ? null : h === r.hash;
    s.history.unshift(r); s.history.length = Math.min(s.history.length, HISTORY); s.reports++;
    save();
    send(res, 200, { ok: true, match: r.match });
  });
}).listen(PORT, '127.0.0.1');
