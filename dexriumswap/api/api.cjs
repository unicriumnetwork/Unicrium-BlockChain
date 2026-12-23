// Chain indexer + read-only HTTP API for Dexrium (tokens, candles, holders, NFTs).
const {X,fs,D,prov,sleep}=require("./lib.cjs"),http=require("http"),zlib=require("zlib");
const p=prov(),dex=JSON.parse(fs.readFileSync(D+"/deployed.json")),SNAP="/var/lib/dexrium-api/snap.json.gz";
const lc=s=>s.toLowerCase(),W=lc(dex.WUNM),F=lc(dex.Factory),T=s=>X.id(s);
const EV={tr:T("Transfer(address,address,uint256)"),sync:T("Sync(uint112,uint112)"),swap:T("Swap(address,uint256,uint256,uint256,uint256,address)"),pc:T("PairCreated(address,address,address,uint256)"),li:T("Listed(address,uint256,address,uint256)"),ca:T("Canceled(address,uint256,address)"),so:T("Sold(address,uint256,address,address,uint256)"),lock:T("LPLocked(uint256,address,address,uint256,uint256)"),cc:T("CollectionCreated(address,address,string,string)")};
let st={next:690,tk:{},pr:{},nft:{},col:{},sales:[],feed:[],nTrades:0,vol:0};
const state=()=>{try{return JSON.parse(fs.readFileSync(D+"/state.json"))}catch{return{tokens:{},nft:{},c:{}}}};
let S=state(),meta={},mk="",market;const refreshMeta=()=>{S=state();meta={};for(const t of Object.values(S.tokens))if(t.a)meta[lc(t.a)]=t;market=lc(S.c.Market||"0x");for(const[slug,c]of Object.entries(S.nft||{}))if(!st.col[lc(c.a)])st.col[lc(c.a)]={slug,name:c.name,symbol:c.symbol,a:c.a,vol:0,sales:0}};
refreshMeta();setInterval(refreshMeta,5000);
const ad=t=>"0x"+t.slice(26),word=(d,i)=>BigInt("0x"+d.slice(2+i*64,66+i*64)),num=v=>Number(v)/1e18;
const tok=a=>st.tk[a]||(st.tk[a]={a,h:{},tf:[],tr:[],c:[],rT:"0",rU:"0",p:0,p0:0,n:0,vol:0,locked:0,unlock:0,txs:0});
const EABI=new X.Interface(["function name() view returns(string)","function symbol() view returns(string)","function balanceOf(address) view returns(uint256)","function totalSupply() view returns(uint256)"]);
async function call(a,f,args=[]){return EABI.decodeFunctionResult(f,await p.call({to:a,data:EABI.encodeFunctionData(f,args)}))[0]}
// Holders of tokens outside the simulation (WUNM, LP tokens, tokens people made themselves).
function gxfer(a,from,to,data){let v;try{v=BigInt(data)}catch{return}st.gx=st.gx||{};const g=st.gx[a]||(st.gx[a]={h:{},n:0,c:{}});g.c=g.c||{};if(to!==X.ZeroAddress)g.c[to]=1;
 if(from!==X.ZeroAddress)g.h[from]=String(BigInt(g.h[from]||0)-v);if(to!==X.ZeroAddress)g.h[to]=String(BigInt(g.h[to]||0)+v);for(const x of[from,to])if(g.h[x]!==undefined&&BigInt(g.h[x])<=0n)delete g.h[x];g.n++}
// One pass over the transactions made before gx tracking started (hashes from the explorer database).
async function backfill(){
 const F="/var/lib/dexrium-api/backfill.txt";if(!fs.existsSync(F)||st.bfDone)return;
 const hs=fs.readFileSync(F,"utf8").split("\n").filter(Boolean);st.bf=st.bf||0;console.log("backfill from",st.bf,"of",hs.length);
 for(let i=st.bf;i<hs.length;i+=40){const rs=await Promise.all(hs.slice(i,i+40).map(async h=>{for(let k=0;k<6;k++){try{const r=await p.send("eth_getTransactionReceipt",[h]);if(r)return r}catch{}await sleep(300*(k+1))}console.log("backfill: no receipt",h);return null}));
  for(const r of rs){if(!r||Number(r.status)!==1||Number(r.blockNumber)>=st.gxFrom)continue;for(const l of r.logs){const a=lc(l.address);if(l.topics[0]===EV.tr&&l.topics.length===3&&!meta[a]&&!st.tk[a])gxfer(a,lc(ad(l.topics[1])),lc(ad(l.topics[2])),l.data)}}
  st.bf=i+40;if(i%4000===0)console.log("backfill",i);await sleep(5)}
 st.bfDone=true;console.log("backfill done");saveSnap()}
