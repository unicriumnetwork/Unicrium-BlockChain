require("@nomicfoundation/hardhat-toolbox");
const fs = require("fs");
// Deploying needs DEPLOYER_KEY_FILE: a file outside this repository that holds the private key.
const key = () => (process.env.DEPLOYER_KEY_FILE ? [fs.readFileSync(process.env.DEPLOYER_KEY_FILE, "utf8").trim()] : []);
// London target: no PUSH0 / MCOPY, so the bytecode runs on any EVM from London on.
module.exports = {
  solidity: { version: "0.8.24", settings: { evmVersion: "london", optimizer: { enabled: true, runs: 200 } } },
  networks: { hardhat: { chainId: 592013, hardfork: "london" }, unicrium: { url: "https://rpc.unicrium.network", chainId: 592013, accounts: key() } },
};
