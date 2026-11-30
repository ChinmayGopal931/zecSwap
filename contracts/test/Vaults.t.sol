// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {IRailgun, ShieldVault} from "../src/ShieldVault.sol";
import {ZecSwap} from "../src/ZecSwap.sol";
import {SwapFixture} from "./utils/SwapFixture.sol";

contract VaultsTest is SwapFixture {
    ZecSwap internal swaps;
    address internal recipient = makeAddr("recipient");

    function setUp() public override {
        super.setUp();
        swaps = deploy(1 hours, 24 hours);
    }

    function testFuzz_onlyTheEscrowDrivesAVaultOrItsLogic(address caller, uint128 fee, bytes32 npk) public {
        vm.assume(caller != address(swaps));
        Case memory c = paid(true);
        usdc.mint(swaps.vaultOf(c.id), AMOUNT);
        (, IRailgun.ShieldCiphertext memory ct) = noteOf(1);
        address[2] memory targets = [swaps.vaultOf(c.id), address(swaps.VAULT_LOGIC())];
        for (uint256 i; i < 2; ++i) {
            vm.prank(caller);
            vm.expectRevert(ShieldVault.NotEscrow.selector);
            ShieldVault(targets[i]).shield(railgun, address(usdc), npk, ct, bound(fee, 0, AMOUNT - 1), caller);
        }
        assertEq(usdc.balanceOf(swaps.vaultOf(c.id)), AMOUNT);
    }

    function testFuzz_aVaultIsTheEscrowsOwnProxyAtAnAddressNobodyElseCanFill(bytes32 salt, address deployer)
        public
    {
        vm.assume(deployer != address(swaps));
        Case memory c = paid(uint256(salt) % 2 == 0);
        address logic = address(swaps.VAULT_LOGIC());
        bytes memory creation = abi.encodePacked(
            hex"3d602d80600a3d3981f3363d3d373d3d3d363d73", logic, hex"5af43d82803e903d91602b57fd5bf3"
        );
        bytes memory runtime =
            abi.encodePacked(hex"363d3d373d3d3d363d73", logic, hex"5af43d82803e903d91602b57fd5bf3");
        address vault = swaps.vaultOf(c.id);
        assertEq(vault, vm.computeCreate2Address(c.id, keccak256(creation), address(swaps)));
        assertEq(swaps.vaultOf(salt), vm.computeCreate2Address(salt, keccak256(creation), address(swaps)));
        if (c.terms.payoutNote != 0) assertEq(vault.code, runtime, "a paid-out swap's vault is the proxy");
        else assertEq(vault.code.length, 0, "an account swap never has a vault");
        assertTrue(vm.computeCreate2Address(c.id, keccak256(creation), deployer) != vault);
        assertTrue(
            vm.computeCreateAddress(address(swaps), 1) == logic, "the logic is the escrow's first child"
        );
        assertTrue(vault != logic);
    }

    function testFuzz_whatReachesAVaultBeforeItsPayoutShieldsWithIt(uint64 early, uint128 fee) public {
        Case memory c = openWith(swaps, 0, 1, AMOUNT, commitmentOf(1));
        settle(c, true);
        usdc.mint(swaps.vaultOf(c.id), early);
        fee = uint128(bound(fee, 0, uint256(AMOUNT) + early - 1));
        bytes memory sig = sign(swaps, c.authKey, payoutDigest(c, relayer, fee));
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(1);
        vm.prank(relayer);
        swaps.payout(c.id, c.terms, npk, ct, fee, sig);
        uint256 value = uint256(AMOUNT) + early - fee;
        assertEq(usdc.balanceOf(swaps.vaultOf(c.id)), 0);
        assertEq(railgun.last().value, value - value * 25 / 10_000);
        assertEq(railgun.last().from, swaps.vaultOf(c.id));
    }

    function test_aVaultTakesNothingBeforeItsSwapPaysOutAndAnAccountSwapNeverHasOne() public {
        for (uint256 path; path < 6; ++path) {
            uint256 snap = vm.snapshotState();
            bool railgunRoute = path % 2 == 0;
            Case memory c = path < 4
                ? openWith(swaps, 0, 1, AMOUNT, railgunRoute ? commitmentOf(1) : bytes32(0))
                : openEscrow(swaps, 0, 1, AMOUNT);
            if (path >= 2) settle(c, path < 4 || path == 5);
            usdc.mint(swaps.vaultOf(c.id), AMOUNT);
            (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(2);
            uint64 deadline = uint64(block.timestamp + 1 hours);
            bytes memory sig = sign(swaps, c.authKey, rescueDigest(c, 2, relayer, 0, 0, deadline));
            (bool ok, bytes4 sel) = callAs(
                relayer,
                address(swaps),
                abi.encodeCall(ZecSwap.rescue, (c.id, c.terms, npk, ct, 0, 0, deadline, sig))
            );
            assertFalse(ok, "no rescue before a payout");
            assertEq(sel, ZecSwap.WrongStage.selector);
            if (path == 3) {
                bytes memory to = abi.encodeCall(
                    ZecSwap.payoutTo,
                    (
                        c.id,
                        c.terms,
                        recipient,
                        0,
                        sign(swaps, c.authKey, payoutToDigest(c, recipient, relayer, 0))
                    )
                );
                (ok,) = callAs(relayer, address(swaps), to);
                assertTrue(ok);
                (ok, sel) = callAs(
                    relayer,
                    address(swaps),
                    abi.encodeCall(ZecSwap.rescue, (c.id, c.terms, npk, ct, 0, 0, deadline, sig))
                );
                assertFalse(ok, "an account swap has no vault to rescue from");
                assertEq(swaps.vaultOf(c.id).code.length, 0);
            }
            vm.revertToState(snap);
        }
    }

    function paid(bool railgunRoute) internal returns (Case memory c) {
        c = openWith(swaps, 0, 1, AMOUNT, railgunRoute ? commitmentOf(1) : bytes32(0));
        settle(c, true);
        bytes memory data;
        if (railgunRoute) {
            (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(1);
            data = abi.encodeCall(
                ZecSwap.payout,
                (c.id, c.terms, npk, ct, 0, sign(swaps, c.authKey, payoutDigest(c, relayer, 0)))
            );
        } else {
            data = abi.encodeCall(
                ZecSwap.payoutTo,
                (
                    c.id,
                    c.terms,
                    recipient,
                    0,
                    sign(swaps, c.authKey, payoutToDigest(c, recipient, relayer, 0))
                )
            );
        }
        (bool ok,) = callAs(relayer, address(swaps), data);
        assertTrue(ok);
    }
}
