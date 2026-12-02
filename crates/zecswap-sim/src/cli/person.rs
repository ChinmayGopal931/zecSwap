use std::collections::BTreeSet;
use std::future::Future;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use alloy::primitives::B256;
use tokio::task::{JoinError, spawn_local};
use tokio::time::{Instant, sleep, sleep_until};
use zecswap_chain::evm::Settlement;
use zecswap_chain::zcash::{Prover, Wallet};
use zecswap_cli::store::Store;
use zecswap_cli::{Session, deposit, reverse, swap, wallet};
use zecswap_client::reverse::{ReverseSwap, ReverseUser};
use zecswap_client::{DepositDeployment, Depositor, MakerApi, RelayerApi, Route, User};
use zecswap_core::Phrase;

use super::desk::{self, Aim, Kill, REVERSE, STATE, Tear};
use super::{Elsewhere, Funded, MAX_FEE, Switch, World};
use crate::panics::{Killed, Unsent};
use crate::world::{CHAIN_ID, Skewed};

const PATIENCE: u32 = 6;
const INIT_ATTEMPTS: u64 = 30;
const LOCKED: &str = "another zecswap-cli command is working in this data directory";
const MOST_TYPINGS: u32 = 40;
const CAPPED: &str = "swap --max-fee";
const WITHOUT_RELAYER: &str = "swap without --relayer";
const WITH_RELAYER: &str = "swap --relayer";
const AS_ANOTHER: &str = "swap as another account";
const ANOTHER_PAYER: &str = "to go on with it";
const REFUND_RELAYER_FEE: u128 = 2 * crate::relayer::FEE;

static PROVER: LazyLock<Arc<Prover>> = LazyLock::new(Arc::default);

enum Typed {
    Ended(Result<(), String>),
    Killed,
    Unsent,
}

pub struct Person {
    world: Rc<World>,
}

fn ended(outcome: Result<Result<(), String>, JoinError>) -> Typed {
    match outcome {
        Ok(result) => Typed::Ended(result),
        Err(e) if e.is_panic() => {
            let payload = e.into_panic();
            match (payload.is::<Killed>(), payload.is::<Unsent>()) {
                (true, _) => Typed::Killed,
                (_, true) => Typed::Unsent,
                _ => Typed::Ended(Err("the command panicked".into())),
            }
        }
        Err(_) => Typed::Killed,
    }
}

impl Person {
    pub fn new(world: Rc<World>) -> Self {
        Self { world }
    }

    fn note(&self, what: String) {
        self.world.chain.node.note(what);
    }

    fn session(world: &World) -> Result<Session, String> {
        let path = world.scratch.0.join("wallet.sqlite");
        let wallet = Wallet::open(path, world.network).map_err(|e| e.to_string())?;
        Ok(Session {
            network: zecswap_api::Network::Testnet,
            store: Store::fused(&world.scratch.0, world.desk.fuse()),
            wallet,
            client: world.server.connect(),
            prover: PROVER.clone(),
        })
    }

    fn user(world: &World, typing: u32, what: &str) -> User {
        let node = &world.chain.node;
        let name = format!("cli-{typing}");
        let maker = MakerApi::over("http://maker.sim", world.maker_wire.clone());
        let (relayed, key) = match what {
            WITHOUT_RELAYER => (false, &world.user_key),
            WITH_RELAYER | CAPPED => (true, &world.user_key),
            AS_ANOTHER => (false, &world.other_key),
            _ => (world.plan.railgun, &world.user_key),
        };
        let (settlement, route) = match relayed {
            true => (
                Settlement::over(node.rpc(&name), world.chain.contract, None),
                Route::Relayer {
                    relayer: RelayerApi::over("http://relayer.sim", world.relayer_wire.clone()),
                    max_fee: Self::cap(what).unwrap_or(zecswap_cli::MAX_FEE),
                },
            ),
            false => (
                Settlement::over(node.rpc(&name), world.chain.contract, Some(key.clone())),
                Route::Account,
            ),
        };
        let seed = Store::new(&world.scratch.0)
            .seed()
            .expect("the seed file init wrote");
        User::new(
            &seed.zcash,
            &seed.railgun,
            zecswap_api::Network::Testnet,
            settlement,
            maker,
            world.chain.token,
            route,
        )
        .with_max_open_fee(world.plan.max_open_fee)
        .with_key_branch(Self::branch(world))
    }

