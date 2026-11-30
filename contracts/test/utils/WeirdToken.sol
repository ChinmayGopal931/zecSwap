// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

contract WeirdToken {
    enum Answer {
        True,
        Nothing,
        False,
        Short,
        NotABool,
        Long
    }

    mapping(address => uint256) public balanceOf;
    mapping(address => mapping(address => uint256)) public allowance;
    mapping(address => bool) public isBlacklisted;
    bool public paused;
    bool public revertsOnZero;
    bool public approvesFromZeroOnly;
    uint256 public feeBps;
    Answer public answer;
    address public hook;
    bytes internal again;
    bool public reentered;
    bytes public reentryResult;

    function mint(address to, uint256 value) external {
        balanceOf[to] += value;
    }

    function set(
        Answer answer_,
        bool paused_,
        bool revertsOnZero_,
        bool approvesFromZeroOnly_,
        uint256 feeBps_
    ) external {
        (answer, paused, revertsOnZero, approvesFromZeroOnly, feeBps) =
            (answer_, paused_, revertsOnZero_, approvesFromZeroOnly_, feeBps_);
    }

    function blacklist(address account, bool blacklisted) external {
        isBlacklisted[account] = blacklisted;
    }

    function arm(address target, bytes calldata call) external {
        (hook, again, reentered) = (target, call, false);
        delete reentryResult;
    }

    function approve(address spender, uint256 value) external returns (bool) {
        require(!paused, "paused");
        require(!isBlacklisted[msg.sender] && !isBlacklisted[spender], "blacklisted");
        require(
            !approvesFromZeroOnly || value == 0 || allowance[msg.sender][spender] == 0, "approve from zero"
        );
        allowance[msg.sender][spender] = value;
        _answer(true);
    }

    function transfer(address to, uint256 value) external returns (bool) {
        _move(msg.sender, to, value);
        _answer(true);
    }

    function transferFrom(address from, address to, uint256 value) external returns (bool) {
        require(value <= allowance[from][msg.sender], "allowance");
        allowance[from][msg.sender] -= value;
        _move(from, to, value);
        _answer(true);
    }

    function _move(address from, address to, uint256 value) private {
        require(!paused, "paused");
        require(!isBlacklisted[msg.sender] && !isBlacklisted[from] && !isBlacklisted[to], "blacklisted");
        require(!revertsOnZero || value > 0, "zero");
        require(value <= balanceOf[from], "balance");
        uint256 fee = value * feeBps / 10_000;
        balanceOf[from] -= value;
        balanceOf[to] += value - fee;
        if (again.length != 0) {
            bytes memory call = again;
            delete again;
            bool ok;
            (ok, reentryResult) = hook.call(call);
            reentered = ok;
        }
    }

    function _answer(bool ok) private view {
        Answer a = answer;
        assembly ("memory-safe") {
            let out := mload(0x40)
            switch a
            case 0 {
                mstore(out, ok)
                return(out, 32)
            }
            case 1 { return(out, 0) }
            case 2 {
                mstore(out, 0)
                return(out, 32)
            }
            case 3 {
                mstore8(out, 1)
                return(out, 1)
            }
            case 4 {
                mstore(out, 2)
                return(out, 32)
            }
            default {
                mstore(out, ok)
                mstore(add(out, 32), 0xdead)
                return(out, 64)
            }
        }
    }
}
