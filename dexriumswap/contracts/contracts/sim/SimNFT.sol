// SPDX-License-Identifier: MIT
pragma solidity ^0.8.19;

interface IERC721Receiver {
    function onERC721Received(address, address, uint256, bytes calldata) external returns (bytes4);
}

/// ERC-721 collection for the Dexrium simulation. The whole supply is minted to
/// the creator in batches; supply is capped for good.
contract SimNFT {
    string public name;
    string public symbol;
    string public baseURI;
    address public immutable creator;
    uint256 public immutable maxSupply;
    uint256 public totalSupply;

    mapping(uint256 => address) private _owner;
    mapping(address => uint256) public balanceOf;
    mapping(uint256 => address) public getApproved;
    mapping(address => mapping(address => bool)) public isApprovedForAll;

    event Transfer(address indexed from, address indexed to, uint256 indexed tokenId);
    event Approval(address indexed owner, address indexed approved, uint256 indexed tokenId);
    event ApprovalForAll(address indexed owner, address indexed operator, bool approved);

    constructor(string memory n, string memory s, string memory uri, uint256 max) {
        name = n;
        symbol = s;
        baseURI = uri;
        maxSupply = max;
        creator = msg.sender;
    }

    function mint(address to, uint256 count) external {
        require(msg.sender == creator, "ONLY_CREATOR");
        require(to != address(0), "ZERO_ADDRESS");
        require(totalSupply + count <= maxSupply, "SOLD_OUT");
        for (uint256 i = 0; i < count; i++) {
            uint256 id = ++totalSupply;
            _owner[id] = to;
            emit Transfer(address(0), to, id);
        }
        balanceOf[to] += count;
    }

    function ownerOf(uint256 id) public view returns (address o) {
        o = _owner[id];
        require(o != address(0), "NO_TOKEN");
    }

    function tokenURI(uint256 id) external view returns (string memory) {
        ownerOf(id);
        return string.concat(baseURI, _str(id), ".json");
    }

    function approve(address to, uint256 id) external {
        address o = ownerOf(id);
        require(msg.sender == o || isApprovedForAll[o][msg.sender], "NOT_ALLOWED");
        getApproved[id] = to;
        emit Approval(o, to, id);
    }

    function setApprovalForAll(address op, bool ok) external {
        isApprovedForAll[msg.sender][op] = ok;
        emit ApprovalForAll(msg.sender, op, ok);
    }

    function transferFrom(address from, address to, uint256 id) public {
        address o = ownerOf(id);
        require(o == from, "NOT_OWNER");
        require(to != address(0), "ZERO_ADDRESS");
        require(msg.sender == o || getApproved[id] == msg.sender || isApprovedForAll[o][msg.sender], "NOT_ALLOWED");
        delete getApproved[id];
        balanceOf[from]--;
        balanceOf[to]++;
        _owner[id] = to;
        emit Transfer(from, to, id);
    }

    function safeTransferFrom(address from, address to, uint256 id) external {
        safeTransferFrom(from, to, id, "");
    }

    function safeTransferFrom(address from, address to, uint256 id, bytes memory data) public {
        transferFrom(from, to, id);
        if (to.code.length > 0)
            require(
                IERC721Receiver(to).onERC721Received(msg.sender, from, id, data) == IERC721Receiver.onERC721Received.selector,
                "UNSAFE_RECEIVER"
            );
    }

    function supportsInterface(bytes4 i) external pure returns (bool) {
        return i == 0x01ffc9a7 || i == 0x80ac58cd || i == 0x5b5e139f;
    }

    function _str(uint256 v) private pure returns (string memory) {
        if (v == 0) return "0";
        uint256 n;
        for (uint256 x = v; x > 0; x /= 10) n++;
        bytes memory b = new bytes(n);
        for (; v > 0; v /= 10) b[--n] = bytes1(uint8(48 + (v % 10)));
        return string(b);
    }
}