    fn cap(what: &str) -> Option<u128> {
        (what == CAPPED).then_some(crate::relayer::FEE)
    }

    fn branch(world: &World) -> u32 {
        Store::new(&world.scratch.0)
            .key_branch()
            .expect("the folder's key branch")
    }

    fn reverse_user(world: &World, typing: u32) -> Option<ReverseUser> {
        let reversing = world.reversing.as_ref()?;
        let seed = Store::new(&world.scratch.0)
            .seed()
            .expect("the seed file init wrote");
        let name = format!("cli-reverse-{typing}");
        Some(
            ReverseUser::new(
                &seed.zcash,
                &seed.railgun,
                zecswap_api::Network::Testnet,
                Settlement::over(world.chain.node.rpc(&name), world.chain.contract, None),
                MakerApi::over("http://reverse-maker.sim", reversing.maker_wire.clone()),
                RelayerApi::over("http://reverse-relayer.sim", reversing.relayer_wire.clone()),
                world.chain.token,
                REFUND_RELAYER_FEE,
            )
            .with_key_branch(Self::branch(world)),
        )
    }

    fn funder(world: &World, name: &str) -> Option<Settlement> {
        let reversing = world.reversing.as_ref()?;
        let rpc = world.chain.node.rpc(name);
        let key = Some(reversing.funder.clone());
        Some(Settlement::over(rpc, world.chain.contract, key))
    }

    fn depositor(world: &World, typing: u32) -> Option<Depositor> {
        let depositing = world.depositing.as_ref()?;
        let node = &world.chain.node;
        let name = format!("cli-deposit-{typing}");
        let seed = Store::new(&world.scratch.0)
            .seed()
            .expect("the seed file init wrote");
        Some(Depositor::new(
            &seed.zcash,
            &seed.railgun,
            zecswap_api::Network::Testnet,
            Settlement::over(node.rpc(&name), depositing.contract, None),
            RelayerApi::over("http://deposit-relayer.sim", depositing.wire.clone()),
            DepositDeployment {
                chain_id: CHAIN_ID,
                contract: depositing.contract,
                token: world.chain.token,
            },
            MAX_FEE,
        ))
    }

    async fn init(&self) {
        let world = &self.world;
        if !self.make_wallet(None, world.branches.0).await {
            return;
        }
        world.born_at.set(world.ledger.tip().0);
        self.note("the wallet has its own account".into());
        world.born.set(true);
    }

    async fn make_wallet(&self, birthday: Option<u32>, branch: u32) -> bool {
        let world = &self.world;
        let words = world.cli_seed.phrase.as_ref().expect("a seed of words");
        for attempt in 0u64..INIT_ATTEMPTS {
            let phrase = Phrase::parse(words.words()).expect("the seed's words");
            let made = match Self::session(world) {
                Ok(mut ctx) => wallet::init_with(&mut ctx, Some(phrase), birthday, branch)
                    .await
                    .map(|_| ())
                    .map_err(|e| format!("{e:#}")),
                Err(e) => Err(e),
            };
            match made {
                Ok(()) => return true,
                Err(e) => {
                    self.note(format!("init failed: {}", brief(&e)));
                    sleep(Duration::from_secs(20 + 10 * attempt.min(6))).await;
                }
            }
        }
        self.note("the person gives up on init".into());
        world.unmade.set(true);
        false
    }

    async fn restore(&self) {
        let world = &self.world;
        self.note("the person restores the recovery words into an empty folder".into());
        for name in [
            "seed",
            "swap-keys.json",
            "swap.json",
            "reverse.json",
            "next-swap-index.json",
            "wallet.sqlite",
            "wallet.sqlite-wal",
            "wallet.sqlite-shm",
        ] {
            let _ = std::fs::remove_file(world.scratch.0.join(name));
        }
        let birthday = world.born_at.get().saturating_sub(10);
        if self.make_wallet(Some(birthday), world.branches.1).await {
            self.note("the restored wallet has its own account".into());
        }
    }

    fn rest(&self, typing: u32) -> u64 {
        self.world
            .seed
            .between("cli-wait", u64::from(typing), 20, 240)
    }

    fn arm(&self, kill: Option<Kill>) -> Option<(Tear, bool)> {
        let armed = match kill?.aim {
            Aim::Tear(tear) => (tear, false),
            Aim::Unsent(step) => (Tear { step, after: false }, true),
            _ => return None,
        };
        self.world.desk.armed.borrow_mut().push(armed);
        Some(armed)
    }

