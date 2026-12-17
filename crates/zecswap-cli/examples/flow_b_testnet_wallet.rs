use std::{num::NonZeroU32, path::PathBuf, sync::Arc};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use serde_json::json;
use zcash_address::ZcashAddress;
use zecswap_api::Network;
use zecswap_chain::zcash::{Prover, TxId, Wallet, connect};
use zecswap_cli::{Session, store::Store};

/// Two-confirmation shielded wallet for the public Flow B testnet experiment.
#[derive(Parser)]
struct Cli {
    dir: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Status,
    Prepare { to: ZcashAddress, zat: u64 },
    Broadcast { txid: String },
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Cli::parse();
    ensure!(
        args.dir.join("seed").is_file(),
        "expected an initialized testnet wallet"
    );
    let network = Network::Testnet;
    let wallet = Wallet::open(args.dir.join("wallet.sqlite"), network.zcash())?
        .with_confirmations(NonZeroU32::new(2).unwrap());
    let mut ctx = Session {
        network,
        store: Store::new(&args.dir),
        wallet,
        client: connect(network.lightwalletd()).await?,
        prover: Arc::new(Prover::default()),
    };
    ctx.sync().await?;
    let account = ctx.account()?;
    let result = match args.command {
        Command::Status => {
            let funds = ctx.wallet.funds(account)?;
            json!({"address": ctx.wallet.address(account)?, "total_zat": funds.total, "spendable_zat": funds.spendable})
        }
        Command::Prepare { to, zat } => {
            ensure!(
                to.to_string().starts_with("utest1"),
                "expected a shielded testnet recipient"
            );
            json!({"txid": ctx.pay(&to, zat)?.to_string()})
        }
        Command::Broadcast { txid } => {
            let id = TxId::from_hex(&txid).context("expected a 32-byte txid")?;
            ctx.broadcast(id).await?;
            json!({"txid": id.to_string()})
        }
    };
    println!("{result}");
    Ok(())
}
