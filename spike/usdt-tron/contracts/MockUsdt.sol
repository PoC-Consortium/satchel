// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

// A minimal USDT-like TRC-20 (6 decimals) for the tests. Not the real token;
// the real USDT-TRON contract is pinned on-chain
// (TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t).
//
// It copies one defect of the real one on purpose: `transfer` returns `false`
// although it succeeded (the real contract's fee wrapper has no `return`;
// verified against mainnet and Nile, 2026-12-24). `transferFrom` returns
// `true`. Anything that settles the real token must work with this.
contract MockUsdt {
    string public constant name = "Mock Tether USD";
    string public constant symbol = "USDT";
    uint8  public constant decimals = 6;

    mapping(address => uint256) public balanceOf;
    mapping(address => mapping(address => uint256)) public allowance;

    event Transfer(address indexed from, address indexed to, uint256 value);
    event Approval(address indexed owner, address indexed spender, uint256 value);

    function mint(address to, uint256 value) external {
        balanceOf[to] += value;
        emit Transfer(address(0), to, value);
    }

    function approve(address spender, uint256 value) external returns (bool) {
        allowance[msg.sender][spender] = value;
        emit Approval(msg.sender, spender, value);
        return true;
    }

    function transfer(address to, uint256 value) external returns (bool) {
        _transfer(msg.sender, to, value);
        return false; // as the real USDT on TRON does
    }

    function transferFrom(address from, address to, uint256 value) external returns (bool) {
        uint256 a = allowance[from][msg.sender];
        require(a >= value, "allowance");
        if (a != type(uint256).max) allowance[from][msg.sender] = a - value;
        _transfer(from, to, value);
        return true;
    }

    function _transfer(address from, address to, uint256 value) private {
        require(balanceOf[from] >= value, "balance");
        balanceOf[from] -= value;
        balanceOf[to] += value;
        emit Transfer(from, to, value);
    }
}
