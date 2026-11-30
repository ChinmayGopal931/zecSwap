// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {Pallas} from "../../src/Pallas.sol";
import {PallasHarness} from "../utils/PallasHarness.sol";
import {RustVectors} from "../utils/RustVectors.sol";

contract PallasFfiTest is RustVectors {
    uint256 internal constant P = Pallas.P;
    uint256 internal constant Q = Pallas.Q;
    uint256 internal constant OMEGA = 0x12ccca834acdba712caad5dc57aab1b01d1f8bd237ad31491dad5ebdfdfe4ab9;

    PallasHarness internal pallas = new PallasHarness();

    function setUp() public {
        vm.skip(keccak256(bytes(vm.envOr("FOUNDRY_PROFILE", string("")))) != keccak256("ffi"));
    }

    function testFuzz_matchesRust(uint256 k) public {
        k = bound(k, 1, Q - 1);
        (uint256 x, uint256 y) = rustMul(k);
        assertTrue(pallas.isSpendAuthMul(k, x, y));
        assertFalse(pallas.isSpendAuthMul(k, x, P - y));
    }

    function test_theFirstAndLastMultiplesMatchRust() public {
        for (uint256 k = 1; k <= 32; ++k) {
            (uint256 x, uint256 y) = rustMul(k);
            (uint256 nx, uint256 ny) = rustMul(Q - k);
            assertEq(nx, x, "[q - k]G is -[k]G");
            assertEq(ny, P - y);
            assertTrue(pallas.isSpendAuthMul(k, x, y));
            assertTrue(pallas.isSpendAuthMul(Q - k, nx, ny));
        }
    }

    function testFuzz_aPointIsAKeyExactlyWhereRustSaysSo(uint256 k, uint256 noise, uint8 how) public {
        (uint256 x, uint256 y) = rustMul(bound(k, 1, Q - 1));
        how %= 11;
        unchecked {
            if (how == 0) x += P;
            else if (how == 1) y += P;
            else if (how == 2) y = P - y;
            else if (how == 3) x = mulmod(x, OMEGA, P);
            else if (how == 4) y = noise;
            else if (how == 5) x = noise;
            else if (how == 6) (x, y) = (noise % P, (noise >> 3) % P);
            else if (how == 7) (x, y) = (0, 0);
            else if (how == 8) x = [0, 1, P - 1, P, type(uint256).max][noise % 5];
            else if (how == 9) y = [0, 1, P - 1, P, type(uint256).max][noise % 5];
        }
        assertEq(pallas.isOnCurve(x, y), rustOnCurve(x, y));
    }

    function testFuzz_aShareTakesAKeyExactlyWhereRustSaysSo(uint256 k, uint256 j, uint8 share, uint8 key)
        public
    {
        k = bound(k, 1, Q - 1);
        (uint256 x, uint256 y) = rustMul(k);
        uint256 s;
        unchecked {
            s = [j, k, Q - k, k + 1, k - 1, 0, 1, Q - 1, Q, Q + 1, k + Q, type(uint256).max][share % 12];
            if (key % 4 == 1) y = P - y;
            else if (key % 4 == 2) x += P;
            else if (key % 4 == 3) y += P;
        }
        assertEq(pallas.isSpendAuthMul(s, x, y), rustSpendAuth(s, x, y));
    }
}
