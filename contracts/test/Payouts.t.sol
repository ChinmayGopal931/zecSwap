// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {IRailgun} from "../src/ShieldVault.sol";
import {ZecSwap} from "../src/ZecSwap.sol";
import {SimRailgun} from "./sim/SimRailgun.sol";
import {SwapFixture} from "./utils/SwapFixture.sol";

contract PayoutsTest is SwapFixture {
    uint256 internal constant MAX_NOTE = type(uint120).max;
    address internal constant TREASURY = address(0x7ea5);

    struct Books {
        uint256 escrow;
        uint256 vault;
        uint256 relayer;
        uint256 recipient;
        uint256 railgun;
        uint256 treasury;
    }

    ZecSwap internal mocked;
    ZecSwap internal simulated;
    SimRailgun internal sim;
    address internal recipient = makeAddr("recipient");

    function setUp() public override {
        super.setUp();
        mocked = deploy(1 hours, 24 hours);
        sim = new SimRailgun(address(this));
        simulated = new ZecSwap(1 hours, 24 hours, IRailgun(address(sim)));
        fund(simulated, maker, 1_000_000 * uint256(AMOUNT));
    }

    function test_payoutToPaysEveryUnitAtEveryAmountAndFeeEdge() public {
        uint256[10] memory amounts = edgeAmounts();
        for (uint256 a; a < amounts.length; ++a) {
            uint256[8] memory fees = edgeFees(amounts[a]);
            for (uint256 f; f < fees.length; ++f) {
                if (fees[f] > type(uint128).max) continue;
                uint256 snap = vm.snapshotState();
                payTo(uint128(amounts[a]), uint128(fees[f]));
                vm.revertToState(snap);
            }
        }
    }

    function testFuzz_payoutToPaysEveryUnit(uint128 amount, uint128 fee) public {
        payTo(uint128(bound(amount, 1, type(uint128).max)), fee);
    }

    function test_aShieldedPayoutConservesEveryUnitAtEveryEdge() public {
        uint256[10] memory amounts = edgeAmounts();
        uint256[3] memory extras = [uint256(0), 1, 40_000];
        for (uint256 a; a < amounts.length; ++a) {
            uint256[8] memory fees = edgeFees(amounts[a]);
            for (uint256 f; f < fees.length; ++f) {
                for (uint256 x; x < extras.length; ++x) {
                    if (fees[f] > type(uint128).max) continue;
                    for (uint256 route; route < 4; ++route) {
                        uint256 snap = vm.snapshotState();
                        shielded(route, amounts[a], uint128(fees[f]), extras[x]);
                        vm.revertToState(snap);
                    }
                }
            }
        }
    }

    function testFuzz_aShieldedPayoutConservesEveryUnit(
        uint128 amount,
        uint128 fee,
        uint128 extra,
        uint8 route
    ) public {
        shielded(route % 4, bound(amount, 1, type(uint128).max), fee, bound(extra, 0, 1e30));
    }

    function test_aRescueShieldsWhatCameBackAtEveryEdge() public {
        uint256[8] memory returns_ = [uint256(0), 1, 2, 10_000, 1e15, MAX_NOTE - 1, MAX_NOTE, MAX_NOTE + 1];
        for (uint256 r; r < returns_.length; ++r) {
            uint256[8] memory fees = edgeFees(returns_[r] == 0 ? 1 : returns_[r]);
            for (uint256 f; f < fees.length; ++f) {
                if (fees[f] > type(uint128).max) continue;
                for (uint256 route; route < 4; ++route) {
                    uint256 snap = vm.snapshotState();
                    rescued(route, returns_[r], uint128(fees[f]), 1);
                    vm.revertToState(snap);
                }
            }
        }
    }

    function testFuzz_rescuesRepeatAndEachShieldsWhatCameBack(
        uint8 route,
        uint8 times,
        uint128 amount,
        uint128 fee
    ) public {
        rescued(route % 4, bound(amount, 0, MAX_NOTE + 1), fee, bound(times, 1, 6));
    }

    function test_aNoteOverUint120IsRefusedAtOpenAndANoteAtItOpens() public {
        uint256[4] memory amounts = [MAX_NOTE - 1, MAX_NOTE, MAX_NOTE + 1, type(uint128).max];
        for (uint256 a; a < amounts.length; ++a) {
            uint256 snap = vm.snapshotState();
            stock(mocked, amounts[a]);
            (, uint256[2] memory e) = pair(0);
            (, uint256[2] memory z) = pair(1);
            uint64 t0 = uint64(block.timestamp + 1 hours);
            (bool ok, bytes4 sel) = callAs(
                maker,
                address(mocked),
                abi.encodeCall(
                    ZecSwap.open,
                    (address(usdc), uint128(amounts[a]), e, z, maker, t0, t0 + 1 hours, commitmentOf(1))
                )
            );
            assertEq(ok, amounts[a] <= MAX_NOTE, "a note opens up to uint120");
            if (!ok) assertEq(sel, ZecSwap.InvalidAmount.selector);
            vm.revertToState(snap);
            stock(mocked, amounts[a]);
            (ok,) = callAs(
                maker,
                address(mocked),
                abi.encodeCall(
                    ZecSwap.open, (address(usdc), uint128(amounts[a]), e, z, maker, t0, t0 + 1 hours, 0)
                )
            );
            assertTrue(ok, "an account swap opens at any amount");
            vm.revertToState(snap);
            Case memory c;
            ZecSwap.ReverseOpen memory o = ZecSwap.ReverseOpen(
                maker,
                address(0),
                address(usdc),
                uint128(amounts[a]),
                e,
                z,
                t0,
                t0 + 1 hours,
                commitmentOf(1),
                t0 - 1
            );
            (o.user, c.authKey) = makeAddrAndKey("escrower");
            usdc.mint(adapt, amounts[a]);
            vm.prank(adapt);
            usdc.approve(address(mocked), amounts[a]);
            (ok, sel) = callAs(
                adapt,
                address(mocked),
                abi.encodeCall(ZecSwap.openReverse, (o, signOpenReverse(mocked, c.authKey, o)))
            );
            assertEq(ok, amounts[a] <= MAX_NOTE, "an escrow opens up to uint120");
            if (!ok) assertEq(sel, ZecSwap.InvalidAmount.selector);
            vm.revertToState(snap);
        }
    }

    function payTo(uint128 amount, uint128 fee) internal {
        stock(mocked, amount);
        Case memory c = openWith(mocked, 0, 1, amount, 0);
        settle(c, true);
        Books memory before = books(mocked, c.id);
        bytes memory sig = sign(mocked, c.authKey, payoutToDigest(c, recipient, relayer, fee));
        (bool ok, bytes4 sel) = callAs(
            relayer, address(mocked), abi.encodeCall(ZecSwap.payoutTo, (c.id, c.terms, recipient, fee, sig))
        );
        assertEq(ok, fee < amount, "payoutTo pays any fee under the amount");
        Books memory now_ = books(mocked, c.id);
        if (!ok) {
            assertEq(sel, ZecSwap.InvalidAmount.selector);
            assertEq(
                keccak256(abi.encode(now_)), keccak256(abi.encode(before)), "a refused payout moves nothing"
            );
            return;
        }
        assertEq(now_.escrow, before.escrow - amount, "the escrow pays the amount");
        assertEq(now_.recipient, before.recipient + amount - fee, "the payee the amount less the fee");
        assertEq(now_.relayer, before.relayer + fee, "the relayer the fee");
        assertEq(now_.vault, 0);
        assertTrue(mocked.getSwap(c.id).paidOut);
    }

    function shielded(uint256 route, uint256 amount, uint128 fee, uint256 extra) internal {
        ZecSwap swaps = route < 2 ? mocked : simulated;
        bool forward = route % 2 == 0;
        if (amount > MAX_NOTE) {
            amount = MAX_NOTE;
        }
        Case memory c = forward ? openRailgun(swaps, amount) : openEscrow(swaps, 0, 1, uint128(amount));
        settle(c, forward);
        usdc.mint(swaps.vaultOf(c.id), extra);
        Books memory before = books(swaps, c.id);
        bytes memory data = payoutCall(swaps, c, forward, fee);
        (bool ok,) = callAs(relayer, address(swaps), data);
        uint256 held = amount + extra;
        assertEq(
            ok, fee < held && held - fee <= MAX_NOTE, "a payout shields anything above the fee up to uint120"
        );
        assertEq(swaps.getSwap(c.id).paidOut, ok);
        Books memory now_ = books(swaps, c.id);
        if (!ok) {
            assertEq(
                keccak256(abi.encode(now_)), keccak256(abi.encode(before)), "a failed payout moves nothing"
            );
            return;
        }
        uint256 value = held - fee;
        uint256 kept = value * 25 / 10_000;
        assertEq(now_.escrow, before.escrow - amount, "the escrow pays the amount");
        assertEq(now_.vault, 0, "the vault keeps no dust");
        assertEq(now_.relayer, before.relayer + fee, "the relayer the fee");
        assertEq(now_.railgun, before.railgun + value - kept, "the note holds the rest less Railgun's fee");
        assertEq(now_.treasury, before.treasury + kept, "Railgun's fee rounds down");
        assertEq(swaps.vaultOf(c.id).code.length, 45, "a vault is an EIP-1167 proxy");
    }

    function rescued(uint256 route, uint256 returned, uint128 fee, uint256 times) internal {
        ZecSwap swaps = route < 2 ? mocked : simulated;
        bool forward = route % 2 == 0;
        Case memory c = forward ? openRailgun(swaps, AMOUNT) : openEscrow(swaps, 0, 1, AMOUNT);
        settle(c, forward);
        bytes memory data = payoutCall(swaps, c, forward, 0);
        (bool paid,) = callAs(relayer, address(swaps), data);
        assertTrue(paid);
        for (uint64 t; t < times; ++t) {
            usdc.mint(swaps.vaultOf(c.id), returned);
            if (!rescueOnce(swaps, c, fee, t)) return;
            vm.warp(block.timestamp + 1);
        }
    }

    function rescueOnce(ZecSwap swaps, Case memory c, uint128 fee, uint64 nonce) internal returns (bool ok) {
        Books memory before = books(swaps, c.id);
        uint64 deadline = uint64(block.timestamp + 1 minutes);
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(1000 + nonce);
        bytes memory sig =
            sign(swaps, c.authKey, rescueDigest(c, 1000 + nonce, relayer, fee, nonce, deadline));
        (ok,) = callAs(
            relayer,
            address(swaps),
            abi.encodeCall(ZecSwap.rescue, (c.id, c.terms, npk, ct, fee, nonce, deadline, sig))
        );
        uint256 held = before.vault;
        assertEq(
            ok, fee < held && held - fee <= MAX_NOTE, "a rescue shields anything above its fee up to uint120"
        );
        Books memory now_ = books(swaps, c.id);
        if (!ok) {
            assertEq(
                keccak256(abi.encode(now_)), keccak256(abi.encode(before)), "a failed rescue moves nothing"
            );
            assertEq(swaps.rescueNonces(c.id), nonce, "a failed rescue keeps its nonce");
            return false;
        }
        uint256 value = held - fee;
        uint256 kept = value * 25 / 10_000;
        assertEq(swaps.rescueNonces(c.id), nonce + 1, "each rescue takes the next nonce");
        assertEq(now_.escrow, before.escrow, "a rescue never touches the escrow");
        assertEq(now_.vault, 0, "the vault keeps no dust");
        assertEq(now_.relayer, before.relayer + fee);
        assertEq(now_.railgun, before.railgun + value - kept);
        assertEq(now_.treasury, before.treasury + kept);
    }

    function payoutCall(ZecSwap swaps, Case memory c, bool forward, uint128 fee)
        internal
        view
        returns (bytes memory)
    {
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(1);
        bytes32 digest = forward ? payoutDigest(c, relayer, fee) : refundPayoutDigest(c, relayer, fee);
        bytes memory sig = sign(swaps, c.authKey, digest);
        return forward
            ? abi.encodeCall(ZecSwap.payout, (c.id, c.terms, npk, ct, fee, sig))
            : abi.encodeCall(ZecSwap.refundPayout, (c.id, c.terms, npk, ct, fee, sig));
    }

    function openRailgun(ZecSwap swaps, uint256 amount) internal returns (Case memory) {
        stock(swaps, amount);
        return openWith(swaps, 0, 1, uint128(amount), commitmentOf(1));
    }

    function stock(ZecSwap swaps, uint256 amount) internal {
        fund(swaps, maker, amount);
    }

    function books(ZecSwap swaps, bytes32 id) internal view returns (Books memory b) {
        b.escrow = usdc.balanceOf(address(swaps));
        b.vault = usdc.balanceOf(swaps.vaultOf(id));
        b.relayer = usdc.balanceOf(relayer);
        b.recipient = usdc.balanceOf(recipient);
        b.railgun = usdc.balanceOf(address(swaps.RAILGUN()));
        b.treasury = usdc.balanceOf(TREASURY);
    }

    function edgeAmounts() internal pure returns (uint256[10] memory) {
        return [uint256(1), 2, 3, 399, 400, 50e6, MAX_NOTE - 1, MAX_NOTE, MAX_NOTE + 1, type(uint128).max];
    }

    function edgeFees(uint256 amount) internal pure returns (uint256[8] memory) {
        return [
            uint256(0),
            1,
            amount / 2,
            amount - 1,
            amount,
            amount + 1,
            type(uint128).max - 1,
            type(uint128).max
        ];
    }
}
