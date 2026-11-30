use std::io::{self, Write};
use std::time::Duration;

use alloy_primitives::{Address, B256, Bytes, U256, address};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use zecswap_chain::evm::railgun::{Signed, Status};
use zecswap_chain::evm::{PrivateKeySigner, Settlement};
use zecswap_cli::store::Store;

use super::{Cli, MakerApi, Network, RUN, RelayerApi, Run, SWAP, Session, prepare_swap, user};

const SEPOLIA: u64 = 11_155_111;
const CONTRACT: Address = address!("62ce626c5a30528b8ee33145d491785082a6cf8a");
const TOKEN: Address = address!("64c4a5cb09fe0b706d4cf24dc0a45fff275d727c");

#[derive(Serialize, Deserialize)]
pub(super) struct WalletFunding {
    account: Address,
    authorized_swap: Option<B256>,
    pending: Option<PendingCall>,
}

#[derive(Serialize, Deserialize)]
struct PendingCall {
    step: Step,
    raw: Bytes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Step {
    Approve,
    Open,
}

pub(super) async fn fund(cli: &Cli, ctx: &mut Session, units: u32) -> Result<()> {
    ensure!(units > 0, "choose a positive tUSD amount");
    ensure!(
        cli.contract == CONTRACT && cli.token == TOKEN,
        "use the Sepolia testnet contract and token"
    );
    let key: PrivateKeySigner = std::env::var("USER_PRIVATE_KEY")
        .context("set USER_PRIVATE_KEY for your test-only Sepolia account")?
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid USER_PRIVATE_KEY"))?;
    let account = key.address();
    let chain = Settlement::connect(&cli.rpc, CONTRACT, key)?;
    ensure!(
        chain.chain_id().await? == SEPOLIA,
        "your RPC must serve Ethereum Sepolia"
    );
    let maker = MakerApi::new(cli.maker.clone())?.info().await?;
    let relayer = RelayerApi::new(cli.relayer.clone())?.terms().await?;
    ensure!(
        maker.zcash_network == Network::Testnet
            && maker.chain_id == SEPOLIA
            && maker.token == TOKEN
            && maker.contract == CONTRACT
            && maker.reverse_enabled,
        "maker does not serve this Sepolia reverse swap"
    );
    ensure!(
        relayer.chain_id == SEPOLIA && relayer.contract == CONTRACT,
        "settlement relayer serves another deployment"
    );

    let mut run = ctx.store.load::<Run>(RUN)?.unwrap_or_default();
    if let Some(wallet) = &run.direct {
        ensure!(
            wallet.account == account,
            "use the original funding account {}",
            wallet.account
        );
        ensure!(
            run.units == units,
            "the saved swap is for {} base units",
            run.units
        );
    } else {
        ensure!(
            ctx.store.load::<super::ReverseSwap>(SWAP)?.is_none()
                && run.calls.is_none()
                && run.funding.is_none(),
            "this wallet directory already has a Railgun-funded reverse swap"
        );
        ensure!(
            chain.token_balance(TOKEN, account).await? >= u128::from(units),
            "insufficient public tUSD in {account}"
        );
        ensure!(
            !chain.eth_balance(account).await?.is_zero(),
            "send Sepolia ETH to {account} for gas"
        );
        run.direct = Some(WalletFunding {
            account,
            authorized_swap: None,
            pending: None,
        });
        run.units = units;
        ctx.store.save(RUN, &run)?;
    }
    let user = user(cli, &ctx.store.seed()?)?;
    let swap = prepare_swap(ctx, &user, units, maker.maker, &mut run).await?;
    if chain.swap_state(swap.swap_id).await?.is_some() {
        let state = user.state(&swap).await?;
        println!(
            "Escrow {} already exists ({:?}). Use veylor-reverse status to check progress.",
            swap.swap_id, state.stage
        );
        return Ok(());
    }

    let amount = swap.quote.terms.amount;
    ensure!(
        chain.token_balance(TOKEN, account).await? >= amount,
        "insufficient public tUSD in {account}"
    );
    let wallet = run
        .direct
        .as_mut()
        .context("missing wallet funding record")?;
    match wallet.authorized_swap {
        Some(id) => ensure!(
            id == swap.swap_id,
            "the saved authorization is for another swap"
        ),
        None => {
            let deposit = swap.quote.terms.deposit_zat;
            println!(
                "Pay {}.{:06} tUSD from {account} on Sepolia, plus ETH for gas.",
                amount / 1_000_000,
                amount % 1_000_000
            );
            println!(
                "Receive {}.{:08} TAZ before the Zcash sweep fee.",
                deposit / 100_000_000,
                deposit % 100_000_000
            );
            println!(
                "Swap contract: {CONTRACT}\nFunding deadline (Unix time): {}",
                swap.quote.funding_deadline
            );
            println!(
                "If refunded, the tokens go to your Railgun wallet: {}",
                user.refund_address()
            );
            print!("Type fund to approve this swap: ");
            io::stdout().flush()?;
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            ensure!(answer.trim() == "fund", "stopped before funding");
            wallet.authorized_swap = Some(swap.swap_id);
            ctx.store.save(RUN, &run)?;
        }
    }
    let pending = run
        .direct
        .as_ref()
        .and_then(|w| w.pending.as_ref())
        .map(|p| p.step);
    let [approval, _] = user.funding_calls(&swap).await?;
    let allowance = chain.token_allowance(TOKEN, account).await?;
    if pending == Some(Step::Approve) || (pending.is_none() && allowance < U256::from(amount)) {
        send(
            &chain,
            account,
            &ctx.store,
            &mut run,
            Step::Approve,
            approval,
        )
        .await?;
    }
    ensure!(
        chain.token_allowance(TOKEN, account).await? >= U256::from(amount),
        "escrow allowance is below the quoted amount"
    );
    let [_, open] = user.funding_calls(&swap).await?;
    send(&chain, account, &ctx.store, &mut run, Step::Open, open).await?;
    user.state(&swap).await?;
    println!("Escrow funded. Run veylor-reverse settle to receive your shielded TAZ.");
    Ok(())
}

async fn send(
    chain: &Settlement,
    account: Address,
    store: &Store,
    run: &mut Run,
    step: Step,
    (to, data): (Address, Vec<u8>),
) -> Result<()> {
    let wallet = run
        .direct
        .as_mut()
        .context("missing wallet funding record")?;
    let tx = match &wallet.pending {
        Some(pending) => {
            ensure!(
                pending.step == step,
                "another wallet transaction is pending"
            );
            let tx = Signed::from_raw(pending.raw.clone(), chain.chain_id().await?)
                .context("invalid saved transaction")?;
            ensure!(
                tx.signer() == Some(account) && tx.call() == Some((to, 0, data.into())),
                "saved transaction does not match the expected wallet call"
            );
            tx
        }
        None => {
            let tx = chain.sign_account_call(to, data).await?;
            wallet.pending = Some(PendingCall {
                step,
                raw: tx.raw.clone(),
            });
            store.save(RUN, run)?;
            tx
        }
    };
    println!("{step:?} transaction: {}", tx.hash);
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        match chain.transaction_status(tx.hash).await? {
            Status::Mined { succeeded } => {
                run.direct.as_mut().unwrap().pending = None;
                if succeeded && !run.funding_txs.contains(&tx.hash) {
                    run.funding_txs.push(tx.hash);
                }
                store.save(RUN, run)?;
                ensure!(
                    succeeded,
                    "transaction reverted; check the wallet and retry before the funding deadline"
                );
                return Ok(());
            }
            Status::Unknown if chain.nonce_taken(tx.nonce, 2).await? => {
                run.direct.as_mut().unwrap().pending = None;
                store.save(RUN, run)?;
                bail!(
                    "wallet nonce was used by another transaction; check status and rerun to resume"
                );
            }
            Status::Unknown => {
                chain.rebroadcast(&tx).await?;
            }
            Status::Pending => {}
        }
        ensure!(
            Instant::now() < deadline,
            "still waiting for {}; rerun fund-from-wallet with the same amount to resume",
            tx.hash
        );
        sleep(Duration::from_secs(4)).await;
    }
}

#[cfg(test)]
mod tests;
