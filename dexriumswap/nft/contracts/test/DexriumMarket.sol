// SPDX-License-Identifier: MIT
// Test copy of the deployed DexriumMarket (0xbFfBBF69aa029bdDa64E6DE2d4b1223958362609), used to check compatibility.
pragma solidity ^0.8.19;

interface INFT {
    function ownerOf(uint256) external view returns (address);
    function getApproved(uint256) external view returns (address);
    function isApprovedForAll(address, address) external view returns (bool);
    function transferFrom(address, address, uint256) external;
}

/// Non-custodial fixed-price ERC-721 market. No admin, no fee. The NFT stays in
/// the seller's wallet until it is bought; the buyer pays the seller directly.
contract DexriumMarket {
    struct Listing {
        address seller;
        uint96 price;
    }

    mapping(address => mapping(uint256 => Listing)) public listings;
    uint256 private _lock = 1;

    event Listed(address indexed nft, uint256 indexed id, address indexed seller, uint256 price);
    event Canceled(address indexed nft, uint256 indexed id, address indexed seller);
    event Sold(address indexed nft, uint256 indexed id, address indexed seller, address buyer, uint256 price);

    modifier nonReentrant() {
        require(_lock == 1, "REENTRANT");
        _lock = 2;
        _;
        _lock = 1;
    }

    function list(address nft, uint256 id, uint96 price) external nonReentrant {
        require(price > 0, "ZERO_PRICE");
        require(INFT(nft).ownerOf(id) == msg.sender, "NOT_OWNER");
        require(
            INFT(nft).getApproved(id) == address(this) || INFT(nft).isApprovedForAll(msg.sender, address(this)),
            "NOT_APPROVED"
        );
        listings[nft][id] = Listing(msg.sender, price);
        emit Listed(nft, id, msg.sender, price);
    }

    /// The seller can always cancel; so can a new owner, to clear a stale listing.
    function cancel(address nft, uint256 id) external nonReentrant {
        Listing memory l = listings[nft][id];
        require(l.seller != address(0), "NOT_LISTED");
        require(msg.sender == l.seller || INFT(nft).ownerOf(id) == msg.sender, "NOT_ALLOWED");
        delete listings[nft][id];
        emit Canceled(nft, id, l.seller);
    }

    /// `seller` and msg.value pin what the buyer saw: a changed price or seller reverts.
    function buy(address nft, uint256 id, address seller) external payable nonReentrant {
        Listing memory l = listings[nft][id];
        require(l.seller != address(0), "NOT_LISTED");
        require(l.seller == seller && msg.value == l.price, "LISTING_CHANGED");
        require(INFT(nft).ownerOf(id) == l.seller, "STALE");
        delete listings[nft][id];
        INFT(nft).transferFrom(l.seller, msg.sender, id);
        require(INFT(nft).ownerOf(id) == msg.sender, "NOT_DELIVERED");
        (bool ok, ) = l.seller.call{value: msg.value}("");
        require(ok, "PAY_FAILED");
        emit Sold(nft, id, l.seller, msg.sender, msg.value);
    }
}
