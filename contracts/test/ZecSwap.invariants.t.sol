// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {Test} from "forge-std/Test.sol";

import {IRailgun} from "../src/ShieldVault.sol";
import {ZecSwap} from "../src/ZecSwap.sol";
import {HostileToken, Reenterer} from "./utils/HostileToken.sol";
import {MockRailgun} from "./utils/MockRailgun.sol";
import {SpendAuthVectors} from "./utils/SpendAuthVectors.sol";
import {TestToken} from "./utils/TestToken.sol";

contract SwapHandler is Test {
    struct Record {
        bytes32 id;
        bool forward;
        ZecSwap.Terms terms;
        uint256 claimShare;
        uint256 refundShare;
        uint256 signer;
        bytes32 note;
        ZecSwap.Stage stage;
        bool paidOut;
        uint64 rescues;
        bytes held;
        address heldTo;
        uint128 heldFee;
        bool stale;
    }

    struct Sending {
        address relayer;
        address caller;
        address to;
        uint128 fee;
        bytes signature;
        uint256 nested;
        bool again;
        bool allowed;
        bool nestedAllowed;
    }

    enum Want {
        Readyable,
        Claimable,
        Refundable,
        Owing,
        Credited,
        Payable,
        Signable,
        Held,
        Exposed,
        Stale,
        PaidOut
    }

    uint256 internal constant MAX_LIVE = 4;
    uint256 internal constant MAX_SWAPS = 12;
    uint256 internal constant MIN_WINDOW = 1 hours;
    uint256 internal constant LATE_WINDOW = 24 hours;
    uint256 internal constant MAX_AMOUNT = 1e12;
    uint256 internal constant NONE = type(uint256).max;
    uint256 internal constant SECP256K1_N = 0xfffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141;
    uint256 public constant ACCOUNTS = 5;
    bytes32 internal constant DOMAIN_TYPEHASH =
        keccak256("EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)");
    bytes32 internal constant OPEN_REVERSE_TYPEHASH = keccak256(
        "OpenReverse(address maker,address user,address token,uint128 amount,bytes32 makerKey,bytes32 userKey,uint64 t0,uint64 t1,bytes32 refundNote,uint64 deadline)"
    );
    bytes32 internal constant READY_TYPEHASH = keccak256("Ready(bytes32 id,uint64 deadline)");
    bytes32 internal constant PAYOUT_TYPEHASH = keccak256("Payout(bytes32 id,address relayer,uint128 fee)");
    bytes32 internal constant PAYOUT_TO_TYPEHASH =
        keccak256("PayoutTo(bytes32 id,address to,address relayer,uint128 fee)");
    bytes32 internal constant REFUND_PAYOUT_TYPEHASH =
        keccak256("RefundPayout(bytes32 id,address relayer,uint128 fee)");
    bytes32 internal constant RESCUE_TYPEHASH =
        keccak256("Rescue(bytes32 id,bytes32 note,address relayer,uint128 fee,uint64 nonce,uint64 deadline)");

    ZecSwap public immutable swaps;
    ZecSwap public immutable twin;
    MockRailgun public immutable railgun;
    HostileToken public immutable hostile;
    Reenterer public immutable reenterer;
    address public immutable user;
    address public immutable relayer = makeAddr("relayer");
    address public immutable adapt = makeAddr("relay-adapt");
    address public immutable recipient = makeAddr("recipient");
    address public immutable auth;
    address public immutable escrower;
    address public immutable stranger;
    uint256 internal immutable escrowerKey;
    uint256 internal immutable strangerKey;

    TestToken[2] public tokens;
    address[2] public makers;
    SpendAuthVectors.Vector[] internal keys;
    uint256 internal nextKey;
    Record[] internal records;
    mapping(bytes32 id => ZecSwap.Stage) internal settledAs;
    mapping(address account => uint256) internal keyOf;

    mapping(address account => mapping(address token => uint256)) public credited;
    mapping(address token => uint256) public escrowed;
    mapping(address token => uint256) public owedToRailgun;
    mapping(address token => uint256) public owedPlain;
    mapping(address token => uint256) public strandedIn;
    mapping(address token => uint256) public stranded;
    mapping(address token => uint256) public minted;

    bool public settlementChanged;
    bool public stepDeparted;
    bool public inventoryDeparted;
    bool public revealInWindowFailed;
    bool public revealOutsideWindowSucceeded;
    bool public payoutMissedWhatWasSigned;
    bool public payoutRefused;
    bool public payoutReentered;
    bool public payoutOutlivedItsCredit;
    bool public owedStuck;

    constructor(ZecSwap swaps_, MockRailgun railgun_, SpendAuthVectors.Vector[] memory keys_) {
        swaps = swaps_;
        twin = new ZecSwap(MIN_WINDOW, LATE_WINDOW, railgun_);
        railgun = railgun_;
        hostile = new HostileToken();
        reenterer = new Reenterer();
        (uint256 userKey, uint256 authKey) = (0, 0);
        (user, userKey) = makeAddrAndKey("user");
        (auth, authKey) = makeAddrAndKey("auth");
        (escrower, escrowerKey) = makeAddrAndKey("escrower");
        (stranger, strangerKey) = makeAddrAndKey("stranger");
        vm.etch(user, address(reenterer).code);
        (keyOf[user], keyOf[auth], keyOf[escrower]) = (userKey, authKey, escrowerKey);
        for (uint256 i; i < keys_.length; ++i) {
            keys.push(keys_[i]);
        }
        tokens = [new TestToken(), TestToken(address(hostile))];
        for (uint256 k; k < 2; ++k) {
            (address maker, uint256 key) = makeAddrAndKey(string.concat("maker", vm.toString(k)));
            (makers[k], keyOf[maker]) = (maker, key);
        }
        for (uint256 a; a < ACCOUNTS; ++a) {
            for (uint256 k; k < 2; ++k) {
                vm.prank(accountAt(a));
                tokens[k].approve(address(swaps), type(uint256).max);
                if (a < 2 && !fundInventory(makers[a], tokens[k], 5 * MAX_AMOUNT)) inventoryDeparted = true;
            }
        }
    }

    function deposit(uint8 who, uint8 tokenSeed, uint64 amount) external {
        TestToken token = tokens[tokenSeed % 2];
        address account = accountAt(who);
        uint256 least = 1;
        if (who % 2 == 1 && records.length != 0) {
            Record storage r = heldAt(amount);
            if (wanted(r, Want.Held)) {
                (account, token, least) = (r.terms.user, TestToken(r.terms.token), r.terms.amount);
            }
        }
        bool allowed = moves(token, account, address(swaps));
        if (fundInventory(account, token, bound(amount, least, least + 2 * MAX_AMOUNT)) != allowed) {
            inventoryDeparted = true;
        }
    }

    function withdraw(uint8 who, uint8 tokenSeed, uint256 amount, bool tooMuch) external {
        address account = accountAt(who);
        TestToken token = tokens[tokenSeed % 2];
        uint256 has = credited[account][address(token)];
        amount = tooMuch
            ? has + bound(amount, 1, MAX_AMOUNT)
            : bound(amount, 0, has < 2 * MAX_AMOUNT ? has : 2 * MAX_AMOUNT);
        take(account, token, amount, !tooMuch);
    }

    function withdrawAll(uint256 i) external {
        if (records.length == 0) return;
        Record storage r = pickFor(i, Want.Exposed);
        if (!wanted(r, Want.Held)) return;
        take(r.terms.user, TestToken(r.terms.token), credited[r.terms.user][r.terms.token], true);
    }

    function openForward(
        uint8 makerSeed,
        uint8 tokenSeed,
        uint128 amount,
        uint32 t0Delay,
        uint32 window,
        uint8 route
    ) external {
        if (full()) return;
        SpendAuthVectors.Vector memory e = keys[nextKey];
        SpendAuthVectors.Vector memory z = keys[nextKey + 1];
        (uint64 t0, uint64 t1, bool timely) = deadlines(t0Delay, window);
        ZecSwap.Terms memory t = ZecSwap.Terms(
            makers[makerSeed % 2],
            address(tokens[tokenSeed % 2]),
            sizeOf(amount, route),
            [e.x, e.y],
            [z.x, z.y],
            userOf(makerSeed, route),
            t0,
            t1,
            route % 2 == 0 ? commitment(z.k) : bytes32(0)
        );
        if (t.amount > MAX_AMOUNT) fundInventory(t.maker, TestToken(t.token), t.amount);
        timely = timely && t.amount <= credited[t.maker][t.token]
            && (t.payoutNote == 0 || t.amount <= type(uint120).max);
        vm.prank(t.maker);
        try swaps.open(t.token, t.amount, t.makerKey, t.userKey, t.user, t.t0, t.t1, t.payoutNote) returns (
            bytes32 id
        ) {
            if (!timely) stepDeparted = true;
            credited[t.maker][t.token] = less(credited[t.maker][t.token], t.amount);
            record(id, true, t, z.k, e.k, keyOf[t.user], t.payoutNote);
        } catch {
            if (timely) stepDeparted = true;
        }
    }

    function openReverse(
        uint8 makerSeed,
        uint8 tokenSeed,
        uint128 amount,
        uint32 t0Delay,
        uint32 window,
        bool honest
    ) external {
        if (full()) return;
        SpendAuthVectors.Vector memory m = keys[nextKey];
        SpendAuthVectors.Vector memory u = keys[nextKey + 1];
        (uint64 t0, uint64 t1, bool timely) = deadlines(t0Delay, window);
        ZecSwap.ReverseOpen memory o = ZecSwap.ReverseOpen(
            makers[makerSeed % 2],
            escrower,
            address(tokens[tokenSeed % 2]),
            uint128(bound(amount, 1, MAX_AMOUNT)),
            [m.x, m.y],
            [u.x, u.y],
            t0,
            t1,
            commitment(u.k),
            uint64(block.timestamp + 10 minutes)
        );
        bool allowed = honest && timely && moves(TestToken(o.token), adapt, address(swaps));
        if (fundReverse(o, sign(honest ? escrowerKey : strangerKey, openReverseHash(o))) != allowed) {
            stepDeparted = true;
        }
    }

    function ready(uint256 i, uint8 how) external {
        if (records.length == 0) return;
        Record storage r = pickHalfFor(i, Want.Readyable);
        how = fault(how, 4);
        bool allowed =
            r.stage == ZecSwap.Stage.Open && block.timestamp < r.terms.t0 && (r.forward ? how == 0 : how < 2);
        bool ok;
        if (how >= 3 || (r.forward ? how == 1 : how == 0)) {
            uint64 deadline = uint64(how == 3 ? block.timestamp - 1 : block.timestamp + 5 minutes);
            bytes memory sig = sign(
                how == 4 ? strangerKey : keyOf[r.terms.maker],
                keccak256(abi.encode(READY_TYPEHASH, r.id, deadline))
            );
            try swaps.readyWithSig(r.id, r.terms, deadline, sig) {
                ok = true;
            } catch {}
        } else {
            vm.prank(how == 2 ? stranger : r.terms.maker);
            try swaps.ready(r.id, r.terms) {
                ok = true;
            } catch {}
        }
        if (ok != allowed) stepDeparted = true;
        if (ok) r.stage = ZecSwap.Stage.Ready;
        observe(r);
    }

    function claim(uint256 i, bool honest) external {
        if (records.length == 0) return;
        Record storage r = pickHalfFor(i, Want.Claimable);
        bool inWindow = claimable(r);
        try swaps.claim(r.id, r.terms, honest ? r.claimShare : r.refundShare) {
            if (!inWindow || !honest) revealOutsideWindowSucceeded = true;
            settle(r, ZecSwap.Stage.Claimed);
        } catch {
            if (inWindow && honest) revealInWindowFailed = true;
        }
        observe(r);
    }

    function refund(uint256 i, bool honest) external {
        if (records.length == 0) return;
        Record storage r = pickHalfFor(i, Want.Refundable);
        bool inWindow = refundable(r);
        try swaps.refund(r.id, r.terms, honest ? r.refundShare : r.claimShare) {
            if (!inWindow || !honest) revealOutsideWindowSucceeded = true;
            settle(r, ZecSwap.Stage.Refunded);
        } catch {
            if (inWindow && honest) revealInWindowFailed = true;
        }
        observe(r);
    }

    function payout(uint256 i, uint8 how, uint128 fee) external {
        if (records.length == 0) return;
        Record storage r = pickFor(i, Want.Owing);
        how = fault(how, 4);
        TestToken token = TestToken(r.terms.token);
        address vault = swaps.vaultOf(r.id);
        uint256 value = token.balanceOf(vault) + r.terms.amount;
        fee = uint128(bound(fee, 0, value - 1));
        bool allowed = how == 0 && wanted(r, Want.Owing) && value - fee <= type(uint120).max
            && moves(token, address(swaps), vault) && shields(token, vault, fee);
        uint256 shields_ = railgun.count();
        uint256 fees = token.balanceOf(relayer);
        if (sendPayout(r, how, fee)) {
            r.paidOut = true;
            owedToRailgun[address(token)] = less(owedToRailgun[address(token)], r.terms.amount);
            if (
                !allowed || !shieldedFrom(vault, shields_, noteSeed(r), value - fee)
                    || token.balanceOf(relayer) != fees + fee
            ) payoutMissedWhatWasSigned = true;
        } else if (allowed) {
            payoutRefused = true;
        }
        observe(r);
    }

    function authorize(uint256 i, uint8 whereTo, uint128 fee) external {
        if (records.length == 0) return;
        Record storage r = pickFor(i, Want.Signable);
        if (!wanted(r, Want.Signable)) return;
        r.heldFee = uint128(bound(fee, 0, r.terms.amount - 1));
        r.heldTo = destination(r, whereTo, relayer);
        r.held = sign(keyOf[r.terms.user], payoutToHash(r.id, r.heldTo, relayer, r.heldFee));
        r.stale = false;
    }

    function payoutTo(uint256 i, bool held, uint8 path, uint128 fee) external {
        if (records.length == 0) return;
        uint256 at = indexFor(i / 4, held ? Want.Stale : i % 4 == 0 ? Want.Owing : Want.Credited);
        if (held && !wanted(records[at], Want.Stale)) at = indexFor(i / 4, Want.Held);
        Record storage r = records[at];
        if (held && r.held.length != 0) sendHeld(r);
        else land(r, sending(r, at, 0, path, fee));
        observe(r);
    }

    function payoutToWrongly(uint256 i, uint8 fault_, uint8 path, uint128 fee) external {
        if (records.length == 0) return;
        uint256 at = indexFor(i / 4, i % 4 == 0 ? Want.Owing : Want.Payable);
        for (uint256 k; k < 3; ++k) {
            land(records[at], sending(records[at], at, 1 + (fault_ + 5 * k) % 14, path, fee));
        }
        observe(records[at]);
    }

    function returnToVault(uint256 i, uint64 amount) external {
        if (records.length == 0) return;
        Record storage r = pickFor(i, Want.PaidOut);
        if (r.note == 0) return;
        amount = uint64(bound(amount, 1, MAX_AMOUNT));
        TestToken(r.terms.token).mint(swaps.vaultOf(r.id), amount);
        minted[r.terms.token] += amount;
    }

    function rescue(uint256 i, uint8 how, uint128 fee) external {
        if (records.length == 0) return;
        Record storage r = pickFor(i, Want.PaidOut);
        how = fault(how, 3);
        TestToken token = TestToken(r.terms.token);
        address vault = swaps.vaultOf(r.id);
        uint256 value = token.balanceOf(vault);
        fee = value == 0 ? 0 : uint128(bound(fee, 0, value - 1));
        uint256 seed = uint256(keccak256(abi.encode(r.id, r.rescues)));
        bool allowed = how == 0 && r.paidOut && r.note != 0 && value > 0 && shields(token, vault, fee);
        uint256 shields_ = railgun.count();
        uint256 fees = token.balanceOf(relayer);
        if (sendRescue(r, how, seed, fee)) {
            ++r.rescues;
            if (
                !allowed || !shieldedFrom(vault, shields_, seed, value - fee)
                    || token.balanceOf(relayer) != fees + fee
            ) payoutMissedWhatWasSigned = true;
        } else if (allowed) {
            payoutRefused = true;
        }
        observe(r);
    }

    function pause(uint8 what, uint8 odds) external {
        bool on = odds % 8 == 0;
        what %= 3;
        if (what == 2) railgun.setPaused(on);
        else tokens[what].setPaused(on);
    }

    function misbehave(uint8 what, uint8 odds) external {
        bool on = odds % 16 == 0;
        what %= 4;
        if (what == 3) hostile.setRefusing(on);
        else hostile.blacklist([recipient, relayer, address(swaps)][what], on);
    }

    function warp(uint32 by) external {
        vm.warp(block.timestamp + bound(by, 1, by % 8 == 0 ? 30 hours : 90 minutes));
    }

    function warpToEdge(uint256 i, uint8 offset) external {
        if (records.length == 0) return;
        ZecSwap.Terms storage t = pick(i).terms;
        uint256[3] memory edges = [uint256(t.t0), t.t1, t.t1 + LATE_WINDOW];
        for (uint256 k; k < 3; ++k) {
            uint256 at = edges[k] - 1 + offset % 3;
            if (at > block.timestamp) {
                vm.warp(at);
                return;
            }
        }
    }

    function settleAll() external {
        tokens[0].setPaused(false);
        hostile.setPaused(false);
        hostile.setRefusing(false);
        for (uint256 k; k < 3; ++k) {
            hostile.blacklist([recipient, relayer, address(swaps)][k], false);
        }
        railgun.setPaused(false);
        for (uint256 k; k < records.length; ++k) {
            Record storage r = records[k];
            if (wanted(r, Want.Owing)) {
                uint256 value = TestToken(r.terms.token).balanceOf(swaps.vaultOf(r.id)) + r.terms.amount;
                if (!sendPayout(r, 0, value > type(uint120).max ? uint128(value - type(uint120).max) : 0)) {
                    owedStuck = true;
                    continue;
                }
                r.paidOut = true;
                owedToRailgun[r.terms.token] = less(owedToRailgun[r.terms.token], r.terms.amount);
            } else if (wanted(r, Want.Credited)) {
                Sending memory s;
                (s.relayer, s.caller, s.to, s.nested, s.allowed) = (relayer, relayer, recipient, NONE, true);
                s.signature = sign(keyOf[r.terms.user], payoutToHash(r.id, recipient, relayer, 0));
                if (!land(r, s)) owedStuck = true;
            }
        }
        for (uint256 k; k < records.length; ++k) {
            Record storage r = records[k];
            if (!r.paidOut || r.note == 0 || TestToken(r.terms.token).balanceOf(swaps.vaultOf(r.id)) == 0) {
                continue;
            }
            if (sendRescue(r, 0, uint256(keccak256(abi.encode(r.id, r.rescues))), 0)) ++r.rescues;
            else owedStuck = true;
        }
        for (uint256 a; a < ACCOUNTS; ++a) {
            for (uint256 k; k < 2; ++k) {
                address account = accountAt(a);
                address token = address(tokens[k]);
                vm.prank(account);
                try swaps.withdraw(token, credited[account][token], recipient) {
                    credited[account][token] = 0;
                } catch {
                    owedStuck = true;
                }
            }
        }
    }

    function claimable(Record storage r) internal view returns (bool) {
        if (!live(r.stage)) return false;
        if (!r.forward) return r.stage == ZecSwap.Stage.Ready && block.timestamp < r.terms.t1;
        if (block.timestamp >= r.terms.t1) return block.timestamp >= r.terms.t1 + LATE_WINDOW;
        return r.stage == ZecSwap.Stage.Ready || block.timestamp >= r.terms.t0;
    }

    function refundable(Record storage r) internal view returns (bool) {
        if (!live(r.stage)) return false;
        if (!r.forward) return r.stage == ZecSwap.Stage.Open || block.timestamp >= r.terms.t1;
        if (block.timestamp >= r.terms.t1) return block.timestamp < r.terms.t1 + LATE_WINDOW;
        return r.stage == ZecSwap.Stage.Open && block.timestamp < r.terms.t0;
    }

    function count() external view returns (uint256) {
        return records.length;
    }

    function recordAt(uint256 i) external view returns (Record memory) {
        return records[i];
    }

    function claimableAt(uint256 i) external view returns (bool) {
        return claimable(records[i]);
    }

    function refundableAt(uint256 i) external view returns (bool) {
        return refundable(records[i]);
    }

    function accountAt(uint256 i) public view returns (address) {
        i %= ACCOUNTS;
        if (i < 2) return makers[i];
        return i == 2 ? user : i == 3 ? auth : escrower;
    }

    function vaultsHold(address token) external view returns (uint256 held) {
        for (uint256 i; i < records.length; ++i) {
            held += TestToken(token).balanceOf(swaps.vaultOf(records[i].id));
        }
    }

    function outsideHolds(TestToken token) external view returns (uint256 held) {
        uint256[] memory each = balances(token);
        for (uint256 k; k < each.length - 1; ++k) {
            held += each[k];
        }
        held += token.balanceOf(address(railgun)) + token.balanceOf(railgun.treasury())
            + token.balanceOf(adapt) + token.balanceOf(address(swaps.VAULT_LOGIC()));
    }

    function userOf(uint8 makerSeed, uint8 route) internal view returns (address) {
        uint8 who = (route >> 1) % 4;
        return who < 2 ? user : who == 2 ? makers[1 - makerSeed % 2] : auth;
    }

    function sizeOf(uint128 amount, uint8 route) internal pure returns (uint128) {
        uint8 size = route >> 3;
        if (size == 30) return uint128(type(uint120).max) + uint128(amount % 3) - 1;
        if (size == 31) return type(uint128).max - uint128(amount % 1024);
        return uint128(bound(amount, 1, MAX_AMOUNT));
    }

    function take(address account, TestToken token, uint256 amount, bool covered) internal {
        bool allowed = covered && moves(token, address(swaps), recipient);
        uint256 has = credited[account][address(token)];
        uint256 received = token.balanceOf(recipient);
        bool ok;
        vm.prank(account);
        try swaps.withdraw(address(token), amount, recipient) {
            ok = true;
            credited[account][address(token)] = less(has, amount);
        } catch {}
        if (ok != allowed || (ok && token.balanceOf(recipient) != received + amount)) {
            inventoryDeparted = true;
        }
    }

    function fundInventory(address maker, TestToken token, uint256 amount) internal returns (bool ok) {
        token.mint(maker, amount);
        minted[address(token)] += amount;
        vm.prank(maker);
        try swaps.deposit(address(token), amount) {
            ok = true;
            credited[maker][address(token)] += amount;
        } catch {}
    }

    function fundReverse(ZecSwap.ReverseOpen memory o, bytes memory sig) internal returns (bool ok) {
        TestToken(o.token).mint(adapt, o.amount);
        minted[o.token] += o.amount;
        vm.prank(adapt);
        try TestToken(o.token).approve(address(swaps), o.amount) {} catch {}
        vm.prank(adapt);
        try swaps.openReverse(o, sig) returns (bytes32 id) {
            ok = true;
            ZecSwap.Terms memory t =
                ZecSwap.Terms(escrower, o.token, o.amount, o.userKey, o.makerKey, o.maker, o.t0, o.t1, 0);
            record(id, false, t, keys[nextKey].k, keys[nextKey + 1].k, escrowerKey, o.refundNote);
        } catch {}
    }

    function record(
        bytes32 id,
        bool forward,
        ZecSwap.Terms memory t,
        uint256 claimShare,
        uint256 refundShare,
        uint256 signer,
        bytes32 note
    ) internal {
        nextKey += 2;
        escrowed[t.token] += t.amount;
        Record storage r = records.push();
        r.id = id;
        r.forward = forward;
        r.terms = t;
        r.claimShare = claimShare;
        r.refundShare = refundShare;
        r.signer = signer;
        r.note = note;
        r.stage = ZecSwap.Stage.Open;
    }

    function settle(Record storage r, ZecSwap.Stage stage) internal {
        r.stage = stage;
        address token = r.terms.token;
        uint256 amount = r.terms.amount;
        escrowed[token] = less(escrowed[token], amount);
        bool claimed = stage == ZecSwap.Stage.Claimed;
        if (r.forward ? claimed && r.note != 0 : !claimed) owedToRailgun[token] += amount;
        else if (r.forward && claimed) owedPlain[token] += amount;
        else credited[claimed ? r.terms.user : r.terms.maker][token] += amount;
    }

    function spend(address account, address token) internal {
        uint256 left = credited[account][token];
        for (uint256 k; k < records.length; ++k) {
            Record storage r = records[k];
            if (
                r.held.length != 0 && r.terms.user == account && r.terms.token == token
                    && wanted(r, Want.Credited) && left < r.terms.amount
            ) r.stale = true;
        }
    }

    function sending(Record storage r, uint256 at, uint256 fault_, uint8 path, uint128 fee)
        internal
        view
        returns (Sending memory s)
    {
        uint128 amount = r.terms.amount;
        s.fee = fault_ == 3
            ? amount
            : fault_ == 4 && amount < type(uint128).max
                ? amount + 1
                : fault_ == 4 ? amount : uint128(bound(fee, 0, amount - 1));
        s.relayer = relayerFor(r, path);
        s.caller = fault_ != 7 ? s.relayer : s.relayer == relayer ? address(reenterer) : relayer;
        s.to = fault_ == 5
            ? address(0)
            : fault_ == 6 || fault_ > 11 ? deadEnd(r, fault_) : destination(r, path >> 2, s.relayer);
        bytes32 id = fault_ != 8 ? r.id : records.length > 1 ? records[(at + 1) % records.length].id : ~r.id;
        bytes32 message = fault_ == 10
            ? keccak256(abi.encode(PAYOUT_TYPEHASH, id, s.relayer, s.fee))
            : payoutToHash(id, fault_ == 2 ? elsewhere(s.to) : s.to, s.relayer, s.fee);
        uint256 key = fault_ == 1 ? strangerKey : keyOf[r.terms.user];
        s.signature = fault_ == 9
            ? signUnder(
                path % 2 == 0 ? address(twin) : address(swaps), block.chainid + path % 2, key, message, false
            )
            : signUnder(address(swaps), block.chainid, key, message, fault_ == 11);
        s.again = path % 4 >= 2;
        s.nested = path % 4 == 3 && s.relayer != user ? nestedFor(r, at) : NONE;
        TestToken token = TestToken(r.terms.token);
        bool unsigned = s.caller == r.terms.user && (fault_ < 3 || (fault_ > 7 && fault_ < 12));
        s.allowed = (fault_ == 0 || unsigned) && wanted(r, Want.Credited)
            && moves(token, address(swaps), s.to) && (s.fee == 0 || moves(token, address(swaps), s.caller));
        if (s.nested != NONE) {
            Record storage o = records[s.nested];
            s.nestedAllowed = s.allowed && o.terms.amount > 0 && moves(token, address(swaps), recipient);
        }
    }

    function sendHeld(Record storage r) internal {
        Sending memory s;
        (s.relayer, s.caller, s.to, s.fee, s.signature, s.nested) =
            (relayer, relayer, r.heldTo, r.heldFee, r.held, NONE);
        TestToken token = TestToken(r.terms.token);
        s.allowed = wanted(r, Want.Credited) && moves(token, address(swaps), s.to)
            && (s.fee == 0 || moves(token, address(swaps), relayer));
        bool stale = r.stale;
        if (land(r, s) && stale) payoutOutlivedItsCredit = true;
    }

    function land(Record storage r, Sending memory s) internal returns (bool ok) {
        TestToken token = TestToken(r.terms.token);
        uint256[] memory expected = balances(token);
        bytes memory data = abi.encodeCall(ZecSwap.payoutTo, (r.id, r.terms, s.to, s.fee, s.signature));
        bool relays = s.caller == address(reenterer) || s.caller == user;
        if (relays) {
            ok = Reenterer(s.caller).send(
                address(token) == address(hostile) ? hostile : HostileToken(address(0)),
                address(swaps),
                data,
                reentry(r, s, data)
            );
        } else {
            vm.prank(s.caller);
            (ok,) = address(swaps).call(data);
        }
        if (!ok) {
            if (s.allowed) payoutRefused = true;
            return false;
        }
        pay(expected, s.to, r.terms.amount - s.fee);
        pay(expected, s.caller, s.fee);
        book(r, s.to, s.fee);
        if (relays && Reenterer(s.caller).reentered()) {
            if (s.nested == NONE) {
                payoutReentered = true;
            } else {
                Record storage o = records[s.nested];
                if (!s.nestedAllowed) payoutMissedWhatWasSigned = true;
                pay(expected, recipient, o.terms.amount);
                book(o, recipient, 0);
            }
        }
        if (!strands(r, s.to) && (!s.allowed || !holds(token, expected))) {
            payoutMissedWhatWasSigned = true;
        }
    }

    function reentry(Record storage r, Sending memory s, bytes memory data)
        internal
        view
        returns (bytes memory)
    {
        if (!s.again) return "";
        if (s.relayer == user) return "";
        return s.nested == NONE ? data : nestedPayout(s.nested);
    }

    function relayerFor(Record storage r, uint8 path) internal view returns (address) {
        return path % 4 < 2 ? relayer : r.terms.user == user ? user : address(reenterer);
    }

    function deadEnd(Record storage r, uint256 fault_) internal view returns (address) {
        if (fault_ == 12) return swaps.vaultOf(r.id);
        if (fault_ == 13) return address(swaps.VAULT_LOGIC());
        return fault_ == 14 ? address(railgun) : address(swaps);
    }

    function book(Record storage r, address to, uint128 fee) internal {
        r.paidOut = true;
        owedPlain[r.terms.token] = less(owedPlain[r.terms.token], r.terms.amount);
        if (to == address(swaps)) strandedIn[r.terms.token] += r.terms.amount - fee;
        if (strands(r, to)) stranded[r.terms.token] += r.terms.amount - fee;
    }

    function strands(Record storage r, address to) internal view returns (bool) {
        for (uint256 k = 12; k < 16; ++k) {
            if (to == deadEnd(r, k)) return true;
        }
        return false;
    }

    function nestedFor(Record storage r, uint256 at) internal view returns (uint256) {
        for (uint256 k = 1; k < records.length; ++k) {
            uint256 j = (at + k) % records.length;
            Record storage o = records[j];
            if (o.terms.user == r.terms.user && o.terms.token == r.terms.token && wanted(o, Want.Credited)) {
                return j;
            }
        }
        return NONE;
    }

    function nestedPayout(uint256 j) internal view returns (bytes memory) {
        Record storage o = records[j];
        bytes memory sig = sign(keyOf[o.terms.user], payoutToHash(o.id, recipient, address(reenterer), 0));
        return abi.encodeCall(ZecSwap.payoutTo, (o.id, o.terms, recipient, uint128(0), sig));
    }

    function payoutToHash(bytes32 id, address to, address via, uint128 fee) internal pure returns (bytes32) {
        return keccak256(abi.encode(PAYOUT_TO_TYPEHASH, id, to, via, fee));
    }

    function destination(Record storage r, uint8 choice, address sender) internal view returns (address) {
        choice %= 4;
        return choice == 0 ? recipient : choice == 1 ? sender : choice == 2 ? r.terms.maker : r.terms.user;
    }

    function elsewhere(address to) internal view returns (address) {
        return to == recipient ? relayer : recipient;
    }

    function moves(TestToken token, address from, address to) internal view returns (bool) {
        if (token.paused()) return false;
        if (address(token) != address(hostile)) return true;
        return !hostile.refusing() && !hostile.isBlacklisted(from) && !hostile.isBlacklisted(to);
    }

    function shields(TestToken token, address vault, uint256 fee) internal view returns (bool) {
        return (fee == 0 || moves(token, vault, relayer)) && moves(token, vault, address(railgun))
            && !railgun.paused();
    }

    function watched() internal view returns (address[11] memory) {
        return [
            recipient,
            relayer,
            address(reenterer),
            stranger,
            makers[0],
            makers[1],
            user,
            auth,
            escrower,
            address(0),
            address(swaps)
        ];
    }

    function balances(TestToken token) internal view returns (uint256[] memory each) {
        address[11] memory all = watched();
        each = new uint256[](all.length);
        for (uint256 k; k < all.length; ++k) {
            each[k] = token.balanceOf(all[k]);
        }
    }

    function pay(uint256[] memory expected, address to, uint256 value) internal view {
        address[11] memory all = watched();
        expected[all.length - 1] -= value;
        for (uint256 k; k < all.length; ++k) {
            if (all[k] == to) {
                expected[k] += value;
                return;
            }
        }
    }

    function holds(TestToken token, uint256[] memory expected) internal view returns (bool) {
        uint256[] memory each = balances(token);
        for (uint256 k; k < each.length; ++k) {
            if (each[k] != expected[k]) return false;
        }
        return true;
    }

    function sendPayout(Record storage r, uint8 how, uint128 fee) internal returns (bool ok) {
        uint256 seed = noteSeed(r);
        bytes32 npk = npkOf(how == 1 ? seed ^ 1 : seed);
        IRailgun.ShieldCiphertext memory c = cipherOf(seed);
        bool refundSide = r.forward == (how == 3);
        bytes32 message = how == 4
            ? payoutToHash(r.id, relayer, relayer, fee)
            : keccak256(abi.encode(refundSide ? REFUND_PAYOUT_TYPEHASH : PAYOUT_TYPEHASH, r.id, relayer, fee));
        bytes memory sig = sign(how == 2 ? strangerKey : r.signer, message);
        ZecSwap.Terms memory t = r.terms;
        vm.prank(relayer);
        if (refundSide) {
            try swaps.refundPayout(r.id, t, npk, c, fee, sig) {
                ok = true;
            } catch {}
        } else {
            try swaps.payout(r.id, t, npk, c, fee, sig) {
                ok = true;
            } catch {}
        }
    }

    function sendRescue(Record storage r, uint8 how, uint256 seed, uint128 fee) internal returns (bool ok) {
        uint64 nonce = how != 2 ? r.rescues : r.rescues == 0 ? 1 : r.rescues - 1;
        uint64 deadline = uint64(how == 3 ? block.timestamp - 1 : block.timestamp + 5 minutes);
        bytes32 npk = npkOf(seed);
        IRailgun.ShieldCiphertext memory c = cipherOf(seed);
        bytes32 note = keccak256(abi.encode(npk, c));
        bytes memory sig = sign(
            how == 1 ? strangerKey : r.signer,
            keccak256(abi.encode(RESCUE_TYPEHASH, r.id, note, relayer, fee, nonce, deadline))
        );
        ZecSwap.Terms memory t = r.terms;
        vm.prank(relayer);
        try swaps.rescue(r.id, t, npk, c, fee, nonce, deadline, sig) {
            ok = true;
        } catch {}
    }

    function shieldedFrom(address vault, uint256 shields_, uint256 seed, uint256 value)
        internal
        view
        returns (bool)
    {
        if (railgun.count() != shields_ + 1) return false;
        MockRailgun.Shielded memory note = railgun.last();
        return note.from == vault && note.npk == npkOf(seed)
            && note.ciphertextHash == keccak256(abi.encode(cipherOf(seed)))
            && note.value == value - value * railgun.FEE_BPS() / 10_000
            && TestToken(note.token).balanceOf(vault) == 0;
    }

    function deadlines(uint32 t0Delay, uint32 window)
        internal
        view
        returns (uint64 t0, uint64 t1, bool timely)
    {
        uint256 delay = bound(t0Delay, MIN_WINDOW - 1, 2 hours);
        uint256 gap = bound(window, MIN_WINDOW - 1, 4 hours);
        t0 = uint64(block.timestamp + delay);
        t1 = uint64(t0 + gap);
        timely = delay >= MIN_WINDOW && gap >= MIN_WINDOW;
    }

    function observe(Record storage r) internal {
        ZecSwap.Stage stage = swaps.getSwap(r.id).stage;
        ZecSwap.Stage settled = settledAs[r.id];
        if (settled != ZecSwap.Stage.None && stage != settled) settlementChanged = true;
        if (settled == ZecSwap.Stage.None && !live(stage)) settledAs[r.id] = stage;
    }

    function pick(uint256 i) internal view returns (Record storage) {
        return records[i % records.length];
    }

    function indexFor(uint256 i, Want want) internal view returns (uint256) {
        i %= records.length;
        for (uint256 k; k < records.length; ++k) {
            if (wanted(pick(i + k), want)) return (i + k) % records.length;
        }
        return i;
    }

    function pickFor(uint256 i, Want want) internal view returns (Record storage) {
        return records[indexFor(i, want)];
    }

    function heldAt(uint256 i) internal view returns (Record storage r) {
        r = pickFor(i, Want.Stale);
        if (!wanted(r, Want.Stale)) r = pickFor(i, Want.Held);
    }

    function pickHalfFor(uint256 i, Want want) internal view returns (Record storage) {
        return i % 2 == 0 ? pickFor(i / 2, want) : pick(i / 2);
    }

    function wanted(Record storage r, Want want) internal view returns (bool) {
        if (want == Want.Readyable) return r.stage == ZecSwap.Stage.Open && block.timestamp < r.terms.t0;
        if (want == Want.Claimable) return claimable(r);
        if (want == Want.Refundable) return refundable(r);
        if (want == Want.Credited) {
            return r.forward && r.note == 0 && r.stage == ZecSwap.Stage.Claimed && !r.paidOut;
        }
        if (want == Want.Payable) {
            return wanted(r, Want.Credited);
        }
        if (want == Want.Signable) {
            return r.forward && r.note == 0 && r.stage != ZecSwap.Stage.Refunded && !r.paidOut
                && r.held.length == 0;
        }
        if (want == Want.Held) return r.held.length != 0 && !r.paidOut;
        if (want == Want.Exposed) return wanted(r, Want.Held) && wanted(r, Want.Credited);
        if (want == Want.Stale) return r.stale && wanted(r, Want.Held);
        if (want == Want.PaidOut) return r.paidOut && r.note != 0;
        return r.note != 0 && !r.paidOut
            && r.stage == (r.forward ? ZecSwap.Stage.Claimed : ZecSwap.Stage.Refunded);
    }

    function full() internal view returns (bool) {
        if (records.length == MAX_SWAPS) return true;
        uint256 open;
        for (uint256 k; k < records.length; ++k) {
            if (live(records[k].stage)) ++open;
        }
        return open == MAX_LIVE;
    }

    function fault(uint8 how, uint8 faults) internal pure returns (uint8) {
        how %= 8;
        return how > faults ? 0 : how;
    }

    function live(ZecSwap.Stage stage) internal pure returns (bool) {
        return stage == ZecSwap.Stage.Open || stage == ZecSwap.Stage.Ready;
    }

    function less(uint256 a, uint256 b) internal pure returns (uint256) {
        return a > b ? a - b : 0;
    }

    function noteSeed(Record storage r) internal view returns (uint256) {
        return r.forward ? r.claimShare : r.refundShare;
    }

    function commitment(uint256 seed) internal pure returns (bytes32) {
        return keccak256(abi.encode(npkOf(seed), cipherOf(seed)));
    }

    function npkOf(uint256 seed) internal pure returns (bytes32) {
        return keccak256(abi.encode("npk", seed));
    }

    function cipherOf(uint256 seed) internal pure returns (IRailgun.ShieldCiphertext memory c) {
        c.encryptedBundle =
            [keccak256(abi.encode(seed, 0)), keccak256(abi.encode(seed, 1)), keccak256(abi.encode(seed, 2))];
        c.shieldKey = keccak256(abi.encode(seed, "shield key"));
    }

    function openReverseHash(ZecSwap.ReverseOpen memory o) internal pure returns (bytes32) {
        return keccak256(
            abi.encode(
                OPEN_REVERSE_TYPEHASH,
                o.maker,
                o.user,
                o.token,
                o.amount,
                keccak256(abi.encode(o.makerKey)),
                keccak256(abi.encode(o.userKey)),
                o.t0,
                o.t1,
                o.refundNote,
                o.deadline
            )
        );
    }

    function sign(uint256 key, bytes32 structHash) internal view returns (bytes memory) {
        return signUnder(address(swaps), block.chainid, key, structHash, false);
    }

    function signUnder(address verifier, uint256 chainId, uint256 key, bytes32 structHash, bool malleated)
        internal
        pure
        returns (bytes memory)
    {
        bytes32 domain =
            keccak256(abi.encode(DOMAIN_TYPEHASH, keccak256("ZecSwap"), keccak256("1"), chainId, verifier));
        (uint8 v, bytes32 r, bytes32 s) =
            vm.sign(key, keccak256(abi.encodePacked("\x19\x01", domain, structHash)));
        if (malleated) (v, s) = (v == 27 ? 28 : 27, bytes32(SECP256K1_N - uint256(s)));
        return abi.encodePacked(r, s, v);
    }
}

