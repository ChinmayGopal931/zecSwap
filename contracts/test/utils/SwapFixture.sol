// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {IRailgun} from "../../src/ShieldVault.sol";
import {ZecSwap} from "../../src/ZecSwap.sol";
import {WindowsBase} from "./WindowsBase.sol";

abstract contract SwapFixture is WindowsBase {
    uint256 internal constant SECP256K1_N = 0xfffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141;

    address internal relayer = makeAddr("relayer");

    function noteOf(uint256 seed) internal pure returns (bytes32 npk, IRailgun.ShieldCiphertext memory ct) {
        npk = keccak256(abi.encode("npk", seed));
        ct.encryptedBundle =
            [keccak256(abi.encode(seed, 0)), keccak256(abi.encode(seed, 1)), keccak256(abi.encode(seed, 2))];
        ct.shieldKey = keccak256(abi.encode(seed, "shield key"));
    }

    function commitmentOf(uint256 seed) internal pure returns (bytes32) {
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(seed);
        return keccak256(abi.encode(npk, ct));
    }

    function openWith(ZecSwap swaps, uint256 ki, uint256 kj, uint128 amount, bytes32 note)
        internal
        returns (Case memory c)
    {
        uint256[2] memory e;
        uint256[2] memory z;
        (c.refundShare, e) = pair(ki);
        (c.claimShare, z) = pair(kj);
        address user;
        (user, c.authKey) = makeAddrAndKey(string.concat("user-", vm.toString(ki), "-", vm.toString(kj)));
        uint64 t0 = uint64(block.timestamp + swaps.MIN_WINDOW());
        uint64 t1 = uint64(t0 + swaps.MIN_WINDOW());
        c.terms = ZecSwap.Terms(maker, address(usdc), amount, e, z, user, t0, t1, note);
        c.swaps = swaps;
        c.fwd = true;
        vm.prank(maker);
        c.id = swaps.open(address(usdc), amount, e, z, user, t0, t1, note);
    }

    function openEscrow(ZecSwap swaps, uint256 ki, uint256 kj, uint128 amount)
        internal
        returns (Case memory c)
    {
        uint256[2] memory m;
        uint256[2] memory u;
        (c.claimShare, m) = pair(ki);
        (c.refundShare, u) = pair(kj);
        address escrower;
        (escrower, c.authKey) =
            makeAddrAndKey(string.concat("escrower-", vm.toString(ki), "-", vm.toString(kj)));
        c.refundNote = commitmentOf(kj);
        uint64 t0 = uint64(block.timestamp + swaps.MIN_WINDOW());
        ZecSwap.ReverseOpen memory r = ZecSwap.ReverseOpen(
            makeAddr("zec-maker"),
            escrower,
            address(usdc),
            amount,
            m,
            u,
            t0,
            t0 + uint64(swaps.MIN_WINDOW()),
            c.refundNote,
            t0 - 1
        );
        c.id = fundReverse(swaps, r, signOpenReverse(swaps, c.authKey, r));
        c.swaps = swaps;
        c.zecMaker = r.maker;
        c.terms = ZecSwap.Terms(escrower, address(usdc), amount, u, m, r.maker, r.t0, r.t1, 0);
    }

    function settle(Case memory c, bool claimIt) internal {
        if (claimIt && !c.fwd) {
            (bool readied,) = doReady(c, uint64(block.timestamp));
            assertTrue(readied, "ready");
        }
        if (claimIt && c.fwd && block.timestamp < c.terms.t0) vm.warp(c.terms.t0);
        if (!claimIt && c.fwd && block.timestamp >= c.terms.t0) vm.warp(c.terms.t1);
        (bool ok,) = claimIt ? doClaim(c, c.claimShare) : doRefund(c, c.refundShare);
        assertTrue(ok, "settle");
    }

    function payoutDigest(Case memory c, address via, uint128 fee) internal pure returns (bytes32) {
        return keccak256(abi.encode(PAYOUT_TYPEHASH, c.id, via, fee));
    }

    function payoutToDigest(Case memory c, address to, address via, uint128 fee)
        internal
        pure
        returns (bytes32)
    {
        return keccak256(abi.encode(PAYOUT_TO_TYPEHASH, c.id, to, via, fee));
    }

    function refundPayoutDigest(Case memory c, address via, uint128 fee) internal pure returns (bytes32) {
        return keccak256(abi.encode(REFUND_PAYOUT_TYPEHASH, c.id, via, fee));
    }

    function rescueDigest(
        Case memory c,
        uint256 seed,
        address via,
        uint128 fee,
        uint64 nonce,
        uint64 deadline
    ) internal pure returns (bytes32) {
        return keccak256(abi.encode(RESCUE_TYPEHASH, c.id, commitmentOf(seed), via, fee, nonce, deadline));
    }

    function callAs(address who, address target, bytes memory data) internal returns (bool ok, bytes4 sel) {
        bytes memory ret;
        vm.prank(who);
        (ok, ret) = target.call(data);
        sel = selectorOf(ret);
    }
}
