# How long would Ethereum USDC → shielded ZEC take with Flow B?

With Veylor's three Ethereum confirmations and two Zcash confirmations, the replay puts spendable ZEC at **83 seconds with warm Praxis and 190 seconds with Veylor**. Comparing both at each of the same 2,000 start times, the median saving was **103 seconds**. Both sides reached their respective confirmation depths 74 seconds earlier at the median paired start. A user of the existing bridge reported 5–6 minutes end to end. This experiment measures local components and models block waits. The live duration of Flow B remains unknown.

The current flow funds an Ethereum escrow, pays ZEC to a joint address, gets a wallet-signed Ethereum `Ready`, waits four more Ethereum blocks, claims USDC and then sweeps ZEC home. Flow B pays the wallet's own shielded address immediately after the maker verifies the funded escrow and the bundle. The customer can spend the payment at their usual Zcash depth while the maker gathers evidence and claims USDC. [Veylor reverse protocol](../../docs/reverse-flow.md) · [Wallet confirmation policy](https://github.com/ChinmayGopal931/veylor/blob/9051e19eae32ea67bf4994162803e73bb67e3ebb/rust/src/wallet/private_usd/deployment.rs#L342) · [Sovright Flow B proposal](https://github.com/sovright/zcash-praxis/issues/1)

## Timing replay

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

## Public testnet dry run

On December 2, 2026, the runner read an existing Ironwood transaction from Zcash testnet at height 4,688,845, retrieved its raw bytes and checked that the next block referenced its inclusion block. The two block timestamps were 47 seconds apart. A public observer sees the transaction and its shielded actions. Verifying the intended recipient and amount requires additional payment evidence.

A public Sepolia node executed the PoC with `eth_simulateV1` against block 12,258,467. In virtual blocks it created the test token and escrow, funded the order, and checked the signature made using the reduced Praxis fixture. The maker received 100 test tokens in simulated state, the escrow balance reached zero and the claim used 153,926 gas. The node discarded these changes. The Zcash observation and Sepolia signature exercise independent parts of the flow. The signature still uses the witness constructed with the demo bundle. [Recorded result](testnet-result.json) · [Runner](testnet_dry_run.py) · [Ethereum simulation RPC](https://geth.ethereum.org/docs/interacting-with-geth/rpc/ns-eth#eth-simulatev1)

With the release benchmark built as below, replay this test using `grpcurl`, Foundry and uv. Omitting `--sepolia-block` selects the latest Sepolia block. Supply `--zcash-height` and `--zcash-txid` to inspect a different confirmed Ironwood transaction.

```sh
uv run --script experiments/flow-b/testnet_dry_run.py --sepolia-block 12258467
```

To measure a new swap's elapsed time, both parties would use faucet-funded wallets, transfer the per-order bundle between separate clients and broadcast the funding, shielded payment and claim. The funded trial can measure transfer, inclusion and confirmation time. A trial of trustless settlement also requires a witness derived from this order's payment to the correct shielded address for the agreed amount on the confirmed Zcash chain. The pinned Flow B prototype supplies a synthetic witness and limits bundled ciphertexts to 256 MiB. [Witness construction](https://github.com/sovright/zcash-praxis/blob/22f9cf2b0835ccd618b40782d621ee35e5f0fa08/crates/praxis-ironwood/src/solana_alpenglow.rs#L1274) · [Upstream scope](https://github.com/sovright/zcash-praxis/blob/22f9cf2b0835ccd618b40782d621ee35e5f0fa08/README.md#L308)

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