abstract contract SwapInvariants is SpendAuthVectors {
    ZecSwap internal swaps;
    MockRailgun internal railgun;
    SwapHandler internal handler;

    function setUp() public override {
        super.setUp();
        railgun = new MockRailgun();
        swaps = new ZecSwap(1 hours, 24 hours, railgun);
        Vector[] memory keys = new Vector[](RANDOM_COUNT);
        for (uint256 i; i < RANDOM_COUNT; ++i) {
            keys[i] = randomVector(i);
        }
        handler = new SwapHandler(swaps, railgun, keys);
        targetContract(address(handler));
        bytes4[] memory settling = new bytes4[](1);
        settling[0] = SwapHandler.settleAll.selector;
        excludeSelector(FuzzSelector(address(handler), settling));
    }
}

contract ZecSwapInvariantTest is SwapInvariants {
    function invariant_settlementIsFinal() public view {
        assertFalse(handler.settlementChanged());
    }

    function invariant_everyStepFollowsTheRules() public view {
        assertFalse(handler.stepDeparted(), "an open or a ready departed from the rules");
        assertFalse(handler.inventoryDeparted(), "a deposit or a withdrawal departed from the rules");
        for (uint256 i; i < handler.count(); ++i) {
            SwapHandler.Record memory r = handler.recordAt(i);
            ZecSwap.Swap memory s = swaps.getSwap(r.id);
            assertEq(uint8(s.stage), uint8(r.stage), "a swap's stage");
            assertEq(s.paidOut, r.paidOut, "a swap's payout");
        }
    }

    function invariant_aRevealInItsWindowNeverFails() public view {
        assertFalse(handler.revealInWindowFailed());
    }

    function invariant_noRevealSucceedsOutsideItsWindowOrWithoutItsSecret() public view {
        assertFalse(handler.revealOutsideWindowSucceeded());
    }

    function invariant_tokensLeaveOnlyAsSigned() public view {
        assertFalse(handler.payoutMissedWhatWasSigned());
        assertFalse(handler.payoutReentered(), "a payout re-entered through its token paid its swap twice");
        assertFalse(
            handler.payoutOutlivedItsCredit(),
            "a payout signed while its swap's credit was in the account paid after the account withdrew it"
        );
    }

    function invariant_whatIsOwedCanAlwaysLeave() public view {
        assertFalse(handler.payoutRefused());
    }

    function invariant_theSecretIsTheWinnersShare() public view {
        for (uint256 i; i < handler.count(); ++i) {
            SwapHandler.Record memory r = handler.recordAt(i);
            uint256 secret = swaps.getSwap(r.id).secret;
            if (r.stage == ZecSwap.Stage.Claimed) assertEq(secret, r.claimShare);
            else if (r.stage == ZecSwap.Stage.Refunded) assertEq(secret, r.refundShare);
            else assertEq(secret, 0);
        }
    }

    function invariant_exactlyOneSideMayRevealOnEveryLiveSwap() public {
        for (uint256 i; i < handler.count(); ++i) {
            SwapHandler.Record memory r = handler.recordAt(i);
            if (r.stage != ZecSwap.Stage.Open && r.stage != ZecSwap.Stage.Ready) continue;
            bool claims;
            bool refunds;
            uint256 snapshot = vm.snapshotState();
            try swaps.claim(r.id, r.terms, r.claimShare) {
                claims = true;
            } catch {}
            vm.revertToState(snapshot);
            try swaps.refund(r.id, r.terms, r.refundShare) {
                refunds = true;
            } catch {}
            vm.revertToState(snapshot);
            assertTrue(claims != refunds, "a live swap has one side that may reveal, and one only");
            assertEq(claims, handler.claimableAt(i));
            assertEq(refunds, handler.refundableAt(i));
        }
    }

    function invariant_tokensAreConserved() public view {
        for (uint256 k; k < 2; ++k) {
            TestToken token = handler.tokens(k);
            address t = address(token);
            uint256 credited;
            for (uint256 a; a < handler.ACCOUNTS(); ++a) {
                credited += handler.credited(handler.accountAt(a), t);
            }
            assertEq(handler.stranded(t), 0, "a payout sent tokens where nothing can move them again");
            uint256 held = token.balanceOf(address(swaps));
            assertEq(
                held,
                credited + handler.escrowed(t) + handler.owedToRailgun(t) + handler.owedPlain(t)
                    + handler.strandedIn(t),
                "what the escrow owes"
            );
            uint256 outside = handler.outsideHolds(token) + handler.vaultsHold(t);
            assertEq(held + outside, handler.minted(t), "every token minted");
        }
    }

    function invariant_eachAccountHoldsWhatTheRulesCreditIt() public view {
        assertFalse(
            handler.payoutOutlivedItsCredit(),
            "a payout signed while its swap's credit was in the account paid after the account withdrew it"
        );
        for (uint256 k; k < 2; ++k) {
            address t = address(handler.tokens(k));
            for (uint256 a; a < handler.ACCOUNTS(); ++a) {
                address account = handler.accountAt(a);
                assertEq(swaps.balanceOf(account, t), handler.credited(account, t));
            }
        }
    }
}

