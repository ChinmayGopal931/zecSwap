mod direct;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use alloy_primitives::{Address, B256, Bytes};
use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use zcash_address::ZcashAddress;
use zecswap_api::Network;
use zecswap_api::reverse::Funding;
use zecswap_chain::evm::{Settlement, Stage};
use zecswap_chain::zcash::{AccountUuid, Prover, TxId, Wallet, connect};
use zecswap_cli::Session;
use zecswap_cli::store::Store;
use zecswap_client::reverse::{ReverseSwap, ReverseUser};
use zecswap_client::{MakerApi, RelayerApi};

const SWAP: &str = "reverse-swap.json";
const RUN: &str = "reverse-run.json";
const POLL: Duration = Duration::from_secs(20);

#[derive(Parser)]
#[command(about = "Swap Sepolia tUSD from a public account or Railgun for shielded TAZ")]
struct Cli {
    #[arg(long, env = "ZECSWAP_CLI_DIR")]
    data_dir: PathBuf,
    #[arg(long, env = "ZECSWAP_MAKER_URL")]
    maker: String,
    #[arg(long, env = "ZECSWAP_RELAYER_URL")]
    relayer: String,
    #[arg(long, env = "EVM_RPC_URL")]
    rpc: String,
    #[arg(long, env = "ZECSWAP_CONTRACT")]
    contract: Address,
    #[arg(long, env = "ZECSWAP_TOKEN")]
    token: Address,
    /// The most a refund payout's relayer may keep, in token base units.
    #[arg(long, default_value_t = 500_000)]
    max_refund_fee: u128,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Fund a reverse swap directly from the Sepolia account in USER_PRIVATE_KEY.
    FundFromWallet {
        /// tUSD base units (5,000,000 = 5 tUSD).
        #[arg(long)]
        units: u32,
    },
    /// Quotes, accepts, imports the joint account and writes the calls the Railgun proof must bind.
    Prepare {
        #[arg(long)]
        units: u32,
        #[arg(long, default_value_t = 250_000)]
        max_funding_fee: u128,
        #[arg(long)]
        out: PathBuf,
    },
    /// Saves the proved Relay Adapt transaction, then hands it to the relayer.
    Submit {
        #[arg(long)]
        funding: PathBuf,
    },
    /// Waits for escrow and the ZEC deposit, authorizes ready, then sweeps the ZEC home.
    Settle,
    /// Asks the relayer to refund the escrow to the committed Railgun note.
    Refund,
    /// Prints the saved swap's public state.
    Status,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Call {
    to: Address,
    data: Bytes,
}

#[derive(Serialize, Deserialize, Default)]
struct Run {
    #[serde(default)]
    direct: Option<direct::WalletFunding>,
    units: u32,
    joint_account: Option<AccountUuid>,
    calls: Option<Vec<Call>>,
    funding_fee: Option<String>,
    relay_adapt: Option<Address>,
    funding: Option<Call>,
    #[serde(default)]
    funding_txs: Vec<B256>,
    home: Option<String>,
    sweep: Option<[u8; 32]>,
    gross_zat: Option<u64>,
    sweep_fee_zat: Option<u64>,
    #[serde(default)]
    finished: bool,
}

fn user(cli: &Cli, seed: &[u8]) -> Result<ReverseUser> {
    Ok(ReverseUser::new(
        seed,
        seed,
        Network::Testnet,
        Settlement::read_only(&cli.rpc, cli.contract)?,
        MakerApi::new(cli.maker.clone())?,
        RelayerApi::new(cli.relayer.clone())?,
        cli.token,
        cli.max_refund_fee,
    ))
}

fn transfer(to: Address, amount: u128) -> Bytes {
    let mut data = vec![0xa9, 0x05, 0x9c, 0xbb];
    data.extend_from_slice(&[0u8; 12]);
    data.extend_from_slice(to.as_slice());
    data.extend_from_slice(&[0u8; 16]);
    data.extend_from_slice(&amount.to_be_bytes());
    data.into()
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let network = Network::Testnet;
    ensure!(
        cli.data_dir.join("seed").exists(),
        "no wallet in the data dir; run zecswap-cli init"
    );
    // Serialize reverse commands that update the same wallet journal.
    let _lock = if matches!(cli.command, Command::Status) {
        None
    } else {
        let lock = std::fs::File::create(cli.data_dir.join("reverse.lock"))?;
        lock.try_lock()
            .context("another reverse command is using this wallet")?;
        Some(lock)
    };
    let mut ctx = Session {
        network,
        store: Store::new(&cli.data_dir),
        wallet: Wallet::open(cli.data_dir.join("wallet.sqlite"), network.zcash())?,
        client: connect(network.lightwalletd())
            .await
            .context("connecting to lightwalletd")?,
        prover: Arc::new(Prover::default()),
    };
    match &cli.command {
        Command::FundFromWallet { units } => direct::fund(&cli, &mut ctx, *units).await,
        Command::Prepare {
            units,
            max_funding_fee,
            out,
        } => prepare(&cli, &mut ctx, *units, *max_funding_fee, out).await,
        Command::Submit { funding } => submit(&cli, &mut ctx, funding).await,
        Command::Settle => settle(&cli, &mut ctx).await,
        Command::Refund => refund(&cli, &mut ctx).await,
        Command::Status => status(&cli, &mut ctx).await,
    }
}

fn load(ctx: &Session) -> Result<(ReverseSwap, Run)> {
    let swap = ctx
        .store
        .load::<ReverseSwap>(SWAP)?
        .context("no reverse swap saved; run prepare")?;
    let run = ctx.store.load::<Run>(RUN)?.unwrap_or_default();
    Ok((swap, run))
}

async fn prepare(
    cli: &Cli,
    ctx: &mut Session,
    units: u32,
    max_fee: u128,
    out: &PathBuf,
) -> Result<()> {
    let seed = ctx.store.seed()?;
    let user = user(cli, &seed)?;
    let terms = RelayerApi::new(cli.relayer.clone())?.terms().await?;
    let funding = terms
        .reverse_funding
        .clone()
        .context("the relayer offers no sponsored reverse funding")?;
    ensure!(
        terms.contract == cli.contract && funding.token == cli.token,
        "the relayer serves another deployment"
    );
    ensure!(
        funding.fee <= max_fee,
        "funding fee {} exceeds the limit {max_fee}",
        funding.fee
    );
    let mut run = ctx.store.load::<Run>(RUN)?.unwrap_or_default();
    ensure!(
        run.funding.is_none(),
        "a funding transaction is already saved; run submit or settle"
    );
    ensure!(
        run.direct.is_none(),
        "this swap is funded from a public wallet"
    );
    let swap = prepare_swap(ctx, &user, units, funding.maker, &mut run).await?;
    let [approve, open] = user.funding_calls(&swap).await?;
    let calls = vec![
        Call {
            to: approve.0,
            data: approve.1.into(),
        },
        Call {
            to: open.0,
            data: open.1.into(),
        },
        Call {
            to: cli.token,
            data: transfer(terms.relayer, funding.fee),
        },
    ];
    run.calls = Some(calls.clone());
    run.funding_fee = Some(funding.fee.to_string());
    run.relay_adapt = Some(funding.relay_adapt);
    ctx.store.save(RUN, &run)?;
    let request = serde_json::json!({
        "swapId": swap.swap_id,
        "chainId": swap.quote.terms.chain_id,
        "token": cli.token,
        "amount": swap.quote.terms.amount.to_string(),
        "fee": funding.fee.to_string(),
        "relayAdapt": funding.relay_adapt,
        "relayer": terms.relayer,
        "depositZat": swap.quote.terms.deposit_zat,
        "fundingDeadline": swap.quote.funding_deadline,
        "readyDeadline": swap.quote.ready_deadline,
        "refundAfter": swap.quote.refund_after,
        "calls": calls,
    });
    std::fs::write(out, serde_json::to_vec_pretty(&request)?)?;
    println!("reverse swap #{} accepted: {}", swap.index, swap.swap_id);
    println!(
        "  escrow {} token base units for {} zat; fund by {}, ready by {}, refundable from {}",
        swap.quote.terms.amount,
        swap.quote.terms.deposit_zat,
        swap.quote.funding_deadline,
        swap.quote.ready_deadline,
        swap.quote.refund_after
    );
    Ok(())
}

async fn prepare_swap(
    ctx: &mut Session,
    user: &ReverseUser,
    units: u32,
    maker: Address,
    run: &mut Run,
) -> Result<ReverseSwap> {
    let mut swap = match ctx.store.load::<ReverseSwap>(SWAP)? {
        Some(swap) => {
            println!("resuming reverse swap #{}", swap.index);
            swap
        }
        None => {
            let index = ctx.store.reserve_swap_index()?;
            let swap = user.quote(index, units).await?;
            ctx.store.save(SWAP, &swap)?;
            swap
        }
    };
    ensure!(
        run.units == 0 || run.units == units,
        "a saved swap requested {} units",
        run.units
    );
    run.units = units;
    ensure!(
        swap.quote.terms.maker == maker,
        "funding terms name another maker"
    );
    if run.direct.is_some() {
        ensure!(
            swap.quote.terms.amount == u128::from(units),
            "the quote amount differs from the requested tUSD amount"
        );
    }
    if swap.ticket.is_none() {
        user.accept(&mut swap).await?;
        ctx.store.save(SWAP, &swap)?;
    }
    if run.joint_account.is_none() {
        let account = user
            .watch_deposit(&swap, &mut ctx.wallet, &mut ctx.client)
            .await?;
        run.joint_account = Some(account);
        ctx.store.save(RUN, run)?;
    }
    Ok(swap)
}

async fn submit(cli: &Cli, ctx: &mut Session, path: &PathBuf) -> Result<()> {
    let (swap, mut run) = load(ctx)?;
    ensure!(
        run.direct.is_none(),
        "this swap is funded from a public wallet"
    );
    let prepared: Call = serde_json::from_slice(&std::fs::read(path)?)?;
    ensure!(
        Some(prepared.to) == run.relay_adapt,
        "the proved transaction goes to another adapter"
    );
    match &run.funding {
        Some(saved) => ensure!(
            *saved == prepared,
            "a different funding transaction is already saved"
        ),
        None => {
            run.funding = Some(prepared.clone());
            ctx.store.save(RUN, &run)?;
        }
    }
    let sent = RelayerApi::new(cli.relayer.clone())?
        .fund_reverse(
            &Funding {
                swap_id: swap.swap_id,
                chain_id: swap.quote.terms.chain_id,
                to: prepared.to,
                data: prepared.data,
                value: 0,
            },
            swap.ticket.as_deref(),
        )
        .await?;
    if sent.transactions.is_empty() {
        println!("the relayer reports the escrow already on chain");
    }
    for tx in sent.transactions {
        println!("funding submitted in {tx}");
        if !run.funding_txs.contains(&tx) {
            run.funding_txs.push(tx);
        }
    }
    ctx.store.save(RUN, &run)?;
    Ok(())
}

async fn settle(cli: &Cli, ctx: &mut Session) -> Result<()> {
    let (mut swap, mut run) = load(ctx)?;
    if run.finished {
        println!("reverse swap #{} already finished", swap.index);
        return Ok(());
    }
    let seed = ctx.store.seed()?;
    let user = user(cli, &seed)?;
    let chain = Settlement::read_only(&cli.rpc, cli.contract)?;
    let maker = MakerApi::new(cli.maker.clone())?;
    let account = run
        .joint_account
        .context("no joint account saved; run prepare")?;
    loop {
        match user.state(&swap).await {
            Err(e) => println!("  escrow not readable yet: {e:#}"),
            Ok(state) => match state.stage {
                Stage::Claimed => break,
                Stage::Refunded => bail!("the escrow was refunded"),
                Stage::Ready => println!("  escrow ready; waiting for the maker's claim"),
                Stage::Open => {
                    let now = chain.now().await?;
                    ctx.sync().await?;
                    let funds = ctx.wallet.funds(account)?;
                    println!(
                        "  escrow open; joint account holds {} zat, {} spendable, of {} quoted",
                        funds.total, funds.spendable, swap.quote.terms.deposit_zat
                    );
                    let unsigned = swap.ready_signed_until.is_none_or(|until| now > until + 30);
                    if funds.spendable >= swap.quote.terms.deposit_zat && unsigned {
                        let store = &ctx.store;
                        let sent = user
                            .ready(&mut swap, &mut ctx.wallet, &mut ctx.client, account, |s| {
                                store.save(SWAP, s)
                            })
                            .await;
                        match sent {
                            Ok(()) => println!("  ready authorization sent to the relayer"),
                            Err(e) => println!("  ready not sent: {e:#}"),
                        }
                    }
                }
            },
        }
        if let Ok(status) = maker.reverse_status(swap.swap_id).await {
            println!(
                "  maker phase {:?}, deposit tx {:?}",
                status.phase, status.deposit_txid
            );
        }
        tokio::time::sleep(POLL).await;
    }
    println!("the maker claimed on Ethereum; its share is public");
    let key = user.receive_key(&swap).await?;
    let txid = match run.sweep.map(TxId::from_bytes) {
        Some(txid) if !ctx.wallet.is_expired(txid)? => txid,
        _ => {
            ctx.sync_until(|ctx| {
                let funds = ctx.wallet.funds(account)?;
                Ok(funds.total > 0 && funds.spendable == funds.total)
            })
            .await?;
            let gross = ctx.wallet.funds(account)?.total;
            let main = ctx.account()?;
            let home_text = ctx.wallet.fresh_address(main)?;
            let home: ZcashAddress = home_text.parse()?;
            let fee = ctx.wallet.sweep_fee(account, &home)?;
            let txid = ctx.wallet.sweep(&ctx.prover, account, &key, &home)?;
            run.sweep = Some(*txid.as_ref());
            run.home = Some(home_text);
            run.gross_zat = Some(gross);
            run.sweep_fee_zat = Some(fee);
            ctx.store.save(RUN, &run)?;
            println!("sweeping {gross} zat home with a fee of {fee} zat");
            txid
        }
    };
    if !ctx.wallet.is_mined(txid)? {
        ctx.broadcast(txid).await?;
    }
    println!("sweep sent in {txid}; waiting for it to be mined");
    ctx.sync_until(|ctx| Ok(ctx.wallet.is_mined(txid)? || ctx.wallet.is_expired(txid)?))
        .await?;
    ensure!(
        ctx.wallet.is_mined(txid)?,
        "the sweep {txid} expired unmined: run settle again"
    );
    run.finished = true;
    ctx.store.save(RUN, &run)?;
    let funds = ctx.wallet.funds(ctx.account()?)?;
    println!(
        "received; sweep {txid} mined, {} zat gross less {} zat fee",
        run.gross_zat.unwrap_or_default(),
        run.sweep_fee_zat.unwrap_or_default()
    );
    println!(
        "wallet total {} zat, spendable {} zat",
        funds.total, funds.spendable
    );
    Ok(())
}

async fn refund(cli: &Cli, ctx: &mut Session) -> Result<()> {
    let (mut swap, _) = load(ctx)?;
    let seed = ctx.store.seed()?;
    let user = user(cli, &seed)?;
    let store = &ctx.store;
    user.refund(&mut swap, |s| store.save(SWAP, s)).await?;
    println!("refund requested for {}", swap.swap_id);
    Ok(())
}

async fn status(cli: &Cli, ctx: &mut Session) -> Result<()> {
    let (swap, run) = load(ctx)?;
    let seed = ctx.store.seed()?;
    let user = user(cli, &seed)?;
    println!("reverse swap #{}: {}", swap.index, swap.swap_id);
    println!("  funding transactions: {:?}", run.funding_txs);
    match user.state(&swap).await {
        Ok(state) => println!(
            "  escrow stage {:?}, amount {}, t0 {}, t1 {}",
            state.stage, state.amount, state.t0, state.t1
        ),
        Err(e) => println!("  escrow: {e:#}"),
    }
    if let Ok(status) = MakerApi::new(cli.maker.clone())?
        .reverse_status(swap.swap_id)
        .await
    {
        println!(
            "  maker phase {:?}, deposit tx {:?}",
            status.phase, status.deposit_txid
        );
    }
    if let Some(sweep) = run.sweep.map(TxId::from_bytes) {
        println!("  sweep {sweep}, finished {}", run.finished);
    }
    Ok(())
}
