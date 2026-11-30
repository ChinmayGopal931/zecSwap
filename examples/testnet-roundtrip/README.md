# Testnet round-trip CLI

Use the public `zecswap-cli` to send testnet ZEC (TAZ) to your Railgun balance on Ethereum Sepolia. The companion `veylor-reverse` and `fund.cjs` spend that balance to receive shielded TAZ back. You can also pay from a public Sepolia account with `fund-from-wallet`. Use a fresh test wallet and one active swap per direction.

## Build

Start at the repository root. This example uses the bridge APIs at revision `2470b7cf535185e837bfe5af5e641ea2c964a23f`, Rust 1.92.0 and Node.js 22.

```bash
repo=$PWD
export CARGO_TARGET_DIR="$repo/target"
export ENGINE_DIR="$repo/crates/zecswap-railgun/engine"
export REVERSE_BIN="$CARGO_TARGET_DIR/debug/veylor-reverse"
rustup toolchain install 1.92.0 --profile minimal --no-self-update
cargo +1.92.0 build --locked -p zecswap-cli
cargo +1.92.0 build --locked --manifest-path examples/testnet-roundtrip/Cargo.toml
(cd "$ENGINE_DIR" && npm ci)
```

## Receive the forward payout

Use the **Connect to testnet** and **Preview a quote** sections of the [public quickstart](https://docs.veylor.cash/quickstart/) in this checkout to set the network variables and check the live services. For a fresh test wallet, set an absolute data directory, run `init` once, then send TAZ to the printed Orchard address. Keep the wallet directory and all swap state between commands.

```bash
export ZECSWAP_CLI_DIR="$HOME/.veylor/bridge-testnet"
cli="$CARGO_TARGET_DIR/debug/zecswap-cli"
"$cli" --network testnet init
"$cli" --network testnet status
```

Record a Sepolia block **before** receiving the first payout so the Railgun scanner can find the note.

```bash
# Replace this example with a Sepolia block number from before your first payout.
export RAILGUN_CREATION_BLOCK=12240000
export RAILGUN_ARTIFACTS="$ZECSWAP_CLI_DIR/railgun-artifacts"
mkdir -p "$RAILGUN_ARTIFACTS"
```

For the same size as this trial, preview a forward quote for `units=2000000` and check the spendable TAZ, opening fee and relayer terms. Run the shielded swap **once**. The balance reader reports whether the received tUSD is spendable. On a resumed wallet, use a start block at or before the first payout.

```bash
"$cli" --network testnet swap --units 2000000 \
  --relayer "$ZECSWAP_RELAYER_URL" --max-open-fee 20000 --max-fee 100000
node examples/testnet-roundtrip/fund.cjs balance
```

## Swap public tUSD for shielded TAZ

Create the CLI wallet and set the testnet connection variables in the [CLI guide](https://docs.veylor.cash/quickstart/). Set `USER_PRIVATE_KEY` locally for a test-only Sepolia account holding tUSD and enough Sepolia ETH for gas. The CLI uses the same wallet directory for the quote, the TAZ destination and the private refund address.

```bash
./target/debug/veylor-reverse fund-from-wallet --units 5000000
./target/debug/veylor-reverse settle
```

Review the 5 tUSD debit, quoted TAZ before the sweep fee, funding account and Railgun refund address. Type `fund` to authorize. The CLI approves the exact amount if needed, then funds escrow. Sepolia records the funding address and amount publicly. A refund goes to the CLI wallet’s 0zkUSDC balance. Save a Sepolia block number from before funding so the balance reader can find a refund.

After an interruption, rerun `fund-from-wallet` with the same directory, account and amount. Use `status` to inspect escrow and `settle` to finish a funded swap. If the quote expires before escrow opens, check for an unused token allowance and revoke it in your Ethereum wallet. Keep the wallet directory for recovery.

## Spend the payout and receive TAZ

These commands authorize one sponsored reverse swap. The first builds the Railgun proof locally and submits it. Its defaults cap the funding fee at 0.25 tUSD (`MAX_FUNDING_FEE=250000`) and the complete token debit at 1.30 tUSD (`MAX_REVERSE_DEBIT=1300000`). The second watches escrow and the wallet’s joint Zcash account, authorizes settlement once the full deposit is spendable, and sweeps the TAZ home after the maker claims. A mined sweep is the completion signal.

```bash
export RAILGUN_WAIT_SECONDS=5400
node examples/testnet-roundtrip/fund.cjs fund 1000000
"$REVERSE_BIN" settle
```

Use `"$REVERSE_BIN" status` to inspect an existing reverse swap. After an interrupted funding submission, keep the same wallet directory and retry the saved funding transaction. Rerun `settle` to continue watching a funded swap. For a refund, check the saved swap and its on-chain state first. [Bridge API and recovery rules](https://docs.veylor.cash/api/#reverse-api-reference)
