use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use orchard::keys::{FullViewingKey, Scope, SpendingKey};
use orchard::{Address, ValuePool};
use tokio::task::spawn_local;
use tokio::time::{Instant, sleep, timeout};
use zcash_protocol::consensus::{Network, NetworkUpgrade, Parameters};
use zecswap_chain::evm::Stage;
use zecswap_chain::zcash::{AccountUuid, Lightwalletd, TxId, Wallet};
use zecswap_cli::store::Store;
use zecswap_client::reverse::{ReverseSwap, ReverseUser};
use zecswap_core::{JointAccount, NetworkType, SpendKey, derive_user_keys};

use super::{Plan, World, setup};
use crate::lightwallet::ledger::{Ledger, Sky};
use crate::lightwallet::server::{Server, Service};
use crate::lightwallet::{PROVER, Scratch, unified};
use crate::maker::Escrow;
use crate::relayer::Errand;
use crate::run::{Report, paused, shielded_to, ticks};
use crate::seed::Seed;
use crate::world::EPOCH;

const NETWORK: Network = Network::TestNetwork;
const STATE: &str = "reverse.json";

#[derive(Clone, Debug)]
pub struct Schedule {
    confirmations: NonZeroU32,
    depth: u32,
    dropped: bool,
    restart_before_fork: bool,
    after_nu7: bool,
    maker_saw_deposit: bool,
    units: u32,
}

pub fn run(seed: u64) -> Report<Schedule, Stage> {
    let s = Seed(seed);
    let schedule = Schedule {
        confirmations: NonZeroU32::new(3 + ((seed >> 4) % 8) as u32).unwrap(),
        depth: 1 + ((seed >> 2) % 2) as u32,
        dropped: seed & 1 != 0,
        restart_before_fork: seed & 2 != 0,
        after_nu7: seed & 8 != 0,
        maker_saw_deposit: seed & 128 != 0,
        units: s.between("units", 0, 1, 4) as u32,
    };
    paused(seed, schedule, simulate)
}

async fn simulate(seed: Seed, plan: Schedule) -> Report<Schedule, Stage> {
    let start = Instant::now();
    let (world, _) = setup(
        seed,
        &Plan {
            units: plan.units,
            ..Plan::plain()
        },
        start,
    );
    let chain = spawn_local(ticks(world.chain.node.clone(), start));
    let mut trace = Vec::new();
    let result = timeout(
        Duration::from_secs(2 * 3600),
        exercise(&world, &plan, &mut trace),
    )
    .await;
    chain.abort();
    let _ = chain.await;
    let result = result
        .context("reverse recovery exceeded two simulated hours")
        .and_then(|r| r);
    Report {
        seed: seed.0,
        plan,
        stage: world
            .maker
            .escrows()
            .first()
            .map(|escrow| world.chain.recorded(escrow.id).stage),
        ended: result.as_ref().ok().copied(),
        failures: result.err().map(|e| format!("{e:#}")).into_iter().collect(),
        trace,
    }
}

struct Session {
    swap: ReverseSwap,
    user: ReverseUser,
    wallet: Wallet,
    client: Lightwalletd,
    joint: AccountUuid,
}

impl Session {
    async fn ready(&mut self, account: AccountUuid, store: &Store) -> Result<()> {
        self.user
            .ready(
                &mut self.swap,
                &mut self.wallet,
                &mut self.client,
                account,
                |signed| store.save(STATE, signed),
            )
            .await
    }

    async fn short(&mut self, store: &Store) -> Result<()> {
        let err = self
            .ready(self.joint, store)
            .await
            .expect_err("ready signed a short deposit");
        ensure!(
            err.to_string() == "ZEC deposit is not confirmed in full",
            "unexpected readiness error: {err:#}"
        );
        ensure!(
            self.swap.ready_signed_until.is_none(),
            "a short deposit was authorized"
        );
        Ok(())
    }
}

struct Home {
    _dir: Scratch,
    db: PathBuf,
    store: Store,
    confirmations: NonZeroU32,
}

impl Home {
    fn new(seed: Seed, confirmations: NonZeroU32) -> Self {
        let dir = Scratch::new(seed);
        Self {
            db: dir.wallet(NETWORK),
            store: Store::new(&dir.0),
            _dir: dir,
            confirmations,
        }
    }

