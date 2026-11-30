use std::path::Path;
use std::process::Command;

use zecswap_chain::evm::{Stage, deploy, reverse_funding_calls, reverse_swap_id};
use zecswap_core::{Domain, NetworkType, ReverseOpen, derive_maker_share, derive_user_keys};

use super::*;

fn bytecode(name: &str) -> Result<Vec<u8>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../contracts/out/{name}.sol/{name}.json"));
    let artifact: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let bytes: Bytes = serde_json::from_value(artifact["bytecode"]["object"].clone())?;
    Ok(bytes.to_vec())
}

// Build contracts with Forge and run Anvil locally. The test creates and funds a disposable key.
#[tokio::test]
#[ignore = "requires anvil, cast, and locally built Foundry artifacts"]
async fn resumes_approval_and_funds_one_reverse_escrow() -> Result<()> {
    let port: u16 = std::env::var("TEST_ANVIL_PORT")
        .unwrap_or_else(|_| "8545".into())
        .parse()?;
    let rpc = format!("http://127.0.0.1:{port}");
    let key = PrivateKeySigner::random();
    let account = key.address();
    let chain_id = Settlement::read_only(&rpc, Address::ZERO)?
        .chain_id()
        .await?;
    ensure!(chain_id == 31337, "expected a local Anvil chain");
    ensure!(
        Command::new("cast")
            .args([
                "rpc",
                "--rpc-url",
                &rpc,
                "anvil_setBalance",
                &account.to_string(),
                "0x8ac7230489e80000"
            ])
            .status()?
            .success(),
        "fund local gas"
    );
    let token = deploy(&rpc, key.clone(), bytecode("TestToken")?).await?;
    let railgun = deploy(&rpc, key.clone(), bytecode("MockRailgun")?).await?;
    let mut init = bytecode("ZecSwap")?;
    for word in [
        U256::from(60),
        U256::from(120),
        U256::from_be_slice(railgun.as_slice()),
    ] {
        init.extend_from_slice(&word.to_be_bytes::<32>());
    }
    let contract = deploy(&rpc, key.clone(), init).await?;
    let chain = Settlement::connect(&rpc, contract, key)?;
    let keys = derive_user_keys(&[7; 64], NetworkType::Test, 0, 0)?;
    let now = chain.now().await?;
    let terms = ReverseOpen {
        maker: [9; 20],
        user: keys.auth.address(),
        token: token.into(),
        amount: 5_000_000,
        user_share: keys.share.public(),
        maker_share: derive_maker_share(&[9; 32], 0)?.public(),
        t0: now + 3600,
        t1: now + 7200,
        deadline: now + 1800,
        refund_note: [1; 32],
    };
    let domain = Domain {
        chain_id,
        contract: contract.into(),
    };
    let sig = keys.auth.sign(&domain.open_reverse(&terms));
    let [approval, open] = reverse_funding_calls(contract, &terms, &sig);
    let id = reverse_swap_id(terms.user.into(), &terms.maker_share);
    chain.mint_test_token(token, account, terms.amount).await?;

    // Resume as if the program exited after saving the approval and before its first broadcast.
    let tx = chain
        .sign_account_call(approval.0, approval.1.clone())
        .await?;
    assert!(Signed::from_raw(tx.raw.clone(), SEPOLIA).is_none());
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path());
    store.save(
        RUN,
        &Run {
            direct: Some(WalletFunding {
                account,
                authorized_swap: Some(id),
                pending: Some(PendingCall {
                    step: Step::Approve,
                    raw: tx.raw,
                }),
            }),
            ..Run::default()
        },
    )?;
    let mut run: Run = store.load(RUN)?.unwrap();
    assert!(
        send(
            &chain,
            account,
            &store,
            &mut run,
            Step::Approve,
            (contract, vec![])
        )
        .await
        .is_err()
    );
    send(&chain, account, &store, &mut run, Step::Approve, approval).await?;
    assert_eq!(
        chain.token_allowance(token, account).await?,
        U256::from(terms.amount)
    );
    assert_eq!(run.funding_txs, [tx.hash]);

    // Restart with an opening transaction that was mined before the journal saw its receipt.
    let tx = chain.sign_account_call(open.0, open.1.clone()).await?;
    run.direct.as_mut().unwrap().pending = Some(PendingCall {
        step: Step::Open,
        raw: tx.raw.clone(),
    });
    store.save(RUN, &run)?;
    assert!(chain.rebroadcast(&tx).await?);
    let mut run: Run = store.load(RUN)?.unwrap();
    send(&chain, account, &store, &mut run, Step::Open, open).await?;
    assert_eq!(run.funding_txs.len(), 2);
    assert_eq!(run.funding_txs[1], tx.hash);
    assert!(run.direct.unwrap().pending.is_none());
    assert_eq!(chain.token_allowance(token, account).await?, U256::ZERO);
    assert_eq!(chain.token_balance(token, account).await?, 0);
    assert_eq!(chain.token_balance(token, contract).await?, terms.amount);
    assert_eq!(
        chain.swap(id, &terms.terms()).await?.unwrap().stage,
        Stage::Open
    );
    assert_eq!(
        chain.reverse_funding(id).await?.unwrap().refund_note,
        B256::from(terms.refund_note)
    );
    Ok(())
}

#[test]
fn both_cli_processes_reserve_distinct_wallet_indices() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let gate = std::sync::Barrier::new(2);
    let mut indices = std::thread::scope(|scope| {
        let reserve = || {
            let store = Store::new(dir.path());
            gate.wait();
            store.reserve_swap_index()
        };
        let a = scope.spawn(reserve);
        let b = scope.spawn(reserve);
        Ok::<_, anyhow::Error>([a.join().unwrap()?, b.join().unwrap()?])
    })?;
    indices.sort();
    assert_eq!(indices, [0, 1]);
    assert_eq!(Store::new(dir.path()).reserve_swap_index()?, 2);
    Ok(())
}
