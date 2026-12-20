// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

// THROWAWAY SPIKE — token variants to exercise the SafeTransfer path.
// Many real stablecoins are not cleanly ERC-20 compliant: some return no bool
// (the canonical example is USDT on Ethereum). The escrow pins USDT, but the
// SafeTransfer helper must still behave correctly for the non-standard shapes.

/// Returns NO boolean from transfer/transferFrom (void). SafeTransfer must
/// treat empty return data as success.
contract NoReturnUsdt {
    uint8 public constant decimals = 6;
    mapping(address => uint256) public balanceOf;
    mapping(address => mapping(address => uint256)) public allowance;

    function mint(address to, uint256 v) external { balanceOf[to] += v; }
    function approve(address s, uint256 v) external { allowance[msg.sender][s] = v; }

    function transfer(address to, uint256 v) external {
        require(balanceOf[msg.sender] >= v, "bal");
        balanceOf[msg.sender] -= v; balanceOf[to] += v;
    }
    function transferFrom(address f, address to, uint256 v) external {
        require(allowance[f][msg.sender] >= v, "allow");
        require(balanceOf[f] >= v, "bal");
        allowance[f][msg.sender] -= v; balanceOf[f] -= v; balanceOf[to] += v;
    }
}

/// transfer/transferFrom return `false` instead of reverting. SafeTransfer must
/// turn a false return into a revert (never silently lose the escrow).
contract FalseUsdt {
    uint8 public constant decimals = 6;
    mapping(address => uint256) public balanceOf;
    mapping(address => mapping(address => uint256)) public allowance;

    function mint(address to, uint256 v) external { balanceOf[to] += v; }
    function approve(address s, uint256 v) external returns (bool) { allowance[msg.sender][s] = v; return true; }
    function transfer(address, uint256) external pure returns (bool) { return false; }
    function transferFrom(address, address, uint256) external pure returns (bool) { return false; }
}
