# /// script
# requires-python = ">=3.10"
# dependencies = ["web3==7.6.0"]
# ///
"""Exercise both Ethereum claim paths on a fresh loopback-only Anvil chain."""

import argparse
import json
from pathlib import Path
import socket
import subprocess
import time

from eth_keys import keys
from web3 import Web3
from web3.exceptions import ContractLogicError


CRYPTO = Path(__file__).resolve().parent / "crypto"
BENCH = CRYPTO / "target/release/flow-b-bench"
GENESIS = 1_796_130_000
AMOUNT = 100_000_000
ZERO = "0x" + "00" * 20


def local_node():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    process = subprocess.Popen([
        "anvil", "--silent", "--host", "127.0.0.1", "--port", str(port),
        "--chain-id", "31337", "--timestamp", str(GENESIS),
    ], stdout=subprocess.DEVNULL)
    return process, Web3(Web3.HTTPProvider(f"http://127.0.0.1:{port}", request_kwargs={"timeout": 5}))


def rpc(w3, method, args):
    result = w3.provider.make_request(method, args)
    if "error" in result:
        raise RuntimeError(result["error"])
    return result["result"]


def transact(w3, operation, sender):
    tx = operation.transact({"from": sender, "gas": 5_000_000})
    receipt = w3.eth.wait_for_transaction_receipt(tx, timeout=15)
    if receipt.status != 1:
        raise RuntimeError(f"{operation} reverted in {tx.hex()}")
    return receipt


def deploy(w3, name, sender, *args):
    artifact = json.loads((CRYPTO / "out" / f"{name}.sol" / f"{name}.json").read_text())
    factory = w3.eth.contract(abi=artifact["abi"], bytecode=artifact["bytecode"]["object"])
    receipt = transact(w3, factory.constructor(*args), sender)
    return w3.eth.contract(address=receipt.contractAddress, abi=artifact["abi"])


def rejects(operation, sender):
    try:
        operation.call({"from": sender})
    except ContractLogicError:
        return
    raise RuntimeError(f"{operation} unexpectedly accepted")


def equal(actual, expected, label):
    if actual != expected:
        raise RuntimeError(f"{label}: expected {expected}, got {actual}")


def restore(w3, snapshot):
    equal(rpc(w3, "evm_revert", [snapshot]), True, "restore funded state")


def read_reply(session, request=None):
    if request is not None:
        session.stdin.write(request + "\n")
        session.stdin.flush()
    line = session.stdout.readline()
    if not line:
        raise RuntimeError(f"Praxis order process exited before replying (status {session.poll()})")
    return json.loads(line)


def paid_note(wallet_demo, expected_zat):
    result = subprocess.check_output([str(wallet_demo), "1"], text=True)
    sample = json.loads(result)["samples"][0]
    equal(sample["paid_zat"], expected_zat, "amount received by wallet")
    equal(sample["confirmations"], 2, "depth of user's receipt")
    equal(sample["wallet_at_depth_1"]["spendable_zat"], 0, "one-confirmation balance")
    equal(sample["wallet_at_depth_2"]["spendable_zat"], expected_zat, "two-confirmation balance")
    for name in ("payment_txid", "spend_txid"):
        equal(len(bytes.fromhex(sample[name])), 32, name)
    if sample["payment_txid"] == sample["spend_txid"]:
        raise RuntimeError("expected a separate onward wallet spend")
    return sample


