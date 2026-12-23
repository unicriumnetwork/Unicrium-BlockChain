// SPDX-License-Identifier: MIT
pragma solidity ^0.8.19;
interface M { function list(address,uint256,uint96) external; function buy(address,uint256,address) external payable; }
interface N { function setApprovalForAll(address,bool) external; }
contract EvilSeller { M m; address nft; uint256 id; bool public tried; bool public reentered;
 function go(address m_,address n,uint256 i,uint96 p) external { m=M(m_);nft=n;id=i;N(n).setApprovalForAll(m_,true);m.list(n,i,p); }
 receive() external payable { tried=true; try m.buy{value:msg.value}(nft,id,address(this)) { reentered=true; } catch {} } }
