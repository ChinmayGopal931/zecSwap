# /// script
# requires-python = ">=3.10"
# dependencies = ["web3==7.6.0"]
# ///
"""Observe a public Zcash testnet transaction and simulate the fixture-backed escrow on Sepolia."""

import argparse
import base64
import json
from pathlib import Path
import subprocess

import rlp
from eth_abi import encode
from eth_keys import keys
from web3 import Web3

from run_evm import AMOUNT, BENCH, CRYPTO, read_reply
from full_order import read_seal, sign_claim


SEPOLIA = 11155111
ZEC_SERVER = "testnet.zec.rocks:443"
ETH_RPC = "https://ethereum-sepolia-rpc.publicnode.com"


def lightwallet(method, params):
    raw = subprocess.check_output([
        "grpcurl", "-connect-timeout", "5", "-max-time", "25", "-d", json.dumps(params),
        ZEC_SERVER, f"cash.z.wallet.sdk.rpc.CompactTxStreamer/{method}",
    ])
    return json.loads(raw)


def display_hash(wire_hash):
    return base64.b64decode(wire_hash, validate=True)[::-1].hex()


def confirmed_transaction(height, txid, require_ironwood=True):
    info = lightwallet("GetLightdInfo", {})
    if info["chainName"] != "test" or int(info["blockHeight"]) < height + 1:
        raise ValueError("expected a testnet transaction with at least two confirmations")
    block = lightwallet("GetBlock", {"height": str(height)})
    child = lightwallet("GetBlock", {"height": str(height + 1)})
    if (int(block["height"]), int(child["height"]), child["prevHash"]) != (height, height + 1, block["hash"]):
        raise ValueError("expected consecutive blocks on Zcash testnet")
    tx = next((tx for tx in block.get("vtx", []) if display_hash(tx["txid"]) == txid), None)
    if not tx or int(tx.get("index", 0)) == 0:
        raise ValueError("the requested block does not contain the expected non-coinbase transaction")
    ironwood, orchard = len(tx.get("ironwoodActions", [])), len(tx.get("actions", []))
    if (require_ironwood and not ironwood) or not (ironwood or orchard):
        raise ValueError("missing shielded actions in the expected pool")
    raw = lightwallet("GetTransaction", {"hash": tx["txid"]})
    if int(raw["height"]) != height:
        raise ValueError("raw transaction and compact block disagree about inclusion height")
    return {"height": height, "txid": txid, "block_hash": display_hash(block["hash"]),
            "second_block_hash": display_hash(child["hash"]), "actions": ironwood + orchard,
            "ironwood_actions": ironwood, "orchard_actions": orchard,
            "raw_bytes": len(base64.b64decode(raw["data"], validate=True)),
            "block_timestamp_gap_seconds": int(child["time"]) - int(block["time"])}


def artifact(w3, name):
    data = json.loads((CRYPTO / "out" / f"{name}.sol" / f"{name}.json").read_text())
    return w3.eth.contract(abi=data["abi"], bytecode=data["bytecode"]["object"])


def create_address(sender, nonce):
    data = rlp.encode([bytes.fromhex(sender[2:]), nonce])
    return Web3.to_checksum_address(Web3.keccak(data)[-20:])


def dry_actor(label):
    return Web3.to_checksum_address(Web3.keccak(text="flow-b/sepolia-simulation/" + label)[-20:])


