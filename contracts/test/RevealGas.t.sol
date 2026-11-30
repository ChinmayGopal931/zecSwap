// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {ZecSwap} from "../src/ZecSwap.sol";
import {PallasReference as Ref} from "./utils/PallasReference.sol";
import {SwapFixture} from "./utils/SwapFixture.sol";

contract RevealGasTest is SwapFixture {
    uint256 internal constant REVEAL_GAS = 600_000;
    uint256 internal constant A_QUARTER_UNDER = REVEAL_GAS * 3 / 4;
    uint256 internal constant OTHER_SHARE = 0x1234567890abcdef;

    ZecSwap internal swaps;
    address internal zecMaker = makeAddr("zec-maker");

    function setUp() public override {
        super.setUp();
        swaps = new ZecSwap(1 hours, 24 hours, railgun);
    }

    function test_theDearestSharesRevealAQuarterUnderRevealGas() public {
        uint256[5] memory shares =
            [(uint256(1) << 254) - 1, (uint256(1) << 254) - 3, Ref.Q - 1, Ref.Q - 2, (uint256(1) << 253) + 1];
        for (uint256 i; i < shares.length; ++i) {
            for (uint256 kind; kind < 6; ++kind) {
                uint256 snap = vm.snapshotState();
                assertLe(
                    revealGas(shares[i], kind),
                    A_QUARTER_UNDER,
                    "a reveal sent unsimulated at REVEAL_GAS lands with a quarter to spare"
                );
                vm.revertToState(snap);
            }
        }
    }

    function testFuzz_anyShareRevealsAQuarterUnderRevealGas(uint256 share, uint8 kind) public {
        assertLe(revealGas(bound(share, 1, Ref.Q - 1), kind % 6), A_QUARTER_UNDER);
    }

    function revealGas(uint256 share, uint256 kind) internal returns (uint256) {
        uint256 freshSlots = kind == 1 || kind == 4 ? 2 : 1;
        return measured(share, kind) + freshSlots * vm.envOr("ZECSWAP_NEW_SLOT_GAS", uint256(0));
    }

    function measured(uint256 share, uint256 kind) internal returns (uint256) {
        Case memory c = opened(share, kind);
        bytes memory data = kind % 2 == 0
            ? abi.encodeCall(ZecSwap.claim, (c.id, c.terms, share))
            : abi.encodeCall(ZecSwap.refund, (c.id, c.terms, share));
        vm.cool(address(swaps));
        uint256 left = gasleft();
        (bool ok,) = address(swaps).call(data);
        uint256 used = left - gasleft();
        assertTrue(ok, "the reveal");
        uint256 zeros;
        for (uint256 i; i < data.length; ++i) {
            if (data[i] == 0) ++zeros;
        }
        uint256 standard = 21_000 + 4 * zeros + 16 * (data.length - zeros) + used;
        uint256 floor = 21_000 + 10 * (zeros + 4 * (data.length - zeros));
        return standard > floor ? standard : floor;
    }

    function opened(uint256 share, uint256 kind) internal returns (Case memory c) {
        bool claimIt = kind % 2 == 0;
        bool fresh = kind == 1 || kind == 4;
        uint256[2] memory shareKey = key(share);
        uint256[2] memory otherKey = key(share == OTHER_SHARE ? OTHER_SHARE + 1 : OTHER_SHARE);
        uint64 t0 = uint64(block.timestamp + 1 hours);
        c.swaps = swaps;
        c.fwd = kind < 4;
        if (c.fwd) {
            (uint256[2] memory e, uint256[2] memory z) = claimIt ? (otherKey, shareKey) : (shareKey, otherKey);
            fund(swaps, maker, fresh ? AMOUNT : 2 * uint256(AMOUNT));
            c.terms = ZecSwap.Terms(maker, address(usdc), AMOUNT, e, z, makeAddr("user"), t0, t0 + 1 hours, 0);
            vm.prank(maker);
            c.id = swaps.open(address(usdc), AMOUNT, e, z, c.terms.user, t0, t0 + 1 hours, 0);
            if (claimIt) vm.warp(t0);
            return c;
        }
        (uint256[2] memory m, uint256[2] memory u) = claimIt ? (shareKey, otherKey) : (otherKey, shareKey);
        address escrower;
        (escrower, c.authKey) = makeAddrAndKey("escrower");
        ZecSwap.ReverseOpen memory r = ZecSwap.ReverseOpen(
            zecMaker, escrower, address(usdc), AMOUNT, m, u, t0, t0 + 1 hours, bytes32(uint256(1)), t0 - 1
        );
        c.id = fundReverse(swaps, r, signOpenReverse(swaps, c.authKey, r));
        c.terms = ZecSwap.Terms(escrower, address(usdc), AMOUNT, u, m, zecMaker, t0, t0 + 1 hours, 0);
        if (claimIt) {
            (bool readied,) = doReady(c, uint64(block.timestamp));
            assertTrue(readied);
            if (!fresh) fund(swaps, zecMaker, 1);
        }
    }

    function key(uint256 share) internal view returns (uint256[2] memory) {
        Ref.Point memory point = Ref.mulBase(share);
        return [point.x, point.y];
    }
}
