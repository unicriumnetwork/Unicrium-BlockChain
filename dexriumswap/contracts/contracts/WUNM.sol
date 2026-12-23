// SPDX-License-Identifier: MIT
pragma solidity ^0.8.19;

/**
 * @title WUNM - Wrapped UNM
 * @notice ERC-20 wrapper for native UNM coin on Unicrium Network
 * @dev Deposit UNM to get WUNM, withdraw WUNM to get UNM back
 */
contract WUNM {
    string public name = "Wrapped UNM";
    string public symbol = "WUNM";
    uint8 public decimals = 18;

    event Approval(address indexed owner, address indexed spender, uint256 value);
    event Transfer(address indexed from, address indexed to, uint256 value);
    event Deposit(address indexed account, uint256 amount);
    event Withdrawal(address indexed account, uint256 amount);

    mapping(address => uint256) public balanceOf;
    mapping(address => mapping(address => uint256)) public allowance;

    /**
     * @notice Deposit UNM and receive WUNM
     */
    function deposit() public payable {
        balanceOf[msg.sender] += msg.value;
        emit Deposit(msg.sender, msg.value);
        emit Transfer(address(0), msg.sender, msg.value);
    }

    /**
     * @notice Withdraw UNM by burning WUNM
     * @param amount Amount of WUNM to withdraw
     */
    function withdraw(uint256 amount) public {
        require(balanceOf[msg.sender] >= amount, "WUNM: insufficient balance");
        balanceOf[msg.sender] -= amount;
        payable(msg.sender).transfer(amount);
        emit Withdrawal(msg.sender, amount);
        emit Transfer(msg.sender, address(0), amount);
    }

    /**
     * @notice Get total supply (equals contract's UNM balance)
     */
    function totalSupply() public view returns (uint256) {
        return address(this).balance;
    }

    /**
     * @notice Approve spender to use tokens
     */
    function approve(address spender, uint256 amount) public returns (bool) {
        allowance[msg.sender][spender] = amount;
        emit Approval(msg.sender, spender, amount);
        return true;
    }

    /**
     * @notice Transfer tokens to recipient
     */
    function transfer(address to, uint256 amount) public returns (bool) {
        return transferFrom(msg.sender, to, amount);
    }

    /**
     * @notice Transfer tokens from sender to recipient
     */
    function transferFrom(address from, address to, uint256 amount) public returns (bool) {
        require(balanceOf[from] >= amount, "WUNM: insufficient balance");

        if (from != msg.sender && allowance[from][msg.sender] != type(uint256).max) {
            require(allowance[from][msg.sender] >= amount, "WUNM: insufficient allowance");
            allowance[from][msg.sender] -= amount;
        }

        balanceOf[from] -= amount;
        balanceOf[to] += amount;

        emit Transfer(from, to, amount);
        return true;
    }

    /**
     * @notice Receive UNM and mint WUNM
     */
    receive() external payable {
        deposit();
    }
}
