pub mod deposit;
pub mod reverse;
pub mod show;
pub mod store;
pub mod swap;
pub mod wallet;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use zcash_address::ZcashAddress;
use zcash_keys::keys::UnifiedSpendingKey;
use zecswap_api::Network;
use zecswap_chain::zcash::{AccountUuid, Lightwalletd, Prover, TxId, Wallet};

use crate::store::Store;
#[cfg(feature = "sim")]
use crate::store::Touch;

const POLL_INTERVAL: Duration = Duration::from_secs(20);
const NEXT_INDEX: &str = "next-swap-index.json";
pub const ACCOUNT_NAME: &str = "zecswap-cli";
pub const FIRST_INDEX: u32 = 1 << 30;
pub const WALLET_LOCK: &str = "wallet";
pub const DEPOSIT_LOCK: &str = "deposit";
pub const MAX_FEE: u128 = 2_000_000;

pub fn take_index(store: &Store) -> Result<u32> {
    let index = store
        .load::<u32>(NEXT_INDEX)?
        .unwrap_or(FIRST_INDEX)
        .max(FIRST_INDEX);
    store.save(NEXT_INDEX, &(index + 1))?;
    Ok(index)
}

pub fn number(index: u32) -> u32 {
    index.checked_sub(FIRST_INDEX).unwrap_or(index)
}

pub struct Session {
    pub network: Network,
    pub store: Store,
    pub wallet: Wallet,
    pub client: Lightwalletd,
    pub prover: Arc<Prover>,
}

impl Session {
    pub async fn sync(&mut self) -> Result<()> {
        self.wallet.sync(&mut self.client).await.context("syncing")
    }

    pub async fn sync_until(
        &mut self,
        mut done: impl FnMut(&mut Self) -> Result<bool>,
    ) -> Result<()> {
        loop {
            self.sync().await?;
            if done(self)? {
                return Ok(());
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    pub fn account(&self) -> Result<AccountUuid> {
        self.wallet
            .derived_account()?
            .context("no wallet yet; run `init`")
    }

    pub fn pay(&mut self, to: &ZcashAddress, zatoshis: u64) -> Result<TxId> {
        self.pay_all(&[(to.clone(), zatoshis)])
    }

    pub fn pay_all(&mut self, payments: &[(ZcashAddress, u64)]) -> Result<TxId> {
        let network = self.wallet.network();
        let usk = UnifiedSpendingKey::from_seed(
            &network,
            &self.store.seed()?.zcash,
            zip32::AccountId::ZERO,
        )
        .map_err(|e| anyhow::anyhow!("deriving the spending key: {e:?}"))?;
        let account = self.account()?;
        Ok(self.wallet.pay(&self.prover, account, &usk, payments)?)
    }

    pub async fn broadcast(&mut self, txid: TxId) -> Result<()> {
        #[cfg(feature = "sim")]
        self.store.touch(Touch::Sending(txid));
        self.wallet.broadcast(&mut self.client, txid).await?;
        #[cfg(feature = "sim")]
        self.store.touch(Touch::Sent(txid));
        Ok(())
    }
}