function xfer(t,from,to,v,tx,b,ts){if(from!==X.ZeroAddress)t.h[from]=String(BigInt(t.h[from]||0)-v);if(to!==X.ZeroAddress)t.h[to]=String(BigInt(t.h[to]||0)+v);for(const x of[from,to])if(t.h[x]!==undefined&&BigInt(t.h[x])<=0n)delete t.h[x];t.txs++;t.tf.unshift([tx,ts,from,to,num(v),b]);if(t.tf.length>50)t.tf.length=50}
function candle(t,ts,price,u){const m=ts-ts%60,l=t.c[t.c.length-1];if(l&&l[0]===m){l[2]=Math.max(l[2],price);l[3]=Math.min(l[3],price);l[4]=price;l[5]+=u}else{const o=l?l[4]:(t.p0||price);t.c.push([m,o,Math.max(o,price),Math.min(o,price),price,u]);if(t.c.length>1500)t.c.splice(0,t.c.length-1500)}}
async function log(l,tx,b,ts){const a=lc(l.address),t0=l.topics[0];
 if(a===NFAC&&t0===EV.cc){colCreated(l,tx,ts);return}
 if(t0===EV.tr&&l.topics.length===3){const t=meta[a]?tok(a):st.tk[a];if(t)xfer(t,lc(ad(l.topics[1])),lc(ad(l.topics[2])),BigInt(l.data),tx.hash,b,ts);else gxfer(a,lc(ad(l.topics[1])),lc(ad(l.topics[2])),l.data);return}
 if(t0===EV.tr&&l.topics.length===4){const c=st.col[a];if(c){const id=Number(l.topics[3]),k=a+":"+id,n=st.nft[k]||(st.nft[k]={c:a,id,hist:[]});n.o=lc(ad(l.topics[2]));if(c.dyn&&!n.meta&&id<=5000)uriQ.add(k);if(n.l&&n.l[0]!==n.o)n.l=null;n.hist.unshift([ad(l.topics[1])===X.ZeroAddress?"Mint":"Transfer",tx.hash,ts,lc(ad(l.topics[1])),n.o,0]);if(n.hist.length>20)n.hist.length=20}return}
 if(t0===EV.pc&&a===F){const x=lc(ad(l.topics[1])),y=lc(ad(l.topics[2])),pr="0x"+l.data.slice(26,66);const t=x===W?y:y===W?x:null;if(t){const k=tok(t);k.pair=lc(pr);k.t0=t<W;k.tx0=tx.hash;k.cr=ts;k.creator=lc(tx.from);st.pr[lc(pr)]=t;if(!meta[t]&&!k.name){try{k.name=String(await call(t,"name")).slice(0,40);k.symbol=String(await call(t,"symbol")).slice(0,14)}catch{}}}return}
 const pt=st.pr[a];if(pt){const t=st.tk[pt];
  if(t0===EV.sync){const r0=word(l.data,0),r1=word(l.data,1);t.rT=String(t.t0?r0:r1);t.rU=String(t.t0?r1:r0);t.p=Number(t.rU)/Number(t.rT);if(!t.p0)t.p0=t.p}
  else if(t0===EV.swap){const w=[0,1,2,3].map(i=>word(l.data,i)),tin=t.t0?w[0]:w[1],uin=t.t0?w[1]:w[0],tout=t.t0?w[2]:w[3],uout=t.t0?w[3]:w[2],buy=uin>tin*0n&&uout===0n,u=num(buy?uin:uout),q=num(buy?tout:tin);t.n++;t.vol+=u;st.nTrades++;st.vol+=u;const r=[tx.hash,ts,buy?1:0,q,u,t.p,lc(tx.from),b];t.tr.unshift(r);if(t.tr.length>80)t.tr.length=80;st.feed.unshift([pt,...r]);if(st.feed.length>60)st.feed.length=60;candle(t,ts,t.p,u)}return}
 if(t0===EV.lock&&a===lc(dex.Locker)){const t=st.pr[lc(ad(l.topics[2]))];if(t){st.tk[t].locked=1;st.tk[t].unlock=Number(word(l.data,1));st.tk[t].lockTx=tx.hash}return}
 if(a===market){const c=lc(ad(l.topics[1])),id=Number(l.topics[2]),k=c+":"+id,n=st.nft[k]||(st.nft[k]={c,id,hist:[]}),sl=lc(ad(l.topics[3]));if(t0===EV.li){const pr=num(word(l.data,0));n.l=[sl,pr,String(word(l.data,0))];n.hist.unshift(["List",tx.hash,ts,sl,"",pr])}else if(t0===EV.ca){n.l=null;n.hist.unshift(["Cancel",tx.hash,ts,sl,"",0])}else if(t0===EV.so){const pr=num(word(l.data,1)),by="0x"+l.data.slice(26,66);n.l=null;n.last=pr;n.hist.unshift(["Sale",tx.hash,ts,sl,lc(by),pr]);st.sales.unshift([c,id,tx.hash,ts,sl,lc(by),pr]);if(st.sales.length>200)st.sales.length=200;const co=st.col[c];if(co){co.vol+=pr;co.sales++}}if(n.hist.length>20)n.hist.length=20}}
