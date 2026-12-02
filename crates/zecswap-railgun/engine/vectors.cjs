const {
  wallet,
  transactOutput,
  receiveOutput,
  OutputType,
  deriveNodes,
  Mnemonic,
  decryptRandom,
  getSharedSymmetricKey,
  getPublicViewingKey,
  ShieldNote,
  ShieldNoteERC20,
  hex,
  bytes,
  word,
  encodeAddress,
  decodeAddress,
} = require('./engine.cjs');
const { bech32m } = require('@scure/base');
const { ed25519 } = require('@noble/curves/ed25519');

const MNEMONICS = [
  'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about',
  'culture flower sunny seat maximum begin design magnet side permit coin dial alter insect whisper series desk power cream afford regular strike poem ostrich',
];
const USDC_SEPOLIA = '0x1c7D4B196Cb0C7B01d743Fbc6116a902379C7238';
const BN254 = 21888242871839275222246405745257275088548364400416034343698204186575808495617n;
const CHAINS = [undefined, { type: 0, id: 1 }, { type: 0, id: 11155111 }, { type: 0, id: 137 }, { type: 1, id: 11155111 }];

function isPoint(key) {
  try {
    ed25519.ExtendedPoint.fromHex(key);
    return true;
  } catch {
    return false;
  }
}

function addressVectors(wallets) {
  const addresses = [];
  for (const [n, keys] of wallets.entries()) {
    for (const chain of CHAINS) {
      const address = encodeAddress({
        masterPublicKey: BigInt(keys.masterPublicKey),
        viewingPublicKey: bytes(keys.viewingPublicKey),
        chain,
      });
      const decoded = decodeAddress(address);
      if (word(decoded.masterPublicKey) !== keys.masterPublicKey || hex(decoded.viewingPublicKey) !== keys.viewingPublicKey) {
        throw new Error('the engine does not read back its own address');
      }
      if (JSON.stringify(decoded.chain ?? null) !== JSON.stringify(chain ?? null)) {
        throw new Error(`the engine reads chain ${JSON.stringify(decoded.chain)} back from ${JSON.stringify(chain)}`);
      }
      addresses.push({ address, wallet: n, chain: chain ?? null });
    }
  }

  const keys = wallets[0];
  const data = Buffer.from(bech32m.fromWords(bech32m.decode(keys.address, 127).words));
  const withData = (prefix, bytesOf) => bech32m.encode(prefix, bech32m.toWords(bytesOf), 127);
  const version2 = Buffer.from(data);
  version2[0] = 2;
  const flipped = `${keys.address.slice(0, -1)}${keys.address.endsWith('q') ? 'p' : 'q'}`;
  const words = bech32m.decode(keys.address, 127).words;
  const padded = bech32m.encode('0zk', [...words.slice(0, -1), words[words.length - 1] | 1], 127);
  const longer = bech32m.encode('0zk', [...words, 0], 128);
  const notAPoint = Buffer.alloc(32);
  notAPoint[0] = 2;
  if (isPoint(notAPoint)) throw new Error('the chosen viewing key is a point after all');
  const identity = Buffer.alloc(32);
  identity[0] = 1;
  const orderTwo = Buffer.alloc(32, 0xff);
  orderTwo[0] = 0xec;
  orderTwo[31] = 0x7f;
  const encoded = (masterPublicKey, viewingPublicKey) => encodeAddress({ masterPublicKey, viewingPublicKey });
  const refused = [
    { why: 'another version', address: withData('0zk', version2) },
    { why: 'another prefix', address: withData('0zx', data) },
    { why: 'a broken checksum', address: flipped },
    { why: 'a truncated address', address: withData('0zk', data.subarray(0, 72)) },
    { why: 'a padding bit set', address: padded },
    { why: 'a character past the address', address: longer },
    { why: 'a master public key past the field', address: encoded(BN254 + 5n, bytes(keys.viewingPublicKey)) },
    { why: 'a viewing key that is no point', address: encoded(BigInt(keys.masterPublicKey), notAPoint) },
    { why: 'the identity as viewing key', address: encoded(BigInt(keys.masterPublicKey), identity) },
    { why: 'a viewing key of order two', address: encoded(BigInt(keys.masterPublicKey), orderTwo) },
  ].map((vector) => {
    let engine = 'decodes';
    try {
      decodeAddress(vector.address);
    } catch (error) {
      engine = String(error.cause?.message ?? error.message);
    }
    return { ...vector, engine };
  });
  return { addresses, refused };
}

async function main() {
  const wallets = [];
  for (const mnemonic of MNEMONICS) {
    for (const index of [0, 1]) {
      const keys = await wallet(`0x${Mnemonic.toSeed(mnemonic, '')}`, index);
      const nodes = deriveNodes(mnemonic, index);
      if (hex(nodes.spending.getSpendingKeyPair().privateKey) !== keys.spendingPrivateKey) {
        throw new Error('the seed and mnemonic routes disagree');
      }
      wallets.push(keys);
    }
  }

  const notes = [];
  for (const [n, receiver] of wallets.slice(0, 2).entries()) {
    const random = hex(Buffer.alloc(16, 0x11 * (n + 1)));
    const shieldPrivateKey = hex(Buffer.alloc(32, 0x07 + n));
    const note = new ShieldNoteERC20(BigInt(receiver.masterPublicKey), random, 1000000n, USDC_SEPOLIA);
    const request = await note.serialize(bytes(shieldPrivateKey), bytes(receiver.viewingPublicKey));
    const { encryptedBundle, shieldKey } = request.ciphertext;
    const sharedKey = await getSharedSymmetricKey(bytes(shieldPrivateKey), bytes(receiver.viewingPublicKey));
    const decrypted = await decryptRandom(receiver.viewingPrivateKey, encryptedBundle, shieldKey);
    if (decrypted !== random.slice(2)) throw new Error('the engine cannot decrypt its own note');
    notes.push({
      receiver: n,
      random,
      shieldPrivateKey,
      shieldKey: hex(await getPublicViewingKey(bytes(shieldPrivateKey))),
      sharedKey: hex(sharedKey),
      npk: word(ShieldNote.getNotePublicKey(BigInt(receiver.masterPublicKey), random)),
      encryptedBundle,
    });
  }

  const outputs = [];
  const sends = [
    { receiver: 0, value: 250000n, outputType: OutputType.BroadcasterFee, senderRandom: hex(Buffer.alloc(15, 0x5a)).slice(2) },
    { receiver: 1, value: 1234567n, outputType: OutputType.Transfer, memoText: 'zecswap vectors' },
  ];
  for (const [n, send] of sends.entries()) {
    const receiver = wallets[send.receiver];
    const random = hex(Buffer.alloc(16, 0x21 * (n + 1)));
    const output = await transactOutput(wallets[2], receiver, { ...send, random, token: USDC_SEPOLIA });
    const read = await receiveOutput(receiver, output);
    if (read.value !== send.value || read.hash !== output.note.hash) {
      throw new Error('the engine cannot read its own output');
    }
    outputs.push({
      receiver: send.receiver,
      commitment: word(output.note.hash),
      token: `0x${read.tokenHash.replace(/^0x/, '').padStart(64, '0')}`,
      value: send.value.toString(),
      ciphertext: output.ciphertext,
      blindedSenderViewingKey: output.blindedSenderViewingKey,
      memo: output.memo,
    });
  }

  const { addresses, refused } = addressVectors(wallets);
  process.stdout.write(
    `${JSON.stringify({ engine: '9.8.0', wallets, notes, outputs, addresses, refusedAddresses: refused }, null, 2)}\n`,
  );
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
