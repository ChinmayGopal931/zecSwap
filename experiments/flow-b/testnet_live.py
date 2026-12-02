# /// script
# requires-python = ">=3.10"
# dependencies = ["web3==7.6.0"]
# ///
"""Time a faucet-funded Flow B order on Sepolia and Zcash testnet with a full-size fixture."""

import argparse
import fcntl
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import time

from eth_keys import keys
from web3 import Web3
from web3.exceptions import TransactionNotFound

from full_order import read_seal, sign_claim
from run_evm import AMOUNT, CRYPTO
from testnet_dry_run import ETH_RPC, SEPOLIA, artifact, confirmed_transaction, lightwallet
from transfer_ciphertext import transfer


PAYOUT_ZAT = 1_000_000
MAX_FEE = 100_000_000  # 0.1 gwei per gas
ETH_RESERVE = 2 * 10**15  # 0.002 Sepolia ETH
SCALAR = 21888242871839275222246405745257275088548364400416034343698204186575808495617


class Journal:
    def __init__(self, path):
        self.path = path
        self.data = json.loads(path.read_text()) if path.exists() else {}

    def put(self, key, value):
        self.data[key] = value
        temp = self.path.with_suffix(".tmp")
        with temp.open("w") as out:
            json.dump(self.data, out, indent=2)
            out.flush()
            os.fsync(out.fileno())
        os.replace(temp, self.path)

    def mark(self, name):
        if name not in self.data:
            self.put(name, time.time())


def wallet(binary, directory, *args):
    result = subprocess.check_output([binary, directory, *args], text=True)
    return json.loads(result)


def wallet_rows(directory, sql, args):
    with sqlite3.connect(directory.joinpath("wallet.sqlite").resolve().as_uri() + "?mode=ro", uri=True) as db:
        return db.execute(sql, args).fetchall()


def evm_tx(w3, account, journal, label, operation, depth=1):
    if label not in journal.data:
        head = w3.eth.get_block("latest")
        tip = min(10_000_000, max(1_000_000, w3.eth.max_priority_fee))
        if 2 * head.baseFeePerGas + tip > MAX_FEE:
            raise RuntimeError("Sepolia fee exceeds the experiment's gas budget")
        gas = operation.estimate_gas({"from": account.address}) * 12 // 10
        if w3.eth.get_balance(account.address) < gas * MAX_FEE:
            raise RuntimeError(f"insufficient gas reserve for {label}")
        tx = operation.build_transaction({"from": account.address, "chainId": SEPOLIA, "gas": gas,
                                         "nonce": w3.eth.get_transaction_count(account.address, "pending"),
                                         "maxFeePerGas": MAX_FEE, "maxPriorityFeePerGas": tip})
        signed = account.sign_transaction(tx)
        journal.put(label, {"txid": Web3.to_hex(signed.hash), "raw": Web3.to_hex(signed.raw_transaction),
                            "submitted_at": time.time()})
    saved = journal.data[label]
    try:
        w3.eth.get_transaction(saved["txid"])
    except TransactionNotFound:
        txid = w3.eth.send_raw_transaction(bytes.fromhex(saved["raw"][2:]))
        if Web3.to_hex(txid) != saved["txid"]:
            raise RuntimeError(f"transaction hash mismatch for {label}")
    return wait_depth(w3, saved["txid"], depth)


def wait_depth(w3, txid, depth):
    end = time.monotonic() + 900
    while time.monotonic() < end:
        try:
            receipt = w3.eth.get_transaction_receipt(txid)
            if w3.eth.block_number >= receipt.blockNumber + depth - 1:
                if w3.eth.get_block(receipt.blockNumber).hash == receipt.blockHash:
                    if receipt.status != 1:
                        raise RuntimeError(f"Sepolia transaction reverted: {txid}")
                    return receipt
        except TransactionNotFound:
            pass
        time.sleep(3)
    raise TimeoutError(f"timed out confirming {txid}; resume the same journal")


