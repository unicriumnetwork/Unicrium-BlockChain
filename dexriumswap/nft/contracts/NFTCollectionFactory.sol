// SPDX-License-Identifier: MIT
pragma solidity 0.8.24;

import "@openzeppelin/contracts/proxy/Clones.sol";
import "./DexriumCollection.sol";

/// @title NFTCollectionFactory — anyone creates their own ERC-721 collection
/// @notice Dexriumswap testnet simulation. Each collection is a minimal proxy (EIP-1167) of one
/// DexriumCollection implementation, owned by its creator. The Dexrium indexer follows
/// `CollectionCreated` and lists new collections automatically.
contract NFTCollectionFactory {
    address public immutable implementation;
    address[] private all;
    mapping(address => address[]) private byCreator;
    mapping(address => bool) public isCollection;

    event CollectionCreated(address indexed collection, address indexed creator, string name, string symbol);

    error BadName();

    constructor() {
        implementation = address(new DexriumCollection());
    }

    /// @notice Create a collection; `maxSupply` 0 = unlimited, `mintPrice` applies when public minting is turned on.
    function createCollection(string calldata name, string calldata symbol, uint256 maxSupply, uint256 mintPrice) external returns (address) {
        return _create(name, symbol, maxSupply, mintPrice, 0, "");
    }

    /// @notice Same, with an ERC-2981 royalty (basis points, at most 10 %) and a collection metadata URI.
    function createCollectionFull(string calldata name, string calldata symbol, uint256 maxSupply, uint256 mintPrice, uint96 royaltyBps, string calldata contractURI)
        external
        returns (address)
    {
        return _create(name, symbol, maxSupply, mintPrice, royaltyBps, contractURI);
    }

    function _create(string calldata name, string calldata symbol, uint256 maxSupply, uint256 mintPrice, uint96 royaltyBps, string memory contractURI)
        private
        returns (address c)
    {
        if (bytes(name).length == 0 || bytes(name).length > 64 || bytes(symbol).length == 0 || bytes(symbol).length > 16 || royaltyBps > 1000) revert BadName();
        c = Clones.clone(implementation);
        DexriumCollection(c).initialize(name, symbol, msg.sender, maxSupply, mintPrice, royaltyBps, contractURI);
        all.push(c);
        byCreator[msg.sender].push(c);
        isCollection[c] = true;
        emit CollectionCreated(c, msg.sender, name, symbol);
    }

    function collectionsOf(address creator) external view returns (address[] memory) {
        return byCreator[creator];
    }

    function collectionCount() external view returns (uint256) {
        return all.length;
    }

    function collectionAt(uint256 i) external view returns (address) {
        return all[i];
    }
}
