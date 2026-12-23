// SPDX-License-Identifier: MIT
pragma solidity ^0.8.19;
contract T { string public name; string public symbol; uint8 public decimals; uint public totalSupply; uint public fee; mapping(address=>uint) public balanceOf; mapping(address=>mapping(address=>uint)) public allowance;
 event Transfer(address indexed f,address indexed t,uint v);
 constructor(string memory s,uint8 d,uint sup,uint f_){name=s;symbol=s;decimals=d;fee=f_;totalSupply=sup;balanceOf[msg.sender]=sup;}
 function approve(address s,uint v) external returns(bool){allowance[msg.sender][s]=v;return true;}
 function _t(address f,address t,uint v) internal virtual {balanceOf[f]-=v;uint x=v*fee/100;balanceOf[t]+=v-x;totalSupply-=x;emit Transfer(f,t,v-x);}
 function transfer(address t,uint v) external returns(bool){_t(msg.sender,t,v);return true;}
 function transferFrom(address f,address t,uint v) external returns(bool){allowance[f][msg.sender]-=v;_t(f,t,v);return true;} }
contract NoRet { uint public totalSupply=1e24; mapping(address=>uint) public balanceOf; mapping(address=>mapping(address=>uint)) public allowance; uint8 public decimals=18;
 constructor(){balanceOf[msg.sender]=1e24;} function approve(address s,uint v) external {allowance[msg.sender][s]=v;}
 function transfer(address t,uint v) external {balanceOf[msg.sender]-=v;balanceOf[t]+=v;} function transferFrom(address f,address t,uint v) external {allowance[f][msg.sender]-=v;balanceOf[f]-=v;balanceOf[t]+=v;} }
interface P { function swap(uint,uint,address,bytes calldata) external; function skim(address) external; function sync() external; }
contract Evil is T { address public pair; constructor() T("EVIL",18,1e24,0){} function arm(address p) external {pair=p;}
 function _t(address f,address t,uint v) internal override { if(pair!=address(0)&&f==pair){ P(pair).skim(address(this)); } super._t(f,t,v);} }