def shielded_leg(binary, state, recipient, journal):
    maker, user = state / "zec-maker", state / "zec-user"
    if "zec_txid" not in journal.data:
        # The wallet stores the transaction at preparation. Recover that exact tx after a restart.
        matches = wallet_rows(maker, "SELECT DISTINCT t.txid FROM transactions t JOIN sent_notes s "
                              "ON s.transaction_id=t.id_tx WHERE s.to_address=? AND s.value=?", (recipient, PAYOUT_ZAT))
        if len(matches) > 1:
            raise RuntimeError("ambiguous outgoing payment in this order's maker wallet")
        txid = (matches[0][0][::-1].hex() if matches else
                wallet(binary, maker, "prepare", recipient, str(PAYOUT_ZAT))["txid"])
        journal.put("zec_txid", txid)
    txid = journal.data["zec_txid"]
    wire_txid = bytes.fromhex(txid)[::-1]
    def receipt():
        status = wallet(binary, user, "status")
        rows = wallet_rows(user, "SELECT t.mined_height, SUM(r.value), MAX(b.height) "
                           "FROM transactions t JOIN v_received_outputs r ON r.transaction_id=t.id_tx "
                           "CROSS JOIN (SELECT MAX(height) AS height FROM blocks) b "
                           "WHERE t.txid=? AND r.pool!=0 AND r.is_change=0 GROUP BY t.mined_height", (wire_txid,))
        if rows:
            height, amount, tip = rows[0]
            if amount != PAYOUT_ZAT:
                raise RuntimeError("recipient wallet decrypted a different payment amount")
            if height and tip and tip >= height + 1 and status["spendable_zat"] >= PAYOUT_ZAT:
                return {"txid": txid, "height": height, "wallet_scanned_height": tip, "received_zat": amount,
                        "spendable_zat": status["spendable_zat"]}
    result = receipt()
    if result is None:
        journal.mark("zec_broadcast_started_at")
        # Rebroadcasting identical signed bytes cannot pay the recipient a second time.
        wallet(binary, maker, "broadcast", txid)
        end = time.monotonic() + 3600
        while time.monotonic() < end:
            result = receipt()
            if result:
                break
            time.sleep(4)
    if result is None:
        raise TimeoutError("shielded payment still awaiting two confirmations")
    journal.mark("wallet_spendable_at")
    return result


