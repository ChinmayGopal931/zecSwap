// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {ZecSwap} from "../../src/ZecSwap.sol";
import {IRailgun} from "../../src/ShieldVault.sol";
import {SwapFixture} from "../utils/SwapFixture.sol";

contract DigestsFfiTest is SwapFixture {
    ZecSwap internal swaps;

    function setUp() public override {
        vm.skip(keccak256(bytes(vm.envOr("FOUNDRY_PROFILE", string("")))) != keccak256("ffi"));
        super.setUp();
        swaps = deploy(1 hours, 24 hours);
    }

    function digestOf(bytes32 structHash) internal view returns (bytes32) {
        bytes32 domain = keccak256(
            abi.encode(
                keccak256(
                    "EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)"
                ),
                keccak256("ZecSwap"),
                keccak256("1"),
                block.chainid,
                address(swaps)
            )
        );
        return keccak256(abi.encodePacked("\x19\x01", domain, structHash));
    }

    function rust(string[] memory args) internal returns (bytes32) {
        string[] memory cmd = new string[](args.length + 4);
        cmd[0] = string.concat(vm.projectRoot(), "/../target/release/examples/evm_vectors");
        cmd[1] = "digest";
        cmd[2] = args[0];
        cmd[3] = vm.toString(block.chainid);
        cmd[4] = vm.toString(address(swaps));
        for (uint256 i = 1; i < args.length; i++) {
            cmd[i + 4] = args[i];
        }
        return abi.decode(vm.ffi(cmd), (bytes32));
    }

    function testFuzz_readyDigestMatches(bytes32 id, uint64 deadline) public {
        string[] memory a = new string[](3);
        (a[0], a[1], a[2]) = ("ready", vm.toString(id), vm.toString(deadline));
        assertEq(rust(a), digestOf(keccak256(abi.encode(READY_TYPEHASH, id, deadline))));
    }

    function testFuzz_payoutDigestMatches(bytes32 id, address relayer, uint128 fee) public {
        string[] memory a = new string[](4);
        (a[0], a[1], a[2], a[3]) = ("payout", vm.toString(id), vm.toString(relayer), vm.toString(fee));
        assertEq(rust(a), digestOf(keccak256(abi.encode(PAYOUT_TYPEHASH, id, relayer, fee))));
    }

    function testFuzz_payoutToDigestMatches(bytes32 id, address to, address relayer, uint128 fee) public {
        string[] memory a = new string[](5);
        (a[0], a[1], a[2], a[3], a[4]) =
            ("payout-to", vm.toString(id), vm.toString(to), vm.toString(relayer), vm.toString(fee));
        assertEq(rust(a), digestOf(keccak256(abi.encode(PAYOUT_TO_TYPEHASH, id, to, relayer, fee))));
    }

    function testFuzz_refundPayoutDigestMatches(bytes32 id, address relayer, uint128 fee) public {
        string[] memory a = new string[](4);
        (a[0], a[1], a[2], a[3]) = ("refund-payout", vm.toString(id), vm.toString(relayer), vm.toString(fee));
        assertEq(rust(a), digestOf(keccak256(abi.encode(REFUND_PAYOUT_TYPEHASH, id, relayer, fee))));
    }

    function testFuzz_rescueDigestMatches(
        bytes32 id,
        bytes32 note,
        address relayer,
        uint128 fee,
        uint64 nonce,
        uint64 deadline
    ) public {
        string[] memory a = new string[](7);
        a[0] = "rescue";
        a[1] = vm.toString(id);
        a[2] = vm.toString(note);
        a[3] = vm.toString(relayer);
        a[4] = vm.toString(fee);
        a[5] = vm.toString(nonce);
        a[6] = vm.toString(deadline);
        assertEq(
            rust(a), digestOf(keccak256(abi.encode(RESCUE_TYPEHASH, id, note, relayer, fee, nonce, deadline)))
        );
    }

    function testFuzz_everyPayoutSignedOverRustsDigestLandsOnAnyChain(
        uint8 kind,
        uint128 fee,
        address to,
        uint64 chainId
    ) public {
        vm.chainId(bound(chainId, 1, type(uint64).max));
        kind %= 4;
        fee = uint128(bound(fee, 0, AMOUNT - 1));
        Case memory c = kind == 2
            ? openEscrow(swaps, 0, 1, AMOUNT)
            : openWith(swaps, 0, 1, AMOUNT, kind == 1 ? bytes32(0) : commitmentOf(1));
        settle(c, kind != 2);
        vm.assume(
            to != address(0) && to != address(swaps) && to != swaps.vaultOf(c.id)
                && to != address(swaps.VAULT_LOGIC()) && to != address(railgun)
        );
        vm.prank(relayer);
        (bool ok,) = address(swaps).call(paying(c, kind, kind == 3 ? 0 : fee, to));
        assertTrue(ok, "a payout signed over Rust's digest");
        if (kind == 3) rescuing(c, fee);
    }

    function paying(Case memory c, uint8 kind, uint128 fee, address to) internal returns (bytes memory) {
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(1);
        string[] memory a = new string[](kind == 1 ? 5 : 4);
        (a[0], a[1], a[2], a[3]) = ("payout", vm.toString(c.id), vm.toString(relayer), vm.toString(fee));
        if (kind == 1) {
            (a[0], a[2], a[3], a[4]) = ("payout-to", vm.toString(to), vm.toString(relayer), vm.toString(fee));
            return abi.encodeCall(ZecSwap.payoutTo, (c.id, c.terms, to, fee, signed(c, rust(a))));
        }
        if (kind == 2) {
            a[0] = "refund-payout";
            return abi.encodeCall(ZecSwap.refundPayout, (c.id, c.terms, npk, ct, fee, signed(c, rust(a))));
        }
        return abi.encodeCall(ZecSwap.payout, (c.id, c.terms, npk, ct, fee, signed(c, rust(a))));
    }

    function rescuing(Case memory c, uint128 fee) internal {
        usdc.mint(swaps.vaultOf(c.id), AMOUNT);
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(2);
        string[] memory r = new string[](7);
        (r[0], r[1], r[2], r[3]) =
            ("rescue", vm.toString(c.id), vm.toString(commitmentOf(2)), vm.toString(relayer));
        (r[4], r[5], r[6]) = (vm.toString(fee), "0", vm.toString(block.timestamp));
        bytes memory sig = signed(c, rust(r));
        vm.prank(relayer);
        swaps.rescue(c.id, c.terms, npk, ct, fee, 0, uint64(block.timestamp), sig);
    }

    function signed(Case memory c, bytes32 digest) internal pure returns (bytes memory) {
        (uint8 v, bytes32 r, bytes32 s) = vm.sign(c.authKey, digest);
        return abi.encodePacked(r, s, v);
    }

    function testFuzz_openReverseDigestMatchesAndLands(
        uint256 ki,
        uint256 kj,
        uint64 t0After,
        uint64 t1After,
        uint64 deadlineAfter,
        uint96 amount
    ) public {
        (, uint256[2] memory M) = pair(ki);
        (, uint256[2] memory U) = pair(kj);
        vm.assume(M[0] != U[0]);
        t0After = uint64(bound(t0After, 1 hours, 7 days));
        t1After = uint64(bound(t1After, t0After + 1 hours, t0After + 7 days));
        deadlineAfter = uint64(bound(deadlineAfter, 0, t0After - 1));
        Case memory c;
        ZecSwap.ReverseOpen memory r = reverseTerms(
            c,
            maker,
            ki,
            kj,
            uint64(block.timestamp) + t0After,
            uint64(block.timestamp) + t1After,
            uint64(block.timestamp) + deadlineAfter
        );
        r.amount = uint128(bound(amount, 1, type(uint96).max));
        string[] memory a = new string[](11);
        a[0] = "open-reverse";
        a[1] = vm.toString(r.maker);
        a[2] = vm.toString(r.user);
        a[3] = vm.toString(r.token);
        a[4] = vm.toString(r.amount);
        a[5] = vm.toString(abi.encodePacked(r.makerKey));
        a[6] = vm.toString(abi.encodePacked(r.userKey));
        a[7] = vm.toString(r.t0);
        a[8] = vm.toString(r.t1);
        a[9] = vm.toString(r.refundNote);
        a[10] = vm.toString(r.deadline);
        bytes32 digest = rust(a);
        bytes32 structHash = keccak256(
            abi.encode(
                OPEN_REVERSE_TYPEHASH,
                r.maker,
                r.user,
                r.token,
                r.amount,
                keccak256(abi.encode(r.makerKey)),
                keccak256(abi.encode(r.userKey)),
                r.t0,
                r.t1,
                r.refundNote,
                r.deadline
            )
        );
        assertEq(digest, digestOf(structHash));
        (uint8 v, bytes32 rr, bytes32 ss) = vm.sign(c.authKey, digest);
        bytes memory sig = abi.encodePacked(rr, ss, v);
        usdc.mint(adapt, r.amount);
        vm.prank(adapt);
        usdc.approve(address(swaps), r.amount);
        vm.prank(adapt);
        bytes32 id = swaps.openReverse(r, sig);
        assertEq(uint8(swaps.getSwap(id).stage), OPEN);
        uint64 deadline = uint64(block.timestamp + 120);
        string[] memory b = new string[](3);
        (b[0], b[1], b[2]) = ("ready", vm.toString(id), vm.toString(deadline));
        (v, rr, ss) = vm.sign(c.authKey, rust(b));
        ZecSwap.Terms memory t =
            ZecSwap.Terms(r.user, r.token, r.amount, r.userKey, r.makerKey, r.maker, r.t0, r.t1, 0);
        swaps.readyWithSig(id, t, deadline, abi.encodePacked(rr, ss, v));
        assertEq(uint8(swaps.getSwap(id).stage), READY);
    }
}
