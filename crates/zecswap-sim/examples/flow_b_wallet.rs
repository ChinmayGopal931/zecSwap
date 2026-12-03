#[allow(dead_code)]
#[path = "../src/lightwallet/ledger.rs"]
mod ledger;
#[path = "../src/seed.rs"]
mod seed;
#[allow(dead_code)]
#[path = "../src/lightwallet/server.rs"]
mod server;

use std::num::NonZeroU32;
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use orchard::ValuePool;
use orchard::circuit::OrchardCircuitVersion;
use serde_json::{Value, json};
use tokio::task::LocalSet;
use zcash_address::ZcashAddress;
use zcash_protocol::consensus::{Network, NetworkUpgrade, Parameters};
use zecswap_chain::zcash::{AccountUuid, Lightwalletd, Prover, TxId, UnifiedSpendingKey, Wallet};
use zecswap_core::SweepIntent;

use ledger::{Ledger, Sky};
use seed::Seed;
use server::{Server, Service};

const NETWORK: Network = Network::TestNetwork;
const MINTED: u64 = 100_000_000;
const DIRECT: u64 = 75_000_000;
const ONWARD: u64 = 70_000_000;
const EPOCH: u64 = 1_796_127_132;

struct Participant {
    wallet: Wallet,
    account: AccountUuid,
    key: UnifiedSpendingKey,
}

impl Participant {
    async fn new(path: &Path, name: &str, seed: Seed, client: &mut Lightwalletd) -> Result<Self> {
        let mut wallet = Wallet::open(path.join(format!("{name}.sqlite")), NETWORK)?
            .with_confirmations(NonZeroU32::new(2).unwrap());
        let (account, key) = wallet
            .create_account(client, &seed.bytes::<32>(name), name)
            .await?;
        Ok(Self {
            wallet,
            account,
            key,
        })
    }

    async fn send(
        &mut self,
        to: ZcashAddress,
        amount: u64,
        prover: &Prover,
        client: &mut Lightwalletd,
        ledger: &Ledger,
    ) -> Result<(TxId, Value)> {
        let start = Instant::now();
        let proved =
            self.wallet
                .prove_payment(prover, self.account, [1; 32], &[(to, amount)], 8)?;
        let proved_at = Instant::now();
        let txid = self.wallet.send_proved(proved, &self.key)?;
        let stored_at = Instant::now();
        self.wallet.broadcast(client, txid).await?;
        let accepted_at = Instant::now();
        let ordinal = ledger
            .ordinal(txid.as_ref())
            .context("missing submitted transaction")?;
        let (raw, _) = ledger
            .holds(txid.as_ref())
            .context("ledger rejected the transaction")?;
        let actions = ledger.with_transaction(ordinal, |tx| {
            ensure!(tx.orchard_bundle().is_none());
            Ok::<_, anyhow::Error>(
                tx.ironwood_bundle()
                    .context("missing Ironwood bundle")?
                    .actions()
                    .len(),
            )
        })?;
        Ok((
            txid,
            json!({
                "prepare_and_prove_ms": (proved_at - start).as_secs_f64() * 1000.0,
                "sign_extract_store_ms": (stored_at - proved_at).as_secs_f64() * 1000.0,
                "in_process_submit_and_verify_ms": (accepted_at - stored_at).as_secs_f64() * 1000.0,
                "bytes": raw.len(), "ironwood_actions": actions, "fee_zat": self.wallet.fee(txid)?,
            }),
        ))
    }
}

