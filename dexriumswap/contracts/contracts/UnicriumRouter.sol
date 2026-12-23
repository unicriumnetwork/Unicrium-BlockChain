// SPDX-License-Identifier: GPL-3.0-or-later
// Based on Uniswap V2 (https://github.com/Uniswap/v2-core, v2-periphery), changed by Unicrium.
pragma solidity ^0.8.19;

import "./interfaces/IERC20.sol";
import "./libraries/UnicriumLibrary.sol";

/**
 * @title UnicriumRouter
 * @notice Router contract for swapping tokens and managing liquidity
 * @dev Main entry point for users interacting with Unicrium DEX
 */
contract UnicriumRouter {
    address public immutable factory;
    address public immutable WUNM;

    modifier ensure(uint256 deadline) {
        require(deadline >= block.timestamp, "UnicriumRouter: EXPIRED");
        _;
    }

    constructor(address _factory, address _WUNM) {
        factory = _factory;
        WUNM = _WUNM;
    }

    receive() external payable {
        assert(msg.sender == WUNM);
    }

    function _addLiquidity(
        address tokenA,
        address tokenB,
        uint256 amountADesired,
        uint256 amountBDesired,
        uint256 amountAMin,
        uint256 amountBMin
    ) internal returns (uint256 amountA, uint256 amountB) {
        if (IUnicriumFactory(factory).getPair(tokenA, tokenB) == address(0)) {
            IUnicriumFactory(factory).createPair(tokenA, tokenB);
        }
        
        (uint256 reserveA, uint256 reserveB) = UnicriumLibrary.getReserves(factory, tokenA, tokenB);
        
        if (reserveA == 0 && reserveB == 0) {
            (amountA, amountB) = (amountADesired, amountBDesired);
        } else {
            uint256 amountBOptimal = UnicriumLibrary.quote(amountADesired, reserveA, reserveB);
            if (amountBOptimal <= amountBDesired) {
                require(amountBOptimal >= amountBMin, "UnicriumRouter: INSUFFICIENT_B_AMOUNT");
                (amountA, amountB) = (amountADesired, amountBOptimal);
            } else {
                uint256 amountAOptimal = UnicriumLibrary.quote(amountBDesired, reserveB, reserveA);
                assert(amountAOptimal <= amountADesired);
                require(amountAOptimal >= amountAMin, "UnicriumRouter: INSUFFICIENT_A_AMOUNT");
                (amountA, amountB) = (amountAOptimal, amountBDesired);
            }
        }
    }

    function addLiquidity(
        address tokenA,
        address tokenB,
        uint256 amountADesired,
        uint256 amountBDesired,
        uint256 amountAMin,
        uint256 amountBMin,
        address to,
        uint256 deadline
    ) external ensure(deadline) returns (uint256 amountA, uint256 amountB, uint256 liquidity) {
        (amountA, amountB) = _addLiquidity(tokenA, tokenB, amountADesired, amountBDesired, amountAMin, amountBMin);
        address pair = UnicriumLibrary.pairFor(factory, tokenA, tokenB);
        _safeTransferFrom(tokenA, msg.sender, pair, amountA);
        _safeTransferFrom(tokenB, msg.sender, pair, amountB);
        liquidity = IUnicriumPair(pair).mint(to);
    }

    function addLiquidityUNM(
        address token,
        uint256 amountTokenDesired,
        uint256 amountTokenMin,
        uint256 amountUNMMin,
        address to,
        uint256 deadline
    ) external payable ensure(deadline) returns (uint256 amountToken, uint256 amountUNM, uint256 liquidity) {
        (amountToken, amountUNM) = _addLiquidity(
            token,
            WUNM,
            amountTokenDesired,
            msg.value,
            amountTokenMin,
            amountUNMMin
        );
        address pair = UnicriumLibrary.pairFor(factory, token, WUNM);
        _safeTransferFrom(token, msg.sender, pair, amountToken);
        IWUNM(WUNM).deposit{value: amountUNM}();
        assert(IWUNM(WUNM).transfer(pair, amountUNM));
        liquidity = IUnicriumPair(pair).mint(to);
        
        if (msg.value > amountUNM) {
            _safeTransferUNM(msg.sender, msg.value - amountUNM);
        }
    }

    function removeLiquidity(
        address tokenA,
        address tokenB,
        uint256 liquidity,
        uint256 amountAMin,
        uint256 amountBMin,
        address to,
        uint256 deadline
    ) public ensure(deadline) returns (uint256 amountA, uint256 amountB) {
        address pair = UnicriumLibrary.pairFor(factory, tokenA, tokenB);
        IUnicriumPair(pair).transferFrom(msg.sender, pair, liquidity);
        (uint256 amount0, uint256 amount1) = IUnicriumPair(pair).burn(to);
        (address token0,) = UnicriumLibrary.sortTokens(tokenA, tokenB);
        (amountA, amountB) = tokenA == token0 ? (amount0, amount1) : (amount1, amount0);
        require(amountA >= amountAMin, "UnicriumRouter: INSUFFICIENT_A_AMOUNT");
        require(amountB >= amountBMin, "UnicriumRouter: INSUFFICIENT_B_AMOUNT");
    }

    function removeLiquidityUNM(
        address token,
        uint256 liquidity,
        uint256 amountTokenMin,
        uint256 amountUNMMin,
        address to,
        uint256 deadline
    ) public ensure(deadline) returns (uint256 amountToken, uint256 amountUNM) {
        (amountToken, amountUNM) = removeLiquidity(
            token,
            WUNM,
            liquidity,
            amountTokenMin,
            amountUNMMin,
            address(this),
            deadline
        );
        _safeTransfer(token, to, amountToken);
        IWUNM(WUNM).withdraw(amountUNM);
        _safeTransferUNM(to, amountUNM);
    }

    function _swap(uint256[] memory amounts, address[] memory path, address _to) internal {
        for (uint256 i; i < path.length - 1; i++) {
            (address input, address output) = (path[i], path[i + 1]);
            (address token0,) = UnicriumLibrary.sortTokens(input, output);
            uint256 amountOut = amounts[i + 1];
            (uint256 amount0Out, uint256 amount1Out) = input == token0
                ? (uint256(0), amountOut)
                : (amountOut, uint256(0));
            address to = i < path.length - 2 ? UnicriumLibrary.pairFor(factory, output, path[i + 2]) : _to;
            IUnicriumPair(UnicriumLibrary.pairFor(factory, input, output)).swap(
                amount0Out,
                amount1Out,
                to,
                new bytes(0)
            );
        }
    }

    function swapExactTokensForTokens(
        uint256 amountIn,
        uint256 amountOutMin,
        address[] calldata path,
        address to,
        uint256 deadline
    ) external ensure(deadline) returns (uint256[] memory amounts) {
        amounts = UnicriumLibrary.getAmountsOut(factory, amountIn, path);
        require(amounts[amounts.length - 1] >= amountOutMin, "UnicriumRouter: INSUFFICIENT_OUTPUT_AMOUNT");
        _safeTransferFrom(path[0], msg.sender, UnicriumLibrary.pairFor(factory, path[0], path[1]), amounts[0]);
        _swap(amounts, path, to);
    }

    function swapTokensForExactTokens(
        uint256 amountOut,
        uint256 amountInMax,
        address[] calldata path,
        address to,
        uint256 deadline
    ) external ensure(deadline) returns (uint256[] memory amounts) {
        amounts = UnicriumLibrary.getAmountsIn(factory, amountOut, path);
        require(amounts[0] <= amountInMax, "UnicriumRouter: EXCESSIVE_INPUT_AMOUNT");
        _safeTransferFrom(path[0], msg.sender, UnicriumLibrary.pairFor(factory, path[0], path[1]), amounts[0]);
        _swap(amounts, path, to);
    }

    function swapExactUNMForTokens(
        uint256 amountOutMin,
        address[] calldata path,
        address to,
        uint256 deadline
    ) external payable ensure(deadline) returns (uint256[] memory amounts) {
        require(path[0] == WUNM, "UnicriumRouter: INVALID_PATH");
        amounts = UnicriumLibrary.getAmountsOut(factory, msg.value, path);
        require(amounts[amounts.length - 1] >= amountOutMin, "UnicriumRouter: INSUFFICIENT_OUTPUT_AMOUNT");
        IWUNM(WUNM).deposit{value: amounts[0]}();
        assert(IWUNM(WUNM).transfer(UnicriumLibrary.pairFor(factory, path[0], path[1]), amounts[0]));
        _swap(amounts, path, to);
    }

    function swapTokensForExactUNM(
        uint256 amountOut,
        uint256 amountInMax,
        address[] calldata path,
        address to,
        uint256 deadline
    ) external ensure(deadline) returns (uint256[] memory amounts) {
        require(path[path.length - 1] == WUNM, "UnicriumRouter: INVALID_PATH");
        amounts = UnicriumLibrary.getAmountsIn(factory, amountOut, path);
        require(amounts[0] <= amountInMax, "UnicriumRouter: EXCESSIVE_INPUT_AMOUNT");
        _safeTransferFrom(path[0], msg.sender, UnicriumLibrary.pairFor(factory, path[0], path[1]), amounts[0]);
        _swap(amounts, path, address(this));
        IWUNM(WUNM).withdraw(amounts[amounts.length - 1]);
        _safeTransferUNM(to, amounts[amounts.length - 1]);
    }

    function swapExactTokensForUNM(
        uint256 amountIn,
        uint256 amountOutMin,
        address[] calldata path,
        address to,
        uint256 deadline
    ) external ensure(deadline) returns (uint256[] memory amounts) {
        require(path[path.length - 1] == WUNM, "UnicriumRouter: INVALID_PATH");
        amounts = UnicriumLibrary.getAmountsOut(factory, amountIn, path);
        require(amounts[amounts.length - 1] >= amountOutMin, "UnicriumRouter: INSUFFICIENT_OUTPUT_AMOUNT");
        _safeTransferFrom(path[0], msg.sender, UnicriumLibrary.pairFor(factory, path[0], path[1]), amounts[0]);
        _swap(amounts, path, address(this));
        IWUNM(WUNM).withdraw(amounts[amounts.length - 1]);
        _safeTransferUNM(to, amounts[amounts.length - 1]);
    }

    function swapUNMForExactTokens(
        uint256 amountOut,
        address[] calldata path,
        address to,
        uint256 deadline
    ) external payable ensure(deadline) returns (uint256[] memory amounts) {
        require(path[0] == WUNM, "UnicriumRouter: INVALID_PATH");
        amounts = UnicriumLibrary.getAmountsIn(factory, amountOut, path);
        require(amounts[0] <= msg.value, "UnicriumRouter: EXCESSIVE_INPUT_AMOUNT");
        IWUNM(WUNM).deposit{value: amounts[0]}();
        assert(IWUNM(WUNM).transfer(UnicriumLibrary.pairFor(factory, path[0], path[1]), amounts[0]));
        _swap(amounts, path, to);
        if (msg.value > amounts[0]) {
            _safeTransferUNM(msg.sender, msg.value - amounts[0]);
        }
    }

    // ---- tokens that take a fee on transfer: measure what arrives ----

    function _swapSupportingFee(address[] memory path, address _to) internal {
        for (uint256 i; i < path.length - 1; i++) {
            (address input, address output) = (path[i], path[i + 1]);
            (address token0,) = UnicriumLibrary.sortTokens(input, output);
            address pair = UnicriumLibrary.pairFor(factory, input, output);
            uint256 amountOut;
            {
                (uint256 reserveIn, uint256 reserveOut) = UnicriumLibrary.getReserves(factory, input, output);
                uint256 amountIn = IERC20(input).balanceOf(pair) - reserveIn;
                amountOut = UnicriumLibrary.getAmountOut(amountIn, reserveIn, reserveOut);
            }
            (uint256 amount0Out, uint256 amount1Out) = input == token0
                ? (uint256(0), amountOut)
                : (amountOut, uint256(0));
            address to = i < path.length - 2 ? UnicriumLibrary.pairFor(factory, output, path[i + 2]) : _to;
            IUnicriumPair(pair).swap(amount0Out, amount1Out, to, new bytes(0));
        }
    }

    function swapExactTokensForTokensSupportingFeeOnTransferTokens(
        uint256 amountIn, uint256 amountOutMin, address[] calldata path, address to, uint256 deadline
    ) external ensure(deadline) {
        _safeTransferFrom(path[0], msg.sender, UnicriumLibrary.pairFor(factory, path[0], path[1]), amountIn);
        uint256 before = IERC20(path[path.length - 1]).balanceOf(to);
        _swapSupportingFee(path, to);
        require(IERC20(path[path.length - 1]).balanceOf(to) - before >= amountOutMin, "UnicriumRouter: INSUFFICIENT_OUTPUT_AMOUNT");
    }

    function swapExactUNMForTokensSupportingFeeOnTransferTokens(
        uint256 amountOutMin, address[] calldata path, address to, uint256 deadline
    ) external payable ensure(deadline) {
        require(path[0] == WUNM, "UnicriumRouter: INVALID_PATH");
        IWUNM(WUNM).deposit{value: msg.value}();
        assert(IWUNM(WUNM).transfer(UnicriumLibrary.pairFor(factory, path[0], path[1]), msg.value));
        uint256 before = IERC20(path[path.length - 1]).balanceOf(to);
        _swapSupportingFee(path, to);
        require(IERC20(path[path.length - 1]).balanceOf(to) - before >= amountOutMin, "UnicriumRouter: INSUFFICIENT_OUTPUT_AMOUNT");
    }

    function swapExactTokensForUNMSupportingFeeOnTransferTokens(
        uint256 amountIn, uint256 amountOutMin, address[] calldata path, address to, uint256 deadline
    ) external ensure(deadline) {
        require(path[path.length - 1] == WUNM, "UnicriumRouter: INVALID_PATH");
        _safeTransferFrom(path[0], msg.sender, UnicriumLibrary.pairFor(factory, path[0], path[1]), amountIn);
        uint256 before = IERC20(WUNM).balanceOf(address(this));
        _swapSupportingFee(path, address(this));
        uint256 amountOut = IERC20(WUNM).balanceOf(address(this)) - before;
        require(amountOut >= amountOutMin, "UnicriumRouter: INSUFFICIENT_OUTPUT_AMOUNT");
        IWUNM(WUNM).withdraw(amountOut);
        _safeTransferUNM(to, amountOut);
    }

    function removeLiquidityUNMSupportingFeeOnTransferTokens(
        address token, uint256 liquidity, uint256 amountTokenMin, uint256 amountUNMMin, address to, uint256 deadline
    ) external ensure(deadline) returns (uint256 amountUNM) {
        uint256 before = IERC20(token).balanceOf(address(this));
        (, amountUNM) = removeLiquidity(token, WUNM, liquidity, 0, amountUNMMin, address(this), deadline);
        uint256 got = IERC20(token).balanceOf(address(this)) - before;
        require(got >= amountTokenMin, "UnicriumRouter: INSUFFICIENT_A_AMOUNT");
        _safeTransfer(token, to, got);
        IWUNM(WUNM).withdraw(amountUNM);
        _safeTransferUNM(to, amountUNM);
    }

    function quote(uint256 amountA, uint256 reserveA, uint256 reserveB) public pure returns (uint256 amountB) {
        return UnicriumLibrary.quote(amountA, reserveA, reserveB);
    }

    function getAmountOut(uint256 amountIn, uint256 reserveIn, uint256 reserveOut) public pure returns (uint256 amountOut) {
        return UnicriumLibrary.getAmountOut(amountIn, reserveIn, reserveOut);
    }

    function getAmountIn(uint256 amountOut, uint256 reserveIn, uint256 reserveOut) public pure returns (uint256 amountIn) {
        return UnicriumLibrary.getAmountIn(amountOut, reserveIn, reserveOut);
    }

    function getAmountsOut(uint256 amountIn, address[] memory path) public view returns (uint256[] memory amounts) {
        return UnicriumLibrary.getAmountsOut(factory, amountIn, path);
    }

    function getAmountsIn(uint256 amountOut, address[] memory path) public view returns (uint256[] memory amounts) {
        return UnicriumLibrary.getAmountsIn(factory, amountOut, path);
    }

    function _safeTransfer(address token, address to, uint256 value) private {
        (bool success, bytes memory data) = token.call(abi.encodeWithSelector(IERC20.transfer.selector, to, value));
        require(success && (data.length == 0 || abi.decode(data, (bool))), "UnicriumRouter: TRANSFER_FAILED");
    }

    function _safeTransferFrom(address token, address from, address to, uint256 value) private {
        (bool success, bytes memory data) = token.call(abi.encodeWithSelector(IERC20.transferFrom.selector, from, to, value));
        require(success && (data.length == 0 || abi.decode(data, (bool))), "UnicriumRouter: TRANSFER_FROM_FAILED");
    }

    function _safeTransferUNM(address to, uint256 value) private {
        (bool success,) = to.call{value: value}(new bytes(0));
        require(success, "UnicriumRouter: UNM_TRANSFER_FAILED");
    }
}

interface IUnicriumFactory {
    function getPair(address tokenA, address tokenB) external view returns (address pair);
    function createPair(address tokenA, address tokenB) external returns (address pair);
}

interface IUnicriumPair {
    function mint(address to) external returns (uint256 liquidity);
    function burn(address to) external returns (uint256 amount0, uint256 amount1);
    function swap(uint256 amount0Out, uint256 amount1Out, address to, bytes calldata data) external;
    function transferFrom(address from, address to, uint256 value) external returns (bool);
}

interface IWUNM {
    function deposit() external payable;
    function transfer(address to, uint256 value) external returns (bool);
    function withdraw(uint256) external;
}
