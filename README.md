<p align="center">
  <a href="https://veylor.cash">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="docs/images/veylor-wordmark-dark.svg">
      <img src="docs/images/veylor-wordmark-light.svg" alt="Veylor" width="340">
    </picture>
  </a>
</p>


Swap shielded ZEC for USDC on Ethereum, and back, without trusting the other side. Your ZEC never
leaves Zcash's shielded pool, your USDC lands in your private [Railgun](https://railgun.org)
balance, and no Ethereum account of yours appears on-chain. Nobody holds the funds in between:
every swap either completes or unwinds.

In beta on Ethereum mainnet, and not yet externally audited. The live contract, since 2026-11-30,
is [`0x5c02d1b77993ff53d65fe55e181957f2f9aa2a55`](https://etherscan.io/address/0x5c02d1b77993ff53d65fe55e181957f2f9aa2a55).
The Sepolia testnet runs the same contract, with shorter windows, at
[`0x62ce626c5a30528b8ee33145d491785082a6cf8a`](https://sepolia.etherscan.io/address/0x62ce626c5a30528b8ee33145d491785082a6cf8a).
The [Veylor](https://veylor.cash) wallet runs the user's side.

## How it works

The ZEC goes to a fresh shielded address whose spend key is split in two: the maker holds one
half, `e`, and you hold the other, `z`. Spending the ZEC takes both. The maker's USDC waits in an
Ethereum contract that knows only the public points of the two halves, `E = e·G` and `Z = z·G` on
the Pallas curve.

The contract pays whichever side reveals its half, once it checks the half against its point.
Revealing a half is also what hands the other side the ZEC:

- **You reveal `z`** to claim. The USDC is shielded into the Railgun note you chose before the
  swap opened, and the maker adds `z` to `e` and takes the ZEC.
- **The maker reveals `e`** to cancel or refund. Its USDC goes back to it, and your wallet adds
  `e` to `z` and takes your ZEC back.

Once one half is revealed the swap is settled, so every swap ends one of these two ways.

### A swap, step by step

1. **Quote.** The maker quotes a price and proves it knows `e` without revealing it. You answer
   with `Z`, a proof you know `z`, and the Railgun note your USDC must be paid to.
2. **Open.** Before you send anything, the maker locks the USDC in the contract under `E`, `Z`,
   two deadlines (`t0` and `t1`) and your payout note.
3. **Check and pay.** Your wallet reads the swap back from Ethereum, waits until two blocks sit
   on top of it, and sends the ZEC to the joint address only if every term matches.
4. **Ready.** Once the ZEC has 2 confirmations, the maker calls `ready()`, giving up its right to
   cancel.
5. **Claim.** A relayer sends your claim, which reveals `z`, through Flashbots Protect, so `z`
   stays out of the public mempool until it is mined. Then the relayer shields the USDC into your
   note, keeping the fee you signed for, so you never need ETH.
6. **Settle.** With `z` public, the maker spends the ZEC.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/swap-flow-dark.png">
  <img alt="Sequence diagram of a ZEC to USDC swap between you (Veylor), Zcash, the Ethereum contract and the maker, in thirteen steps from quote to the maker spending the ZEC" src="docs/images/swap-flow-light.png">
</picture>

A wallet can also hand its claim to the relayer early, for the relayer to send the moment the
claim's window opens, so you can close the app; the relayer holds `z` until then. Hand it over
only once the swap is ready: until then the maker may cancel, and its `e` with your `z` would let
the relayer alone spend the deposit.

### Who may act, and when

The deadlines cut every swap into windows, and in each only one side may reveal. No reveal can be
raced, and one held up in the mempool still lands any time before its window closes.

| | Until `t0` | `t0` to `t1` | `t1` to `t1` + 24 h | After that |
|---|---|---|---|---|
| **Not ready** | The maker may cancel | You may claim | The maker may refund | You may claim |
| **Ready** | You may claim | You may claim | The maker may refund | You may claim |

The maker can make a swap ready only before `t0`. On mainnet the contract refuses to open a swap
that leaves less than an hour before `t0`, or between `t0` and `t1`, and the maker's refund window
lasts 24 hours (an hour on the testnet).

### When something goes wrong

| What happens | How it ends |
|---|---|
| You don't pay, or pay too little | The maker cancels before `t0`, and any ZEC you sent comes back |
| The maker goes quiet after you pay | You claim without it from `t0` |
| You haven't claimed by `t1` | The maker refunds and your ZEC comes back; if it hasn't within 24 hours, you may claim again |
| Railgun sends the payout back | It returns to the swap's own vault, and you can shield it again |

## More in the docs

| Doc | What it covers |
|---|---|
| [Reverse flow](docs/reverse-flow.md) | USDC to ZEC: you escrow USDC straight from Railgun, the maker sends ZEC to the joint address, you confirm it arrived, and the maker reveals its half to take the USDC |
| [Deposits](docs/deposits.md) | Public USDC taken at a wallet's own deposit addresses and shielded into its Railgun balance |
| [Railgun sends](docs/railgun-sends.md) | Private sends and withdrawals the relayer broadcasts for wallets with no ETH |

## Repository layout

This repo is the protocol and your side of it: the contracts, and everything a wallet builds on.
The maker and the relayer are services, and their code is not here. Your wallet doesn't take
their word for anything: it checks every term against the contract before it pays.

| Path | What it is |
|---|---|
| `contracts` | Foundry: `ZecSwap.sol`, the swaps; `ShieldVault.sol`, each swap's Railgun payout vault; `Deposits.sol`, deposit addresses' USDC into Railgun; `Pallas.sol`, the curve check |
| `crates/zecswap-core` | The split key: joint account, proofs of knowledge, seed-derived shares, and signing Zcash spends (PCZTs) with `±(e + z)` |
| `crates/zecswap-chain` | Zcash light wallet (sync, joint accounts, sweeps) and the Ethereum contract client |
| `crates/zecswap-railgun` | Railgun keys, `0zk` addresses and the shield notes payouts go to, checked against Railgun's own engine |
| `crates/zecswap-client` | The user's side, step by step, in both directions: the reference wallets follow |
| `crates/zecswap-api` | The maker's and relayer's HTTP APIs, as wallets speak them |
| `crates/zecswap-jni` | The Android bindings, built as `libzecswap.so` |
| `crates/zecswap-cli` | A testnet wallet and swap CLI |
| `crates/zecswap-sim` | Whole swaps, both ways, a wallet's deposits and its Zcash wallet, simulated from one seed: the real client against a simulated chain, maker, relayer and lightwalletd |

## Build and test

You need Rust (pinned in `rust-toolchain.toml`) and [Foundry](https://getfoundry.sh).

```sh
(cd contracts && forge build && forge test)   # build the contracts, then their stateful invariants and known answers
cargo test --workspace                        # the swap and deposit simulation, the audit's cases, and known answers from Railgun's engine, ethers and the RFC
ZECSWAP_SIM_SEEDS=0..2000 cargo test -p zecswap-sim every_   # hunt: each seed is one whole swap each way, a wallet's deposits and a Zcash wallet's errands, under its own faults
cargo test --locked -p zecswap-sim --test swaps reverse_wallet_recovers_on_the_canonical_chains -- --exact   # all 320 reverse wallet recovery schedules
cargo test --locked -p zecswap-sim --test swaps overlapping_relayer_requests_settle_once -- --exact   # all 24 order, retry and restart combinations
cargo build --release -p zecswap-core --example evm_vectors
(cd contracts && FOUNDRY_PROFILE=ffi forge test)   # Pallas.sol fuzzed against the Rust implementation
```

Pull requests run the locked Rust workspace, the contract invariants and the Rust/Solidity
differential tests. The recovery campaign checks both chains through claim or refund and a mined
Zcash sweep. The relayer campaign checks which transfers settle when requests overlap. Both
campaigns use simulated services. Set `ZECSWAP_SIM_SEEDS` to a single seed to replay a case.

A testnet wallet, to try the user's side. Its 24 recovery words open the same ZEC, Railgun wallet
and deposit addresses in Veylor, and Veylor's words open them here. Add `--json` to any command for
one JSON document on stdout.

```sh
cargo run -p zecswap-cli -- --data-dir .testnet/user init             # new words, prints the address to fund
cargo run -p zecswap-cli -- --data-dir .testnet/user init --restore --birthday 4600000 < words.txt
cargo run -p zecswap-cli -- --data-dir .testnet/user backup           # prints the 24 words and the swap key branch
cargo run -p zecswap-cli -- --data-dir .testnet/user receive --amount 0.5   # a zcash: link and QR, then waits
cargo run -p zecswap-cli -- --data-dir .testnet/user status
cargo run -p zecswap-cli -- --data-dir .testnet/user swap --quote     # ZEC for USDC: the terms, nothing paid
cargo run -p zecswap-cli -- --data-dir .testnet/user swap --relayer …  # runs or resumes one; --status explains it
cargo run -p zecswap-cli -- --data-dir .testnet/user reverse --relayer …   # USDC for ZEC; --refund asks for the USDC back
cargo run -p zecswap-cli -- --data-dir .testnet/user swap --relayer … --to 0zk1…   # the USDC to someone else's Railgun wallet
cargo run -p zecswap-cli -- --data-dir .testnet/user reverse --relayer … --to utest1…  # the ZEC to someone else's address
cargo run -p zecswap-cli -- --data-dir .testnet/user deposit --wait   # an ethereum: link and QR, then shields what arrives
```

## Deploying the contract

Deploy the contract with `contracts/script/Deploy.s.sol`, on mainnet with
`scripts/deploy-contract.sh`. On Sepolia, whose repricing `forge script` misjudges, send the
creation with `cast send --create` at the node's gas estimate.

## License

Apache-2.0: see [`LICENSE`](LICENSE).
