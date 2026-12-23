// Dexrium NFT media: image and metadata upload for the Dexriumswap "Create" page.
// Testnet simulation: NFTs made here have no monetary value.
//   POST /nft-media/api/upload    { data: base64, address, ts, signature }   -> { url, sha256, type }
//        message signed (EIP-191): "Dexrium NFT upload\nFile: <sha256 of the bytes>\nWallet: <address>\nTime: <ts>"
//   POST /nft-media/api/metadata  { metadata: {name, description, image, attributes, external_url}, address, ts, signature } -> { tokenURI }
//        message: "Dexrium NFT metadata\nFile: <sha256 of the canonical JSON>\nWallet: <address>\nTime: <ts>"
//   GET  /nft-media/api/limits
// Files are content-addressed (sha256) and never change; nginx serves them from /var/www/nft-media.
// Accepted images: PNG, JPEG, GIF, WebP, SVG (sanitised), up to 5 MB. No IP addresses are stored.
const http = require("http"); const fs = require("fs"); const path = require("path"); const crypto = require("crypto");
const { ethers } = require("ethers");

const PORT = +(process.env.PORT || 8740), ROOT = process.env.MEDIA_ROOT || "/var/www/nft-media";
const PUBLIC = process.env.PUBLIC_URL || "https://unicrium.network/nft-media";
const MAX_FILE = 5 * 1024 * 1024, MAX_TOTAL = 2 * 1024 ** 3;
const LIMITS = { upload: { hour: 30, day: 300 }, metadata: { hour: 60, day: 600 } };
const DAILY_BYTES = 500 * 1024 * 1024; // all uploads together, per UTC day
const RPC = process.env.RPC || "http://127.0.0.1:8545";
for (const d of ["files", "meta"]) fs.mkdirSync(path.join(ROOT, d), { recursive: true });

const lc = (a) => String(a || "").toLowerCase();
const sha = (b) => crypto.createHash("sha256").update(b).digest("hex");
const send = (res, code, obj) => { res.writeHead(code, { "content-type": "application/json", "cache-control": "no-store", "access-control-allow-origin": "*" }); res.end(JSON.stringify(obj)); };
function body(req, max) {
  return new Promise((ok, no) => { const chunks = []; let n = 0; req.on("data", (c) => { n += c.length; if (n > max) { no(new Error("request too large")); req.destroy(); } else chunks.push(c); }); req.on("end", () => { try { ok(JSON.parse(Buffer.concat(chunks).toString("utf8"))); } catch { no(new Error("bad JSON")); } }); });
}

// ---------------------------------------------------------------- per-wallet limits (memory only)
const hits = new Map();
function limited(kind, wallet) {
  const now = Date.now(), k = kind + "|" + wallet, l = (hits.get(k) || []).filter((t) => now - t < 86400000);
  if (l.filter((t) => now - t < 3600000).length >= LIMITS[kind].hour || l.length >= LIMITS[kind].day) { hits.set(k, l); return true; }
  l.push(now); hits.delete(k); hits.set(k, l); while (hits.size > 50000) hits.delete(hits.keys().next().value); return false;
}
async function rpc(method, params) { const r = await fetch(RPC, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }) }); return (await r.json()).result; }
const known = new Map();
async function walletActive(addr) {
  const c = known.get(addr); if (c && Date.now() - c < 3600000) return true;
  const [bal, nonce] = await Promise.all([rpc("eth_getBalance", [addr, "latest"]), rpc("eth_getTransactionCount", [addr, "latest"])]);
  const ok = BigInt(bal || 0) >= 10n ** 15n || BigInt(nonce || 0) > 0n; // 0.001 UNM, or has sent a transaction
  if (ok) { known.set(addr, Date.now()); if (known.size > 50000) known.delete(known.keys().next().value); }
  return ok;
}
let dayKey = "", dayBytes = 0;
function dailyRoom(n) { const d = new Date().toISOString().slice(0, 10); if (d !== dayKey) { dayKey = d; dayBytes = 0; } if (dayBytes + n > DAILY_BYTES) return false; dayBytes += n; return true; }
function auth(kind, b, digest) {
  let addr; try { addr = ethers.getAddress(b.address); } catch { return [null, "address must be a wallet address"]; }
  if (!/^\d{9,11}$/.test(String(b.ts)) || Math.abs(Date.now() / 1000 - Number(b.ts)) > 600) return [null, "ts must be the current unix time"];
  const title = kind === "upload" ? "Dexrium NFT upload" : "Dexrium NFT metadata";
  let signer; try { signer = ethers.verifyMessage(`${title}\nFile: ${digest}\nWallet: ${addr}\nTime: ${b.ts}`, b.signature); } catch { return [null, "bad signature"]; }
  if (lc(signer) !== lc(addr)) return [null, "the signature does not match the wallet"];
  if (limited(kind, lc(addr))) return [null, `limit reached: ${LIMITS[kind].hour} per hour, ${LIMITS[kind].day} per day per wallet`];
  return [addr, null];
}

