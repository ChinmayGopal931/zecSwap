use std::fmt;
use std::time::Duration;

use alloy_primitives::{Address, B256};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use zecswap_api::Network;
use zecswap_api::relayer::ShieldDeposit;
use zecswap_chain::evm::Settlement;
use zecswap_client::{Deposit, DepositDeployment, Depositor, FeeCap, RelayerApi};

use crate::DEPOSIT_LOCK;
use crate::show::{self, Ask, USD_DECIMALS};
use crate::store::Store;

const PENDING: &str = "deposit.json";
const ARRIVAL_POLL: Duration = Duration::from_secs(15);

pub struct DepositArgs {
    pub relayer: String,
    pub rpc: String,
    pub contract: Address,
    pub token: Address,
    pub max_fee: u128,
    pub max_fee_bps: u32,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    index: u32,
    request: ShieldDeposit,
}

#[derive(Serialize)]
pub struct Shielded {
    index: u32,
    value: u128,
    fee: u128,
    tx: B256,
}

pub struct Drove {
    pub shielded: Vec<Shielded>,
    pub showing: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Shown {
    shielded: Vec<Shielded>,
    index: u32,
    address: Address,
    uri: String,
}

impl fmt::Display for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for shielded in &self.shielded {
            writeln!(
                f,
                "shielded {} from address #{} into this seed's Railgun wallet in {}",
                show::usd(shielded.value - shielded.fee),
                shielded.index,
                shielded.tx
            )?;
        }
        write!(f, "deposit to {} (address #{})", self.address, self.index)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Waiting {
    held: Vec<Held>,
    min_value: u128,
    next: Address,
}

#[derive(Serialize)]
pub struct Held {
    index: u32,
    address: Address,
    balance: u128,
}

impl fmt::Display for Waiting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for held in &self.held {
            let under = match held.balance < self.min_value {
                true => format!(
                    ", under the relayer's minimum of {}",
                    show::usd(self.min_value)
                ),
                false => ", for `deposit` to shield".to_owned(),
            };
            writeln!(
                f,
                "deposit address #{} {} holds {}{under}",
                held.index,
                held.address,
                show::usd(held.balance)
            )?;
        }
        write!(f, "deposit USD to: {}", self.next)
    }
}

async fn depositor(
    seed: &crate::store::Seed,
    network: Network,
    args: DepositArgs,
) -> Result<(Depositor, u64)> {
    let chain = Settlement::read_only(&args.rpc, args.contract)?;
    let chain_id = chain.chain_id().await?;
    let deployment = DepositDeployment {
        chain_id,
        contract: args.contract,
        token: args.token,
    };
    let cap = FeeCap {
        fee: args.max_fee,
        fee_bps: args.max_fee_bps,
    };
    let relayer = RelayerApi::new(args.relayer)?;
    let wallet = Depositor::new(
        &seed.zcash,
        &seed.railgun,
        network,
        chain,
        relayer,
        deployment,
        cap,
    );
    Ok((wallet, chain_id))
}

pub async fn run(
    store: &Store,
    network: Network,
    args: DepositArgs,
    ask: Ask,
    json: bool,
) -> Result<Shown> {
    let token = args.token;
    let asked = ask
        .amount
        .as_deref()
        .map(|amount| show::parse_amount(amount, USD_DECIMALS))
        .transpose()?;
    ensure!(asked != Some(0), "ask for more than nothing");
    let (wallet, chain_id) = depositor(&store.seed()?, network, args).await?;
    let mut drove = drive(store, &wallet).await?;
    let mut uri = payment_uri(token, chain_id, wallet.address(drove.showing)?, asked);
    show::link(&uri, ask.qr.as_deref(), json)?;
    if ask.wait {
        let (index, enough) = (drove.showing, asked.unwrap_or(1));
        eprintln!("waiting for tokens at {}", wallet.address(index)?);
        while wallet
            .scan(index, 1)
            .await?
            .first()
            .context("scanned no address")?
            .balance
            < enough
        {
            tokio::time::sleep(ARRIVAL_POLL).await;
        }
        let mut more = drive(store, &wallet).await?;
        drove.shielded.append(&mut more.shielded);
        drove.showing = more.showing;
        uri = payment_uri(token, chain_id, wallet.address(drove.showing)?, asked);
    }
    Ok(Shown {
        shielded: drove.shielded,
        index: drove.showing,
        address: wallet.address(drove.showing)?,
        uri,
    })
}

pub async fn waiting(store: &Store, network: Network, args: DepositArgs) -> Result<Waiting> {
    let (wallet, _) = depositor(&store.seed()?, network, args).await?;
    let mut held = Vec::new();
    for (index, used) in wallet.recover().await? {
        if used.balance > 0 {
            held.push(Held {
                index,
                address: wallet.address(index)?,
                balance: used.balance,
            });
        }
    }
    Ok(Waiting {
        held,
        min_value: wallet.terms().await?.min_value,
        next: wallet.address(wallet.showing().await?)?,
    })
}

pub async fn drive(store: &Store, wallet: &Depositor) -> Result<Drove> {
    let _lock = store.lock(DEPOSIT_LOCK)?;
    let mut shielded = Vec::new();
    let keep = |index| {
        move |request: &ShieldDeposit| {
            let pending = Pending {
                index,
                request: request.clone(),
            };
            store.save(PENDING, &pending)
        }
    };

    if let Some(pending) = store.load::<Pending>(PENDING)? {
        eprintln!("resuming the deposit from address #{}", pending.index);
        let index = pending.index;
        let deposit = wallet
            .post_shield(index, pending.request, keep(index))
            .await?;
        shielded.push(report(index, &deposit));
        store.remove(PENDING)?;
    }
    for (index, used) in wallet.recover().await? {
        if used.balance == 0 {
            continue;
        }
        match wallet.shield(index, keep(index)).await? {
            Some(deposit) => {
                shielded.push(report(index, &deposit));
                store.remove(PENDING)?;
            }
            None => eprintln!(
                "address #{index} holds {}, under the relayer's minimum",
                show::usd(used.balance)
            ),
        }
    }
    Ok(Drove {
        shielded,
        showing: wallet.showing().await?,
    })
}

fn report(index: u32, deposit: &Deposit) -> Shielded {
    eprintln!(
        "shielded {} from address #{index} in {}",
        show::usd(deposit.shielded.value),
        deposit.tx
    );
    Shielded {
        index,
        value: deposit.shielded.value,
        fee: deposit.shielded.fee,
        tx: deposit.tx,
    }
}

fn payment_uri(token: Address, chain_id: u64, to: Address, units: Option<u128>) -> String {
    let amount = units.map_or(String::new(), |units| format!("&uint256={units}"));
    format!("ethereum:{token}@{chain_id}/transfer?address={to}{amount}")
}