    fn disarm(&self, tear: Option<(Tear, bool)>) {
        let mut armed = self.world.desk.armed.borrow_mut();
        if let Some(at) = tear.and_then(|tear| armed.iter().position(|held| *held == tear)) {
            armed.remove(at);
        }
    }

    fn stage(&self) -> Option<(u8, bool)> {
        let run: desk::Run = self.world.desk.read(STATE)?;
        let swap_id = desk::swap_id(&run)?;
        let t0 = run.opened()?.t0;
        let stage = self.world.chain.recorded(swap_id).stage;
        let late = self.world.chain.node.head().1 >= t0;
        Some((stage, desk::deposit(&run).is_some() && late))
    }

    async fn aimed(&self, kill: Option<Kill>, typed: Instant) {
        let aim = kill.map(|kill| kill.aim);
        let watch = |wanted: fn((u8, bool)) -> bool| async move {
            while !self.stage().is_some_and(wanted) {
                sleep(Duration::from_secs(5)).await;
            }
        };
        match aim {
            Some(Aim::At(after) | Aim::Alongside(after)) => {
                sleep_until(typed + Duration::from_secs(after)).await
            }
            Some(Aim::Ready(after)) => {
                watch(|(stage, late)| stage == 2 || (stage == 1 && late)).await;
                sleep(Duration::from_secs(after)).await;
            }
            Some(Aim::Refunded(after)) => {
                watch(|(stage, _)| stage == 4).await;
                sleep(Duration::from_secs(after)).await;
            }
            Some(Aim::Tear(_) | Aim::Unsent(_)) | None => std::future::pending().await,
        }
    }

    fn command(
        world: Rc<World>,
        typing: u32,
        what: &'static str,
        to: Option<String>,
    ) -> impl Future<Output = Result<(), String>> {
        let units = world.plan.units;
        async move {
            let ran: anyhow::Result<()> = match what {
                "deposit" => {
                    let store = Store::fused(&world.scratch.0, world.desk.fuse());
                    let depositor = Self::depositor(&world, typing).expect("a deposits world");
                    deposit::drive(&store, &depositor).await.map(|_| ())
                }
                "reverse" | "reverse --refund" => match Self::session(&world) {
                    Ok(mut ctx) => {
                        let user = Self::reverse_user(&world, typing).expect("a reverse world");
                        let reversing = world.reversing.as_ref().expect("a reverse world");
                        let funder = match reversing.plan.funded {
                            Funded::Key => Self::funder(&world, &format!("cli-funder-{typing}")),
                            Funded::Calls(_) => None,
                        };
                        let funding = reverse::Funding {
                            funder,
                            json: false,
                        };
                        let refund = what == "reverse --refund";
                        let cap = Some(REFUND_RELAYER_FEE);
                        reverse::drive(&mut ctx, user, &funding, units, refund, to, cap)
                            .await
                            .map(|_| ())
                    }
                    Err(e) => Err(anyhow::Error::msg(e)),
                },
                _ => match Self::session(&world) {
                    Ok(mut ctx) => {
                        let user = Self::user(&world, typing, what);
                        let cap = Self::cap(what);
                        swap::drive(&mut ctx, user, to, cap, units)
                            .await
                            .map(|_| ())
                    }
                    Err(e) => Err(anyhow::Error::msg(e)),
                },
            };
            ran.map_err(|e| format!("{e:#}"))
        }
    }

    async fn beside(&self, what: &'static str) {
        let world = self.world.clone();
        let typing = world.typed.get() + 1;
        world.typed.set(typing);
        self.note(format!(
            "the person types `{what}` in another terminal (typing {typing})"
        ));
        let command = Self::command(world.clone(), typing, what, None);
        let outcome = ended(spawn_local(Skewed::new(world.plan.skew, command)).await);
        let held_off = matches!(&outcome, Typed::Ended(Err(e)) if e.contains(LOCKED));
        world.concurrent.set(world.concurrent.get() || !held_off);
        match outcome {
            Typed::Ended(Ok(())) => self.note(format!("`{what}` beside it ended")),
            Typed::Ended(Err(e)) => self.note(format!("`{what}` beside it failed: {}", brief(&e))),
            Typed::Killed | Typed::Unsent => self.note(format!("`{what}` beside it was stopped")),
        }
    }