let head=0;async function loop(){for(;;){try{head=Number(await p.send("eth_blockNumber",[]));while(st.next<=head){const b=await p.send("eth_getBlockByNumber",[X.toQuantity(st.next),true]);if(!b)break;const rs=await Promise.all(b.transactions.map(t=>p.send("eth_getTransactionReceipt",[t.hash])));if(rs.some(r=>!r))throw new Error("receipt");if(b.transactions.length)refreshIfNew(b);const ts=Number(b.timestamp);for(let i=0;i<rs.length;i++)if(Number(rs[i].status)===1)for(const l of rs[i].logs)await log(l,b.transactions[i],st.next,ts);st.next++}}catch(e){console.log("loop",e.message.slice(0,120));await sleep(1500)}await sleep(700)}}
let lastM=0;function refreshIfNew(){if(Date.now()-lastM>2500){lastM=Date.now();refreshMeta()}}
async function saveSnap(){try{fs.writeFileSync(SNAP+".tmp",zlib.gzipSync(JSON.stringify(st),{level:1}));fs.renameSync(SNAP+".tmp",SNAP)}catch(e){console.log("snap",e.message)}}
setInterval(saveSnap,600000);process.on("SIGTERM",()=>saveSnap().then(()=>process.exit(0)));
// ---- views
const nm=a=>meta[a]||st.tk[a]||{};
function day(t){const cut=Date.now()/1000-86400;let v=0,op=null;for(let i=t.c.length-1;i>=0;i--){if(t.c[i][0]<cut)break;v+=t.c[i][5];op=t.c[i][1]}return{v,ch:op?((t.p/op)-1)*100:0}}
function row(t){const m=nm(t.a),d=day(t),sup=m.supply?Number(m.supply):0;return{a:t.a,name:m.name||t.name,symbol:m.symbol||t.symbol,kind:m.kind||"user",sim:!!meta[t.a],price:t.p,ch24:d.ch,vol24:d.v,liq:num(BigInt(t.rU))*2,mcap:t.p*sup,holders:Object.keys(t.h).length,trades:t.n,locked:t.unlock,pair:t.pair,spark:t.c.slice(-24).map(c=>c[4])}}
let rows=[],rowsAt=0;const allRows=()=>{if(Date.now()-rowsAt>2500){rowsAt=Date.now();rows=Object.values(st.tk).filter(t=>t.pair&&t.rU!=="0").map(row)}return rows};
const nrow=n=>{const c=st.col[n.c];return{c:n.c,id:n.id,col:c.name,slug:c.slug,owner:n.o,price:n.l?n.l[1]:null,wei:n.l?n.l[2]:null,seller:n.l?n.l[0]:null,last:n.last||null,dyn:!!c.dyn,name:n.meta&&n.meta.name||null,image:imgOf(n,c)}};
// ---- user collections (NFTCollectionFactory) and known external ERC-721s, with metadata from tokenURI
const NFAC="0x08ae791c7fe17972ecb7cce56d7bfd1710a466d5",NFAC_FROM=373932;
const EXTCOL=[{a:"0x5af6c032be1aad285c00a650e9442b9ad1211157",slug:"utbv2",name:"Unicrium Team Badge V2",symbol:"UTBv2",from:373362},{a:"0xb235267cf36f0280183b1d23f608673e36e78f97",slug:"utb",name:"Unicrium Team Badge",symbol:"UTB",from:372232}];
// collections hidden from public lists (test collections); still reachable directly. File: ["0x…", …]
let HIDDEN=new Set(),colMemo={t:0,v:null};const loadHidden=()=>{try{HIDDEN=new Set(JSON.parse(fs.readFileSync("/var/lib/dexrium-api/hidden.json","utf8")).map(x=>String(x).toLowerCase()))}catch{HIDDEN=new Set()}};loadHidden();setInterval(loadHidden,30000);
const liveCache=new Map();async function liveImage(n){const k=n.c+":"+n.id;if(liveCache.has(k))return liveCache.get(k);let img=null;try{const uri=String(URIABI.decodeFunctionResult("tokenURI",await p.call({to:n.c,data:URIABI.encodeFunctionData("tokenURI",[n.id])}))[0]);if(uri.startsWith("data:")){const j=decodeDataJson(uri);img=S2(j.image||j.image_data,400000)||null;if(img&&img.startsWith("<svg"))img="data:image/svg+xml;base64,"+Buffer.from(img).toString("base64")}}catch{}liveCache.set(k,img);if(liveCache.size>30)liveCache.delete(liveCache.keys().next().value);return img}
const uriQ=new Set(),URIABI=new X.Interface(["function tokenURI(uint256) view returns (string)","function owner() view returns (address)"]);
const MEDIA_DIR="/var/www/nft-media/meta/",MEDIA_URL="https://unicrium.network/nft-media/meta/";
function colCreated(l,tx,ts){const c=lc(ad(l.topics[1])),creator=lc(ad(l.topics[2]));let name="",symbol="";try{[name,symbol]=X.AbiCoder.defaultAbiCoder().decode(["string","string"],l.data)}catch{}
 if(!st.col[c])st.col[c]={slug:c,name:String(name).slice(0,64),symbol:String(symbol).slice(0,16),a:c,vol:0,sales:0,dyn:1,factory:1,creator,created:ts,tx:tx.hash}}
