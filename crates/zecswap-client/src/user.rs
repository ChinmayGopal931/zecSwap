use std::fmt;
use std::time::Duration;

use alloy_primitives::{Address, B256};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use zecswap_api::relayer::{self, Claim, ClaimTo, PayoutTo, QuotedFee, Sent};
use zecswap_api::{Acceptance, Network, OpenFee, Quote};
use zecswap_chain::evm::judge::{self, Go, READY_DEPTH, Refusal};
use zecswap_chain::evm::{
    BlockId, OnChainSwap, Reveal, Settlement, Stage, Window, swap_id, wall_now,
};
use zecswap_core::{
    Domain, JointAccount, NetworkType, Payout, SpendKey, SwapContext, Terms, UserSwapKeys,
    derive_user_keys, orchard_only,
};
use zecswap_railgun::{Keys as RailgunKeys, Receiver, ShieldNote};
use zeroize::Zeroizing;

use crate::api::{MakerApi, RelayerApi, refused};

pub const MIN_TIME_TO_T0: u64 = 25 * 60;
pub const MAX_TIME_TO_T0: u64 = 2 * 60 * 60;
pub const CLAIM_MARGIN: u64 = 5 * 60;
const DEPTH_WAIT: Duration = Duration::from_secs(10 * 60);
const CATCH_UP: Duration = Duration::from_secs(60);
const RELAY_RETRY: Duration = Duration::from_secs(15);
const RELAY_PATIENCE: Duration = Duration::from_secs(30 * 60);
pub(crate) const RAILGUN_WALLET: u32 = 0;
pub const OPEN_FEE_MARGIN: u64 = 60;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Quoted {
    pub index: u32,
    pub quote: Quote,
    pub relayer_fee: Option<QuotedFee>,
}

