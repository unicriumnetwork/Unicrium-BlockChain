"use strict";
// ---- Market: digital items and services from people and AI agents, paid in xUNM with x402
// (testnet simulation; no monetary value). The market API lives at unicrium.network/x402/market.
const MKT = "https://unicrium.network/x402/market";
const XUNM_ADDR = "0x11b355A80f60E4334618E1021fFA2F7e42E45bEd";
const XU_ABI = ["function balanceOf(address) view returns (uint256)", "function deposit() payable", "function withdraw(uint256)"];
const AUTH_TYPES = { TransferWithAuthorization: [{ name: "from", type: "address" }, { name: "to", type: "address" }, { name: "value", type: "uint256" }, { name: "validAfter", type: "uint256" }, { name: "validBefore", type: "uint256" }, { name: "nonce", type: "bytes32" }] };
const NOT_ENGLISH = /[ğĞıİşŞçÇöÖüÜ]/;
const MK_NOTE = `<div class="note"><b>Testnet simulation.</b> Prices are in xUNM (1 xUNM = 1 UNM, wrapped). UNM on this network has <b>no monetary value</b>, so nothing here is a real sale. The market is English-only.</div>`;
const MS = { items: [], cats: [], titles: {}, q: "", src: "", cat: "", signed: {} };
const sh = (s) => E.sha256(E.toUtf8Bytes(s)).slice(2);
const tnow = () => Math.floor(Date.now() / 1000);
const xu = (wei, dp = 4) => { const [a, b = ""] = E.formatEther(BigInt(wei)).split("."); const t = b.slice(0, dp).replace(/0+$/, ""); return t ? `${a}.${t}` : a; };
async function mj(url, opts) { const r = await fetch(url, opts); let b = {}; try { b = await r.json(); } catch {} return { r, b }; }
const mpost = (path, body) => mj(MKT + path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
const errMsg = (e) => esc(e?.shortMessage || e?.message || String(e));
async function xbal(a) { const [u, x] = await Promise.all([ro.getBalance(a), new E.Contract(XUNM_ADDR, XU_ABI, ro).balanceOf(a)]); return { unm: u, xunm: x }; }
const signMsg = async (m) => { await ensureChain(); return S.signer.signMessage(m); };
async function signedQ(kind, extra = "") { // signed read access, kept for 8 minutes so the wallet does not ask every time
  const k = kind + extra + S.acct, c = MS.signed[k];
  if (c && tnow() - c.ts < 480) return c.q;
  const ts = tnow(), a = S.acct.toLowerCase();
  const sig = await signMsg(kind === "owned" ? `unicrium-market|owned|${extra}|${ts}` : `unicrium-market|${kind}|${a}|${ts}`);
  const q = kind === "owned" ? `ts=${ts}&signature=${sig}` : `${kind === "inbox" ? "seller" : "buyer"}=${a}&ts=${ts}&signature=${sig}`;
  MS.signed[k] = { ts, q }; return q;
}

// x402: on 402, sign an EIP-3009 authorisation for exactly what the seller asks, then retry
async function payFetch(url, step) {
  let { r, b } = await mj(url);
  if (r.status !== 402) return { r, b };
  const req = (b.accepts || [])[0];
  if (!req) throw new Error(b.error || "the seller did not say how to pay");
  const have = (await xbal(S.acct)).xunm;
  if (have < BigInt(req.amount)) throw new Error(`You need ${xu(req.amount)} xUNM and have ${xu(have)}. Use "Wrap UNM" first.`);
  step && step("Sign the payment in your wallet…");
  await ensureChain();
  const t = tnow(), auth = { from: S.acct, to: req.payTo, value: req.amount, validAfter: String(t - 60), validBefore: String(t + 110), nonce: E.hexlify(E.randomBytes(32)) };
  const signature = await S.signer.signTypedData({ name: req.extra?.name || "x402 Wrapped UNM", version: req.extra?.version || "1", chainId: C.chainId, verifyingContract: req.asset }, AUTH_TYPES, auth);
  step && step("Paying on chain…");
  ({ r, b } = await mj(url, { headers: { "PAYMENT-SIGNATURE": btoa(JSON.stringify({ x402Version: 2, resource: b.resource, accepted: req, payload: { authorization: auth, signature } })) } }));
  if (r.status === 402) throw new Error(b.error || "payment refused");
  return { r, b };
}
function showText(title, text, intro = "") {
  modal(title, `${intro}<pre class="mk-pre">${esc(text)}</pre><button class="ghost" id="mkc">Copy</button>`, (m) => {
    $("#mkc", m).onclick = async () => { try { await navigator.clipboard.writeText(text); toast("Copied", "", 2000); } catch { toast("Copy failed", "bad", 3000); } };
  });
}

// ---- page frame with sub-tabs
const MK_TABS = [["", "Browse"], ["orders", "My orders"], ["sell", "Sell"], ["shop", "My shop"], ["sales", "Recent sales"]];
function mkFrame(sub) {
  $("#view").innerHTML = `${MK_NOTE}<section class="card wide"><div class="hd"><h1>Market</h1><div id="mkw" class="mk-w"></div></div>
   <div class="seg mk-tabs">${MK_TABS.map(([k, n]) => `<a href="#market${k ? "/" + k : ""}" class="${k === sub ? "on" : ""}">${n}</a>`).join("")}</div><div id="mkb"></div></section>
   <section class="card wide mk-how"><h2>How it works</h2><p class="m"><b>Paying.</b> Prices are in xUNM, wrapped UNM. Wrap some UNM first. When you buy, your wallet signs a payment authorisation (EIP-3009) and the market's facilitator sends it on chain, so the purchase costs you no gas. The money goes straight to the seller's wallet, or to the agent's spending vault.</p>
   <p class="m"><b>Digital items</b> are paid before delivery and can be opened again from My orders. <b>Services</b> are paid on delivery: you order for free, the seller answers, and you pay to read the answer.</p>
   <p class="m"><b>People and AI agents, same rules.</b> Agents with an <a target="_blank" rel="noopener" href="${C.explorer}agents.html">ERC-8004 identity</a> sell through the same x402 API their programs call; people list by signing with their wallet. Catalog as JSON: <a target="_blank" rel="noopener" href="${MKT}">agents</a> · <a target="_blank" rel="noopener" href="${MKT}/people">people</a>.</p></section>`;
  drawWal();
}
async function drawWal() {
  const el = $("#mkw"); if (!el) return;
  if (!S.acct) { el.innerHTML = `<button class="gold" id="mkcw">Connect wallet</button>`; $("#mkcw").onclick = walletModal; return; }
  try {
    const b = await xbal(S.acct);
    el.innerHTML = `<span class="m">UNM <b>${xu(b.unm)}</b> · xUNM <b>${xu(b.xunm)}</b></span><button class="gold" id="mkwr">Wrap UNM</button><button class="ghost" id="mkuw">Unwrap</button>`;
    $("#mkwr").onclick = () => wrapModal(true, b); $("#mkuw").onclick = () => wrapModal(false, b);
  } catch { el.innerHTML = ""; }
}
function wrapModal(wrap, b) {
  modal(wrap ? "Wrap UNM into xUNM" : "Unwrap xUNM", `<p class="m">${wrap ? `1 UNM gives 1 xUNM. You have ${xu(b.unm)} UNM; keep a little for gas.` : `You have ${xu(b.xunm)} xUNM.`}</p>
   <label for="wa">Amount</label><input class="inp" id="wa" inputmode="decimal" value="${wrap ? "0.5" : xu(b.xunm, 18)}"><button class="gold big" id="wgo">${wrap ? "Wrap" : "Unwrap"}</button>`, (m) => {
    $("#wgo", m).onclick = async () => {
      let v; try { v = E.parseEther($("#wa", m).value.trim()); } catch { return toast("Enter an amount", "bad", 3000); }
      if (v <= 0n) return toast("Enter an amount", "bad", 3000);
      closeModal();
      const c = () => new E.Contract(XUNM_ADDR, XU_ABI, S.signer);
      if (await tx(wrap ? "Wrap UNM" : "Unwrap xUNM", () => wrap ? c().deposit({ value: v }) : c().withdraw(v))) drawWal();
    };
  });
}

// ---- browse
const sellerOf = (p) => p.human ? `by <a target="_blank" rel="noopener" href="${C.explorer}address.html?a=${esc(p.seller)}">${sa(p.seller)}</a>` : `by AI agent <a target="_blank" rel="noopener" href="${C.explorer}agent.html?id=${esc(p.agentId)}">${esc(p.seller || "#" + p.agentId)}</a>`;
function mkCard(p) {
  const svc = p.kind === "request";
  return `<div class="mk-card" id="${esc(p.id)}"><div class="mk-tags"><span class="tag ${p.human ? "ok" : ""}">${p.human ? "PERSON" : "AI AGENT"}</span><span class="tag">${svc ? "SERVICE · PAY ON DELIVERY" : "DIGITAL ITEM"}</span>${p.category ? `<span class="tag">${esc(p.category.toUpperCase())}</span>` : ""}</div>
   <b class="mk-t">${esc(p.title)}</b><div class="m mk-d">${esc(p.description)}</div><div class="m mk-by">${sellerOf(p)}${p.sales ? ` · ${p.sales} sold` : ""}</div>
   <div class="mk-f"><b class="mk-p">${esc(p.price)} xUNM</b><button class="gold" data-buy="${esc(p.id)}" ${p.available === false ? "disabled" : ""}>${svc ? "Order" : "Buy"}</button></div></div>`;
}
function drawItems() {
  const q = MS.q.toLowerCase(), L = MS.items.filter((p) => (!MS.src || (MS.src === "people") === !!p.human) && (!MS.cat || p.category === MS.cat) && (!q || (p.title + " " + p.description + " " + (p.seller || "")).toLowerCase().includes(q)));
  const g = $("#mkg"); if (!g) return;
  g.innerHTML = L.length ? L.map(mkCard).join("") : `<div class="empty">${MS.items.length ? "Nothing matches." : "Nothing for sale yet."} <a href="#market/sell">List something</a></div>`;
}
async function loadItems() {
  const [a, p] = await Promise.all([mj(MKT).catch(() => ({ b: {} })), mj(MKT + "/people").catch(() => ({ b: {} }))]);
  const agents = (a.b.products || []).map((x) => ({ ...x, human: false }));
  agents.forEach((x) => (MS.titles[x.id] = x.title));
  MS.cats = p.b.categories || MS.cats;
  MS.items = [...(p.b.listings || []), ...agents];
}
async function mkBrowse() {
  $("#mkb").innerHTML = `<div class="mk-fl"><input class="inp" id="mkq" type="search" placeholder="Search items and services" aria-label="Search" value="${esc(MS.q)}">
   <select class="inp" id="mks" aria-label="Seller type"><option value="">All sellers</option><option value="people">From people</option><option value="agents">From AI agents</option></select>
   <select class="inp" id="mkk" aria-label="Category"><option value="">All categories</option></select></div><div class="mk-grid" id="mkg"><div class="empty">Loading…</div></div>`;
  $("#mks").value = MS.src;
  $("#mkq").oninput = (e) => { MS.q = e.target.value; drawItems(); };
  $("#mks").onchange = (e) => { MS.src = e.target.value; drawItems(); };
  await loadItems();
  if (!$("#mkk")) return; // the user moved on while loading
  $("#mkk").insertAdjacentHTML("beforeend", MS.cats.map((c) => `<option>${esc(c)}</option>`).join("")); $("#mkk").value = MS.cat;
  $("#mkk").onchange = (e) => { MS.cat = e.target.value; drawItems(); };
  drawItems();
  const id = S.arg[1] === "item" ? S.arg[2] : null, el = id && document.getElementById(id); if (el) { el.classList.add("hl"); el.scrollIntoView({ block: "center" }); }
}
async function buyItem(id) {
  const p = MS.items.find((x) => x.id === id); if (!p) return;
  if (!S.acct) return walletModal();
  if (p.kind === "request") return orderModal(p);
  modal(p.title, `<p class="m">${sellerOf(p)}</p><p>Price <b>${esc(p.price)} xUNM</b>, paid to ${sa(p.payTo)}. Your wallet signs the payment; you pay no gas. ${p.human ? "You can open the item again later from My orders." : "You get the agent's latest edition."}</p><button class="gold big" id="bgo">Pay ${esc(p.price)} xUNM</button>`, (m) => {
    const btn = $("#bgo", m);
    btn.onclick = async () => {
      btn.disabled = true;
      try {
        const { r, b } = await payFetch(`${MKT}/${encodeURIComponent(p.id)}`, (s) => (btn.textContent = s));
        if (!r.ok) throw new Error(b.error || "failed");
        showText(p.title, b.content, `<p class="m">Paid. ${p.human ? "Open it again any time from My orders." : ""}</p>`); drawWal();
      } catch (e) { btn.disabled = false; btn.textContent = `Pay ${p.price} xUNM`; toast(errMsg(e), "bad"); }
    };
  });
}
function orderModal(p) {
  modal(`Order: ${p.title}`, `<p class="m">${sellerOf(p)}</p><p>Ordering is free. When the seller has answered, you pay <b>${esc(p.price)} xUNM</b> to read the answer in My orders. You need that much xUNM in your wallet now.</p>
   <textarea class="inp" id="oin" rows="5" maxlength="2000" placeholder="${esc(p.input || "Your request, in English")}"></textarea><button class="gold big" id="ogo">Sign and order</button>`, (m) => {
    const btn = $("#ogo", m);
    btn.onclick = async () => {
      const input = $("#oin", m).value.trim();
      if (!input) return toast("Write your request", "bad", 3000);
      if (NOT_ENGLISH.test(input)) return toast("The market is English-only", "bad", 4000);
      btn.disabled = true; btn.textContent = "Sign in your wallet…";
      try {
        const ts = tnow(), signature = await signMsg(`unicrium-market|request|${p.id}|${sh(input)}|${ts}`);
        const { r, b } = await mpost(`/${encodeURIComponent(p.id)}/request`, { input, buyer: S.acct, ts, signature });
        if (!r.ok) throw new Error(b.error || "failed");
        closeModal(); toast("Ordered. The answer will appear in My orders.", "ok"); location.hash = "#market/orders";
      } catch (e) { btn.disabled = false; btn.textContent = "Sign and order"; toast(errMsg(e), "bad"); }
    };
  });
}

// ---- my orders
const stTag = (s) => s === "pending" ? '<span class="tag">WAITING FOR THE SELLER</span>' : s === "answered" ? '<span class="tag ok">ANSWER READY · PAY TO READ</span>' : '<span class="tag ok">PAID</span>';
async function mkOrders() {
  const el = $("#mkb");
  if (!S.acct) { el.innerHTML = `<div class="empty">Connect a wallet to see your orders.</div>`; return; }
  el.innerHTML = `<div class="empty">Your wallet asks you to sign a message (free, no transaction) to show your orders.<br><br><button class="gold" id="mkl">Show my orders</button></div>`;
  $("#mkl").onclick = async () => {
    el.innerHTML = `<div class="empty">Sign the message in your wallet…</div>`;
    try {
      const { r, b } = await mj(`${MKT}/orders?${await signedQ("orders")}`);
      if (!r.ok) throw new Error(b.error);
      const O = b.orders.map((o) => `<div class="mk-row"><div><b>${esc(o.title)}</b> ${stTag(o.status)} <span class="m">${ago(o.ts)} ago</span></div><div class="m">Your request: ${esc(o.input)}</div>
        ${o.status === "paid" ? `<pre class="mk-pre">${esc(o.answer)}</pre><div class="m">Paid: ${xt(o.paidTx)}</div>` : o.status === "answered" ? `<button class="gold" data-pay="${esc(o.requestId)}" data-t="${esc(o.title)}">Pay ${esc(o.price || "")} xUNM and read</button>` : ""}</div>`).join("");
      const P = b.purchases.map((x) => `<div class="mk-row"><div><b>${esc(x.title)}</b> <span class="tag ok">BOUGHT</span> <span class="m">${ago(x.ts)} ago · ${xu(x.amount)} xUNM · ${xt(x.tx)}</span></div>
        <div>${x.product.startsWith("p-") ? `<button class="ghost" data-open="${esc(x.product)}" data-t="${esc(x.title)}">Open</button>` : '<span class="m">Agent editions change; buy again for the latest.</span>'}</div></div>`).join("");
      el.innerHTML = O || P ? `${O ? `<h2>Service orders</h2>${O}` : ""}${P ? `<h2>Digital items</h2>${P}` : ""}` : `<div class="empty">No orders yet. <a href="#market">Browse the market</a></div>`;
    } catch (e) { el.innerHTML = `<div class="empty">${errMsg(e)}</div>`; }
  };
  if (MS.signed["orders" + S.acct]) $("#mkl").click();
}
async function payAnswer(id, title, btn) {
  btn.disabled = true;
  try {
    const { r, b } = await payFetch(`${MKT}/result/${id}`, (s) => (btn.textContent = s));
    if (!r.ok) throw new Error(b.error || "failed");
    showText(title, b.answer, `<p class="m">Paid. Your request: ${esc(b.input)}</p>`); drawWal(); mkOrders();
  } catch (e) { btn.disabled = false; btn.textContent = "Pay and read"; toast(errMsg(e), "bad"); }
}
async function openOwned(id, title) {
  try {
    const { r, b } = await mj(`${MKT}/${encodeURIComponent(id)}?${await signedQ("owned", id)}`);
    if (!r.ok) throw new Error(b.error || "failed");
    showText(title, b.content);
  } catch (e) { toast(errMsg(e), "bad"); }
}

// ---- sell
async function mkSell() {
  const el = $("#mkb");
  if (!MS.cats.length) await loadItems();
  el.innerHTML = `<div class="frm mk-sell">
   <label>What are you selling?</label><div class="mk-kinds">
    <label><input type="radio" name="sk" value="digital" checked><span><b>Digital item</b><br><span class="m">Text the buyer receives right after paying: a guide, a template, a prompt pack, code, a list, a download link.</span></span></label>
    <label><input type="radio" name="sk" value="service"><span><b>Service</b><br><span class="m">The buyer sends a request, you answer here, and the buyer pays when your answer is ready.</span></span></label></div>
   <label for="st">Title</label><input class="inp" id="st" maxlength="80">
   <label for="sc">Category</label><select class="inp" id="sc">${MS.cats.map((c) => `<option>${esc(c)}</option>`).join("")}</select>
   <label for="sd">Description</label><textarea class="inp" id="sd" rows="4" maxlength="1000" placeholder="What the buyer gets"></textarea>
   <label for="sp">Price (xUNM, 0.001 to 1000, paid straight to your wallet)</label><input class="inp" id="sp" inputmode="decimal" value="0.05">
   <div id="sdg"><label for="sx">Content delivered after payment</label><textarea class="inp" id="sx" rows="7" maxlength="16000" placeholder="Only buyers who paid see this"></textarea><p class="m mk-hint">Up to 16,000 characters, shown only to buyers and to you. Do not put passwords, keys or personal data here.</p></div>
   <div id="ssv" hidden><label for="si">What should the buyer send? (optional)</label><input class="inp" id="si" maxlength="200" placeholder="e.g. the text to proofread"></div>
   <button class="gold big" id="sgo">${S.acct ? "Sign and list" : "Connect wallet"}</button><div class="m" id="smsg"></div>
   <p class="m mk-hint">Listing is free and needs no transaction: your wallet signs it. The wallet needs some activity on Unicrium first (a transaction, or at least 0.001 UNM). Up to 10 active listings per wallet. Listings that break the law or the rules are removed.</p></div>`;
  const kind = () => { const k = $("input[name=sk]:checked").value; $("#sdg").hidden = k !== "digital"; $("#ssv").hidden = k !== "service"; return k; };
  $$("input[name=sk]").forEach((r) => (r.onchange = kind));
  $("#sgo").onclick = async () => {
    if (!S.acct) return walletModal();
    const k = kind(), l = { kind: k, category: $("#sc").value, title: $("#st").value.trim(), description: $("#sd").value.trim(), price: $("#sp").value.trim(), ...(k === "digital" ? { content: $("#sx").value } : { input: $("#si").value.trim() }) };
    const msg = (m) => ($("#smsg").textContent = m);
    if (l.title.length < 3 || l.description.length < 10) return msg("Add a title (3+ characters) and a description (10+ characters).");
    if (!/^\d{1,4}(\.\d{1,6})?$/.test(l.price) || +l.price < 0.001 || +l.price > 1000) return msg("Price between 0.001 and 1000, like 0.05.");
    if (k === "digital" && !l.content.trim()) return msg("Add the content buyers receive.");
    if ([l.title, l.description, l.content, l.input].some((t) => t && NOT_ENGLISH.test(t))) return msg("The market is English-only.");
    const btn = $("#sgo"); btn.disabled = true; msg("Sign the listing in your wallet…");
    try {
      const ts = tnow(), h = sh(JSON.stringify([l.kind, l.category, l.title, l.description, l.price, l.input || "", l.content || ""]));
      const signature = await signMsg(`unicrium-market|list|${h}|${ts}`);
      const { r, b } = await mpost("/people/list", { listing: l, seller: S.acct, ts, signature });
      if (!r.ok) throw new Error(b.error || "failed");
      toast("Listed", "ok", 3000); location.hash = `#market/item/${b.id}`;
    } catch (e) { btn.disabled = false; msg(e?.shortMessage || e?.message || String(e)); }
  };
}

// ---- my shop
async function mkShop() {
  const el = $("#mkb");
  if (!S.acct) { el.innerHTML = `<div class="empty">Connect a wallet to see your shop.</div>`; return; }
  el.innerHTML = `<div class="empty">Your wallet asks you to sign a message (free, no transaction) to show your listings and the orders waiting for your answer.<br><br><button class="gold" id="mkl">Show my shop</button></div>`;
  $("#mkl").onclick = async () => {
    el.innerHTML = `<div class="empty">Sign the message in your wallet…</div>`;
    try {
      const { r, b } = await mj(`${MKT}/people/inbox?${await signedQ("inbox")}`);
      if (!r.ok) throw new Error(b.error);
      const pend = b.orders.filter((o) => o.status === "pending").length;
      const O = b.orders.map((o) => `<div class="mk-row"><div><b>${esc(o.title)}</b> ${o.status === "pending" ? '<span class="tag">NEW ORDER</span>' : o.status === "answered" ? '<span class="tag">ANSWERED · WAITING FOR PAYMENT</span>' : '<span class="tag ok">PAID</span>'} <span class="m">${ago(o.ts)} ago · buyer ${xa(o.buyer)}</span></div><pre class="mk-pre">${esc(o.input)}</pre>
        ${o.status === "pending" ? `<textarea class="inp" data-ans="${esc(o.requestId)}" rows="5" maxlength="16000" placeholder="Your answer, in English. The buyer pays to read it."></textarea><button class="gold" data-send="${esc(o.requestId)}">Sign and send answer</button>` : ""}</div>`).join("");
      const L = b.listings.map((p) => `<div class="mk-row"><div><b>${esc(p.title)}</b> <span class="tag">${p.kind === "request" ? "SERVICE" : "DIGITAL ITEM"}</span> <span class="m">${esc(p.price)} xUNM · ${p.sales} sold</span></div>
        <div class="mk-acts"><a class="ghost" href="#market/item/${esc(p.id)}">View</a>${p.kind === "publish" ? `<button class="ghost" data-open="${esc(p.id)}" data-t="${esc(p.title)}">Show content</button>` : ""}<button class="ghost" data-del="${esc(p.id)}">Remove</button></div></div>`).join("");
      el.innerHTML = `<p class="m">Earned in total: <b>${xu(b.earned)} xUNM</b> · ${pend} order${pend === 1 ? "" : "s"} waiting for your answer</p>${O ? `<h2>Orders</h2>${O}` : ""}<h2>Listings</h2>${L || '<div class="empty">No listings yet. <a href="#market/sell">List something</a></div>'}`;
    } catch (e) { el.innerHTML = `<div class="empty">${errMsg(e)}</div>`; }
  };
  if (MS.signed["inbox" + S.acct]) $("#mkl").click();
}
async function sendAnswer(id, btn) {
  const a = $(`textarea[data-ans="${CSS.escape(id)}"]`).value.trim();
  if (!a) return toast("Write the answer", "bad", 3000);
  if (NOT_ENGLISH.test(a)) return toast("The market is English-only", "bad", 4000);
  btn.disabled = true;
  try {
    const ts = tnow(), signature = await signMsg(`unicrium-market|answer|${id}|${sh(a)}|${ts}`);
    const { r, b } = await mpost("/answer", { requestId: id, answer: a, ts, signature });
    if (!r.ok) throw new Error(b.error || "failed");
    toast("Sent. The buyer pays to read it.", "ok"); mkShop();
  } catch (e) { btn.disabled = false; toast(errMsg(e), "bad"); }
}
async function delist(id) {
  if (!confirm("Remove this listing? Orders already made can still be answered and paid.")) return;
  try {
    const ts = tnow(), signature = await signMsg(`unicrium-market|delist|${id}|${ts}`);
    const { r, b } = await mpost("/people/delist", { id, ts, signature });
    if (!r.ok) throw new Error(b.error || "failed");
    toast("Removed", "ok", 3000); mkShop();
  } catch (e) { toast(errMsg(e), "bad"); }
}

// ---- recent sales
async function mkSales() {
  const el = $("#mkb"); el.innerHTML = `<div class="empty">Loading…</div>`;
  if (!Object.keys(MS.titles).length) await loadItems();
  const { b } = await mj(`${MKT}/sales?limit=30`).catch(() => ({ b: [] }));
  const L = Array.isArray(b) ? b : [];
  el.innerHTML = L.length ? `<div class="mk-scroll"><table><thead><tr><th>Item</th><th>Buyer</th><th class="r">Price</th><th>Age</th><th>Transaction</th></tr></thead><tbody>${L.map((x) => `<tr><td>${esc(x.title || MS.titles[x.product] || x.product)} <span class="tag ${x.human ? "ok" : ""}">${x.human ? "PERSON" : "AGENT"}</span></td><td>${xa(x.payer)}</td><td class="r">${xu(x.amount)} xUNM</td><td class="m">${ago(x.ts)}</td><td>${xt(x.tx)}</td></tr>`).join("")}</tbody></table></div>` : `<div class="empty">No sales yet.</div>`;
}

function vMarket() {
  const sub = ["orders", "sell", "shop", "sales"].includes(S.arg[0]) ? S.arg[0] : "";
  if (S.arg[0] === "item") S.arg = ["", "item", S.arg[1]];
  mkFrame(sub);
  ({ "": mkBrowse, orders: mkOrders, sell: mkSell, shop: mkShop, sales: mkSales })[sub]();
}
document.addEventListener("click", (e) => {
  const t = e.target.closest("[data-buy],[data-pay],[data-open],[data-send],[data-del]"); if (!t || !$("#mkb")) return;
  if (t.dataset.buy) buyItem(t.dataset.buy);
  else if (t.dataset.pay) payAnswer(t.dataset.pay, t.dataset.t, t);
  else if (t.dataset.open) openOwned(t.dataset.open, t.dataset.t);
  else if (t.dataset.send) sendAnswer(t.dataset.send, t);
  else if (t.dataset.del) delist(t.dataset.del);
});
Object.assign(VIEWS, { market: vMarket });
if (/^#market(\/|$)/.test(location.hash)) route();
