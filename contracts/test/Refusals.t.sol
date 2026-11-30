// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {IRailgun} from "../src/ShieldVault.sol";
import {Token} from "../src/Token.sol";
import {ZecSwap} from "../src/ZecSwap.sol";
import {PallasReference as Ref} from "./utils/PallasReference.sol";
import {SwapFixture} from "./utils/SwapFixture.sol";

contract RefusalsTest is SwapFixture {
    uint256 internal constant ROUTES = 6;
    uint256 internal constant PAYOUTS = 4;

    ZecSwap internal swaps;
    address internal recipient = makeAddr("recipient");

    function setUp() public override {
        super.setUp();
        swaps = deploy(1 hours, 24 hours);
    }

    function testFuzz_aDeploymentTakesOnlyWindowsThatLeaveEachSideTime(uint256 minWindow, uint256 lateWindow)
        public
    {
        minWindow = bound(minWindow, 0, uint256(type(uint32).max) + 2);
        lateWindow = bound(lateWindow, 0, uint256(type(uint32).max) + 2);
        bool sound = minWindow != 0 && lateWindow >= minWindow && lateWindow <= type(uint32).max;
        if (!sound) vm.expectRevert(ZecSwap.InvalidDeadlines.selector);
        ZecSwap deployed = new ZecSwap(minWindow, lateWindow, railgun);
        if (sound) assertEq(deployed.LATE_WINDOW(), lateWindow);
    }

    function testFuzz_anOpenNeedsTwoDistinctKeysOfTheCurve(uint256 e, uint256 z, uint8 how, uint256 noise)
        public
    {
        e = bound(e, 1, Ref.Q - 1);
        z = bound(z, 1, Ref.Q - 1);
        Ref.Point memory ep = Ref.mulBase(e);
        Ref.Point memory zp = Ref.mulBase(z);
        uint256[2] memory makerKey = [ep.x, ep.y];
        uint256[2] memory userKey = [zp.x, zp.y];
        how %= 8;
        unchecked {
            if (how == 1) userKey = makerKey;
            else if (how == 2) userKey = [makerKey[0], Ref.P - makerKey[1]];
            else if (how == 3) makerKey[0] += Ref.P;
            else if (how == 4) userKey[1] += Ref.P;
            else if (how == 5) makerKey[1] = noise;
            else if (how == 6) userKey = [uint256(0), 0];
            else if (how == 7) userKey[0] = noise;
        }
        bool distinct = makerKey[0] != userKey[0];
        bool keys = Ref.onCurve(Ref.Point(makerKey[0], makerKey[1], false))
            && Ref.onCurve(Ref.Point(userKey[0], userKey[1], false));
        uint64 t0 = uint64(block.timestamp + 1 hours);
        (bool ok, bytes4 sel) = callAs(
            maker,
            address(swaps),
            abi.encodeCall(
                ZecSwap.open, (address(usdc), AMOUNT, makerKey, userKey, maker, t0, t0 + 1 hours, 0)
            )
        );
        assertEq(ok, distinct && keys, "an open's keys");
        if (!ok) assertEq(sel, ZecSwap.InvalidKey.selector);
        Case memory c;
        address escrower;
        (escrower, c.authKey) = makeAddrAndKey("escrower");
        ZecSwap.ReverseOpen memory r = ZecSwap.ReverseOpen(
            maker,
            escrower,
            address(usdc),
            AMOUNT,
            userKey,
            makerKey,
            t0,
            t0 + 1 hours,
            commitmentOf(1),
            t0 - 1
        );
        usdc.mint(adapt, AMOUNT);
        vm.prank(adapt);
        usdc.approve(address(swaps), AMOUNT);
        (ok, sel) = callAs(
            adapt,
            address(swaps),
            abi.encodeCall(ZecSwap.openReverse, (r, signOpenReverse(swaps, c.authKey, r)))
        );
        assertEq(ok, distinct && keys, "an escrow's keys");
        if (!ok) assertEq(sel, ZecSwap.InvalidKey.selector);
    }

    function testFuzz_anOpenRefusesNoAmountNoUserOrMoreThanTheMakerHolds(uint128 amount, uint8 how) public {
        how %= 5;
        uint256 held = swaps.balanceOf(maker, address(usdc));
        amount = uint128(bound(amount, 0, held + 1));
        ZecSwap bare = new ZecSwap(1 hours, 24 hours, IRailgun(address(0)));
        fund(bare, maker, held);
        ZecSwap target = how == 3 ? bare : swaps;
        address user = how == 1 ? address(0) : maker;
        bytes32 note = how >= 3 ? commitmentOf(1) : bytes32(0);
        (, uint256[2] memory e) = pair(0);
        (, uint256[2] memory z) = pair(1);
        uint64 t0 = uint64(block.timestamp + 1 hours);
        (bool ok, bytes4 sel) = callAs(
            maker,
            address(target),
            abi.encodeCall(ZecSwap.open, (address(usdc), amount, e, z, user, t0, t0 + 1 hours, note))
        );
        bytes4 refusal = amount == 0
            ? ZecSwap.ZeroAmount.selector
            : user == address(0)
                ? ZecSwap.ZeroAddress.selector
                : how == 3
                    ? ZecSwap.NoShieldedPayouts.selector
                    : amount > held ? ZecSwap.InsufficientBalance.selector : bytes4(0);
        assertEq(ok, refusal == 0, "an open's amount, user and route");
        if (!ok) assertEq(sel, refusal);
        if (ok) assertEq(target.balanceOf(maker, address(usdc)), held - amount);
    }

    function testFuzz_aFundingRefusesWhatCouldNeverSettle(uint8 how, uint128 amount) public {
        how %= 7;
        uint64 t0 = uint64(block.timestamp + 1 hours);
        Case memory c;
        address escrower;
        (escrower, c.authKey) = makeAddrAndKey("escrower");
        (, uint256[2] memory m) = pair(0);
        (, uint256[2] memory u) = pair(1);
        ZecSwap.ReverseOpen memory r = ZecSwap.ReverseOpen(
            maker,
            escrower,
            address(usdc),
            uint128(bound(amount, 1, 1e18)),
            m,
            u,
            t0,
            t0 + 1 hours,
            commitmentOf(1),
            t0 - 1
        );
        ZecSwap target = swaps;
        bytes4 refusal;
        if (how == 1) (r.maker, refusal) = (address(0), ZecSwap.ZeroAddress.selector);
        if (how == 2) (r.user, refusal) = (address(0), ZecSwap.ZeroAddress.selector);
        if (how == 3) (r.refundNote, refusal) = (0, ZecSwap.WrongNote.selector);
        if (how == 4) (r.amount, refusal) = (uint128(type(uint120).max) + 1, ZecSwap.InvalidAmount.selector);
        if (how == 5) {
            target = new ZecSwap(1 hours, 24 hours, IRailgun(address(0)));
            refusal = ZecSwap.NoShieldedPayouts.selector;
        }
        bytes memory sig = signOpenReverse(target, c.authKey, r);
        if (how == 6) {
            (sig, refusal) = (signOpenReverse(target, c.authKey + 1, r), ZecSwap.BadSignature.selector);
        }
        usdc.mint(adapt, r.amount);
        vm.prank(adapt);
        usdc.approve(address(target), r.amount);
        (bool ok, bytes4 sel) = callAs(adapt, address(target), abi.encodeCall(ZecSwap.openReverse, (r, sig)));
        assertEq(ok, refusal == 0, "a funding's parties, note, amount and signature");
        if (!ok) assertEq(sel, refusal);
    }

    function testFuzz_inventoryMovesOnlyAsItsOwnerSays(address who, uint256 amount, uint8 how) public {
        vm.assume(who != address(0) && who != address(swaps));
        how %= 4;
        if (how == 0) {
            (bool ok, bytes4 sel) =
                callAs(who, address(swaps), abi.encodeCall(ZecSwap.deposit, (address(usdc), 0)));
            assertFalse(ok);
            assertEq(sel, ZecSwap.ZeroAmount.selector);
        } else if (how == 1) {
            (bool ok, bytes4 sel) = callAs(
                who,
                address(swaps),
                abi.encodeCall(ZecSwap.deposit, (makeAddr("no code"), bound(amount, 1, 1e30)))
            );
            assertFalse(ok);
            assertEq(sel, Token.TransferFailed.selector);
        } else if (how == 2) {
            (bool ok, bytes4 sel) = callAs(
                maker, address(swaps), abi.encodeCall(ZecSwap.withdraw, (address(usdc), 1, address(0)))
            );
            assertFalse(ok);
            assertEq(sel, ZecSwap.ZeroAddress.selector);
        } else {
            uint256 held = swaps.balanceOf(who, address(usdc));
            amount = bound(amount, held + 1, type(uint256).max);
            (bool ok, bytes4 sel) =
                callAs(who, address(swaps), abi.encodeCall(ZecSwap.withdraw, (address(usdc), amount, who)));
            assertFalse(ok, "a withdrawal past the account's credit");
            assertEq(sel, ZecSwap.InsufficientBalance.selector);
        }
    }

    function testFuzz_onlyTheMakerReadiesItsSwapAndOnlyAnEscrowTakesASignedReady(address caller, bool forward)
        public
    {
        Case memory c = forward ? openWith(swaps, 0, 1, AMOUNT, 0) : openEscrow(swaps, 0, 1, AMOUNT);
        vm.assume(caller != c.terms.maker);
        (bool ok, bytes4 sel) = callAs(caller, address(swaps), abi.encodeCall(ZecSwap.ready, (c.id, c.terms)));
        assertFalse(ok, "a ready by anyone but the swap's maker");
        assertEq(sel, ZecSwap.Unauthorized.selector);
        uint64 deadline = uint64(block.timestamp);
        Case memory signed = c;
        if (forward) signed.authKey = uint256(keccak256(abi.encodePacked("maker")));
        assertEq(vm.addr(signed.authKey), c.terms.maker);
        (ok, sel) = callAs(
            caller,
            address(swaps),
            abi.encodeCall(ZecSwap.readyWithSig, (c.id, c.terms, deadline, readySig(signed, deadline)))
        );
        assertEq(ok, !forward, "a signed ready lands on an escrow and never on a forward swap");
        if (!ok) assertEq(sel, ZecSwap.WrongStage.selector);
        (ok,) = callAs(c.terms.maker, address(swaps), abi.encodeCall(ZecSwap.ready, (c.id, c.terms)));
        assertEq(ok, forward, "its maker readies a swap itself");
    }

    function test_payoutToRefusesEveryAddressNothingCouldMoveTokensOutOf() public {
        Case memory c = openWith(swaps, 0, 1, AMOUNT, 0);
        settle(c, true);
        address[5] memory deadEnds = [
            address(0),
            address(swaps),
            swaps.vaultOf(c.id),
            address(swaps.VAULT_LOGIC()),
            address(swaps.RAILGUN())
        ];
        for (uint256 i; i < deadEnds.length; ++i) {
            bytes memory sig = sign(swaps, c.authKey, payoutToDigest(c, deadEnds[i], relayer, 0));
            (bool ok, bytes4 sel) = callAs(
                relayer,
                address(swaps),
                abi.encodeCall(ZecSwap.payoutTo, (c.id, c.terms, deadEnds[i], 0, sig))
            );
            assertFalse(ok, "a payout to an address its tokens could never leave");
            assertEq(sel, ZecSwap.ZeroAddress.selector);
            (ok, sel) = callAs(
                c.terms.user,
                address(swaps),
                abi.encodeCall(ZecSwap.payoutTo, (c.id, c.terms, deadEnds[i], 0, ""))
            );
            assertFalse(ok, "nor by the user's own call");
            assertEq(sel, ZecSwap.ZeroAddress.selector);
        }
        assertEq(usdc.balanceOf(address(swaps.VAULT_LOGIC())), 0);
        assertFalse(swaps.getSwap(c.id).paidOut);
    }

    function testFuzz_aShieldedPayoutGoesOnlyToItsCommittedNote(uint8 word, bytes32 value, bool forward)
        public
    {
        Case memory c =
            forward ? openWith(swaps, 0, 1, AMOUNT, commitmentOf(1)) : openEscrow(swaps, 0, 1, AMOUNT);
        settle(c, forward);
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(1);
        word %= 5;
        bytes32[5] memory note =
            [npk, ct.encryptedBundle[0], ct.encryptedBundle[1], ct.encryptedBundle[2], ct.shieldKey];
        if (note[word] == value) value = ~value;
        note[word] = value;
        ct = IRailgun.ShieldCiphertext([note[1], note[2], note[3]], note[4]);
        bytes32 digest = forward ? payoutDigest(c, relayer, 0) : refundPayoutDigest(c, relayer, 0);
        bytes memory sig = sign(swaps, c.authKey, digest);
        (bool ok, bytes4 sel) = callAs(
            relayer,
            address(swaps),
            forward
                ? abi.encodeCall(ZecSwap.payout, (c.id, c.terms, note[0], ct, 0, sig))
                : abi.encodeCall(ZecSwap.refundPayout, (c.id, c.terms, note[0], ct, 0, sig))
        );
        assertFalse(ok, "a payout to any note but the one committed");
        assertEq(sel, ZecSwap.WrongNote.selector);
    }

    function test_eachSettledSwapPaysOutOnlyByItsOwnRoute() public {
        for (uint256 route; route < ROUTES; ++route) {
            for (uint256 how; how < PAYOUTS; ++how) {
                uint256 snap = vm.snapshotState();
                Case memory c = settledOn(route);
                (bool ok, bytes4 sel) = callAs(relayer, address(swaps), payoutBy(c, how, route));
                bool own = (route == 0 && how == 0) || (route == 1 && how == 1) || (route == 5 && how == 2);
                assertEq(ok, own, string.concat("route ", vm.toString(route), " paid by ", vm.toString(how)));
                if (!ok) assertTrue(sel == ZecSwap.WrongStage.selector || sel == ZecSwap.WrongNote.selector);
                vm.revertToState(snap);
            }
        }
    }

    function settledOn(uint256 route) internal returns (Case memory c) {
        if (route < 4) {
            c = openWith(swaps, 0, 1, AMOUNT, route % 2 == 0 ? commitmentOf(1) : bytes32(0));
            settle(c, route < 2);
        } else {
            c = openEscrow(swaps, 0, 1, AMOUNT);
            settle(c, route == 4);
        }
    }

    function payoutBy(Case memory c, uint256 how, uint256 route) internal view returns (bytes memory) {
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(1);
        uint256 key = route == 4 ? signerOf(c) : c.authKey;
        if (how == 0) {
            return abi.encodeCall(
                ZecSwap.payout, (c.id, c.terms, npk, ct, 0, sign(swaps, key, payoutDigest(c, relayer, 0)))
            );
        }
        if (how == 1) {
            bytes memory sig = sign(swaps, key, payoutToDigest(c, recipient, relayer, 0));
            return abi.encodeCall(ZecSwap.payoutTo, (c.id, c.terms, recipient, 0, sig));
        }
        if (how == 2) {
            bytes memory sig = sign(swaps, key, refundPayoutDigest(c, relayer, 0));
            return abi.encodeCall(ZecSwap.refundPayout, (c.id, c.terms, npk, ct, 0, sig));
        }
        uint64 deadline = uint64(block.timestamp);
        bytes memory rescueSig = sign(swaps, key, rescueDigest(c, 1, relayer, 0, 0, deadline));
        return abi.encodeCall(ZecSwap.rescue, (c.id, c.terms, npk, ct, 0, 0, deadline, rescueSig));
    }

    function signerOf(Case memory) internal pure returns (uint256) {
        return uint256(keccak256("zec-maker"));
    }
}