def simulate(w3, block_tag, ciphertext=None, seal_report=None, claim_checkpoint=None):
    if w3.eth.chain_id != SEPOLIA:
        raise ValueError("the RPC must be on Sepolia")
    base = w3.eth.get_block(block_tag)
    user, maker, relay = (dry_actor(role) for role in ("user", "maker", "relay"))
    nonce = w3.eth.get_transaction_count(user, base.number)
    token, escrow = artifact(w3, "TestToken"), artifact(w3, "FlowBLocalEscrow")
    token_at, escrow_at = create_address(user, nonce), create_address(user, nonce + 1)
    deadline, order_domain = base.timestamp + 3600, 103
    digest = Web3.keccak(encode(["uint256", "address", "address", "uint256", "uint256", "uint256"],
                                [SEPOLIA, escrow_at, maker, AMOUNT, deadline, order_domain]))

    if ciphertext:
        seal = read_seal(ciphertext, seal_report)
        opened, signed = sign_claim(ciphertext, seal, digest, claim_checkpoint)
        key = bytes.fromhex(seal["compressed_credential"])
        crypto = {"profile": seal["profile"], "raw_ciphertext_bytes": opened["wire_bytes"],
                  "encrypt_seconds": seal["encrypt_seconds"], "decrypt_seconds": opened["decrypt_seconds"],
                  "decryption_setup_seconds": opened["setup_seconds"], "credential_verified": True,
                  "full_size_proof_of_correct_encryption": False}
    else:
        with subprocess.Popen([str(BENCH), "order"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as session:
            try:
                key = bytes.fromhex(read_reply(session)["compressed_credential"])
                crypto = {"profile": "reduced-zvp2", "proof_plus_ciphertext_bytes": read_reply(session, "verify")["wire_bytes"]}
                signed = read_reply(session, digest.hex())
                if session.wait(timeout=10):
                    raise RuntimeError("Praxis fixture process failed")
            finally:
                if session.poll() is None:
                    session.terminate()
    credential = keys.PublicKey.from_compressed_bytes(key).to_checksum_address()

    def call(contract, address, method, args=(), sender=user):
        return {"from": sender, "to": address, "data": contract.encode_abi(method, args=list(args)),
                "gas": hex(500_000)}

    def create(constructor):
        tx = {"from": user, "data": constructor.data_in_transaction}
        estimate = w3.eth.estimate_gas(tx, block_identifier=base.number)
        return {**tx, "gas": hex(estimate + estimate // 10)}

    sig = bytes.fromhex(signed["signature"])
    funding = [
        create(token.constructor()),
        create(escrow.constructor(token_at, maker, user, True, AMOUNT, deadline,
                                  [1, 75_000_000, order_domain], [0] * 24)),
        call(token, token_at, "mint", [user, AMOUNT]),
        call(token, token_at, "approve", [escrow_at, AMOUNT]),
        call(escrow, escrow_at, "fund", [credential]),
        call(token, token_at, "balanceOf", [escrow_at]),
    ]
    claims = [
        call(escrow, escrow_at, "claimDigest"),
        call(escrow, escrow_at, "claimWithSignature", [signed["v"], sig[:32], sig[32:]], relay),
        call(token, token_at, "balanceOf", [maker]),
        call(token, token_at, "balanceOf", [escrow_at]),
        call(escrow, escrow_at, "state"),
    ]
    blocks = [{"calls": funding}, {"calls": []}, {"calls": []}, {"calls": claims}]
    response = w3.provider.make_request("eth_simulateV1", [{"blockStateCalls": blocks, "validation": False}, hex(base.number)])
    if "error" in response:
        raise RuntimeError(response["error"])
    result = response["result"]
    if len(result) != len(blocks) or result[0]["parentHash"].lower() != Web3.to_hex(base.hash).lower():
        raise RuntimeError("simulation did not start from the selected Sepolia block")
    for height, (requested, mined) in enumerate(zip(blocks, result), base.number + 1):
        if len(requested["calls"]) != len(mined["calls"]):
            raise RuntimeError("unexpected number of simulation receipts")
        for index, receipt in enumerate(mined["calls"]):
            if int(receipt["status"], 16) != 1:
                raise RuntimeError(f"virtual block {height}, call {index + 1} reverted: {receipt.get('error')}")
    opened, settled = result[0]["calls"], result[-1]["calls"]
    if bytes.fromhex(settled[0]["returnData"][2:]) != digest:
        raise RuntimeError("contract's claim digest differs from the signed digest")
    before = int(opened[-1]["returnData"], 16)
    maker_balance, remaining, state = (int(r["returnData"], 16) for r in settled[2:])
    if (before, maker_balance, remaining, state) != (AMOUNT, AMOUNT, 0, 2):
        raise RuntimeError("unexpected escrow balance or settlement state")
    return {"method": "eth_simulateV1", "chain_id": SEPOLIA, "base_height": base.number,
            "base_hash": Web3.to_hex(base.hash), "claim_gas": int(settled[1]["gasUsed"], 16),
            "maker_credit_token_units": maker_balance, "token_decimals": 6, "escrow_remaining": remaining,
            "claim_calldata_bytes": len(bytes.fromhex(claims[1]["data"].removeprefix("0x"))),
            "synthetic_witness": True, **crypto}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zcash-height", type=int, default=4_688_845)
    parser.add_argument("--zcash-txid", default="0c5b60f02fd856606692b20c368b980f306375f53d1696ac7fac25921378f70a")
    parser.add_argument("--sepolia-rpc", default=ETH_RPC)
    parser.add_argument("--sepolia-block", type=int)
    parser.add_argument("--full-ciphertext", type=Path)
    parser.add_argument("--seal-report", type=Path, help="JSON output from full_ciphertext seal")
    parser.add_argument("--claim-checkpoint", type=Path, help="reuse a verified signature when retrying the same block")
    args = parser.parse_args()
    if bool(args.full_ciphertext) != bool(args.seal_report) or (args.claim_checkpoint and not args.full_ciphertext):
        parser.error("supply both --full-ciphertext and --seal-report for a full-ciphertext claim")
    zec = confirmed_transaction(args.zcash_height, args.zcash_txid)
    subprocess.run(["forge", "build", "--quiet"], cwd=CRYPTO, check=True)
    w3 = Web3(Web3.HTTPProvider(args.sepolia_rpc, request_kwargs={"timeout": 30}))
    eth = simulate(w3, args.sepolia_block if args.sepolia_block is not None else "latest",
                   args.full_ciphertext, args.seal_report, args.claim_checkpoint)
    print(json.dumps({"observed_zcash_testnet": zec, "simulated_sepolia": eth}, indent=2))


if __name__ == "__main__":
    main()
