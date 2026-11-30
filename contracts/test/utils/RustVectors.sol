// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {Test} from "forge-std/Test.sol";

abstract contract RustVectors is Test {
    function rust(string[] memory args) internal returns (bytes memory) {
        string[] memory cmd = new string[](args.length + 1);
        cmd[0] = string.concat(vm.projectRoot(), "/../target/release/examples/evm_vectors");
        for (uint256 i; i < args.length; ++i) {
            cmd[i + 1] = args[i];
        }
        return vm.ffi(cmd);
    }

    function rustMul(uint256 k) internal returns (uint256 x, uint256 y) {
        string[] memory a = new string[](2);
        (a[0], a[1]) = ("mul", vm.toString(bytes32(k)));
        return abi.decode(rust(a), (uint256, uint256));
    }

    function rustOnCurve(uint256 x, uint256 y) internal returns (bool) {
        string[] memory a = new string[](3);
        (a[0], a[1], a[2]) = ("on-curve", vm.toString(bytes32(x)), vm.toString(bytes32(y)));
        return abi.decode(rust(a), (bool));
    }

    function rustSpendAuth(uint256 k, uint256 x, uint256 y) internal returns (bool) {
        string[] memory a = new string[](4);
        (a[0], a[1], a[2], a[3]) =
            ("spend-auth", vm.toString(bytes32(k)), vm.toString(bytes32(x)), vm.toString(bytes32(y)));
        return abi.decode(rust(a), (bool));
    }
}
