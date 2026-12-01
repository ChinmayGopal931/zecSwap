use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zecswap_core::Phrase;
use zeroize::Zeroizing;

const SEED: &str = "seed";
const BRANCH: &str = "swap-keys.json";
const ACCOUNT: u32 = 0;

#[derive(Serialize, Deserialize)]
struct KeyBranch {
    branch: u32,
}

pub struct Seed {
    pub zcash: Zeroizing<Vec<u8>>,
    pub railgun: Zeroizing<Vec<u8>>,
    pub phrase: Option<Phrase>,
}

impl Seed {
    pub fn from_phrase(phrase: Phrase) -> Result<Self> {
        Ok(Self {
            zcash: Zeroizing::new(phrase.seed().to_vec()),
            railgun: Zeroizing::new(phrase.railgun(ACCOUNT)?.seed().to_vec()),
            phrase: Some(phrase),
        })
    }

    fn read(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.len() == 64
            && let Ok(raw) = hex::decode(text)
        {
            return Ok(Self {
                zcash: Zeroizing::new(raw.clone()),
                railgun: Zeroizing::new(raw),
                phrase: None,
            });
        }
        Self::from_phrase(Phrase::parse(text)?)
    }
}

#[cfg(feature = "sim")]
pub enum Touch<'a> {
    Saving(&'a str, &'a [u8]),
    Saved(&'a str),
    Removing(&'a str),
    Removed(&'a str),
    Sending(zecswap_chain::zcash::TxId),
    Sent(zecswap_chain::zcash::TxId),
}

#[cfg(feature = "sim")]
pub type Fuse = std::rc::Rc<dyn Fn(Touch<'_>)>;

pub struct Store {
    dir: PathBuf,
    #[cfg(feature = "sim")]
    fuse: Option<Fuse>,
}

impl Store {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            #[cfg(feature = "sim")]
            fuse: None,
        }
    }

    #[cfg(feature = "sim")]
    pub fn fused(dir: &Path, fuse: Fuse) -> Self {
        Self {
            dir: dir.to_owned(),
            fuse: Some(fuse),
        }
    }

    #[cfg(feature = "sim")]
    pub fn touch(&self, touch: Touch<'_>) {
        if let Some(fuse) = &self.fuse {
            fuse(touch);
        }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub fn create_seed(&self, phrase: Phrase) -> Result<Seed> {
        let path = self.dir.join(SEED);
        if path.exists() {
            bail!("{} already exists", path.display());
        }
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?
            .write_all(format!("{}\n", phrase.words()).as_bytes())?;
        Seed::from_phrase(phrase)
    }

    pub fn has_seed(&self) -> bool {
        self.dir.join(SEED).exists()
    }

    pub fn key_branch(&self) -> Result<u32> {
        Ok(self
            .load::<KeyBranch>(BRANCH)?
            .map_or(0, |kept| kept.branch))
    }

    pub fn keep_key_branch(&self, branch: u32) -> Result<u32> {
        match self.load::<KeyBranch>(BRANCH)? {
            Some(kept) => Ok(kept.branch),
            None => {
                self.save(BRANCH, &KeyBranch { branch })?;
                Ok(branch)
            }
        }
    }

    pub fn lock(&self, name: &str) -> Result<fs::File> {
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join(format!("{name}.lock")))?;
        file.try_lock().map_err(|_| {
            anyhow!("another zecswap-cli command is working in this data directory: wait for it or stop it, then type this again")
        })?;
        Ok(file)
    }

    pub fn seed(&self) -> Result<Seed> {
        let text = Zeroizing::new(
            fs::read_to_string(self.dir.join(SEED)).context("no wallet yet; run `init`")?,
        );
        Seed::read(&text)
    }

    pub fn save<T: Serialize>(&self, name: &str, value: &T) -> Result<()> {
        let tmp = self.dir.join(format!("{name}.tmp"));
        let bytes = serde_json::to_vec_pretty(value)?;
        #[cfg(feature = "sim")]
        self.touch(Touch::Saving(name, &bytes));
        fs::write(&tmp, bytes)?;
        fs::rename(tmp, self.dir.join(name))?;
        #[cfg(feature = "sim")]
        self.touch(Touch::Saved(name));
        Ok(())
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        #[cfg(feature = "sim")]
        self.touch(Touch::Removing(name));
        match fs::remove_file(self.dir.join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => {
                #[cfg(feature = "sim")]
                self.touch(Touch::Removed(name));
                Ok(())
            }
        }
    }

    pub fn load<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        match fs::read(self.dir.join(name)) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}
