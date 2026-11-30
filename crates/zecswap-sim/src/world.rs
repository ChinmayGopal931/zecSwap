use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll};

use alloy::primitives::{Address, B256, Bytes, U256, address};
use alloy::providers::MULTICALL3_ADDRESS;
use alloy::providers::bindings::IMulticall3;
use alloy::signers::local::PrivateKeySigner;
use alloy::sol;
use alloy::sol_types::{SolCall, SolEvent, SolValue};
use zecswap_chain::evm::{IErc20, IRailgun, Shielded, simulate_wall, wall_now};
use zecswap_core::{NetworkType, PublicShare, SecretShare, SwapContext, Terms, derive_user_keys};
use zecswap_railgun::{Keys as RailgunKeys, ShieldCiphertext, ShieldNote};

use crate::node::Node;
use crate::seed::Seed;

pub const EPOCH: u64 = 1_800_000_000;
pub const CHAIN_ID: u64 = 11_155_111;
pub const RAILGUN: Address = address!("eCFCf3b4eC647c4Ca6D49108b311b7a7C9543fea");
pub const MIN_WINDOW: u64 = 30 * 60;
pub const LATE_WINDOW: u64 = 60 * 60;
pub const UNIT: u128 = 5_000_000;
pub const UNIT_ZAT: u64 = 10_000_000;
const ETHER: u128 = 1_000_000_000_000_000_000;

sol! {
    struct TermsWords {
        address maker;
        address token;
        uint128 amount;
        uint256[2] makerKey;
        uint256[2] userKey;
        address user;
        uint64 t0;
        uint64 t1;
        bytes32 payoutNote;
    }

    struct SwapWords {
        bytes32 termsHash;
        uint8 stage;
        bool paidOut;
        uint256 secret;
    }

    struct ShieldedWords {
        address from;
        bytes32 npk;
        address token;
        uint120 value;
        bytes32 ciphertextHash;
    }

    struct CiphertextWords {
        bytes32[3] encryptedBundle;
        bytes32 shieldKey;
    }

    function mint(address to, uint256 amount) external;
    function open(address token, uint128 amount, uint256[2] makerKey, uint256[2] userKey, address user, uint64 t0, uint64 t1, bytes32 payoutNote) external returns (bytes32 id);
    function ready(bytes32 id, TermsWords terms) external;
    function payout(bytes32 id, TermsWords terms, bytes32 npk, CiphertextWords ciphertext, uint128 fee, bytes signature) external;
    function refundPayout(bytes32 id, TermsWords terms, bytes32 npk, CiphertextWords ciphertext, uint128 fee, bytes signature) external;
    function approve(address spender, uint256 amount) external returns (bool);
    function deposit(address token, uint256 amount) external;
    function balanceOf(address owner) external view returns (uint256);
    function claim(bytes32 id, TermsWords terms, uint256 userSecret) external;
    function refund(bytes32 id, TermsWords terms, uint256 makerSecret) external;
    function getSwap(bytes32 id) external view returns (SwapWords);
    function count() external view returns (uint256);
    function shielded(uint256 index) external view returns (ShieldedWords);
    event PaidTo(bytes32 indexed id, address indexed to, address relayer, uint256 fee);
}

pub fn wall() -> u64 {
    wall_now()
}

pub fn key(seed: Seed, who: &str) -> PrivateKeySigner {
    PrivateKeySigner::from_bytes(&B256::from(seed.bytes::<32>(who))).expect("a signing key")
}

pub(crate) fn artifact(name: &str) -> Vec<u8> {
    let path = format!(
        "{}/../../contracts/out/{name}.sol/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{path}: {e}; run `forge build` in contracts/ first"));
    let artifact: serde_json::Value = serde_json::from_str(&text).expect("a build artifact");
    let code: Bytes = serde_json::from_value(artifact["bytecode"]["object"].clone())
        .expect("the artifact's creation code");
    code.to_vec()
}

