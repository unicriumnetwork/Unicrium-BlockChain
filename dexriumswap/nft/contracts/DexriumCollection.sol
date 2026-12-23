// SPDX-License-Identifier: MIT
pragma solidity 0.8.24;

import "@openzeppelin/contracts-upgradeable/token/ERC721/extensions/ERC721URIStorageUpgradeable.sol";
import "@openzeppelin/contracts-upgradeable/token/common/ERC2981Upgradeable.sol";
import "@openzeppelin/contracts-upgradeable/access/OwnableUpgradeable.sol";

/// @title DexriumCollection — an ERC-721 collection created by anyone through NFTCollectionFactory
/// @notice Dexriumswap testnet simulation: these NFTs have no monetary value.
/// The creator (owner) mints with `mint(to, tokenURI)`. Optionally anyone can mint with
/// `publicMint(tokenURI)` while public minting is on, paying `mintPrice` in native UNM, which
/// the owner withdraws. Token IDs start at 1. A token's URI is fixed when it is minted.
/// `maxSupply` 0 means unlimited. Royalties follow ERC-2981.
/// @dev Deployed as minimal proxies (EIP-1167 clones) of one implementation; `initialize` runs once.
contract DexriumCollection is ERC721URIStorageUpgradeable, ERC2981Upgradeable, OwnableUpgradeable {
    uint256 public maxSupply;
    uint256 public mintPrice;
    bool public publicMintEnabled;
    uint256 public totalSupply;
    string public contractURI; // collection-level metadata (ERC-7572 style), may be empty
    address public factory;

    event PublicMintSet(bool enabled, uint256 price);
    event ContractURIUpdated();

    error SoldOut();
    error PublicMintOff();
    error WrongPrice(uint256 sent, uint256 price);
    error EmptyURI();
    error WithdrawFailed();

    /// @custom:oz-upgrades-unsafe-allow constructor
    constructor() {
        _disableInitializers();
    }

    function initialize(
        string calldata name_,
        string calldata symbol_,
        address owner_,
        uint256 maxSupply_,
        uint256 mintPrice_,
        uint96 royaltyBps,
        string calldata contractURI_
    ) external initializer {
        __ERC721_init(name_, symbol_);
        __ERC721URIStorage_init();
        __ERC2981_init();
        __Ownable_init(owner_);
        maxSupply = maxSupply_;
        mintPrice = mintPrice_;
        contractURI = contractURI_;
        factory = msg.sender;
        if (royaltyBps > 0) _setDefaultRoyalty(owner_, royaltyBps);
    }

    // ------------------------------------------------------------------ minting

    /// @notice The creator mints a token with its own metadata URI (https:// or data:).
    function mint(address to, string calldata uri) external onlyOwner returns (uint256 id) {
        id = _mintNext(to, uri);
    }

    /// @notice Anyone mints while public minting is on, paying exactly `mintPrice` in UNM.
    function publicMint(string calldata uri) external payable returns (uint256 id) {
        if (!publicMintEnabled) revert PublicMintOff();
        if (msg.value != mintPrice) revert WrongPrice(msg.value, mintPrice);
        id = _mintNext(msg.sender, uri);
    }

    function _mintNext(address to, string calldata uri) private returns (uint256 id) {
        if (bytes(uri).length == 0) revert EmptyURI();
        if (maxSupply != 0 && totalSupply >= maxSupply) revert SoldOut();
        id = ++totalSupply;
        _safeMint(to, id);
        _setTokenURI(id, uri);
    }

    // ------------------------------------------------------------------ owner settings

    function setPublicMint(bool enabled, uint256 price) external onlyOwner {
        publicMintEnabled = enabled;
        mintPrice = price;
        emit PublicMintSet(enabled, price);
    }

    function setContractURI(string calldata uri) external onlyOwner {
        contractURI = uri;
        emit ContractURIUpdated();
    }

    /// @notice Royalty receiver and share (basis points, at most 10 %); 0 removes royalties.
    function setRoyalty(address receiver, uint96 bps) external onlyOwner {
        require(bps <= 1000, "royalty above 10%");
        if (bps == 0) _deleteDefaultRoyalty();
        else _setDefaultRoyalty(receiver, bps);
    }

    /// @notice Public-mint proceeds go to `to`.
    function withdraw(address payable to) external onlyOwner {
        (bool ok, ) = to.call{value: address(this).balance}("");
        if (!ok) revert WithdrawFailed();
    }

    function supportsInterface(bytes4 id) public view override(ERC721URIStorageUpgradeable, ERC2981Upgradeable) returns (bool) {
        return super.supportsInterface(id);
    }
}
