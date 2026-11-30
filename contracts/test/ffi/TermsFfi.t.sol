// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {Pallas} from "../../src/Pallas.sol";
import {IRailgun} from "../../src/ShieldVault.sol";
import {ZecSwap} from "../../src/ZecSwap.sol";
import {RustVectors} from "../utils/RustVectors.sol";
import {SpendAuthVectors} from "../utils/SpendAuthVectors.sol";

contract TermsFfiTest is SpendAuthVectors, RustVectors {
    ZecSwap internal swaps;

    function setUp() public override {
        vm.skip(keccak256(bytes(vm.envOr("FOUNDRY_PROFILE", string("")))) != keccak256("ffi"));
        super.setUp();
        swaps = new ZecSwap(1 hours, 24 hours, IRailgun(address(0)));
    }

    function testFuzz_rustHashesTermsAsTheContractDoes(
        address maker,
        address token,
        uint128 amount,
        uint256 makerIndex,
        uint256 userIndex,
        address user,
        uint64 t0,
        uint64 t1,
        bytes32 payoutNote
    ) public {
        Vector memory makerShare = randomVector(makerIndex);
        Vector memory userShare = randomVector(userIndex);
        ZecSwap.Terms memory terms = ZecSwap.Terms(
            maker,
            token,
            amount,
            [makerShare.x, makerShare.y],
            [userShare.x, userShare.y],
            user,
            t0,
            t1,
            payoutNote
        );
        assertEq(rustHash(terms), swaps.hashTerms(terms));
    }

    function testFuzz_rustHashesTermsOfAnySharesAsTheContractDoes(
        address maker,
        address token,
        uint128 amount,
        uint256 makerShare,
        uint256 userShare,
        address user,
        uint64 t0,
        uint64 t1,
        bytes32 payoutNote
    ) public {
        ZecSwap.Terms memory terms;
        (terms.makerKey[0], terms.makerKey[1]) = rustMul(bound(makerShare, 1, Pallas.Q - 1));
        (terms.userKey[0], terms.userKey[1]) = rustMul(bound(userShare, 1, Pallas.Q - 1));
        (terms.maker, terms.token, terms.amount, terms.user) = (maker, token, amount, user);
        (terms.t0, terms.t1, terms.payoutNote) = (t0, t1, payoutNote);
        assertEq(rustHash(terms), swaps.hashTerms(terms));
        assertEq(rustHash(terms), keccak256(abi.encode(terms)));
    }

    function rustHash(ZecSwap.Terms memory terms) internal returns (bytes32) {
        string[] memory a = new string[](10);
        a[0] = "terms";
        a[1] = vm.toString(terms.maker);
        a[2] = vm.toString(terms.token);
        a[3] = vm.toString(terms.amount);
        a[4] = vm.toString(abi.encodePacked(terms.makerKey));
        a[5] = vm.toString(abi.encodePacked(terms.userKey));
        a[6] = vm.toString(terms.user);
        a[7] = vm.toString(terms.t0);
        a[8] = vm.toString(terms.t1);
        a[9] = vm.toString(terms.payoutNote);
        return abi.decode(rust(a), (bytes32));
    }
}
