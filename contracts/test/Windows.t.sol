// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {ZecSwap} from "../src/ZecSwap.sol";
import {WindowsBase} from "./utils/WindowsBase.sol";

contract WindowsTest is WindowsBase {
    uint256 internal constant FAR = type(uint64).max;

    struct Moment {
        uint256 at;
        bool claims;
        bool refunds;
    }

    function test_atEveryEdgeOneSideAloneMayRevealAsTheDesignSays() public {
        uint256[2][4] memory windows =
            [[uint256(1), 1], [uint256(30 minutes), 1 hours], [uint256(1 hours), 24 hours], [uint256(1), 3]];
        for (uint256 w; w < windows.length; ++w) {
            ZecSwap swaps = deploy(windows[w][0], windows[w][1]);
            uint256 min = windows[w][0];
            uint64 now_ = uint64(block.timestamp);
            uint64[2][3] memory deadlines = [
                [now_ + uint64(min), now_ + uint64(2 * min)],
                [now_ + uint64(min) + 7, now_ + uint64(3 * min) + 11],
                [uint64(FAR - min), uint64(FAR)]
            ];
            for (uint256 d; d < deadlines.length; ++d) {
                for (uint256 path; path < 6; ++path) {
                    edges(swaps, path < 3, path % 3, deadlines[d][0], deadlines[d][1]);
                }
            }
        }
    }

    function testFuzz_atAnyMomentOneSideAloneMayReveal(
        uint32 minWindow,
        uint32 lateWindow,
        uint64 t0After,
        uint64 gap,
        uint256 readyAt,
        uint256 at,
        bool fwd
    ) public {
        uint256 min = bound(minWindow, 1, 7 days);
        uint256 late = bound(lateWindow, min, type(uint32).max);
        ZecSwap swaps = deploy(min, late);
        uint64 t0 = uint64(block.timestamp + bound(t0After, min, 30 days));
        uint64 t1 = uint64(bound(gap, t0 + min, t0 + 30 days));
        Case memory c = open(swaps, fwd, t0, t1);
        bool ready;
        uint256 when = bound(readyAt, block.timestamp, uint256(t1) + late + 1);
        if (readyAt % 2 == 0) {
            vm.warp(when);
            (ready,) = doReady(c, uint64(block.timestamp));
            assertEq(ready, when < t0, "ready only before t0");
        }
        vm.warp(bound(at, block.timestamp, uint256(t1) + 2 * late + 1));
        judge(c, ready, Moment(block.timestamp, false, false), late);
    }

    function test_openTakesWindowsOfMinWindowAndRefusesASecondLess() public {
        uint256[4] memory mins = [uint256(1), 30 minutes, 1 hours, type(uint32).max];
        for (uint256 m; m < mins.length; ++m) {
            ZecSwap swaps = deploy(mins[m], mins[m]);
            uint256 min = mins[m];
            for (uint256 a; a < 3; ++a) {
                for (uint256 b; b < 3; ++b) {
                    uint64 t0 = uint64(block.timestamp + min + a - 1);
                    uint64 t1 = uint64(t0 + min + b - 1);
                    bool timely = a > 0 && b > 0;
                    uint256 snap = vm.snapshotState();
                    (, uint256[2] memory e) = pair(0);
                    (, uint256[2] memory z) = pair(1);
                    vm.prank(maker);
                    (bool ok, bytes memory ret) = address(swaps).call(
                        abi.encodeCall(ZecSwap.open, (address(usdc), AMOUNT, e, z, maker, t0, t1, bytes32(0)))
                    );
                    assertEq(ok, timely, "open's windows");
                    if (!ok) assertEq(selectorOf(ret), ZecSwap.InvalidDeadlines.selector);
                    vm.revertToState(snap);
                    for (uint256 d; d < 4; ++d) {
                        uint64 deadline = uint64([block.timestamp - 1, block.timestamp, t0 - 1, t0][d]);
                        (ok, ret) = tryOpenReverse(swaps, t0, t1, deadline);
                        bool live = deadline >= block.timestamp;
                        assertEq(ok, timely && live && deadline < t0, "openReverse's windows and deadline");
                        if (!ok) {
                            assertEq(
                                selectorOf(ret),
                                live ? ZecSwap.InvalidDeadlines.selector : ZecSwap.Expired.selector
                            );
                        }
                        vm.revertToState(snap);
                    }
                }
            }
        }
    }

    function test_aReadyLandsOnlyBeforeT0AndOnlyOnAnOpenSwap() public {
        ZecSwap swaps = deploy(1 hours, 24 hours);
        uint64 t0 = uint64(block.timestamp + 1 hours);
        uint64 t1 = t0 + 1 hours;
        for (uint256 path; path < 2; ++path) {
            for (uint256 offset; offset < 3; ++offset) {
                uint256 snap = vm.snapshotState();
                Case memory c = open(swaps, path == 0, t0, t1);
                vm.warp(t0 + offset - 1);
                (bool ok, bytes4 sel) = doReady(c, uint64(block.timestamp));
                assertEq(ok, offset == 0);
                if (!ok) assertEq(sel, ZecSwap.Expired.selector);
                if (ok) {
                    (ok, sel) = doReady(c, uint64(block.timestamp));
                    assertFalse(ok, "a ready swap is never made ready again");
                    assertEq(sel, ZecSwap.WrongStage.selector);
                }
                vm.revertToState(snap);
            }
            uint256 again = vm.snapshotState();
            Case memory r = open(swaps, path == 0, t0, t1);
            vm.warp(t0 - 10);
            if (path == 1) {
                (bool late,) = address(swaps).call(
                    abi.encodeCall(
                        ZecSwap.readyWithSig, (r.id, r.terms, uint64(t0 - 11), readySig(r, t0 - 11))
                    )
                );
                assertFalse(late, "a ready past its deadline");
                (bool atDeadline,) = address(swaps).call(
                    abi.encodeCall(
                        ZecSwap.readyWithSig, (r.id, r.terms, uint64(t0 - 10), readySig(r, t0 - 10))
                    )
                );
                assertTrue(atDeadline, "a ready at its deadline");
            }
            vm.revertToState(again);
        }
    }

    function edges(ZecSwap swaps, bool fwd, uint256 readiness, uint64 t0, uint64 t1) internal {
        uint256 late = swaps.LATE_WINDOW();
        uint256 snap = vm.snapshotState();
        Case memory c = open(swaps, fwd, t0, t1);
        bool ready;
        if (readiness > 0) {
            vm.warp(readiness == 1 ? block.timestamp : uint256(t0) - 1);
            bool ok;
            (ok,) = doReady(c, uint64(block.timestamp));
            assertTrue(ok, "a ready before t0");
            ready = true;
        }
        uint256[3] memory edge = [uint256(t0), t1, uint256(t1) + late];
        for (uint256 e; e < 3; ++e) {
            for (uint256 offset; offset < 3; ++offset) {
                uint256 at = edge[e] + offset - 1;
                if (at < block.timestamp) continue;
                uint256 inner = vm.snapshotState();
                vm.warp(at);
                judge(c, ready, Moment(at, false, false), late);
                vm.revertToState(inner);
            }
        }
        vm.revertToState(snap);
    }

    function judge(Case memory c, bool ready, Moment memory m, uint256 late) internal {
        (uint64 t0, uint64 t1) = (c.terms.t0, c.terms.t1);
        if (c.fwd) {
            m.claims = (m.at < t1 && (ready || m.at >= t0)) || m.at >= uint256(t1) + late;
            m.refunds = (!ready && m.at < t0) || (m.at >= t1 && m.at < uint256(t1) + late);
        } else {
            m.claims = ready && m.at < t1;
            m.refunds = !ready || m.at >= t1;
        }
        assertTrue(m.claims != m.refunds, "the design leaves one side alone to reveal");
        (bool claimed, bytes4 claimSel) = claims(c);
        (bool refunded, bytes4 refundSel) = refunds(c);
        assertEq(claimed, m.claims, "the claim's window");
        assertEq(refunded, m.refunds, "the refund's window");
        if (!claimed) assertEq(claimSel, ZecSwap.NotNow.selector);
        if (!refunded) assertEq(refundSel, ZecSwap.NotNow.selector);
        uint256 snap = vm.snapshotState();
        (bool wrong,) = doClaim(c, c.refundShare);
        assertFalse(wrong, "a claim with the maker's share");
        (wrong,) = doRefund(c, c.claimShare);
        assertFalse(wrong, "a refund with the user's share");
        (bool readied, bytes4 readySel) = doReady(c, uint64(m.at));
        assertEq(readied, !ready && m.at < t0, "a ready's window");
        if (!readied) assertEq(readySel, m.at >= t0 ? ZecSwap.Expired.selector : ZecSwap.WrongStage.selector);
        vm.revertToState(snap);
        settledStaySettled(c, m.claims);
    }

    function settledStaySettled(Case memory c, bool claimNow) internal {
        uint256 snap = vm.snapshotState();
        (bool ok,) = claimNow ? doClaim(c, c.claimShare) : doRefund(c, c.refundShare);
        assertTrue(ok);
        uint8 settled = claimNow ? CLAIMED : REFUNDED;
        assertEq(stageOf(c), settled);
        assertEq(c.swaps.getSwap(c.id).secret, claimNow ? c.claimShare : c.refundShare);
        uint256[3] memory later = [block.timestamp, uint256(c.terms.t1), uint256(c.terms.t1) + 2 days];
        for (uint256 i; i < later.length; ++i) {
            if (later[i] < block.timestamp) continue;
            vm.warp(later[i]);
            (bool a, bytes4 sa) = doClaim(c, c.claimShare);
            (bool b, bytes4 sb) = doRefund(c, c.refundShare);
            (bool r, bytes4 sr) = doReady(c, uint64(block.timestamp));
            assertFalse(a || b || r, "a settled swap takes no reveal and no ready");
            assertEq(sa, ZecSwap.NotNow.selector);
            assertEq(sb, ZecSwap.NotNow.selector);
            assertTrue(sr == ZecSwap.WrongStage.selector || sr == ZecSwap.Expired.selector);
            assertEq(stageOf(c), settled);
        }
        vm.revertToState(snap);
    }

    function open(ZecSwap swaps, bool fwd, uint64 t0, uint64 t1) internal returns (Case memory c) {
        if (fwd) return openForward(swaps, maker, 0, 1, t0, t1);
        uint64 deadline = uint64(block.timestamp);
        c = openReverse(swaps, makeAddr("zec-maker"), 2, 3, t0, t1, deadline);
    }

    function tryOpenReverse(ZecSwap swaps, uint64 t0, uint64 t1, uint64 deadline)
        internal
        returns (bool ok, bytes memory ret)
    {
        Case memory c;
        ZecSwap.ReverseOpen memory r = reverseTerms(c, makeAddr("zec-maker"), 2, 3, t0, t1, deadline);
        bytes memory sig = signOpenReverse(swaps, c.authKey, r);
        usdc.mint(adapt, r.amount);
        vm.prank(adapt);
        usdc.approve(address(swaps), r.amount);
        vm.prank(adapt);
        (ok, ret) = address(swaps).call(abi.encodeCall(ZecSwap.openReverse, (r, sig)));
    }
}
