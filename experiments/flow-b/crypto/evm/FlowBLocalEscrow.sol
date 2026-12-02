// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {TestToken} from "testtoken/TestToken.sol";

contract FlowBLocalEscrow {
    uint256 private constant BASE = 21888242871839275222246405745257275088696311157297823662689037894645226208583;
    uint256 private constant SCALAR = 21888242871839275222246405745257275088548364400416034343698204186575808495617;
    uint256 private constant HALF_N = 0x7fffffffffffffffffffffffffffffff5d576e7357a4501ddfe92f46681b20a0;

    enum State {
        Empty,
        Funded,
        Claimed,
        Refunded
    }

    TestToken public immutable token;
    address public immutable user;
    address public immutable maker;
    address public immutable checkpointPublisher;
    bool public immutable praxisMode;
    uint256 public immutable amount;
    uint256 public immutable expiry;
    uint256 public immutable receiverDigest;
    uint256 public immutable minZat;
    uint256 public immutable orderDomain;
    uint256[24] private vk;
    address public credential;
    uint256 public checkpoint;
    State public state;

    constructor(
        TestToken asset,
        address beneficiary,
        address publisher,
        bool usePraxis,
        uint256 value,
        uint256 deadline,
        uint256[3] memory order,
        uint256[24] memory verifyingKey
    ) {
        require((block.chainid == 31337 || block.chainid == 11155111) && deadline > block.timestamp && value != 0);
        require(beneficiary != address(0) && publisher != address(0));
        require(order[0] < SCALAR && order[1] < SCALAR && order[2] < SCALAR);
        token = asset;
        user = msg.sender;
        maker = beneficiary;
        checkpointPublisher = publisher;
        praxisMode = usePraxis;
        amount = value;
        expiry = deadline;
        receiverDigest = order[0];
        minZat = order[1];
        orderDomain = order[2];
        vk = verifyingKey;
    }

    function fund(address signingCredential) external {
        require(msg.sender == user && state == State.Empty && block.timestamp < expiry);
        require(praxisMode == (signingCredential != address(0)));
        state = State.Funded;
        credential = signingCredential;
        require(token.transferFrom(user, address(this), amount));
    }

    function publishCheckpoint(uint256 digest) external {
        require(!praxisMode && msg.sender == checkpointPublisher && state == State.Funded);
        require(checkpoint == 0 && digest != 0 && digest < SCALAR);
        checkpoint = digest;
    }

    function claimDigest() public view returns (bytes32) {
        return keccak256(abi.encode(block.chainid, address(this), maker, amount, expiry, orderDomain));
    }

    function claimWithSignature(uint8 v, bytes32 r, bytes32 s) external {
        require(praxisMode && (v == 27 || v == 28) && uint256(s) <= HALF_N);
        require(credential != address(0) && ecrecover(claimDigest(), v, r, s) == credential);
        payMaker();
    }

    function claimWithProof(uint256[8] calldata proof) external {
        require(!praxisMode && checkpoint != 0 && proof[1] < BASE);
        uint256[4] memory inputs = [receiverDigest, minZat, checkpoint, orderDomain];
        uint256 x = vk[14];
        uint256 y = vk[15];
        for (uint256 i; i < 4; ++i) {
            (bool mulOk, bytes memory product) =
                address(7).staticcall(abi.encode(vk[16 + 2 * i], vk[17 + 2 * i], inputs[i]));
            require(mulOk && product.length == 64);
            (uint256 px, uint256 py) = abi.decode(product, (uint256, uint256));
            (bool addOk, bytes memory sum) = address(6).staticcall(abi.encode(x, y, px, py));
            require(addOk && sum.length == 64);
            (x, y) = abi.decode(sum, (uint256, uint256));
        }
        uint256[24] memory pairs;
        pairs[0] = proof[0];
        pairs[1] = proof[1] == 0 ? 0 : BASE - proof[1];
        for (uint256 i; i < 4; ++i) {
            pairs[2 + i] = proof[2 + i];
        }
        for (uint256 i; i < 6; ++i) {
            pairs[6 + i] = vk[i];
        }
        pairs[12] = x;
        pairs[13] = y;
        pairs[18] = proof[6];
        pairs[19] = proof[7];
        for (uint256 i; i < 4; ++i) {
            pairs[14 + i] = vk[6 + i];
            pairs[20 + i] = vk[10 + i];
        }
        (bool ok, bytes memory result) = address(8).staticcall(abi.encode(pairs));
        require(ok && result.length == 32 && abi.decode(result, (uint256)) == 1);
        payMaker();
    }

    function payMaker() private {
        require(state == State.Funded && block.timestamp < expiry);
        state = State.Claimed;
        require(token.transfer(maker, amount));
    }

    function refund() external {
        require(state == State.Funded && block.timestamp >= expiry);
        state = State.Refunded;
        require(token.transfer(user, amount));
    }
}
