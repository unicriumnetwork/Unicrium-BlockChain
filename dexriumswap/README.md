# DexriumSwap

The exchange and NFT market on Unicrium: <https://dexriumswap.com>. The website talks to the chain directly from
the browser; the API only indexes public chain data, and no server holds user keys or funds.

**This is an experimental simulation.** Most tokens, NFTs and trades on the site are created by test bots and have no
value. The contracts have had no external audit.

| Folder | Contents | Licence |
|---|---|---|
| `contracts/` | Factory, pair, router, wrapped UNM, LP locker, NFT market, and the token contracts used on the site | GPL-3.0-or-later for the parts based on Uniswap V2, MIT for the others, as marked in each file |
| `nft/` | Collection factory and ERC-721 collections for the Create page, and the media upload service | MIT |
| `api/` | Indexer and read-only HTTP API: prices, candles, holders, NFTs | MIT |
| `web/` | The website: plain HTML, CSS and JavaScript, no build step (`ethers.umd.min.js` is ethers.js, MIT) | MIT |

## Contracts on Unicrium (chain 592013)

| Contract | Address |
|---|---|
| Wrapped UNM | `0x8C78E74C9eBdC292EB794FE89131Dc9e65093711` |
| Factory | `0x44E94ea4DB83022D6ba26DbeF973D7ebDa718F6e` |
| Router | `0xdDbB81AE6D4d9623FaeD35D93b2B4f544E6B7E55` |
| LP locker | `0x0195C576f916110A44EB3e9A2c8E091bD9f4eee1` |
| NFT market | `0xbFfBBF69aa029bdDa64E6DE2d4b1223958362609` |
| NFT collection factory | `0x08aE791C7Fe17972ecB7cCE56d7Bfd1710a466d5` |

The licence comments of the Uniswap V2 based files were corrected for this publication. Comments are part of the
compiler's metadata hash, so a rebuild can differ from the deployed bytecode in those last bytes.

## Test

```bash
cd contracts && npm install && npx hardhat test
cd ../nft && npm install && npx hardhat test
```

## Run

- **Website:** serve `web/` with any static web server; addresses and URLs are in `web/config.js`. The images of
  the built-in NFT collections and the generated source page (`source.html`) are not in this repository.
- **API:** `cd api && npm install && RPC=http://127.0.0.1:8545 node api.cjs`. It keeps its index in
  `/var/lib/dexrium-api` and needs a Unicrium node with the full chain history.
- **NFT media service:** `cd nft && npm install && PORT=8740 node media/server.cjs`.
