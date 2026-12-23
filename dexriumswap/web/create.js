"use strict";
// ---- Create: make a collection, upload art, mint (testnet simulation; no monetary value)
const NFAC_ABI = ["function createCollectionFull(string,string,uint256,uint256,uint96,string) returns (address)", "function collectionsOf(address) view returns (address[])",
  "event CollectionCreated(address indexed collection, address indexed creator, string name, string symbol)"];
const COL_ABI = ["function mint(address,string) returns (uint256)", "function name() view returns (string)", "function symbol() view returns (string)", "function owner() view returns (address)",
  "function totalSupply() view returns (uint256)", "function maxSupply() view returns (uint256)", "event Transfer(address indexed from, address indexed to, uint256 indexed tokenId)"];
const MEDIA = "https://unicrium.network/nft-media/api";
const SIM_NOTE = `<div class="note"><b>Testnet simulation.</b> Collections and NFTs created here live on the Unicrium test network and have <b>no monetary value</b>. Do not upload anything you do not have the right to publish; uploads are public and permanent.</div>`;
const CR = { col: null, file: null, fileUrl: null, svgText: null, onchain: false };
const hex = (buf) => [...new Uint8Array(buf)].map((x) => x.toString(16).padStart(2, "0")).join("");
const sha256 = async (bytes) => hex(await crypto.subtle.digest("SHA-256", bytes));
const nowTs = () => Math.floor(Date.now() / 1000);
async function mediaPost(path, body) {
  const r = await fetch(MEDIA + path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  const j = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(j.error || `upload service: HTTP ${r.status}`);
  return j;
}
const b64 = (bytes) => { let s = ""; const u = new Uint8Array(bytes); for (let i = 0; i < u.length; i += 0x8000) s += String.fromCharCode(...u.subarray(i, i + 0x8000)); return btoa(s); };
const utf8b64 = (str) => b64(new TextEncoder().encode(str));

async function myCollections() {
  const list = await new E.Contract(C.NFTFactory, NFAC_ABI, ro).collectionsOf(S.acct);
  return Promise.all([...list].reverse().map(async (a) => { const c = new E.Contract(a, COL_ABI, ro); const [n, s, t, m] = await Promise.all([c.name(), c.symbol(), c.totalSupply(), c.maxSupply()]); return { a, name: n, symbol: s, total: Number(t), max: Number(m) }; }));
}

async function vCreate() {
  if (!S.acct) { need("Create NFTs"); $("#view").insertAdjacentHTML("afterbegin", SIM_NOTE); return; }
  $("#view").innerHTML = `${SIM_NOTE}<div class="two crt"><div>
   <section class="card wide"><h1>1. Collection</h1><div id="cl"><div class="empty">Loading your collections…</div></div>
    <details id="newc"><summary class="ghost">+ New collection</summary><div class="frm">
     <label for="cn">Name</label><input class="inp" id="cn" maxlength="64" placeholder="My collection">
     <label for="cs">Symbol</label><input class="inp" id="cs" maxlength="16" placeholder="MYC">
     <label for="cm">Maximum supply (0 = unlimited)</label><input class="inp" id="cm" inputmode="numeric" value="0">
     <label for="cr">Creator royalty % (0–10, recorded in the contract as ERC-2981; DexriumMarket does not pay royalties yet)</label><input class="inp" id="cr" inputmode="decimal" value="0">
     <button class="gold big" id="cc">Create collection</button></div></details></section>
   <section class="card wide"><h1>2. Artwork</h1>
    <label class="drop" for="cf"><span id="cft">Choose an image: PNG, JPEG, GIF, WebP or SVG, up to 5 MB</span><input type="file" id="cf" accept="image/png,image/jpeg,image/gif,image/webp,image/svg+xml" hidden></label>
    <label class="chk"><input type="checkbox" id="co"> Store fully on chain (SVG up to 24 KB): the image and metadata go into the token itself</label></section>
   <section class="card wide"><h1>3. Details</h1><div class="frm">
     <label for="mn">Name</label><input class="inp" id="mn" maxlength="100" placeholder="Item name">
     <label for="md">Description</label><textarea class="inp" id="md" maxlength="2000" rows="3" placeholder="Optional"></textarea>
     <label>Properties <span class="m">(optional)</span></label><div id="attrs"></div><button class="ghost" id="aa">+ Add property</button>
     <label for="mt">Mint to (empty = your wallet)</label><input class="inp" id="mt" placeholder="0x…">
     <button class="gold big" id="mint">Mint NFT</button><div id="mstat" class="m"></div></div></section>
  </div><div><section class="card wide sticky"><h1>Preview</h1><div class="nft prev"><img id="pi" alt="" hidden><div><b id="pn">Untitled</b><span class="m" id="pc">No collection selected</span></div></div>
   <p class="m" style="font-size:13px">Needs a little UNM for gas: <a target="_blank" rel="noopener" href="https://unicrium.network/explorer/faucet.html">faucet</a>. Your creations: <a href="#creator/${esc(S.acct)}">profile</a>.</p></section></div></div>`;

  const drawCols = async () => {
    let l = []; try { l = await myCollections(); } catch (e) { $("#cl").innerHTML = `<div class="empty">Could not read your collections</div>`; return; }
    if (!CR.col && l.length) CR.col = l[0];
    $("#cl").innerHTML = l.length ? l.map((c) => `<label class="item colpick"><input type="radio" name="col" value="${esc(c.a)}" ${CR.col && same(CR.col.a, c.a) ? "checked" : ""}> <b>${esc(c.name)}</b> <span class="m">${esc(c.symbol)} · ${c.total}${c.max ? " / " + c.max : ""} minted</span></label>`).join("") : '<div class="empty">You have no collection yet. Create one below.</div>';
    if (!l.length) $("#newc").open = true;
    $$("[name=col]").forEach((r) => (r.onchange = () => { CR.col = l.find((c) => same(c.a, r.value)); preview(); }));
    preview();
  };
  const preview = () => { $("#pn").textContent = $("#mn").value || "Untitled"; $("#pc").textContent = CR.col ? `${CR.col.name} (${CR.col.symbol})` : "No collection selected"; };
  $("#mn").oninput = preview;
  $("#cc").onclick = async () => {
    const n = $("#cn").value.trim(), s = $("#cs").value.trim(), m = parseInt($("#cm").value || "0"), r = Math.round(parseFloat($("#cr").value || "0") * 100);
    if (!n || !s) return toast("Enter a name and a symbol", "bad");
    if (!(m >= 0) || !(r >= 0 && r <= 1000)) return toast("Check the supply and the royalty (0–10 %)", "bad");
    const rc = await tx(`Create collection ${n}`, () => new E.Contract(C.NFTFactory, NFAC_ABI, S.signer).createCollectionFull(n, s, m, 0, r, ""));
    if (!rc) return;
    const ev = new E.Interface(NFAC_ABI); const log = rc.logs.map((l) => { try { return ev.parseLog(l); } catch { return null; } }).find((x) => x && x.name === "CollectionCreated");
    CR.col = { a: ev && log ? log.args.collection : null, name: n, symbol: s }; $("#newc").open = false; drawCols();
  };
  const addAttr = (t = "", v = "") => { const d = document.createElement("div"); d.className = "attr"; d.innerHTML = `<input class="inp" placeholder="Trait, e.g. Color" maxlength="50" value="${esc(t)}"><input class="inp" placeholder="Value, e.g. Gold" maxlength="100" value="${esc(v)}"><button class="ghost" aria-label="Remove property">✕</button>`; d.querySelector("button").onclick = () => d.remove(); $("#attrs").appendChild(d); };
  $("#aa").onclick = () => addAttr();
  $("#cf").onchange = async () => {
    const f = $("#cf").files[0]; CR.file = f || null; CR.fileUrl = null; CR.svgText = null;
    if (!f) return;
    if (f.size > 5 * 1024 * 1024) { CR.file = null; return toast("The file is larger than 5 MB", "bad"); }
    if (!/^image\/(png|jpeg|gif|webp|svg\+xml)$/.test(f.type)) { CR.file = null; return toast("Use PNG, JPEG, GIF, WebP or SVG", "bad"); }
    $("#cft").textContent = `${f.name} · ${(f.size / 1024).toFixed(0)} KB`;
    const url = URL.createObjectURL(f); $("#pi").src = url; $("#pi").hidden = false;
    if (!$("#mn").value) { $("#mn").value = f.name.replace(/\.[^.]+$/, "").slice(0, 100); preview(); }
  };
  $("#mint").onclick = async () => {
    if (S.busy) return;
    const st = (t) => ($("#mstat").textContent = t);
    try {
      if (!CR.col || !CR.col.a) return toast("Choose or create a collection first", "bad");
      if (!CR.file) return toast("Choose an image first", "bad");
      const name = $("#mn").value.trim(); if (!name) return toast("Give the NFT a name", "bad");
      let to = $("#mt").value.trim() || S.acct; if (!E.isAddress(to)) return toast("The recipient is not an address", "bad");
      const attributes = $$("#attrs .attr").map((d) => { const [t, v] = d.querySelectorAll("input"); return { trait_type: t.value.trim(), value: v.value.trim() }; }).filter((a) => a.trait_type && a.value);
      const desc = $("#md").value.trim(), onchain = $("#co").checked;
      const bytes = new Uint8Array(await CR.file.arrayBuffer());
      if (onchain && CR.file.type !== "image/svg+xml") return toast("Only SVG images can be stored fully on chain", "bad");
      if (onchain && bytes.length > 24 * 1024) return toast("On-chain SVG must be 24 KB or less", "bad");
      // 1. upload the image (signed by the wallet; SVGs come back cleaned of scripts)
      st("Sign the upload in your wallet…");
      const h = await sha256(bytes), ts1 = nowTs();
      const sig1 = await S.signer.signMessage(`Dexrium NFT upload\nFile: ${h}\nWallet: ${S.acct}\nTime: ${ts1}`);
      st("Uploading the image…");
      const up = await mediaPost("/upload", { data: b64(bytes), address: S.acct, ts: ts1, signature: sig1 });
      let tokenURI;
      if (onchain) {
        const clean = await (await fetch(up.url)).text(); // the sanitised SVG
        const meta = { name, description: desc || undefined, image: "data:image/svg+xml;base64," + utf8b64(clean), attributes, dexrium: "Testnet simulation: no monetary value" };
        tokenURI = "data:application/json;base64," + utf8b64(JSON.stringify(meta));
      } else {
        const meta = { name, description: desc || undefined, image: up.url, attributes };
        const can = await mediaPost("/canonical", { metadata: meta });
        st("Sign the metadata in your wallet…");
        const ts2 = nowTs(), sig2 = await S.signer.signMessage(`Dexrium NFT metadata\nFile: ${can.sha256}\nWallet: ${S.acct}\nTime: ${ts2}`);
        tokenURI = (await mediaPost("/metadata", { metadata: meta, address: S.acct, ts: ts2, signature: sig2 })).tokenURI;
      }
      st("Confirm the mint in your wallet…");
      const rc = await tx(`Mint ${name}`, () => new E.Contract(CR.col.a, COL_ABI, S.signer).mint(to, tokenURI));
      if (!rc) return st("");
      const iface = new E.Interface(COL_ABI), ev = rc.logs.map((l) => { try { return iface.parseLog(l); } catch { return null; } }).find((x) => x && x.name === "Transfer");
      const id = ev ? Number(ev.args.tokenId) : null;
      st("Minted. Waiting for the market to index it…");
      for (let i = 0; i < 40 && id; i++) { try { const n = await api(`/nft/${CR.col.a.toLowerCase()}/${id}`); if (n && n.image) { location.hash = `#nft/${CR.col.a.toLowerCase()}/${id}`; return; } } catch {} await new Promise((r) => setTimeout(r, 1500)); }
      st(id ? `Minted #${id}. It will appear on the NFT tab shortly.` : "Minted.");
    } catch (e) { st(""); toast(esc(errText ? errText(e) : e.message), "bad", 9000); }
  };
  drawCols();
}

// ---- creator profile: collections made and NFTs owned
async function vCreator() {
  const who = (S.arg[0] || S.acct || "").toLowerCase();
  if (!E.isAddress(who)) { need("Creator profile"); $("#view").insertAdjacentHTML("afterbegin", SIM_NOTE); return; }
  $("#view").innerHTML = `${SIM_NOTE}<section class="card wide"><div class="hd"><h1>${same(who, S.acct || "") ? "Your profile" : "Creator " + esc(who.slice(0, 6) + "…" + who.slice(-4))}</h1>${same(who, S.acct || "") ? '<a class="gold btn" href="#create">Create NFTs</a>' : ""}</div>
   <p class="m">${xa(who)}</p><h2>Collections created</h2><div class="cols" id="pcols"><div class="empty">Loading…</div></div><h2>NFTs owned</h2><div class="grid" id="pown"><div class="empty">Loading…</div></div></section>`;
  try {
    const [c, o] = await Promise.all([api(`/creator/${who}`), api(`/nfts?owner=${who}&limit=96`)]);
    $("#pcols").innerHTML = c.collections.map((x) => `<button data-c="${esc(x.a)}">${x.image ? `<img src="${esc(x.image)}" alt="">` : ""}${esc(x.name)}<span class="m">${esc(x.symbol)} · ${x.items} item${x.items === 1 ? "" : "s"}</span></button>`).join("") || '<div class="empty">No collections created yet</div>';
    $$("#pcols [data-c]").forEach((b) => (b.onclick = () => { NS.c = b.dataset.c; NS.listed = false; NS.off = 0; location.hash = "#nfts"; }));
    $("#pown").innerHTML = o.nfts.map(card).join("") || '<div class="empty">No NFTs owned yet</div>';
  } catch { $("#pcols").innerHTML = '<div class="empty">Data unavailable right now</div>'; }
}
Object.assign(VIEWS, { create: vCreate, creator: vCreator });
// market.js routes before this file loads: route again for direct links to these pages
if (/^#(create|creator)(\/|$)/.test(location.hash)) route();
