use bip32::{ChildNumber, ExtendedPrivateKey};
use bip0039::{English, Mnemonic};
use hmac::{Hmac, Mac};
use rand::{Rng, rand_core::UnwrapErr, rngs::SysRng};
use sha2::Sha512;
use zeroize::Zeroizing;

use crate::Error;

const BIP85_24_WORDS: [u32; 4] = [83_696_968, 39, 0, 24];
const BIP85_ENTROPY_KEY: &[u8] = b"bip-entropy-from-k";

pub struct Phrase(Mnemonic<English>);

impl Phrase {
    pub fn generate() -> Self {
        let mut entropy = Zeroizing::new([0u8; 32]);
        UnwrapErr(SysRng).fill_bytes(entropy.as_mut());
        Self::from_entropy(&entropy)
    }

    pub fn parse(words: &str) -> Result<Self, Error> {
        let words = Zeroizing::new(
            words
                .split_whitespace()
                .map(str::to_lowercase)
                .collect::<Vec<_>>()
                .join(" "),
        );
        Mnemonic::from_phrase(words.as_str())
            .map(Self)
            .map_err(|e| Error::InvalidPhrase(e.to_string()))
    }

    pub fn words(&self) -> &str {
        self.0.phrase()
    }

    pub fn seed(&self) -> Zeroizing<[u8; 64]> {
        Zeroizing::new(self.0.to_seed(""))
    }

    pub fn railgun(&self, account: u32) -> Result<Self, Error> {
        railgun_phrase(self.seed().as_ref(), account)
    }

    pub fn from_entropy(entropy: &[u8; 32]) -> Self {
        Self(Mnemonic::from_entropy(entropy.to_vec()).expect("32 bytes make 24 words"))
    }
}

pub fn railgun_phrase(seed: &[u8], account: u32) -> Result<Phrase, Error> {
    let mut node = ExtendedPrivateKey::<secp256k1::SecretKey>::new(seed)
        .map_err(|_| Error::InvalidDerivation)?;
    for number in BIP85_24_WORDS.into_iter().chain([account]) {
        let child = ChildNumber::new(number, true).map_err(|_| Error::InvalidDerivation)?;
        node = node
            .derive_child(child)
            .map_err(|_| Error::InvalidDerivation)?;
    }
    let key = Zeroizing::new(node.to_bytes());
    let mut mac = Hmac::<Sha512>::new_from_slice(BIP85_ENTROPY_KEY).expect("HMAC takes any key");
    mac.update(key.as_ref());
    let digest = Zeroizing::new(mac.finalize().into_bytes());
    let mut entropy = Zeroizing::new([0u8; 32]);
    entropy.copy_from_slice(&digest[..32]);
    Ok(Phrase::from_entropy(&entropy))
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Vector {
        phrase: String,
        seed: String,
        account: u32,
        railgun_phrase: String,
        railgun_seed: String,
    }

    fn hex(text: &str) -> Vec<u8> {
        (2..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn phrases_derive_as_ethers_and_bip85_do() {
        let vectors: Vec<Vector> =
            serde_json::from_str(include_str!("../tests/phrase-vectors.json")).unwrap();
        assert!(vectors.len() >= 8);
        for vector in &vectors {
            let phrase = Phrase::parse(&vector.phrase.to_uppercase().replace(' ', "  \n")).unwrap();
            assert_eq!(phrase.words(), vector.phrase);
            assert_eq!(phrase.seed().to_vec(), hex(&vector.seed));
            let railgun = phrase.railgun(vector.account).unwrap();
            assert_eq!(railgun.words(), vector.railgun_phrase, "{}", vector.phrase);
            assert_eq!(railgun.seed().to_vec(), hex(&vector.railgun_seed));
        }
    }
}
