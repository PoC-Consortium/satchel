// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

// =============================================================================
// THROWAWAY SPIKE (Phase 0 of docs/design/usdt-tron.md). NOT PRODUCTION CODE.
// Purpose: prove the atomic-swap mechanism on a TVM/EVM chain — specifically
// that a hashlock produced by Satchel's Bitcoin HTLC side (H = SHA256(s), with
// a 32-byte preimage s) locks and unlocks this contract with the SAME secret.
// It is deliberately kept out of the engine. A real deployment needs the
// external audit called for in the design (§6) before any funds move.
// =============================================================================

/// Minimal TRC-20 / ERC-20 surface this contract uses.
interface ITRC20 {
    function balanceOf(address owner) external view returns (uint256);
    function transfer(address to, uint256 value) external returns (bool);
    function transferFrom(address from, address to, uint256 value) external returns (bool);
}

/// An immutable hash-time-locked contract for a single pinned TRC-20 token
/// (USDT on TRON). No owner, no admin, no upgradeability, no pause, no fee.
/// One canonical deployment holds many per-swap entries keyed by a commitment
/// over the full swap parameters (design §2.1/§2.2).
contract PactHtlcTrc20 {
    struct Lock {
        address funder;    // refund recipient (the party who locked the tokens)
        address receiver;  // claim recipient (fixed at newSwap)
        uint256 amount;    // token base units (USDT: 6 decimals)
        uint64  timelock;  // absolute unix seconds; refund allowed once >= this
        bool    claimed;
        bool    refunded;
    }

    /// The one token this contract escrows (USDT). Pinned at deploy; part of
    /// the coin fingerprint on the Satchel side (design §5.3).
    address public immutable token;

    /// Per-swap entries, keyed by the commitment id (see `swapId`).
    mapping(bytes32 => Lock) public locks;

    /// The secret each claimed entry was opened with, keyed like `locks`; zero
    /// until then. The counterparty reads it here to unlock the other leg.
    /// It is contract state, so any node of the network can serve it (the
    /// `Claimed` event carries the same value, but only indexing services
    /// keep events). Nothing is disclosed that the claim transaction has not
    /// already made public.
    mapping(bytes32 => bytes32) public secrets;

    /// Reentrancy guard. The escrowed token is pinned (USDT, no transfer hooks)
    /// and every state-changing path follows checks-effects-interactions, so
    /// reentrancy is already impossible; this is cheap defense-in-depth against
    /// a future mis-pin and one less thing for an auditor to have to reason out.
    uint256 private _lock = 1;
    modifier nonReentrant() {
        require(_lock == 1, "reentrant");
        _lock = 2;
        _;
        _lock = 1;
    }

    event Funded(
        bytes32 indexed id,
        bytes32 hashlock,
        address indexed funder,
        address indexed receiver,
        uint256 amount,
        uint64  timelock
    );
    event Claimed(bytes32 indexed id, bytes32 preimage);
    event Refunded(bytes32 indexed id);

    constructor(address token_) {
        require(token_ != address(0), "token=0");
        token = token_;
    }

    /// The commitment id binds EVERY swap parameter, so a replayed or mismatched
    /// hashlock can never collide with or hijack another live entry
    /// (design §2.2; mirrors the spec's "swap anchors MUST be unique" rule).
    function swapId(
        bytes32 hashlock,
        address funder,
        address receiver,
        uint256 amount,
        uint64  timelock
    ) public pure returns (bytes32) {
        return keccak256(abi.encode(hashlock, funder, receiver, amount, timelock));
    }

    /// The hashlock check, exposed as a pure function so the equivalence with
    /// Satchel's Bitcoin `OP_SHA256` can be asserted directly in tests.
    ///
    /// CRITICAL (design §1.1, §2.2): the preimage is typed `bytes32` and hashed
    /// with the SHA-256 precompile over EXACTLY its 32 bytes. `abi.encodePacked`
    /// of a `bytes32` is those 32 bytes with no length prefix and no extra
    /// padding, so `sha256Of(s)` equals Bitcoin's `SHA256(s)` byte-for-byte.
    /// A dynamic `bytes` preimage would be ABI-padded and would NOT match — the
    /// single most dangerous mistake on this leg.
    function sha256Of(bytes32 preimage) public pure returns (bytes32) {
        return sha256(abi.encodePacked(preimage));
    }

    /// Lock `amount` of the token under `hashlock`, claimable by `receiver` with
    /// the preimage, refundable to the caller after `timelock`. Caller must have
    /// approved exactly `amount` to this contract first.
    function newSwap(
        bytes32 hashlock,
        address receiver,
        uint256 amount,
        uint64  timelock
    ) external nonReentrant returns (bytes32 id) {
        require(receiver != address(0), "receiver=0");
        // An entry that pays the escrow itself could never settle (see the
        // balance check in `_safeTransfer`); the tokens would be stuck.
        require(receiver != address(this), "receiver=escrow");
        require(amount > 0, "amount=0");
        require(timelock > block.timestamp, "timelock in past");

        id = swapId(hashlock, msg.sender, receiver, amount, timelock);
        require(locks[id].amount == 0, "swap exists");

        locks[id] = Lock({
            funder: msg.sender,
            receiver: receiver,
            amount: amount,
            timelock: timelock,
            claimed: false,
            refunded: false
        });

        // Pull the escrow in. Effects are already recorded (CEI).
        _safeTransferFrom(msg.sender, address(this), amount);
        emit Funded(id, hashlock, msg.sender, receiver, amount, timelock);
    }

    /// Reveal the preimage and release the escrow to the fixed `receiver`.
    /// Anyone may submit it; the funds only ever go to `receiver`, so there is
    /// no front-running value and a watchtower/counterparty may push the claim
    /// (design §2.2). Revealing `preimage` here is what the Bitcoin-side
    /// counterparty reads to unlock the other leg.
    function claim(
        bytes32 hashlock,
        address funder,
        address receiver,
        uint256 amount,
        uint64  timelock,
        bytes32 preimage
    ) external nonReentrant {
        require(sha256Of(preimage) == hashlock, "bad preimage");
        bytes32 id = swapId(hashlock, funder, receiver, amount, timelock);
        Lock storage l = locks[id];
        require(l.amount != 0, "no swap");
        require(!l.claimed && !l.refunded, "settled");

        l.claimed = true; // effects before interaction (CEI)
        secrets[id] = preimage;
        _safeTransfer(l.receiver, l.amount);
        emit Claimed(id, preimage);
    }

    /// Return the escrow to `funder` once the timelock has passed. Anyone may
    /// submit it; funds only go to `funder`.
    function refund(
        bytes32 hashlock,
        address funder,
        address receiver,
        uint256 amount,
        uint64  timelock
    ) external nonReentrant {
        bytes32 id = swapId(hashlock, funder, receiver, amount, timelock);
        Lock storage l = locks[id];
        require(l.amount != 0, "no swap");
        require(!l.claimed && !l.refunded, "settled");
        require(block.timestamp >= l.timelock, "too early");

        l.refunded = true; // effect before interaction (CEI)
        _safeTransfer(l.funder, l.amount);
        emit Refunded(id);
    }

    // --- Token movement, judged by this contract's own balance ---------------
    // A token's return value is not trusted. The real USDT on TRON returns
    // `false` from a `transfer` that succeeded (its `transferFrom` returns
    // `true`); USDT on Ethereum returns nothing; other tokens return `false`
    // and move nothing. What the escrow needs to know is whether its own
    // balance changed by exactly the amount, so that is what is checked: the
    // call must not revert, and the balance must have moved by `value`.
    // A token that keeps a fee on the way in therefore cannot be locked, and
    // one that would pay out more or less than the entry holds cannot settle.

    function _balance() private view returns (uint256) {
        return ITRC20(token).balanceOf(address(this));
    }

    function _safeTransfer(address to, uint256 value) private {
        uint256 before = _balance();
        (bool ok, ) = token.call(abi.encodeWithSelector(ITRC20.transfer.selector, to, value));
        require(ok, "transfer failed");
        // Paying the escrow itself would leave the balance unchanged; such an
        // entry cannot be created by an honest party and is not worth a path.
        require(before - _balance() == value, "transfer failed");
    }

    function _safeTransferFrom(address from, address to, uint256 value) private {
        uint256 before = _balance();
        (bool ok, ) =
            token.call(abi.encodeWithSelector(ITRC20.transferFrom.selector, from, to, value));
        require(ok, "transferFrom failed");
        require(_balance() - before == value, "transferFrom failed");
    }
}
