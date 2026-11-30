// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {IRailgun} from "../src/ShieldVault.sol";
import {ZecSwap} from "../src/ZecSwap.sol";
import {SafeRailgun} from "./utils/SafeRailgun.sol";
import {SwapFixture} from "./utils/SwapFixture.sol";
import {TestToken} from "./utils/TestToken.sol";
import {WeirdToken} from "./utils/WeirdToken.sol";

contract Relay {
    function forward(address target, bytes calldata data) external returns (bool ok, bytes memory ret) {
        (ok, ret) = target.call(data);
    }
}

contract TokensTest is SwapFixture {
    uint256 internal constant OUTERS = 7;
    uint256 internal constant INNERS = 14;
    uint256 internal constant MODES = 17;
    uint128 internal constant FEE = 100;

    WeirdToken internal token;
    ZecSwap internal swaps;
    Relay internal relay;
    address internal recipient = makeAddr("recipient");
    address internal zecMaker = makeAddr("zec-maker");
    Case[9] internal cases;
    ZecSwap.ReverseOpen internal pending;
    uint256 internal pendingKey;
    address[] internal accounts;

    function setUp() public override {
        super.setUp();
        token = new WeirdToken();
        usdc = TestToken(address(token));
        relay = new Relay();
        relayer = address(relay);
        swaps = new ZecSwap(1 hours, 24 hours, new SafeRailgun());
        for (uint256 i; i < 2; ++i) {
            address who = i == 0 ? maker : address(relay);
            token.mint(who, 1e15);
            vm.startPrank(who);
            token.approve(address(swaps), type(uint256).max);
            swaps.deposit(address(token), 1e14);
            vm.stopPrank();
        }
        cases[0] = openWith(swaps, 0, 1, AMOUNT, 0);
        cases[1] = openWith(swaps, 2, 3, AMOUNT, 0);
        cases[2] = openWith(swaps, 4, 5, AMOUNT, commitmentOf(5));
        cases[3] = openWith(swaps, 6, 7, AMOUNT, commitmentOf(7));
        cases[5] = openWith(swaps, 10, 11, AMOUNT, commitmentOf(11));
        cases[6] = openWith(swaps, 12, 13, AMOUNT, 0);
        cases[4] = openEscrow(swaps, 8, 9, AMOUNT);
        settle(cases[4], false);
        vm.warp(cases[0].terms.t0);
        for (uint256 i; i < 6; ++i) {
            if (i != 4) settle(cases[i], true);
        }
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(11);
        vm.prank(relayer);
        swaps.payout(
            cases[5].id,
            cases[5].terms,
            npk,
            ct,
            0,
            sign(swaps, cases[5].authKey, payoutDigest(cases[5], relayer, 0))
        );
        token.mint(swaps.vaultOf(cases[5].id), 3 * uint256(AMOUNT));
        cases[7] = openWith(swaps, 14, 15, AMOUNT, 0);
        cases[8] = openEscrow(swaps, 18, 19, AMOUNT);
        (pending.user, pendingKey) = makeAddrAndKey("pending-escrower");
        (, pending.makerKey) = pair(16);
        (, pending.userKey) = pair(17);
        (pending.maker, pending.token, pending.amount) = (zecMaker, address(token), AMOUNT);
        pending.t0 = uint64(block.timestamp + 2 hours);
        pending.t1 = pending.t0 + 1 hours;
        (pending.refundNote, pending.deadline) = (commitmentOf(17), pending.t0 - 1);
        accounts = [maker, address(relay), zecMaker, recipient, cases[4].terms.maker, pending.user];
    }

    function test_noTokenStateCanStopARevealInItsWindow() public {
        for (uint256 m; m < MODES + 1; ++m) {
            uint256 snap = vm.snapshotState();
            Case memory open_ = openWith(swaps, 20, 21, AMOUNT, 0);
            Case memory escrow = openEscrow(swaps, 22, 23, AMOUNT);
            Case memory readied = openEscrow(swaps, 24, 25, AMOUNT);
            (bool ready,) = doReady(readied, uint64(block.timestamp));
            assertTrue(ready);
            if (m == MODES) vm.etch(address(token), hex"fe");
            else misbehave(m);
            for (uint256 k; k < 3; ++k) {
                Case memory c = [open_, escrow, readied][k];
                (bool refunded,) = refunds(c);
                assertEq(refunded, k != 2, "a refund in its window whatever the token does");
                (bool claimed,) = claims(c);
                assertEq(claimed, k == 2, "a claim in its window whatever the token does");
            }
            vm.warp(open_.terms.t0);
            (bool late,) = doClaim(open_, open_.claimShare);
            assertTrue(late, "a claim from t0 whatever the token does");
            vm.revertToState(snap);
        }
    }

    function test_aTokenCallLandsExactlyOrMovesNothingAndLandsOnceTheTokenRecovers() public {
        for (uint256 m; m < MODES; ++m) {
            for (uint256 op; op < OUTERS; ++op) {
                uint256 snap = vm.snapshotState();
                bytes32 before = holdings();
                misbehave(m);
                (bool ok,) = relay.forward(address(swaps), outer(op));
                assertEq(ok, lands(m, op), string.concat("quirk ", vm.toString(m), " call ", vm.toString(op)));
                conserved();
                if (!ok) {
                    assertEq(holdings(), before, "a refused token call moves nothing");
                    token.set(WeirdToken.Answer.True, false, false, false, 0);
                    unblock();
                    (ok,) = relay.forward(address(swaps), outer(op));
                    assertTrue(ok, "the call lands once the token recovers");
                    conserved();
                }
                vm.revertToState(snap);
            }
        }
    }

    function test_noReentryThroughTheTokenPaysTwiceOrBreaksTheBooks() public {
        for (uint256 op; op < OUTERS; ++op) {
            for (uint256 in_; in_ < INNERS; ++in_) {
                uint256 snap = vm.snapshotState();
                bytes memory inner = in_ == 0 ? outer(op) : reentry(in_);
                bytes32 before = holdings();
                token.arm(address(relay), abi.encodeCall(Relay.forward, (address(swaps), inner)));
                (bool ok,) = relay.forward(address(swaps), outer(op));
                conserved();
                if (!ok) {
                    assertEq(holdings(), before, "a call its re-entry undid moves nothing");
                    assertTrue(
                        op < 3, "only a deposit or a funding refuses what moved the escrow's balance under it"
                    );
                } else {
                    (bool innerOk,) = abi.decode(token.reentryResult(), (bool, bytes));
                    bool twice = in_ == 0
                        ? op >= 2
                        : (op == 3 && in_ == 9) || (op == 4 && in_ == 10) || (op == 5 && in_ == 8)
                            || (op == 6 && in_ == 5) || (op == 2 && in_ == 12);
                    assertEq(
                        innerOk, !twice, "a re-entry lands as it would alone, but never the same payout twice"
                    );
                }
                vm.revertToState(snap);
            }
        }
    }

    function outer(uint256 op) internal view returns (bytes memory) {
        if (op == 0) return abi.encodeCall(ZecSwap.deposit, (address(token), 5000));
        if (op == 1) return abi.encodeCall(ZecSwap.withdraw, (address(token), 3000, address(relay)));
        if (op == 2) {
            return abi.encodeCall(ZecSwap.openReverse, (pending, signOpenReverse(swaps, pendingKey, pending)));
        }
        if (op == 3) return payTo(cases[0], recipient);
        if (op == 4) return shield(cases[2], 5, true);
        if (op == 5) return shield(cases[4], 9, false);
        return rescueOf(cases[5], 0);
    }

    function reentry(uint256 in_) internal view returns (bytes memory) {
        if (in_ == 1) return abi.encodeCall(ZecSwap.withdraw, (address(token), 1e13, address(relay)));
        if (in_ == 2) return abi.encodeCall(ZecSwap.deposit, (address(token), 7000));
        if (in_ == 3) return payTo(cases[1], recipient);
        if (in_ == 4) return shield(cases[3], 7, true);
        if (in_ == 5) return rescueOf(cases[5], 0);
        if (in_ == 6) {
            return abi.encodeCall(ZecSwap.claim, (cases[6].id, cases[6].terms, cases[6].claimShare));
        }
        if (in_ == 7) {
            return abi.encodeCall(ZecSwap.refund, (cases[7].id, cases[7].terms, cases[7].refundShare));
        }
        if (in_ == 8) return shield(cases[4], 9, false);
        if (in_ == 9) return payTo(cases[0], recipient);
        if (in_ == 10) return shield(cases[2], 5, true);
        if (in_ == 12) return outer(2);
        if (in_ == 13) {
            uint64 deadline = uint64(block.timestamp + 1 hours);
            return abi.encodeCall(
                ZecSwap.readyWithSig, (cases[8].id, cases[8].terms, deadline, readySig(cases[8], deadline))
            );
        }
        (, uint256[2] memory e) = pair(30);
        (, uint256[2] memory z) = pair(31);
        uint64 t0 = uint64(block.timestamp + 1 hours);
        return abi.encodeCall(ZecSwap.open, (address(token), AMOUNT, e, z, recipient, t0, t0 + 1 hours, 0));
    }

    function payTo(Case memory c, address to) internal view returns (bytes memory) {
        bytes memory sig = sign(swaps, c.authKey, payoutToDigest(c, to, relayer, FEE));
        return abi.encodeCall(ZecSwap.payoutTo, (c.id, c.terms, to, FEE, sig));
    }

    function shield(Case memory c, uint256 seed, bool forward) internal view returns (bytes memory) {
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(seed);
        bytes memory sig = sign(
            swaps, c.authKey, forward ? payoutDigest(c, relayer, FEE) : refundPayoutDigest(c, relayer, FEE)
        );
        return forward
            ? abi.encodeCall(ZecSwap.payout, (c.id, c.terms, npk, ct, FEE, sig))
            : abi.encodeCall(ZecSwap.refundPayout, (c.id, c.terms, npk, ct, FEE, sig));
    }

    function rescueOf(Case memory c, uint64 nonce) internal view returns (bytes memory) {
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(500);
        uint64 deadline = uint64(block.timestamp + 1 hours);
        bytes memory sig = sign(swaps, c.authKey, rescueDigest(c, 500, relayer, FEE, nonce, deadline));
        return abi.encodeCall(ZecSwap.rescue, (c.id, c.terms, npk, ct, FEE, nonce, deadline, sig));
    }

    function misbehave(uint256 m) internal {
        WeirdToken.Answer[6] memory answers = [
            WeirdToken.Answer.True,
            WeirdToken.Answer.Nothing,
            WeirdToken.Answer.False,
            WeirdToken.Answer.Short,
            WeirdToken.Answer.NotABool,
            WeirdToken.Answer.Long
        ];
        if (m < 6) return token.set(answers[m], false, false, false, 0);
        if (m == 6) return token.set(WeirdToken.Answer.True, true, false, false, 0);
        if (m == 7) return token.set(WeirdToken.Answer.True, false, true, false, 0);
        if (m == 8) return token.set(WeirdToken.Answer.True, false, false, true, 0);
        if (m == 9) return token.set(WeirdToken.Answer.Nothing, false, false, false, 100);
        token.blacklist(blocked(m), true);
    }

    function blocked(uint256 m) internal view returns (address) {
        address[7] memory who = [
            address(swaps),
            recipient,
            address(relay),
            swaps.vaultOf(cases[2].id),
            address(swaps.RAILGUN()),
            maker,
            swaps.vaultOf(cases[5].id)
        ];
        return who[m - 10];
    }

    function unblock() internal {
        for (uint256 m = 10; m < MODES; ++m) {
            token.blacklist(blocked(m), false);
        }
    }

    function lands(uint256 m, uint256 op) internal pure returns (bool) {
        if (m == 0 || m == 1 || m == 5 || m == 7 || m == 8 || m == 15) return true;
        if (m >= 2 && m <= 4 || m == 6 || m == 12) return false;
        if (m == 9) return op != 0 && op != 2;
        if (m == 10) return op == 6;
        if (m == 11) return op != 3;
        if (m == 13) return op != 4;
        if (m == 14) return op < 4;
        return op != 6;
    }

    function conserved() internal view {
        uint256 owed;
        for (uint256 i; i < accounts.length; ++i) {
            owed += swaps.balanceOf(accounts[i], address(token));
        }
        bytes32 escrowed = swaps.reverseSwapId(pending.user, pending.makerKey);
        for (uint256 i; i < cases.length + 1; ++i) {
            bytes32 id = i < cases.length ? cases[i].id : escrowed;
            ZecSwap.Swap memory s = swaps.getSwap(id);
            (bytes32 note,) = swaps.reverseFunding(id);
            bool live = s.stage == ZecSwap.Stage.Open || s.stage == ZecSwap.Stage.Ready;
            bool held = !s.paidOut
                && (note == 0 ? s.stage == ZecSwap.Stage.Claimed : s.stage == ZecSwap.Stage.Refunded);
            if (live || held) owed += i < cases.length ? cases[i].terms.amount : pending.amount;
        }
        (, uint256[2] memory z) = pair(31);
        ZecSwap.Swap memory opened = swaps.getSwap(swaps.swapId(address(relay), z));
        if (opened.stage == ZecSwap.Stage.Open) owed += AMOUNT;
        assertEq(token.balanceOf(address(swaps)), owed, "the escrow holds exactly what it owes");
    }

    function holdings() internal view returns (bytes32) {
        address[8] memory who = [
            address(swaps),
            address(relay),
            recipient,
            swaps.vaultOf(cases[2].id),
            swaps.vaultOf(cases[4].id),
            swaps.vaultOf(cases[5].id),
            address(swaps.RAILGUN()),
            address(0x7ea5)
        ];
        uint256[8] memory each;
        for (uint256 i; i < who.length; ++i) {
            each[i] = token.balanceOf(who[i]);
        }
        return keccak256(abi.encode(each, swaps.balanceOf(address(relay), address(token))));
    }
}
