// SPDX-License-Identifier: MIT
pragma solidity ^0.8.19;

interface IRouterLite {
    function swapExactTokensForUNMSupportingFeeOnTransferTokens(uint256, uint256, address[] calldata, address, uint256) external;
    function addLiquidityUNM(address, uint256, uint256, uint256, address, uint256) external payable returns (uint256, uint256, uint256);
}

/// Reflection token for the Dexrium simulation on the Unicrium test network.
/// Every transfer, except by the creator, takes 5%: 2% is shared among holders,
/// 1% is burned, 2% is turned into liquidity whose LP tokens go to a dead address.
/// No owner: the only privileged call is a one-time init. No monetary value.
contract ReflectToken {
    string public name;
    string public symbol;
    uint8 public constant decimals = 18;
    uint16 public constant taxBps = 500;
    address private constant DEAD = 0x000000000000000000000000000000000000dEaD;

    uint256 private _t; // total supply
    uint256 private _r; // reflected supply
    mapping(address => uint256) private _rOwned;
    mapping(address => uint256) private _tOwned; // only for accounts outside reflection
    mapping(address => mapping(address => uint256)) public allowance;

    address public immutable creator;
    address public pair;
    address public router;
    address public wunm;
    uint256 public immutable liquifyAt;
    bool private _inLiquify;

    event Transfer(address indexed from, address indexed to, uint256 value);
    event Approval(address indexed owner, address indexed spender, uint256 value);
    event Liquified(uint256 tokens, uint256 unm);

    constructor(string memory n, string memory s, uint256 supply) {
        name = n;
        symbol = s;
        _t = supply;
        _r = type(uint256).max - (type(uint256).max % supply);
        creator = msg.sender;
        _rOwned[msg.sender] = _r;
        liquifyAt = supply / 2000;
        emit Transfer(address(0), msg.sender, supply);
    }

    receive() external payable {}

    /// Once, by the creator, before any liquidity exists.
    function init(address pair_, address router_, address wunm_) external {
        require(msg.sender == creator && pair == address(0) && pair_ != address(0), "INIT");
        pair = pair_;
        router = router_;
        wunm = wunm_;
        allowance[address(this)][router_] = type(uint256).max;
    }

    function totalSupply() external view returns (uint256) {
        return _t;
    }

    function _outside(address a) private view returns (bool) {
        return a == pair || a == address(this) || a == DEAD;
    }

    function _rate() private view returns (uint256) {
        uint256 out = _tOwned[pair] + _tOwned[address(this)] + _tOwned[DEAD];
        uint256 rOut = out == 0 ? 0 : _rOwned[pair] + _rOwned[address(this)] + _rOwned[DEAD];
        if (out >= _t || rOut >= _r) return _r / _t;
        return (_r - rOut) / (_t - out);
    }

    function balanceOf(address a) public view returns (uint256) {
        return _outside(a) ? _tOwned[a] : _rOwned[a] / _rate();
    }

    function approve(address s, uint256 v) external returns (bool) {
        allowance[msg.sender][s] = v;
        emit Approval(msg.sender, s, v);
        return true;
    }

    function transfer(address to, uint256 v) external returns (bool) {
        _transfer(msg.sender, to, v);
        return true;
    }

    function transferFrom(address from, address to, uint256 v) external returns (bool) {
        uint256 a = allowance[from][msg.sender];
        if (a != type(uint256).max) allowance[from][msg.sender] = a - v;
        _transfer(from, to, v);
        return true;
    }

    function _transfer(address from, address to, uint256 v) private {
        require(to != address(0), "ZERO_ADDRESS");
        require(balanceOf(from) >= v, "BALANCE");
        if (to == pair && from != creator && from != address(this) && !_inLiquify && _tOwned[address(this)] >= liquifyAt) _liquify();

        bool free = from == creator || to == creator || from == address(this) || to == address(this);
        uint256 refl = free ? 0 : (v * 2) / 100;
        uint256 burn = free ? 0 : v / 100;
        uint256 liq = free ? 0 : (v * 2) / 100;
        uint256 net = v - refl - burn - liq;
        uint256 rate = _rate();

        _sub(from, v, rate);
        _add(to, net, rate);
        emit Transfer(from, to, net);
        if (liq > 0) {
            _add(address(this), liq, rate);
            emit Transfer(from, address(this), liq);
        }
        if (burn > 0) {
            _t -= burn;
            _r -= burn * rate;
            emit Transfer(from, address(0), burn);
        }
        if (refl > 0) _r -= refl * rate;
    }

    function _sub(address a, uint256 v, uint256 rate) private {
        uint256 x = v * rate;
        _rOwned[a] = _rOwned[a] > x ? _rOwned[a] - x : 0;
        if (_outside(a)) _tOwned[a] -= v;
    }

    function _add(address a, uint256 v, uint256 rate) private {
        _rOwned[a] += v * rate;
        if (_outside(a)) _tOwned[a] += v;
    }

    function _liquify() private {
        _inLiquify = true;
        uint256 all = liquifyAt;
        uint256 half = all / 2;
        address[] memory path = new address[](2);
        path[0] = address(this);
        path[1] = wunm;
        uint256 b = address(this).balance;
        // Never block a holder's sale because the side swap failed.
        try IRouterLite(router).swapExactTokensForUNMSupportingFeeOnTransferTokens(half, 0, path, address(this), block.timestamp) {
            uint256 got = address(this).balance - b;
            try IRouterLite(router).addLiquidityUNM{value: got}(address(this), all - half, 0, 0, DEAD, block.timestamp) {
                emit Liquified(half, got);
            } catch {}
        } catch {}
        _inLiquify = false;
    }
}
