"use strict";
// ---- AI: models running on people's own computers, paid per request in xUNM (testnet simulation)
// Uses helpers from shop.js (mj, xbal, xu, wrapModal, AUTH_TYPES, NOT_ENGLISH).
const AIAPI = "https://unicrium.network/ai";
const AI = { chat: [], model: "", max: 512 };
const AI_NOTE = `<div class="note"><b>Testnet simulation.</b> Answers come from AI models running on volunteers' own computers and are paid in xUNM, which has <b>no monetary value</b>. <b>The provider can read what you send</b>: do not send passwords, personal data or anything private. The gateway stores neither questions nor answers.</div>`;

async function aiWal() {
  const el = $("#aiw"); if (!el) return;
  if (!S.acct) { el.innerHTML = `<button class="gold" id="aicw">Connect wallet</button>`; $("#aicw").onclick = walletModal; return; }
  try {
    const b = await xbal(S.acct);
    el.innerHTML = `<span class="m">xUNM <b>${xu(b.xunm)}</b></span><button class="ghost" id="aiwr">Wrap UNM</button>`;
    $("#aiwr").onclick = () => wrapModal(true, b);
  } catch { el.innerHTML = ""; }
}
const pct = (a, b) => b ? Math.round((100 * a) / b) + "%" : "—";
async function vAI() {
  $("#view").innerHTML = `${AI_NOTE}<div class="ai-stats" id="ais"></div>
  <section class="card wide"><div class="hd"><h1>Ask a model</h1><div id="aiw" class="mk-w"></div></div>
   <div class="mk-fl"><select class="inp" id="aim" aria-label="Model"><option value="">Loading models…</option></select>
    <select class="inp" id="aix" aria-label="Longest answer"><option value="256">Short answer (256 tokens)</option><option value="512" selected>Medium answer (512 tokens)</option><option value="1024">Long answer (1024 tokens)</option></select></div>
   <div id="aic" class="ai-chat"></div>
   <textarea class="inp" id="aiq" rows="3" maxlength="8000" placeholder="Ask something, in English"></textarea>
   <div class="ai-act"><button class="gold" id="aigo">Get price</button><button class="ghost" id="aiclr">New conversation</button><span class="m" id="aist"></span></div>
   <p class="m mk-hint">You pay for the longest answer you allow: the price is shown before you pay, and you pay nothing if the provider fails. The conversation stays in this page only.</p></section>
  <section class="card wide"><h1>Providers</h1><div class="mk-scroll"><table><thead><tr><th>Provider</th><th>Models and price per 1000 tokens</th><th class="r">Answers</th><th class="r" title="Free arithmetic checks the gateway sends now and then">Checks passed</th><th class="r">Avg time</th><th class="r">Earned</th></tr></thead><tbody id="aip"><tr><td colspan="6"><div class="empty">Loading…</div></td></tr></tbody></table></div></section>
  <section class="card wide mk-how"><h2>Rent out your own AI model</h2>
   <p class="m">Run a model at home with <a target="_blank" rel="noopener" href="https://ollama.com">Ollama</a>, LM Studio or llama.cpp, connect it with one small program, and earn xUNM for every answer. Nothing to open on your router: the program connects out to Unicrium, and buyers never see your IP address.</p>
   <ol class="m ai-steps"><li>Install Ollama and pull a model, for example <code>ollama pull llama3.2:3b</code>.</li>
   <li>Install <a target="_blank" rel="noopener" href="https://nodejs.org">Node.js</a> 20 or newer, download <a target="_blank" rel="noopener" href="https://unicrium.network/downloads/ai/unicrium-ai-provider.mjs">unicrium-ai-provider.mjs</a> into a folder and run <code>npm install ethers ws</code> there.</li>
   <li>Start it: <code>LABEL="My PC" MODELS="llama3.2:3b=0.001" node unicrium-ai-provider.mjs</code>. The first start creates a wallet key in <code>provider.key</code>; your earnings go to that wallet.</li>
   <li>Give that wallet a little UNM from the <a target="_blank" rel="noopener" href="${C.explorer}faucet.html">faucet</a> (a new wallet needs some activity before it can provide). It then appears in the list above.</li></ol>
   <p class="m">You can read what buyers send: do not keep or share it. Answer checks keep everyone honest; a provider that answers wrong or not at all drops down the list. Developers and agents: the endpoint is OpenAI-compatible (<code>${AIAPI}/v1/chat/completions</code>) and is paid with x402; see the <a target="_blank" rel="noopener" href="https://unicrium.network/downloads/ai/">example and guide</a>.</p></section>`;
  aiWal(); drawChat();
  $("#aix").value = String(AI.max); $("#aix").onchange = (e) => (AI.max = +e.target.value);
  $("#aiclr").onclick = () => { AI.chat = []; drawChat(); };
  $("#aigo").onclick = ask;
  $("#aiq").onkeydown = (e) => { if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) ask(); };
  try {
    const [m, pr, st] = await Promise.all([mj(AIAPI + "/v1/models"), mj(AIAPI + "/providers"), mj(AIAPI + "/stats")]);
    const sel = $("#aim"); if (!sel) return;
    const list = m.b.data || [];
    sel.innerHTML = list.length ? list.map((x) => `<option value="${esc(x.id)}">${esc(x.id)} · from ${esc(x.min_price_per_1k_tokens)} xUNM/1k · ${x.providers} provider${x.providers === 1 ? "" : "s"}</option>`).join("") : `<option value="">No provider online right now</option>`;
    if (AI.model && list.some((x) => x.id === AI.model)) sel.value = AI.model;
    sel.onchange = (e) => (AI.model = e.target.value); AI.model = sel.value;
    const P = Array.isArray(pr.b) ? pr.b : [];
    $("#aip").innerHTML = P.length ? P.map((x) => `<tr><td><span class="ai-dot ${x.online ? "on" : ""}" title="${x.online ? "Online" : "Offline"}"></span>${esc(x.label || sa(x.address))}<div class="m" style="font-size:12px">${xa(x.address)}</div></td><td style="white-space:normal">${(x.models || []).map((y) => `<span class="tag">${esc(y.id)} · ${esc(y.price)}</span>`).join(" ")}</td><td class="r">${x.served}${x.failed ? ` <span class="m">(${x.failed} failed)</span>` : ""}</td><td class="r">${pct(x.checksPassed, x.checks)} <span class="m">of ${x.checks}</span></td><td class="r">${x.avgLatencyMs ? (x.avgLatencyMs / 1000).toFixed(1) + " s" : "—"}</td><td class="r">${xu(x.earned)} xUNM</td></tr>`).join("") : `<tr><td colspan="6"><div class="empty">No providers yet. Be the first: see below.</div></td></tr>`;
    const s = st.b; $("#ais").innerHTML = [["Providers online", s.providersOnline], ["Models", s.models], ["Answers paid", s.requests], ["Paid to providers", xu(s.volume || "0") + " xUNM"]].map(([a, b]) => `<div><span class="m">${a}</span><b>${esc(String(b ?? "—"))}</b></div>`).join("");
  } catch { const sel = $("#aim"); if (sel) sel.innerHTML = `<option value="">AI gateway unavailable</option>`; }
}
function drawChat() {
  const el = $("#aic"); if (!el) return;
  el.innerHTML = AI.chat.length ? AI.chat.map((m) => `<div class="ai-msg ${m.role}"><div class="ai-who">${m.role === "user" ? "You" : esc(m.model || "AI")}${m.meta ? ` <span class="m">· ${m.meta}</span>` : ""}</div><div class="ai-txt">${esc(m.content)}</div></div>`).join("") : `<div class="empty">Choose a model and ask a question.</div>`;
  el.scrollTop = el.scrollHeight;
}
let aiPending = null; // a priced request waiting for the user's "pay" click
async function ask() {
  if (!S.acct) return walletModal();
  const st = (t) => ($("#aist").textContent = t), btn = $("#aigo");
  const q = $("#aiq").value.trim(), model = $("#aim").value;
  if (!model) return st("No model available right now.");
  if (!q) return st("Write a question.");
  if (q && NOT_ENGLISH.test(q)) return st("Please write in English.");
  const messages = [...AI.chat.map((m) => ({ role: m.role, content: m.content })), { role: "user", content: q }];
  const body = JSON.stringify({ model, messages, max_tokens: AI.max });
  const post = (h = {}) => mj(AIAPI + "/v1/chat/completions", { method: "POST", headers: { "content-type": "application/json", ...h }, body });
  btn.disabled = true;
  try {
    if (!aiPending || aiPending.body !== body) { // step 1: get the price
      st("Asking for a price…");
      const { r, b } = await post();
      if (r.status !== 402) throw new Error(b.error?.message || "no price");
      const req = b.accepts[0];
      aiPending = { body, req, resource: b.resource };
      const prov = req.extra?.provider || req.payTo;
      btn.textContent = `Pay ${xu(req.amount, 6)} xUNM and send`; btn.disabled = false;
      st(`Provider ${sa(prov)}, covers up to ${req.extra?.tokensCovered || "?"} tokens.`);
      return;
    }
    // step 2: pay and send
    const { req, resource } = aiPending, have = (await xbal(S.acct)).xunm;
    if (have < BigInt(req.amount)) throw new Error(`You need ${xu(req.amount, 6)} xUNM and have ${xu(have)}. Use "Wrap UNM".`);
    st("Sign the payment in your wallet…"); await ensureChain();
    const t = tnow(), auth = { from: S.acct, to: req.payTo, value: req.amount, validAfter: String(t - 60), validBefore: String(t + 400), nonce: E.hexlify(E.randomBytes(32)) };
    const signature = await S.signer.signTypedData({ name: req.extra.name, version: req.extra.version, chainId: C.chainId, verifyingContract: req.asset }, AUTH_TYPES, auth);
    st("The provider is answering…");
    const { r, b } = await post({ "PAYMENT-SIGNATURE": btoa(JSON.stringify({ x402Version: 2, resource, accepted: req, payload: { authorization: auth, signature } })) });
    aiPending = null;
    if (!r.ok) throw new Error(b.error?.message || b.error || "failed");
    AI.chat.push({ role: "user", content: q }, { role: "assistant", content: b.choices[0].message.content, model, meta: `${xu(b.unicrium.paid, 6)} xUNM` });
    $("#aiq").value = ""; drawChat(); st(""); aiWal();
  } catch (e) { aiPending = null; st(e?.shortMessage || e?.message || String(e)); }
  btn.disabled = false; if (!aiPending) btn.textContent = "Get price";
}
document.addEventListener("input", (e) => { if (e.target.id === "aiq" || e.target.id === "aim" || e.target.id === "aix") { aiPending = null; const b = $("#aigo"); if (b) b.textContent = "Get price"; } });
Object.assign(VIEWS, { ai: vAI });
if (/^#ai(\/|$)/.test(location.hash)) route();
