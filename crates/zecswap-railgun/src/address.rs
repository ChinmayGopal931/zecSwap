use bech32::primitives::decode::CheckedHrpstring;
use bech32::{Bech32m, Hrp};

use crate::Error;
use crate::keys::{Receiver, receivable};

const VERSION: u8 = 1;
const LENGTH: usize = 73;
const ALL_CHAINS: [u8; 8] = xor_railgun([0xff; 8]);

const fn xor_railgun(mut id: [u8; 8]) -> [u8; 8] {
    let railgun = b"railgun";
    let mut i = 0;
    while i < railgun.len() {
        id[i] ^= railgun[i];
        i += 1;
    }
    id
}

fn prefix() -> Hrp {
    Hrp::parse_unchecked("0zk")
}

pub(crate) fn encode(receiver: &Receiver) -> String {
    let mut data = Vec::with_capacity(LENGTH);
    data.push(VERSION);
    data.extend_from_slice(&receiver.master_public_key);
    data.extend_from_slice(&ALL_CHAINS);
    data.extend_from_slice(&receiver.viewing_public_key);
    bech32::encode::<Bech32m>(prefix(), &data)
        .expect("a 73-byte address is within bech32m's length limit")
}

pub(crate) fn decode(address: &str) -> Result<(Receiver, Option<(u8, u64)>), Error> {
    let checked = CheckedHrpstring::new::<Bech32m>(address)
        .map_err(|_| Error::Address("it is not bech32m with a valid checksum"))?;
    if checked.hrp() != prefix() {
        return Err(Error::Address("it does not start with 0zk"));
    }
    checked
        .validate_segwit_padding()
        .map_err(|_| Error::Address("its last character carries bits past the address"))?;
    let data: Vec<u8> = checked.byte_iter().collect();
    if data.len() != LENGTH {
        return Err(Error::Address("it is not 73 bytes long"));
    }
    if data[0] != VERSION {
        return Err(Error::Address("it is of another version"));
    }
    let receiver = Receiver {
        master_public_key: data[1..33].try_into().expect("32 bytes"),
        viewing_public_key: data[41..].try_into().expect("32 bytes"),
    };
    receivable(&receiver)?;
    let network = xor_railgun(data[33..41].try_into().expect("8 bytes"));
    let chain = (network != [0xff; 8]).then(|| {
        let mut id = [0u8; 8];
        id[1..].copy_from_slice(&network[1..]);
        (network[0], u64::from_be_bytes(id))
    });
    Ok((receiver, chain))
}
