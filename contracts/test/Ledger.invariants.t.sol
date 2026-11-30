// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.28;

import {IRailgun} from "../src/ShieldVault.sol";
import {ZecSwap} from "../src/ZecSwap.sol";
import {SafeRailgun} from "./utils/SafeRailgun.sol";
import {SwapFixture} from "./utils/SwapFixture.sol";
import {TestToken} from "./utils/TestToken.sol";
import {WeirdToken} from "./utils/WeirdToken.sol";

contract LedgerHandler is SwapFixture {
    struct Entry {
        bytes32 id;
        ZecSwap.Terms terms;
        bool fwd;
        uint256 claimShare;
        uint256 refundShare;
        uint256 signer;
        uint256 noteSeed;
        uint8 stage;
        bool paidOut;
        uint64 rescues;
    }

    uint256 internal constant MAX_ENTRIES = 40;
    address internal constant TREASURY = address(0x7ea5);

    ZecSwap public swaps;
    SafeRailgun public rail;
    WeirdToken public weird;
    address[3] public tokens;
    address[3] public makers;
    address[2] public users;
    address[2] public relayers;
    address public recipient = makeAddr("ledger-recipient");
    address[8] internal parties;
    mapping(address => uint256) internal keyOf;
    Entry[] internal entries;
    uint256 internal nextKey;

    mapping(address party => mapping(address token => uint256)) public credit;
    mapping(address token => uint256) public held;
    mapping(address token => uint256) public stuck;
    mapping(address token => uint256) public surplus;
    mapping(address token => uint256) public minted;
    string public departure;

    constructor() {
        setUp();
        rail = new SafeRailgun();
        swaps = new ZecSwap(1 hours, 24 hours, rail);
        weird = new WeirdToken();
        tokens = [address(new TestToken()), address(new TestToken()), address(weird)];
        for (uint256 i; i < 7; ++i) {
            string memory name = i < 3 ? "ledger-maker-" : i < 5 ? "ledger-user-" : "ledger-relayer-";
            (address who, uint256 key) = makeAddrAndKey(string.concat(name, vm.toString(i)));
            keyOf[who] = key;
            if (i < 3) makers[i] = who;
            else if (i < 5) users[i - 3] = who;
            else relayers[i - 5] = who;
        }
        parties = [makers[0], makers[1], makers[2], users[0], users[1], relayers[0], relayers[1], recipient];
        for (uint256 p; p < parties.length; ++p) {
            for (uint256 t; t < 3; ++t) {
                vm.prank(parties[p]);
                TestToken(tokens[t]).approve(address(swaps), type(uint256).max);
            }
        }
        for (uint256 t; t < 3; ++t) {
            vm.prank(adapt);
            TestToken(tokens[t]).approve(address(swaps), type(uint256).max);
            for (uint256 m; m < 3; ++m) {
                mint(tokens[t], makers[m], 1e15);
                vm.prank(makers[m]);
                swaps.deposit(tokens[t], 1e15);
                credit[makers[m]][tokens[t]] += 1e15;
            }
        }
        weird.set(WeirdToken.Answer.Nothing, false, false, false, 0);
    }

    function deposit(uint8 who, uint8 tok, uint64 amount) external {
        address party = parties[who % parties.length];
        address token = tokens[tok % 3];
        amount = uint64(bound(amount, 1, 1e13));
        mint(token, party, amount);
        bool expect = flows(token, party, address(swaps), address(0));
        vm.prank(party);
        try swaps.deposit(token, amount) {
            if (!expect) depart("a deposit the token refuses");
            credit[party][token] += amount;
        } catch {
            if (expect) depart("a deposit refused");
        }
    }

    function withdraw(uint8 who, uint8 tok, uint256 amount, uint8 toChoice) external {
        address party = parties[who % parties.length];
        address token = tokens[tok % 3];
        amount = bound(amount, 1, credit[party][token] + 1);
        address to = [recipient, party, address(swaps), relayers[0]][toChoice % 4];
        bool expect = amount <= credit[party][token] && flows(token, address(swaps), to, address(0));
        vm.prank(party);
        try swaps.withdraw(token, amount, to) {
            if (!expect) depart("a withdrawal past the account's credit or the token's rules");
            credit[party][token] -= amount;
            if (to == address(swaps)) surplus[token] += amount;
        } catch {
            if (expect) depart("a withdrawal refused");
        }
    }

    function openForward(
        uint8 m,
        uint8 tok,
        uint64 amount,
        uint8 userChoice,
        bool note,
        uint32 t0d,
        uint32 gap
    ) external {
        if (entries.length >= MAX_ENTRIES) return;
        address maker_ = makers[m % 3];
        address token = tokens[tok % 3];
        address user = [users[0], users[1], maker_, makers[(uint256(m) + 1) % 3], address(swaps), relayers[0]][userChoice
            % 6];
        Entry storage e = entries.push();
        (e.refundShare, e.terms.makerKey) = pair(nextKey);
        (e.claimShare, e.terms.userKey) = pair(nextKey + 1);
        nextKey += 2;
        e.fwd = true;
        e.signer = keyOf[user];
        e.noteSeed = note ? nextKey + 1000 : 0;
        e.terms.maker = maker_;
        e.terms.token = token;
        e.terms.amount = uint128(bound(amount, 1, 1e12));
        e.terms.user = user;
        e.terms.t0 = uint64(block.timestamp + bound(t0d, 1 hours, 3 hours));
        e.terms.t1 = uint64(e.terms.t0 + bound(gap, 1 hours, 3 hours));
        e.terms.payoutNote = note ? commitmentOf(e.noteSeed) : bytes32(0);
        bool expect = e.terms.amount <= credit[maker_][token];
        ZecSwap.Terms memory t = e.terms;
        vm.prank(maker_);
        try swaps.open(token, t.amount, t.makerKey, t.userKey, user, t.t0, t.t1, t.payoutNote) returns (
            bytes32 id
        ) {
            if (!expect) depart("an open past the maker's credit");
            e.id = id;
            e.stage = OPEN;
            credit[maker_][token] -= t.amount;
            held[token] += t.amount;
        } catch {
            if (expect) depart("an open refused");
            entries.pop();
            nextKey -= 2;
        }
    }

    function openReverse(uint8 m, uint8 who, uint8 tok, uint64 amount) external {
        if (entries.length >= MAX_ENTRIES) return;
        address zecMaker = makers[m % 3];
        address escrower = [users[0], users[1], makers[(uint256(m) + 1) % 3]][who % 3];
        address token = tokens[tok % 3];
        Entry storage e = entries.push();
        ZecSwap.ReverseOpen memory r;
        (e.claimShare, r.makerKey) = pair(nextKey);
        (e.refundShare, r.userKey) = pair(nextKey + 1);
        nextKey += 2;
        e.noteSeed = nextKey + 2000;
        (r.maker, r.user, r.token, r.amount) = (zecMaker, escrower, token, uint128(bound(amount, 1, 1e12)));
        r.t0 = uint64(block.timestamp + 2 hours);
        (r.t1, r.refundNote, r.deadline) = (r.t0 + 1 hours, commitmentOf(e.noteSeed), r.t0 - 1);
        e.signer = keyOf[escrower];
        e.terms = ZecSwap.Terms(escrower, token, r.amount, r.userKey, r.makerKey, zecMaker, r.t0, r.t1, 0);
        mint(token, adapt, r.amount);
        bool expect = flows(token, adapt, address(swaps), address(0));
        bytes memory sig = sign(swaps, e.signer, openReverseHash(r));
        vm.prank(adapt);
        try swaps.openReverse(r, sig) returns (bytes32 id) {
            if (!expect) depart("a funding the token refuses");
            e.id = id;
            e.stage = OPEN;
            held[token] += r.amount;
        } catch {
            if (expect) depart("a funding refused");
            entries.pop();
            nextKey -= 2;
        }
    }

    function ready(uint256 i) external {
        if (entries.length == 0) return;
        Entry storage e = find(i, 0);
        bool expect = e.stage == OPEN && block.timestamp < e.terms.t0;
        bool ok;
        if (e.fwd) {
            vm.prank(e.terms.maker);
            try swaps.ready(e.id, e.terms) {
                ok = true;
            } catch {}
        } else {
            uint64 deadline = uint64(block.timestamp);
            bytes memory sig = sign(swaps, e.signer, keccak256(abi.encode(READY_TYPEHASH, e.id, deadline)));
            try swaps.readyWithSig(e.id, e.terms, deadline, sig) {
                ok = true;
            } catch {}
        }
        if (ok != expect) depart("a ready");
        if (ok) e.stage = READY;
    }

    function claim(uint256 i) external {
        if (entries.length == 0) return;
        Entry storage e = find(i, 1);
        bool expect = claimable(e);
        try swaps.claim(e.id, e.terms, e.claimShare) {
            if (!expect) depart("a claim outside its window");
            e.stage = CLAIMED;
            address token = e.terms.token;
            if (!e.fwd) {
                held[token] -= e.terms.amount;
                credit[e.terms.user][token] += e.terms.amount;
            } else if (e.signer == 0) {
                held[token] -= e.terms.amount;
                stuck[token] += e.terms.amount;
            }
        } catch {
            if (expect) depart("a claim in its window refused");
        }
    }

    function refund(uint256 i) external {
        if (entries.length == 0) return;
        Entry storage e = find(i, 2);
        bool expect = refundable(e);
        try swaps.refund(e.id, e.terms, e.refundShare) {
            if (!expect) depart("a refund outside its window");
            e.stage = REFUNDED;
            if (e.fwd) {
                held[e.terms.token] -= e.terms.amount;
                credit[e.terms.maker][e.terms.token] += e.terms.amount;
            }
        } catch {
            if (expect) depart("a refund in its window refused");
        }
    }

    function payout(uint256 i, uint8 via, uint128 fee) external {
        if (entries.length == 0) return;
        shieldOut(find(i, 3), via, fee);
    }

    function shieldOut(Entry storage e, uint8 via, uint128 fee) internal {
        if (!shieldable(e)) return;
        address by = [relayers[0], relayers[1], e.fwd ? e.terms.user : e.terms.maker, e.terms.maker][via % 4];
        address token = e.terms.token;
        address vault = swaps.vaultOf(e.id);
        uint256 value = TestToken(token).balanceOf(vault) + e.terms.amount;
        fee = uint128(bound(fee, 0, value - 1));
        bool expect = flows(token, address(swaps), vault, address(0))
            && (fee == 0 || flows(token, vault, by, address(0))) && flows(token, vault, address(rail), TREASURY)
            && !rail.paused();
        bool ok = sendShield(e, by, fee);
        if (ok != expect) depart("a shielded payout");
        if (ok) {
            e.paidOut = true;
            held[token] -= e.terms.amount;
        }
    }

    function payoutTo(uint256 i, uint8 via, uint8 toChoice, uint128 fee) external {
        if (entries.length == 0) return;
        payTo(find(i, 4), via, toChoice, fee);
    }

    function payTo(Entry storage e, uint8 via, uint8 toChoice, uint128 fee) internal {
        if (!wants(e, 4)) return;
        address by = [relayers[0], relayers[1], e.terms.user, e.terms.maker][via % 4];
        address to = [recipient, e.terms.user, by, e.terms.maker, paidVault()][toChoice % 5];
        address token = e.terms.token;
        fee = uint128(bound(fee, 0, e.terms.amount - 1));
        bool expect = flows(token, address(swaps), to, address(0))
            && (fee == 0 || flows(token, address(swaps), by, address(0)));
        bytes memory sig = sign(swaps, e.signer, keccak256(abi.encode(PAYOUT_TO_TYPEHASH, e.id, to, by, fee)));
        vm.prank(by);
        (bool ok,) = address(swaps).call(abi.encodeCall(ZecSwap.payoutTo, (e.id, e.terms, to, fee, sig)));
        if (ok != expect) depart("a payout to an address");
        if (ok) {
            e.paidOut = true;
            held[token] -= e.terms.amount;
        }
    }

    function returnToVault(uint256 i, uint64 amount) external {
        if (entries.length == 0) return;
        Entry storage e = find(i, 5);
        if (!e.paidOut || e.noteSeed == 0) return;
        mint(e.terms.token, swaps.vaultOf(e.id), bound(amount, 1, 1e12));
    }

    function rescue(uint256 i, uint8 via, uint128 fee) external {
        if (entries.length == 0) return;
        Entry storage e = find(i, 5);
        if (!e.paidOut || e.noteSeed == 0) return;
        address by = [relayers[0], relayers[1], e.terms.user, e.terms.maker][via % 4];
        address vault = swaps.vaultOf(e.id);
        uint256 value = TestToken(e.terms.token).balanceOf(vault);
        fee = value == 0 ? 0 : uint128(bound(fee, 0, value - 1));
        bool expect = value > fee && (fee == 0 || flows(e.terms.token, vault, by, address(0)))
            && flows(e.terms.token, vault, address(rail), TREASURY) && !rail.paused();
        if (sendRescue(e, by, fee) != expect) depart("a rescue");
    }

    function quirk(uint8 what, uint8 odds) external {
        bool on = odds % 4 == 0;
        what %= 6;
        if (what == 0) TestToken(tokens[0]).setPaused(on);
        else if (what == 1) weird.set(WeirdToken.Answer.Nothing, on, false, false, 0);
        else if (what == 5) rail.setPaused(on);
        else weird.blacklist([address(swaps), relayers[0], recipient][what - 2], on);
    }

    function warp(uint32 by) external {
        vm.warp(block.timestamp + bound(by, 1, by % 8 == 0 ? 30 hours : 2 hours));
    }

    function drain() external {
        TestToken(tokens[0]).setPaused(false);
        weird.set(WeirdToken.Answer.Nothing, false, false, false, 0);
        rail.setPaused(false);
        for (uint256 k; k < 3; ++k) {
            weird.blacklist([address(swaps), relayers[0], recipient][k], false);
        }
        for (uint256 i; i < entries.length; ++i) {
            shieldOut(entries[i], 0, 0);
            payTo(entries[i], 0, 0, 0);
        }
        for (uint256 i; i < entries.length; ++i) {
            Entry storage e = entries[i];
            if (e.paidOut && e.noteSeed != 0 && TestToken(e.terms.token).balanceOf(swaps.vaultOf(e.id)) > 0) {
                if (!sendRescue(e, relayers[1], 0)) depart("a rescue after the weather cleared");
            }
        }
        for (uint256 p; p < parties.length; ++p) {
            for (uint256 t; t < 3; ++t) {
                if (credit[parties[p]][tokens[t]] > 0) {
                    this.withdraw(uint8(p), uint8(t), credit[parties[p]][tokens[t]], 1);
                }
            }
        }
    }

    function sendShield(Entry storage e, address by, uint128 fee) internal returns (bool ok) {
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(e.noteSeed);
        bytes32 structHash =
            keccak256(abi.encode(e.fwd ? PAYOUT_TYPEHASH : REFUND_PAYOUT_TYPEHASH, e.id, by, fee));
        bytes memory sig = sign(swaps, e.signer, structHash);
        ZecSwap.Terms memory t = e.terms;
        vm.prank(by);
        (ok,) = address(swaps).call(
            e.fwd
                ? abi.encodeCall(ZecSwap.payout, (e.id, t, npk, ct, fee, sig))
                : abi.encodeCall(ZecSwap.refundPayout, (e.id, t, npk, ct, fee, sig))
        );
    }

    function sendRescue(Entry storage e, address by, uint128 fee) internal returns (bool ok) {
        uint256 seed = e.noteSeed + 7 * (e.rescues + 1);
        (bytes32 npk, IRailgun.ShieldCiphertext memory ct) = noteOf(seed);
        uint64 deadline = uint64(block.timestamp + 1 hours);
        bytes memory sig = sign(swaps, e.signer, rescueHash(e, seed, by, fee, deadline));
        ZecSwap.Terms memory t = e.terms;
        vm.prank(by);
        (ok,) = address(swaps).call(
            abi.encodeCall(ZecSwap.rescue, (e.id, t, npk, ct, fee, e.rescues, deadline, sig))
        );
        if (ok) ++e.rescues;
    }

    function rescueHash(Entry storage e, uint256 seed, address by, uint128 fee, uint64 deadline)
        internal
        view
        returns (bytes32)
    {
        return keccak256(abi.encode(RESCUE_TYPEHASH, e.id, commitmentOf(seed), by, fee, e.rescues, deadline));
    }

    function find(uint256 i, uint256 kind) internal view returns (Entry storage) {
        uint256 n = entries.length;
        if (i % 5 == 0) return entries[(i / 5) % n];
        for (uint256 k; k < n; ++k) {
            Entry storage e = entries[(i % n + k) % n];
            if (wants(e, kind)) return e;
        }
        return entries[i % n];
    }

    function wants(Entry storage e, uint256 kind) internal view returns (bool) {
        if (kind == 0) return e.stage == OPEN && block.timestamp < e.terms.t0;
        if (kind == 1) return claimable(e);
        if (kind == 2) return refundable(e);
        if (kind == 3) return shieldable(e);
        if (kind == 4) return e.fwd && e.noteSeed == 0 && e.stage == CLAIMED && !e.paidOut && e.signer != 0;
        return e.paidOut && e.noteSeed != 0;
    }

    function shieldable(Entry storage e) internal view returns (bool) {
        return !e.paidOut && e.signer != 0
            && (e.fwd ? e.noteSeed != 0 && e.stage == CLAIMED : e.stage == REFUNDED);
    }

    function paidVault() internal view returns (address) {
        for (uint256 k; k < entries.length; ++k) {
            Entry storage o = entries[(block.timestamp + k) % entries.length];
            if (o.paidOut && o.noteSeed != 0) return swaps.vaultOf(o.id);
        }
        return recipient;
    }

    function claimable(Entry storage e) internal view returns (bool) {
        if (e.stage != OPEN && e.stage != READY) return false;
        bool ready_ = e.stage == READY;
        if (!e.fwd) return ready_ && block.timestamp < e.terms.t1;
        return (block.timestamp < e.terms.t1 && (ready_ || block.timestamp >= e.terms.t0))
            || block.timestamp >= uint256(e.terms.t1) + 24 hours;
    }

    function refundable(Entry storage e) internal view returns (bool) {
        if (e.stage != OPEN && e.stage != READY) return false;
        bool ready_ = e.stage == READY;
        if (!e.fwd) return !ready_ || block.timestamp >= e.terms.t1;
        return (!ready_ && block.timestamp < e.terms.t0)
            || (block.timestamp >= e.terms.t1 && block.timestamp < uint256(e.terms.t1) + 24 hours);
    }

    function flows(address token, address a, address b, address c) internal view returns (bool) {
        if (token != address(weird)) return !TestToken(token).paused();
        return
            !weird.paused() && !weird.isBlacklisted(a) && !weird.isBlacklisted(b) && !weird.isBlacklisted(c);
    }

    function mint(address token, address to, uint256 amount) internal {
        TestToken(token).mint(to, amount);
        minted[token] += amount;
    }

    function depart(string memory why) internal {
        if (bytes(departure).length == 0) departure = why;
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

    function owing() external view returns (uint256 left) {
        for (uint256 i; i < entries.length; ++i) {
            if (shieldable(entries[i]) || wants(entries[i], 4)) ++left;
        }
    }

    function count() external view returns (uint256) {
        return entries.length;
    }

    function entryAt(uint256 i) external view returns (Entry memory) {
        return entries[i];
    }

    function partyAt(uint256 i) external view returns (address) {
        return parties[i];
    }

    function partyCount() external view returns (uint256) {
        return parties.length;
    }

    function holders(address token) external view returns (uint256 sum) {
        address[5] memory outside =
            [address(swaps), adapt, address(rail), TREASURY, address(swaps.VAULT_LOGIC())];
        for (uint256 k; k < outside.length; ++k) {
            sum += TestToken(token).balanceOf(outside[k]);
        }
        for (uint256 p; p < parties.length; ++p) {
            sum += TestToken(token).balanceOf(parties[p]);
        }
        for (uint256 i; i < entries.length; ++i) {
            sum += TestToken(token).balanceOf(swaps.vaultOf(entries[i].id));
        }
    }

    function vaultsHold() external view returns (uint256 sum) {
        for (uint256 i; i < entries.length; ++i) {
            sum += TestToken(entries[i].terms.token).balanceOf(swaps.vaultOf(entries[i].id));
        }
    }
}

contract LedgerInvariantTest is SwapFixture {
    LedgerHandler internal handler;

    function setUp() public override {
        super.setUp();
        handler = new LedgerHandler();
        bytes4[19] memory weighted = [
            LedgerHandler.deposit.selector,
            LedgerHandler.withdraw.selector,
            LedgerHandler.openForward.selector,
            LedgerHandler.openForward.selector,
            LedgerHandler.openReverse.selector,
            LedgerHandler.ready.selector,
            LedgerHandler.claim.selector,
            LedgerHandler.claim.selector,
            LedgerHandler.refund.selector,
            LedgerHandler.payout.selector,
            LedgerHandler.payout.selector,
            LedgerHandler.payoutTo.selector,
            LedgerHandler.payoutTo.selector,
            LedgerHandler.returnToVault.selector,
            LedgerHandler.rescue.selector,
            LedgerHandler.quirk.selector,
            LedgerHandler.warp.selector,
            LedgerHandler.warp.selector,
            LedgerHandler.warp.selector
        ];
        bytes4[] memory actions = new bytes4[](weighted.length);
        for (uint256 k; k < weighted.length; ++k) {
            actions[k] = weighted[k];
        }
        targetContract(address(handler));
        targetSelector(FuzzSelector(address(handler), actions));
    }

    function invariant_theEscrowHoldsExactlyWhatItOwesItsParties() public view {
        ZecSwap swaps = handler.swaps();
        for (uint256 t; t < 3; ++t) {
            address token = handler.tokens(t);
            uint256 credited;
            for (uint256 p; p < handler.partyCount(); ++p) {
                address party = handler.partyAt(p);
                assertEq(swaps.balanceOf(party, token), handler.credit(party, token), "an account's credit");
                credited += handler.credit(party, token);
            }
            assertEq(
                TestToken(token).balanceOf(address(swaps)),
                credited + handler.held(token) + handler.stuck(token) + handler.surplus(token),
                "the escrow holds its credits, its swaps' amounts and nothing else"
            );
            assertEq(handler.holders(token), handler.minted(token), "every unit minted is somewhere");
        }
    }

    function invariant_everySwapIsWhereTheLedgerSays() public view {
        ZecSwap swaps = handler.swaps();
        for (uint256 i; i < handler.count(); ++i) {
            LedgerHandler.Entry memory e = handler.entryAt(i);
            ZecSwap.Swap memory s = swaps.getSwap(e.id);
            assertEq(uint8(s.stage), e.stage, "a swap's stage");
            assertEq(s.paidOut, e.paidOut, "a swap's payout");
            assertEq(swaps.rescueNonces(e.id), e.rescues, "a swap's rescues");
        }
    }

    function invariant_everyPartysStepFollowsTheRules() public view {
        assertEq(handler.departure(), "");
    }

    function afterInvariant() public {
        handler.drain();
        assertEq(handler.departure(), "", "after the weather cleared");
        assertEq(handler.owing(), 0, "every claim and refund someone can be paid has been paid");
        ZecSwap swaps = handler.swaps();
        for (uint256 t; t < 3; ++t) {
            address token = handler.tokens(t);
            assertEq(
                TestToken(token).balanceOf(address(swaps)),
                handler.held(token) + handler.stuck(token) + handler.surplus(token),
                "once all owed has left, the escrow holds its live swaps and only what no one can ever take"
            );
        }
        assertEq(handler.vaultsHold(), 0, "every vault is empty once rescued");
    }
}
