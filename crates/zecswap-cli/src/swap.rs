use std::fmt;
use std::time::Duration;

use alloy_primitives::{Address, B256};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use zcash_address::ZcashAddress;
use zcash_protocol::consensus::Parameters;
use zecswap_chain::evm::{PrivateKeySigner, Settlement, Stage, wall_now};
use zecswap_chain::zcash::{AccountUuid, TxId};
use zecswap_client::{
    FeeNotHonoured, MakerApi, PayTo, Quoted, RelayerApi, Route, ServiceError, User, UserSwap,
};
use zecswap_core::JointAccount;

use crate::show;
use crate::store::Store;
use crate::{MAX_FEE, Session, WALLET_LOCK, number, take_index};

const STATE: &str = "swap.json";
const CHAIN_POLL: Duration = Duration::from_secs(15);
const FEE_POLL: Duration = Duration::from_secs(5);
const FEE_RESEND: u32 = 6;
const PAYMENT_FEE: u64 = 10_000;

pub struct Settings {
    pub maker: String,
    pub rpc: String,
    pub contract: Address,
    pub token: Address,
    pub units: u32,
}

pub struct SwapArgs {
    pub settings: Settings,
    pub payee: Payee,
    pub max_open_fee: u64,
    pub to: Option<String>,
}

pub enum Payee {
    Account(PrivateKeySigner),
    Relayer {
        relayer: String,
        max_fee: Option<u128>,
    },
}

pub enum Mode {
    Run,
    Quote,
    Status,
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
    Claimed {
        amount: u128,
        to: String,
        tx: Option<B256>,
    },
    SweptBack {
        tx: Option<String>,
    },
    Cancelled,
}

impl fmt::Display for Done {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.outcome {
            Outcome::Claimed { amount: 0, .. } => {
                write!(f, "swap #{} claimed; nothing was left to pay", self.swap)
            }
            Outcome::Claimed { amount, to, tx } => {
                write!(
                    f,
                    "swap #{} claimed; {} to {to}",
                    self.swap,
                    show::usd(*amount)
                )?;
                match tx {
                    Some(tx) => write!(f, " in {tx}"),
                    None => Ok(()),
                }
            }
            Outcome::SweptBack { tx: Some(tx) } => write!(
                f,
                "swap #{}: the maker refunded, and the deposit came back in {tx}",
                self.swap
            ),
            Outcome::SweptBack { tx: None } | Outcome::Cancelled => write!(
                f,
                "swap #{}: the maker cancelled before anything was deposited",
                self.swap
            ),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteShown {
    pub usd: u128,
    pub zatoshis: u64,
    pub open_fee: Option<u64>,
    pub network_cost: Option<u128>,
    pub expires_at: u64,
    pub maker: Address,
}

impl fmt::Display for QuoteShown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "pay {} ({} zat) for {}",
            show::zec(self.zatoshis),
            self.zatoshis,
            show::usd(self.usd)
        )?;
        if let Some(fee) = self.open_fee {
            writeln!(
                f,
                "plus an open fee of {} to the maker, paid first and kept whatever follows",
                show::zec(fee)
            )?;
        }
        if let Some(cost) = self.network_cost {
            writeln!(
                f,
                "the maker's network cost, within that: {}",
                show::usd(cost)
            )?;
        }
        write!(
            f,
            "the quote lasts {}; nothing was accepted or paid",
            show::when(self.expires_at, wall_now())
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
    pub deposited: bool,
    pub to: Option<String>,
    pub t0: Option<u64>,
    pub t1: Option<u64>,
    pub next: String,
}

impl fmt::Display for Standing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let (Some(swap), Some(id)) = (self.swap, self.swap_id) {
            writeln!(f, "swap #{swap}: {id}")?;
        }
        if let Some(stage) = &self.stage {
            writeln!(f, "stage: {stage}")?;
        }
        if let Some(to) = &self.to {
            writeln!(f, "pays: {to}")?;
        }
        let now = wall_now();
        if let (Some(t0), Some(t1)) = (self.t0, self.t1) {
            writeln!(
                f,
                "t0: {}, t1: {}",
                show::when(t0, now),
                show::when(t1, now)
            )?;
        }
        write!(f, "{}", self.next)
    }
}

