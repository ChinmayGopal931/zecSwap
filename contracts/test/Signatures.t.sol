// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {IRailgun} from "../src/ShieldVault.sol";
import {ZecSwap} from "../src/ZecSwap.sol";
import {SwapFixture} from "./utils/SwapFixture.sol";

contract SignaturesTest is SwapFixture {
    uint256 internal constant KINDS = 6;
    uint256 internal constant BY_READY = 0;
    uint256 internal constant BY_PAYOUT = 1;
    uint256 internal constant BY_REFUND_PAYOUT = 2;
    uint256 internal constant BY_PAYOUT_TO = 3;
    uint256 internal constant BY_RESCUE = 4;
    uint256 internal constant BY_OPEN_REVERSE = 5;
    uint128 internal constant FEE = 1000;
    uint256 internal constant RESCUED = 77;

    ZecSwap internal swaps;
    ZecSwap internal other;
    Case[KINDS] internal cases;
    ZecSwap.ReverseOpen internal pending;
    uint256 internal pendingKey;
    address internal recipient = makeAddr("recipient");
    uint64 internal deadline;

    function setUp() public override {
        super.setUp();
        swaps = deploy(1 hours, 24 hours);
        other = deploy(1 hours, 24 hours);
        cases[BY_PAYOUT] = openWith(swaps, 2, 3, AMOUNT, commitmentOf(3));
        settle(cases[BY_PAYOUT], true);
        cases[BY_REFUND_PAYOUT] = openEscrow(swaps, 4, 5, AMOUNT);
        settle(cases[BY_REFUND_PAYOUT], false);
        cases[BY_PAYOUT_TO] = openWith(swaps, 6, 7, AMOUNT, 0);
        settle(cases[BY_PAYOUT_TO], true);
        cases[BY_RESCUE] = openWith(swaps, 8, 9, AMOUNT, commitmentOf(9));
        settle(cases[BY_RESCUE], true);
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(9);
        vm.prank(relayer);
        swaps.payout(
            cases[BY_RESCUE].id,
            cases[BY_RESCUE].terms,
            npk,
            ct,
            0,
            sign(swaps, cases[BY_RESCUE].authKey, payoutDigest(cases[BY_RESCUE], relayer, 0))
        );
        usdc.mint(swaps.vaultOf(cases[BY_RESCUE].id), AMOUNT);
        cases[BY_READY] = openEscrow(swaps, 0, 1, AMOUNT);
        Case memory c;
        (pending.maker, pending.user, pending.token, pending.amount) =
            (maker, address(0), address(usdc), AMOUNT);
        (pending.user, pendingKey) = makeAddrAndKey("pending-escrower");
        (, pending.makerKey) = pair(10);
        (, pending.userKey) = pair(11);
        pending.t0 = uint64(block.timestamp + 2 hours);
        pending.t1 = pending.t0 + 1 hours;
        pending.refundNote = commitmentOf(11);
        pending.deadline = pending.t0 - 1;
        cases[BY_OPEN_REVERSE] = c;
        deadline = uint64(block.timestamp + 5 minutes);
        usdc.mint(adapt, 10 * uint256(AMOUNT));
        vm.prank(adapt);
        usdc.approve(address(swaps), type(uint256).max);
    }

    function test_eachSignatureLandsAsSignedAndOnlyOnce() public {
        for (uint256 kind; kind < KINDS; ++kind) {
            bytes memory sig =
                signed(kind, swaps, block.chainid, "ZecSwap", "1", typehash(kind), fields(kind, relayer));
            (bool ok,) = send(kind, relayer, sig);
            assertTrue(ok, "the signature as signed");
            (bool again, bytes4 sel) = send(kind, relayer, sig);
            assertFalse(again, "the same signature again");
            assertEq(
                sel,
                kind == BY_RESCUE
                    ? ZecSwap.BadSignature.selector
                    : kind == BY_OPEN_REVERSE ? ZecSwap.KeyReused.selector : ZecSwap.WrongStage.selector
            );
        }
    }

    function test_aSignatureOfAnyOtherVOrLengthIsRefused() public {
        for (uint256 kind; kind < KINDS; ++kind) {
            bytes memory sig =
                signed(kind, swaps, block.chainid, "ZecSwap", "1", typehash(kind), fields(kind, relayer));
            for (uint256 v; v < 256; ++v) {
                if (v == uint8(sig[64])) continue;
                bytes memory altered = bytes.concat(sig);
                altered[64] = bytes1(uint8(v));
                refused(kind, relayer, altered);
            }
            for (uint256 length; length < 132; ++length) {
                if (length == 65) continue;
                bytes memory cut = new bytes(length);
                for (uint256 i; i < length; ++i) {
                    cut[i] = i < 65 ? sig[i] : bytes1(uint8(i));
                }
                refused(kind, relayer, cut);
            }
            refused(kind, relayer, compact(sig));
            uint256 s = uint256(bytes32(slice(sig, 32)));
            refused(
                kind, relayer, abi.encodePacked(slice(sig, 0), bytes32(SECP256K1_N - s), uint8(sig[64]) ^ 7)
            );
            refused(kind, relayer, abi.encodePacked(bytes32(0), slice(sig, 32), sig[64]));
            refused(kind, relayer, abi.encodePacked(slice(sig, 0), bytes32(0), sig[64]));
            refused(kind, relayer, abi.encodePacked(bytes32(SECP256K1_N), slice(sig, 32), sig[64]));
            refused(kind, relayer, abi.encodePacked(slice(sig, 0), bytes32(SECP256K1_N - 1), sig[64]));
        }
    }

    function testFuzz_aMalleatedForgedOrStrangersSignatureIsRefused(
        uint256 stranger,
        bytes32 r,
        bytes32 s,
        uint8 v
    ) public {
        stranger = bound(stranger, 1, SECP256K1_N - 1);
        for (uint256 kind; kind < KINDS; ++kind) {
            vm.assume(stranger != keyOf(kind));
            bytes32 digest = digestUnder(
                swaps,
                block.chainid,
                "ZecSwap",
                "1",
                keccak256(bytes.concat(typehash(kind), fields(kind, relayer)))
            );
            (uint8 v0, bytes32 r0, bytes32 s0) = vm.sign(keyOf(kind), digest);
            refused(
                kind,
                relayer,
                abi.encodePacked(r0, bytes32(SECP256K1_N - uint256(s0)), v0 == 27 ? uint8(28) : uint8(27))
            );
            (v0, r0, s0) = vm.sign(stranger, digest);
            refused(kind, relayer, abi.encodePacked(r0, s0, v0));
            address forged = ecrecover(digest, v, r, s);
            if (forged != vm.addr(keyOf(kind))) refused(kind, relayer, abi.encodePacked(r, s, v));
        }
    }

    function test_aSignatureForAnotherTypeDomainSwapOrRelayerIsRefused() public {
        bytes32[KINDS] memory types;
        for (uint256 kind; kind < KINDS; ++kind) {
            types[kind] = typehash(kind);
        }
        for (uint256 kind; kind < KINDS; ++kind) {
            bytes memory body = fields(kind, relayer);
            for (uint256 t; t < KINDS; ++t) {
                if (t != kind) {
                    refused(kind, relayer, signed(kind, swaps, block.chainid, "ZecSwap", "1", types[t], body));
                }
            }
            refused(kind, relayer, signed(kind, other, block.chainid, "ZecSwap", "1", types[kind], body));
            refused(kind, relayer, signed(kind, swaps, block.chainid + 1, "ZecSwap", "1", types[kind], body));
            refused(
                kind, relayer, signed(kind, swaps, block.chainid, "ZecSwap Deposits", "1", types[kind], body)
            );
            refused(kind, relayer, signed(kind, swaps, block.chainid, "ZecSwap", "2", types[kind], body));
            bytes32 structHash = keccak256(bytes.concat(types[kind], body));
            refused(kind, relayer, raw(keyOf(kind), structHash));
            refused(
                kind,
                relayer,
                raw(keyOf(kind), keccak256(abi.encodePacked("\x19Ethereum Signed Message:\n32", structHash)))
            );
            if (kind != BY_OPEN_REVERSE && kind != BY_READY) {
                refused(
                    kind,
                    makeAddr("another relayer"),
                    signed(kind, swaps, block.chainid, "ZecSwap", "1", types[kind], body)
                );
            }
            for (uint256 o; o < KINDS - 1; ++o) {
                if (o == kind || (kind == BY_OPEN_REVERSE)) continue;
                bytes memory swapped = bytes.concat(bytes32(cases[o].id), tail(body, 32));
                refused(
                    kind, relayer, signed(kind, swaps, block.chainid, "ZecSwap", "1", types[kind], swapped)
                );
            }
            uint256 snap = vm.snapshotState();
            vm.chainId(block.chainid + 1);
            refused(kind, relayer, signed(kind, swaps, block.chainid - 1, "ZecSwap", "1", types[kind], body));
            (bool ok,) =
                send(kind, relayer, signed(kind, swaps, block.chainid, "ZecSwap", "1", types[kind], body));
            assertTrue(ok, "a signature for the chain the contract runs on");
            vm.revertToState(snap);
        }
    }

    function test_payoutToSkipsTheSignatureOnlyForItsOwnUser() public {
        Case memory c = cases[BY_PAYOUT_TO];
        address[5] memory senders = [maker, relayer, recipient, address(this), cases[BY_READY].terms.maker];
        for (uint256 i; i < senders.length; ++i) {
            (bool ok, bytes4 sel) = callAs(
                senders[i],
                address(swaps),
                abi.encodeCall(ZecSwap.payoutTo, (c.id, c.terms, recipient, 0, ""))
            );
            assertFalse(ok);
            assertEq(sel, ZecSwap.BadSignature.selector);
        }
        uint256 snap = vm.snapshotState();
        (bool own,) = callAs(
            c.terms.user,
            address(swaps),
            abi.encodeCall(ZecSwap.payoutTo, (c.id, c.terms, recipient, FEE, hex"00"))
        );
        assertTrue(own, "the user's own call needs no signature");
        assertEq(usdc.balanceOf(recipient), AMOUNT - FEE);
        assertEq(usdc.balanceOf(c.terms.user), FEE);
        vm.revertToState(snap);
    }

    function refused(uint256 kind, address via, bytes memory sig) internal {
        (bool ok, bytes4 sel) = send(kind, via, sig);
        assertFalse(ok, "a signature that is not the signer's for this call");
        assertEq(sel, ZecSwap.BadSignature.selector);
    }

    function send(uint256 kind, address via, bytes memory sig) internal returns (bool ok, bytes4 sel) {
        Case memory c = cases[kind];
        bytes memory data;
        if (kind == BY_READY) {
            data = abi.encodeCall(ZecSwap.readyWithSig, (c.id, c.terms, deadline, sig));
        } else if (kind == BY_PAYOUT || kind == BY_REFUND_PAYOUT) {
            (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(kind == BY_PAYOUT ? 3 : 5);
            data = kind == BY_PAYOUT
                ? abi.encodeCall(ZecSwap.payout, (c.id, c.terms, npk, ct, FEE, sig))
                : abi.encodeCall(ZecSwap.refundPayout, (c.id, c.terms, npk, ct, FEE, sig));
        } else if (kind == BY_PAYOUT_TO) {
            data = abi.encodeCall(ZecSwap.payoutTo, (c.id, c.terms, recipient, FEE, sig));
        } else if (kind == BY_RESCUE) {
            (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(RESCUED);
            data = abi.encodeCall(ZecSwap.rescue, (c.id, c.terms, npk, ct, FEE, 0, deadline, sig));
        } else {
            data = abi.encodeCall(ZecSwap.openReverse, (pending, sig));
            via = adapt;
        }
        uint256 snap = vm.snapshotState();
        (ok, sel) = callAs(via, address(swaps), data);
        if (!ok) vm.revertToState(snap);
    }

    function fields(uint256 kind, address via) internal view returns (bytes memory) {
        bytes32 id = cases[kind].id;
        if (kind == BY_READY) return abi.encode(id, deadline);
        if (kind == BY_PAYOUT || kind == BY_REFUND_PAYOUT) return abi.encode(id, via, FEE);
        if (kind == BY_PAYOUT_TO) return abi.encode(id, recipient, via, FEE);
        if (kind == BY_RESCUE) return abi.encode(id, commitmentOf(RESCUED), via, FEE, uint64(0), deadline);
        ZecSwap.ReverseOpen memory o = pending;
        return abi.encode(
            o.maker,
            o.user,
            o.token,
            o.amount,
            keccak256(abi.encode(o.makerKey)),
            keccak256(abi.encode(o.userKey)),
            o.t0,
            o.t1,
            o.refundNote,
            o.deadline
        );
    }

    function typehash(uint256 kind) internal pure returns (bytes32) {
        return [
            READY_TYPEHASH,
            PAYOUT_TYPEHASH,
            REFUND_PAYOUT_TYPEHASH,
            PAYOUT_TO_TYPEHASH,
            RESCUE_TYPEHASH,
            OPEN_REVERSE_TYPEHASH
        ][kind];
    }

    function keyOf(uint256 kind) internal view returns (uint256) {
        return kind == BY_OPEN_REVERSE ? pendingKey : cases[kind].authKey;
    }

    function signed(
        uint256 kind,
        ZecSwap verifier,
        uint256 chainId,
        string memory name,
        string memory version,
        bytes32 type_,
        bytes memory body
    ) internal view returns (bytes memory) {
        return raw(
            keyOf(kind), digestUnder(verifier, chainId, name, version, keccak256(bytes.concat(type_, body)))
        );
    }

    function digestUnder(
        ZecSwap verifier,
        uint256 chainId,
        string memory name,
        string memory version,
        bytes32 structHash
    ) internal pure returns (bytes32) {
        bytes32 domain = keccak256(
            abi.encode(
                keccak256(
                    "EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)"
                ),
                keccak256(bytes(name)),
                keccak256(bytes(version)),
                chainId,
                address(verifier)
            )
        );
        return keccak256(abi.encodePacked("\x19\x01", domain, structHash));
    }

    function raw(uint256 key, bytes32 digest) internal pure returns (bytes memory) {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(key, digest);
        return abi.encodePacked(r, s, v);
    }

    function compact(bytes memory sig) internal pure returns (bytes memory) {
        uint256 s = uint256(bytes32(slice(sig, 32)));
        if (uint8(sig[64]) == 28) s |= uint256(1) << 255;
        return abi.encodePacked(slice(sig, 0), bytes32(s));
    }

    function slice(bytes memory data, uint256 at) internal pure returns (bytes32 word) {
        assembly ("memory-safe") {
            word := mload(add(add(data, 0x20), at))
        }
    }

    function tail(bytes memory data, uint256 from) internal pure returns (bytes memory rest) {
        rest = new bytes(data.length - from);
        for (uint256 i; i < rest.length; ++i) {
            rest[i] = data[from + i];
        }
    }
}