    fn wallet(&self) -> Result<Wallet> {
        Ok(Wallet::open(&self.db, NETWORK)?.with_confirmations(self.confirmations))
    }
}

struct Recovery<'a> {
    world: &'a World,
    plan: &'a Schedule,
    user: Home,
    maker: Home,
    server: Rc<Server>,
    ledger: Ledger,
    joint: JointAccount,
    destination: Address,
}

async fn exercise(world: &World, plan: &Schedule, trace: &mut Vec<String>) -> Result<Stage> {
    let user = world.wallet.user(0);
    let swap = world
        .wallet
        .open(&user)
        .await?
        .context("quote not accepted")?;
    let keys = derive_user_keys(&world.user_seed, NetworkType::Test, 0, swap.index)?;
    let joint = JointAccount::derive(
        &swap.quote.terms.maker_share,
        &keys.share.public(),
        &keys.viewing,
    )?;
    let label = if plan.dropped {
        "maker-recovery"
    } else {
        "user-receives"
    };
    let recipient = FullViewingKey::from(
        &SpendingKey::from_bytes(world.seed.bytes(label)).expect("recipient key"),
    );
    let destination = recipient.address_at(0u32, Scope::External);
    let upgrade = u32::from(NETWORK.activation_height(NetworkUpgrade::Nu7).unwrap());
    let base = if plan.after_nu7 {
        upgrade + 20_000
    } else {
        upgrade - 20_000
    };
    let ledger = Ledger::new(
        world.seed,
        NETWORK,
        vec![joint.fvk().clone(), recipient],
        base,
        EPOCH,
        Sky {
            dropped: if plan.dropped { 1000 } else { 0 },
            ..Sky::CALM
        },
        EPOCH,
    );
    let case = Recovery {
        world,
        plan,
        user: Home::new(world.seed, plan.confirmations),
        maker: Home::new(world.seed, plan.confirmations),
        server: Server::new(ledger.clone(), world.seed, Service::HONEST, Instant::now()),
        ledger,
        joint,
        destination,
    };
    case.user.store.save(STATE, &swap)?;
    let maker_account = case
        .maker
        .wallet()?
        .import_joint(&mut case.server.connect(), &case.joint, "maker")
        .await?;
    let session = case.open(0).await?;
    ensure!(
        world.wallet.fund(&user, &swap).await?,
        "escrow was not funded"
    );
    let escrow = world
        .maker
        .escrows()
        .into_iter()
        .find(|e| e.id == swap.swap_id)
        .context("missing maker escrow")?;
    let address = crate::lightwallet::receiver(&escrow.joint, NetworkType::Test);
    let mut session = case
        .deposit_and_restart(session, address, maker_account, trace)
        .await?;
    let (home, account, key, end) = if plan.dropped {
        let key = case.refund(&mut session, &escrow).await?;
        drop(session);
        (&case.maker, maker_account, key, Stage::Refunded)
    } else {
        let account = session.joint;
        let key = case.claim(session, &escrow).await?;
        (&case.user, account, key, Stage::Claimed)
    };
    let readies = world
        .relayer
        .heard()
        .into_iter()
        .filter(|h| matches!(h.errand, Errand::Ready(_)))
        .count();
    ensure!(
        readies == usize::from(!plan.dropped),
        "relayer heard {readies} ready authorizations"
    );
    ensure!(
        user.state(&swap).await?.stage == end,
        "wrong terminal escrow stage"
    );
    let (received, fee) = case.sweep(home, account, key).await?;
    trace.push(format!(
        "{end:?}: {readies} authorizations, swept {received} less {fee} zat"
    ));
    ensure!(
        case.server.failures().is_empty(),
        "lightwalletd reported failures"
    );
    Ok(end)
}

