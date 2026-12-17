use std::error::Error;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Write};
use std::path::Path;
use std::time::Instant;

use ark_bn254::Fr;
use k256::ecdsa::SigningKey;
use praxis_core::{
    Blake3FormOracle, Blake3Kdf, Params, RowPoints, SparsePublicParams, SparseQap,
    decrypt_streaming_bn254, encrypt_streaming_bn254, wire_byte_len,
};
use praxis_ironwood::compile_native_2chain_groth16_in_params_main;
use rand::rngs::OsRng;
use serde_json::json;
use tempfile::NamedTempFile;

const BUFFER: usize = 4 * 1024 * 1024;

fn setup() -> Result<(SparsePublicParams, Vec<Fr>), Box<dyn Error>> {
    let params = Params::main_bn254();
    let (mut relation, mut witness, _) = compile_native_2chain_groth16_in_params_main()?;
    relation.pad_to_params(&params)?;
    witness.resize(params.n_vars + 1, Fr::from(0));
    if !relation.is_witness(&witness) {
        return Err("upstream pairing-verifier fixture failed".into());
    }
    let qap = SparseQap::new(&params, RowPoints::construct_bn254(&params)?)?;
    Ok((SparsePublicParams::setup(params, relation, qap)?, witness))
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if !matches!(&args[..], [mode, _] if mode == "seal")
        && !matches!(&args[..], [mode, _, _] if mode == "open")
    {
        return Err("usage: full_ciphertext seal FILE | open FILE EXPECTED_COMPRESSED_KEY [claim digest on stdin]".into());
    }
    let path = Path::new(&args[1]);
    let start = Instant::now();
    let (pp, witness) = setup()?;
    let setup_seconds = start.elapsed().as_secs_f64();
    let expected = wire_byte_len(&pp.params) as u64;
    let start = Instant::now();
    if args[0] == "seal" {
        let key = SigningKey::random(&mut OsRng);
        let public = key.verifying_key().to_encoded_point(true);
        let mut partial = NamedTempFile::new_in(
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?;
        {
            let mut file = BufWriter::with_capacity(BUFFER, partial.as_file_mut());
            encrypt_streaming_bn254(
                &mut file,
                &pp,
                &Blake3FormOracle,
                &Blake3Kdf,
                &key.to_bytes().into(),
                &mut OsRng,
            )?;
            file.flush()?;
        }
        partial.as_file().sync_data()?;
        if partial.as_file().metadata()?.len() != expected {
            return Err("full ciphertext length differs from Params::main_bn254()".into());
        }
        partial.persist_noclobber(path)?;
        println!(
            "{}",
            json!({"profile":"raw-main-bn254", "wire_bytes":expected, "n_vars":pp.params.n_vars,
            "gates_max":pp.params.gates_max, "setup_seconds":setup_seconds, "encrypt_seconds":start.elapsed().as_secs_f64(),
            "compressed_credential":hex::encode(public.as_bytes())})
        );
    } else {
        let file = File::open(path)?;
        if file.metadata()?.len() != expected {
            return Err("expected a complete full-parameter ciphertext".into());
        }
        let msg = decrypt_streaming_bn254(
            &mut BufReader::with_capacity(BUFFER, file),
            &pp,
            &Blake3FormOracle,
            &Blake3Kdf,
            &witness,
        )?
        .ok_or("decryption failed")?;
        let key = SigningKey::from_slice(&msg)?;
        let public = hex::encode(key.verifying_key().to_encoded_point(true).as_bytes());
        if public != args[2] {
            return Err("decrypted key differs from the order credential".into());
        }
        println!(
            "{}",
            json!({"profile":"raw-main-bn254", "wire_bytes":expected,"setup_seconds":setup_seconds,
            "decrypt_seconds":start.elapsed().as_secs_f64(),"compressed_credential":public,"credential_verified":true})
        );
        io::stdout().flush()?;
        let mut input = String::new();
        if io::stdin().read_line(&mut input)? != 0 {
            let mut digest = [0; 32];
            hex::decode_to_slice(input.trim().trim_start_matches("0x"), &mut digest)?;
            let (sig, id) = key.sign_prehash_recoverable(&digest)?;
            println!(
                "{}",
                json!({"signature":hex::encode(sig.to_bytes()), "v":27 + id.to_byte()})
            );
        }
    }
    Ok(())
}
