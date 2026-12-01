use ark_bn254::Fr;
use ark_ff::{BigInteger, PrimeField};
use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::IsIdentity;
use hmac::{Hmac, Mac};
use light_poseidon::{Poseidon, PoseidonHasher};
use sha2::{Digest, Sha256, Sha512};
use zeroize::Zeroizing;

use crate::note::{OutputCiphertext, Received, ShieldNote};
use crate::{Error, address, babyjubjub};

const SPENDING_PATH: [u32; 4] = [44, 1984, 0, 0];
const EVM: u8 = 0;
const FIELD: [u8; 32] = [
    0x30, 0x64, 0x4e, 0x72, 0xe1, 0x31, 0xa0, 0x29, 0xb8, 0x50, 0x45, 0xb6, 0x81, 0x81, 0x58, 0x5d,
    0x28, 0x33, 0xe8, 0x48, 0x79, 0xb9, 0x70, 0x91, 0x43, 0xe1, 0xf5, 0x93, 0xf0, 0x00, 0x00, 0x01,
];
const VIEWING_PATH: [u32; 4] = [420, 1984, 0, 0];

pub struct Keys {
    viewing_key: Zeroizing<[u8; 32]>,
    receiver: Receiver,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receiver {
    pub master_public_key: [u8; 32],
    pub viewing_public_key: [u8; 32],
}

impl Keys {
    pub fn from_seed(seed: &[u8], index: u32) -> Self {
        #[cfg(feature = "sim")]
        if let Some(keys) = derived::again(seed, index) {
            return keys;
        }
        let spending_key = derive(seed, &SPENDING_PATH, index);
        let viewing_key = derive(seed, &VIEWING_PATH, index);

        let spending_public_key = babyjubjub::public_key(&spending_key);
        let nullifying_key = poseidon(&[Fr::from_be_bytes_mod_order(&*viewing_key)]);
        let master_public_key =
            poseidon(&[spending_public_key.x, spending_public_key.y, nullifying_key]);
        let receiver = Receiver {
            master_public_key: to_bytes(&master_public_key),
            viewing_public_key: ed25519_public_key(&viewing_key),
        };
        let keys = Self {
            viewing_key,
            receiver,
        };
        #[cfg(feature = "sim")]
        derived::keep(seed, index, &keys);
        keys
    }

    pub fn receiver(&self) -> Receiver {
        self.receiver
    }

    pub fn address(&self) -> String {
        address::encode(&self.receiver)
    }

    pub fn note(&self, entropy: &[u8; 32]) -> Result<ShieldNote, Error> {
        let note = ShieldNote::new(&self.receiver, entropy);
        match self.open(&note) {
            Some(_) => Ok(note),
            None => Err(Error::UnopenableNote),
        }
    }

    pub fn open(&self, note: &ShieldNote) -> Option<[u8; 16]> {
        let random = note.decrypt_random(&self.viewing_key)?;
        (note.npk == note_public_key(&self.receiver.master_public_key, &random)).then_some(random)
    }

    pub fn receive(&self, commitment: &[u8; 32], output: &OutputCiphertext) -> Option<Received> {
        output.open(
            &self.viewing_key,
            &self.receiver.master_public_key,
            commitment,
        )
    }
}

impl Receiver {
    pub fn from_address(address: &str, chain_id: u64) -> Result<Self, Error> {
        match address::decode(address)? {
            (receiver, None) => Ok(receiver),
            (receiver, Some((EVM, id))) if id == chain_id => Ok(receiver),
            _ => Err(Error::Address("it is for another chain")),
        }
    }

    pub fn address(&self) -> String {
        address::encode(self)
    }

    pub fn note(&self, entropy: &[u8; 32]) -> Result<ShieldNote, Error> {
        receivable(self)?;
        Ok(ShieldNote::new(self, entropy))
    }
}

pub(crate) fn receivable(receiver: &Receiver) -> Result<(), Error> {
    if receiver.master_public_key >= FIELD {
        return Err(Error::Address("its master public key is past the field"));
    }
    let point = CompressedEdwardsY(receiver.viewing_public_key)
        .decompress()
        .filter(|point| point.compress().to_bytes() == receiver.viewing_public_key)
        .ok_or(Error::Address("its viewing key is no point"))?;
    if point.is_identity() || !point.is_torsion_free() {
        return Err(Error::Address("its viewing key has a small order"));
    }
    Ok(())
}

#[cfg(feature = "sim")]
mod derived {
    use std::cell::RefCell;

    use zeroize::Zeroizing;

    use super::{Keys, Receiver};

    type Kept = (Zeroizing<Vec<u8>>, u32, Zeroizing<[u8; 32]>, Receiver);

    thread_local! {
        static LAST: RefCell<Option<Kept>> = const { RefCell::new(None) };
    }

    pub(super) fn again(seed: &[u8], index: u32) -> Option<Keys> {
        LAST.with_borrow(|last| {
            let (of, at, viewing_key, receiver) = last.as_ref()?;
            (of.as_slice() == seed && *at == index).then(|| Keys {
                viewing_key: viewing_key.clone(),
                receiver: *receiver,
            })
        })
    }

