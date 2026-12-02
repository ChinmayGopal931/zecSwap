use std::error::Error;
use std::io::{self, Write};
use std::time::Instant;

use ark_bn254::{Fr, G1Affine, G2Affine};
use ark_ff::{BigInteger, PrimeField};
use group::Group;
use k256::ecdsa::{RecoveryId, Signature, SigningKey};
use pasta_curves::pallas;
use praxis_ironwood::{
    AdaptorCurve, ArchAPairingWitness, Secp256k1Curve, SolanaFlowBLock, ZkPoceKdfMode,
    claim_zkpoce_adaptor_secret_with_curve, prove_trustless_ironwood_pay, sample_merchant_payment,
    solana_flow_b_lock, solana_flow_b_verify_before_paying, trustless_pay_verifying_key,
};
use rand::{SeedableRng, rngs::StdRng};
use serde_json::{Value, json};

fn milliseconds(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

fn word<F: PrimeField>(value: F) -> String {
    format!("0x{}", hex::encode(value.into_bigint().to_bytes_be()))
}

fn g1(p: G1Affine) -> [String; 2] {
    [word(p.x), word(p.y)]
}

fn g2(p: G2Affine) -> [String; 4] {
    [word(p.x.c1), word(p.x.c0), word(p.y.c1), word(p.y.c0)]
}

fn payment(runs: u32) -> Result<Value, Box<dyn Error>> {
    let start = Instant::now();
    let vk = trustless_pay_verifying_key()?;
    let setup_ms = milliseconds(start);
    let g = pallas::Point::generator();
    let receiver = g * pallas::Scalar::from(123);
    let key = receiver * pallas::Scalar::from(456);
    let mut rng = StdRng::seed_from_u64(20261202);
    let mut samples = Vec::new();
    let mut last = Value::Null;
    for i in 0..u64::from(runs) {
        let start = Instant::now();
        let (action, witness) =
            sample_merchant_payment(7301 + i, 100_000_000, 75_000_000, receiver, key)?;
        let fixture_ms = milliseconds(start);
        let start = Instant::now();
        let (_, pkg, _) = prove_trustless_ironwood_pay(
            action,
            &witness,
            &receiver,
            &key,
            75_000_000,
            Fr::from(11),
            3_631_000 + i,
            Fr::from(17),
            Fr::from(103 + i),
            &mut rng,
        )?;
        let prove_ms = milliseconds(start);
        let start = Instant::now();
        if !pkg.verify()? {
            return Err("payment proof rejected".into());
        }
        let native_verify_ms = milliseconds(start);
        samples.push(json!({"fixture_ms": fixture_ms, "prove_ms": prove_ms, "native_verify_ms": native_verify_ms}));
        let proof = [
            g1(pkg.proof.a).to_vec(),
            g2(pkg.proof.b).to_vec(),
            g1(pkg.proof.c).to_vec(),
        ]
        .concat();
        last = json!({
            "public_inputs": pkg.public_inputs.iter().copied().map(word).collect::<Vec<_>>(),
            "proof": proof
        });
    }
    let mut verifying_key = Vec::new();
    verifying_key.extend(g1(vk.alpha_g1));
    verifying_key.extend(g2(vk.beta_g2));
    verifying_key.extend(g2(vk.gamma_g2));
    verifying_key.extend(g2(vk.delta_g2));
    for p in vk.gamma_abc_g1 {
        verifying_key.extend(g1(p));
    }
    Ok(
        json!({"kind":"direct-proof","setup_ms":setup_ms,"runs":samples,"verifying_key":verifying_key,"eth_fixture":last}),
    )
}

fn lock_order(
    index: u32,
    rng: &mut StdRng,
) -> Result<(SolanaFlowBLock, ArchAPairingWitness), String> {
    let mut order = [0; 32];
    order[..4].copy_from_slice(&index.to_be_bytes());
    solana_flow_b_lock::<Secp256k1Curve, _>(
        order,
        [1; 32],
        [2; 32],
        [3; 32],
        100_000_000,
        1_900_000_000,
        ZkPoceKdfMode::PoseidonV2,
        rng,
    )
}

fn sign_claim(
    lock: &SolanaFlowBLock,
    witness: &ArchAPairingWitness,
    digest: &[u8; 32],
) -> Result<(Signature, RecoveryId), Box<dyn Error>> {
    let scalar = claim_zkpoce_adaptor_secret_with_curve::<Secp256k1Curve>(&lock.bundle, witness)?;
    let mut bytes = Secp256k1Curve::scalar_to_le_bytes(&scalar);
    bytes.reverse();
    Ok(SigningKey::from_slice(&bytes)?.sign_prehash_recoverable(digest)?)
}

fn local_order() -> Result<(), Box<dyn Error>> {
    let (lock, witness) = lock_order(0, &mut StdRng::seed_from_u64(20261202))?;
    println!(
        "{}",
        json!({"compressed_credential": hex::encode(&lock.escrow.adaptor_pub_y_bytes)})
    );
    io::stdout().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    if input.trim() != "verify" {
        return Err("expected funded-order verification request".into());
    }
    let report = solana_flow_b_verify_before_paying::<Secp256k1Curve>(&lock)?;
    println!("{}", json!({"wire_bytes": report.wire_bytes}));
    io::stdout().flush()?;
    input.clear();
    io::stdin().read_line(&mut input)?;
    let mut digest = [0; 32];
    hex::decode_to_slice(input.trim().trim_start_matches("0x"), &mut digest)?;
    let (sig, recovery) = sign_claim(&lock, &witness, &digest)?;
    println!(
        "{}",
        json!({"signature": hex::encode(sig.to_bytes()), "v": 27 + recovery.to_byte()})
    );
    Ok(())
}

fn praxis(runs: u32) -> Result<Value, Box<dyn Error>> {
    let mut rng = StdRng::seed_from_u64(20261202);
    let mut samples = Vec::new();
    for i in 0..runs {
        let start = Instant::now();
        let (lock, witness) = lock_order(i, &mut rng)?;
        let lock_ms = milliseconds(start);
        let start = Instant::now();
        let report = solana_flow_b_verify_before_paying::<Secp256k1Curve>(&lock)?;
        let verify_ms = milliseconds(start);
        let start = Instant::now();
        let _ = sign_claim(&lock, &witness, &[42; 32])?;
        let claim_ms = milliseconds(start);
        samples.push(json!({"lock_ms":lock_ms,"verify_ms":verify_ms,"claim_ms":claim_ms,"wire_bytes":report.wire_bytes}));
    }
    Ok(json!({"kind":"praxis-demo","runs":samples}))
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let mode = args
        .next()
        .ok_or("usage: flow-b-bench <payment|praxis> [runs] or flow-b-bench order")?;
    if mode == "order" {
        if args.next().is_some() {
            return Err("order reads its verification request and claim digest from stdin".into());
        }
        return local_order();
    }
    let runs = args.next().unwrap_or_else(|| "5".into()).parse::<u32>()?;
    if runs == 0 || args.next().is_some() {
        return Err("expected one positive run count".into());
    }
    let report = match mode.as_str() {
        "payment" => payment(runs)?,
        "praxis" => praxis(runs)?,
        _ => return Err("expected payment, praxis or order".into()),
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