#[derive(Serialize, Deserialize)]
struct Run {
    progress: Progress,
    joint_account: Option<AccountUuid>,
    deposit: Option<[u8; 32]>,
    #[serde(default)]
    sweep: Option<[u8; 32]>,
    #[serde(default)]
    to: Option<String>,
    payer: Payer,
    finished: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Payer {
    Relayer { max_fee: u128 },
    Account(Address),
}

impl Payer {
    fn of(user: &User) -> Result<Self> {
        Ok(match user.route() {
            Route::Relayer { max_fee, .. } => Self::Relayer { max_fee: *max_fee },
            Route::Account => {
                let account = user.settlement().account();
                Self::Account(account.context("paying an account needs USER_PRIVATE_KEY")?)
            }
        })
    }
}

#[derive(Serialize, Deserialize)]
enum Progress {
    Quoted {
        quoted: Quoted,
        fee: Option<[u8; 32]>,
    },
    Accepted(UserSwap),
}

impl Run {
    fn index(&self) -> u32 {
        match &self.progress {
            Progress::Quoted { quoted, .. } => quoted.index,
            Progress::Accepted(swap) => swap.index,
        }
    }
}

trait Opener {
    async fn quote(&self, index: u32, units: u32) -> Result<Quoted>;
    async fn accept(&self, quoted: &Quoted) -> Result<UserSwap>;
}

impl Opener for User {
    async fn quote(&self, index: u32, units: u32) -> Result<Quoted> {
        User::quote(self, index, units).await
    }

    async fn accept(&self, quoted: &Quoted) -> Result<UserSwap> {
        User::accept(self, quoted).await
    }
}

trait FeeWallet {
    fn store(&self) -> &Store;
    async fn holds(&mut self) -> Result<u64>;
    async fn prepare(&mut self, to: &ZcashAddress, zatoshis: u64) -> Result<TxId>;
    async fn send(&mut self, txid: TxId) -> Result<()>;
    async fn mined(&mut self, txid: TxId) -> Result<bool>;
}

impl FeeWallet for Session {
    fn store(&self) -> &Store {
        &self.store
    }

    async fn holds(&mut self) -> Result<u64> {
        self.sync().await?;
        Ok(self.wallet.funds(self.account()?)?.total)
    }

    async fn prepare(&mut self, to: &ZcashAddress, zatoshis: u64) -> Result<TxId> {
        self.sync().await?;
        self.pay(to, zatoshis)
    }

    async fn send(&mut self, txid: TxId) -> Result<()> {
        self.broadcast(txid).await
    }

