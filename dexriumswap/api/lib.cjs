const {ethers:X}=require("ethers"),fs=require("fs");
// Data folder: deployed.json (contract addresses) and state.json (names of known tokens and collections).
const D=process.env.DEXRIUM_DATA||__dirname;
const prov=(u=process.env.RPC||"http://127.0.0.1:8545")=>new X.JsonRpcProvider(u,592013,{staticNetwork:true,batchMaxCount:40,polling:true,pollingInterval:700,cacheTimeout:-1});
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
module.exports={X,fs,D,prov,sleep};