// Metadata fetch for tokenURIs. https only; the connection goes to the address checked at DNS
// time (no rebinding); private, loopback, link-local, CGNAT, benchmark, multicast and mapped
// ranges are refused; no decompression; the body is counted while it arrives and cut at 64 KB.
const net_=require("net"),https_=require("https"),dns_=require("dns");
function isPrivateIp(ip){ip=String(ip).toLowerCase();const m=ip.match(/^::ffff:(\d+\.\d+\.\d+\.\d+)$/);if(m)ip=m[1];
 if(net_.isIPv4(ip))return /^(0\.|10\.|127\.|169\.254\.|192\.168\.|192\.0\.0\.|192\.0\.2\.|198\.1[89]\.|198\.51\.100\.|203\.0\.113\.|100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.|172\.(1[6-9]|2\d|3[01])\.|22[4-9]\.|2[3-5]\d\.)/.test(ip);
 return ip==="::"||ip==="::1"||/^(f[cd]|fe[89ab]|ff|64:ff9b:|2001:db8:|::ffff:)/.test(ip)}
const MAXJ=65536;
function safeLookup(host,opts,cb){dns_.lookup(host,{all:true},(e,addrs)=>{if(e)return cb(e);const ok=addrs.find(a=>!isPrivateIp(a.address));if(!ok||addrs.some(a=>isPrivateIp(a.address)))return cb(new Error("host not allowed"));opts&&opts.all?cb(null,[ok]):cb(null,ok.address,ok.family)})}
function fetchJson(u){
 if(u.startsWith(MEDIA_URL)){const h=u.slice(MEDIA_URL.length);if(!/^[0-9a-f]{64}\.json$/.test(h))return Promise.reject(new Error("bad media path"));try{const st_=fs.statSync(MEDIA_DIR+h);if(st_.size>MAXJ*4)throw new Error("too large");return Promise.resolve(JSON.parse(fs.readFileSync(MEDIA_DIR+h,"utf8")))}catch(e){return Promise.reject(e)}}
 if(u.startsWith("ipfs://"))u="https://ipfs.io/ipfs/"+u.slice(7).replace(/^ipfs\//,"");
 return new Promise((ok,no)=>{let url;try{url=new URL(u)}catch{return no(new Error("bad URL"))}if(url.protocol!=="https:")return no(new Error("only https"));if(net_.isIP(url.hostname.replace(/^\[|\]$/g,"")))return no(new Error("IP address hosts are not allowed"));
  const req=https_.get(url,{lookup:safeLookup,timeout:5000,headers:{accept:"application/json","accept-encoding":"identity"}},res=>{
   if(res.statusCode!==200){res.resume();return no(new Error("HTTP "+res.statusCode))}
   if(res.headers["content-encoding"]&&res.headers["content-encoding"]!=="identity"){res.destroy();return no(new Error("compressed response refused"))}
   if(+res.headers["content-length"]>MAXJ){res.destroy();return no(new Error("too large"))}
   const chunks=[];let n=0;res.on("data",c=>{n+=c.length;if(n>MAXJ){res.destroy();no(new Error("too large"))}else chunks.push(c)});res.on("end",()=>{if(n>MAXJ)return;try{ok(JSON.parse(Buffer.concat(chunks).toString("utf8")))}catch{no(new Error("not JSON"))}});res.on("error",no)});
  req.on("timeout",()=>req.destroy(new Error("timeout")));req.on("error",no)})}
function decodeDataJson(u){const m=u.match(/^data:application\/json(;charset=[\w-]+)?(;base64)?,([\s\S]*)$/);if(!m)throw new Error("not a JSON data URI");const s=m[2]?Buffer.from(m[3],"base64").toString("utf8"):decodeURIComponent(m[3]);if(s.length>400000)throw new Error("too large");return JSON.parse(s)}
const S2=(v,n)=>typeof v==="string"?v.slice(0,n):undefined;
async function resolveUri(k){const n=st.nft[k];if(!n)return;try{const uri=String(URIABI.decodeFunctionResult("tokenURI",await p.call({to:n.c,data:URIABI.encodeFunctionData("tokenURI",[n.id])}))[0]);n.uri=uri.startsWith("data:")?"data:":/^(https:\/\/|ipfs:\/\/)/.test(uri)?uri.slice(0,500):"unsupported";
  const j=uri.startsWith("data:")?decodeDataJson(uri):/^(https:\/\/|ipfs:\/\/)/.test(uri)?await fetchJson(uri):(()=>{throw new Error("unsupported tokenURI scheme")})();let img=S2(j.image||j.image_data,400000)||"";if(img.startsWith("data:")&&img.length>65536)img="live:";if(img.startsWith("<svg"))img="data:image/svg+xml;base64,"+Buffer.from(img).toString("base64");if(img.startsWith("ipfs://"))img="https://ipfs.io/ipfs/"+img.slice(7);
  if(img&&img!=="live:"&&!/^(https:\/\/|data:image\/(png|jpeg|gif|webp|svg\+xml)[;,])/i.test(img))img="";
  n.meta={name:S2(j.name,120),description:S2(j.description,2000),image:img,external_url:/^https:\/\//.test(j.external_url||"")?S2(j.external_url,300):undefined,attributes:Array.isArray(j.attributes)?j.attributes.slice(0,30).map(a=>({trait_type:S2(String(a?.trait_type??""),50),value:typeof a?.value==="number"?a.value:S2(String(a?.value??""),100)})):[]};n.metaErr=null}
 catch(e){n.metaErr=String(e.message).slice(0,100);n.metaTries=(n.metaTries||0)+1}}
async function uriWorker(){for(;;){const ks=[...uriQ].slice(0,3);await Promise.all(ks.map(async k=>{uriQ.delete(k);await resolveUri(k);const n=st.nft[k];if(n&&n.metaErr&&n.metaTries<5)setTimeout(()=>uriQ.add(k),30000*n.metaTries)}));await sleep(ks.length?200:1500)}}
async function extInit(){st.extDone=st.extDone||{};for(const e of EXTCOL){if(!st.col[e.a])st.col[e.a]={slug:e.slug,name:e.name,symbol:e.symbol,a:e.a,vol:0,sales:0,dyn:1,ext:1};
  if(st.extDone[e.a])continue;const to=st.next-1;for(let b=e.from;b<=to;b+=5000){const logs=await p.send("eth_getLogs",[{address:e.a,topics:[EV.tr],fromBlock:X.toQuantity(b),toBlock:X.toQuantity(Math.min(to,b+4999))}]);
   for(const l of logs){const bn=Number(l.blockNumber),blk=await p.send("eth_getBlockByNumber",[l.blockNumber,false]);await log({...l,blockNumber:bn},{hash:l.transactionHash,from:""},bn,Number(blk.timestamp))}}
  st.extDone[e.a]=to;console.log("external collection indexed",e.slug,"to",to)}
 for(const [k,n] of Object.entries(st.nft))if(st.col[n.c]&&st.col[n.c].dyn&&!n.meta&&(n.metaTries||0)<5&&n.id<=5000)uriQ.add(k)}
const imgOf=(n,c)=>{if(!c||!c.dyn)return`/nft/${c?c.slug:""}/${n.id}.svg`;const i=n.meta&&n.meta.image;if(!i)return null;return i==="live:"||i.startsWith("data:")&&i.length>16384?`https://unicrium.network/dex-api/nftimg/${n.c}/${n.id}`:i};

const holdCache={};

// Every token balance of an address, read live from the chain: pool tokens,
// tokens without a pool (from the explorer's list), WUNM, LP tokens and locked LP.
const ERC=["function balanceOf(address) view returns (uint256)","function totalSupply() view returns (uint256)","function symbol() view returns (string)","function name() view returns (string)","function decimals() view returns (uint8)"];
const LOCKER=["function getUserLocks(address) view returns (tuple(uint256 id,address lpToken,address owner,uint256 amount,uint256 lockTime,uint256 unlockTime,bool withdrawn)[])"];
let gxHold=new Map(),tokList={t:0,v:[]},balCache=new Map(),tokMeta=new Map();
// balanceOf without building a Contract per token (that re-parsed the ABI thousands of times per request)
const BAL_SEL="0x70a08231",SUP_SEL="0x18160ddd";
async function rawBal(t,owner){const r=await p.send("eth_call",[{to:t,data:BAL_SEL+owner.slice(2).toLowerCase().padStart(64,"0")},"latest"]);return r&&r.length>=66?BigInt(r.slice(0,66)):0n}
async function pool(items,n,fn){const out=new Array(items.length);let i=0;await Promise.all(Array.from({length:Math.min(n,items.length)},async()=>{while(i<items.length){const k=i++;out[k]=await fn(items[k])}}));return out}
async function allTokens(){
  if(Date.now()-tokList.t<300000&&tokList.v.length)return tokList.v;
  const set=new Set([W,...Object.keys(st.tk)]);
  try{const r=await (await fetch("http://127.0.0.1:8600/api/tokens?limit=5000")).json();for(const t of r.tokens||[])set.add(lc(t.address))}catch{}
  tokList={t:Date.now(),v:[...set]};return tokList.v;
}
async function metaOf(a){
  if(tokMeta.has(a))return tokMeta.get(a);
  const m=nm(a),c=new X.Contract(a,ERC,p);let v;
  if(m&&m.symbol)v={symbol:m.symbol,name:m.name,decimals:18,kind:m.kind};
  else{const[sy,na,de]=await Promise.all([c.symbol().catch(()=>"?"),c.name().catch(()=>""),c.decimals().catch(()=>18n)]);v={symbol:sy,name:na||sy,decimals:Number(de)}}
  tokMeta.set(a,v);return v;
}
const fmt=(v,d)=>Number(X.formatUnits(v,d));
async function balances(a){
  // Serve what we have and refresh in the background when it is older than 20 s.
  const hit=balCache.get(a);
  if(hit){if(Date.now()-hit.t>20000&&!hit.busy){hit.busy=true;readBalances(a).catch(()=>{}).finally(()=>{hit.busy=false})}return hit.v}
  return readBalances(a);
}
async function readBalances(a){
  const toks=await allTokens(),pairs=Object.keys(st.pr),list=[...toks.map(t=>[t,"token"]),...pairs.map(t=>[t,"lp"])],found=[];
  await pool(list,64,async([t,k])=>{try{const b=await rawBal(t,a);if(b>0n)found.push([t,k,b])}catch{}});
  const o=[];
  for(const[t,k,b]of found){
    if(k==="lp"){const other=st.pr[t],om=await metaOf(other);o.push({token:t,symbol:"UNI-LP",name:`${om.symbol} / WUNM LP`,kind:"lp",v:fmt(b,18),value:0,approx:false});continue}
    const m=await metaOf(t),x=st.tk[t],v=fmt(b,m.decimals);o.push({token:t,symbol:m.symbol,name:m.name,v,value:t===W?v:x&&x.p?v*x.p:0,approx:false});
  }
  let locked=[];
  try{const L=dex.Locker||dex.LPLocker;if(L){const r=await new X.Contract(L,LOCKER,p).getUserLocks(a);for(const l of r){if(l.withdrawn)continue;const lp=lc(l.lpToken),om=st.pr[lp]?await metaOf(st.pr[lp]):null;locked.push({token:lp,name:om?`${om.symbol} / WUNM LP`:"LP",v:fmt(l.amount,18),until:Number(l.unlockTime)})}}}catch{}
  o.sort((x,y)=>(y.value-x.value)||(y.v-x.v));
  const v={total:o.length,tokens:o.slice(0,300),locked};balCache.set(a,{t:Date.now(),v});if(balCache.size>500)balCache.delete(balCache.keys().next().value);return v;
}
async function route(u){const q=u.searchParams,pa=u.pathname.replace(/^\/dex-api/,"").split("/").filter(Boolean),lim=Math.min(100,Math.max(1,+q.get("limit")||50)),off=Math.max(0,+q.get("offset")||0);
 if(pa[0]==="stats"){const r=allRows();return{block:st.next-1,head,tokens:r.length,trades:st.nTrades,volume:st.vol,vol24:r.reduce((a,t)=>a+t.vol24,0),liquidity:r.reduce((a,t)=>a+t.liq,0),locked:r.filter(t=>t.locked).length,nfts:Object.keys(st.nft).length,sales:st.sales.length,contracts:{...dex,Router:S.c.Router2||dex.Router,Market:S.c.Market},feed:st.feed.slice(0,20).map(f=>({a:f[0],symbol:nm(f[0]).symbol,tx:f[1],ts:f[2],buy:f[3],u:f[5],by:f[7]}))}}
 if(pa[0]==="tokens"){let r=allRows();const s=(q.get("q")||"").toLowerCase(),k=q.get("kind");if(s)r=r.filter(t=>(t.name+" "+t.symbol+" "+t.a).toLowerCase().includes(s));if(k)r=r.filter(t=>t.kind===k);const so=q.get("sort")||"vol24",dir=q.get("dir")==="asc"?1:-1;if(["vol24","ch24","liq","mcap","holders","trades","price"].includes(so))r=[...r].sort((a,b)=>dir*(a[so]-b[so]));return{total:r.length,tokens:r.slice(off,off+lim)}}
 const t=pa[1]&&st.tk[lc(pa[1])];
 if(pa[0]==="token"&&t){const m=nm(t.a);return{...row(t),supply:m.supply||null,creator:t.creator,created:t.cr,deployTx:m.tx||t.tx0,lockTx:t.lockTx||null,transfers:t.txs,rT:t.rT,rU:t.rU,tax:m.kind==="reflect"?500:0,trades_:t.tr,transfers_:t.tf}}
 if(pa[0]==="candles"&&t){const tf={"1m":60,"5m":300,"15m":900,"1h":3600}[q.get("tf")]||60,o=[];for(const c of t.c){const m=c[0]-c[0]%tf,l=o[o.length-1];if(l&&l[0]===m){l[2]=Math.max(l[2],c[2]);l[3]=Math.min(l[3],c[3]);l[4]=c[4];l[5]+=c[5]}else o.push([m,...c.slice(1)])}return{candles:o.slice(-300),price:t.p}}
 if(pa[0]==="holders"&&!t&&st.gx&&st.gx[lc(pa[1]||"")]){const a=lc(pa[1]),g=st.gx[a],m=await metaOf(a),d=m.decimals;
  let c=gxHold.get(a);if(!c||Date.now()-c.at>60000){const cand=[...new Set([...Object.keys(g.c||{}),...Object.keys(g.h)])],ct=new X.Contract(a,ERC,p);
   const bal=await pool(cand,64,x=>rawBal(a,x).then(v=>[x,v]).catch(()=>[x,0n]));c={at:Date.now(),h:bal.filter(x=>x[1]>0n).sort((x,y)=>y[1]>x[1]?1:-1)};c.sup=await ct.totalSupply().catch(()=>c.h.reduce((s,x)=>s+x[1],0n));gxHold.set(a,c)}
  const lab=x=>st.pr[x]?"Liquidity pool":x===lc(dex.Locker||"")?"LP locker":x===a?"Token contract":x==="0x000000000000000000000000000000000000dead"?"Burn address":"";
  return{total:c.h.length,supply:fmt(c.sup,d),partial:!st.bfDone,holders:c.h.slice(off,off+lim).map(([x,v],i)=>({rank:off+i+1,a:x,v:fmt(v,d),pct:c.sup>0n?Number(v*1000000n/c.sup)/10000:0,label:lab(x)}))}}
 if(pa[0]==="holders"&&t){let h=Object.entries(t.h).map(([a,v])=>[a,BigInt(v)]);const m=nm(t.a);let sup=null;
  if(m.kind==="reflect"){const c=holdCache[t.a];if(c&&Date.now()-c.at<30000)return c.v;const top=h.sort((x,y)=>y[1]>x[1]?1:-1).slice(0,100);h=await Promise.all(top.map(async([a])=>[a,await call(t.a,"balanceOf",[a])]));sup=await call(t.a,"totalSupply")}
  h=h.filter(x=>x[1]>0n).sort((x,y)=>y[1]>x[1]?1:-1);sup=sup??h.reduce((a,x)=>a+x[1],0n);const lab=a=>a===t.pair?"Liquidity pool":a===t.a?"Token contract":a==="0x000000000000000000000000000000000000dead"?"Burn address":"";const v={total:m.kind==="reflect"?Object.keys(t.h).length:h.length,supply:num(sup),holders:h.slice(off,off+lim).map(([a,v],i)=>({rank:off+i+1,a,v:num(v),pct:sup>0n?Number(v*1000000n/sup)/10000:0,label:lab(a)}))};if(m.kind==="reflect")holdCache[t.a]={at:Date.now(),v};return v}
 if(pa[0]==="balances"&&/^0x[0-9a-f]{40}$/i.test(pa[1]||""))return balances(lc(pa[1]));
 if(pa[0]==="collections"){if(colMemo.v&&Date.now()-colMemo.t<10000)return colMemo.v;colMemo.t=Date.now();return colMemo.v={collections:Object.entries(st.col).filter(([a])=>!HIDDEN.has(a)).map(([a,c])=>{const n=Object.values(st.nft).filter(x=>x.c===a),l=n.filter(x=>x.l).map(x=>x.l[1]);const f=n.slice().sort((x,y)=>x.id-y.id)[0];return{a,...c,image:f?imgOf(f,c):`/nft/${c.slug}/1.svg`,items:n.length,listed:l.length,floor:l.length?Math.min(...l):null,owners:new Set(n.map(x=>x.o)).size}})}}
 if(pa[0]==="creator"){const w=lc(pa[1]||"");return{creator:w,collections:Object.entries(st.col).filter(([,c])=>c.creator===w).map(([a,c])=>{const n=Object.values(st.nft).filter(x=>x.c===a);return{a,...c,items:n.length,image:n.length?imgOf(n.sort((x,y)=>x.id-y.id)[0],c):null}})}}
 if(pa[0]==="nftimg"){const n=st.nft[lc(pa[1]||"")+":"+(+pa[2])];let i=n&&n.meta&&n.meta.image;if(i==="live:")i=await liveImage(n);if(!i||!i.startsWith("data:"))return null;const m=i.match(/^data:(image\/[\w+.-]+)(;base64)?,([\s\S]*)$/);if(!m)return null;return{__raw:true,type:m[1],body:m[2]?Buffer.from(m[3],"base64"):Buffer.from(decodeURIComponent(m[3]))}}
 if(pa[0]==="factory")return{factory:NFAC,collections:Object.values(st.col).filter(c=>c.factory).length};
 if(pa[0]==="nfts"){let n=Object.values(st.nft).filter(x=>st.col[x.c]&&x.o&&(!HIDDEN.has(x.c)||q.get("owner"))).map(nrow);const c=q.get("c"),o=q.get("owner");if(c)n=n.filter(x=>x.c===lc(c)||x.slug===c);if(o)n=n.filter(x=>x.owner===lc(o));if(q.get("listed")==="1")n=n.filter(x=>x.price!=null);const so=q.get("sort");n.sort(so==="high"?(a,b)=>(b.price||0)-(a.price||0):so==="id"?(a,b)=>a.id-b.id:(a,b)=>(a.price??1e18)-(b.price??1e18));return{total:n.length,nfts:n.slice(off,off+lim)}}
 if(pa[0]==="nft"){const n=st.nft[lc(pa[1]||"")+":"+(+pa[2])];if(n&&st.col[n.c]){const c=st.col[n.c];return{...nrow(n),hist:n.hist,description:n.meta&&n.meta.description||null,attributes:n.meta&&n.meta.attributes||[],external_url:n.meta&&n.meta.external_url||null,tokenURI:n.uri||null,metaError:n.metaErr||null,creator:c.creator||null,factory:!!c.factory,external:!!c.ext,symbol:c.symbol}}}
 if(pa[0]==="sales")return{sales:st.sales.slice(off,off+lim).map(s=>({c:s[0],id:s[1],col:(st.col[s[0]]||{}).name,slug:(st.col[s[0]]||{}).slug,tx:s[2],ts:s[3],from:s[4],to:s[5],price:s[6]}))};
 return null}
http.createServer(async(q,r)=>{try{const o=await route(new URL(q.url,"http://x"));if(o&&o.__raw){r.writeHead(200,{"content-type":o.type,"content-security-policy":"default-src 'none'; img-src data:; style-src 'unsafe-inline'; sandbox","x-content-type-options":"nosniff","access-control-allow-origin":"*","cache-control":"public, max-age=86400"});return r.end(o.body)}r.writeHead(o?200:404,{"content-type":"application/json","access-control-allow-origin":"*","cache-control":"public, max-age=2"});r.end(JSON.stringify(o||{error:"not found"}))}catch(e){console.log("http",e.message);r.writeHead(500,{"content-type":"application/json","access-control-allow-origin":"*"});r.end('{"error":"internal"}')}}).listen(8700,"127.0.0.1");
try{st=JSON.parse(zlib.gunzipSync(fs.readFileSync(SNAP)));refreshMeta();console.log("snap",st.next)}catch{}
setTimeout(()=>extInit().catch(e=>console.log("extInit",e.message)),4000);uriWorker();
st.gx=st.gx||{};if(st.gxVer!==2){st.gx={};st.bf=0;st.bfDone=false;st.gxFrom=st.next;st.gxVer=2;saveSnap()}console.log("gx from",st.gxFrom);setTimeout(()=>backfill().catch(e=>console.log("backfill",e.message)),3000);
loop();