    async fn mined(&mut self, txid: TxId) -> Result<bool> {
        self.sync().await?;
        Ok(self.wallet.is_mined(txid)?)
    }
}

pub async fn run(ctx: &mut Session, args: SwapArgs, mode: Mode) -> Result<Report> {
    let Settings {
        maker,
        rpc,
        contract,
        token,
        units,
    } = args.settings;
    let (settlement, route, cap) = match args.payee {
        Payee::Account(key) => (
            Settlement::connect(&rpc, contract, key)?,
            Route::Account,
            None,
        ),
        Payee::Relayer { relayer, max_fee } => (
            Settlement::read_only(&rpc, contract)?,
            Route::Relayer {
                relayer: RelayerApi::new(relayer)?,
                max_fee: max_fee.unwrap_or(MAX_FEE),
            },
            max_fee,
        ),
    };
    let maker = MakerApi::new(maker)?;
    let seed = ctx.store.seed()?;
    let user = User::new(
        &seed.zcash,
        &seed.railgun,
        ctx.network,
        settlement,
        maker,
        token,
        route,
    )
    .with_max_open_fee(args.max_open_fee)
    .with_key_branch(ctx.store.key_branch()?);
    match mode {
        Mode::Run => Ok(Report::Done(drive(ctx, user, args.to, cap, units).await?)),
        Mode::Quote => Ok(Report::Quote(quote(&ctx.store, &user, units).await?)),
        Mode::Status => {
            let user = saved_payee(&ctx.store, user).await?;
            Ok(Report::Status(standing(&ctx.store, &user).await?))
        }
    }
}

async fn saved_payee(store: &Store, user: User) -> Result<User> {
    let Some(to) = load(store)?.and_then(|run| run.to) else {
        return Ok(user);
    };
    let chain_id = user.settlement().chain_id().await?;
    user.paying(PayTo::parse(&to, chain_id)?)
}

async fn paying(
    store: &Store,
    user: User,
    given: Option<String>,
    cap: Option<u128>,
) -> Result<User> {
    let saved = load(store)?.filter(|run| !run.finished);
    if let Some(run) = &saved {
        same_payer(run, &user)?;
    }
    let user = match (cap, saved.as_ref().map(|run| run.payer)) {
        (None, Some(Payer::Relayer { max_fee })) => user.with_max_fee(max_fee),
        _ => user,
    };
    let (given, saved_to) = (given, saved.as_ref().and_then(|run| run.to.clone()));
    if given.is_none() && saved_to.is_none() {
        return Ok(user);
    }
    let chain_id = user.settlement().chain_id().await?;
    let read = |to: &str| PayTo::parse(to, chain_id);
    let given = given.as_deref().map(read).transpose()?;
    let to = match saved {
        Some(run) => {
            let saved_to = saved_to.as_deref().map(read).transpose()?;
            if given.is_some() && given != saved_to {
                let pays = saved_to.map_or("this wallet".to_owned(), |to| to.to_string());
                bail!(
                    "swap #{} pays {pays}: finish it before paying elsewhere",
                    number(run.index())
                );
            }
            saved_to
        }
        None => given,
    };
    match to {
        Some(to) => user.paying(to),
        None => Ok(user),
    }
}

fn same_payer(run: &Run, user: &User) -> Result<()> {
    let swap = number(run.index());
    match (run.payer, Payer::of(user)?) {
        (Payer::Relayer { .. }, Payer::Account(_)) => {
            bail!("swap #{swap} was started with --relayer: give --relayer to go on with it")
        }
        (Payer::Account(account), Payer::Relayer { .. }) => bail!(
            "swap #{swap} was started as {account}'s own, with no relayer: leave --relayer off and set USER_PRIVATE_KEY to that account's key to go on with it"
        ),
        (Payer::Account(account), Payer::Account(keyed)) if account != keyed => bail!(
            "swap #{swap} was started as {account}'s own, and USER_PRIVATE_KEY is {keyed}'s: set it to {account}'s key to go on with it"
        ),
        _ => Ok(()),
    }
}

fn load(store: &Store) -> Result<Option<Run>> {
    store
        .load::<Run>(STATE)
        .with_context(|| format!("{STATE} is another version's: rename it if its swap is finished"))
}

async fn quote(store: &Store, user: &User, units: u32) -> Result<QuoteShown> {
    let _lock = store.lock(WALLET_LOCK)?;
    let quoted = user.quote(take_index(store)?, units).await?;
    let quote = &quoted.quote;
    Ok(QuoteShown {
        usd: quote.amount,
        zatoshis: quote.deposit_zat,
        open_fee: quote.open_fee.as_ref().map(|fee| fee.zat),
        network_cost: quote.network_cost,
        expires_at: quote.expires_at,
        maker: quote.maker,
    })
}

async fn standing(store: &Store, user: &User) -> Result<Standing> {
    let Some(run) = load(store)? else {
        return Ok(Standing {
            swap: None,
            swap_id: None,
            stage: None,
            finished: true,
            deposited: false,
            to: None,
            t0: None,
            t1: None,
            next: "no swap yet: `swap` starts one".into(),
        });
    };
    let swap = match &run.progress {
        Progress::Accepted(swap) => swap.clone(),
        Progress::Quoted { quoted, fee } => {
            let next = match (run.finished, fee) {
                (true, Some(_)) => "ended before the maker opened it; its open fee is lost",
                (true, None) => "ended before the maker opened it; nothing was paid",
                (false, Some(_)) => {
                    "the open fee is paid; `swap` waits for it to be mined and accepts the quote"
                }
                (false, None) => "quoted; `swap` pays any open fee and accepts the quote",
            };
            return Ok(Standing {
                swap: Some(number(quoted.index)),
                swap_id: None,
                stage: Some("quoted".into()),
                finished: run.finished,
                deposited: false,
                to: run.to.clone(),
                t0: None,
                t1: None,
                next: next.into(),
            });
        }
    };
    same_payer(&run, user)?;
    let chain = user.state(&swap).await?;
    let now = user.settlement().now().await?;
    let late = user.settlement().windows().await?.late;
    let deposited = run.deposit.is_some();
    let next = match (run.finished, chain.stage, deposited) {
        (true, _, _) => "finished: nothing more to do".to_owned(),
        (_, Stage::Claimed, _) => "claimed; `swap` finishes the payout".to_owned(),
        (_, Stage::Refunded, false) => {
            "the maker cancelled before the deposit; `swap` closes it".to_owned()
        }
        (_, Stage::Refunded, true) => {
            "the maker refunded; `swap` sweeps the deposit back to this wallet".to_owned()
        }
        (_, Stage::Open, false) if now < chain.t0 => format!(
            "opened; `swap` deposits {} once the opening is two blocks deep",
            show::zec(swap.quote.deposit_zat)
        ),
        (_, Stage::Open, false) => {
            "t0 passed with nothing deposited: `swap` waits for the maker to cancel".to_owned()
        }
        (_, Stage::Ready, true) | (_, Stage::Open, true) if now < chain.t1 => format!(
            "deposited; `swap` claims once the maker confirms, or from t0, and must before t1 ({})",
            show::when(chain.t1, now)
        ),
        (_, _, _) if now < chain.t1 + late => format!(
            "past t1: the maker may refund until {}, and `swap` claims after that",
            show::when(chain.t1 + late, now)
        ),
        _ => "past the maker's late window: `swap` claims".to_owned(),
    };
    Ok(Standing {
        swap: Some(number(swap.index)),
        swap_id: Some(swap.swap_id),
        stage: Some(format!("{:?}", chain.stage).to_lowercase()),
        finished: run.finished,
        deposited,
        to: run.to.clone(),
        t0: Some(chain.t0),
        t1: Some(chain.t1),
        next,
    })
}

pub async fn drive(
    ctx: &mut Session,
    user: User,
    given: Option<String>,
    cap: Option<u128>,
    units: u32,
) -> Result<Done> {
    let _lock = ctx.store.lock(WALLET_LOCK)?;
    ctx.account()?;
    let user = &paying(&ctx.store, user, given, cap).await?;
    let to = user.pays_to().map(|to| to.to_string());
    let mut run = start(&ctx.store, user, units, to.clone(), Payer::of(user)?).await?;
    anyhow::ensure!(
        run.to == to,
        "swap #{} is saved paying {}, and this run was set to pay {}",
        number(run.index()),
        run.to.as_deref().unwrap_or("this wallet"),
        to.as_deref().unwrap_or("this wallet")
    );
    let resumed = matches!(run.progress, Progress::Accepted(_));
    let swap = open(ctx, user, &mut run).await?;
    if resumed && run.deposit.is_none() && user.state(&swap).await?.stage == Stage::Refunded {
        finish(ctx, &mut run)?;
        return Ok(done(&swap, Outcome::Cancelled));
    }

    match run.deposit.map(TxId::from_bytes) {
        None => {
            let joint = user.verify(&swap).await?;
            deposit(ctx, &mut run, &swap, &joint).await?;
        }
        Some(txid) if !ctx.wallet.is_mined(txid)? => {
            if let Err(e) = ctx.broadcast(txid).await {
                eprintln!("  rebroadcasting the deposit: {e:#}");
            }
        }
        Some(_) => {}
    }

    loop {
        let chain = user.state(&swap).await?;
        let now = user.settlement().now().await?;
        match chain.stage {
            Stage::Ready | Stage::Claimed => return claim(ctx, user, &mut run, &swap).await,
            Stage::Open if now >= chain.t0 => return claim(ctx, user, &mut run, &swap).await,
            Stage::Refunded => return sweep_back(ctx, user, &mut run, &swap).await,
            Stage::Open => eprintln!("  waiting for the maker to confirm the deposit"),
        }
        tokio::time::sleep(CHAIN_POLL).await;
    }
}

async fn start(
    store: &Store,
    maker: &impl Opener,
    units: u32,
    to: Option<String>,
    payer: Payer,
) -> Result<Run> {
    if let Some(run) = load(store)?
        && !run.finished
    {
        eprintln!("resuming swap #{}", number(run.index()));
        return Ok(run);
    }
    let index = take_index(store)?;
    let run = Run {
        progress: Progress::Quoted {
            quoted: maker.quote(index, units).await?,
            fee: None,
        },
        joint_account: None,
        deposit: None,
        sweep: None,
        to,
        payer,
        finished: false,
    };
    store.save(STATE, &run)?;
    Ok(run)
}

async fn open(wallet: &mut impl FeeWallet, maker: &impl Opener, run: &mut Run) -> Result<UserSwap> {
    let (quoted, fee) = match &run.progress {
        Progress::Accepted(swap) => return Ok(swap.clone()),
        Progress::Quoted { quoted, fee } => (quoted.clone(), fee.map(TxId::from_bytes)),
    };
    let resumed = fee.is_some();
    let fee = match fee {
        Some(txid) => Some(txid),
        None => match quoted.fee_due(wall_now()) {
            Ok(None) => None,
            Ok(Some(due)) => {
                let needed = due
                    .zat
                    .saturating_add(quoted.quote.deposit_zat)
                    .saturating_add(2 * PAYMENT_FEE);
                let held = wallet.holds().await?;
                if held < needed {
                    let short = anyhow::anyhow!(
                        "the wallet holds {held} zat, and the open fee, the deposit and their transaction fees take {needed}: nothing was paid"
                    );
                    return Err(end(wallet.store(), run, short));
                }
                eprintln!("paying the maker's open fee of {} zat", due.zat);
                let to = due.address.parse().context("the open fee's address")?;
                let txid = wallet.prepare(&to, due.zat).await?;
                run.progress = Progress::Quoted {
                    quoted: quoted.clone(),
                    fee: Some(*txid.as_ref()),
                };
                wallet.store().save(STATE, run)?;
                Some(txid)
            }
            Err(e) => return Err(end(wallet.store(), run, e.context("nothing was paid"))),
        },
    };
    if let Some(txid) = fee {
        let mut waited = None;
        while !wallet.mined(txid).await? {
            if wall_now() >= quoted.quote.expires_at {
                let unmined = anyhow::anyhow!(
                    "the quote expired with its open fee unmined: the fee is lost if {txid} is mined after all"
                );
                return Err(end(wallet.store(), run, unmined));
            }
            if waited.is_none_or(|polls| polls >= FEE_RESEND) {
                match quoted.fee_due(wall_now()) {
                    Ok(_) => {
                        wallet.send(txid).await?;
                        match waited {
                            None => {
                                eprintln!("  open fee sent in {txid}; waiting for it to be mined")
                            }
                            Some(_) => eprintln!("  open fee sent again"),
                        }
                    }
                    Err(_) if waited.is_some() => {}
                    Err(e) if resumed => eprintln!("  not sending the open fee again: {e:#}"),
                    Err(e) => return Err(end(wallet.store(), run, e.context("nothing was paid"))),
                }
                waited = Some(0);
            }
            waited = waited.map(|polls| polls + 1);
            tokio::time::sleep(FEE_POLL).await;
        }
    }
    let swap = match maker.accept(&quoted).await {
        Ok(swap) => swap,
        Err(e) if e.is::<FeeNotHonoured>() || refused(&e) => {
            let e = match fee {
                Some(txid) => e.context(format!("the open fee paid in {txid} is lost")),
                None => e,
            };
            return Err(end(wallet.store(), run, e));
        }
        Err(e) => return Err(e),
    };
    eprintln!("swap #{} opened: {}", number(swap.index), swap.swap_id);
    run.progress = Progress::Accepted(swap.clone());
    wallet.store().save(STATE, run)?;
    Ok(swap)
}

fn refused(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ServiceError>()
        .is_some_and(ServiceError::refused)
}

fn end(store: &Store, run: &mut Run, why: anyhow::Error) -> anyhow::Error {
    run.finished = true;
    match store.save(STATE, run) {
        Ok(()) => why.context("this swap is over; run again to start a new one"),
        Err(e) => e.context(why),
    }
}

async fn deposit(
    ctx: &mut Session,
    run: &mut Run,
    swap: &UserSwap,
    joint: &JointAccount,
) -> Result<()> {
    if run.joint_account.is_none() {
        let account = ctx
            .wallet
            .import_joint(&mut ctx.client, joint, "swap")
            .await?;
        run.joint_account = Some(account);
        ctx.store.save(STATE, run)?;
    }
    let (own, deposit_zat) = (ctx.account()?, swap.quote.deposit_zat);
    ctx.sync_until(|ctx| {
        let funds = ctx.wallet.funds(own)?;
        Ok(funds.spendable >= deposit_zat || funds.spendable == funds.total)
    })
    .await?;
    let to: ZcashAddress = joint
        .unified_address(ctx.wallet.network().network_type())
        .parse()?;
    let txid = ctx.pay(&to, deposit_zat)?;
    run.deposit = Some(*txid.as_ref());
    ctx.store.save(STATE, run)?;
    ctx.broadcast(txid).await?;
    eprintln!("deposited {deposit_zat} zat to {to}\n  tx {txid}");
    Ok(())
}

async fn claim(ctx: &mut Session, user: &User, run: &mut Run, swap: &UserSwap) -> Result<Done> {
    let paid = user.claim(swap).await?;
    let to = match (user.pays_to(), user.settlement().account()) {
        (Some(to), _) => to.to_string(),
        (None, Some(account)) => account.to_string(),
        (None, None) => user.railgun().address(),
    };
    finish(ctx, run)?;
    Ok(done(
        swap,
        Outcome::Claimed {
            amount: paid.amount,
            to,
            tx: paid.tx,
        },
    ))
}

async fn sweep_back(
    ctx: &mut Session,
    user: &User,
    run: &mut Run,
    swap: &UserSwap,
) -> Result<Done> {
    let (Some(account), Some(deposit)) = (run.joint_account, run.deposit.map(TxId::from_bytes))
    else {
        finish(ctx, run)?;
        return Ok(done(swap, Outcome::Cancelled));
    };
    let key = user.refund_key(swap).await?;
    eprintln!("the maker refunded; waiting for the deposit to confirm");
    ctx.sync_until(|ctx| {
        let funds = ctx.wallet.funds(account)?;
        Ok(ctx.wallet.is_mined(deposit)? && funds.spendable == funds.total)
    })
    .await?;
    let txid = match run.sweep.map(TxId::from_bytes) {
        Some(txid) if !ctx.wallet.is_expired(txid)? => Some(txid),
        _ if ctx.wallet.funds(account)?.total > 0 => {
            let home: ZcashAddress = ctx.wallet.fresh_address(ctx.account()?)?.parse()?;
            let txid = ctx.wallet.sweep(&ctx.prover, account, &key, &home)?;
            run.sweep = Some(*txid.as_ref());
            ctx.store.save(STATE, run)?;
            Some(txid)
        }
        _ => None,
    };
    if let Some(txid) = txid {
        if !ctx.wallet.is_mined(txid)? {
            ctx.broadcast(txid).await?;
        }
        eprintln!("swept the deposit back in {txid}; waiting for it to be mined");
        ctx.sync_until(|ctx| Ok(ctx.wallet.is_confirmed(txid)? || ctx.wallet.is_expired(txid)?))
            .await?;
        anyhow::ensure!(
            ctx.wallet.is_confirmed(txid)?,
            "the sweep back {txid} expired unmined: type swap again to sweep afresh"
        );
    }
    finish(ctx, run)?;
    Ok(done(
        swap,
        Outcome::SweptBack {
            tx: txid.map(|txid| txid.to_string()),
        },
    ))
}

fn done(swap: &UserSwap, outcome: Outcome) -> Done {
    Done {
        swap: number(swap.index),
        swap_id: swap.swap_id,
        outcome,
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
