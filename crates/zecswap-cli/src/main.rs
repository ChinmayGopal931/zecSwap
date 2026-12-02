use std::path::PathBuf;
use std::sync::Arc;

use alloy_primitives::Address;
use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use zecswap_api::Network;
use zecswap_chain::evm::PrivateKeySigner;
use zecswap_chain::zcash::{Prover, Wallet, connect};
use zecswap_cli::store::Store;
use zecswap_cli::{Session, deposit, reverse, show, swap, wallet};

#[derive(Parser)]
#[command(about = "Test client for ZecSwap: a seed wallet plus the user side of a swap")]
struct Cli {
    #[arg(long, default_value_t = Network::Testnet, global = true)]
    network: Network,
    /// The network's own (testnet.zec.rocks or zec.rocks) unless given.
    #[arg(long, env = "LIGHTWALLETD_URL", global = true)]
    lightwalletd: Option<String>,
    #[arg(
        long,
        env = "ZECSWAP_CLI_DIR",
        default_value = "zecswap-cli-data",
        global = true
    )]
    data_dir: PathBuf,
    /// Prints one JSON document on stdout, and an error as {"error": …}; progress goes to stderr.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Creates the wallet: 24 new recovery words and one account born at the chain tip. With
    /// `--restore`, reads words on stdin instead, as Veylor or this CLI wrote them, and finds the
    /// same ZEC, Railgun wallet and deposit addresses.
    Init {
        /// Restores from recovery words typed on stdin, scanning from `--birthday`.
        #[arg(long, requires = "birthday")]
        restore: bool,
        /// The first block to scan: the height the wallet was made at, or any before its first
        /// payment.
        #[arg(long, requires = "restore")]
        birthday: Option<u32>,
    },
    /// Prints the wallet's 24 recovery words. Anyone who sees them can spend everything.
    Backup,
    /// Syncs, then prints the account's address and balance, and, given the deposit settings,
    /// what waits at this seed's deposit addresses to be shielded.
    Status {
        #[command(flatten)]
        deposits: DepositArgs,
    },
    /// Pays `zatoshis` to `address`.
    Send { address: String, zatoshis: u64 },
    /// Pays each `address=zatoshis` in one transaction, so a single note funds them all.
    SendMany {
        #[arg(required = true)]
        payments: Vec<String>,
    },
    /// Shows a payment link and QR code for this wallet's address, then waits until a payment
    /// arrives and is spendable.
    Receive {
        /// The ZEC to ask for, as in 0.25.
        #[arg(long)]
        amount: Option<String>,
        /// Shows the link and stops, without waiting.
        #[arg(long)]
        no_wait: bool,
        /// Also writes the QR code to this SVG file.
        #[arg(long)]
        qr: Option<PathBuf>,
    },
    /// Runs the user side of a swap of ZEC for USDC against a maker, resuming an unfinished one.
    /// It pays the account whose key is in `USER_PRIVATE_KEY`, which sends the claim and the
    /// payout; or with `--relayer`, this seed's Railgun wallet, the relayer sending them for its
    /// fee. An unfinished swap goes on only as it began: with `--relayer` if it had one, else
    /// under the same `USER_PRIVATE_KEY`.
    Swap {
        #[command(flatten)]
        swap: SwapArgs,
        /// The most the relayer may keep, in token base units: 2000000 unless given. A swap under
        /// way keeps the most it was started with, unless another is given.
        #[arg(long)]
        max_fee: Option<u128>,
        /// The most the maker may ask before it opens the swap, in zatoshis: its gas for the
        /// open, kept whether or not a deposit follows. A quote asking more is refused.
        #[arg(long, default_value_t = 500_000)]
        max_open_fee: u64,
        /// Pays the USDC to someone else: a `0x` account, or with `--relayer`, a `0zk` Railgun
        /// address. Without `--relayer` the `USER_PRIVATE_KEY` account sends the payout; with it
        /// the relayer does, for its fee, so no account of yours needs ETH. Fixed once the swap is
        /// quoted; a refund still comes back to this wallet.
        #[arg(long, conflicts_with_all = ["quote", "status"])]
        to: Option<String>,
    },
    /// Runs the user side of a swap of USDC for ZEC against a maker, resuming an unfinished one.
    /// The ZEC comes to this wallet's account, and a refund goes to this seed's Railgun wallet
    /// through the relayer. The USDC comes from the account whose key is in `USER_PRIVATE_KEY`;
    /// without one, the command prints the two calls that fund the swap, for another wallet to
    /// send, and waits for them.
    Reverse {
        #[command(flatten)]
        swap: SwapArgs,
        /// The most the relayer may keep of a refund, in token base units: 2000000 unless given.
        /// A swap under way keeps the most it was started with, unless another is given.
        #[arg(long)]
        max_fee: Option<u128>,
        /// Asks for the USDC back as soon as the swap may be refunded.
        #[arg(long, conflicts_with_all = ["quote", "status"])]
        refund: bool,
        /// Sends the ZEC to someone else's unified address, one with an Orchard receiver, in the
        /// sweep that takes it from the swap. Fixed once the swap starts; a refund still comes back
        /// to this seed's Railgun wallet.
        #[arg(long, conflicts_with_all = ["refund", "quote", "status"])]
        to: Option<String>,
    },
    /// Shields this seed's deposit addresses' tokens into its Railgun wallet through a relayer,
    /// resuming an unfinished shield, then shows the address to deposit to next, with a payment
    /// link and QR code.
    Deposit {
        #[command(flatten)]
        deposits: DepositArgs,
        /// Waits at the address shown until tokens arrive, then shields them.
        #[arg(long)]
        wait: bool,
        /// The USDC to ask for in the link, as in 25.5.
        #[arg(long)]
        amount: Option<String>,
        /// Also writes the QR code to this SVG file.
        #[arg(long)]
        qr: Option<PathBuf>,
    },
}

