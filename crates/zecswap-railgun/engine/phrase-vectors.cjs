const { HDNodeWallet, Mnemonic, computeHmac, dataSlice, toUtf8Bytes } = require('ethers');

const BIP85_24_WORDS = "m/83696968'/39'/0'/24'";
const ENTROPY_KEY = toUtf8Bytes('bip-entropy-from-k');

const entropy = (node) => dataSlice(computeHmac('sha512', ENTROPY_KEY, node.privateKey), 0, 32);

const spec = HDNodeWallet.fromExtendedKey(
  'xprv9s21ZrQH143K2LBWUUQRFXhucrQqBpKdRRxNVq2zBqsx8HVqFk2uYo8kmbaLLHRdqtQpUm98uKfu3vca1LqdGhUtyoFnCNkfmXRyPXLjbKb',
).derivePath(`${BIP85_24_WORDS}/0'`);
if (
  Mnemonic.fromEntropy(entropy(spec)).phrase !==
  'puppy ocean match cereal symbol another shed magic wrap hammer bulb intact gadget divorce twin tonight reason outdoor destroy simple truth cigar social volcano'
) {
  throw new Error("BIP-85's 24-word vector does not come out");
}

const phrases = [
  'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about',
  'test test test test test test test test test test test junk',
  'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art',
  'puppy ocean match cereal symbol another shed magic wrap hammer bulb intact gadget divorce twin tonight reason outdoor destroy simple truth cigar social volcano',
];
const vectors = [];
for (const phrase of phrases) {
  const seed = Mnemonic.fromPhrase(phrase).computeSeed();
  const root = HDNodeWallet.fromSeed(seed);
  for (const account of [0, 1]) {
    const railgun = Mnemonic.fromEntropy(entropy(root.derivePath(`${BIP85_24_WORDS}/${account}'`)));
    vectors.push({
      phrase,
      seed,
      account,
      railgunPhrase: railgun.phrase,
      railgunSeed: railgun.computeSeed(),
    });
  }
}
console.log(JSON.stringify(vectors, null, 2));
