use std::collections::BTreeMap;
use std::sync::Mutex;

use orchard::ValuePool;
use zecswap_core::{JointAccount, NetworkType};

use crate::lightwallet::ledger::Ledger;
use crate::zcash::{PaymentId, Pays, Sees};

pub struct Seen {
    ledger: Ledger,
    keys: Mutex<BTreeMap<String, (usize, orchard::Address)>>,
}

impl Seen {
    pub fn new(ledger: Ledger) -> Self {
        Self {
            ledger,
            keys: Mutex::default(),
        }
    }

    pub fn key(&self, address: &str) -> Option<usize> {
        self.keys.lock().unwrap().get(address).map(|(key, _)| *key)
    }

    pub fn unspent(&self, key: usize, confirmations: u32) -> u64 {
        self.ledger.unspent(key, confirmations)
    }
}

impl Sees for Seen {
    fn watch(&self, account: &JointAccount) {
        let address = account.unified_address(NetworkType::Test);
        let mut keys = self.keys.lock().unwrap();
        keys.entry(address).or_insert_with(|| {
            let key = self.ledger.watch(account.fvk().clone());
            (key, account.deposit_address())
        });
    }

    fn received(&self, address: &str, confirmations: u64) -> u64 {
        let confirmations = u32::try_from(confirmations).unwrap_or(u32::MAX);
        self.key(address)
            .map_or(0, |key| self.unspent(key, confirmations))
    }

    fn sweep(&self, address: &str) -> u64 {
        self.key(address).map_or(0, |key| self.ledger.take(key))
    }
}

impl Pays for Seen {
    fn build(&self, to: &str, zat: u64) -> PaymentId {
        let keys = self.keys.lock().unwrap();
        let (_, address) = keys.get(to).expect("a joint account the maker watches");
        PaymentId(self.ledger.pay(*address, zat, ValuePool::Ironwood))
    }

    fn broadcast(&self, _: PaymentId) {}

    fn confirmations(&self, id: PaymentId) -> u64 {
        let (_, mined, gone) = self.ledger.payment(id.0);
        match mined {
            Some(height) if !gone => u64::from(self.ledger.tip().0.saturating_sub(height) + 1),
            _ => 0,
        }
    }
}
