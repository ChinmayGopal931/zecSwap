use std::fmt;
use std::io::{BufRead, IsTerminal, Read};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use zcash_address::ZcashAddress;
use zcash_protocol::value::Zatoshis;
use zecswap_core::Phrase;
use zip321::{Payment, TransactionRequest};

use crate::deposit::{self, DepositArgs};
use crate::show::{self, Ask, ZEC_DECIMALS};
use crate::store::Store;
use crate::{ACCOUNT_NAME, Session};

#[derive(Serialize)]
pub struct Created {
    address: String,
    restored_from: Option<u32>,
}

impl fmt::Display for Created {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "address: {}", self.address)?;
        match self.restored_from {
            Some(height) => write!(f, "restored; `status` scans from block {height}"),
            None => write!(
                f,
                "run `backup` to see the 24 recovery words, and write them down: they restore this wallet here or in Veylor"
            ),
        }
    }
}

pub async fn init(ctx: &mut Session, birthday: Option<u32>) -> Result<Created> {
    if ctx.wallet.derived_account()?.is_some() {
        bail!("this data directory already has a wallet");
    }
    let phrase = match birthday {
        Some(_) => read_phrase()?,
        None => Phrase::generate(),
    };
    let seed = ctx.store.create_seed(phrase)?;
    let (account, _) = match birthday {
        Some(height) => {
            ctx.wallet
                .restore_account(&mut ctx.client, &seed.zcash, ACCOUNT_NAME, height)
                .await?
        }
        None => {
            ctx.wallet
                .create_account(&mut ctx.client, &seed.zcash, ACCOUNT_NAME)
                .await?
        }
    };
    Ok(Created {
        address: ctx.wallet.address(account)?,
        restored_from: birthday,
    })
}

fn read_phrase() -> Result<Phrase> {
    let stdin = std::io::stdin();
    let mut words = zeroize::Zeroizing::new(String::new());
    match stdin.is_terminal() {
        true => {
            eprintln!("type the recovery words, then Enter:");
            stdin.lock().read_line(&mut words)?;
        }
        false => {
            stdin.lock().read_to_string(&mut words)?;
        }
    }
    Ok(Phrase::parse(&words)?)
}

#[derive(Serialize)]
pub struct Backup {
    words: String,
}

impl fmt::Display for Backup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (number, word) in self.words.split(' ').enumerate() {
            writeln!(f, "{:>2}. {word}", number + 1)?;
        }
        write!(
            f,
            "Anyone who sees these words can spend this wallet's ZEC and USD. Keep them offline."
        )
    }
}

pub fn backup(store: &Store) -> Result<Backup> {
    let phrase = store.seed()?.phrase.with_context(|| {
        format!(
            "this wallet predates recovery words: back up its seed file, {}",
            store.path("seed").display()
        )
    })?;
    Ok(Backup {
        words: phrase.words().to_owned(),
    })
}

#[derive(Serialize)]
pub struct Status {
    address: String,
    total: u64,
    spendable: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    deposits: Option<deposit::Waiting>,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "address:   {}", self.address)?;
        writeln!(
            f,
            "total:     {} ({} zat)",
            show::zec(self.total),
            self.total
        )?;
        write!(
            f,
            "spendable: {} ({} zat)",
            show::zec(self.spendable),
            self.spendable
        )?;
        if let Some(deposits) = &self.deposits {
            write!(f, "\n{deposits}")?;
        }
        Ok(())
    }
}

pub async fn status(ctx: &mut Session, deposits: Option<DepositArgs>) -> Result<Status> {
    ctx.sync().await?;
    let account = ctx.account()?;
    let funds = ctx.wallet.funds(account)?;
    let deposits = match deposits {
        Some(args) => Some(deposit::waiting(&ctx.store, ctx.network, args).await?),
        None => None,
    };
    Ok(Status {
        address: ctx.wallet.address(account)?,
        total: funds.total,
        spendable: funds.spendable,
        deposits,
    })
}

#[derive(Serialize)]
pub struct Sent {
    txid: String,
}

impl fmt::Display for Sent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "sent: {}", self.txid)
    }
}

pub async fn send(ctx: &mut Session, payments: &[(String, u64)]) -> Result<Sent> {
    let payments = payments
        .iter()
        .map(|(address, zatoshis)| {
            let to: ZcashAddress = address.parse().context("parsing a recipient")?;
            Ok((to, *zatoshis))
        })
        .collect::<Result<Vec<_>>>()?;
    ctx.sync().await?;
    let txid = ctx.pay_all(&payments)?;
    ctx.broadcast(txid).await?;
    Ok(Sent {
        txid: txid.to_string(),
    })
}

#[derive(Serialize)]
pub struct Received {
    address: String,
    uri: String,
    asked: Option<u64>,
    received: Option<u64>,
    spendable: u64,
}

impl fmt::Display for Received {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.received {
            Some(received) => write!(
                f,
                "received {}; spendable now {}",
                show::zec(received),
                show::zec(self.spendable)
            ),
            None => write!(f, "pay {}\n{}", self.address, self.uri),
        }
    }
}

pub async fn receive(ctx: &mut Session, ask: Ask, json: bool) -> Result<Received> {
    let asked = ask
        .amount
        .as_deref()
        .map(|amount| show::parse_amount(amount, ZEC_DECIMALS))
        .transpose()?
        .map(u64::try_from)
        .transpose()
        .context("amount too large")?;
    ensure!(asked != Some(0), "ask for more than nothing");
    let account = ctx.account()?;
    let address = ctx.wallet.address(account)?;
    let uri = payment_uri(&address, asked)?;
    show::link(&uri, ask.qr.as_deref(), json)?;
    ctx.sync().await?;
    let before = ctx.wallet.funds(account)?.spendable;
    if !ask.wait {
        return Ok(Received {
            address,
            uri,
            asked,
            received: None,
            spendable: before,
        });
    }
    let enough = before.saturating_add(asked.unwrap_or(1));
    eprintln!(
        "waiting for {} to arrive",
        ask.amount.as_deref().map_or("a payment", |a| a)
    );
    ctx.sync_until(|ctx| Ok(ctx.wallet.funds(account)?.spendable >= enough))
        .await?;
    let spendable = ctx.wallet.funds(account)?.spendable;
    Ok(Received {
        address,
        uri,
        asked,
        received: Some(spendable - before),
        spendable,
    })
}

fn payment_uri(address: &str, zatoshis: Option<u64>) -> Result<String> {
    let to: ZcashAddress = address.parse()?;
    let amount = zatoshis
        .map(Zatoshis::from_u64)
        .transpose()
        .map_err(|_| anyhow::anyhow!("amount past the supply"))?;
    let payment = Payment::new(to, amount, None, None, None, vec![])
        .map_err(|e| anyhow::anyhow!("payment request: {e:?}"))?;
    Ok(TransactionRequest::new(vec![payment])
        .map_err(|e| anyhow::anyhow!("payment request: {e:?}"))?
        .to_uri())
}