contract ZecSwapPayoutInvariantTest is SwapInvariants {
    function invariant_aPayoutNeverOutlivesItsCredit() public view {
        assertFalse(
            handler.payoutOutlivedItsCredit(),
            "a payout signed while its swap's credit was in the account paid after the account withdrew it"
        );
    }

    function afterInvariant() public {
        handler.settleAll();
        assertFalse(handler.owedStuck(), "something owed could not leave once tokens and Railgun recovered");
        for (uint256 k; k < 2; ++k) {
            TestToken token = handler.tokens(k);
            assertEq(
                token.balanceOf(address(swaps)),
                handler.escrowed(address(token)),
                "once everything owed has left, the escrow holds only its live swaps"
            );
        }
        for (uint256 i; i < handler.count(); ++i) {
            SwapHandler.Record memory r = handler.recordAt(i);
            if (r.paidOut || r.note == 0) {
                assertEq(
                    TestToken(r.terms.token).balanceOf(swaps.vaultOf(r.id)),
                    0,
                    "a swap's vault holds nothing once rescued, and an account swap's never anything"
                );
            }
        }
        for (uint256 k; k < 2; ++k) {
            assertEq(
                handler.tokens(k).balanceOf(address(swaps.VAULT_LOGIC())), 0, "the vault logic holds nothing"
            );
        }
    }
}