    async fn typed(&self, kill: Option<Kill>, what: &'static str, to: Option<String>) -> Typed {
        let world = self.world.clone();
        let typing = world.typed.get() + 1;
        world.typed.set(typing);
        let elsewhere = match to {
            Some(_) => " --to elsewhere",
            None => "",
        };
        self.note(format!(
            "the person types `{what}{elsewhere}` (typing {typing})"
        ));
        if what != "deposit" {
            world.desk.given.replace(to.clone());
        }
        let tear = self.arm(kill);
        let command = Self::command(world.clone(), typing, what, to);
        let mut task = spawn_local(Skewed::new(world.plan.skew, command));
        let aimed = self.aimed(kill, Instant::now());
        tokio::pin!(aimed);
        let typed = tokio::select! {
            biased;
            outcome = &mut task => ended(outcome),
            () = &mut aimed => {
                let aim = kill.map(|kill| kill.aim);
                if matches!(aim, Some(Aim::Alongside(_))) {
                    self.beside("reverse --refund").await;
                }
                task.abort();
                let _ = task.await;
                let how = match aim {
                    Some(Aim::Ready(_)) => "during the claim",
                    Some(Aim::Refunded(_)) => "during the sweep back",
                    Some(Aim::Alongside(_)) => "after the refund typed beside it",
                    _ => "by the clock",
                };
                self.note(format!("the cli was killed {how}"));
                Typed::Killed
            }
        };
        self.disarm(tear);
        match &typed {
            Typed::Ended(Ok(())) => self.note(format!("`{what}` ended")),
            Typed::Ended(Err(e)) => self.note(format!("`{what}` failed: {}", brief(e))),
            Typed::Killed => world.killed.set(world.killed.get() + 1),
            Typed::Unsent => self.note(format!("`{what}` failed: a broadcast was refused")),
        }
        typed
    }

