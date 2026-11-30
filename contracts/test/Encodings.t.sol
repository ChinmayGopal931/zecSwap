// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {IRailgun} from "../src/ShieldVault.sol";
import {ZecSwap} from "../src/ZecSwap.sol";
import {SwapFixture} from "./utils/SwapFixture.sol";

contract EncodingsTest is SwapFixture {
    uint256 internal constant ENTRY_POINTS = 16;

    struct Call {
        address from;
        bytes data;
        uint256[] words;
        uint256[] widths;
        uint256 signatureAt;
        bytes32 id;
    }

    ZecSwap internal swaps;
    address internal recipient = makeAddr("recipient");
    address internal zecMaker = makeAddr("zec-maker");

    function setUp() public override {
        super.setUp();
        swaps = deploy(1 hours, 24 hours);
    }

    function test_aDirtyHighBitInAnyNarrowWordReverts() public {
        for (uint256 i; i < ENTRY_POINTS; ++i) {
            uint256 snap = vm.snapshotState();
            Call memory call = entry(i);
            bytes32 before = state(call.id);
            for (uint256 w; w < call.words.length; ++w) {
                uint256[3] memory bits = [call.widths[w], call.widths[w] + 7, 255];
                for (uint256 b; b < bits.length; ++b) {
                    bytes memory dirty = bytes.concat(call.data);
                    uint256 at = 4 + 32 * call.words[w];
                    uint256 word = uint256(bytes32(load(dirty, at))) | (uint256(1) << bits[b]);
                    store(dirty, at, bytes32(word));
                    vm.prank(call.from);
                    (bool ok, bytes memory ret) = address(swaps).call(dirty);
                    assertFalse(ok, "a dirty word decodes");
                    assertEq(ret.length, 0, "the decoder refuses a dirty word before anything else");
                    assertEq(state(call.id), before);
                }
            }
            (bool clean,) = lands(call, call.data);
            assertTrue(clean, "the canonical call");
            vm.revertToState(snap);
        }
    }

    function test_aCallOnASwapTakesOnlyTheTermsItOpenedWith() public {
        for (uint256 i = 4; i < 15; ++i) {
            if (i == 10) continue;
            uint256 snap = vm.snapshotState();
            Call memory call = entry(i);
            bytes32 before = state(call.id);
            for (uint256 w = 1; w <= 11; ++w) {
                bytes memory altered = bytes.concat(call.data);
                uint256 at = 4 + 32 * w;
                store(altered, at, bytes32(uint256(bytes32(load(altered, at))) ^ 1));
                vm.prank(call.from);
                (bool ok, bytes memory ret) = address(swaps).call(altered);
                assertFalse(ok, "a call under terms the swap did not open with");
                assertEq(selectorOf(ret), ZecSwap.WrongTerms.selector);
                assertEq(state(call.id), before);
            }
            vm.revertToState(snap);
        }
    }

    /// forge-config: default.fuzz.runs = 48
    /// forge-config: soak.fuzz.runs = 4096
    function testFuzz_anEncodingThatDecodesAlikeActsAlike(bytes memory trailing, uint8 gap, bytes32 padding)
        public
    {
        for (uint256 i; i < ENTRY_POINTS; ++i) {
            uint256 snap = vm.snapshotState();
            Call memory call = entry(i);
            (bool ok, bytes32 canonical) = lands(call, call.data);
            assertTrue(ok, "the canonical call");
            vm.revertToState(snap);
            call = entry(i);
            (bool trailed, bytes32 afterTrailing) = lands(call, bytes.concat(call.data, trailing));
            assertTrue(trailed, "trailing bytes are ignored");
            assertEq(afterTrailing, canonical, "trailing bytes change nothing");
            vm.revertToState(snap);
            if (call.signatureAt == 0) continue;
            call = entry(i);
            (bool moved, bytes32 afterMoving) = lands(call, relocated(call, gap % 4, padding));
            assertTrue(moved, "a signature anywhere its offset points");
            assertEq(afterMoving, canonical, "where the signature sits changes nothing");
            vm.revertToState(snap);
        }
    }

    function entry(uint256 i) internal returns (Call memory call) {
        uint256[6] memory terms = [uint256(2), 3, 4, 9, 10, 11];
        uint256[6] memory termWidths = [uint256(160), 160, 128, 160, 64, 64];
        call.from = maker;
        if (i == 0) {
            usdc.mint(maker, AMOUNT);
            call.data = abi.encodeCall(ZecSwap.deposit, (address(usdc), AMOUNT));
            (call.words, call.widths) = list2(0, 160, type(uint256).max, 0);
        } else if (i == 1) {
            call.data = abi.encodeCall(ZecSwap.withdraw, (address(usdc), AMOUNT, recipient));
            (call.words, call.widths) = list2(0, 160, 2, 160);
        } else if (i == 2) {
            (, uint256[2] memory e) = pair(0);
            (, uint256[2] memory z) = pair(1);
            uint64 t0 = uint64(block.timestamp + 1 hours);
            call.data = abi.encodeCall(
                ZecSwap.open, (address(usdc), AMOUNT, e, z, recipient, t0, t0 + 1 hours, commitmentOf(1))
            );
            call.id = swaps.swapId(maker, z);
            call.words = new uint256[](5);
            call.widths = new uint256[](5);
            (call.words[0], call.words[1], call.words[2], call.words[3], call.words[4]) = (0, 1, 6, 7, 8);
            (call.widths[0], call.widths[1], call.widths[2], call.widths[3], call.widths[4]) =
                (160, 128, 160, 64, 64);
        } else if (i == 3) {
            Case memory c;
            uint64 t0 = uint64(block.timestamp + 1 hours);
            ZecSwap.ReverseOpen memory r = ZecSwap.ReverseOpen(
                makeAddr("zec-maker"),
                address(0),
                address(usdc),
                AMOUNT,
                [uint256(0), 0],
                [uint256(0), 0],
                t0,
                t0 + 1 hours,
                commitmentOf(3),
                t0 - 1
            );
            (r.user, c.authKey) = makeAddrAndKey("escrower");
            (, r.makerKey) = pair(2);
            (, r.userKey) = pair(3);
            usdc.mint(adapt, AMOUNT);
            vm.prank(adapt);
            usdc.approve(address(swaps), AMOUNT);
            call.from = adapt;
            call.data = abi.encodeCall(ZecSwap.openReverse, (r, signOpenReverse(swaps, c.authKey, r)));
            call.words = new uint256[](7);
            call.widths = new uint256[](7);
            uint256[7] memory at = [uint256(0), 1, 2, 3, 8, 9, 11];
            uint256[7] memory width = [uint256(160), 160, 160, 128, 64, 64, 64];
            for (uint256 k; k < 7; ++k) {
                (call.words[k], call.widths[k]) = (at[k], width[k]);
            }
            call.signatureAt = 12;
            call.id = swaps.reverseSwapId(r.user, r.makerKey);
            return call;
        } else {
            return onSwap(i, terms, termWidths);
        }
    }

    function onSwap(uint256 i, uint256[6] memory terms, uint256[6] memory termWidths)
        internal
        returns (Call memory call)
    {
        bool railgun = i == 9 || i == 13;
        bool escrow = i == 6 || i == 11 || i == 14;
        Case memory c = escrow
            ? openEscrow(swaps, 4, 5, AMOUNT)
            : openWith(swaps, 4, 5, AMOUNT, railgun ? commitmentOf(5) : bytes32(0));
        call.id = c.id;
        call.from = relayer;
        uint256[6] memory more;
        if (i == 4) {
            call.from = maker;
            call.data = abi.encodeCall(ZecSwap.ready, (c.id, c.terms));
        } else if (i == 5) {
            vm.warp(c.terms.t0);
            call.data = abi.encodeCall(ZecSwap.claim, (c.id, c.terms, c.claimShare));
        } else if (i == 6) {
            uint64 deadline = uint64(block.timestamp + 5 minutes);
            call.data = abi.encodeCall(ZecSwap.readyWithSig, (c.id, c.terms, deadline, readySig(c, deadline)));
            (more[0], more[1], call.signatureAt) = (12, 64, 13);
        } else if (i == 7) {
            call.data = abi.encodeCall(ZecSwap.refund, (c.id, c.terms, c.refundShare));
        } else if (i == 8 || i == 12) {
            settle(c, true);
            address to = i == 8 ? recipient : relayer;
            call.data = abi.encodeCall(
                ZecSwap.payoutTo,
                (c.id, c.terms, to, 1000, sign(swaps, c.authKey, payoutToDigest(c, to, relayer, 1000)))
            );
            (more[0], more[1], more[2], more[3], call.signatureAt) = (12, 160, 13, 128, 14);
        } else if (i == 9 || i == 11) {
            settle(c, i == 9);
            call.data = shielding(c, i == 9, 5, 1000);
            (more[0], more[1], call.signatureAt) = (17, 128, 18);
        } else if (i == 10) {
            call.data = abi.encodeCall(ZecSwap.hashTerms, (c.terms));
            call.words = new uint256[](6);
            call.widths = new uint256[](6);
            for (uint256 k; k < 6; ++k) {
                (call.words[k], call.widths[k]) = (terms[k] - 2, termWidths[k]);
            }
            return call;
        } else if (i == 13 || i == 14) {
            settle(c, i == 13);
            vm.prank(relayer);
            (bool paid,) = address(swaps).call(shielding(c, i == 13, 5, 0));
            assertTrue(paid);
            usdc.mint(swaps.vaultOf(c.id), AMOUNT);
            (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(99);
            uint64 deadline = uint64(block.timestamp + 5 minutes);
            bytes memory sig = sign(swaps, c.authKey, rescueDigest(c, 99, relayer, 1000, 0, deadline));
            call.data = abi.encodeCall(ZecSwap.rescue, (c.id, c.terms, npk, ct, 1000, 0, deadline, sig));
            more = [uint256(17), 128, 18, 64, 19, 64];
            call.signatureAt = 20;
        } else if (i == 15) {
            call.data = abi.encodeWithSelector(swaps.balanceOf.selector, maker, address(usdc));
            (call.words, call.widths) = list2(0, 160, 1, 160);
            return call;
        }
        uint256 count = 6;
        while (count < 9 && more[2 * (count - 6)] != 0) ++count;
        call.words = new uint256[](count);
        call.widths = new uint256[](count);
        for (uint256 k; k < count; ++k) {
            (call.words[k], call.widths[k]) =
                k < 6 ? (terms[k] - 1, termWidths[k]) : (more[2 * (k - 6)], more[2 * (k - 6) + 1]);
        }
    }

    function shielding(Case memory c, bool forward, uint256 seed, uint128 fee)
        internal
        view
        returns (bytes memory)
    {
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(seed);
        if (forward) {
            return abi.encodeCall(
                ZecSwap.payout,
                (c.id, c.terms, npk, ct, fee, sign(swaps, c.authKey, payoutDigest(c, relayer, fee)))
            );
        }
        return abi.encodeCall(
            ZecSwap.refundPayout,
            (c.id, c.terms, npk, ct, fee, sign(swaps, c.authKey, refundPayoutDigest(c, relayer, fee)))
        );
    }

    function lands(Call memory call, bytes memory data) internal returns (bool ok, bytes32 after_) {
        vm.prank(call.from);
        bytes memory ret;
        (ok, ret) = address(swaps).call(data);
        after_ = keccak256(abi.encode(state(call.id), ret));
    }

    function state(bytes32 id) internal view returns (bytes32) {
        address vault = swaps.vaultOf(id);
        (bytes32 refundNote, uint64 fundedAt) = swaps.reverseFunding(id);
        return keccak256(
            abi.encode(
                swaps.getSwap(id),
                swaps.rescueNonces(id),
                refundNote,
                fundedAt,
                swaps.balanceOf(maker, address(usdc)),
                swaps.balanceOf(zecMaker, address(usdc)),
                usdc.balanceOf(address(swaps)),
                usdc.balanceOf(recipient),
                usdc.balanceOf(relayer),
                usdc.balanceOf(vault),
                vault.code.length,
                railgun.count()
            )
        );
    }

    function relocated(Call memory call, uint256 gap, bytes32 padding)
        internal
        pure
        returns (bytes memory moved)
    {
        uint256 offsetAt = 4 + 32 * call.signatureAt;
        uint256 offset = uint256(bytes32(load(call.data, offsetAt)));
        uint256 start = 4 + offset;
        bytes memory head = new bytes(start);
        for (uint256 k; k < start; ++k) {
            head[k] = call.data[k];
        }
        bytes memory filler = new bytes(32 * gap);
        for (uint256 k; k < filler.length; ++k) {
            filler[k] = padding[k % 32];
        }
        bytes memory rest = new bytes(call.data.length - start);
        for (uint256 k; k < rest.length; ++k) {
            rest[k] = call.data[start + k];
        }
        if (rest.length > 32 + 65) {
            for (uint256 k = 32 + 65; k < rest.length; ++k) {
                rest[k] = padding[k % 32];
            }
        }
        moved = bytes.concat(head, filler, rest);
        store(moved, offsetAt, bytes32(offset + 32 * gap));
    }

    function list2(uint256 a, uint256 aw, uint256 b, uint256 bw)
        internal
        pure
        returns (uint256[] memory words, uint256[] memory widths)
    {
        uint256 n = b == type(uint256).max ? 1 : 2;
        words = new uint256[](n);
        widths = new uint256[](n);
        (words[0], widths[0]) = (a, aw);
        if (n == 2) (words[1], widths[1]) = (b, bw);
    }

    function load(bytes memory data, uint256 at) internal pure returns (bytes32 word) {
        assembly ("memory-safe") {
            word := mload(add(add(data, 0x20), at))
        }
    }

    function store(bytes memory data, uint256 at, bytes32 word) internal pure {
        assembly ("memory-safe") {
            mstore(add(add(data, 0x20), at), word)
        }
    }
}
