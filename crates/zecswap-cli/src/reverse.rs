use std::fmt;
use std::time::Duration;

use alloy_primitives::{Address, B256};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use zcash_address::ZcashAddress;
use zecswap_api::Network;
use zecswap_chain::evm::{PrivateKeySigner, Settlement, Stage, wall_now};
use zecswap_chain::zcash::{AccountUuid, TxId};
use zecswap_client::reverse::{ReverseSwap, ReverseUser};
use zecswap_client::{MakerApi, RelayerApi, ServiceError};
use zecswap_core::SweepIntent;

use crate::show;
use crate::store::Store;
use crate::swap::Settings;
use crate::{MAX_FEE, Session, WALLET_LOCK, number, take_index};

const STATE: &str = "reverse.json";
const POLL: Duration = Duration::from_secs(15);
const READY_LEAD: u64 = 300;

pub struct ReverseArgs {
    pub settings: Settings,
    pub relayer: String,
    pub max_fee: Option<u128>,
    pub funder: Option<PrivateKeySigner>,
    pub to: Option<String>,
}

pub enum Mode {
    Run,
    Refund,
    Quote,
    Status,
}

#[derive(Clone, Serialize, Deserialize)]
struct Run {
    swap: ReverseSwap,
    accepted: bool,
    joint_account: Option<AccountUuid>,
    refund_wanted: bool,
    receive: Option<[u8; 32]>,
    swept: u64,
    #[serde(default)]
    to: Option<String>,
    max_fee: u128,
    finished: bool,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Report {
    Done(Done),
    Quote(QuoteShown),
    Status(Standing),
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Report::Done(done) => done.fmt(f),
            Report::Quote(quote) => quote.fmt(f),
            Report::Status(standing) => standing.fmt(f),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Done {
    pub swap: u32,
    pub swap_id: B256,
    pub outcome: Outcome,
}

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub enum Outcome {
    Received {
        zatoshis: u64,
        tx: String,
        to: Option<String>,
    },
    Refunded {
        usd: u128,
    },
}

impl fmt::Display for Done {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.outcome {
            Outcome::Received { zatoshis, tx, to } => write!(
                f,
                "reverse swap #{}: {} went to {} in {tx}",
                self.swap,
                show::zec(*zatoshis),
                to.as_deref().unwrap_or("this wallet")
            ),
            Outcome::Refunded { usd } => write!(
                f,
                "reverse swap #{}: refunded; {} went back to this seed's Railgun wallet, less the relayer's fee",
                self.swap,
                show::usd(*usd)
            ),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteShown {
    pub usd: u128,
    pub zatoshis: u64,
    pub fund_by: u64,
    pub t0: u64,
    pub t1: u64,
    pub maker: Address,
}

impl fmt::Display for QuoteShown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let now = wall_now();
        writeln!(
            f,
            "pay {} for {} ({} zat)",
            show::usd(self.usd),
            show::zec(self.zatoshis),
            self.zatoshis
        )?;
        writeln!(
            f,
            "fund {}; the maker pays the ZEC before t0 ({}), or the USDC can come back",
            show::when(self.fund_by, now),
            show::when(self.t0, now)
        )?;
        write!(
            f,
            "once the ZEC is confirmed, the USDC is the maker's to claim until t1 ({}); nothing was accepted or paid",
            show::when(self.t1, now)
        )
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Standing {
    pub swap: Option<u32>,
    pub swap_id: Option<B256>,
    pub stage: Option<String>,
    pub finished: bool,
    pub zatoshis_in: Option<u64>,
    pub to: Option<String>,
    pub next: String,
}

impl fmt::Display for Standing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let (Some(swap), Some(id)) = (self.swap, self.swap_id) {
            writeln!(f, "reverse swap #{swap}: {id}")?;
        }
        if let Some(stage) = &self.stage {
            writeln!(f, "stage: {stage}")?;
        }
        if let Some(to) = &self.to {
            writeln!(f, "the ZEC goes to: {to}")?;
        }
        if let Some(zatoshis) = self.zatoshis_in {
            writeln!(f, "ZEC in the swap's account: {}", show::zec(zatoshis))?;
        }
        write!(f, "{}", self.next)
    }
}

pub async fn run(ctx: &mut Session, args: ReverseArgs, mode: Mode, json: bool) -> Result<Report> {
    let Settings {
        maker,
        rpc,
        contract,
        token,
        units,
    } = args.settings;
    let seed = ctx.store.seed()?;
    let user = ReverseUser::new(
        &seed.zcash,
        &seed.railgun,
        ctx.network,
        Settlement::read_only(&rpc, contract)?,
        MakerApi::new(maker)?,
        RelayerApi::new(args.relayer)?,
        token,
        args.max_fee.unwrap_or(MAX_FEE),
    )
    .with_key_branch(ctx.store.key_branch()?);
    let funder = args
        .funder
        .map(|key| Settlement::connect(&rpc, contract, key))
        .transpose()?;
    match mode {
        Mode::Quote => Ok(Report::Quote(quote(&ctx.store, &user, units).await?)),
        Mode::Status => Ok(Report::Status(standing(ctx, &user).await?)),
        Mode::Run | Mode::Refund => {
            let refund = matches!(mode, Mode::Refund);
            let funding = Funding { funder, json };
            Ok(Report::Done(
                drive(ctx, user, &funding, units, refund, args.to, args.max_fee).await?,
            ))
        }
    }
}

pub struct Funding {
    pub funder: Option<Settlement>,
    pub json: bool,
}

async fn quote(store: &Store, user: &ReverseUser, units: u32) -> Result<QuoteShown> {
    let _lock = store.lock(WALLET_LOCK)?;
    let swap = user.quote(take_index(store)?, units).await?;
    Ok(QuoteShown {
        usd: swap.quote.terms.amount,
        zatoshis: swap.quote.terms.deposit_zat,
        fund_by: swap.quote.funding_deadline,
        t0: swap.quote.ready_deadline,
        t1: swap.quote.refund_after,
        maker: swap.quote.terms.maker,
    })
}

async fn standing(ctx: &mut Session, user: &ReverseUser) -> Result<Standing> {
    let Some(run) = load(&ctx.store)? else {
        return Ok(Standing {
            swap: None,
            swap_id: None,
            stage: None,
            finished: true,
            zatoshis_in: None,
            to: None,
            next: "no reverse swap yet: `reverse` starts one".into(),
        });
    };
    let swap = &run.swap;
    let (number, id) = (Some(number(swap.index)), Some(swap.swap_id));
    if run.finished || !user.funded(swap).await? {
        let next = match (run.finished, wall_now() < swap.quote.funding_deadline) {
            (true, _) => "finished: nothing more to do".to_owned(),
            (false, true) => format!(
                "not funded yet; `reverse` funds it, {}",
                show::when(swap.quote.funding_deadline, wall_now())
            ),
            (false, false) => "never funded, and too late to: `reverse` closes it".to_owned(),
        };
        return Ok(Standing {
            swap: number,
            swap_id: id,
            stage: None,
            finished: run.finished,
            zatoshis_in: None,
            to: run.to.clone(),
            next,
        });
    }
    let chain = user.state(swap).await?;
    let now = user.settlement().now().await?;
    let zatoshis_in = match run.joint_account {
        Some(account) => {
            ctx.sync().await?;
            Some(ctx.wallet.funds(account)?.total)
        }
        None => None,
    };
    let next = match chain.stage {
        Stage::Open if run.refund_wanted || now + READY_LEAD >= chain.t0 => {
            "unready: `reverse` asks the relayer for the USDC back".to_owned()
        }
        Stage::Open => format!(
            "waiting for the maker's {} before t0 ({}); `reverse` confirms it once it is spendable",
            show::zec(swap.quote.terms.deposit_zat),
            show::when(chain.t0, now)
        ),
        Stage::Ready if now < chain.t1 => format!(
            "the ZEC is confirmed: the maker claims the USDC by t1 ({}), which frees the ZEC for `reverse` to sweep",
            show::when(chain.t1, now)
        ),
        Stage::Ready => "t1 passed unclaimed: `reverse` asks for the USDC back".to_owned(),
        Stage::Claimed => format!(
            "the maker claimed: `reverse` sweeps the ZEC to {}",
            run.to.as_deref().unwrap_or("this wallet")
        ),
        Stage::Refunded if chain.paid_out => {
            "refunded and paid out: `reverse` closes it".to_owned()
        }
        Stage::Refunded => {
            "refunded: `reverse` asks the relayer to pay it into the Railgun wallet".to_owned()
        }
    };
    Ok(Standing {
        swap: number,
        swap_id: id,
        stage: Some(format!("{:?}", chain.stage).to_lowercase()),
        finished: false,
        zatoshis_in,
        to: run.to.clone(),
        next,
    })
}

fn load(store: &Store) -> Result<Option<Run>> {
    store
        .load::<Run>(STATE)
        .with_context(|| format!("{STATE} is another version's: rename it if its swap is finished"))
}

pub async fn drive(
    ctx: &mut Session,
    user: ReverseUser,
    funding: &Funding,
    units: u32,
    refund: bool,
    to: Option<String>,
    cap: Option<u128>,
) -> Result<Done> {
    let _lock = ctx.store.lock(WALLET_LOCK)?;
    ctx.account()?;
    let to = to.map(|to| to.trim().to_owned());
    let new_cap = cap.unwrap_or(MAX_FEE);
    let mut run = start(&ctx.store, &user, units, refund, to, ctx.network, new_cap).await?;
    let user = &user.with_max_fee(cap.unwrap_or(run.max_fee));
    if !run.accepted && run.refund_wanted {
        let asked = anyhow::anyhow!("asked back before it was accepted: nothing was paid");
        return Err(end(ctx, &mut run, asked));
    }
    if !run.accepted {
        let mut swap = run.swap.clone();
        if let Err(e) = user.accept(&mut swap).await {
            let late = wall_now() >= swap.quote.funding_deadline;
            if late || refused(&e) {
                return Err(end(ctx, &mut run, e.context("nothing was paid")));
            }
            return Err(e);
        }
        run.swap = swap;
        run.accepted = true;
        ctx.store.save(STATE, &run)?;
    }
    if run.joint_account.is_none() {
        let account = user
            .watch_deposit(&run.swap, &mut ctx.wallet, &mut ctx.client)
            .await?;
        run.joint_account = Some(account);
        ctx.store.save(STATE, &run)?;
    }
    let account = run.joint_account.context("the swap's account is saved")?;
    fund(ctx, user, funding, &mut run).await?;
    loop {
        let chain = user.state(&run.swap).await?;
        let now = user.settlement().now().await?;
        match chain.stage {
            Stage::Claimed => return receive(ctx, user, &mut run, account).await,
            Stage::Refunded if chain.paid_out && user.paid_out_deep(&run.swap).await? => {
                finish(ctx, &mut run)?;
                return Ok(done(&run.swap, Outcome::Refunded { usd: chain.amount }));
            }
            Stage::Refunded if chain.paid_out => {
                eprintln!("  refunded and paid out; waiting for the payout to settle")
            }
            Stage::Refunded => refund_now(&ctx.store, user, &mut run).await?,
            Stage::Ready if now >= chain.t1 => refund_now(&ctx.store, user, &mut run).await?,
            Stage::Ready => eprintln!("  the ZEC is confirmed; waiting for the maker to claim"),
            Stage::Open if run.refund_wanted || now + READY_LEAD >= chain.t0 => {
                refund_now(&ctx.store, user, &mut run).await?
            }
            Stage::Open => {
                ctx.sync().await?;
                let held = ctx.wallet.funds(account)?;
                let due = run.swap.quote.terms.deposit_zat;
                match held.spendable >= due {
                    true => ready(ctx, user, &mut run, account).await?,
                    false => eprintln!(
                        "  waiting for the maker's ZEC: {} of {} spendable",
                        show::zec(held.spendable),
                        show::zec(due)
                    ),
                }
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

async fn start(
    store: &Store,
    user: &ReverseUser,
    units: u32,
    refund: bool,
    to: Option<String>,
    network: Network,
    max_fee: u128,
) -> Result<Run> {
    if let Some(mut run) = load(store)?
        && !run.finished
    {
        if to.is_some() && to != run.to {
            bail!(
                "reverse swap #{} sends its ZEC to {}: finish it before sending elsewhere",
                number(run.swap.index),
                run.to.as_deref().unwrap_or("this wallet")
            );
        }
        eprintln!("resuming reverse swap #{}", number(run.swap.index));
        if refund && !run.refund_wanted {
            run.refund_wanted = true;
            store.save(STATE, &run)?;
        }
        return Ok(run);
    }
    if refund {
        bail!("no reverse swap is under way");
    }
    if let Some(to) = &to {
        SweepIntent::recipient(to, network.zcash_type()).with_context(|| {
            format!("{to} cannot take the ZEC: give a unified address with an Orchard receiver")
        })?;
    }
    let index = take_index(store)?;
    let run = Run {
        swap: user.quote(index, units).await?,
        accepted: false,
        joint_account: None,
        refund_wanted: false,
        receive: None,
        swept: 0,
        to,
        max_fee,
        finished: false,
    };
    store.save(STATE, &run)?;
    Ok(run)
}

async fn fund(
    ctx: &mut Session,
    user: &ReverseUser,
    funding: &Funding,
    run: &mut Run,
) -> Result<()> {
    let mut shown = false;
    loop {
        let (funded, now) = user.funded_by(&run.swap).await?;
        if funded {
            return Ok(());
        }
        if now > run.swap.quote.funding_deadline {
            let why = match run.refund_wanted {
                true => "asked back before it was funded: nothing was paid",
                false => "the swap was not funded by its deadline: nothing was paid",
            };
            return Err(end(ctx, run, anyhow::anyhow!(why)));
        }
        match (&funding.funder, shown) {
            _ if run.refund_wanted => {
                eprintln!("  asked back before it was funded; waiting out its funding deadline")
            }
            (Some(funder), _) => {
                let (terms, signature) = user.funding(&run.swap).await?;
                let tx = funder.fund_reverse(&terms, &signature).await?;
                eprintln!("funded with {} in {tx}", show::usd(terms.amount));
            }
            (None, false) => {
                show_calls(user, run, funding.json).await?;
                shown = true;
            }
            (None, true) => {}
        }
        tokio::time::sleep(POLL).await;
    }
}

async fn show_calls(user: &ReverseUser, run: &Run, json: bool) -> Result<()> {
    let calls = user.funding_calls(&run.swap).await?;
    let before = run.swap.quote.funding_deadline;
    match json {
        true => {
            let calls: Vec<_> = calls
                .iter()
                .map(|(to, data)| serde_json::json!({ "to": to, "data": format!("0x{}", hex::encode(data)) }))
                .collect();
            eprintln!("{}", serde_json::json!({ "fund": calls, "before": before }));
        }
        false => {
            eprintln!(
                "send these two calls, in order, from an account holding {}, {}:",
                show::usd(run.swap.quote.terms.amount),
                show::when(before, wall_now())
            );
            for (step, (to, data)) in calls.iter().enumerate() {
                eprintln!("  {}. to {to}\n     data 0x{}", step + 1, hex::encode(data));
            }
            eprintln!("waiting for the swap to be funded");
        }
    }
    Ok(())
}

async fn ready(
    ctx: &mut Session,
    user: &ReverseUser,
    run: &mut Run,
    account: AccountUuid,
) -> Result<()> {
    let mut swap = run.swap.clone();
    let saved = {
        let store = &ctx.store;
        let mut copy = run.clone();
        user.ready(
            &mut swap,
            &mut ctx.wallet,
            &mut ctx.client,
            account,
            |signed| {
                copy.swap = signed.clone();
                store.save(STATE, &copy)
            },
        )
        .await
    };
    run.swap = swap;
    match saved {
        Ok(()) => eprintln!("  the ZEC is in; the relayer was asked to mark the swap ready"),
        Err(e) => eprintln!("  not ready yet: {e:#}"),
    }
    Ok(())
}

async fn refund_now(store: &Store, user: &ReverseUser, run: &mut Run) -> Result<()> {
    let mut swap = run.swap.clone();
    let mut copy = run.clone();
    let asked = user
        .refund(&mut swap, |refunding| {
            copy.swap = refunding.clone();
            store.save(STATE, &copy)
        })
        .await;
    run.swap = swap;
    match asked {
        Ok(()) => eprintln!("  the relayer was asked for the USDC back"),
        Err(e) => eprintln!("  no refund yet: {e:#}"),
    }
    Ok(())
}

async fn receive(
    ctx: &mut Session,
    user: &ReverseUser,
    run: &mut Run,
    account: AccountUuid,
) -> Result<Done> {
    eprintln!(
        "the maker claimed; sweeping the ZEC to {}",
        run.to.as_deref().unwrap_or("this wallet")
    );
    loop {
        ctx.sync().await?;
        let txid = match run.receive.map(TxId::from_bytes) {
            Some(txid) if !ctx.wallet.is_expired(txid)? => txid,
            _ => {
                ctx.sync_until(|ctx| {
                    let funds = ctx.wallet.funds(account)?;
                    Ok(funds.total > 0 && funds.spendable == funds.total)
                })
                .await?;
                let key = user.receive_key(&run.swap).await?;
                let home: ZcashAddress = match &run.to {
                    Some(to) => to.parse().context("the saved destination")?,
                    None => ctx.wallet.fresh_address(ctx.account()?)?.parse()?,
                };
                let swept = ctx.wallet.funds(account)?.total;
                let txid = ctx.wallet.sweep(&ctx.prover, account, &key, &home)?;
                run.receive = Some(*txid.as_ref());
                run.swept = swept;
                ctx.store.save(STATE, run)?;
                txid
            }
        };
        if !ctx.wallet.is_mined(txid)? {
            ctx.broadcast(txid).await?;
        }
        eprintln!("  swept in {txid}; waiting for it to be mined");
        ctx.sync_until(|ctx| Ok(ctx.wallet.is_confirmed(txid)? || ctx.wallet.is_expired(txid)?))
            .await?;
        if ctx.wallet.is_confirmed(txid)? {
            let fee = ctx.wallet.fee(txid)?.unwrap_or_default();
            finish(ctx, run)?;
            return Ok(done(
                &run.swap,
                Outcome::Received {
                    zatoshis: run.swept.saturating_sub(fee),
                    tx: txid.to_string(),
                    to: run.to.clone(),
                },
            ));
        }
        eprintln!("  the sweep expired unmined; sweeping again");
    }
}

fn refused(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ServiceError>()
        .is_some_and(ServiceError::refused)
}

fn end(ctx: &mut Session, run: &mut Run, why: anyhow::Error) -> anyhow::Error {
    match finish(ctx, run) {
        Ok(()) => why.context("this reverse swap is over; run again to start a new one"),
        Err(e) => e.context(why),
    }
}

fn finish(ctx: &mut Session, run: &mut Run) -> Result<()> {
    run.finished = true;
    ctx.store.save(STATE, run)?;
    if let Some(account) = run.joint_account {
        ctx.wallet.forget(account)?;
    }
    Ok(())
}

fn done(swap: &ReverseSwap, outcome: Outcome) -> Done {
    Done {
        swap: number(swap.index),
        swap_id: swap.swap_id,
        outcome,
    }
}
