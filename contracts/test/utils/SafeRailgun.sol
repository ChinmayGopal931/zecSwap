// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {IRailgun} from "../../src/ShieldVault.sol";

contract SafeRailgun is IRailgun {
    address public constant TREASURY = address(0x7ea5);

    bool public paused;

    function setPaused(bool paused_) external {
        paused = paused_;
    }

    function shield(ShieldRequest[] calldata requests) external {
        require(!paused, "paused");
        for (uint256 i; i < requests.length; ++i) {
            CommitmentPreimage calldata preimage = requests[i].preimage;
            require(preimage.value > 0, "Invalid Note Value");
            uint120 fee = uint120(uint256(preimage.value) * 25 / 10_000);
            pull(preimage.token.tokenAddress, address(this), preimage.value - fee);
            pull(preimage.token.tokenAddress, TREASURY, fee);
        }
    }

    function pull(address token, address to, uint256 value) internal {
        (bool ok, bytes memory ret) = token.call(
            abi.encodeWithSignature("transferFrom(address,address,uint256)", msg.sender, to, value)
        );
        require(ok && (ret.length == 0 || abi.decode(ret, (bool))), "safeTransferFrom");
    }
}