impl Quoted {
    pub fn fee_due(&self, now: u64) -> Result<Option<&OpenFee>> {
        let Some(fee) = &self.quote.open_fee else {
            return Ok(None);
        };
        let left = self.quote.expires_at.saturating_sub(now);
        ensure!(
            left >= OPEN_FEE_MARGIN,
            "the quote expires in {left}s, too soon for its open fee to be mined first"
        );
        Ok(Some(fee))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserSwap {
    pub index: u32,
    pub quote: Quote,
    pub swap_id: B256,
    pub t0: u64,
    pub t1: u64,
    #[serde(default)]
    pub ticket: Option<String>,
    #[serde(default)]
    pub relayer_fee: Option<QuotedFee>,
}

pub enum Route {
    Account,
    Relayer { relayer: RelayerApi, max_fee: u128 },
}

enum Relayed {
    Railgun {
        claim: Box<Claim>,
        payout: Box<relayer::Payout>,
    },
    To {
        claim: Box<ClaimTo>,
        payout: Box<PayoutTo>,
    },
}

impl Relayed {
    async fn claim(&self, relayer: &RelayerApi, ticket: Option<&str>) -> Result<Sent> {
        match self {
            Relayed::Railgun { claim, .. } => relayer.claim(claim, ticket).await,
            Relayed::To { claim, .. } => relayer.claim_to(claim, ticket).await,
        }
    }

    async fn payout(&self, relayer: &RelayerApi, ticket: Option<&str>) -> Result<Sent> {
        match self {
            Relayed::Railgun { payout, .. } => relayer.payout(payout, ticket).await,
            Relayed::To { payout, .. } => relayer.payout_to(payout, ticket).await,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayTo {
    Account(Address),
    Railgun(Receiver),
}

impl PayTo {
    pub fn parse(text: &str, chain_id: u64) -> Result<Self> {
        let text = text.trim();
        if text
            .get(..3)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("0zk"))
        {
            return Ok(PayTo::Railgun(Receiver::from_address(text, chain_id)?));
        }
        let digits = text
            .strip_prefix("0x")
            .or_else(|| text.strip_prefix("0X"))
            .unwrap_or(text);
        let mixed = digits.bytes().any(|b| b.is_ascii_lowercase())
            && digits.bytes().any(|b| b.is_ascii_uppercase());
        let address = match mixed {
            true => Address::parse_checksummed(format!("0x{digits}"), None)
                .context("the address's capitals are not its checksum: check it for a typo")?,
            false => digits
                .parse()
                .context("neither an 0x account nor a 0zk Railgun address")?,
        };
        Ok(PayTo::Account(address))
    }
}

impl fmt::Display for PayTo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PayTo::Account(address) => write!(f, "{address}"),
            PayTo::Railgun(receiver) => f.write_str(&receiver.address()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paid {
    pub amount: u128,
    pub tx: Option<B256>,
}

pub struct User {
    seed: Zeroizing<Vec<u8>>,
    network: Network,
    settlement: Settlement,
    maker: MakerApi,
    token: Address,
    route: Route,
    railgun: RailgunKeys,
    pay_to: Option<PayTo>,
    min_time_to_t0: u64,
    max_open_fee: u64,
    key_branch: u32,
}

impl User {
    pub fn new(
        seed: &[u8],
        railgun_seed: &[u8],
        network: Network,
        mut settlement: Settlement,
        maker: MakerApi,
        token: Address,
        route: Route,
    ) -> Self {
        settlement.reveal_with_margin(CLAIM_MARGIN);
        Self {
            seed: Zeroizing::new(seed.to_vec()),
            railgun: RailgunKeys::from_seed(railgun_seed, RAILGUN_WALLET),
            network,
            settlement,
            maker,
            token,
            route,
            pay_to: None,
            min_time_to_t0: MIN_TIME_TO_T0,
            max_open_fee: 0,
            key_branch: 0,
        }
    }

    pub fn with_key_branch(mut self, branch: u32) -> Self {
        self.key_branch = branch;
        self
    }

    pub fn with_max_open_fee(mut self, zatoshis: u64) -> Self {
        self.max_open_fee = zatoshis;
        self
    }

    pub fn with_max_fee(mut self, cap: u128) -> Self {
        if let Route::Relayer { max_fee, .. } = &mut self.route {
            *max_fee = cap;
        }
        self
    }

    pub fn paying(mut self, to: PayTo) -> Result<Self> {
        if let (Route::Account, PayTo::Railgun(_)) = (&self.route, to) {
            bail!("a payout into another Railgun wallet goes through a relayer");
        }
        self.pay_to = Some(to);
        Ok(self)
    }

    pub fn pays_to(&self) -> Option<PayTo> {
        self.pay_to
    }

    pub fn route(&self) -> &Route {
        &self.route
    }

    pub fn with_min_time_to_t0(mut self, seconds: u64) -> Self {
        self.min_time_to_t0 = seconds;
        self
    }

    pub fn settlement(&self) -> &Settlement {
        &self.settlement
    }

    pub fn railgun(&self) -> &RailgunKeys {
        &self.railgun
    }

    pub async fn quote(&self, index: u32, units: u32) -> Result<Quoted> {
        let keys = self.keys(index)?;
        let payout = self.payout(&keys)?;
        let quote = self
            .maker
            .quote(units, payout.user.into(), payout.note.map(B256::from))
            .await?;
        let chain_id = self.settlement.chain_id().await?;
        let railgun = self.settlement.railgun().await?;
        self.network.check(chain_id, railgun, self.token)?;
        if let Some(PayTo::Account(to)) = self.pay_to {
            let vault_logic = self.settlement.vault_logic().await?;
            ensure!(
                ![
                    Address::ZERO,
                    self.settlement.contract(),
                    self.token,
                    railgun,
                    vault_logic
                ]
                .contains(&to),
                "the contract never pays {to}: it is the zero address, or ZecSwap's, the token's, Railgun's or the payout vaults' own contract"
            );
        }
        let relayer_fee = match &self.route {
            Route::Account => None,
            Route::Relayer { relayer, max_fee } => {
                let terms = relayer.terms().await?;
                let contract = self.settlement.contract();
                self.served_by(&terms, (chain_id, contract), quote.maker)
                    .await?;
                let to_account = matches!(self.pay_to, Some(PayTo::Account(_)));
                let fee = match (to_account, &terms.payout_to) {
                    (false, _) => terms.fee,
                    (true, Some(offered)) => offered.fee,
                    (true, None) => {
                        bail!("the relayer pays out to no address: it could never claim")
                    }
                };
                ensure!(
                    fee <= *max_fee && fee < quote.amount,
                    "the relayer asks a fee of {fee}"
                );
                terms.quoted_fee(to_account)
            }
        };
        ensure!(quote.chain_id == chain_id, "the quote is for another chain");
        ensure!(
            quote.contract == self.settlement.contract() && quote.token == self.token,
            "the quote is for another contract or token"
        );
        self.context(chain_id, quote.quote_id)
            .verify_maker(&quote.maker_share, &quote.maker_proof)
            .context("the maker's share proof")?;
        if let Some(fee) = &quote.open_fee {
            check_open_fee(fee, self.network.zcash_type(), self.max_open_fee)?;
        }
        Ok(Quoted {
            index,
            quote,
            relayer_fee,
        })
    }

    pub async fn accept(&self, quoted: &Quoted) -> Result<UserSwap> {
        let Quoted {
            index,
            quote,
            relayer_fee,
        } = quoted;
        let keys = self.keys(*index)?;
        let payout = self.payout(&keys)?;
        let acceptance = Acceptance {
            user_share: keys.share.public(),
            user_proof: self.context(quote.chain_id, quote.quote_id).prove_user(
                &quote.maker_share,
                &keys.share,
                &payout,
                UnwrapErr(SysRng),
            ),
            viewing_keys: keys.viewing,
        };
        let swap_id = swap_id(quote.maker, &acceptance.user_share);
        let accepted = self
            .maker
            .accept(
                quote.quote_id,
                quote.expires_at,
                quote.open_fee.is_some(),
                &acceptance,
            )
            .await?;
        ensure!(
            accepted.swap_id == swap_id,
            "the maker reported another swap"
        );
        Ok(UserSwap {
            index: *index,
            quote: quote.clone(),
            swap_id,
            t0: accepted.t0,
            t1: accepted.t1,
            ticket: Some(accepted.ticket),
            relayer_fee: *relayer_fee,
        })
    }

    pub async fn open(&self, index: u32, units: u32) -> Result<UserSwap> {
        let quoted = self.quote(index, units).await?;
        ensure!(
            quoted.quote.open_fee.is_none(),
            "the maker asks an open fee: pay it between `quote` and `accept`"
        );
        self.accept(&quoted).await
    }

    pub async fn verify(&self, swap: &UserSwap) -> Result<JointAccount> {
        self.settlement
            .windows()
            .await
            .context("the swap's contract is not the windows contract")?;
        let chain = self.caught_up(swap, |_| true).await?;
        let keys = self.keys(swap.index)?;
        ensure!(chain.stage == Stage::Open, "the swap is {:?}", chain.stage);
        let chain = self
            .deep(swap, "opening", |chain| chain.stage == Stage::Open)
            .await?;
        let now = self.settlement.now().await?;
        check_deadlines(now, self.min_time_to_t0, chain.t0, chain.t1)?;
        Ok(JointAccount::derive(
            &chain.maker_share,
            &chain.user_share,
            &keys.viewing,
        )?)
    }

    pub async fn state(&self, swap: &UserSwap) -> Result<OnChainSwap> {
        self.settlement
            .swap(swap.swap_id, &self.terms(swap)?)
            .await?
            .context("the swap is not on-chain")
    }

    pub fn terms(&self, swap: &UserSwap) -> Result<Terms> {
        let keys = self.keys(swap.index)?;
        let payout = self.payout(&keys)?;
        Ok(Terms {
            maker: swap.quote.maker.into(),
            token: self.token.into(),
            amount: swap.quote.amount,
            maker_share: swap.quote.maker_share,
            user_share: keys.share.public(),
            user: payout.user,
            t0: swap.t0,
            t1: swap.t1,
            payout_note: payout.note.unwrap_or_default(),
        })
    }

    pub async fn claim(&self, swap: &UserSwap) -> Result<Paid> {
        match &self.route {
            Route::Account => self.claim_to_account(swap).await,
            Route::Relayer { relayer, max_fee } => {
                self.claim_through(swap, relayer, *max_fee).await
            }
        }
    }

    pub async fn refund_key(&self, swap: &UserSwap) -> Result<SpendKey> {
        let chain = self.state(swap).await?;
        ensure!(
            chain.stage == Stage::Refunded,
            "the swap is {:?}",
            chain.stage
        );
        let e = chain
            .revealed()?
            .context("a refunded swap stores the maker share")?;
        let keys = self.keys(swap.index)?;
        let joint = JointAccount::derive(&chain.maker_share, &chain.user_share, &keys.viewing)?;
        Ok(joint.spend_key(&e, &keys.share)?)
    }

    async fn claim_to_account(&self, swap: &UserSwap) -> Result<Paid> {
        let chain = self.state(swap).await?;
        let to = match self.pay_to {
            None => chain.user,
            Some(PayTo::Account(to)) => to,
            Some(PayTo::Railgun(_)) => {
                bail!("a payout into a Railgun wallet goes through a relayer")
            }
        };
        match chain.stage {
            Stage::Refunded => bail!("the maker refunded the swap"),
            Stage::Claimed if chain.paid_out => {
                return self.paid_before(swap, "account payout").await;
            }
            Stage::Claimed => {}
            Stage::Open | Stage::Ready => {
                self.claim_window(swap).await?;
                let keys = self.keys(swap.index)?;
                self.settlement
                    .claim(swap.swap_id, &self.terms(swap)?, &keys.share)
                    .await?;
            }
        }
        let tx = self
            .settlement
            .payout_to(swap.swap_id, &self.terms(swap)?, to, 0, &[])
            .await?;
        self.deep(swap, "account payout", |chain| chain.paid_out)
            .await?;
        Ok(Paid {
            amount: chain.amount,
            tx: Some(tx),
        })
    }

    async fn claim_through(
        &self,
        swap: &UserSwap,
        relayer: &RelayerApi,
        max_fee: u128,
    ) -> Result<Paid> {
        let chain = self.state(swap).await?;
        match chain.stage {
            Stage::Refunded => bail!("the maker refunded the swap"),
            Stage::Claimed if chain.paid_out => return self.paid_before(swap, "payout").await,
            Stage::Open | Stage::Ready | Stage::Claimed => {}
        }
        let terms = relayer.terms().await?;
        let deployment = (swap.quote.chain_id, swap.quote.contract);
        self.served_by(&terms, deployment, swap.quote.maker).await?;
        let to = match self.pay_to {
            Some(PayTo::Account(to)) => Some(to),
            Some(PayTo::Railgun(_)) | None => None,
        };
        let fee = match (to, &terms.payout_to) {
            (None, _) => terms.fee,
            (Some(_), Some(offered)) => offered.fee,
            (Some(_), None) if chain.stage == Stage::Claimed => {
                bail!(
                    "the relayer pays out to no address now; the claimed swap waits for its payout"
                )
            }
            (Some(_), None) => {
                bail!("the relayer pays out to no address now; the share stays secret")
            }
        };
        let payable = |fee: u128| fee <= max_fee && fee < chain.amount;
        let fee = match swap.relayer_fee {
            Some(saved) if !payable(fee) && saved.relayer == terms.relayer => {
                let now = self.settlement.now().await?.max(wall_now());
                match now < saved.expires_at {
                    true => saved.fee.min(fee),
                    false => fee,
                }
            }
            _ => fee,
        };
        ensure!(payable(fee), "the relayer asks a fee of {fee}");
        let keys = self.keys(swap.index)?;
        let relayed = self.relayed_requests(swap, &keys, terms.relayer, fee, to)?;

        let ticket = swap.ticket.as_deref();
        let mut paid = None;
        if matches!(chain.stage, Stage::Open | Stage::Ready) {
            ensure!(
                to.is_some() || self.settlement.railgun_accepts(chain.token).await?,
                "Railgun is not taking the payout now; the share stays secret"
            );
            let window = self.claim_window(swap).await?;
            let claimed = |chain: &OnChainSwap| chain.stage == Stage::Claimed;
            let until = match window {
                Window::Until(end) => end.saturating_sub(CLAIM_MARGIN),
                _ => u64::MAX,
            };
            let sent = self
                .relayed(swap, || relayed.claim(relayer, ticket), claimed, until)
                .await?;
            self.caught_up(swap, claimed).await?;
            paid = sent
                .filter(|sent| sent.transactions.len() == 2)
                .and_then(|sent| last(&sent));
        }
        if paid.is_none() {
            let paid_out = |chain: &OnChainSwap| chain.paid_out;
            let sent = self
                .relayed(swap, || relayed.payout(relayer, ticket), paid_out, u64::MAX)
                .await?;
            paid = sent.and_then(|sent| last(&sent));
        }
        self.deep(swap, "payout", |chain| chain.paid_out).await?;
        Ok(Paid {
            amount: chain.amount - fee,
            tx: paid,
        })
    }

    async fn served_by(
        &self,
        terms: &relayer::Terms,
        (chain_id, contract): (u64, Address),
        maker: Address,
    ) -> Result<()> {
        let windows = self.settlement.windows().await?;
        ensure!(
            terms.chain_id == chain_id
                && terms.contract == contract
                && terms.fits_windows((windows.min, windows.late)),
            "the relayer serves another deployment"
        );
        ensure!(
            terms.relayer != maker,
            "the relayer is the swap's maker, which must never hold both shares"
        );
        Ok(())
    }

    async fn paid_before(&self, swap: &UserSwap, what: &str) -> Result<Paid> {
        self.deep(swap, what, |chain| chain.paid_out).await?;
        Ok(Paid {
            amount: 0,
            tx: None,
        })
    }

    fn relayed_requests(
        &self,
        swap: &UserSwap,
        keys: &UserSwapKeys,
        relayer: Address,
        fee: u128,
        to: Option<Address>,
    ) -> Result<Relayed> {
        let terms = zecswap_api::Terms::from(&self.terms(swap)?);
        let (swap_id, secret) = (swap.swap_id, keys.share.to_be_bytes().into());
        let domain = self.domain(swap);
        Ok(match to {
            None => {
                let digest = domain.payout(&swap_id.0, &relayer.into(), fee);
                let payout = relayer::Payout {
                    swap_id,
                    terms: terms.clone(),
                    note: (&self.note(keys)?).into(),
                    fee,
                    signature: keys.auth.sign(&digest).into(),
                };
                let claim = Claim {
                    swap_id,
                    terms,
                    secret,
                    payout: payout.clone(),
                };
                Relayed::Railgun {
                    claim: Box::new(claim),
                    payout: Box::new(payout),
                }
            }
            Some(to) => {
                let digest = domain.payout_to(&swap_id.0, &to.into(), &relayer.into(), fee);
                let payout = PayoutTo {
                    swap_id,
                    terms: terms.clone(),
                    to,
                    fee,
                    signature: keys.auth.sign(&digest).into(),
                };
                let claim = ClaimTo {
                    swap_id,
                    terms,
                    secret,
                    payout: payout.clone(),
                };
                Relayed::To {
                    claim: Box::new(claim),
                    payout: Box::new(payout),
                }
            }
        })
    }

    async fn relayed<F: Future<Output = Result<Sent>>>(
        &self,
        swap: &UserSwap,
        post: impl Fn() -> F,
        landed: impl Fn(&OnChainSwap) -> bool,
        until: u64,
    ) -> Result<Option<Sent>> {
        let terms = self.terms(swap)?;
        let give_up = Instant::now() + RELAY_PATIENCE;
        loop {
            let failure = match post().await {
                Ok(sent) => return Ok(Some(sent)),
                Err(e) if refused(&e) => return Err(e),
                Err(e) => e,
            };
            let watched = Instant::now() + RELAY_RETRY;
            loop {
                if let Some(chain) = self.settlement.swap(swap.swap_id, &terms).await?
                    && landed(&chain)
                {
                    return Ok(None);
                }
                if Instant::now() >= watched {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            if self.settlement.now().await? >= until || Instant::now() >= give_up {
                return Err(failure.context("the relayer's request never showed on the chain"));
            }
        }
    }

    pub fn payout_note(&self, index: u32) -> Result<ShieldNote> {
        self.note(&self.keys(index)?)
    }

    fn note(&self, keys: &UserSwapKeys) -> Result<ShieldNote> {
        Ok(match self.pay_to {
            None => self.railgun.note(&keys.note_entropy)?,
            Some(PayTo::Railgun(receiver)) => receiver.note(&keys.note_entropy)?,
            Some(PayTo::Account(_)) => bail!("an account is paid with no note"),
        })
    }

    fn payout(&self, keys: &UserSwapKeys) -> Result<Payout> {
        Ok(match self.route {
            Route::Account => Payout {
                user: self
                    .settlement
                    .account()
                    .context("paying an account needs a connection that sends as it")?
                    .into(),
                note: None,
            },
            Route::Relayer { .. } => Payout {
                user: keys.auth.address(),
                note: match self.pay_to {
                    Some(PayTo::Account(_)) => None,
                    Some(PayTo::Railgun(_)) | None => Some(self.note(keys)?.commitment()),
                },
            },
        })
    }

    async fn claim_window(&self, swap: &UserSwap) -> Result<Window> {
        let terms = self.terms(swap)?;
        let windows = self.settlement.windows().await?;
        let give_up = Instant::now() + DEPTH_WAIT;
        loop {
            let (chain, head) = self.settlement.read(swap.swap_id, &terms).await?;
            let chain = chain.context("the swap is not on-chain")?;
            let deadlines = (chain.t0, chain.t1);
            let window =
                windows.window(Reveal::Claim, false, chain.stage, deadlines, head.timestamp);
            match judge::forward_claim(
                windows,
                chain.stage,
                deadlines,
                &head,
                wall_now(),
                CLAIM_MARGIN,
            ) {
                Ok(Go::Now) => return Ok(window),
                Ok(Go::OnceReadyAt(block)) => {
                    let then = self
                        .settlement
                        .swap_at(swap.swap_id, &terms, BlockId::number(block))
                        .await?;
                    if then.is_some_and(|then| then.stage == Stage::Ready) {
                        return Ok(window);
                    }
                }
                Err(Refusal::MakersUntil(late)) => bail!(
                    "from t1 the swap is its maker's to refund, which gives the deposit back; it can be claimed again from {late}"
                ),
                Err(Refusal::TooSoon) => {
                    bail!("the claim's window ends too soon to claim in; the share stays secret")
                }
                Err(_) => bail!("the swap can be claimed once ready, or from t0"),
            }
            ensure!(
                Instant::now() < give_up,
                "the swap's ready never got {READY_DEPTH} blocks deep"
            );
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    async fn deep(
        &self,
        swap: &UserSwap,
        what: &str,
        seen: impl Fn(&OnChainSwap) -> bool,
    ) -> Result<OnChainSwap> {
        let terms = self.terms(swap)?;
        let deadline = Instant::now() + CATCH_UP;
        loop {
            let (chain, head) = self.settlement.read(swap.swap_id, &terms).await?;
            if let Some(chain) = chain.filter(&seen) {
                let then = self
                    .settlement
                    .swap_at(
                        swap.swap_id,
                        &terms,
                        BlockId::number(head.number.saturating_sub(READY_DEPTH)),
                    )
                    .await?;
                if then.as_ref().is_some_and(&seen) {
                    return Ok(chain);
                }
            }
            ensure!(
                Instant::now() < deadline,
                "the swap's {what} never got {READY_DEPTH} blocks deep"
            );
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn caught_up(
        &self,
        swap: &UserSwap,
        seen: impl Fn(&OnChainSwap) -> bool,
    ) -> Result<OnChainSwap> {
        let terms = self.terms(swap)?;
        let deadline = Instant::now() + CATCH_UP;
        loop {
            if let Some(chain) = self.settlement.swap(swap.swap_id, &terms).await?
                && seen(&chain)
            {
                return Ok(chain);
            }
            ensure!(
                Instant::now() < deadline,
                "our RPC node never showed the swap as expected"
            );
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    fn keys(&self, index: u32) -> Result<UserSwapKeys> {
        Ok(derive_user_keys(
            &self.seed,
            self.network.zcash_type(),
            self.key_branch,
            index,
        )?)
    }

    fn domain(&self, swap: &UserSwap) -> Domain {
        Domain {
            chain_id: swap.quote.chain_id,
            contract: swap.quote.contract.into(),
        }
    }

    fn context(&self, chain_id: u64, quote_id: B256) -> SwapContext {
        SwapContext {
            chain_id,
            contract: self.settlement.contract().into(),
            quote_id: quote_id.0,
        }
    }
}

fn last(sent: &Sent) -> Option<B256> {
    sent.transactions.last().copied()
}

fn check_open_fee(fee: &OpenFee, network: NetworkType, max: u64) -> Result<()> {
    ensure!(fee.zat > 0, "the maker asks an open fee of nothing");
    ensure!(
        fee.zat <= max,
        "the maker asks an open fee of {} zat, over the {max} allowed",
        fee.zat
    );
    orchard_only(&fee.address, network)
        .map_err(|wrong| anyhow!("the open fee's address {wrong}"))?;
    Ok(())
}

fn check_deadlines(now: u64, min: u64, t0: u64, t1: u64) -> Result<()> {
    ensure!(
        (now + min..=now + MAX_TIME_TO_T0).contains(&t0),
        "t0 is {}s away, outside {min}..={MAX_TIME_TO_T0}s",
        t0.saturating_sub(now)
    );
    ensure!(
        t1 >= t0 + 2 * CLAIM_MARGIN,
        "t1 follows t0 by {}s, too soon to claim in should the maker never ready the swap",
        t1.saturating_sub(t0)
    );
    Ok(())
}
