mod desk;
mod person;
mod seen;

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::signers::local::PrivateKeySigner;
use alloy::sol_types::SolCall;
use orchard::keys::{FullViewingKey, Scope, SpendingKey};
use tokio::task::spawn_local;
use tokio::time::{Instant, sleep, sleep_until};
use zcash_protocol::consensus::{Network, NetworkUpgrade, Parameters};
use zecswap_api::relayer::deposit_fee;
use zecswap_chain::evm::judge::READY_DEPTH;
use zecswap_chain::evm::{Settlement, simulate_wall};
use zecswap_chain::zcash::UnifiedSpendingKey;
use zecswap_cli::store::Seed as WalletSeed;
use zecswap_client::{FeeCap, MIN_TIME_TO_T0};
use zecswap_core::{NetworkType, Phrase, SecretShare, derive_deposit_keys, derive_user_keys};

use crate::alerts::Alarms;
use crate::deposits::{self, Offer};
use crate::lightwallet::ledger::{Ledger, Sky};
use crate::lightwallet::server::Server;
use crate::lightwallet::{self, Scratch};
use crate::maker::{
    Fee, Maker, MakerDoor, Mood, REVERSE_T0_TO_T1, REVERSE_TO_T0, ReverseMaker, ReverseMakerDoor,
    ReverseMood, T0_TO_T1, TO_T0,
};
use crate::net::{Line, Net};
use crate::node::{Node, SLOT, Weather};
use crate::panics;
use crate::relayer::{
    Errand, Funder, Pricing, Relayer, RelayerDoor, ReverseRelayer, ReverseRelayerDoor,
    ReverseService, Service,
};
use crate::run::{Report, SETTLE, connect, notes, paused, shielded_to, ticks};
use crate::seed::Seed;
use crate::world::{CHAIN_ID, Chain, EPOCH, LATE_WINDOW, UNIT, UNIT_ZAT, key};
use crate::zcash::Pays;
pub use desk::{Aim, Kill, Leg, Step, Tear};
use desk::{Desk, Kept};
use person::Person;
use seen::Seen;

