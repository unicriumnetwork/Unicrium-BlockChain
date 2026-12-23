const fs = require("fs"); const path = require("path"); const { ethers } = require("hardhat");
(async () => {
  const [s] = await ethers.getSigners();
  const f = await (await ethers.getContractFactory("NFTCollectionFactory", s)).deploy(); await f.waitForDeployment();
  const r = await f.deploymentTransaction().wait();
  const out = { chainId: 592013, NFTCollectionFactory: await f.getAddress(), implementation: await f.implementation(), block: r.blockNumber, tx: r.hash, evmVersion: "london", deployedAt: new Date().toISOString() };
  fs.writeFileSync(path.join(__dirname, "../deployment.json"), JSON.stringify(out, null, 2));
  for (const n of ["NFTCollectionFactory", "DexriumCollection"]) fs.writeFileSync(path.join(__dirname, `../abi/${n}.json`), JSON.stringify(JSON.parse(fs.readFileSync(path.join(__dirname, `../artifacts/contracts/${n}.sol/${n}.json`))).abi, null, 1));
  console.log(JSON.stringify(out));
})().catch((e) => { console.error("error:", e.shortMessage || e.message); process.exit(1); });