async fn sample(dir: &Path, seed: Seed, prover: &Prover) -> Result<Value> {
    let base = u32::from(
        NETWORK
            .activation_height(NetworkUpgrade::Nu7)
            .context("NU7 height")?,
    ) + 5_000;
    let ledger = Ledger::new(seed, NETWORK, Vec::new(), base, EPOCH, Sky::CALM, 0);
    let server = Server::new(
        ledger.clone(),
        seed,
        Service::HONEST,
        tokio::time::Instant::now(),
    );
    let mut client = server.connect();
    let mut maker = Participant::new(dir, "maker", seed, &mut client).await?;
    let mut user = Participant::new(dir, "user", seed, &mut client).await?;
    let watch = |actor: &Participant| {
        let ufvk = actor.key.to_unified_full_viewing_key();
        ledger.watch(
            ufvk.orchard()
                .expect("derived account has a viewing key")
                .clone(),
        )
    };
    let maker_key = watch(&maker);
    let user_key = watch(&user);
    let maker_address = maker.wallet.address(maker.account)?;
    let user_address = user.wallet.address(user.account)?;
    let receiver = SweepIntent::recipient(&maker_address, NETWORK.network_type())?;
    let user_receiver = SweepIntent::recipient(&user_address, NETWORK.network_type())?;
    ledger.pay(receiver, MINTED, ValuePool::Ironwood);
    let mine = || ledger.tick(EPOCH + 25 * u64::from(ledger.tip().0 - base + 1));
    mine();
    mine();
    maker.wallet.sync(&mut client).await?;
    ensure!(maker.wallet.funds(maker.account)?.spendable == MINTED);
    ensure!(ledger.everything(maker_key).len() == 1);

    let (payment, maker_timing) = maker
        .send(user_address.parse()?, DIRECT, prover, &mut client, &ledger)
        .await?;
    mine();
    let included = ledger.mined(payment.as_ref()).context("payment unmined")?;
    let payment_ordinal = ledger
        .ordinal(payment.as_ref())
        .context("payment missing")?;
    ensure!(ledger.paid_by(payment_ordinal, user_key) == vec![(user_receiver, DIRECT)]);
    user.wallet.sync(&mut client).await?;
    let first = user.wallet.funds(user.account)?;
    ensure!(first.total == DIRECT && first.spendable == 0);
    mine();
    user.wallet.sync(&mut client).await?;
    let second = user.wallet.funds(user.account)?;
    ensure!(ledger.tip().0 == included + 1 && second.spendable == DIRECT);

    let (onward, user_timing) = user
        .send(maker_address.parse()?, ONWARD, prover, &mut client, &ledger)
        .await?;
    mine();
    let spent = ledger
        .mined(onward.as_ref())
        .context("onward spend unmined")?;
    let onward_ordinal = ledger
        .ordinal(onward.as_ref())
        .context("onward spend missing")?;
    ensure!(
        ledger
            .paid_by(onward_ordinal, maker_key)
            .contains(&(receiver, ONWARD))
    );
    ensure!(
        ledger
            .everything(user_key)
            .iter()
            .any(|note| note.value == DIRECT
                && note.mined == included
                && note.spent == Some(spent))
    );
    ensure!(server.failures().is_empty());
    Ok(json!({
        "maker_payment": maker_timing, "user_onward_spend": user_timing,
        "paid_zat": DIRECT, "onward_zat": ONWARD, "confirmations": 2,
        "payment_txid": payment.to_string(), "spend_txid": onward.to_string(),
        "recipient": user_address, "recipient_raw_hex": hex::encode(user_receiver.to_raw_address_bytes()),
        "inclusion_height": included, "onward_spend_height": spent,
        "wallet_at_depth_1": {"total_zat": first.total, "spendable_zat": first.spendable},
        "wallet_at_depth_2": {"total_zat": second.total, "spendable_zat": second.spendable},
    }))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let runs = std::env::args()
        .nth(1)
        .as_deref()
        .unwrap_or("3")
        .parse::<usize>()?;
    ensure!(runs > 0, "pass a positive sample count");
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let scratch =
        std::env::temp_dir().join(format!("flow-b-wallet-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&scratch)?;
    let result = LocalSet::new().run_until(async {
        let start = Instant::now();
        let _verifier = ledger::verifying_key(OrchardCircuitVersion::PostNu6_3);
        let verifier_ms = start.elapsed().as_secs_f64() * 1000.0;
        let prover = Prover::default();
        let mut samples = Vec::new();
        for n in 0..runs {
            let dir = scratch.join(n.to_string());
            std::fs::create_dir(&dir)?;
            samples.push(sample(&dir, Seed(20_261_202 + n as u64), &prover).await?);
        }
        Ok::<_, anyhow::Error>(json!({
            "clock": "CPU operations use wall time. Ledger blocks advance explicitly.",
            "fixture": "Local post-NU7 testnet ledger and in-memory lightwalletd. Independent wallet databases.",
            "prover": "First maker payment builds the circuit keys. Later payments and onward spends reuse them.",
            "ledger_verifier_key_setup_ms": verifier_ms,
            "samples": samples,
        }))
    }).await;
    std::fs::remove_dir_all(&scratch)?;
    println!("{}", serde_json::to_string_pretty(&result?)?);
    Ok(())
}