const SPACING: u64 = 75;
const SEASON: u32 = 13;
const OPEN_FEE: u64 = 40_000;
const PAYMENT_FEE: u64 = 10_000;
const SWAP_TIME: u64 = TO_T0 + T0_TO_T1 + LATE_WINDOW + 30 * 60;
const UNTRUSTED: u64 = 10;
const OWN: usize = 0;
const STRANGER: usize = 1;
const CLAIMED: u8 = 3;
const REFUNDED: u8 = 4;
const CONFIRMED: u32 = 9;
const SHORT_REST: u64 = 120;
const DEPOSIT_TIME: u64 = 40 * 60;
const REVERSE_TIME: u64 = REVERSE_TO_T0 + REVERSE_T0_TO_T1 + 75 * 60;
pub(crate) const MAX_FEE: FeeCap = FeeCap {
    fee: 1_000_000,
    fee_bps: 50,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Funds {
    One,
    Several,
    Short,
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Shown,
    Index(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arrival {
    pub at: u64,
    pub to: Spot,
    pub amount: u128,
}

#[derive(Clone, Debug)]
pub struct Deposits {
    pub service: deposits::Service,
    pub offer: Offer,
    pub line: Line,
    pub arrivals: Vec<Arrival>,
    pub typed: Vec<u64>,
    pub kills: Vec<Kill>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elsewhere {
    Always,
    First,
    Late,
    Mistyped(u64),
    Once,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    Route,
    Key,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Funded {
    Key,
    Calls(u64),
}

#[derive(Clone, Debug)]
pub struct Reversing {
    pub mood: ReverseMood,
    pub service: ReverseService,
    pub funded: Funded,
    pub refund_at: Option<u64>,
    pub alongside: bool,
    pub to: Option<Elsewhere>,
    pub kills: Vec<Kill>,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub weather: Weather,
    pub maker_line: Line,
    pub relayer_line: Line,
    pub mood: Mood,
    pub service: Service,
    pub fee: Fee,
    pub max_open_fee: u64,
    pub railgun: bool,
    pub multicall: bool,
    pub units: u32,
    pub sky: Sky,
    pub lightwalletd: lightwallet::Service,
    pub funds: Funds,
    pub swaps: u32,
    pub stale: bool,
    pub kills: Vec<Kill>,
    pub skew: i64,
    pub clears: u64,
    pub deposits: Option<Deposits>,
    pub reverse: Option<Reversing>,
    pub restore: bool,
    pub to: Option<Elsewhere>,
    pub switch: Option<Switch>,
    pub capped: bool,
    pub pricing: Pricing,
}

fn reachable(mood: Mood, fee: Fee, max_open_fee: u64) -> Vec<Step> {
    let paid = matches!(fee, Fee::Asked(fee) if fee <= max_open_fee);
    let refunded = mood == Mood::CancelsEarly;
    let opened = !mood.cheats_on_terms() && mood != Mood::KeepsFee;
    let steps = Step::ALL.into_iter().filter(|step| match step {
        Step::Index | Step::Quote | Step::Finish => true,
        Step::Fee | Step::FeeOut => paid,
        Step::Accept => paid || fee == Fee::None,
        Step::Joint | Step::Deposit | Step::DepositOut => opened,
        Step::SweepOut => refunded,
        Step::Pending | Step::Unpending | Step::Reverse(_) => false,
    });
    steps.collect()
}

fn killing(seed: Seed, n: u64, steps: &[Step], short: bool, refunds: bool) -> Kill {
    let pick = |what: &str, bound: u64| seed.below(&format!("cli-{what}"), n, bound);
    let sends: Vec<Step> = steps
        .iter()
        .copied()
        .filter(|step| matches!(step, Step::FeeOut | Step::DepositOut | Step::SweepOut))
        .collect();
    let aim = match pick("aim", 20) {
        0..4 => Aim::At(seed.between("cli-kill-at", n, 5, 30 * 60)),
        4 | 5 if !sends.is_empty() => {
            Aim::Unsent(sends[pick("unsent-step", sends.len() as u64) as usize])
        }
        16 | 17 => Aim::Ready(pick("kill-ready", 91)),
        18 | 19 if refunds => Aim::Refunded(pick("kill-refunded", 121)),
        _ => Aim::Tear(Tear {
            step: steps[pick("kill-step", steps.len() as u64) as usize],
            after: pick("kill-after", 2) == 1,
        }),
    };
    let rest = match (short, pick("rest-kind", 4)) {
        (false, 0) => seed.between("cli-rest-long", n, 50 * 60, 70 * 60),
        _ => seed.between("cli-rest", n, 2, SHORT_REST),
    };
    Kill { aim, rest }
}

impl Plan {
    pub fn plain() -> Self {
        Self {
            weather: Weather::CALM,
            maker_line: Line::CLEAR,
            relayer_line: Line::CLEAR,
            mood: Mood::Honest,
            service: Service::Honest,
            fee: Fee::None,
            max_open_fee: 500_000,
            railgun: true,
            multicall: true,
            units: 1,
            sky: Sky {
                steady: SEASON,
                ..Sky::CALM
            },
            lightwalletd: lightwallet::Service::HONEST,
            funds: Funds::One,
            swaps: 1,
            stale: false,
            kills: Vec::new(),
            skew: 0,
            clears: 0,
            deposits: None,
            reverse: None,
            restore: false,
            to: None,
            switch: None,
            capped: false,
            pricing: Pricing::Fixed,
        }
    }

    pub fn from_seed(seed: Seed) -> Self {
        let roll = |what: &str, bound: u64| seed.below(&format!("cli-{what}"), 0, bound);
        let kind = roll("kind", 100);
        let calm = kind < 40;
        let up_to = |what: &str, most: u64| if calm { 0 } else { roll(what, most + 1) };
        let mood = match roll("mood", 100) {
            0..55 => Mood::Honest,
            55..62 => Mood::NeverReadies,
            62..68 => Mood::Vanishes,
            68..78 => Mood::CancelsEarly,
            78..83 => Mood::KeepsFee,
            83..88 => Mood::OpensLess,
            88..92 => Mood::OpensAnotherNote,
            92..96 => Mood::OpensFar,
            _ => Mood::LiesAboutDeadlines,
        };
        let (fee, max_open_fee) = match roll("fee", 10) {
            _ if mood == Mood::KeepsFee => (Fee::Asked(OPEN_FEE), OPEN_FEE),
            0..5 => (Fee::None, 500_000),
            5..8 => (Fee::Asked(OPEN_FEE), 500_000),
            8 => (Fee::Asked(OPEN_FEE), OPEN_FEE - 1),
            _ => (Fee::Transparent(OPEN_FEE), 500_000),
        };
        let line = |who: &str| Line {
            busy: up_to(&format!("{who}-busy"), 120),
            hang: up_to(&format!("{who}-hang"), 6),
            unheard: up_to(&format!("{who}-unheard"), 30),
            unanswered: up_to(&format!("{who}-unanswered"), 30),
        };
        let steps = reachable(mood, fee, max_open_fee);
        let refunds = mood == Mood::CancelsEarly;
        let kills = match kind {
            0..20 => 0,
            20..40 => 1 + roll("kills", 3),
            _ => up_to("kills", 3),
        };
        let kills = (0..kills)
            .map(|n| killing(seed, n, &steps, calm, refunds))
            .collect();
        let deposits = (roll("deposits", 4) == 0).then(|| Self::deposits(seed, calm));
        let reverse = (roll("reverse", 4) == 0).then(|| Self::reversing(seed, calm));
        let railgun = roll("route", 4) != 0;
        let swaps = 1 + u32::from(roll("swaps", 4) == 0);
        let mut plan = Self {
            weather: Weather {
                reorg: up_to("reorg", 20),
                reorg_after_tx: up_to("reorg-after-tx", 350),
                ambush: up_to("ambush", 300),
                reorg_depth: 2,
                fork_delay: up_to("fork-delay", 900),
                missed_slot: up_to("missed-slot", 60),
                delayed: up_to("delayed", 150),
                delay_blocks: 3,
                lost: up_to("lost", 30),
                private_lost: 0,
                fee_swing: up_to("fee-swing", 500),
                rpc_error: up_to("rpc-error", 30),
                rpc_stall: up_to("rpc-stall", 3),
                stale_read: up_to("stale-read", 120),
            },
            maker_line: line("maker"),
            relayer_line: line("relayer"),
            mood,
            service: match roll("service", 6) {
                0 => Service::SkipsPayouts,
                _ => Service::Honest,
            },
            fee,
            max_open_fee,
            railgun,
            multicall: roll("multicall", 2) == 0,
            units: 1 + roll("units", 2) as u32,
            sky: Sky {
                steady: SEASON,
                reorg: up_to("zcash-reorg", 30),
                reorg_after_tx: up_to("zcash-reorg-after-tx", 300),
                reorg_depth: 1 + roll("zcash-reorg-deep", 2),
                dropped: 0,
                delayed: up_to("zcash-delayed", 250),
                lost: up_to("zcash-lost", 120),
                quick: up_to("zcash-quick", 250),
                traffic: roll("zcash-traffic", 1001),
                rival: 0,
            },
            lightwalletd: lightwallet::Service {
                errors: up_to("lwd-errors", 30),
                slow: up_to("lwd-slow", 80),
                stalls: up_to("lwd-stalls", 10),
                cuts: up_to("lwd-cuts", 100),
                lags: up_to("lwd-lags", 150),
                deaf: up_to("lwd-deaf", 150),
                hangups: up_to("lwd-hangups", 15),
                misplaces: up_to("lwd-misplaces", 600),
                backwards: false,
                another: false,
                quiet: roll("lwd-quiet", 2) == 0,
                pool_blind: roll("lwd-pool-blind", 4) == 0,
            },
            funds: match roll("funds", 10) {
                0..5 => Funds::One,
                5..7 => Funds::Several,
                7 => Funds::Short,
                _ => Funds::Unconfirmed,
            },
            swaps,
            stale: roll("stale", 12) == 0,
            kills,
            skew: match calm {
                true => 0,
                false => roll("skew", 121) as i64 - 60,
            },
            clears: match calm {
                true => 0,
                false => seed.between("cli-clears", 0, 10 * 60, 60 * 60),
            },
            deposits,
            reverse,
            restore: roll("restore", 8) == 0,
            to: match roll("to", 8) {
                0 => Some(Elsewhere::Always),
                1 => Some(Elsewhere::First),
                2 => Some(Elsewhere::Late),
                3 if !railgun => Some(Elsewhere::Always),
                4 if !railgun => Some(Elsewhere::First),
                5 => Some(Elsewhere::Mistyped(roll("to-mistake", 64))),
                6 if !railgun => Some(Elsewhere::Mistyped(roll("to-mistake", 64))),
                7 if swaps > 1 => Some(Elsewhere::Once),
                _ => None,
            },
            switch: match roll("switch", 6) {
                0 => Some(Switch::Route),
                1 => Some(Switch::Key),
                _ => None,
            },
            capped: railgun && !calm && roll("capped", 4) == 0,
            pricing: Pricing::Fixed,
        };
        let focus = match kind {
            40.. => roll("focus", 20),
            _ => u64::MAX,
        };
        match focus {
            0 | 1 => {
                plan.mood = Mood::CancelsEarly;
                plan.sky.delayed = 600;
                plan.sky.lost = 250;
                plan.clears = plan.clears.max(80 * 60);
                let tear = Tear {
                    step: Step::Finish,
                    after: false,
                };
                let sweep = Tear {
                    step: Step::SweepOut,
                    after: false,
                };
                let aim = match (focus, roll("focus-sweep", 3)) {
                    (0, _) => Some(Aim::Tear(tear)),
                    (_, 0) => Some(Aim::Tear(sweep)),
                    (_, 1) => Some(Aim::Unsent(Step::SweepOut)),
                    _ => None,
                };
                let rest = seed.between("cli-focus-rest", 0, 2, SHORT_REST);
                plan.kills = aim.map(|aim| Kill { aim, rest }).into_iter().collect();
            }
            2 => {
                (plan.fee, plan.max_open_fee) = (Fee::Asked(OPEN_FEE), 500_000);
                plan.funds = Funds::Short;
                plan.mood = Mood::Honest;
            }
            3 => {
                (plan.fee, plan.max_open_fee) = (Fee::Asked(OPEN_FEE), 500_000);
                plan.mood = Mood::Honest;
                plan.funds = Funds::One;
                plan.kills.clear();
                plan.sky.lost = 1000;
                plan.sky.reorg = 0;
                plan.sky.reorg_after_tx = 0;
                plan.lightwalletd = lightwallet::Service::HONEST;
                plan.clears = plan.typed_at() + seed.between("cli-focus-clears", 0, 60, 180);
                if roll("focus-fee-refused", 2) == 0 {
                    plan.kills = vec![Kill {
                        aim: Aim::Unsent(Step::FeeOut),
                        rest: seed.between("cli-focus-rest", 0, 2, SHORT_REST),
                    }];
                }
            }
            _ => {}
        }
        if plan.capped {
            let at = plan.typed_at() + seed.between("cli-spike-at", 0, 5 * 60, 20 * 60);
            let lasts = seed.between("cli-spike-lasts", 0, 10 * 60, 25 * 60);
            plan.pricing = Pricing::Spikes(at, lasts);
        }
        plan
    }

    fn deposits(seed: Seed, calm: bool) -> Deposits {
        let pick =
            |what: &str, n: u64, bound: u64| seed.below(&format!("cli-deposit-{what}"), n, bound);
        let arrival = |n: u64| Arrival {
            at: 60 + pick("at", n, 25 * 60),
            to: match pick("where", n, 4) {
                0 => Spot::Index(pick("index", n, 4) as u32),
                _ => Spot::Shown,
            },
            amount: u128::from(match pick("amount", n, 10) {
                0 => 1_000_000 + pick("dust", n, 900_000),
                _ => 2_500_000 + pick("whole", n, 40_000_000),
            }),
        };
        let typed = (0..2 + pick("typed", 0, 3))
            .map(|n| 3 * 60 + pick("typed-at", n, 30 * 60))
            .collect();
        let steps = [Step::Pending, Step::Unpending];
        let kills = (0..pick("kills", 0, 3))
            .map(|n| {
                let tear = Tear {
                    step: steps[pick("kill-step", n, 2) as usize],
                    after: pick("kill-after", n, 2) == 1,
                };
                let aim = match pick("kill-aim", n, 4) {
                    0 => Aim::At(5 + pick("kill-at", n, 120)),
                    _ => Aim::Tear(tear),
                };
                let rest = match (calm, pick("rest-kind", n, 4)) {
                    (false, 0) => 50 * 60 + pick("rest-long", n, 20 * 60),
                    _ => 2 + pick("rest", n, SHORT_REST - 1),
                };
                Kill { aim, rest }
            })
            .collect();
        Deposits {
            service: match (calm, pick("service", 0, 10)) {
                (true, _) | (_, 0..6) => deposits::Service::Honest,
                (_, 6) => deposits::Service::Sits(60 + pick("sits", 0, 10 * 60)),
                (_, 7) => deposits::Service::LosesAnswers,
                (_, 8) => deposits::Service::NeverSends,
                _ => deposits::Service::StaleTerms(30 + pick("terms-lag", 0, 200)),
            },
            offer: Offer {
                fee: deposits::FEE,
                fee_bps: deposits::FEE_BPS,
                min_value: deposits::MINIMUM,
                max_validity: match pick("validity", 0, 5) {
                    0 => 1_100 + pick("short-validity", 0, 1_500),
                    _ => deposits::DAY,
                },
            },
            line: Line {
                busy: if calm { 0 } else { pick("busy", 0, 100) },
                hang: 0,
                unheard: if calm { 0 } else { pick("unheard", 0, 30) },
                unanswered: if calm { 0 } else { pick("unanswered", 0, 30) },
            },
            arrivals: (0..1 + pick("arrivals", 0, 3)).map(arrival).collect(),
            typed,
            kills,
        }
    }

    fn reversing(seed: Seed, calm: bool) -> Reversing {
        let pick =
            |what: &str, n: u64, bound: u64| seed.below(&format!("cli-reverse-{what}"), n, bound);
        let legs: Vec<Leg> = Leg::ALL.into_iter().collect();
        let kills = (0..pick("kills", 0, 3))
            .map(|n| {
                let aim = match pick("kill-aim", n, 8) {
                    0 => Aim::At(10 + pick("kill-at", n, 40 * 60)),
                    1 => Aim::Unsent(Step::Reverse(Leg::ReceiveOut)),
                    _ => Aim::Tear(Tear {
                        step: Step::Reverse(legs[pick("kill-leg", n, legs.len() as u64) as usize]),
                        after: pick("kill-after", n, 2) == 1,
                    }),
                };
                let rest = match (calm, pick("rest-kind", n, 4)) {
                    (false, 0) => 50 * 60 + pick("rest-long", n, 20 * 60),
                    _ => 2 + pick("rest", n, SHORT_REST - 1),
                };
                Kill { aim, rest }
            })
            .collect();
        Reversing {
            mood: match pick("mood", 0, 20) {
                0..11 => ReverseMood::Honest,
                11..13 => ReverseMood::NeverDeposits,
                13..15 => ReverseMood::DepositsLess,
                15..17 => ReverseMood::NeverClaims,
                17 => ReverseMood::DepositsLate(60 + pick("late", 0, 10 * 60)),
                _ => ReverseMood::ClaimsLate(60 + pick("claims-late", 0, 20 * 60)),
            },
            service: match (calm, pick("service", 0, 8)) {
                (false, 0) => ReverseService::LosesReadyAnswers,
                (false, 1) => ReverseService::BusyWithRefunds,
                (_, 2) => ReverseService::SkipsPayouts,
                _ => ReverseService::Honest,
            },
            funded: match pick("funded", 0, 4) {
                0 => Funded::Calls(20 + pick("calls-after", 0, 5 * 60)),
                _ => Funded::Key,
            },
            refund_at: (pick("refund", 0, 6) == 0).then(|| 60 + pick("refund-at", 0, 40 * 60)),
            alongside: pick("alongside", 0, 2) == 0,
            to: match pick("to", 0, 6) {
                0 => Some(Elsewhere::Always),
                1 => Some(Elsewhere::First),
                2 => Some(Elsewhere::Late),
                3 => Some(Elsewhere::Mistyped(pick("to-mistake", 0, 64))),
                _ => None,
            },
            kills,
        }
    }

    pub(crate) fn calm(&self) -> bool {
        let weather = self.weather;
        let sky = self.sky;
        let lightwalletd = self.lightwalletd;
        weather.reorg + weather.reorg_after_tx + weather.delayed + weather.lost == 0
            && weather.rpc_error + weather.rpc_stall == 0
            && sky.reorg + sky.reorg_after_tx + sky.delayed + sky.lost == 0
            && lightwalletd.errors + lightwalletd.stalls + lightwalletd.deaf + lightwalletd.hangups
                == 0
            && self.maker_line.busy + self.maker_line.unheard + self.maker_line.unanswered == 0
            && self.skew == 0
            && self.pricing == Pricing::Fixed
    }

    pub(crate) fn brief(&self) -> String {
        let reverse_kills = self.reverse.iter().flat_map(|reverse| &reverse.kills);
        let kills: Vec<String> = self
            .kills
            .iter()
            .chain(reverse_kills)
            .map(|kill| match kill.aim {
                Aim::At(at) => format!("at {at}s"),
                Aim::Tear(tear) => format!(
                    "{} {:?}",
                    if tear.after { "after" } else { "before" },
                    tear.step
                ),
                Aim::Ready(after) => format!("{after}s into the claim"),
                Aim::Refunded(after) => format!("{after}s into the sweep"),
                Aim::Unsent(step) => format!("{step:?} refused"),
                Aim::Alongside(at) => format!("a refund beside it at {at}s"),
            })
            .collect();
        format!(
            "{:?} {} fee {:?} funds {:?}{}{}{}{}{}{}{}{} kills [{}]",
            self.mood,
            if self.railgun { "railgun" } else { "account" },
            self.fee,
            self.funds,
            if self.swaps > 1 { " two swaps" } else { "" },
            if self.stale { " stale file" } else { "" },
            if self.restore { " restored" } else { "" },
            self.to
                .map_or(String::new(), |to| format!(" to elsewhere {to:?}")),
            self.switch
                .map_or(String::new(), |switch| format!(" switches {switch:?}")),
            match (self.capped, self.pricing) {
                (true, pricing) => format!(" capped {pricing:?}"),
                (false, Pricing::Fixed) => String::new(),
                (false, pricing) => format!(" {pricing:?}"),
            },
            if self.deposits.is_some() {
                " deposits"
            } else {
                ""
            },
            self.reverse
                .as_ref()
                .map_or(String::new(), |reverse| format!(
                    " reverse {:?} {:?} {:?}{}{}",
                    reverse.mood,
                    reverse.service,
                    reverse.funded,
                    reverse.refund_at.map_or(String::new(), |at| format!(
                        " refund at {at}s{}",
                        if reverse.alongside { " beside it" } else { "" }
                    )),
                    reverse
                        .to
                        .map_or(String::new(), |to| format!(" to elsewhere {to:?}"))
                )),
            kills.join(", ")
        )
    }

    pub(crate) fn need(&self) -> u64 {
        let fee = match self.fee {
            Fee::Asked(fee) => fee,
            Fee::None | Fee::Transparent(_) => 0,
        };
        u64::from(self.units) * UNIT_ZAT + fee + 2 * PAYMENT_FEE
    }

    fn notes(&self) -> Vec<u64> {
        let swaps = u64::from(self.swaps + u32::from(self.restore));
        let deposit = u64::from(self.units) * UNIT_ZAT;
        match self.funds {
            Funds::One | Funds::Unconfirmed => vec![swaps * self.need() + 500_000],
            Funds::Several => vec![self.need() * 11 / 20; 3 * swaps as usize],
            Funds::Short => match self.fee {
                Fee::Asked(_) => vec![deposit + 15_000],
                Fee::None | Fee::Transparent(_) => vec![deposit - 1],
            },
        }
    }

    fn typed_at(&self) -> u64 {
        match self.funds {
            Funds::Unconfirmed => 3 * SPACING,
            _ => (UNTRUSTED + 3) * SPACING,
        }
    }

    fn horizon(&self) -> u64 {
        let reverse = self.reverse.as_ref().map_or(0, |reverse| {
            let rests: u64 = reverse.kills.iter().map(|kill| kill.rest).sum();
            REVERSE_TIME + rests
        });
        let rests: u64 = self.kills.iter().map(|kill| kill.rest).sum::<u64>() + reverse;
        let swaps = u64::from(self.swaps) * SWAP_TIME;
        self.clears.max(self.typed_at()) + rests + swaps + SPACING * u64::from(SEASON)
    }

    pub(crate) fn twinned(&self) -> bool {
        let reverse_kills = self.reverse.iter().flat_map(|reverse| &reverse.kills);
        let kills: Vec<&Kill> = self.kills.iter().chain(reverse_kills).collect();
        let short = kills.iter().all(|kill| kill.rest <= SHORT_REST);
        let fixed = self.mood != Mood::CancelsEarly
            && self.deposits.is_none()
            && self
                .reverse
                .as_ref()
                .is_none_or(|reverse| reverse.refund_at.is_none());
        self.calm() && !kills.is_empty() && short && fixed
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finish {
    Paid(u128),
    SweptBack(u64),
    Cancelled,
    Abandoned,
    Unfinished,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reversal {
    Received(u64),
    Refunded,
    Abandoned,
    Unfinished,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub swaps: Vec<Finish>,
    pub reversed: Option<Reversal>,
    pub skipped: u32,
    pub typed: u32,
    pub killed: u32,
    pub own: u64,
    pub shielded: u128,
}

pub fn run(seed: u64) -> Report<Plan, Ended> {
    run_with(seed, Plan::from_seed(Seed(seed)))
}

pub fn run_with(seed: u64, plan: Plan) -> Report<Plan, Ended> {
    let mut report = paused(seed, plan.clone(), simulate);
    if plan.twinned() && report.failures.is_empty() {
        let unkilled = Plan {
            kills: Vec::new(),
            reverse: plan.reverse.clone().map(|reverse| Reversing {
                kills: Vec::new(),
                ..reverse
            }),
            ..plan.clone()
        };
        let twin = paused(seed, unkilled, simulate);
        let ends = |report: &Report<Plan, Ended>| {
            let ended = report.ended.as_ref();
            ended.map(|ended| (ended.swaps.clone(), ended.reversed.clone()))
        };
        if ends(&report) != ends(&twin) {
            report.failures.push(format!(
                "killed, the command ended {:?}; unkilled it ended {:?}",
                ends(&report),
                ends(&twin)
            ));
        }
    }
    report
}

pub(crate) struct World {
    pub seed: Seed,
    pub plan: Plan,
    pub network: Network,
    pub chain: Chain,
    pub ledger: Ledger,
    pub server: Rc<Server>,
    pub maker: Arc<Maker>,
    pub seen: Arc<Seen>,
    pub desk: Rc<Desk>,
    pub cli_seed: WalletSeed,
    pub own: orchard::Address,
    pub user_key: PrivateKeySigner,
    pub other_key: PrivateKeySigner,
    pub maker_wire: Arc<dyn zecswap_client::Wire>,
    pub relayer_wire: Arc<dyn zecswap_client::Wire>,
    pub depositing: Option<Depositing>,
    pub reversing: Option<ReverseWorld>,
    pub elsewhere: Recipients,
    pub scratch: Scratch,
    pub start: Instant,
    pub born: Cell<bool>,
    pub born_at: Cell<u32>,
    pub unmade: Cell<bool>,
    pub concurrent: Cell<bool>,
    pub taken_over: Cell<bool>,
    pub branches: (u32, u32),
    pub typed: Cell<u32>,
    pub killed: Cell<u32>,
    pub settles: Cell<u64>,
}

fn branches(seed: Seed) -> (u32, u32) {
    let pick = |n| 1 + seed.below("cli-key-branch", n, (1 << 31) - 1) as u32;
    let first = pick(0);
    let second = pick(1);
    (
        first,
        if second == first {
            first % ((1 << 31) - 1) + 1
        } else {
            second
        },
    )
}

pub(crate) struct Recipients {
    pub railgun_seed: [u8; 32],
    pub railgun: String,
    pub account: Address,
    pub zcash: String,
    pub mistyped_account: Vec<String>,
    pub mistyped_railgun: Vec<String>,
    pub mistyped_zcash: Vec<String>,
}

fn vault_logic(chain: &Chain) -> Address {
    let call = zecswap_chain::evm::IZecSwap::VAULT_LOGICCall {};
    let answer = chain
        .node
        .view_at(
            chain.node.head().0,
            chain.contract,
            call.abi_encode().into(),
        )
        .expect("the contract answers");
    zecswap_chain::evm::IZecSwap::VAULT_LOGICCall::abi_decode_returns(&answer).expect("an address")
}

fn mistyped_checksum(account: Address) -> String {
    let written = account.to_string();
    (2..written.len())
        .filter_map(|at| {
            let digit = written.as_bytes()[at];
            let other = match digit {
                b'0'..=b'8' => digit + 1,
                b'9' => b'0',
                _ => return None,
            };
            let mut typed = written.clone().into_bytes();
            typed[at] = other;
            String::from_utf8(typed).ok()
        })
        .find(|typed| Address::parse_checksummed(typed, None).is_err())
        .expect("an address with a digit whose change breaks its checksum")
}

pub(crate) struct ReverseWorld {
    pub plan: Reversing,
    pub maker: Arc<ReverseMaker>,
    pub relayer: Arc<ReverseRelayer>,
    pub funder: PrivateKeySigner,
    pub maker_wire: Arc<dyn zecswap_client::Wire>,
    pub relayer_wire: Arc<dyn zecswap_client::Wire>,
}

pub(crate) struct Depositing {
    pub plan: Deposits,
    pub contract: Address,
    pub relayer: Arc<deposits::Relayer>,
    pub wire: Arc<dyn zecswap_client::Wire>,
    pub addresses: Vec<Address>,
    pub vaults: Vec<Address>,
}

const REACH: u32 = 40;

async fn simulate(seed: Seed, plan: Plan) -> Report<Plan, Ended> {
    simulate_wall(Some(EPOCH as i64));
    let start = Instant::now();
    let node = Node::new(seed, CHAIN_ID, EPOCH - SLOT, plan.weather);
    let chain = Chain::deploy(&node, plan.multicall);
    let (maker_key, relayer_key, user_key) =
        (key(seed, "maker"), key(seed, "relayer"), key(seed, "user"));
    let (deposit_key, payer_key) = (key(seed, "deposit-relayer"), key(seed, "payer"));
    let (reverse_maker_key, reverse_funder_key) =
        (key(seed, "reverse-maker"), key(seed, "reverse-funder"));
    for who in [
        &maker_key,
        &relayer_key,
        &user_key,
        &deposit_key,
        &payer_key,
        &reverse_maker_key,
        &reverse_funder_key,
    ] {
        chain.fund(who.address());
    }
    chain.mint(reverse_funder_key.address(), 100 * UNIT);
    chain.stock(maker_key.address(), 100 * UNIT);
    node.clear_from(EPOCH + plan.clears);
    let (alarms, mut operator) = Alarms::new(&node, seed);
    let network = Network::TestNetwork;
    let cli_seed = WalletSeed::from_phrase(Phrase::from_entropy(&seed.bytes("cli-seed")))
        .expect("the wallet's seed");
    let usk = UnifiedSpendingKey::from_seed(&network, &cli_seed.zcash, zip32::AccountId::ZERO)
        .expect("the wallet's key");
    let own = usk
        .to_unified_full_viewing_key()
        .orchard()
        .expect("an Orchard key")
        .clone();
    let stranger = SpendingKey::from_bytes(seed.bytes("stranger"));
    let stranger: SpendingKey = stranger.into_option().expect("a spending key");
    let railgun_seed = seed.bytes("cli-elsewhere-railgun");
    let railgun = zecswap_railgun::Keys::from_seed(&railgun_seed, 0).address();
    let account = key(seed, "cli-elsewhere").address();
    let stranger_address = FullViewingKey::from(&stranger).address_at(0u32, Scope::External);
    let broken_railgun = {
        let (head, last) = railgun.split_at(railgun.len() - 1);
        format!("{head}{}", if last == "q" { "p" } else { "q" })
    };
    let elsewhere = Recipients {
        mistyped_account: vec![
            railgun.clone(),
            mistyped_checksum(account),
            chain.contract.to_string(),
            crate::world::RAILGUN.to_string(),
            vault_logic(&chain).to_string(),
            chain.token.to_string(),
            Address::ZERO.to_string(),
        ],
        mistyped_railgun: vec![chain.contract.to_string(), broken_railgun],
        mistyped_zcash: vec![
            <zcash_address::ZcashAddress as zcash_address::ToAddress>::from_transparent_p2pkh(
                NetworkType::Test,
                [7; 20],
            )
            .encode(),
            lightwallet::unified(stranger_address, NetworkType::Main),
            railgun.clone(),
        ],
        railgun,
        railgun_seed,
        account,
        zcash: lightwallet::unified(stranger_address, network.network_type()),
    };
    let nu7 = network
        .activation_height(NetworkUpgrade::Nu7)
        .map(u32::from)
        .expect("a scheduled upgrade");
    let ledger = Ledger::new(
        seed,
        network,
        vec![own.clone(), FullViewingKey::from(&stranger)],
        nu7 - 20_000,
        EPOCH,
        plan.sky,
        EPOCH + plan.clears,
    );
    let clears = start + Duration::from_secs(plan.clears);
    let server = Server::new(ledger.clone(), seed, plan.lightwalletd, clears);
    let seen = Arc::new(Seen::new(ledger.clone()));
    let maker = Maker::new(
        seed,
        plan.mood,
        plan.fee,
        chain.clone(),
        seen.clone(),
        connect(&node, &chain, "maker", maker_key, false, &alarms),
    );
    let relayer = Relayer::new(
        plan.service,
        plan.pricing,
        chain.clone(),
        connect(&node, &chain, "relayer", relayer_key, false, &alarms),
    );
    let reverse_maker = plan.reverse.as_ref().map(|reverse| {
        let settlement = connect(
            &node,
            &chain,
            "reverse-maker",
            reverse_maker_key,
            false,
            &alarms,
        );
        let pays: Arc<dyn Pays> = seen.clone();
        ReverseMaker::new(seed, reverse.mood, chain.clone(), pays, settlement)
    });
    if let Some(maker) = &reverse_maker {
        let maker = maker.clone();
        operator.restarts("reverse-maker", move || maker.settlement().forget_sends());
    }
    operator.restarts("maker", {
        let maker = maker.clone();
        move || maker.settlement().forget_sends()
    });
    operator.restarts("relayer", {
        let relayer = relayer.clone();
        move || relayer.settlement().forget_sends()
    });
    let log = notes(&node);
    let scratch = Scratch::new(seed);
    let _ = scratch.wallet(network);
    let desk = Rc::new(Desk {
        node: node.clone(),
        ledger: ledger.clone(),
        dir: scratch.0.clone(),
        start,
        armed: Default::default(),
        met: Default::default(),
        kept: Default::default(),
        pending: Default::default(),
        reversed: Default::default(),
        given: Default::default(),
    });
    let depositing = plan.deposits.clone().map(|plan| {
        let contract = chain.deploy_deposits();
        let desk = deposits::Desk {
            service: plan.service,
            offer: plan.offer,
            reprice: None,
            cap: MAX_FEE,
            deposits: contract,
            start,
        };
        let relayer = deposits::Relayer::new(
            desk,
            chain.clone(),
            connect(
                &node,
                &chain,
                "deposit-relayer",
                deposit_key.clone(),
                false,
                &alarms,
            ),
            Funder::new(&node, "forcer", deposit_key.clone()),
        );
        let addresses: Vec<Address> = (0..REACH)
            .map(|index| {
                let keys = derive_deposit_keys(&cli_seed.zcash, NetworkType::Test, 0, index);
                keys.expect("deposit keys").key.address().into()
            })
            .collect();
        let vaults = addresses
            .iter()
            .map(|from| deposits::vault_of(&node, contract, *from))
            .collect();
        Depositing {
            wire: Net::to(
                seed,
                "deposit relayer",
                plan.line,
                clears,
                Arc::new(deposits::Door(relayer.clone())),
                log.clone(),
            ),
            plan,
            contract,
            relayer,
            addresses,
            vaults,
        }
    });
    let lines = (plan.maker_line, plan.relayer_line);
    let reversing = plan
        .reverse
        .clone()
        .zip(reverse_maker)
        .map(|(plan, maker)| {
            let relayer = ReverseRelayer::new(
                plan.service,
                relayer.clone(),
                key(seed, "reverse-relay-adapt"),
            );
            let wire = |name: &'static str, line: Line, door: Arc<dyn crate::net::Served>| {
                Net::to(seed, name, line, clears, door, log.clone())
            };
            ReverseWorld {
                maker_wire: wire(
                    "reverse maker",
                    lines.0,
                    Arc::new(ReverseMakerDoor(maker.clone())),
                ),
                relayer_wire: wire(
                    "reverse relayer",
                    lines.1,
                    Arc::new(ReverseRelayerDoor(relayer.clone())),
                ),
                plan,
                maker,
                relayer,
                funder: reverse_funder_key,
            }
        });
    let world = Rc::new(World {
        seed,
        plan: plan.clone(),
        network,
        chain: chain.clone(),
        ledger: ledger.clone(),
        server,
        maker: maker.clone(),
        seen,
        desk,
        cli_seed,
        own: own.address_at(0u32, Scope::External),
        user_key,
        other_key: key(seed, "cli-other-user"),
        maker_wire: Net::to(
            seed,
            "maker",
            plan.maker_line,
            clears,
            Arc::new(MakerDoor(maker.clone())),
            log.clone(),
        ),
        relayer_wire: Net::to(
            seed,
            "relayer",
            plan.relayer_line,
            clears,
            Arc::new(RelayerDoor(relayer)),
            log,
        ),
        depositing,
        reversing,
        elsewhere,
        scratch,
        start,
        born: Cell::new(false),
        born_at: Cell::new(0),
        unmade: Cell::new(false),
        concurrent: Cell::new(false),
        taken_over: Cell::new(false),
        branches: branches(seed),
        typed: Cell::new(0),
        killed: Cell::new(0),
        settles: Cell::new(0),
    });
    let payer = connect(&node, &chain, "payer", payer_key, false, &alarms);
    let mut background = vec![
        ("the chain", spawn_local(ticks(node.clone(), start))),
        ("the operator", spawn_local(operator.tend())),
        ("the maker", spawn_local(maker.tend())),
        ("the Zcash chain", spawn_local(world.clone().mine())),
        ("the payer", spawn_local(world.clone().fund())),
    ];
    if let Some(reversing) = &world.reversing {
        let maker = reversing.maker.clone();
        background.push(("the reverse maker", spawn_local(maker.tend())));
        if let Funded::Calls(_) = reversing.plan.funded {
            let other = Person::new(world.clone()).fund_calls();
            background.push(("the other wallet", spawn_local(other)));
        }
    }
    if world.depositing.is_some() {
        background.push(("the arrivals", spawn_local(world.clone().arrive(payer))));
        background.push((
            "the depositor",
            spawn_local(Person::new(world.clone()).deposits()),
        ));
    }
    let horizon = start + Duration::from_secs(plan.horizon());
    let person = spawn_local(Person::new(world.clone()).swaps());
    let person = ("the person", person);
    let persons = 1 + u64::from(world.depositing.is_some());
    tokio::select! {
        biased;
        () = sleep_until(alarms.until(horizon)) => {}
        () = async {
            while world.settles.get() < persons {
                sleep(Duration::from_secs(5)).await;
            }
            sleep_until(clears.max(Instant::now())).await;
            sleep(SETTLE).await;
        } => {}
    }
    let settled = world.settles.get() == persons;
    let shown = match (&world.depositing, settled) {
        (Some(_), true) => {
            let last = Person::new(world.clone()).last_deposit();
            match tokio::time::timeout(Duration::from_secs(DEPOSIT_TIME), last).await {
                Ok(result) => Some(result),
                Err(_) => Some(Err("the last deposit command never ended".into())),
            }
        }
        _ => None,
    };
    panics::end(background.into_iter().chain([person])).await;
    let path = world.scratch.0.join("wallet.sqlite");
    let known =
        zecswap_chain::zcash::Wallet::open(path, network).and_then(|wallet| wallet.accounts());
    let mut report = world.report(settled, shown, known.ok().map(|known| known.len()));
    report.failures.extend(alarms.failures(&[]));
    report
}

impl World {
    async fn mine(self: Rc<Self>) {
        while !self.born.get() {
            sleep(Duration::from_secs(1)).await;
        }
        for _ in 0..self.plan.sky.steady {
            self.ledger.tick(EPOCH + self.start.elapsed().as_secs());
        }
        loop {
            let now = EPOCH + self.start.elapsed().as_secs();
            let wait = match self.ledger.quick(now) {
                true => self.seed.between("zcash-quick-gap", now, 2, 9),
                false => SPACING,
            };
            sleep(Duration::from_secs(wait)).await;
            self.ledger.tick(EPOCH + self.start.elapsed().as_secs());
        }
    }

    async fn fund(self: Rc<Self>) {
        while !self.born.get() {
            sleep(Duration::from_secs(1)).await;
        }
        let when = match self.plan.funds {
            Funds::Unconfirmed => self.plan.typed_at().saturating_sub(SPACING),
            _ => SPACING,
        };
        sleep_until(self.start + Duration::from_secs(when)).await;
        for value in self.plan.notes() {
            self.ledger
                .pay(self.own, value, orchard::ValuePool::Ironwood);
        }
    }

    async fn arrive(self: Rc<Self>, payer: Settlement) {
        let Some(depositing) = &self.depositing else {
            return;
        };
        let mut arrivals = depositing.plan.arrivals.clone();
        arrivals.sort_by_key(|arrival| arrival.at);
        for arrival in arrivals {
            sleep_until(self.start + Duration::from_secs(arrival.at)).await;
            let index = match arrival.to {
                Spot::Index(index) => index,
                Spot::Shown => (0..REACH)
                    .find(|index| !self.deposited(*index))
                    .unwrap_or(0),
            };
            let to = depositing.addresses[index as usize];
            self.chain
                .node
                .note(format!("{} arrive for address #{index}", arrival.amount));
            for _ in 0..6 {
                match payer
                    .mint_test_token(self.chain.token, to, arrival.amount)
                    .await
                {
                    Err(e) if e.nothing_sent() => sleep(Duration::from_secs(20)).await,
                    _ => break,
                }
            }
        }
    }

    fn deposited(&self, index: u32) -> bool {
        let Some(depositing) = &self.depositing else {
            return false;
        };
        deposits::deposited(
            &self.chain.node,
            depositing.contract,
            depositing.addresses[index as usize],
        )
    }

    fn share(&self, branch: u32, index: u32) -> SecretShare {
        derive_user_keys(&self.cli_seed.zcash, NetworkType::Test, branch, index)
            .expect("the user's keys")
            .share
    }

    fn report(
        &self,
        settled: bool,
        shown: Option<Result<(), String>>,
        known: Option<usize>,
    ) -> Report<Plan, Ended> {
        let mut failures = Vec::new();
        let mut failed = BTreeSet::new();
        let mut fail = |check: u8, what: String| {
            if failed.insert(check) {
                failures.push(what);
            }
        };
        let kept = self.desk.kept.borrow().clone();
        let tip = self.ledger.tip().0;
        let facts = self.ledger.facts();
        let published = self.chain.node.published();
        let maker_swaps = self.maker.swaps();
        let mut quotes: Vec<B256> = Vec::new();
        let mut by_quote: BTreeMap<B256, Vec<&Kept>> = BTreeMap::new();
        for each in &kept {
            let Some(id) = desk::quote_id(&each.run) else {
                continue;
            };
            if !quotes.contains(&id) {
                quotes.push(id);
            }
            by_quote.entry(id).or_default().push(each);
        }
        if self.unmade.get() {
            fail(65, "`init` never made the wallet's account".into());
        }
        if self.concurrent.get() {
            fail(
                66,
                "a command worked in the directory while another was working in it".into(),
            );
        }
        if self.taken_over.get() {
            fail(
                68,
                "a command typed for another payer than its swap's was not refused before it did anything".into(),
            );
        }
        let mut indices: BTreeMap<(u32, u32), BTreeSet<B256>> = BTreeMap::new();
        for (id, saves) in &by_quote {
            for save in saves {
                if let Some(index) = desk::index_of(&save.run) {
                    indices.entry((save.branch, index)).or_default().insert(*id);
                }
            }
        }
        let reversed = self.desk.reversed.borrow().clone();
        for save in &reversed {
            let swap = &save.reverse.swap;
            indices
                .entry((save.branch, swap.index))
                .or_default()
                .insert(swap.swap_id);
        }
        for ((branch, index), ids) in &indices {
            if ids.len() > 1 {
                fail(
                    1,
                    format!(
                        "{} swaps share the keys of index {index} on key branch {branch}",
                        ids.len()
                    ),
                );
            }
        }
        let fee_key = self.seen.key(&self.maker.fee_address);
        let fees: Vec<u64> = fee_key.map_or(Vec::new(), |key| {
            let held = self.ledger.everything(key);
            held.iter().map(|note| note.value).collect()
        });
        let fee_quotes = by_quote
            .values()
            .filter(|saves| saves.iter().any(|save| desk::fee(&save.run).is_some()))
            .count();
        if fees.len() > fee_quotes {
            fail(
                2,
                format!(
                    "{} open fees were paid for the {fee_quotes} quotes the wallet paid one for",
                    fees.len()
                ),
            );
        }
        if let Some(over) = fees.iter().find(|fee| **fee > self.plan.max_open_fee) {
            fail(
                3,
                format!(
                    "an open fee of {over} zat was paid over the cap of {}",
                    self.plan.max_open_fee
                ),
            );
        }
        let refused_fee = match self.plan.fee {
            Fee::Transparent(_) => true,
            Fee::Asked(fee) => fee > self.plan.max_open_fee,
            Fee::None => false,
        };
        if refused_fee && (!fees.is_empty() || !kept.is_empty()) {
            fail(
                4,
                format!(
                    "the wallet went on with an open fee of {:?} under a cap of {}",
                    self.plan.fee, self.plan.max_open_fee
                ),
            );
        }
        let mut swaps = Vec::new();
        let mut shielded = 0;
        let mut paid_account = 0;
        let mut paid_elsewhere = 0;
        for id in &quotes {
            let saves = &by_quote[id];
            let branch = saves.first().map_or(0, |save| save.branch);
            let last = &saves.last().expect("a save").run;
            let swap_id = saves.iter().find_map(|save| desk::swap_id(&save.run));
            let opened =
                swap_id.and_then(|swap_id| maker_swaps.iter().find(|swap| swap.id == swap_id));
            let joint = opened.and_then(|opened| self.seen.key(&opened.joint));
            let index = desk::index_of(last).unwrap_or(u32::MAX);
            let first = saves.first().expect("a save");
            if first.run.to != first.given {
                fail(
                    51,
                    format!(
                        "swap #{index} was saved paying {} where the person typed --to {}",
                        self.whom(first.run.to.as_deref()),
                        self.whom(first.given.as_deref())
                    ),
                );
            }
            if let Some(save) = saves
                .iter()
                .find(|save| save.given.is_some() && save.run.to != save.given)
            {
                fail(
                    55,
                    format!(
                        "swap #{index} was saved paying {} under a typing that named {}",
                        self.whom(save.run.to.as_deref()),
                        self.whom(save.given.as_deref())
                    ),
                );
            }
            let payable = match self.plan.railgun {
                true => self.elsewhere.railgun.clone(),
                false => self.elsewhere.account.to_string(),
            };
            if let Some(save) = saves
                .iter()
                .find(|save| save.run.to.as_ref().is_some_and(|to| *to != payable))
            {
                fail(
                    57,
                    format!(
                        "swap #{index} was saved paying {}, which the command must refuse",
                        self.whom(save.run.to.as_deref())
                    ),
                );
            }
            if let Some(other) = saves.iter().find(|save| save.run.to != first.run.to) {
                fail(
                    52,
                    format!(
                        "swap #{index} went from paying {} to paying {}",
                        self.whom(first.run.to.as_deref()),
                        self.whom(other.run.to.as_deref())
                    ),
                );
            }
            let pays = first.run.to.as_deref();
            let received = joint.map_or(Vec::new(), |key| self.ledger.everything(key));
            let deposited = received.iter().filter(|note| note.mined <= tip).count();
            if deposited > 1 {
                fail(
                    5,
                    format!("swap #{index} was deposited to {deposited} times"),
                );
            }
            if self.plan.mood.cheats_on_terms() && deposited > 0 {
                fail(
                    6,
                    format!(
                        "the wallet deposited to swap #{index} though its maker was {:?}",
                        self.plan.mood
                    ),
                );
            }
            let built = saves
                .iter()
                .find(|save| desk::deposit(&save.run).is_some())
                .map(|save| save.wall);
            if let (Some(opened), Some(at)) = (opened, built)
                && opened.opened.t0.saturating_sub(at) + 2 * SLOT < MIN_TIME_TO_T0
            {
                fail(
                    7,
                    format!(
                        "the wallet built its deposit to swap #{index} {}s before t0",
                        opened.opened.t0.saturating_sub(at)
                    ),
                );
            }
            let recorded = swap_id.map(|swap_id| self.chain.recorded(swap_id));
            let stage = recorded.map(|recorded| recorded.stage);
            if let (Some(_), Some(recorded)) = (opened, recorded) {
                let z = self.share(branch, index);
                let word = z.to_be_bytes();
                let shown = published
                    .iter()
                    .any(|tx| tx.input.windows(32).any(|window| window == word));
                if shown && recorded.stage != CLAIMED {
                    fail(
                        8,
                        format!(
                            "the user's share of swap #{index} is public and the swap is at stage {}",
                            recorded.stage
                        ),
                    );
                }
                if recorded.stage == CLAIMED && recorded.secret != U256::from_be_bytes(word) {
                    fail(
                        9,
                        format!(
                            "swap #{index} was claimed with another secret than the user's share"
                        ),
                    );
                }
            }
            let swept: u64 = joint.map_or(0, |key| {
                let notes = self.ledger.everything(key);
                let spends = facts.iter().filter(|fact| {
                    fact.mined.is_some()
                        && notes
                            .iter()
                            .any(|note| fact.nullifiers.contains(&note.nullifier))
                });
                spends
                    .map(|fact| {
                        let paid = self.ledger.paid_by(fact.ordinal, OWN);
                        paid.iter().map(|(_, value)| value).sum::<u64>()
                    })
                    .sum()
            });
            let left = joint.map_or(0, |key| self.seen.unspent(key, 1));
            let finished = desk::finished(last);
            let finish = match (finished, stage) {
                (false, _) => Finish::Unfinished,
                (true, None) => Finish::Abandoned,
                (true, Some(CLAIMED)) => {
                    let proceeds = opened
                        .filter(|_| recorded.is_some_and(|swap| swap.paid_out))
                        .and_then(|opened| {
                            let amount = opened.opened.amount;
                            let net = if self.plan.railgun {
                                let railgun: &[u8] = match pays {
                                    None => &self.cli_seed.railgun[..],
                                    Some(to) if to == self.elsewhere.railgun => {
                                        &self.elsewhere.railgun_seed[..]
                                    }
                                    Some(_) => return None,
                                };
                                shielded_to(
                                    &self.chain,
                                    opened.id,
                                    (&self.cli_seed.zcash, railgun, branch),
                                    index,
                                    amount,
                                )?
                            } else {
                                let to = match pays {
                                    None => self.user_key.address(),
                                    Some(to) if to == self.elsewhere.account.to_string() => {
                                        self.elsewhere.account
                                    }
                                    Some(_) => return None,
                                };
                                self.chain
                                    .paid_to_account(opened.id, to, amount, 0)
                                    .then_some(amount)?
                            };
                            Some((amount, net))
                        });
                    if let Some((amount, net)) = proceeds {
                        match (self.plan.railgun, pays) {
                            (true, _) => shielded += net,
                            (false, None) => paid_account += net,
                            (false, Some(_)) => paid_elsewhere += net,
                        }
                        Finish::Paid(amount)
                    } else {
                        fail(
                            13,
                            format!(
                                "swap #{index} is marked finished without a verified payout to the user"
                            ),
                        );
                        Finish::Unfinished
                    }
                }
                (true, Some(REFUNDED)) if deposited > 0 => Finish::SweptBack(swept),
                (true, Some(REFUNDED)) => Finish::Cancelled,
                (true, Some(other)) => {
                    let what = match deposited {
                        0 => "with nothing deposited",
                        _ => "with its deposit in it",
                    };
                    fail(
                        10,
                        format!(
                            "swap #{index} is marked finished at stage {other} {what}: the run owes something"
                        ),
                    );
                    Finish::Unfinished
                }
            };
            if finished && stage != Some(CLAIMED) && left > 0 {
                fail(
                    11,
                    format!(
                        "swap #{index} is marked finished and its joint account still holds {left} the wallet no longer looks at"
                    ),
                );
            }
            let done = saves.iter().find(|save| desk::finished(&save.run));
            let sweep = done.and_then(|done| Some((done.tip, done.run.sweep?)));
            if let Some((tip, txid)) = sweep
                && self
                    .ledger
                    .mined(&txid)
                    .is_none_or(|mined| tip < mined + CONFIRMED)
            {
                fail(
                    64,
                    format!(
                        "swap #{index} was finished before its sweep back had {} confirmations",
                        CONFIRMED + 1
                    ),
                );
            }
            if let Finish::SweptBack(swept) = finish {
                let deposit = opened.map_or(0, |opened| opened.deposit_zat);
                if swept == 0 || swept > deposit {
                    fail(
                        12,
                        format!(
                            "swap #{index} was refunded and {swept} of its {deposit} came back to the wallet's own account"
                        ),
                    );
                }
            }
            if settled && !finished && !self.plan.mood.cheats_on_terms() {
                fail(
                    14,
                    format!(
                        "with time enough, swap #{index} was left unfinished at stage {stage:?}"
                    ),
                );
            }
            swaps.push(finish);
        }
        if !self.plan.railgun {
            let held = self.chain.token_balance(self.user_key.address());
            if held != paid_account {
                fail(
                    13,
                    format!("the user's account holds {held} of the {paid_account} claimed"),
                );
            }
            let given = self.chain.token_balance(self.elsewhere.account);
            if given != paid_elsewhere {
                fail(
                    67,
                    format!(
                        "the account the person gave holds {given} of the {paid_elsewhere} claimed to it"
                    ),
                );
            }
        }
        for saves in by_quote.values() {
            let first = saves.iter().find(|save| desk::finished(&save.run));
            let later = first.map(|first| saves.iter().filter(|save| save.wall > first.wall));
            if later.is_some_and(|mut later| later.any(|save| !desk::finished(&save.run))) {
                fail(15, "a swap marked finished was taken up again".into());
            }
        }
        let calm_end =
            self.plan.calm() && self.plan.kills.is_empty() && self.plan.funds != Funds::Short;
        if calm_end && settled {
            let unconfirmed = self.plan.funds == Funds::Unconfirmed;
            let unpaid = unconfirmed && matches!(self.plan.fee, Fee::Asked(_));
            let fine = swaps.iter().all(|finish| match (self.plan.mood, finish) {
                (_, Finish::Abandoned) if unpaid => true,
                (mood, Finish::Unfinished) if !mood.cheats_on_terms() => false,
                (Mood::Honest | Mood::NeverReadies | Mood::Vanishes | Mood::OpensFar, end) => {
                    matches!(end, Finish::Paid(_))
                }
                (Mood::CancelsEarly, end) => {
                    matches!(end, Finish::Cancelled | Finish::SweptBack(_))
                }
                (Mood::KeepsFee, end) => *end == Finish::Abandoned,
                (_, end) => matches!(end, Finish::Cancelled | Finish::Unfinished),
            });
            let expected = match refused_fee {
                true => swaps.is_empty(),
                false => {
                    let all = swaps.len() as u32 == self.plan.swaps;
                    fine && (all || self.plan.mood.cheats_on_terms())
                }
            };
            if !expected {
                fail(
                    17,
                    format!(
                        "in calm weather a {:?} maker asking {:?} left the command at {swaps:?}",
                        self.plan.mood, self.plan.fee
                    ),
                );
            }
        }
        let needed = self.plan.need();
        for saves in by_quote.values() {
            let Some(paid) = saves.iter().find(|save| desk::fee(&save.run).is_some()) else {
                continue;
            };
            let notes = self.ledger.holdings(OWN, paid.tip);
            let held: u64 = notes
                .iter()
                .filter(|note| note.spent.is_none())
                .map(|note| note.value)
                .sum();
            if held < needed {
                fail(
                    19,
                    format!(
                        "the wallet paid an open fee holding {held}, where the fee, the deposit and their transaction fees take {needed}"
                    ),
                );
            }
            let txid = desk::fee(&paid.run).expect("a fee");
            let mined = self.ledger.mined(&txid).is_some();
            let expires = paid.run.quote().expires_at;
            let sent = self.desk.met.borrow().iter().find_map(|met| {
                let out = Tear {
                    step: Step::FeeOut,
                    after: true,
                };
                (met.tear == out && met.wall >= paid.wall).then_some(met.wall)
            });
            let cleared = EPOCH + self.plan.clears;
            if let Some(sent) = sent
                && !mined
                && self.plan.kills.is_empty()
                && expires > sent.max(cleared) + 4 * 60
            {
                fail(
                    26,
                    format!(
                        "an open fee sent with {}s of its quote left, {}s of them in clear weather, was never mined",
                        expires - sent,
                        expires - sent.max(cleared)
                    ),
                );
            }
        }
        let open_reverse = reversed
            .last()
            .is_some_and(|save| !save.reverse.finished && save.reverse.joint_account.is_some());
        let open_joints = quotes
            .iter()
            .filter(|id| {
                let saves = &by_quote[*id];
                let last = &saves.last().expect("a save").run;
                !desk::finished(last) && last.joint()
            })
            .count()
            + usize::from(open_reverse);
        if let Some(known) = known
            && known > 1 + open_joints
        {
            fail(
                24,
                format!(
                    "the wallet still knows {} joint accounts, where {open_joints} swaps are unfinished",
                    known - 1
                ),
            );
        }
        if self.plan.stale {
            let kept_aside = std::fs::read_dir(&self.scratch.0)
                .into_iter()
                .flatten()
                .flatten();
            let mut kept_aside = kept_aside.filter(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                let stale = std::fs::read(entry.path()).unwrap_or_default();
                name.starts_with("swap.json.finished-") && stale.starts_with(b"{\"version\": 1")
            });
            if kept_aside.next().is_none() {
                fail(25, "the other version's swap.json was lost".into());
            }
        }
        let branch = zecswap_cli::store::Store::new(&self.scratch.0)
            .key_branch()
            .unwrap_or(0);
        let used: BTreeSet<u32> = kept
            .iter()
            .filter(|save| save.branch == branch)
            .filter_map(|save| desk::index_of(&save.run))
            .chain(
                reversed
                    .iter()
                    .filter(|save| save.branch == branch)
                    .map(|save| save.reverse.swap.index),
            )
            .collect();
        let next = self.desk.read::<u32>(desk::NEXT_INDEX).unwrap_or(0);
        if used.iter().any(|index| *index >= next) {
            fail(
                18,
                format!("a swap used an index at or past the next one, {next}"),
            );
        }
        let skipped = zecswap_cli::number(next) - used.len() as u32;
        if let Some(depositing) = &self.depositing {
            self.deposit_checks(depositing, settled, shown, &mut fail);
        }
        let reversal = self
            .reversing
            .as_ref()
            .map(|reversing| self.reverse_checks(reversing, &reversed, settled, &mut fail));
        let own: u64 = {
            let held = self.ledger.everything(OWN);
            let left = held.iter().filter(|note| note.spent.is_none());
            left.map(|note| note.value).sum()
        };
        let stage = quotes.last().and_then(|id| {
            let saves = &by_quote[id];
            let swap_id = saves.iter().find_map(|save| desk::swap_id(&save.run))?;
            Some(self.chain.recorded(swap_id).stage)
        });
        let mut trace = self.chain.node.trace();
        trace.push("the Zcash chain:".into());
        trace.extend(self.ledger.trace());
        Report {
            seed: self.seed.0,
            plan: self.plan.clone(),
            ended: Some(Ended {
                swaps,
                reversed: reversal,
                skipped,
                typed: self.typed.get(),
                killed: self.killed.get(),
                own,
                shielded,
            }),
            stage,
            failures,
            trace,
        }
    }

    fn whom(&self, to: Option<&str>) -> &'static str {
        let given = [
            self.elsewhere.railgun.clone(),
            self.elsewhere.account.to_string(),
            self.elsewhere.zcash.clone(),
        ];
        match to {
            None => "this wallet",
            Some(to) if given.iter().any(|given| given == to) => "the address the person gave",
            Some(_) => "an address the person mistyped",
        }
    }

    fn reverse_checks(
        &self,
        reversing: &ReverseWorld,
        saves: &[desk::Reversed],
        settled: bool,
        fail: &mut impl FnMut(u8, String),
    ) -> Reversal {
        let (Some(first), Some(last)) = (saves.first(), saves.last()) else {
            return Reversal::Abandoned;
        };
        let swap = &last.reverse.swap;
        let (id, index) = (swap.swap_id, swap.index);
        let branch = saves.first().map_or(0, |save| save.branch);
        if first.reverse.to != first.given {
            fail(
                53,
                format!(
                    "reverse swap #{index} was saved sending its ZEC to {} where the person typed --to {}",
                    self.whom(first.reverse.to.as_deref()),
                    self.whom(first.given.as_deref())
                ),
            );
        }
        if let Some(save) = saves
            .iter()
            .find(|save| save.given.is_some() && save.reverse.to != save.given)
        {
            fail(
                56,
                format!(
                    "reverse swap #{index} was saved sending its ZEC to {} under a typing that named {}",
                    self.whom(save.reverse.to.as_deref()),
                    self.whom(save.given.as_deref())
                ),
            );
        }
        if let Some(save) = saves.iter().find(|save| {
            save.reverse
                .to
                .as_ref()
                .is_some_and(|to| *to != self.elsewhere.zcash)
        }) {
            fail(
                58,
                format!(
                    "reverse swap #{index} was saved sending its ZEC to {}, which the command must refuse",
                    self.whom(save.reverse.to.as_deref())
                ),
            );
        }
        if let Some(other) = saves
            .iter()
            .find(|save| save.reverse.to != first.reverse.to)
        {
            fail(
                54,
                format!(
                    "reverse swap #{index} went from sending its ZEC to {} to sending it to {}",
                    self.whom(first.reverse.to.as_deref()),
                    self.whom(other.reverse.to.as_deref())
                ),
            );
        }
        let home = match first.reverse.to.as_deref() {
            Some(to) if to == self.elsewhere.zcash => STRANGER,
            _ => OWN,
        };
        let (t0, t1) = (swap.quote.ready_deadline, swap.quote.refund_after);
        let open_at = |block: u64| self.chain.recorded_at(id, block).stage == 1;
        let deadlines = || {
            saves
                .iter()
                .filter_map(|save| save.reverse.swap.ready_signed_until)
        };
        let mut refund_heard = None;
        for heard in reversing
            .relayer
            .heard()
            .iter()
            .filter(|heard| heard.id == id)
        {
            let before = |save: &&desk::Reversed| save.at <= heard.at;
            match heard.errand {
                Errand::Ready(deadline) => {
                    let saved = saves
                        .iter()
                        .filter(before)
                        .any(|save| save.reverse.swap.ready_signed_until >= Some(deadline));
                    if !saved {
                        fail(
                            40,
                            format!(
                                "block {}: the relayer heard a ready of reverse swap #{index} signed until {deadline} that the wallet had not saved",
                                heard.at
                            ),
                        );
                    }
                    let wanted = saves
                        .iter()
                        .find(|save| save.reverse.refund_wanted)
                        .map(|save| save.at);
                    if wanted.is_some_and(|at| at < heard.at) {
                        fail(
                            50,
                            format!(
                                "block {}: the relayer heard a ready of reverse swap #{index} after the person asked for the USDC back",
                                heard.at
                            ),
                        );
                    }
                    if let Some(at) = refund_heard {
                        fail(
                            41,
                            format!(
                                "block {}: the relayer heard a ready of reverse swap #{index} after its refund at block {at}",
                                heard.at
                            ),
                        );
                    }
                }
                Errand::Refund => {
                    refund_heard.get_or_insert(heard.at);
                    let saved = saves
                        .iter()
                        .filter(before)
                        .any(|save| save.reverse.swap.refunding);
                    if !saved {
                        fail(
                            42,
                            format!(
                                "block {}: the relayer heard a refund of reverse swap #{index} the wallet had not saved",
                                heard.at
                            ),
                        );
                    }
                    let landing = deadlines()
                        .filter(|until| heard.time < t0 && heard.time <= *until)
                        .max();
                    if let Some(until) = landing.filter(|_| open_at(heard.at)) {
                        fail(
                            43,
                            format!(
                                "block {}: the relayer heard a refund of reverse swap #{index} while a ready signed until {until} may land",
                                heard.at
                            ),
                        );
                    }
                }
                Errand::Funding(_) => {}
            }
        }
        if let Some(first) = saves.iter().find(|save| save.reverse.finished)
            && saves
                .iter()
                .any(|save| save.wall > first.wall && !save.reverse.finished)
        {
            fail(
                44,
                "a reverse swap marked finished was taken up again".into(),
            );
        }
        let recorded = self.chain.recorded(id);
        let escrow = reversing
            .maker
            .escrows()
            .into_iter()
            .find(|escrow| escrow.id == id);
        let joint = escrow
            .as_ref()
            .and_then(|escrow| self.seen.key(&escrow.joint));
        let (received, short) = joint.map_or((0, false), |key| {
            let notes = self.ledger.everything(key);
            let mut swept = (0, false);
            for fact in self.ledger.facts() {
                let spent: u64 = notes
                    .iter()
                    .filter(|note| fact.nullifiers.contains(&note.nullifier))
                    .map(|note| note.value)
                    .sum();
                if fact.mined.is_none() || spent == 0 {
                    continue;
                }
                let paid = self.ledger.paid_by(fact.ordinal, home);
                let paid: u64 = paid.iter().map(|(_, value)| value).sum();
                swept = (swept.0 + paid, swept.1 || paid + fact.fee != spent);
            }
            swept
        });
        let finished = last.reverse.finished;
        let reversal = match (finished, recorded.stage) {
            (false, _) => Reversal::Unfinished,
            (true, 0) => Reversal::Abandoned,
            (true, CLAIMED) => Reversal::Received(received),
            (true, REFUNDED) => Reversal::Refunded,
            (true, stage) => {
                fail(
                    45,
                    format!(
                        "reverse swap #{index} is marked finished at stage {stage}: the run owes something"
                    ),
                );
                Reversal::Unfinished
            }
        };
        let deposit = escrow.as_ref().map_or(0, |escrow| escrow.deposit_zat);
        if let Reversal::Received(received) = reversal {
            let left = joint.map_or(0, |key| self.seen.unspent(key, 1));
            if received == 0 || received > deposit || left > 0 || short {
                fail(
                    46,
                    format!(
                        "reverse swap #{index} was claimed, and {received} of its {deposit} reached the wallet, {left} left behind{}",
                        if short {
                            ", less than all it held but the fee"
                        } else {
                            ""
                        }
                    ),
                );
            }
        }
        if let Some(done) = saves.iter().find(|save| save.reverse.finished) {
            let recorded = self.chain.recorded_at(id, done.at);
            let deep = self
                .chain
                .recorded_at(id, done.at.saturating_sub(READY_DEPTH));
            if recorded.stage == REFUNDED && !deep.paid_out {
                fail(
                    61,
                    format!(
                        "reverse swap #{index} was finished as refunded before its payout was {READY_DEPTH} blocks deep"
                    ),
                );
            }
            let sweep = done.reverse.receive;
            let mined = sweep.and_then(|txid| self.ledger.mined(&txid));
            if recorded.stage == CLAIMED && mined.is_none_or(|mined| done.tip < mined + CONFIRMED) {
                fail(
                    62,
                    format!(
                        "reverse swap #{index} was finished before its sweep had {} confirmations",
                        CONFIRMED + 1
                    ),
                );
            }
        }
        let asked = saves
            .iter()
            .position(|save| save.reverse.refund_wanted && !save.reverse.accepted);
        if asked.is_some_and(|asked| saves[asked..].iter().any(|save| save.reverse.accepted)) {
            fail(
                63,
                format!(
                    "reverse swap #{index} was accepted after the person asked for the USDC back"
                ),
            );
        }
        if reversal == Reversal::Refunded && reversing.plan.service != ReverseService::SkipsPayouts
        {
            let amount = escrow.as_ref().map_or(0, |escrow| escrow.terms.amount);
            let held = shielded_to(
                &self.chain,
                id,
                (&self.cli_seed.zcash, &self.cli_seed.railgun, branch),
                index,
                amount,
            );
            if held.is_none() {
                fail(
                    47,
                    format!(
                        "reverse swap #{index} was refunded and its {amount} never reached the refund note"
                    ),
                );
            }
        }
        let payouts_skipped =
            reversing.plan.service == ReverseService::SkipsPayouts && recorded.stage == REFUNDED;
        let now = self.chain.node.head().1;
        let after_t1 = now >= t1;
        let long_after = now >= t1 + 60 * 60;
        if (settled || long_after)
            && after_t1
            && reversal == Reversal::Unfinished
            && !payouts_skipped
        {
            fail(
                48,
                format!(
                    "with time enough, reverse swap #{index} was left unfinished at stage {}",
                    recorded.stage
                ),
            );
        }
        let plan = &reversing.plan;
        let calm = self.plan.calm() && plan.kills.is_empty() && plan.refund_at.is_none();
        if calm && settled && after_t1 && !payouts_skipped {
            let fine = match plan.mood {
                ReverseMood::Honest => matches!(reversal, Reversal::Received(_)),
                ReverseMood::NeverDeposits
                | ReverseMood::DepositsLess
                | ReverseMood::NeverClaims => reversal == Reversal::Refunded,
                _ => reversal != Reversal::Unfinished,
            };
            if !fine {
                fail(
                    49,
                    format!(
                        "in calm weather a {:?} reverse maker left the command at {reversal:?}",
                        plan.mood
                    ),
                );
            }
        }
        reversal
    }

    fn deposit_checks(
        &self,
        depositing: &Depositing,
        settled: bool,
        shown: Option<Result<(), String>>,
        fail: &mut impl FnMut(u8, String),
    ) {
        let saved = self.desk.pending.borrow().clone();
        let heard = depositing.relayer.heard();
        for heard in &heard {
            let first = saved.iter().any(|(at, pending)| {
                keccak256(pending.request.signature) == heard.key && *at <= heard.at
            });
            if !first && !heard.rescue {
                fail(
                    20,
                    format!(
                        "the relayer heard a deposit from {} at {} that the command had not saved first",
                        heard.from, heard.time
                    ),
                );
            }
        }
        let asks = depositing.relayer.asks();
        let worth = |balance: u128| {
            balance >= asks.min_value && deposit_fee(asks.fee, asks.fee_bps, balance) < balance
        };
        let delivers = depositing.plan.service.delivers();
        if let Some(pending) = self.desk.read::<desk::Pending>(desk::PENDING) {
            let request = &pending.request;
            let held = self.chain.token_balance(request.from);
            let now = zecswap_chain::evm::wall_now();
            let dead = request.valid_before <= now || held < request.value;
            if dead && worth(held) && settled && delivers {
                fail(
                    21,
                    format!(
                        "deposit.json holds a request that can no longer land, while its address holds {held}"
                    ),
                );
            }
        }
        if let Some(Err(e)) = &shown
            && settled
            && delivers
        {
            fail(
                22,
                format!("the last deposit command failed: {}", person::brief(e)),
            );
        }
        if settled && delivers && matches!(shown, Some(Ok(()))) {
            for (index, from) in depositing.addresses.iter().enumerate() {
                let held = self.chain.token_balance(*from);
                if worth(held) && (index as u32) < 20 {
                    fail(23, format!("{held} is stuck at deposit address #{index}"));
                }
                let vault = self.chain.token_balance(depositing.vaults[index]);
                if vault > asks.fee {
                    fail(23, format!("{vault} is stuck in the vault of #{index}"));
                }
            }
        }
    }
}
