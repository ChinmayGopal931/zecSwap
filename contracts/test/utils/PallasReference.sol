// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

library PallasReference {
    uint256 internal constant P = 0x40000000000000000000000000000000224698fc094cf91b992d30ed00000001;
    uint256 internal constant Q = 0x40000000000000000000000000000000224698fc0994a8dd8c46eb2100000001;
    uint256 internal constant GX = 0x375523b328f1d6063b8d187c3e5f445f0c7f0ce37b70a10c8d1a7284b875c963;
    uint256 internal constant GY = 0x1ad0357fdf1a66db7b10bcfcfed624fbdfc914fec005bdd84ce33e817b0c3bc9;

    struct Point {
        uint256 x;
        uint256 y;
        bool infinity;
    }

    function base() internal pure returns (Point memory) {
        return Point(GX, GY, false);
    }

    function identity() internal pure returns (Point memory) {
        return Point(0, 0, true);
    }

    function add(Point memory a, Point memory b) internal view returns (Point memory) {
        if (a.infinity) return b;
        if (b.infinity) return a;
        uint256 slope;
        if (a.x == b.x) {
            if (a.y != b.y || a.y == 0) return identity();
            slope = mulmod(mulmod(3, mulmod(a.x, a.x, P), P), inverse(addmod(a.y, a.y, P)), P);
        } else {
            slope = mulmod(addmod(b.y, P - a.y, P), inverse(addmod(b.x, P - a.x, P)), P);
        }
        uint256 x = addmod(mulmod(slope, slope, P), P - addmod(a.x, b.x, P), P);
        return Point(x, addmod(mulmod(slope, addmod(a.x, P - x, P), P), P - a.y, P), false);
    }

    function negate(Point memory a) internal pure returns (Point memory) {
        return a.infinity ? a : Point(a.x, a.y == 0 ? 0 : P - a.y, false);
    }

    function mul(uint256 k, Point memory point) internal view returns (Point memory sum) {
        sum = identity();
        Point memory addend = point;
        for (; k != 0; k >>= 1) {
            if (k & 1 == 1) sum = add(sum, addend);
            addend = add(addend, addend);
        }
    }

    function mulBase(uint256 k) internal view returns (Point memory) {
        return mul(k, base());
    }

    function onCurve(Point memory a) internal pure returns (bool) {
        return !a.infinity && a.x < P && a.y < P
            && mulmod(a.y, a.y, P) == addmod(mulmod(mulmod(a.x, a.x, P), a.x, P), 5, P);
    }

    function isSquare(uint256 a) internal view returns (bool) {
        return a % P == 0 || power(a, (P - 1) / 2) == 1;
    }

    function inverse(uint256 a) internal view returns (uint256) {
        return power(a, P - 2);
    }

    function power(uint256 b, uint256 e) internal view returns (uint256 result) {
        (bool ok, bytes memory out) = address(5).staticcall(abi.encode(32, 32, 32, b, e, P));
        require(ok, "modexp");
        result = abi.decode(out, (uint256));
    }
}