#[derive(Args)]
struct SwapArgs {
    #[arg(
        long,
        env = "ZECSWAP_MAKER_URL",
        default_value = "http://127.0.0.1:8787"
    )]
    maker: String,
    /// The settlement chain's RPC.
    #[arg(long, env = "EVM_RPC_URL")]
    rpc: String,
    #[arg(long, env = "ZECSWAP_CONTRACT")]
    contract: Address,
    #[arg(long, env = "ZECSWAP_TOKEN")]
    token: Address,
    #[arg(long, default_value_t = 1)]
    units: u32,
    /// The relayer that sends a swap's claim and payout, into this seed's Railgun wallet or to
    /// what `--to` names. A reverse swap needs one: its ready and refund go through it.
    #[arg(long, env = "ZECSWAP_RELAYER_URL")]
    relayer: Option<String>,
    /// Shows the maker's terms for a new swap and stops: nothing is accepted or paid.
    #[arg(long, conflicts_with = "status")]
    quote: bool,
    /// Shows where the saved swap stands and what comes next, and stops.
    #[arg(long)]
    status: bool,
}

#[derive(Args)]
struct DepositArgs {
    #[arg(long, env = "ZECSWAP_RELAYER_URL")]
    relayer: Option<String>,
    /// The chain's RPC.
    #[arg(long, env = "EVM_RPC_URL")]
    rpc: Option<String>,
    /// The Deposits contract.
    #[arg(long, env = "ZECSWAP_DEPOSITS")]
    contract: Option<Address>,
    #[arg(long, env = "ZECSWAP_TOKEN")]
    token: Option<Address>,
    /// The most the relayer may keep, in token base units, before its percentage.
    #[arg(long, default_value_t = 1_000_000)]
    max_fee: u128,
    /// The most the relayer may keep of a deposit besides, in basis points.
    #[arg(long, default_value_t = 50)]
    max_fee_bps: u32,
}

impl DepositArgs {
    fn settings(self) -> Result<deposit::DepositArgs> {
        Ok(deposit::DepositArgs {
            relayer: self
                .relayer
                .context("no relayer: give --relayer or ZECSWAP_RELAYER_URL")?,
            rpc: self.rpc.context("no RPC: give --rpc or EVM_RPC_URL")?,
            contract: self
                .contract
                .context("no Deposits contract: give --contract or ZECSWAP_DEPOSITS")?,
            token: self
                .token
                .context("no token: give --token or ZECSWAP_TOKEN")?,
            max_fee: self.max_fee,
            max_fee_bps: self.max_fee_bps,
        })
    }

    fn given(self) -> Option<deposit::DepositArgs> {
        self.settings().ok()
    }
}

impl SwapArgs {
    fn mode(&self) -> swap::Mode {
        match (self.quote, self.status) {
            (true, _) => swap::Mode::Quote,
            (_, true) => swap::Mode::Status,
            _ => swap::Mode::Run,
        }
    }