    pub(super) fn keep(seed: &[u8], index: u32, keys: &Keys) {
        let seed = Zeroizing::new(seed.to_vec());
        LAST.set(Some((seed, index, keys.viewing_key.clone(), keys.receiver)));
    }
}

pub(crate) fn note_public_key(master_public_key: &[u8; 32], random: &[u8; 16]) -> [u8; 32] {
    to_bytes(&poseidon(&[
        Fr::from_be_bytes_mod_order(master_public_key),
        Fr::from_be_bytes_mod_order(random),
    ]))
}

pub(crate) fn note_hash(npk: &[u8; 32], token: &[u8; 32], value: u128) -> [u8; 32] {
    to_bytes(&poseidon(&[
        Fr::from_be_bytes_mod_order(npk),
        Fr::from_be_bytes_mod_order(token),
        Fr::from(value),
    ]))
}

pub(crate) fn ed25519_public_key(private_key: &[u8; 32]) -> [u8; 32] {
    EdwardsPoint::mul_base(&ed25519_scalar(private_key))
        .compress()
        .to_bytes()
}

pub(crate) fn shared_key(private_key: &[u8; 32], public_key: &[u8; 32]) -> Option<[u8; 32]> {
    let point = CompressedEdwardsY(*public_key).decompress()?;
    let shared = (point * ed25519_scalar(private_key)).compress();
    Some(Sha256::digest(shared.as_bytes()).into())
}

fn ed25519_scalar(private_key: &[u8; 32]) -> Scalar {
    let mut head = Zeroizing::new([0u8; 32]);
    head.copy_from_slice(&Sha512::digest(private_key)[..32]);
    head[0] &= 0xf8;
    head[31] &= 0x7f;
    head[31] |= 0x40;
    Scalar::from_bytes_mod_order(*head)
}

fn derive(seed: &[u8], path: &[u32; 4], index: u32) -> Zeroizing<[u8; 32]> {
    let (mut key, mut chain_code) = split(hmac(b"babyjubjub seed", &[seed]));
    for segment in path.iter().chain([&index]) {
        let hardened = (segment | 0x8000_0000).to_be_bytes();
        (key, chain_code) = split(hmac(&*chain_code, &[&[0], &*key, &hardened]));
    }
    key
}

type Node = (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>);

fn split(output: Zeroizing<[u8; 64]>) -> Node {
    let (mut key, mut chain_code) = (Zeroizing::new([0; 32]), Zeroizing::new([0; 32]));
    key.copy_from_slice(&output[..32]);
    chain_code.copy_from_slice(&output[32..]);
    (key, chain_code)
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> Zeroizing<[u8; 64]> {
    let mut mac = Hmac::<Sha512>::new_from_slice(key).expect("HMAC takes keys of any length");
    for part in parts {
        mac.update(part);
    }
    let mut output = Zeroizing::new([0; 64]);
    output.copy_from_slice(&mac.finalize().into_bytes());
    output
}

fn poseidon(inputs: &[Fr]) -> Fr {
    Poseidon::<Fr>::new_circom(inputs.len())
        .and_then(|mut hasher| hasher.hash(inputs))
        .expect("circom parameters exist for one to three inputs")
}

pub(crate) fn to_bytes(value: &Fr) -> [u8; 32] {
    value
        .into_bigint()
        .to_bytes_be()
        .try_into()
        .expect("a BN254 scalar is 32 bytes")
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Wallet {
        seed: String,
        index: u32,
        spending_private_key: String,
        spending_public_key: [String; 2],
        viewing_private_key: String,
        nullifying_key: String,
    }

    #[derive(Deserialize)]
    struct Vectors {
        wallets: Vec<Wallet>,
    }

    fn bytes(value: &str) -> Vec<u8> {
        hex::decode(value.trim_start_matches("0x")).unwrap()
    }

    #[test]
    fn derivation_steps_match_railgun_engine() {
        let vectors: Vectors =
            serde_json::from_str(include_str!("../tests/engine-vectors.json")).unwrap();
        for wallet in &vectors.wallets {
            let seed = bytes(&wallet.seed);
            let spending_key = derive(&seed, &SPENDING_PATH, wallet.index);
            let viewing_key = derive(&seed, &VIEWING_PATH, wallet.index);
            assert_eq!(spending_key.to_vec(), bytes(&wallet.spending_private_key));
            assert_eq!(viewing_key.to_vec(), bytes(&wallet.viewing_private_key));

            let public_key = babyjubjub::public_key(&spending_key);
            assert_eq!(
                [
                    to_bytes(&public_key.x).to_vec(),
                    to_bytes(&public_key.y).to_vec()
                ],
                wallet
                    .spending_public_key
                    .clone()
                    .map(|coordinate| bytes(&coordinate))
            );
            let nullifying_key = poseidon(&[Fr::from_be_bytes_mod_order(&*viewing_key)]);
            assert_eq!(
                to_bytes(&nullifying_key).to_vec(),
                bytes(&wallet.nullifying_key)
            );
        }
    }
}
