// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

interface ITransferHook {
    function onTransfer(address from, address to, uint256 value) external;
}

contract HostileToken {
    string public constant name = "Hostile USD";
    string public constant symbol = "hUSD";
    uint8 public constant decimals = 6;

    mapping(address => uint256) public balanceOf;
    mapping(address => mapping(address => uint256)) public allowance;
    mapping(address => bool) public isBlacklisted;
    bool public paused;
    bool public refusing;
    ITransferHook public hook;

    event Transfer(address indexed from, address indexed to, uint256 value);
    event Approval(address indexed owner, address indexed spender, uint256 value);

    function mint(address to, uint256 value) external {
        balanceOf[to] += value;
        emit Transfer(address(0), to, value);
    }

    function setPaused(bool paused_) external {
        paused = paused_;
    }

    function blacklist(address account, bool blacklisted) external {
        isBlacklisted[account] = blacklisted;
    }

    function setRefusing(bool refusing_) external {
        refusing = refusing_;
    }

    function setHook(ITransferHook hook_) external {
        hook = hook_;
    }

    function approve(address spender, uint256 value) external returns (bool) {
        require(!paused, "Pausable: paused");
        require(
            !isBlacklisted[msg.sender] && !isBlacklisted[spender], "Blacklistable: account is blacklisted"
        );
        allowance[msg.sender][spender] = value;
        emit Approval(msg.sender, spender, value);
        return true;
    }

    function transfer(address to, uint256 value) external returns (bool) {
        return _transfer(msg.sender, to, value);
    }

    function transferFrom(address from, address to, uint256 value) external returns (bool) {
        if (refusing) return false;
        require(value <= allowance[from][msg.sender], "ERC20: transfer amount exceeds allowance");
        allowance[from][msg.sender] -= value;
        return _transfer(from, to, value);
    }

    function _transfer(address from, address to, uint256 value) private returns (bool) {
        if (refusing) return false;
        require(!paused, "Pausable: paused");
        require(
            !isBlacklisted[msg.sender] && !isBlacklisted[from] && !isBlacklisted[to],
            "Blacklistable: account is blacklisted"
        );
        require(to != address(0), "ERC20: transfer to the zero address");
        require(value <= balanceOf[from], "ERC20: transfer amount exceeds balance");
        balanceOf[from] -= value;
        balanceOf[to] += value;
        emit Transfer(from, to, value);
        if (address(hook) != address(0)) hook.onTransfer(from, to, value);
        return true;
    }
}

contract Reenterer is ITransferHook {
    address internal target;
    bytes internal again;
    bool public reentered;

    function send(HostileToken token, address target_, bytes calldata data, bytes calldata again_)
        external
        returns (bool ok)
    {
        (target, again, reentered) = (target_, again_, false);
        if (address(token) != address(0)) token.setHook(this);
        (ok,) = target_.call(data);
        if (address(token) != address(0)) token.setHook(ITransferHook(address(0)));
        delete again;
    }

    function onTransfer(address, address, uint256) external {
        if (again.length == 0) return;
        bytes memory call = again;
        delete again;
        (reentered,) = target.call(call);
    }
}