// ---------------------------------------------------------------- file checks
function sniff(buf) {
  const h = buf.subarray(0, 16);
  if (h[0] === 0x89 && h.toString("latin1", 1, 4) === "PNG") return ["png", "image/png"];
  if (h[0] === 0xff && h[1] === 0xd8 && h[2] === 0xff) return ["jpg", "image/jpeg"];
  if (h.toString("latin1", 0, 4) === "GIF8") return ["gif", "image/gif"];
  if (h.toString("latin1", 0, 4) === "RIFF" && h.toString("latin1", 8, 12) === "WEBP") return ["webp", "image/webp"];
  const t = buf.toString("utf8", 0, Math.min(buf.length, 2048)).replace(/^﻿/, "").trimStart();
  if (/^(<\?xml[^>]*>\s*)?(<!--[\s\S]*?-->\s*)*<svg[\s>]/i.test(t)) return ["svg", "image/svg+xml"];
  return null;
}
// SVG: remove active and external content, then refuse anything that still looks dangerous.
// The files are also served with a CSP that blocks scripts, so this is defence in depth.
function sanitizeSvg(src) {
  let s = src.replace(/^﻿/, "");
  if (/<!DOCTYPE|<!ENTITY/i.test(s)) throw new Error("SVG with DOCTYPE or ENTITY is not accepted");
  // Refuse rather than repair: anything that can hide markup from the cleaning below.
  if (/<\/?[A-Za-z_][\w.-]*:[\w.-]+/.test(s)) throw new Error("SVG with prefixed (namespaced) elements is not accepted");
  if (/\s(?!xmlns:|xlink:href\b|xml:space\b|xml:lang\b)[A-Za-z_][\w.-]*:[\w.-]+\s*=/.test(s)) throw new Error("SVG with prefixed attributes is not accepted");
  if (/&#|&[a-z]+;/i.test(s.replace(/&(amp|lt|gt|quot|apos);/g, ""))) throw new Error("SVG with character references is not accepted");
  if (/\\[0-9a-f]/i.test(s)) throw new Error("SVG with CSS escapes is not accepted");
  if (/<(animate|set|animateMotion|animateTransform)\b[^>]*attributeName\s*=\s*["']?\s*(xlink:)?href/i.test(s)) throw new Error("SVG that animates links is not accepted");
  s = s.replace(/<(script|foreignObject|iframe|embed|object|audio|video|canvas|handler|listener)\b[\s\S]*?<\/\1\s*>/gi, "")
    .replace(/<(script|foreignObject|iframe|embed|object|audio|video|canvas|handler|listener)\b[^>]*\/?>/gi, "")
    .replace(/\s+on[a-z]+\s*=\s*("[^"]*"|'[^']*'|[^\s>]+)/gi, "")
    .replace(/\s+(xlink:)?href\s*=\s*("[^"]*"|'[^']*')/gi, (m, _x, v) => { const u = v.slice(1, -1).trim(); return /^#[\w.-]+$/.test(u) || /^data:image\/(png|jpeg|gif|webp);base64,[A-Za-z0-9+/=\s]+$/i.test(u) ? m : ""; })
    .replace(/url\(\s*(['"]?)(?!#)[^)]*\1\s*\)/gi, "none")
    .replace(/@import[^;]*;?/gi, "");
  if (/<script|javascript:|vbscript:|<foreignObject|\son[a-z]+\s*=|<!ENTITY|xlink:href\s*=\s*["']\s*(?!#|data:image)|<set\b[^>]*attributeName\s*=\s*["']?(href|xlink:href)/i.test(s)) throw new Error("SVG still contains active content");
  if (!/<\/svg\s*>\s*$/i.test(s.trim())) throw new Error("SVG must end with </svg>");
  return s;
}
function usedBytes() {
  let n = 0; for (const d of ["files", "meta"]) for (const f of fs.readdirSync(path.join(ROOT, d))) n += fs.statSync(path.join(ROOT, d, f)).size; return n;
}
let used = usedBytes();
function store(dir, name, buf) {
  const f = path.join(ROOT, dir, name);
  if (!fs.existsSync(f)) {
    if (used + buf.length > MAX_TOTAL) throw new Error("media storage is full");
    fs.writeFileSync(f + ".tmp", buf); fs.renameSync(f + ".tmp", f); used += buf.length;
  }
  return `${PUBLIC}/${dir}/${name}`;
}

// ---------------------------------------------------------------- metadata
const OURS = new RegExp("^" + PUBLIC.replace(/[.*+?^${}()|[\]\\]/g, "\\$&") + "/files/[0-9a-f]{64}\\.(png|jpg|gif|webp|svg)$");
function cleanMetadata(m) {
  if (!m || typeof m !== "object") throw new Error("metadata must be an object");
  const str = (v, max, name, req) => { if (v === undefined || v === null || v === "") { if (req) throw new Error(`${name} is required`); return undefined; } if (typeof v !== "string" || v.length > max) throw new Error(`${name} must be text up to ${max} characters`); return v; };
  const out = { name: str(m.name, 100, "name", true), description: str(m.description, 2000, "description", false), image: str(m.image, 200000, "image", true) };
  if (!OURS.test(out.image) && !/^data:image\/(png|jpeg|gif|webp|svg\+xml)(;base64)?,/i.test(out.image)) throw new Error("image must be a file uploaded here or a data:image URI");
  const ext = str(m.external_url, 300, "external_url", false); if (ext) { if (!/^https:\/\//.test(ext)) throw new Error("external_url must be https"); out.external_url = ext; }
  if (m.attributes !== undefined) {
    if (!Array.isArray(m.attributes) || m.attributes.length > 30) throw new Error("attributes must be a list of at most 30");
    out.attributes = m.attributes.map((a) => {
      const t = str(a?.trait_type, 50, "trait_type", true), v = a?.value;
      if (!(typeof v === "string" && v.length <= 100) && !(typeof v === "number" && isFinite(v))) throw new Error("attribute value must be text up to 100 characters or a number");
      return { trait_type: t, value: v };
    });
  }
  out.dexrium = "Testnet simulation: no monetary value";
  return out;
}

// ---------------------------------------------------------------- routes
http.createServer(async (req, res) => {
  try {
    if (req.method === "OPTIONS") { res.writeHead(204, { "access-control-allow-origin": "*", "access-control-allow-methods": "POST, GET", "access-control-allow-headers": "content-type" }); return res.end(); }
    const u = new URL(req.url, "http://x"), route = u.pathname.replace(/^\/nft-media\/api/, "");
    if (req.method === "GET" && route === "/limits") return send(res, 200, { maxFileBytes: MAX_FILE, types: ["png", "jpg", "gif", "webp", "svg"], perWallet: LIMITS, notice: "Testnet simulation: no monetary value" });
    if (req.method !== "POST") return send(res, 404, { error: "not found" });
    if (route === "/upload") {
      const b = await body(req, Math.ceil(MAX_FILE * 1.4) + 4096);
      if (typeof b.data !== "string") return send(res, 400, { error: "data must be the file as base64" });
      let buf = Buffer.from(b.data.replace(/^data:[^,]*,/, ""), "base64");
      if (!buf.length || buf.length > MAX_FILE) return send(res, 400, { error: "the file must be between 1 byte and 5 MB" });
      const t = sniff(buf); if (!t) return send(res, 400, { error: "only PNG, JPEG, GIF, WebP and SVG images are accepted" });
      const digest = sha(buf); // the client signs the hash of the bytes it sent
      const [addr, err] = auth("upload", b, digest); if (err) return send(res, 403, { error: err });
      if (!(await walletActive(addr))) return send(res, 403, { error: "this wallet has no activity on Unicrium yet: it needs at least 0.001 UNM or one sent transaction (see the faucet)" });
      if (!dailyRoom(buf.length)) return send(res, 503, { error: "today's upload capacity is used up; try again tomorrow" });
      if (t[0] === "svg") { try { buf = Buffer.from(sanitizeSvg(buf.toString("utf8")), "utf8"); } catch (e) { return send(res, 400, { error: e.message }); } }
      const h = sha(buf);
      return send(res, 200, { url: store("files", `${h}.${t[0]}`, buf), sha256: h, type: t[1], uploader: addr, notice: "Testnet simulation: no monetary value" });
    }
    if (route === "/metadata") {
      const b = await body(req, 300000);
      let m; try { m = cleanMetadata(b.metadata); } catch (e) { return send(res, 400, { error: e.message }); }
      const json = Buffer.from(JSON.stringify(m), "utf8"), h = sha(json);
      // the client signs the hash of the canonical JSON it gets back from /metadata?dry=1, or of JSON.stringify(cleaned)
      const [addr, err] = auth("metadata", b, h); if (err) return send(res, 403, { error: err, canonical: m, sha256: h });
      if (!(await walletActive(addr))) return send(res, 403, { error: "this wallet has no activity on Unicrium yet: it needs at least 0.001 UNM or one sent transaction" });
      return send(res, 200, { tokenURI: store("meta", `${h}.json`, json), sha256: h, metadata: m, creator: addr });
    }
    if (route === "/canonical") { // free: returns the exact JSON and hash to sign for /metadata
      const b = await body(req, 300000);
      let m; try { m = cleanMetadata(b.metadata); } catch (e) { return send(res, 400, { error: e.message }); }
      return send(res, 200, { metadata: m, sha256: sha(Buffer.from(JSON.stringify(m), "utf8")) });
    }
    send(res, 404, { error: "not found" });
  } catch (e) { send(res, e.message === "request too large" ? 413 : 400, { error: e.message === "request too large" ? "request too large" : "bad request" }); }
}).listen(PORT, "127.0.0.1", () => console.log("nft media on 127.0.0.1:" + PORT));
