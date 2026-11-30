// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {ZecSwap} from "../../src/ZecSwap.sol";
import {WindowsBase} from "../utils/WindowsBase.sol";

contract WindowsSpecFfiTest is WindowsBase {
    uint256 internal constant SPECS = 97;

    struct Spec {
        string reveal;
        bool forward;
        string stage;
        uint256 head;
        uint64 t0;
        uint64 t1;
        uint256 edge;
        uint64 readyLife;
        bool send;
    }

    string internal json;

    function setUp() public override {
        vm.skip(keccak256(bytes(vm.envOr("FOUNDRY_PROFILE", string("")))) != keccak256("ffi"));
        super.setUp();
        string[] memory cmd = new string[](2);
        cmd[0] = "cat";
        cmd[1] = string.concat(vm.projectRoot(), "/../crates/zecswap-chain/tests/windows-spec-vectors.json");
        json = string(vm.ffi(cmd));
    }

    function test_everyRevealThePortSpecSendsLandsAtItsHeadAndAtItsLastSecond() public {
        uint256 sent;
        for (uint256 i; i < SPECS; ++i) {
            Spec memory v = spec(i);
            uint256 snap = vm.snapshotState();
            ZecSwap swaps = deploy(
                vm.parseJsonUint(json, at(i, ".view.min_window")),
                vm.parseJsonUint(json, at(i, ".view.late_window"))
            );
            Case memory c = staged(swaps, v);
            bool settled = !equal(v.stage, "open") && !equal(v.stage, "ready");
            uint256 last = v.edge == 0 ? v.head + 365 days : v.edge - 1;
            if (equal(v.reveal, "user_ready")) last = min(last, v.head + v.readyLife);
            uint256[2] memory moments = [v.head, last];
            for (uint256 m; m < 2; ++m) {
                uint256 inner = vm.snapshotState();
                vm.warp(moments[m]);
                bool lands = reveal(c, v);
                if (v.send) {
                    assertTrue(
                        lands, string.concat("vector ", vm.toString(i), " sends what the contract refuses")
                    );
                }
                if (settled) {
                    assertFalse(lands, string.concat("vector ", vm.toString(i), " lands on a settled swap"));
                }
                vm.revertToState(inner);
            }
            if (v.send) ++sent;
            vm.revertToState(snap);
        }
        assertEq(sent, 32, "every vector the spec sends");
    }

    function spec(uint256 i) internal view returns (Spec memory v) {
        v.reveal = vm.parseJsonString(json, at(i, ".reveal"));
        v.forward = equal(vm.parseJsonString(json, at(i, ".view.direction")), "forward");
        v.stage = vm.parseJsonString(json, at(i, ".view.stage"));
        v.head = vm.parseJsonUint(json, at(i, ".view.head_ts"));
        v.t0 = uint64(vm.parseJsonUint(json, at(i, ".view.t0")));
        v.t1 = uint64(vm.parseJsonUint(json, at(i, ".view.t1")));
        v.edge = abi.decode(vm.parseJson(json, at(i, ".expect.edge")), (uint256));
        v.readyLife = uint64(vm.parseJsonUint(json, at(i, ".margins.ready_sig_ttl")));
        v.send = vm.parseJsonBool(json, at(i, ".expect.send"));
    }

    function staged(ZecSwap swaps, Spec memory v) internal returns (Case memory c) {
        vm.warp(v.t0 - 2 hours);
        uint256 unopened = vm.snapshotState();
        c = v.forward
            ? openForward(swaps, maker, 0, 1, v.t0, v.t1)
            : openReverse(swaps, makeAddr("zec-maker"), 2, 3, v.t0, v.t1, uint64(block.timestamp));
        if (equal(v.stage, "none")) {
            vm.revertToState(unopened);
            return c;
        }
        bool ok = true;
        if (equal(v.stage, "ready") || (!v.forward && equal(v.stage, "claimed"))) {
            (ok,) = doReady(c, uint64(block.timestamp));
        }
        if (equal(v.stage, "claimed")) {
            if (v.forward) vm.warp(v.t0);
            (ok,) = doClaim(c, c.claimShare);
        }
        if (equal(v.stage, "refunded")) (ok,) = doRefund(c, c.refundShare);
        assertTrue(ok, "the vector's stage");
    }

    function reveal(Case memory c, Spec memory v) internal returns (bool ok) {
        bytes32 kind = keccak256(bytes(v.reveal));
        if (kind == keccak256("maker_ready")) {
            (ok,) = doReady(c, 0);
        } else if (kind == keccak256("user_ready")) {
            (ok,) = doReady(c, uint64(v.head + v.readyLife));
        } else if (
            kind == keccak256("user_claim") || kind == keccak256("relayer_claim")
                || kind == keccak256("maker_claim")
        ) {
            (ok,) = doClaim(c, c.claimShare);
        } else {
            (ok,) = doRefund(c, c.refundShare);
        }
    }

    function at(uint256 i, string memory key) internal pure returns (string memory) {
        return string.concat("[", vm.toString(i), "]", key);
    }

    function equal(string memory a, string memory b) internal pure returns (bool) {
        return keccak256(bytes(a)) == keccak256(bytes(b));
    }

    function min(uint256 a, uint256 b) internal pure returns (uint256) {
        return a < b ? a : b;
    }
}
