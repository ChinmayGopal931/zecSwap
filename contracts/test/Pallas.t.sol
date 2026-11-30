// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {Test} from "forge-std/Test.sol";

import {PallasHarness} from "./utils/PallasHarness.sol";
import {PallasReference as Ref} from "./utils/PallasReference.sol";

contract PallasTest is Test {
    uint256 internal constant P = Ref.P;
    uint256 internal constant Q = Ref.Q;
    uint256 internal constant OMEGA = 0x12ccca834acdba712caad5dc57aab1b01d1f8bd237ad31491dad5ebdfdfe4ab9;
    uint256 internal constant LAMBDA = 0x06819a58283e528e511db4d81cf70f5a0fed467d47c033af2aa9d2e050aa0e4f;
    uint256 internal constant SMALL = 96;

    PallasHarness internal pallas = new PallasHarness();

    function test_theBaseIsSpendAuthGOfPrimeOrderQ() public view {
        Ref.Point memory g = Ref.base();
        assertTrue(Ref.onCurve(g));
        assertTrue(pallas.isOnCurve(g.x, g.y));
        assertTrue(pallas.isSpendAuthMul(1, g.x, g.y));
        assertTrue(Ref.mulBase(Q).infinity, "q is the base's order");
        Ref.Point memory last = Ref.mulBase(Q - 1);
        assertEq(last.x, g.x);
        assertEq(last.y, P - g.y);
        assertTrue(pallas.isSpendAuthMul(Q - 1, last.x, last.y));
        assertFalse(Ref.isSquare(5), "no point has x = 0");
        assertEq(mulmod(OMEGA, mulmod(OMEGA, OMEGA, P), P), 1);
        assertEq(mulmod(LAMBDA, mulmod(LAMBDA, LAMBDA, Q), Q), 1);
        Ref.Point memory turned = Ref.mulBase(LAMBDA);
        assertEq(turned.x, mulmod(OMEGA, g.x, P));
        assertEq(turned.y, g.y);
    }

    function test_everySmallMultipleAndItsNegationTakeTheirShareAlone() public view {
        Ref.Point memory point = Ref.base();
        for (uint256 k = 1; k <= SMALL; ++k) {
            assertTrue(pallas.isOnCurve(point.x, point.y));
            assertTrue(pallas.isOnCurve(point.x, P - point.y));
            for (uint256 j = 1; j <= SMALL; ++j) {
                assertEq(pallas.isSpendAuthMul(j, point.x, point.y), j == k);
            }
            assertTrue(pallas.isSpendAuthMul(Q - k, point.x, P - point.y));
            assertFalse(pallas.isSpendAuthMul(Q - k, point.x, point.y));
            assertFalse(pallas.isSpendAuthMul(k, point.x, P - point.y));
            point = Ref.add(point, Ref.base());
        }
    }

    function testFuzz_aKeyTakesItsShareAndNoOther(uint256 seed, uint256 other, uint8 bit) public view {
        uint256 k = bound(seed, 1, Q - 1);
        Ref.Point memory key = Ref.mulBase(k);
        assertTrue(pallas.isOnCurve(key.x, key.y));
        uint256[13] memory candidates;
        unchecked {
            candidates = [
                other,
                k ^ (uint256(1) << (bit % 255)),
                k + 1,
                k - 1,
                Q - k,
                mulmod(k, LAMBDA, Q),
                mulmod(k, mulmod(LAMBDA, LAMBDA, Q), Q),
                k + Q,
                k + (uint256(1) << 255),
                k | (uint256(1) << 254),
                0,
                Q,
                type(uint256).max
            ];
        }
        assertTrue(pallas.isSpendAuthMul(k, key.x, key.y));
        for (uint256 i; i < candidates.length; ++i) {
            assertEq(pallas.isSpendAuthMul(candidates[i], key.x, key.y), candidates[i] == k);
        }
    }

    function testFuzz_theNegatedKeyTakesTheNegatedShare(uint256 seed) public view {
        uint256 k = bound(seed, 1, Q - 1);
        Ref.Point memory key = Ref.mulBase(k);
        Ref.Point memory negated = Ref.negate(key);
        assertEq(negated.x, key.x);
        assertTrue(pallas.isOnCurve(negated.x, negated.y));
        assertTrue(pallas.isSpendAuthMul(Q - k, negated.x, negated.y));
        assertEq(pallas.isSpendAuthMul(k, negated.x, negated.y), k == Q - k);
        assertEq(pallas.isSpendAuthMul(Q - k, key.x, key.y), k == Q - k);
    }

    function testFuzz_theOtherKeysOfOneYAreTheShareTurnedByLambda(uint256 seed) public view {
        uint256 k = bound(seed, 1, Q - 1);
        Ref.Point memory key = Ref.mulBase(k);
        uint256 omega = OMEGA;
        uint256 lambda = LAMBDA;
        for (uint256 turn = 1; turn < 3; ++turn) {
            uint256 x = mulmod(key.x, omega, P);
            uint256 share = mulmod(k, lambda, Q);
            assertTrue(pallas.isOnCurve(x, key.y));
            assertTrue(pallas.isSpendAuthMul(share, x, key.y));
            assertTrue(pallas.isSpendAuthMul(Q - share, x, P - key.y));
            assertFalse(pallas.isSpendAuthMul(k, x, key.y));
            assertFalse(pallas.isSpendAuthMul(share, key.x, key.y));
            omega = mulmod(omega, OMEGA, P);
            lambda = mulmod(lambda, LAMBDA, Q);
        }
    }

    function testFuzz_aShareOutsideOneToQMinusOneIsNoShare(uint256 seed, uint256 k) public view {
        Ref.Point memory key = Ref.mulBase(bound(seed, 1, Q - 1));
        k = bound(k, Q, type(uint256).max);
        assertFalse(pallas.isSpendAuthMul(k, key.x, key.y));
        assertFalse(pallas.isSpendAuthMul{gas: 30_000}(0, key.x, key.y));
        Ref.Point memory turned = Ref.mulBase(k % Q == 0 ? 1 : k % Q);
        assertFalse(pallas.isSpendAuthMul(k, turned.x, turned.y));
    }

    function testFuzz_aKeyIsACanonicalPointOfTheCurve(uint256 seed, uint256 noise, uint8 how) public view {
        uint256 k = bound(seed, 1, Q - 1);
        Ref.Point memory key = Ref.mulBase(k);
        uint256 x = key.x;
        uint256 y = key.y;
        how %= 12;
        unchecked {
            if (how == 0) x += P;
            else if (how == 1) y += P;
            else if (how == 2) (x, y) = (x + P, y + P);
            else if (how == 3) y = noise;
            else if (how == 4) x = noise;
            else if (how == 5) (x, y) = (noise % P, noise >> 128);
            else if (how == 6) (x, y) = (0, noise % P);
            else if (how == 7) (x, y) = ([0, P - 1, P, P + 1, type(uint256).max][noise % 5], y);
            else if (how == 8) (x, y) = (x, [0, P - 1, P, P + 1, type(uint256).max][noise % 5]);
            else if (how == 9) (x, y) = (0, 0);
            else if (how == 10) y = P - y;
            else x = mulmod(x, OMEGA, P);
        }
        bool canonical = x < P && y < P;
        bool onCurve = canonical && mulmod(y, y, P) == addmod(mulmod(mulmod(x, x, P), x, P), 5, P);
        assertEq(pallas.isOnCurve(x, y), onCurve);
        if (how < 3) assertFalse(onCurve, "a coordinate at or past p is no key");
        if (how >= 9) assertTrue(onCurve == (how != 9), "a negated or turned key is a key, (0, 0) is not");
        if (!canonical) {
            assertFalse(pallas.isSpendAuthMul(k, x, y));
            assertFalse(pallas.isSpendAuthMul(Q - k, x, y));
        }
    }

    function testFuzz_anXWithNoSquareRootHasNoPoint(uint256 x, uint256 y) public view {
        x = bound(x, 0, P - 1);
        while (Ref.isSquare(addmod(mulmod(mulmod(x, x, P), x, P), 5, P))) {
            x = addmod(x, 1, P);
        }
        assertFalse(pallas.isOnCurve(x, y));
        assertFalse(pallas.isOnCurve(x, y % P));
        assertFalse(pallas.isOnCurve(x, P - y % P));
    }
}