def run(args, w3):
    state = args.state.resolve(strict=True)
    owner = w3.eth.account.from_key((state / "sepolia-faucet-only.key").read_bytes())
    if owner.address != (state / "sepolia.address").read_text().strip():
        raise ValueError("gas key and public funding address differ")
    if w3.eth.chain_id != SEPOLIA or lightwallet("GetLightdInfo", {})["chainName"] != "test":
        raise ValueError("both public test networks must match")
    zec_maker, zec_user = (wallet(args.wallet_binary, state / role, "status") for role in ("zec-maker", "zec-user"))
    balance = w3.eth.get_balance(owner.address)
    readiness = {"sepolia_gas_wei": balance, "maker_spendable_zat": zec_maker["spendable_zat"],
                 "gas_target_wei": ETH_RESERVE, "maker_target_zat": PAYOUT_ZAT + 50_000}
    if not args.broadcast:
        return readiness
    seal = read_seal(args.ciphertext, args.seal_report)
    journal = Journal(state / "order.json")
    if not journal.data and (balance < ETH_RESERVE or readiness["maker_spendable_zat"] < readiness["maker_target_zat"]):
        raise RuntimeError(f"dedicated wallets need faucet funding: {readiness}")
    maker_key = state / "sepolia-maker-test-only.key"
    if not maker_key.exists():
        with maker_key.open("xb") as out:
            out.write(w3.eth.account.create().key)
    maker = w3.eth.account.from_key(maker_key.read_bytes()).address
    recipient = zec_user["address"]
    identity = [owner.address, maker, zec_maker["address"], recipient, seal["compressed_credential"]]
    if "identity" in journal.data and journal.data["identity"] != identity:
        raise ValueError("journal belongs to a different order")
    if "identity" not in journal.data:
        if zec_user["total_zat"] or recipient == zec_maker["address"]:
            raise ValueError("use a fresh, separate shielded recipient for each trial")
        journal.put("identity", identity)
    if "expiry" not in journal.data:
        journal.put("expiry", w3.eth.get_block("latest").timestamp + 86400)
    subprocess.run(["forge", "build", "--quiet"], cwd=CRYPTO, check=True)
    token_factory, escrow_factory = artifact(w3, "TestToken"), artifact(w3, "FlowBLocalEscrow")
    def send(label, operation, depth=1):
        return evm_tx(w3, owner, journal, label, operation, depth)
    token = w3.eth.contract(address=send("token", token_factory.constructor()).contractAddress, abi=token_factory.abi)
    domain = int.from_bytes(Web3.keccak(bytes.fromhex(seal["compressed_credential"])), "big") % SCALAR
    receiver = int.from_bytes(Web3.keccak(text=recipient), "big") % SCALAR
    constructor = escrow_factory.constructor(token.address, maker, owner.address, True, AMOUNT,
                                             journal.data["expiry"], [receiver, PAYOUT_ZAT, domain], [0] * 24)
    escrow = w3.eth.contract(address=send("escrow", constructor).contractAddress, abi=escrow_factory.abi)
    send("mint", token.functions.mint(owner.address, AMOUNT))
    send("approve", token.functions.approve(escrow.address, AMOUNT))
    credential = keys.PublicKey.from_compressed_bytes(bytes.fromhex(seal["compressed_credential"])).to_checksum_address()
    funding = send("fund", escrow.functions.fund(credential))
    if "transfer" not in journal.data:
        journal.mark("transfer_started_at")
        journal.put("transfer", transfer(args.ciphertext, args.mbps))
    wait_depth(w3, journal.data["fund"]["txid"], 3)
    if "zec_txid" not in journal.data:
        if (escrow.functions.state().call(), escrow.functions.credential().call(),
                token.functions.balanceOf(escrow.address).call()) != (1, credential, AMOUNT):
            raise RuntimeError("escrow is not funded with this order's asset and signing credential")
        if w3.eth.get_block("latest").timestamp + 7200 >= journal.data["expiry"]:
            raise RuntimeError("test escrow has insufficient claim time remaining for a new shielded payout")
    zec_receipt = shielded_leg(args.wallet_binary, state, recipient, journal)
    zec_blocks = confirmed_transaction(zec_receipt["height"], zec_receipt["txid"], require_ironwood=False)
    digest = escrow.functions.claimDigest().call()
    opened, signed = sign_claim(args.ciphertext, seal, digest, state / "live-claim.json")
    sig = bytes.fromhex(signed["signature"])
    claim = send("claim", escrow.functions.claimWithSignature(signed["v"], sig[:32], sig[32:]), 3)
    journal.mark("both_confirmed_at")
    if (escrow.functions.state().call(), token.functions.balanceOf(maker).call(),
            token.functions.balanceOf(escrow.address).call()) != (2, AMOUNT, 0):
        raise RuntimeError("unexpected custody or settlement after claim")
    start = journal.data["fund"]["submitted_at"]
    return {"synthetic_witness": True, "full_size_proof_of_correct_encryption": False, "shielded_payment": zec_receipt,
            "fund_tx": journal.data["fund"]["txid"], "claim_tx": Web3.to_hex(claim.transactionHash),
            "sepolia_chain_id": SEPOLIA, "fund_block": funding.blockNumber, "claim_block": claim.blockNumber,
            "fund_gas": funding.gasUsed, "claim_gas": claim.gasUsed, "claim_calldata_bytes": len(w3.eth.get_transaction(claim.transactionHash).input),
            "token_contract": token.address, "escrow_contract": escrow.address, "credited_test_token_units": AMOUNT,
            "transfer": journal.data["transfer"], "zcash_blocks": zec_blocks, "credential_verified": opened["credential_verified"],
            "encrypt_seconds_before_funding": seal["encrypt_seconds"], "decrypt_seconds": opened["decrypt_seconds"],
            "decrypt_setup_seconds": opened["setup_seconds"],
            "fund_to_transfer_start_seconds": (journal.data["transfer_started_at"] - start
                                               if "transfer_started_at" in journal.data else None),
            "zec_broadcast_to_wallet_spendable_seconds": journal.data["wallet_spendable_at"] - journal.data["zec_broadcast_started_at"],
            "fund_to_wallet_spendable_seconds": journal.data["wallet_spendable_at"] - start,
            "fund_to_both_confirmed_seconds": journal.data["both_confirmed_at"] - start}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state", required=True, type=Path, help="dedicated directory for one faucet-funded order")
    parser.add_argument("--wallet-binary", required=True, type=Path, help="flow_b_testnet_wallet example")
    parser.add_argument("--sepolia-rpc", default=ETH_RPC)
    parser.add_argument("--ciphertext", type=Path)
    parser.add_argument("--seal-report", type=Path)
    parser.add_argument("--mbps", type=float, default=100)
    parser.add_argument("--broadcast", action="store_true", help="execute on Sepolia and Zcash testnet")
    args = parser.parse_args()
    if args.broadcast and not (args.ciphertext and args.seal_report):
        parser.error("--broadcast needs --ciphertext and --seal-report")
    os.umask(0o077)
    w3 = Web3(Web3.HTTPProvider(args.sepolia_rpc, request_kwargs={"timeout": 30}))
    with (args.state / "live.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        print(json.dumps(run(args, w3), indent=2), flush=True)


if __name__ == "__main__":
    main()
