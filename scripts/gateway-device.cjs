#!/usr/bin/env node
// Stand-in for the ESP32 validator, for tests: a validator without a node. It connects to a light validator
// gateway, prevotes and precommits valid proposals, and signs the blocks the gateway builds in its own rounds.
// It does NOT execute blocks and has no double-signing guard: never use it with a real key.
//   node gateway-device.cjs pubkey                      prints the consensus key
//   node gateway-device.cjs run <host> <port> [v3]      v3 = behave like firmware without the Proposal signature
// Needs ethers for keccak: ETHERS=<path to ethers.umd.min.js> (default: the ethers package).
const net = require('net'), crypto = require('crypto');
const { keccak256 } = (({ ethers, ...e }) => ethers || e)(require(process.env.ETHERS || 'ethers'));
const k = (b) => Buffer.from(keccak256(b).slice(2), 'hex');
const seed = crypto.createHash('sha256').update('unicrium test device').digest();
const key = crypto.createPrivateKey({ key: Buffer.concat([Buffer.from('302e020100300506032b657004220420', 'hex'), seed]), format: 'der', type: 'pkcs8' });
const pub = crypto.createPublicKey(key).export({ format: 'der', type: 'spki' }).subarray(12);
const addr = k(pub).subarray(0, 20), sign = (m) => crypto.sign(null, m, key);
const [cmd, host, port, v3] = process.argv.slice(2);
if (cmd === 'pubkey') { console.log('0x' + pub.toString('hex')); process.exit(0); }
const vi = (v) => { v = BigInt(v); const o = []; while (v >= 128n) { o.push(Number(v & 127n) | 128); v >>= 7n; } o.push(Number(v)); return Buffer.from(o); };
const u32 = (n) => { const b = Buffer.alloc(4); b.writeUInt32BE(n); return b; }, u64 = (n) => { const b = Buffer.alloc(8); b.writeBigUInt64BE(BigInt(n)); return b; };
const A = Buffer.concat([Buffer.from([0x2a, 22, 0x0a, 20]), addr]), B = (...x) => Buffer.concat(x.map((y) => (Buffer.isBuffer(y) ? y : Buffer.from(y))));
const vote = (type, h, r, vid) => B(type ? [8, 1] : [], [0x10], vi(h), r ? B([0x18], vi(r)) : [], [0x22, 34, 0x0a, 32], vid, A);
const proposal = (h, r, vid, blk) => { const v = B([0x0a], vi(32 + blk.length), vid, blk); return B([8], vi(h), r ? B([0x10], vi(r)) : [], [0x1a], vi(v.length), v, A); };
const s = net.connect(+port, host, () => console.log('connected'));
const send = (type, p) => s.write(B(u32(p.length + 1), [type], p));
const sendVote = (type, h, r, vid) => { const m = vote(type, h, r, vid); send(16, B(u32(m.length), m, sign(m))); };
const seen = new Map(); let buf = Buffer.alloc(0);
s.on('data', (d) => {
  buf = Buffer.concat([buf, d]);
  while (buf.length >= 4 && buf.length >= 4 + buf.readUInt32BE(0)) { const n = buf.readUInt32BE(0); frame(buf[4], buf.subarray(5, 4 + n)); buf = buf.subarray(4 + n); }
});
function frame(t, p) {
  if (t === 7) console.log('gateway protocol', p.readUInt32BE(16));
  if (t === 8) console.log(p[0] ? 'ok:' : 'REFUSED:', p.subarray(1).toString());
  if (t === 4 && p[68] === 1) { const h = p.readBigUInt64BE(0), r = p.readUInt32BE(8), vid = Buffer.from(p.subarray(36, 68)), id = `${h}/${r}`; if (!seen.has(id)) { seen.set(id, 1); sendVote(0, h, r, vid); sendVote(1, h, r, vid); } }
  if (t === 9) {
    const h = p.readBigUInt64BE(0), r = p.readUInt32BE(8), dry = p[12], vid = Buffer.from(p.subarray(33, 65)), blk = Buffer.from(p.subarray(69, 69 + p.readUInt32BE(65)));
    if (!p.subarray(13, 33).equals(addr)) return;
    const fin = k(B(u64(h), u64(r), blk)), pm = proposal(h, r, vid, blk), tag = Buffer.from('unicrium-gateway-dry-run');
    const sigs = dry ? [sign(k(B(tag, fin))), sign(k(B(tag, k(pm))))] : [sign(fin), sign(pm)];
    send(20, B(p.subarray(0, 12), [dry], vid, sigs[0], v3 ? [] : sigs[1]));
    if (!dry) { seen.set(`${h}/${r}`, 1); sendVote(0, h, r, vid); sendVote(1, h, r, vid); }
  }
}
s.on('close', () => { console.log('closed'); process.exit(1); }); s.on('error', (e) => console.log(e.message));
setInterval(() => send(17, Buffer.alloc(0)), 30000);
