# Testnet round-trip CLI

Use the public `zecswap-cli` to send testnet ZEC (TAZ) to your Railgun balance on Ethereum Sepolia. The companion `veylor-reverse` and `fund.cjs` spend that balance to receive shielded TAZ back. Use a fresh test wallet and one active swap per direction.

## Build

Start at the repository root. This example uses the bridge APIs at revision `2470b7cf535185e837bfe5af5e641ea2c964a23f`, Rust 1.92.0 and Node.js 22.

```bash
set -euo pipefail
umask 077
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

Follow the [public testnet quickstart](https://docs.veylor.cash/quickstart/) to export the network settings, create the CLI wallet and fund its Orchard address with TAZ. Keep the wallet directory and all swap state between commands. On a new wallet, record a Sepolia block **before** receiving the first payout so the Railgun scanner can find the note.

```bash
block=$(curl -fsS -H 'Content-Type: application/json' \
  --data '{"jsonrpc":"2.0","id":1,"method":"eth_blockNumber","params":[]}' \
  "$EVM_RPC_URL" | jq -er .result)
export RAILGUN_CREATION_BLOCK=$(printf '%d' "$block")
export RAILGUN_ARTIFACTS="$ZECSWAP_CLI_DIR/railgun-artifacts"
mkdir -p "$RAILGUN_ARTIFACTS"
```

For the same size as this trial, preview a forward quote for `units=2000000` and check the spendable TAZ, opening fee and relayer terms. Run the quickstart’s shielded swap **once** with that unit count. On a resumed wallet, use a start block at or before the first payout. The balance reader reports whether the received tUSD is spendable.

```bash
node examples/testnet-roundtrip/fund.cjs balance
```

## Spend the payout and receive TAZ

These commands authorize one sponsored reverse swap. The first builds the Railgun proof locally and submits it. Its defaults cap the funding fee at 0.25 tUSD (`MAX_FUNDING_FEE=250000`) and the complete token debit at 1.30 tUSD (`MAX_REVERSE_DEBIT=1300000`). The second watches escrow and the wallet’s joint Zcash account, authorizes settlement once the full deposit is spendable, and sweeps the TAZ home after the maker claims. A mined sweep is the completion signal.

```bash
export RAILGUN_WAIT_SECONDS=5400
node examples/testnet-roundtrip/fund.cjs fund 1000000
"$REVERSE_BIN" settle
```

Use `"$REVERSE_BIN" status` to inspect an existing reverse swap. After an interrupted funding submission, keep the same wallet directory and retry the saved funding transaction. Rerun `settle` to continue watching a funded swap. For a refund, check the saved swap and its on-chain state first. [Bridge API and recovery rules](https://docs.veylor.cash/api/#reverse-api-reference)