fn share_words(share: &PublicShare) -> [U256; 2] {
    let bytes = share.to_affine_bytes();
    [
        U256::from_be_slice(&bytes[..32]),
        U256::from_be_slice(&bytes[32..]),
    ]
}

pub fn terms_words(terms: &Terms) -> TermsWords {
    TermsWords {
        maker: terms.maker.into(),
        token: terms.token.into(),
        amount: terms.amount,
        makerKey: share_words(&terms.maker_share),
        userKey: share_words(&terms.user_share),
        user: terms.user.into(),
        t0: terms.t0,
        t1: terms.t1,
        payoutNote: terms.payout_note.into(),
    }
}

#[derive(Clone)]
pub struct Chain {
    pub node: Node,
    pub contract: Address,
    pub token: Address,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub stage: u8,
    pub paid_out: bool,
    pub secret: U256,
    pub terms_hash: B256,
}

pub(crate) fn received_shield<'a>(
    receipts: impl Iterator<Item = &'a Shielded>,
    token: Address,
    keys: &RailgunKeys,
    expected: &ShieldNote,
    gross: u128,
) -> Option<u128> {
    let mut matching = receipts.filter(|receipt| receipt.note.npk == expected.npk);
    let receipt = matching.next()?;
    let fee = gross / 400; // Railgun charges 25 basis points.
    (matching.next().is_none()
        && receipt.token == token
        && receipt.value == gross - fee
        && receipt.fee == fee
        && receipt.note == *expected
        && keys.open(&receipt.note).is_some())
    .then_some(receipt.value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_recoverable_receipt_for_the_right_token_and_net_counts() {
        let keys = RailgunKeys::from_seed(&[7; 64], 0);
        let other = RailgunKeys::from_seed(&[6; 64], 0);
        let note = keys.note(&[9; 32]).unwrap();
        let token = Address::repeat_byte(1);
        let receipt = Shielded {
            note: note.clone(),
            token,
            value: 39_901,
            fee: 100,
        };
        let check = |notes: &[Shielded]| received_shield(notes.iter(), token, &keys, &note, 40_001);
        assert_eq!(check(std::slice::from_ref(&receipt)), Some(39_901));
        assert_eq!(
            received_shield(std::iter::once(&receipt), token, &other, &note, 40_001),
            None
        );
        assert_eq!(check(&[]), None);
        assert_eq!(check(&[receipt.clone(), receipt.clone()]), None);
        let mut unreadable = receipt.clone();
        unreadable.note.ciphertext.encrypted_bundle[0][0] ^= 1;
        for invalid in [
            unreadable,
            Shielded {
                value: 39_900,
                ..receipt.clone()
            },
            Shielded {
                fee: 101,
                ..receipt.clone()
            },
            Shielded {
                token: Address::repeat_byte(2),
                ..receipt.clone()
            },
            Shielded {
                note: other.note(&[9; 32]).unwrap(),
                ..receipt
            },
        ] {
            assert_eq!(check(&[invalid]), None);
        }
    }
}

impl Chain {
    pub fn deploy(node: &Node, multicall: bool) -> Self {
        let deployer = address!("d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0");
        let create = |code: Vec<u8>| {
            node.transact(deployer, None, code.into())
                .1
                .expect("a deployed contract")
        };
        node.place(create(artifact("MockRailgun")), RAILGUN);
        let token = create(artifact("TestToken"));
        let mut code = artifact("ZecSwap");
        code.extend_from_slice(
            &(U256::from(MIN_WINDOW), U256::from(LATE_WINDOW), RAILGUN).abi_encode(),
        );
        let contract = create(code);
        if multicall {
            node.place(create(IMulticall3::BYTECODE.to_vec()), MULTICALL3_ADDRESS);
        }
        Self {
            node: node.clone(),
            contract,
            token,
        }
    }

    pub fn deploy_deposits(&self) -> Address {
        let deployer = address!("d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0");
        let mut code = artifact("Deposits");
        code.extend_from_slice(&(self.token, RAILGUN, Address::ZERO).abi_encode());
        self.node
            .transact(deployer, None, code.into())
            .1
            .expect("a deployed contract")
    }

    pub fn context(&self, quote_id: B256) -> SwapContext {
        SwapContext {
            chain_id: CHAIN_ID,
            contract: self.contract.into(),
            quote_id: quote_id.0,
        }
    }

    pub fn fund(&self, who: Address) {
        self.node.fund(who, U256::from(10 * ETHER));
    }

    pub fn mint(&self, to: Address, amount: u128) {
        let amount = U256::from(amount);
        let call = mintCall { to, amount }.abi_encode();
        self.node.transact(to, Some(self.token), call.into());
    }

    pub fn stock(&self, maker: Address, amount: u128) {
        self.mint(maker, amount);
        let amount = U256::from(amount);
        let call = |from, to, data: Vec<u8>| self.node.transact(from, Some(to), data.into());
        let approval = approveCall {
            spender: self.contract,
            amount,
        };
        call(maker, self.token, approval.abi_encode());
        let inventory = depositCall {
            token: self.token,
            amount,
        };
        call(maker, self.contract, inventory.abi_encode());
    }

    pub fn recorded(&self, id: B256) -> Recorded {
        self.recorded_at(id, self.node.head().0)
    }

    pub fn recorded_at(&self, id: B256, block: u64) -> Recorded {
        let out = self
            .node
            .view_at(block, self.contract, getSwapCall { id }.abi_encode().into())
            .expect("the contract answers getSwap");
        let swap = getSwapCall::abi_decode_returns(&out).expect("a swap record");
        Recorded {
            stage: swap.stage,
            paid_out: swap.paidOut,
            secret: swap.secret,
            terms_hash: swap.termsHash,
        }
    }

    pub fn would_claim(&self, id: B256, terms: &Terms, z: &SecretShare) -> bool {
        self.would_claim_at(id, terms, z, self.node.head().0)
    }

    pub fn would_claim_at(&self, id: B256, terms: &Terms, z: &SecretShare, block: u64) -> bool {
        let call = claimCall {
            id,
            terms: terms_words(terms),
            userSecret: U256::from_be_bytes(z.to_be_bytes()),
        };
        self.node
            .view_at(block, self.contract, call.abi_encode().into())
            .is_ok()
    }

    pub fn would_refund(&self, id: B256, terms: &Terms, e: &SecretShare) -> bool {
        self.would_refund_at(id, terms, e, self.node.head().0)
    }

    pub fn would_refund_at(&self, id: B256, terms: &Terms, e: &SecretShare, block: u64) -> bool {
        let call = refundCall {
            id,
            terms: terms_words(terms),
            makerSecret: U256::from_be_bytes(e.to_be_bytes()),
        };
        self.node
            .view_at(block, self.contract, call.abi_encode().into())
            .is_ok()
    }

    pub fn token_balance(&self, owner: Address) -> u128 {
        self.token_balance_at(owner, self.node.head().0)
    }

    pub(crate) fn paid_to_account(&self, id: B256, recipient: Address, amount: u128) -> bool {
        let logs = self.node.logs();
        let mut payouts = logs
            .iter()
            .filter(|l| l.log.address == self.contract)
            .filter_map(|l| {
                let paid = PaidTo::decode_log(&l.log).ok()?;
                (paid.id == id).then_some((l.tx, paid))
            });
        let Some((tx, paid)) = payouts.next() else {
            return false;
        };
        if payouts.next().is_some() || paid.to != recipient || !paid.fee.is_zero() {
            return false;
        }
        let mut transfers = logs
            .iter()
            .filter(|l| l.tx == tx && l.log.address == self.token)
            .filter_map(|l| IErc20::Transfer::decode_log(&l.log).ok())
            .filter(|transfer| transfer.from == self.contract);
        transfers.next().is_some_and(|transfer| {
            transfer.to == recipient && transfer.value == U256::from(amount)
        }) && transfers.next().is_none()
    }

    pub fn token_balance_at(&self, owner: Address, block: u64) -> u128 {
        let call = balanceOfCall { owner }.abi_encode();
        let out = self
            .node
            .view_at(block, self.token, call.into())
            .expect("the token answers balanceOf");
        balanceOfCall::abi_decode_returns(&out)
            .expect("a balance")
            .to()
    }

    pub fn shielded(&self) -> Vec<(B256, u128)> {
        let notes = self.notes_at(self.node.head().0);
        notes
            .into_iter()
            .map(|(_, npk, value)| (npk, value))
            .collect()
    }

    /// Ciphertexts a wallet can actually recover from the canonical Railgun logs.
    pub(crate) fn mined_shields(&self) -> Vec<(B256, Shielded)> {
        let mut notes = Vec::new();
        for logged in self.node.logs() {
            if logged.log.address != RAILGUN
                || logged.log.topics().first() != Some(&IRailgun::Shield::SIGNATURE_HASH)
            {
                continue;
            }
            let event =
                IRailgun::Shield::decode_log_data(&logged.log.data).expect("a mined Shield event");
            assert_eq!(
                event.commitments.len(),
                event.shieldCiphertext.len(),
                "missing shield ciphertext"
            );
            assert_eq!(
                event.commitments.len(),
                event.fees.len(),
                "missing shield fee"
            );
            for ((preimage, ciphertext), fee) in event
                .commitments
                .into_iter()
                .zip(event.shieldCiphertext)
                .zip(event.fees)
            {
                assert_eq!(preimage.token.tokenType, 0, "expected an ERC-20 shield");
                assert_eq!(
                    preimage.token.tokenSubID,
                    U256::ZERO,
                    "expected an ERC-20 shield"
                );
                notes.push((
                    logged.tx,
                    Shielded {
                        token: preimage.token.tokenAddress,
                        value: preimage.value.to(),
                        fee: fee.try_into().expect("a shield fee"),
                        note: ShieldNote {
                            npk: preimage.npk.0,
                            ciphertext: ShieldCiphertext {
                                encrypted_bundle: ciphertext.encryptedBundle.map(|word| word.0),
                                shield_key: ciphertext.shieldKey.0,
                            },
                        },
                    },
                ));
            }
        }
        notes
    }

    pub fn notes_at(&self, block: u64) -> Vec<(Address, B256, u128)> {
        let read = |data: Vec<u8>| {
            self.node
                .view_at(block, RAILGUN, data.into())
                .expect("Railgun answers")
        };
        let count: u64 = countCall::abi_decode_returns(&read(countCall {}.abi_encode()))
            .expect("a count")
            .to();
        (0..count)
            .map(|index| {
                let call = shieldedCall {
                    index: U256::from(index),
                };
                let note = shieldedCall::abi_decode_returns(&read(call.abi_encode()))
                    .expect("a shielded note");
                (note.from, note.npk, note.value.to())
            })
            .collect()
    }
}

#[derive(Default)]
pub struct Shares(Mutex<BTreeMap<u32, [u8; 32]>>);

impl Shares {
    pub fn of(&self, user_seed: &[u8; 64], index: u32) -> Option<SecretShare> {
        let mut known = self.0.lock().unwrap();
        let word = match known.get(&index) {
            Some(word) => *word,
            None => {
                let keys = derive_user_keys(user_seed, NetworkType::Test, 0, index).ok()?;
                *known.entry(index).or_insert(keys.share.to_be_bytes())
            }
        };
        SecretShare::from_be_bytes(&word).ok()
    }
}

pub struct Skewed<T> {
    skew: i64,
    inner: Pin<Box<dyn Future<Output = T>>>,
}

impl<T> Skewed<T> {
    pub fn new(skew: i64, inner: impl Future<Output = T> + 'static) -> Self {
        Self {
            skew,
            inner: Box::pin(inner),
        }
    }
}

impl<T> Future for Skewed<T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let _restored = Restored(simulate_wall(Some(EPOCH as i64 + self.skew)));
        self.inner.as_mut().poll(cx)
    }
}

struct Restored(Option<i64>);

impl Drop for Restored {
    fn drop(&mut self) {
        simulate_wall(self.0);
    }
}
