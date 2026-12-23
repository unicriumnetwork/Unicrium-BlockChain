// SPDX-License-Identifier: GPL-3.0-or-later
// Based on Uniswap V2 (https://github.com/Uniswap/v2-core, v2-periphery), changed by Unicrium.
pragma solidity ^0.8.19;

library UQ112x112 {
    uint224 constant Q112 = 2**112;

    function encode(uint112 y) internal pure returns (uint224 z) {
        z = uint224(y) * Q112;
    }

    function uqdiv(uint224 x, uint112 y) internal pure returns (uint224 z) {
        z = x / uint224(y);
    }
}