    fn another_payer(&self) -> Option<&'static str> {
        let run: desk::Run = self.world.desk.read(STATE)?;
        let switch = self.world.plan.switch.filter(|_| !desk::finished(&run))?;
        match (switch, self.world.plan.railgun) {
            (Switch::Route, true) => Some(WITHOUT_RELAYER),
            (Switch::Route, false) => Some(WITH_RELAYER),
            (Switch::Key, false) => Some(AS_ANOTHER),
            (Switch::Key, true) => None,
        }
    }

    async fn mistaken(&self, what: &'static str) {
        let met = self.world.desk.met.borrow().len();
        let typed = self.typed(None, what, None).await;
        let refused = matches!(&typed, Typed::Ended(Err(e)) if e.contains(ANOTHER_PAYER));
        match refused && self.world.desk.met.borrow().len() == met {
            true => self.note(format!(
                "`{what}` was refused: the person types it as before"
            )),
            false => self.world.taken_over.set(true),
        }
    }

    fn finished_quote(&self) -> Option<B256> {
        let run: desk::Run = self.world.desk.read(STATE)?;
        desk::finished(&run).then(|| desk::quote_id(&run)).flatten()
    }

    pub async fn swaps(self) {
        self.init().await;
        let world = self.world.clone();
        sleep_until(world.start + Duration::from_secs(world.plan.typed_at())).await;
        if world.plan.stale {
            let stale = br#"{"version": 1, "swap": "an older format"}"#;
            std::fs::write(world.scratch.0.join(STATE), stale).expect("a stale swap file");
            self.note("a swap.json of another version waits".into());
        }
        let mut kills = world.plan.kills.clone();
        let mut done = BTreeSet::new();
        for swap in 0..world.plan.swaps {
            self.swap_once(swap, &mut kills, &mut done).await;
            let between = world.seed.between("cli-between", u64::from(swap), 30, 600);
            sleep(Duration::from_secs(between)).await;
        }
        self.reverses().await;
        if world.plan.restore {
            self.restore().await;
            self.swap_once(world.plan.swaps, &mut kills, &mut done)
                .await;
        }
        self.note("the person is done swapping".into());
        world.settles.set(world.settles.get() + 1);
    }

    async fn swap_once(&self, swap: u32, kills: &mut Vec<Kill>, done: &mut BTreeSet<B256>) {
        let world = self.world.clone();
        let (target, mistakes) = match world.plan.railgun {
            true => (
                world.elsewhere.railgun.clone(),
                &world.elsewhere.mistyped_railgun,
            ),
            false => (
                world.elsewhere.account.to_string(),
                &world.elsewhere.mistyped_account,
            ),
        };
        let mut fruitless = 0;
        let (mut first, mut settled_first) = (true, false);
        let mut switched = false;
        for _ in 0..MOST_TYPINGS {
            if let Some(what) = self.another_payer().filter(|_| !switched) {
                switched = true;
                self.mistaken(what).await;
                sleep(Duration::from_secs(5)).await;
                continue;
            }
            let kill = kills.first().copied();
            let to = match world.plan.to {
                Some(Elsewhere::Always) if !settled_first => Some(target.clone()),
                Some(Elsewhere::First) if first && !settled_first => Some(target.clone()),
                Some(Elsewhere::Late) if !first && !settled_first => Some(target.clone()),
                Some(Elsewhere::Mistyped(n)) if first => Some(mistake(mistakes, n)),
                Some(Elsewhere::Mistyped(_)) if !settled_first => Some(target.clone()),
                Some(Elsewhere::Once) if swap == 0 && first => Some(target.clone()),
                _ => None,
            };
            first = false;
            let starting = self
                .world
                .desk
                .read::<desk::Run>(STATE)
                .is_none_or(|run| desk::finished(&run));
            let what = match world.plan.capped && starting {
                true => CAPPED,
                false => "swap",
            };
            let typed = self.typed(kill, what, to).await;
            let rest = match typed {
                Typed::Killed => {
                    kills.remove(0);
                    kill.map_or(0, |kill| kill.rest)
                }
                Typed::Unsent => {
                    kills.remove(0);
                    self.rest(world.typed.get())
                }
                Typed::Ended(Err(e)) if e.contains("before paying elsewhere") => {
                    self.note("the person finishes the swap under way first".into());
                    settled_first = true;
                    5
                }
                Typed::Ended(Err(e)) if e.contains("another version's") => {
                    let finished = world.scratch.0.join(format!("{STATE}.finished-{swap}"));
                    let _ = std::fs::rename(world.scratch.0.join(STATE), finished);
                    self.note("the person renames the other version's swap.json".into());
                    5
                }
                Typed::Ended(_) => self.rest(world.typed.get()),
            };
            if let Some(quote) = self.finished_quote()
                && done.insert(quote)
            {
                break;
            }
            let open = self.world.desk.read::<desk::Run>(STATE).is_some_and(|run| {
                let quote = desk::quote_id(&run);
                !desk::finished(&run) && quote.is_none_or(|quote| !done.contains(&quote))
            });
            fruitless = match open {
                true => 0,
                false => fruitless + 1,
            };
            if fruitless >= PATIENCE {
                self.note("the person gives up on this swap".into());
                break;
            }
            sleep(Duration::from_secs(rest)).await;
        }
    }

    fn reversed(&self) -> Option<desk::Reverse> {
        self.world.desk.read(REVERSE)
    }

    async fn reverses(&self) {
        let world = self.world.clone();
        let Some(reversing) = &world.reversing else {
            return;
        };
        let mut kills = reversing.plan.kills.clone();
        let refund_at = reversing
            .plan
            .refund_at
            .map(|at| Instant::now() + Duration::from_secs(at));
        let mut refund = false;
        let mut fruitless = 0;
        let (mut first, mut settled_first) = (true, false);
        let target = world.elsewhere.zcash.clone();
        let mistakes = &world.elsewhere.mistyped_zcash;
        for _ in 0..MOST_TYPINGS {
            refund |= refund_at.is_some_and(|at| Instant::now() >= at);
            let interrupt = refund_at.filter(|_| !refund).map(|at| {
                let after = at.saturating_duration_since(Instant::now()).as_secs();
                Kill {
                    aim: match reversing.plan.alongside {
                        true => Aim::Alongside(after),
                        false => Aim::At(after),
                    },
                    rest: 2,
                }
            });
            let kill = kills.first().copied().or(interrupt);
            let what = match refund {
                true => "reverse --refund",
                false => "reverse",
            };
            let to = match (refund || settled_first, reversing.plan.to) {
                (true, _) => None,
                (false, Some(Elsewhere::Always)) => Some(target.clone()),
                (false, Some(Elsewhere::First)) if first => Some(target.clone()),
                (false, Some(Elsewhere::Late)) if !first => Some(target.clone()),
                (false, Some(Elsewhere::Mistyped(n))) if first => Some(mistake(mistakes, n)),
                (false, Some(Elsewhere::Mistyped(_))) => Some(target.clone()),
                _ => None,
            };
            first = false;
            let typed = self.typed(kill, what, to).await;
            let rest = match typed {
                Typed::Killed if kills.is_empty() => 2,
                Typed::Killed | Typed::Unsent => {
                    kills.remove(0);
                    kill.map_or(0, |kill| kill.rest)
                }
                Typed::Ended(Err(e)) if e.contains("before sending elsewhere") => {
                    self.note("the person finishes the reverse swap under way first".into());
                    settled_first = true;
                    5
                }
                Typed::Ended(_) => self.rest(world.typed.get()),
            };
            let saved = self.reversed();
            if saved.as_ref().is_some_and(|saved| saved.finished) {
                break;
            }
            fruitless = match saved.is_some() {
                true => 0,
                false => fruitless + 1,
            };
            if fruitless >= PATIENCE {
                self.note("the person gives up on the reverse swap".into());
                break;
            }
            sleep(Duration::from_secs(rest)).await;
        }
    }

    pub async fn fund_calls(self) {
        let world = self.world.clone();
        let Some(Funded::Calls(after)) = world.reversing.as_ref().map(|r| r.plan.funded) else {
            return;
        };
        let funder = Self::funder(&world, "cli-other-wallet").expect("a reverse world");
        let mut funded = BTreeSet::new();
        loop {
            sleep(Duration::from_secs(20)).await;
            let Some(saved) = self.saved_reverse() else {
                continue;
            };
            let id = saved.swap.swap_id;
            if !saved.accepted || saved.finished || funded.contains(&id) {
                continue;
            }
            if world.chain.recorded(id).stage != 0 {
                funded.insert(id);
                continue;
            }
            sleep(Duration::from_secs(after)).await;
            let user = Self::reverse_user(&world, 0).expect("a reverse world");
            match user.funding_calls(&saved.swap).await {
                Ok(calls) => {
                    let mut sent = Ok(());
                    for (to, data) in calls {
                        sent = funder.send_call(to, data).await.map(|_| ());
                        if sent.is_err() {
                            break;
                        }
                    }
                    match sent {
                        Ok(()) => {
                            self.note("another wallet sent the printed calls".into());
                            funded.insert(id);
                        }
                        Err(e) => self.note(format!(
                            "another wallet's funding failed: {}",
                            brief(&e.to_string())
                        )),
                    }
                }
                Err(e) => self.note(format!("no funding calls: {}", brief(&e.to_string()))),
            }
        }
    }

    fn saved_reverse(&self) -> Option<Saved> {
        self.world.desk.read(REVERSE)
    }

    pub async fn deposits(self) {
        let world = self.world.clone();
        let Some(depositing) = &world.depositing else {
            return;
        };
        while !world.born.get() {
            sleep(Duration::from_secs(1)).await;
        }
        let mut kills = depositing.plan.kills.clone();
        let mut typed = depositing.plan.typed.clone();
        typed.sort_unstable();
        for at in typed {
            sleep_until(world.start + Duration::from_secs(at)).await;
            loop {
                let kill = kills.first().copied();
                match self.typed(kill, "deposit", None).await {
                    Typed::Killed => {
                        kills.remove(0);
                        sleep(Duration::from_secs(kill.map_or(0, |kill| kill.rest))).await;
                    }
                    Typed::Ended(_) | Typed::Unsent => break,
                }
            }
        }
        world.settles.set(world.settles.get() + 1);
    }

    pub async fn last_deposit(self) -> Result<(), String> {
        let mut last = Err("never typed".into());
        for _ in 0..3 {
            last = match self.typed(None, "deposit", None).await {
                Typed::Ended(result) => result,
                Typed::Killed | Typed::Unsent => Err("killed".into()),
            };
            if last.is_ok() {
                break;
            }
            sleep(Duration::from_secs(60)).await;
        }
        last
    }
}

fn mistake(mistakes: &[String], n: u64) -> String {
    let n = n as usize;
    match n % 2 {
        0 => mistakes[0].clone(),
        _ => mistakes[1 + n / 2 % (mistakes.len() - 1)].clone(),
    }
}

pub fn brief(error: &str) -> String {
    let error = error.split(", source: ").next().unwrap_or(error);
    let words = error.split_whitespace().filter(|word| {
        let digits = word.chars().filter(char::is_ascii_hexdigit).count();
        word.len() < 24 || digits * 2 < word.len()
    });
    let words: Vec<&str> = words.take(24).collect();
    words.join(" ")
}

#[derive(serde::Deserialize)]
struct Saved {
    swap: ReverseSwap,
    accepted: bool,
    finished: bool,
}
