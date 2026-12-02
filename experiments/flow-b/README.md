# How long would Ethereum USDC → shielded ZEC take with Flow B?

## What we learned

- **The full-size order took longer than the reported 5–6 minute bridge experience.** In one funded trial with a 100 Mbps loopback transfer, the customer could spend 0.01 TAZ **14 min 19 s** after Ethereum funding submission. The maker's claim for 100 test dollars reached three Sepolia confirmations at **32 min 48 s**. Encryption had already taken **12 min 19 s** before funding. A direct comparison on the same testnets would require a matched Veylor trial. [Measurements and public receipts](full-testnet-result.json)
- **The large transfer happens off-chain.** Sovright's full BN254 configuration produced **8,483,999,110 bytes (7.90 GiB)** for this order. The download alone took **11 min 19 s** at 100 Mbps. The Ethereum claim carried **100 bytes** of calldata. The earlier 83-second replay used the reduced 4.61 MiB configuration and assumed instant delivery. The report preserves the full file's SHA-256. A new run generates a fresh order key and ciphertext. [Parameter sets](https://github.com/sovright/zcash-praxis/blob/22f9cf2b0835ccd618b40782d621ee35e5f0fa08/README.md#L137) · [Praxis paper](https://eprint.iacr.org/2026/2971)
- **The test driver enforced payment before decryption.** The recipient wallet verified the actual shielded transfer and two confirmations. The driver then supplied a witness that already existed when the order was created. A trustless swap needs the maker to prove that the agreed amount reached this order's shielded address on the confirmed Zcash chain. Before paying, the maker also needs to verify that the full-size ciphertext encrypts the escrow's claim key under that condition. Both checks remain open. [Funded runner](testnet_live.py) · [Upstream implementation status](https://github.com/sovright/zcash-praxis/blob/22f9cf2b0835ccd618b40782d621ee35e5f0fa08/README.md#L308)
- **A customer could close the wallet after funding and publishing the encrypted order.** In the proposed flow, the maker verifies the escrow and bundle, pays ZEC, and builds the payment proof independently of the recipient. The maker or a service can use that proof to recover the order key and sign the claim. Any relayer can submit the signature, and the escrow pays the fixed maker. If the maker has sent ZEC and the claim misses expiry, the customer can receive both the ZEC and the escrow refund. A second relayer can retry before expiry. [Flow B proposal](https://github.com/sovright/zcash-praxis/issues/1) · [Escrow claim and refund](crypto/evm/FlowBLocalEscrow.sol)

The current flow funds an Ethereum escrow, pays ZEC to a joint address, gets a wallet-signed Ethereum `Ready`, waits four more Ethereum blocks, claims USDC and then sweeps ZEC home. Flow B pays the wallet's own shielded address immediately after the maker verifies the funded escrow and the bundle. The customer can spend the payment at their usual Zcash depth while the maker gathers evidence and claims USDC. [Veylor reverse protocol](../../docs/reverse-flow.md) · [Wallet confirmation policy](https://github.com/ChinmayGopal931/veylor/blob/9051e19eae32ea67bf4994162803e73bb67e3ebb/rust/src/wallet/private_usd/deployment.rs#L342) · [Sovright Flow B proposal](https://github.com/sovright/zcash-praxis/issues/1)

## Full-size public testnet experiment

The full-size runner encrypts a fresh secp256k1 claim key with randomized Praxis under `Params::main_bn254()`. It checks the canonical ciphertext length, opens the ciphertext with the research fixture witness, verifies that the recovered key matches the funded order and signs the Ethereum contract's claim digest. The bounded upstream `ZVP2` wrapper cannot yet produce its pre-payment proof at this size. The native full-size fixture models a pairing calculation with a known witness. A recipient wallet can check its own real note, but that check still runs outside the encryption condition. [Upstream wrapper scope](https://github.com/sovright/zcash-praxis/blob/22f9cf2b0835ccd618b40782d621ee35e5f0fa08/README.md#L308) · [Upstream fixture](https://github.com/sovright/zcash-praxis/blob/22f9cf2b0835ccd618b40782d621ee35e5f0fa08/crates/praxis-ironwood/src/groth16_2chain.rs#L481)

The funded runner deploys a six-decimal test token and an escrow on Sepolia. After funding is included, a sender and receiver stream the full ciphertext over HTTP at 100 decimal Mbps on loopback, independently hash every byte and check the hashes agree. The receiver discards the download to avoid a second 7.90 GiB disk copy. Decryption uses the identical file on disk. Once delivery completes and the funding has three confirmations, the maker broadcasts 0.01 TAZ. The separate recipient wallet scans for the exact transaction and amount, and checks spendability at two Zcash confirmations. Only then does the driver use the fixture witness. Ethereum receives a signature and pays the maker 100 test dollars. [Wallet](../../crates/zecswap-cli/examples/flow_b_testnet_wallet.rs) · [Funded runner](testnet_live.py)

On December 2, 2026, a fresh order on an Apple M1 Pro with 16 GiB RAM used eight Rayon threads for release-mode Praxis. The Zcash wallet helper used the Rust dev profile. The funding clock starts after token and escrow deployment, minting, approval and ciphertext generation. It includes waiting for funding inclusion, the full transfer, preparing and broadcasting the shielded payment, and wallet scanning. [Sepolia funding](https://eth-sepolia.blockscout.com/tx/0xf14069a6eabebdf8fd3d3b2eb284dfbfb0a361e92d22dcedea323b2d82b240a5)

| Measurement | Wall time |
|---|---:|
| Set up the full encryption parameters | 18.34 s |
| Encrypt the credential and write the complete file | 739.28 s |
| Transfer 8,483,999,110 bytes at 100 Mbps | 678.74 s |
| Start of Zcash broadcast to wallet spendability at two confirmations | 92.15 s |
| Sepolia funding submission to wallet spendability | 859.05 s |
| Set up decryption, then recover and check the credential | 15.08 s + 1,061.26 s |
| Sepolia claim submission to three confirmations | 30.10 s |
| Sepolia funding submission to both confirmation targets | 1,968.41 s |

The recipient wallet decrypted the 1,000,000-zat payment in block 4,688,970 and showed it spendable at height 4,688,971. The transaction was 9,166 bytes and cost 10,000 zat. Sepolia executed a 100-byte signature claim for 153,909 gas and credited the maker 100 test dollars. Resuming the completed order reused the original payment and claim. [Zcash transaction](https://api.testnet.cipherscan.app/api/tx/7db5be9ee0845e38caf64c81496e9917be174c02196665362c3f76d41dbb0845) · [Sepolia claim](https://eth-sepolia.blockscout.com/tx/0x0b31d31dc4cbe60c095a46e76fd04d6da5e2a030c5105a25426876de092c8a74)

A second transfer of the same file after settlement took **67.88 s at 1 Gbps** on loopback. The SHA-256 matched the 100 Mbps trial. This second measurement covers transfer alone.

To reproduce the off-chain work for one new order, build the release binary and reserve space for one 8.5 GB artifact. Transferring this file takes about 11 min 19 s at a sustained 100 Mbps. `open` prints timing and credential verification results. Its optional stdin accepts a single hex claim digest.

```sh
out=$(mktemp -d)
export RAYON_NUM_THREADS=8
cargo +stable build --release --locked --manifest-path experiments/flow-b/crypto/Cargo.toml
core=experiments/flow-b/crypto/target/release/full_ciphertext
"$core" seal "$out/order.zcpx" > "$out/seal.json"
python3 experiments/flow-b/transfer_ciphertext.py "$out/order.zcpx" --mbps 100
"$core" open "$out/order.zcpx" "$(jq -r .compressed_credential "$out/seal.json")" < /dev/null
```

The public dry-run command below accepts `--full-ciphertext FILE --seal-report FILE`. For a funded trial, initialize two fresh testnet Zcash wallets and a dedicated Sepolia gas account in a private directory. Each order uses its own state directory and encrypted credential.

```sh
mkdir -p "$HOME/.local/share/veylor/flow-b-testnet"
state=$(mktemp -d "$HOME/.local/share/veylor/flow-b-testnet/order.XXXXXXXX")
cargo build --locked -p zecswap-cli --bin zecswap-cli --example flow_b_testnet_wallet
for role in zec-maker zec-user; do
  target/debug/zecswap-cli --network testnet --data-dir "$state/$role" init
done
uv run --with web3==7.6.0 python - "$state" <<'PY'
from eth_account import Account
from pathlib import Path
import os, sys
os.umask(0o077)
folder, account = Path(sys.argv[1]), Account.create()
with (folder / "sepolia-faucet-only.key").open("xb") as key:
    key.write(account.key)
with (folder / "sepolia.address").open("x") as address:
    address.write(account.address + "\n")
print(account.address)
PY
```

Fund the first shielded address with 0.02 TAZ and the Sepolia address with 0.002 Sepolia ETH at this trial's gas budget. The second shielded address receives the measured payment. Check readiness before broadcasting. Reusing the same state resumes the same order and preserves its original timestamps and transactions.

```sh
uv run --script experiments/flow-b/testnet_live.py --state "$state" \
  --wallet-binary target/debug/examples/flow_b_testnet_wallet
uv run --script experiments/flow-b/testnet_live.py --state "$state" \
  --wallet-binary target/debug/examples/flow_b_testnet_wallet \
  --ciphertext "$out/order.zcpx" --seal-report "$out/seal.json" --broadcast
```

## Reduced-parameter timing replay

Seconds from the start of funding preparation. Each p95 is the time by which 95% of sampled starts reached the milestone. Paired savings compare matching starts before taking the median.

| Milestone, ETH 3 / ZEC 2 | Veylor median / p95 | Praxis median / p95 | Median paired saving |
|---|---:|---:|---:|
| Customer can spend ZEC | 190 / 293 | 83 / 162 | 103 |
| Maker's USDC claim is included | 140 / 218 | 90 / 167 | 60 |
| Customer and maker both reach their confirmation policy | 191 / 297 | 114 / 191 | 74 |

| ETH / ZEC confirmations | Customer median, Veylor → Praxis | Both confirmed median, Veylor → Praxis |
|---|---:|---:|
| 2 / 2 | 178 → 71 s | 178 → 90 s |
| 3 / 2 | 190 → 83 s | 191 → 114 s |
| 3 / 3 | 241 → 108 s | 241 → 139 s |

The 1,800 Ethereum headers and 851 Zcash headers overlap from 12:12 to 18:10 UTC on December 1, 2026. Capture verifies consecutive heights and parent hashes. The replay draws uniform start times with replacement from the first 75% of this interval, reserving the tail for completion. Each transaction qualifies for the first block strictly after submission. Inclusion counts as confirmation one. These are overlapping trials on one six-hour window. [Header fixture](block-times.json) · [Capture script](capture_blocks.py)

The warm profile charges 8.52 s to build the bundle before funding, 0.70 s for the maker to check it after funding confirms, 1.45 s for local shielded payment preparation and submission in both flows, and 0.23 s for fixture decryption and signing after payment reaches depth. Bundle transfer, Railgun funding preparation, mobile wallet scans, polling, relayer queues, and Veylor's sweep preparation have zero modeled delay. The maker can prebuild its ZEC payment during Ethereum confirmations. The CLI accepts overrides for residual delays and proof depth. The cold Praxis profile puts spendable ZEC at 127 s at ETH 3 / ZEC 2. If the maker instead needs another two minutes after ZEC confirmation, wallet time stays at 83 s and both sides complete at 234 s versus Veylor's 191 s.

## What ran locally

- Two independent Veylor SQLite wallets ran against an in-memory post-NU7 lightwalletd and ledger. A maker with one synthetic inventory note paid **0.75 shielded ZEC**. The recipient saw the note at one confirmation, could spend all 0.75 at two, and signed an onward **0.70 ZEC** payment with its own key. The ledger verified both serialized Ironwood transactions. Each had two actions and was 9,166 bytes. Six runs passed. Warm maker payment preparation and proving took a median 1.42 s over five runs. The extra onward spend checks custody and is outside the swap timing. [Wallet example](../../crates/zecswap-sim/examples/flow_b_wallet.rs)
- A loopback Anvil escrow held 100 test USDC. In the combined run it registered the public credential, confirmed funding, checked the encrypted bundle and ran the wallet payment. Then the driver allowed decryption with the upstream fixture witness. A relayer submitted an order-specific ECDSA signature, and the escrow paid the fixed maker in **63,922 gas**. The off-chain bundle was 4,831,019 bytes (4.61 MiB). Six warm orders followed a first order with an empty CRS cache. That first bundle took 52.34 s to construct. [Settlement runner](run_evm.py) · [Pinned research implementation](https://github.com/sovright/zcash-praxis/blob/22f9cf2b0835ccd618b40782d621ee35e5f0fa08/crates/praxis-ironwood/src/solana_alpenglow.rs#L1253)
- The Ethereum-only alternative checked a real BN254 Groth16 proof against a separately posted **synthetic checkpoint**. Median proving time over nine runs was **0.163 s**. Posting the checkpoint took 46,255 gas and the proof claim took **334,499 gas**. With one additional Ethereum checkpoint inclusion, the replay gives 73 s to spendable ZEC, 92 s to maker credit and 116 s until both sides confirm. [Research payment circuit](https://github.com/sovright/zcash-praxis/blob/22f9cf2b0835ccd618b40782d621ee35e5f0fa08/crates/praxis-ironwood/src/trustless_circuit.rs#L470) · [Local escrow](crypto/evm/FlowBLocalEscrow.sol)

**The open problem is binding the claim to the actual payment.** The wallet sends a real shielded transaction on a local ledger. The Praxis prototype constructs its pairing witness when the lock is created. The driver controls when that witness may be used. The direct Groth16 fixture also has its own recipient, synthetic tree, checkpoint and deterministic research setup. Neither fixture authenticates the wallet's actual transaction, recipient, order or confirmation depth across chains. The full-size parameter set from the paper has different costs. [Fixture construction](https://github.com/sovright/zcash-praxis/blob/22f9cf2b0835ccd618b40782d621ee35e5f0fa08/crates/praxis-ironwood/src/arch_a_we.rs#L232) · [Praxis paper](https://eprint.iacr.org/2026/2971)

**The refund test exposes a different recovery outcome.** Both local escrows rejected early refunds, invalid claims, and repeat settlement. When the claim missed expiry, the refund returned the USDC to the depositor. Once direct ZEC has reached the user's own wallet, that refund leaves the maker out the ZEC. Veylor's joint-note design gives the maker a recovery path when the reverse escrow refunds. [Existing refund protocol](../../docs/reverse-flow.md) · [Local measurements and receipts](measurements.json)

## Reduced-parameter public testnet dry run

On December 2, 2026, the runner read an existing Ironwood transaction from Zcash testnet at height 4,688,845, retrieved its raw bytes and checked that the next block referenced its inclusion block. The two block timestamps were 47 seconds apart. A public observer sees the transaction and its shielded actions. Verifying the intended recipient and amount requires additional payment evidence.

A public Sepolia node executed the PoC with `eth_simulateV1` against block 12,258,467. In virtual blocks it created the test token and escrow, funded the order, and checked the signature made using the reduced Praxis fixture. The maker received 100 test tokens in simulated state, the escrow balance reached zero and the claim used 153,926 gas. The node discarded these changes. The Zcash observation and Sepolia signature exercise independent parts of the flow. The signature still uses the witness constructed with the demo bundle. [Recorded result](testnet-result.json) · [Runner](testnet_dry_run.py) · [Ethereum simulation RPC](https://geth.ethereum.org/docs/interacting-with-geth/rpc/ns-eth#eth-simulatev1)

With the release benchmark built as below, replay this test using `grpcurl`, Foundry and uv. Omitting `--sepolia-block` selects the latest Sepolia block. Supply `--zcash-height` and `--zcash-txid` to inspect a different confirmed Ironwood transaction.

```sh
uv run --script experiments/flow-b/testnet_dry_run.py --sepolia-block 12258467
```

The funded experiment above measures a newly created order and its own shielded payment. Trustless settlement also requires a witness derived from this order's payment to the correct shielded address for the agreed amount on the confirmed Zcash chain. [Witness construction in the prototype](https://github.com/sovright/zcash-praxis/blob/22f9cf2b0835ccd618b40782d621ee35e5f0fa08/crates/praxis-ironwood/src/solana_alpenglow.rs#L1274)

## Reproduce

From the repository root, run the replay offline with Python 3.9+.

```sh
python3 experiments/flow-b/timing.py
python3 experiments/flow-b/timing.py --profile direct-proof --confirmations 3/2
python3 experiments/flow-b/timing.py --profile praxis-cold --confirmations 3/2
python3 experiments/flow-b/timing.py --confirmations 3/2 --proof-seconds 120.23 --format json
python3 -B -m unittest discover -s experiments/flow-b -p 'test_timing.py'
```

For the combined local experiment, use Rust, Foundry (`forge`, `anvil`, Solidity 0.8.28) and uv. The research crate has its own lockfile and pins Sovright's PR revision. Shell commands below use a default Cargo target directory and a fresh temporary CRS cache. The first build downloads dependencies. Anvil and the wallet simulator supply their own test accounts and balances.

```sh
flow_b_tmp=$(mktemp -d)
export PRAXIS_CRS_CACHE_DIR="$flow_b_tmp/crs" RAYON_NUM_THREADS=8
cargo +stable build --release --locked --manifest-path experiments/flow-b/crypto/Cargo.toml
cargo build --locked --profile test -p zecswap-sim --example flow_b_wallet
bench=experiments/flow-b/crypto/target/release/flow-b-bench
"$bench" payment 9 > "$flow_b_tmp/payment.json"
"$bench" praxis 7 > "$flow_b_tmp/praxis.json"
uv run --script experiments/flow-b/run_evm.py "$flow_b_tmp/payment.json" \
  --wallet-demo "$PWD/target/debug/examples/flow_b_wallet"
```

The recorded measurements come from an Apple M1 Pro with 16 GiB RAM. Anvil mines on demand, and the local Zcash ledger explicitly advances heights. The replay supplies elapsed block time. Run `python3 experiments/flow-b/capture_blocks.py` to refetch the same public headers with curl and grpcurl.