    fn settings(self) -> swap::Settings {
        swap::Settings {
            maker: self.maker,
            rpc: self.rpc,
            contract: self.contract,
            token: self.token,
            units: self.units,
        }
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let cli = Cli::parse();
    let json = cli.json;
    if let Err(e) = run(cli).await {
        match json {
            true => println!("{}", serde_json::json!({ "error": format!("{e:#}") })),
            false => eprintln!("Error: {e:#}"),
        }
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    let (network, json) = (cli.network, cli.json);
    std::fs::create_dir_all(&cli.data_dir)?;
    let store = Store::new(&cli.data_dir);
    let command = match cli.command {
        Command::Backup => return show::out(json, wallet::backup(&store)?),
        Command::Deposit {
            deposits,
            wait,
            amount,
            qr,
        } => {
            let ask = show::Ask { amount, wait, qr };
            let shown = deposit::run(&store, network, deposits.settings()?, ask, json).await?;
            return show::out(json, shown);
        }
        command => command,
    };
    let lightwalletd = cli.lightwalletd.as_deref();
    let mut ctx = Session {
        network,
        store,
        wallet: Wallet::open(cli.data_dir.join("wallet.sqlite"), network.zcash())?,
        client: connect(lightwalletd.unwrap_or(network.lightwalletd()))
            .await
            .context("connecting to lightwalletd")?,
        prover: Arc::new(Prover::default()),
    };

    match command {
        Command::Init { birthday, .. } => show::out(json, wallet::init(&mut ctx, birthday).await?),
        Command::Status { deposits } => {
            show::out(json, wallet::status(&mut ctx, deposits.given()).await?)
        }
        Command::Send { address, zatoshis } => {
            show::out(json, wallet::send(&mut ctx, &[(address, zatoshis)]).await?)
        }
        Command::SendMany { payments } => {
            let payments = payments
                .iter()
                .map(|payment| {
                    let (address, zatoshis) = payment
                        .split_once('=')
                        .with_context(|| format!("{payment} is not address=zatoshis"))?;
                    let zatoshis = zatoshis.parse().context("parsing zatoshis")?;
                    Ok((address.to_owned(), zatoshis))
                })
                .collect::<Result<Vec<_>>>()?;
            show::out(json, wallet::send(&mut ctx, &payments).await?)
        }
        Command::Receive {
            amount,
            no_wait,
            qr,
        } => {
            let ask = show::Ask {
                amount,
                wait: !no_wait,
                qr,
            };
            show::out(json, wallet::receive(&mut ctx, ask, json).await?)
        }
        Command::Swap {
            swap,
            max_fee,
            max_open_fee,
            to,
        } => {
            let mode = swap.mode();
            let keyed = std::env::var_os("USER_PRIVATE_KEY").is_some();
            let payee = match swap.relayer.clone() {
                Some(relayer) => swap::Payee::Relayer { relayer, max_fee },
                None if keyed || matches!(mode, swap::Mode::Run) => {
                    swap::Payee::Account(user_key()?)
                }
                None => anyhow::bail!(
                    "--quote and --status need to know whom the swap pays: give --relayer for a Railgun swap, or set USER_PRIVATE_KEY for an account one"
                ),
            };
            let args = swap::SwapArgs {
                settings: swap.settings(),
                payee,
                max_open_fee,
                to,
            };
            show::out(json, swap::run(&mut ctx, args, mode).await?)
        }
        Command::Reverse {
            swap,
            max_fee,
            refund,
            to,
        } => {
            let mode = match (refund, swap.mode()) {
                (true, _) => reverse::Mode::Refund,
                (_, swap::Mode::Quote) => reverse::Mode::Quote,
                (_, swap::Mode::Status) => reverse::Mode::Status,
                (_, swap::Mode::Run) => reverse::Mode::Run,
            };
            let relayer = swap
                .relayer
                .clone()
                .context("a reverse swap needs a relayer: give --relayer or ZECSWAP_RELAYER_URL")?;
            let funder = match std::env::var_os("USER_PRIVATE_KEY") {
                Some(_) => Some(user_key()?),
                None => None,
            };
            let args = reverse::ReverseArgs {
                settings: swap.settings(),
                relayer,
                max_fee,
                funder,
                to,
            };
            show::out(json, reverse::run(&mut ctx, args, mode, json).await?)
        }
        Command::Backup | Command::Deposit { .. } => unreachable!(),
    }
}

fn user_key() -> Result<PrivateKeySigner> {
    std::env::var("USER_PRIVATE_KEY")
        .context("USER_PRIVATE_KEY is not set")?
        .parse()
        .context("USER_PRIVATE_KEY")
}
