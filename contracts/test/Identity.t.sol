// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {IRailgun} from "../src/ShieldVault.sol";
import {ZecSwap} from "../src/ZecSwap.sol";
import {SwapFixture} from "./utils/SwapFixture.sol";

contract IdentityTest is SwapFixture {
    ZecSwap internal swaps;

    function setUp() public override {
        super.setUp();
        swaps = deploy(1 hours, 24 hours);
    }

    function testFuzz_aSwapIdIsItsMakerAndUserKeyAndNeverAnEscrowsId(
        address a,
        uint256[2] memory k,
        address b,
        uint256[2] memory l
    ) public view {
        bytes memory forward = new bytes(96);
        bytes memory reverse = new bytes(128);
        for (uint256 i; i < 20; ++i) {
            forward[12 + i] = bytes20(a)[i];
            reverse[12 + i] = bytes20(b)[i];
        }
        for (uint256 i; i < 64; ++i) {
            forward[32 + i] = bytes32(k[i / 32])[i % 32];
            reverse[32 + i] = bytes32(l[i / 32])[i % 32];
        }
        reverse[127] = 0x01;
        assertEq(swaps.swapId(a, k), keccak256(forward), "the wallets' layout of a swap id");
        assertEq(swaps.reverseSwapId(b, l), keccak256(reverse), "the wallets' layout of an escrow id");
        assertTrue(swaps.swapId(a, k) != swaps.reverseSwapId(b, l));
        assertTrue(swaps.swapId(a, k) != swaps.reverseSwapId(a, k));
    }

    function testFuzz_nobodyTakesASwapsIdByOpeningFirst(
        address intruder,
        uint256 ki,
        uint256 kj,
        bool asEscrow
    ) public {
        vm.assume(intruder != maker && intruder != address(0) && intruder.code.length == 0);
        ki = bound(ki, 0, 100);
        kj = bound(kj, 101, 200);
        (, uint256[2] memory e) = pair(ki);
        (, uint256[2] memory z) = pair(kj);
        uint64 t0 = uint64(block.timestamp + 1 hours);
        fund(swaps, intruder, AMOUNT);
        vm.prank(intruder);
        bytes32 taken = swaps.open(address(usdc), AMOUNT, e, z, intruder, t0, t0 + 1 hours, 0);
        assertTrue(
            taken != swaps.swapId(maker, z), "an intruder opening the user's key gets an id of its own"
        );
        if (asEscrow) {
            Case memory c = openEscrow(swaps, kj, ki, AMOUNT);
            assertEq(c.id, swaps.reverseSwapId(c.terms.maker, z));
            assertEq(stageOf(c), OPEN);
            ZecSwap.ReverseOpen memory forged = ZecSwap.ReverseOpen(
                intruder,
                c.terms.maker,
                address(usdc),
                AMOUNT,
                z,
                e,
                t0,
                t0 + 1 hours,
                commitmentOf(ki),
                t0 - 1
            );
            (address stranger, uint256 strangerKey) = makeAddrAndKey("stranger");
            assertTrue(stranger != c.terms.maker);
            usdc.mint(intruder, AMOUNT);
            vm.prank(intruder);
            usdc.approve(address(swaps), AMOUNT);
            (bool ok, bytes4 sel) = callAs(
                intruder,
                address(swaps),
                abi.encodeCall(ZecSwap.openReverse, (forged, signOpenReverse(swaps, strangerKey, forged)))
            );
            assertFalse(ok, "an escrow opens only on its escrower's signature");
            assertEq(sel, ZecSwap.BadSignature.selector);
        } else {
            vm.prank(maker);
            bytes32 id = swaps.open(address(usdc), AMOUNT, e, z, maker, t0, t0 + 1 hours, 0);
            assertEq(id, swaps.swapId(maker, z));
            assertTrue(id != taken);
        }
    }

    function testFuzz_aMakersShareIsSpentOnceWhateverFollows(uint256 ki, uint256 kj, uint8 then) public {
        ki = bound(ki, 0, 100);
        kj = bound(kj, 101, 200);
        Case memory c = openWith(swaps, ki, kj, AMOUNT, 0);
        then %= 4;
        if (then == 1) settle(c, true);
        if (then == 2) settle(c, false);
        (, uint256[2] memory other) = pair(kj + 1);
        uint64 t0 = uint64(block.timestamp + 1 hours);
        (bool ok, bytes4 sel) = callAs(
            maker,
            address(swaps),
            abi.encodeCall(
                ZecSwap.open, (address(usdc), AMOUNT, c.terms.makerKey, other, maker, t0, t0 + 1 hours, 0)
            )
        );
        assertFalse(ok, "a maker's share opens one swap");
        assertEq(sel, ZecSwap.KeyReused.selector);
        (, uint256[2] memory fresh) = pair(kj + 2);
        (ok, sel) = callAs(
            maker,
            address(swaps),
            abi.encodeCall(
                ZecSwap.open, (address(usdc), AMOUNT, fresh, c.terms.userKey, maker, t0, t0 + 1 hours, 0)
            )
        );
        assertFalse(ok, "a user's key is in one of a maker's swaps");
        assertEq(sel, ZecSwap.KeyReused.selector);
        address another = makeAddr("another maker");
        fund(swaps, another, AMOUNT);
        (ok,) = callAs(
            another,
            address(swaps),
            abi.encodeCall(
                ZecSwap.open, (address(usdc), AMOUNT, c.terms.makerKey, other, another, t0, t0 + 1 hours, 0)
            )
        );
        assertTrue(ok, "another maker's swaps are its own");
        if (then == 3) {
            (address escrower, uint256 key) = makeAddrAndKey("escrower");
            fund(swaps, escrower, AMOUNT);
            vm.prank(escrower);
            swaps.open(address(usdc), AMOUNT, other, c.terms.makerKey, escrower, t0, t0 + 1 hours, 0);
            ZecSwap.ReverseOpen memory r = ZecSwap.ReverseOpen(
                maker,
                escrower,
                address(usdc),
                AMOUNT,
                c.terms.userKey,
                other,
                t0,
                t0 + 1 hours,
                commitmentOf(3),
                t0 - 1
            );
            usdc.mint(adapt, AMOUNT);
            vm.prank(adapt);
            usdc.approve(address(swaps), AMOUNT);
            (ok, sel) = callAs(
                adapt,
                address(swaps),
                abi.encodeCall(ZecSwap.openReverse, (r, signOpenReverse(swaps, key, r)))
            );
            assertFalse(ok, "an escrower's share is spent across both directions");
            assertEq(sel, ZecSwap.KeyReused.selector);
        }
    }

    function testFuzz_aRescueTakesItsNonceInTurnAndItsDeadline(uint64 nonce, uint64 lateBy, uint8 rounds)
        public
    {
        Case memory c = openWith(swaps, 0, 1, AMOUNT, commitmentOf(1));
        settle(c, true);
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(1);
        vm.prank(relayer);
        swaps.payout(c.id, c.terms, npk, ct, 0, sign(swaps, c.authKey, payoutDigest(c, relayer, 0)));
        rounds = uint8(bound(rounds, 1, 5));
        for (uint64 n; n < rounds; ++n) {
            usdc.mint(swaps.vaultOf(c.id), AMOUNT);
            uint64 deadline = uint64(block.timestamp);
            uint64 wrong = nonce == n ? n + 1 : nonce;
            (bytes32 rnpk, IRailgun.ShieldCiphertext memory rct) = noteOf(100 + n);
            (bool ok, bytes4 sel) = rescueAt(c, rnpk, rct, wrong, deadline);
            assertFalse(ok, "a rescue under another nonce");
            assertEq(sel, ZecSwap.BadSignature.selector);
            uint256 snap = vm.snapshotState();
            vm.warp(uint256(deadline) + bound(lateBy, 1, 365 days));
            (ok, sel) = rescueAt(c, rnpk, rct, n, deadline);
            assertFalse(ok, "a rescue past its deadline");
            assertEq(sel, ZecSwap.Expired.selector);
            vm.revertToState(snap);
            (ok,) = rescueAt(c, rnpk, rct, n, deadline);
            assertTrue(ok, "a rescue at its deadline under its nonce");
            assertEq(swaps.rescueNonces(c.id), n + 1);
            (ok, sel) = rescueAt(c, rnpk, rct, n, deadline);
            assertFalse(ok, "a rescue's signature once");
            vm.warp(block.timestamp + 1);
        }
    }

    function rescueAt(
        Case memory c,
        bytes32 npk,
        IRailgun.ShieldCiphertext memory ct,
        uint64 nonce,
        uint64 deadline
    ) internal returns (bool, bytes4) {
        bytes32 structHash = keccak256(
            abi.encode(
                RESCUE_TYPEHASH, c.id, keccak256(abi.encode(npk, ct)), relayer, uint128(0), nonce, deadline
            )
        );
        bytes memory sig = sign(swaps, c.authKey, structHash);
        return callAs(
            relayer,
            address(swaps),
            abi.encodeCall(ZecSwap.rescue, (c.id, c.terms, npk, ct, 0, nonce, deadline, sig))
        );
    }
}