impl Recovery<'_> {
    async fn open(&self, life: u32) -> Result<Session> {
        let swap = self
            .user
            .store
            .load(STATE)?
            .context("no saved reverse swap")?;
        let user = self.world.wallet.user(life);
        let mut wallet = self.user.wallet()?;
        let mut client = self.server.connect();
        let joint = user.watch_deposit(&swap, &mut wallet, &mut client).await?;
        Ok(Session {
            swap,
            user,
            wallet,
            client,
            joint,
        })
    }

    fn next_block_time(&self) -> u64 {
        EPOCH + u64::from(self.ledger.tip().0 - self.ledger.base()) * 75
    }

    fn mine(&self) {
        self.ledger.tick(self.next_block_time());
    }

    fn confirmed(&self) -> u64 {
        self.ledger.unspent(0, self.plan.confirmations.get())
    }

    async fn deposit_and_restart(
        &self,
        mut session: Session,
        address: Address,
        maker_account: AccountUuid,
        trace: &mut Vec<String>,
    ) -> Result<Session> {
        let account = session.joint;
        let (own, _) = session
            .wallet
            .seed_account(&mut session.client, &self.world.user_seed, "own")
            .await?;
        let total = session.swap.quote.terms.deposit_zat;
        let first = self
            .world
            .seed
            .between("first-installment", 0, total / 4, total * 3 / 4);
        let pay = |to, value| self.ledger.pay(to, value, ValuePool::Ironwood);
        pay(address, first);
        pay(
            crate::lightwallet::receiver(&session.wallet.address(own)?, NetworkType::Test),
            total,
        );
        for _ in 0..self.plan.confirmations.get() {
            self.mine();
        }
        session.short(&self.user.store).await?;
        ensure!(
            session.wallet.funds(own)?.spendable >= total,
            "unrelated funds never became spendable"
        );
        let error = session
            .ready(own, &self.user.store)
            .await
            .expect_err("ready accepted an unrelated account");
        ensure!(
            error.to_string() == "wrong deposit account",
            "unexpected account refusal: {error:#}"
        );

        let last = pay(address, total - first);
        for _ in 0..self.plan.depth {
            self.mine();
        }
        session.short(&self.user.store).await?;
        ensure!(
            session.wallet.funds(account)?.total == total,
            "wallet missed the soon-to-be-replaced block"
        );
        let block = self
            .ledger
            .payment(last)
            .1
            .context("last installment never mined")?;
        let original = self
            .ledger
            .compact(block)
            .context("missing deposit block")?
            .hash;
        trace.push(format!(
            "wallet observed the last installment at depth {}",
            self.plan.depth
        ));
        if self.plan.maker_saw_deposit {
            let mut wallet = self.maker.wallet()?;
            wallet.sync(&mut self.server.connect()).await?;
            ensure!(
                wallet.funds(maker_account)?.total == total,
                "maker missed the original deposit"
            );
        }
        let original_roots = self.ledger.shard_roots(ValuePool::Ironwood, 0);
        let fork = || {
            self.ledger
                .reorg(u64::from(self.plan.depth), self.next_block_time())
        };
        if !self.plan.restart_before_fork {
            fork();
            session.wallet.sync(&mut session.client).await?;
        }
        drop(session);
        if self.plan.restart_before_fork {
            fork();
        }
        let replacement = self
            .ledger
            .compact(block)
            .context("missing replacement block")?;
        ensure!(
            replacement.hash != original && self.ledger.payment(last).2 == self.plan.dropped,
            "last installment did not undergo the scheduled reorg"
        );
        let new_roots = self.ledger.shard_roots(ValuePool::Ironwood, 0);
        if original_roots
            .iter()
            .zip(&new_roots)
            .any(|(a, b)| a.root_hash != b.root_hash)
        {
            trace.push("reorg replaced a completed subtree root".to_owned());
        }
        let mut resumed = self.open(1).await?;
        ensure!(
            resumed.joint == account,
            "restart imported a different joint account"
        );
        trace.push(format!(
            "wallet first saw the replacement chain {} restart",
            if self.plan.restart_before_fork {
                "after"
            } else {
                "before"
            }
        ));
        for _ in 0..self.plan.confirmations.get() {
            if self.confirmed() >= total {
                break;
            }
            resumed.short(&self.user.store).await?;
            self.mine();
        }
        let expected = if self.plan.dropped { first } else { total };
        ensure!(
            self.confirmed() == expected,
            "canonical deposit is {} instead of {expected}",
            self.confirmed()
        );
        ensure!(
            self.world
                .relayer
                .heard()
                .iter()
                .all(|h| !matches!(h.errand, Errand::Ready(_))),
            "early ready reached the relayer"
        );
        Ok(resumed)
    }

    async fn refund(&self, session: &mut Session, escrow: &Escrow) -> Result<SpendKey> {
        session.short(&self.user.store).await?;
        for _ in 0..2 {
            session
                .user
                .refund(&mut session.swap, |s| self.user.store.save(STATE, s))
                .await?;
            sleep(Duration::from_secs(60)).await;
        }
        let state = session.user.state(&session.swap).await?;
        ensure!(
            state.stage == Stage::Refunded && state.paid_out,
            "refund did not pay out"
        );
        let chain = &self.world.chain;
        let (_, held) = shielded_to(
            chain,
            &self.world.user_seed,
            session.swap.index,
            escrow.terms.amount,
        );
        ensure!(held && chain.shielded().len() == 1, "wrong USDC refund");
        ensure!(
            chain.token_balance(chain.contract) == 0,
            "escrow retained refunded tokens"
        );
        let user_share = state.revealed()?.context("refund share missing")?;
        Ok(self
            .joint
            .spend_key(&self.world.maker.share(escrow.nonce), &user_share)?)
    }

    async fn claim(&self, mut session: Session, escrow: &Escrow) -> Result<SpendKey> {
        session.ready(session.joint, &self.user.store).await?;
        let deadline = session
            .swap
            .ready_signed_until
            .context("ready left no signed deadline")?;
        drop(session);
        let mut resumed = self.open(2).await?;
        ensure!(
            resumed.swap.ready_signed_until == Some(deadline),
            "signed deadline lost on restart"
        );
        sleep(Duration::from_secs(60)).await;
        ensure!(
            resumed.user.state(&resumed.swap).await?.stage == Stage::Ready,
            "ready did not land"
        );
        resumed.ready(resumed.joint, &self.user.store).await?;
        let settlement = self.world.maker.settlement();
        settlement
            .claim(
                escrow.id,
                &escrow.terms,
                &self.world.maker.share(escrow.nonce),
            )
            .await?;
        sleep(Duration::from_secs(60)).await;
        let maker = settlement.account().context("maker address")?;
        ensure!(
            settlement.balance_of(maker, self.world.chain.token).await? == escrow.terms.amount,
            "wrong maker credit"
        );
        resumed.user.receive_key(&resumed.swap).await
    }

    async fn sweep(&self, home: &Home, account: AccountUuid, key: SpendKey) -> Result<(u64, u64)> {
        let received = self.confirmed();
        let mut wallet = home.wallet()?;
        let mut client = self.server.connect();
        let to = unified(self.destination, NetworkType::Test).parse()?;
        let mut refusal = None;
        let mut built = None;
        for _ in 0..=150 {
            wallet.sync(&mut client).await?;
            let funds = wallet.funds(account)?;
            if funds.total == funds.spendable && funds.spendable > 0 {
                match wallet.sweep(&PROVER, account, &key, &to) {
                    Ok(tx) => {
                        built = Some(tx);
                        break;
                    }
                    Err(error) => refusal = Some(error),
                }
            }
            self.mine();
        }
        let tx = built
            .with_context(|| format!("no sweep within 150 blocks, last refusal: {refusal:?}"))?;
        home.store.save("sweep.json", tx.as_ref())?;
        drop(wallet);
        drop(client);
        let mut wallet = home.wallet()?;
        let mut client = self.server.connect();
        let tx = TxId::from_bytes(home.store.load("sweep.json")?.context("missing sweep id")?);
        wallet.broadcast(&mut client, tx).await?;
        wallet.broadcast(&mut client, tx).await?;
        self.mine();
        wallet.sync(&mut client).await?;
        ensure!(
            wallet.is_mined(tx)?
                && wallet.funds(account)?.total == 0
                && self.ledger.unspent(0, 1) == 0,
            "sweep did not empty the joint account"
        );
        let facts = self.ledger.facts();
        let [sweep] = facts.as_slice() else {
            anyhow::bail!("expected one Zcash sweep, saw {}", facts.len())
        };
        ensure!(
            sweep.mined.is_some()
                && received
                    .checked_sub(sweep.fee)
                    .is_some_and(
                        |net| self.ledger.paid_by(sweep.ordinal, 1) == [(self.destination, net)]
                    ),
            "sweep did not deliver the canonical balance less its fee"
        );
        Ok((received, sweep.fee))
    }
}
