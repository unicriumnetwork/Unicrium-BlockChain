const { expect } = require("chai");
const { ethers } = require("hardhat");
const E = (n) => ethers.parseEther(String(n));
const URI = "https://unicrium.network/nft-media/meta/abc.json";
const DATA = "data:application/json;base64," + Buffer.from(JSON.stringify({ name: "On chain", image: "data:image/svg+xml;base64," + Buffer.from('<svg xmlns="http://www.w3.org/2000/svg"/>').toString("base64") })).toString("base64");

describe("NFTCollectionFactory + DexriumCollection", () => {
  let fac, creator, alice, bob;
  beforeEach(async () => {
    [creator, alice, bob] = await ethers.getSigners();
    fac = await (await ethers.getContractFactory("NFTCollectionFactory")).deploy();
  });
  const make = async (who = creator, max = 0, price = 0) => {
    const rc = await (await fac.connect(who).createCollection("My Art", "ART", max, price)).wait();
    const ev = rc.logs.map((l) => { try { return fac.interface.parseLog(l); } catch { return null; } }).find((x) => x?.name === "CollectionCreated");
    return ethers.getContractAt("DexriumCollection", ev.args.collection);
  };

  it("creates a collection owned by the caller and emits CollectionCreated", async () => {
    await expect(fac.connect(alice).createCollection("Alice Art", "AA", 10, 0)).to.emit(fac, "CollectionCreated");
    const [addr] = await fac.collectionsOf(alice.address);
    const c = await ethers.getContractAt("DexriumCollection", addr);
    expect(await c.owner()).to.equal(alice.address);
    expect(await c.name()).to.equal("Alice Art");
    expect(await c.symbol()).to.equal("AA");
    expect(await c.maxSupply()).to.equal(10n);
    expect(await fac.isCollection(addr)).to.equal(true);
    expect(await fac.collectionCount()).to.equal(1n);
    expect(await c.supportsInterface("0x80ac58cd")).to.equal(true); // ERC-721
    expect(await c.supportsInterface("0x5b5e139f")).to.equal(true); // metadata
    expect(await c.supportsInterface("0x2a55205a")).to.equal(true); // ERC-2981
  });

  it("the creator mints with per-token URIs (https and data:); ids start at 1; others cannot", async () => {
    const c = await make();
    await c.mint(alice.address, URI);
    await c.mint(bob.address, DATA);
    expect(await c.ownerOf(1)).to.equal(alice.address);
    expect(await c.tokenURI(1)).to.equal(URI);
    expect(await c.tokenURI(2)).to.equal(DATA);
    expect(await c.totalSupply()).to.equal(2n);
    await expect(c.connect(alice).mint(alice.address, URI)).to.be.revertedWithCustomError(c, "OwnableUnauthorizedAccount");
    await expect(c.mint(alice.address, "")).to.be.revertedWithCustomError(c, "EmptyURI");
  });

  it("max supply is enforced", async () => {
    const c = await make(creator, 2);
    await c.mint(alice.address, URI); await c.mint(alice.address, URI);
    await expect(c.mint(alice.address, URI)).to.be.revertedWithCustomError(c, "SoldOut");
  });

  it("public mint: off by default, exact price, proceeds withdrawn by the owner", async () => {
    const c = await make(creator, 0, E(1));
    await expect(c.connect(alice).publicMint(URI, { value: E(1) })).to.be.revertedWithCustomError(c, "PublicMintOff");
    await c.setPublicMint(true, E(1));
    await expect(c.connect(alice).publicMint(URI, { value: E(0.5) })).to.be.revertedWithCustomError(c, "WrongPrice");
    await c.connect(alice).publicMint(URI, { value: E(1) });
    expect(await c.ownerOf(1)).to.equal(alice.address);
    await expect(c.connect(alice).withdraw(alice.address)).to.be.revertedWithCustomError(c, "OwnableUnauthorizedAccount");
    const before = await ethers.provider.getBalance(bob.address);
    await c.withdraw(bob.address);
    expect((await ethers.provider.getBalance(bob.address)) - before).to.equal(E(1));
  });

  it("royalties (ERC-2981): set at creation and changeable by the owner, capped at 10 %", async () => {
    const rc = await (await fac.createCollectionFull("Roy", "R", 0, 0, 500, "https://x/collection.json")).wait();
    const addr = (await fac.collectionsOf(creator.address))[0];
    const c = await ethers.getContractAt("DexriumCollection", addr);
    const [recv, amt] = await c.royaltyInfo(1, E(10));
    expect(recv).to.equal(creator.address); expect(amt).to.equal(E(0.5));
    expect(await c.contractURI()).to.equal("https://x/collection.json");
    await expect(c.setRoyalty(creator.address, 1001)).to.be.revertedWith("royalty above 10%");
    await c.setRoyalty(alice.address, 0);
    expect((await c.royaltyInfo(1, E(10)))[1]).to.equal(0n);
    await expect(fac.createCollectionFull("X", "X", 0, 0, 1001, "")).to.be.revertedWithCustomError(fac, "BadName");
  });

  it("cannot be initialized twice; the implementation cannot be initialized", async () => {
    const c = await make();
    await expect(c.initialize("a", "b", alice.address, 0, 0, 0, "")).to.be.revertedWithCustomError(c, "InvalidInitialization");
    const impl = await ethers.getContractAt("DexriumCollection", await fac.implementation());
    await expect(impl.initialize("a", "b", alice.address, 0, 0, 0, "")).to.be.revertedWithCustomError(impl, "InvalidInitialization");
  });

  it("bad names are refused", async () => {
    await expect(fac.createCollection("", "A", 0, 0)).to.be.revertedWithCustomError(fac, "BadName");
    await expect(fac.createCollection("A", "", 0, 0)).to.be.revertedWithCustomError(fac, "BadName");
    await expect(fac.createCollection("x".repeat(65), "A", 0, 0)).to.be.revertedWithCustomError(fac, "BadName");
  });

  it("works with DexriumMarket: list, buy, ownership moves", async () => {
    const m = await (await ethers.getContractFactory("DexriumMarket")).deploy();
    const c = await make();
    await c.mint(alice.address, URI);
    await c.connect(alice).setApprovalForAll(await m.getAddress(), true);
    await m.connect(alice).list(await c.getAddress(), 1, E(2));
    await m.connect(bob).buy(await c.getAddress(), 1, alice.address, { value: E(2) });
    expect(await c.ownerOf(1)).to.equal(bob.address);
  });
});