def run_order(w3, token, vk, public, proof, session=None, wallet_demo=None):
    user, maker, relay, publisher = w3.eth.accounts[:4]
    receiver, min_zat, checkpoint, domain = public
    deadline = w3.eth.get_block("latest").timestamp + 3_600
    escrow = deploy(w3, "FlowBLocalEscrow", user, token.address, maker, publisher, session is not None,
                    AMOUNT, deadline, [receiver, min_zat, domain], vk)
    fn = escrow.functions
    def balance(who):
        return token.functions.balanceOf(who).call()

    before_user, before_maker = balance(user), balance(maker)
    transact(w3, token.functions.approve(escrow.address, AMOUNT), user)
    wallet = None
    if session:
        credential = keys.PublicKey.from_compressed_bytes(bytes.fromhex(read_reply(session)["compressed_credential"]))
        signer = credential.to_checksum_address()
    else:
        signer = ZERO
        claim = fn.claimWithProof(proof)
    gas = {"fund": transact(w3, fn.fund(signer), user).gasUsed}
    equal(balance(escrow.address), AMOUNT, "escrow balance after funding")
    rpc(w3, "anvil_mine", [2])
    rejects(fn.refund(), relay)
    if session:
        if read_reply(session, "verify")["wire_bytes"] <= 0:
            raise RuntimeError("empty Praxis bundle")
        rejects(fn.claimWithProof(proof), relay)
        if wallet_demo:
            wallet = paid_note(wallet_demo, min_zat)
        signature = read_reply(session, fn.claimDigest().call().hex())
        sig = bytes.fromhex(signature["signature"])
        claim = fn.claimWithSignature(signature["v"], sig[:32], sig[32:])
        rejects(fn.claimWithSignature(signature["v"], bytes(32), sig[32:]), relay)
    else:
        rejects(claim, relay)
        rejects(fn.publishCheckpoint(checkpoint), relay)
        snapshot = rpc(w3, "evm_snapshot", [])
        transact(w3, fn.publishCheckpoint(checkpoint ^ 1), publisher)
        rejects(claim, relay)
        restore(w3, snapshot)
        gas["publish_fixture_checkpoint"] = transact(w3, fn.publishCheckpoint(checkpoint), publisher).gasUsed
        rejects(fn.claimWithProof([0] * 8), relay)

    funded = rpc(w3, "evm_snapshot", [])
    gas["claim"] = transact(w3, claim, relay).gasUsed
    rpc(w3, "anvil_mine", [2])
    equal(balance(escrow.address), 0, "escrow balance after claim")
    equal(balance(maker), before_maker + AMOUNT, "fixed beneficiary credited")
    rejects(claim, relay)
    rejects(fn.refund(), relay)

    restore(w3, funded)
    rpc(w3, "evm_setNextBlockTimestamp", [deadline])
    rpc(w3, "evm_mine", [])
    rejects(claim, relay)
    gas["refund"] = transact(w3, fn.refund(), relay).gasUsed
    equal(balance(user), before_user, "expired escrow returned to depositor")
    equal(balance(maker), before_maker, "maker gets no tokens after timeout")
    rejects(claim, relay)
    rejects(fn.refund(), relay)
    return gas, wallet


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("payment_fixture", type=Path, help="JSON output of flow-b-bench payment")
    parser.add_argument("--wallet-demo", type=Path, help="flow_b_wallet binary to run between bundle verification and the signature claim")
    args = parser.parse_args()
    wallet_demo = args.wallet_demo.resolve(strict=True) if args.wallet_demo else None
    data = json.loads(args.payment_fixture.read_text())
    vk = [int(item, 16) for item in data["verifying_key"]]
    public = [int(item, 16) for item in data["eth_fixture"]["public_inputs"]]
    proof = [int(item, 16) for item in data["eth_fixture"]["proof"]]
    subprocess.run(["forge", "build", "--quiet"], cwd=CRYPTO, check=True)
    process, w3 = local_node()
    try:
        for _ in range(100):
            if process.poll() is not None:
                raise RuntimeError("Anvil exited during startup")
            if w3.is_connected():
                break
            time.sleep(0.05)
        if w3.eth.chain_id != 31337 or "anvil" not in w3.client_version.lower():
            raise RuntimeError("expected the local Anvil node")
        user = w3.eth.accounts[0]
        token = deploy(w3, "TestToken", user)
        transact(w3, token.functions.mint(user, AMOUNT), user)
        direct, _ = run_order(w3, token, vk, public, proof)
        with subprocess.Popen([str(BENCH), "order"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as session:
            try:
                praxis, wallet = run_order(w3, token, vk, public, proof, session, wallet_demo)
                equal(session.wait(timeout=10), 0, "Praxis order worker")
            finally:
                if session.poll() is None:
                    session.terminate()
        print(json.dumps({"chain_id": 31337, "client": w3.client_version,
                          "gas_used": {"direct_proof": direct, "praxis_credential": praxis},
                          "wallet_sample": wallet}, indent=2))
    finally:
        process.terminate()
        process.wait(timeout=10)


if __name__ == "__main__":
    main()
