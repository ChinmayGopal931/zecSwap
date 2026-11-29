// Proves the sponsored reverse funding (Railgun V2 Relay Adapt) for the zecswap-cli wallet seed.
// Follows the bridge repo's send.cjs and the wallet fork's reverse.js. Prints public data only.
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');
const ENGINE = process.env.ENGINE_DIR ?? path.resolve(__dirname, '../../crates/zecswap-railgun/engine');
const req = (m) => require(require.resolve(m, { paths: [ENGINE] }));
const memdown = req('memdown');
const snarkjs = req('snarkjs');
const W = req('@railgun-community/wallet');
const { NetworkName, NETWORK_CONFIG, TXIDVersion, EVMGasType, getEVMGasTypeForTransaction } = req('@railgun-community/shared-models');
const { Mnemonic } = req('@railgun-community/engine');
const { Contract, JsonRpcProvider, getAddress } = req('ethers');
const { wallet } = require(path.join(ENGINE, 'engine.cjs'));

const NETWORK = NetworkName.EthereumSepolia;
const POI_NODE = 'https://ppoi.fdi.network/';
const V2 = TXIDVersion.V2_PoseidonMerkle;
const { chain } = NETWORK_CONFIG[NETWORK];
const started = Date.now();
const log = (m) => console.error(`${((Date.now() - started) / 1000).toFixed(0)}s ${m}`);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const env = (name) => { const v = process.env[name]; if (!v) throw new Error(`${name} is not set`); return v; };
const same = (a, b) => getAddress(a) === getAddress(b);

function fundingAmounts(escrow, basisPoints) {
  if (escrow <= 0n || basisPoints < 0n || basisPoints >= 10000n) throw new Error('invalid funding amount or fee');
  const debit = (escrow - 1n) * 10000n / (10000n - basisPoints) + 1n;
  return { debit, railgunFee: debit - escrow };
}

function artifactStore(dir) {
  const at = (file) => path.join(dir, file);
  return new W.ArtifactStore(
    (file) => fs.promises.readFile(at(file)),
    async (folder, file, item) => { await fs.promises.mkdir(at(folder), { recursive: true }); await fs.promises.writeFile(at(file), item); },
    async (file) => fs.existsSync(at(file)),
  );
}

const buckets = new Map();
let reports = 0;
W.setOnBalanceUpdateCallback(({ balanceBucket, erc20Amounts }) => { buckets.set(balanceBucket, erc20Amounts); reports += 1; });

async function balance(id, token) {
  const before = reports;
  await W.refreshBalances(chain, [id]);
  for (let waited = 0; reports === before; waited += 1) {
    if (waited === 180) throw new Error('the SDK reported no balances after its scan');
    await sleep(1000);
  }
  await sleep(1500);
  const held = [];
  let spendable = 0n;
  for (const [bucket, amounts] of buckets) {
    const amount = amounts.find((a) => a.tokenAddress.toLowerCase() === token.toLowerCase())?.amount ?? 0n;
    if (amount > 0n) held.push(`${amount} ${bucket}`);
    if (bucket === 'Spendable') spendable += amount;
  }
  return { spendable, held };
}

async function waitSpendable(id, token, needed, waitSeconds) {
  const deadline = Date.now() + waitSeconds * 1000;
  for (;;) {
    const { spendable, held } = await balance(id, token);
    log(`${spendable} spendable of ${held.join(', ') || 'nothing'}; ${needed} needed`);
    if (spendable >= needed) return spendable;
    if (Date.now() > deadline) throw new Error(`only ${spendable} of ${needed} became spendable`);
    await W.generatePOIsForWallet(NETWORK, id).catch((e) => log(`screening proofs: ${e.message}`));
    await W.refreshReceivePOIsForWallet(V2, NETWORK, id).catch((e) => log(`screening status: ${e.message}`));
    await sleep(10_000);
  }
}

async function open() {
  const rpc = env('EVM_RPC_URL');
  const seed = fs.readFileSync(path.join(env('ZECSWAP_CLI_DIR'), 'seed'), 'utf8').trim().replace(/^0x/, '');
  const keys = await wallet(`0x${seed}`, 0);
  // The CLI wallet is a raw 32-byte seed, not a mnemonic: hand the engine that seed for a throwaway phrase.
  const phrase = Mnemonic.generate();
  const toSeed = Mnemonic.toSeed;
  Mnemonic.toSeed = (mnemonic, password) => (mnemonic === phrase ? seed : toSeed(mnemonic, password));
  await W.startRailgunEngine('veylorrt', memdown(), false, artifactStore(env('RAILGUN_ARTIFACTS')), false, false, [POI_NODE]);
  W.getProver().setSnarkJSGroth16(snarkjs.groth16);
  let scanned = -1;
  W.setOnUTXOMerkletreeScanCallback(({ scanStatus, progress }) => {
    const percent = Math.floor(progress * 4) * 25;
    if (percent !== scanned || scanStatus !== 'Updated') log(`note tree ${scanStatus} ${percent}%`);
    scanned = percent;
  });
  const provider = { provider: rpc, priority: 1, weight: 2, maxLogsPerBatch: 10, stallTimeout: 2500 };
  await W.loadProvider({ chainId: chain.id, providers: [provider] }, NETWORK, 10_000);
  const encryptionKey = crypto.randomBytes(32).toString('hex');
  const creation = { [NETWORK]: Number(env('RAILGUN_CREATION_BLOCK')) };
  const info = await W.createRailgunWallet(encryptionKey, phrase, creation, 0);
  if (info.railgunAddress !== keys.address) throw new Error('the SDK opened a different wallet than the CLI seed derives');
  log(`wallet ${info.railgunAddress}`);
  return { id: info.id, address: info.railgunAddress, encryptionKey, rpc };
}

async function fund(units) {
  if (!Number.isSafeInteger(units) || units < 1 || units > 0xffffffff) throw new Error('units must be a positive 32-bit integer');
  const dir = env('ZECSWAP_CLI_DIR');
  const bin = env('REVERSE_BIN');
  const token = env('ZECSWAP_TOKEN');
  const contract = env('ZECSWAP_CONTRACT');
  const callsFile = path.join(dir, 'reverse-calls.json');
  const fundingFile = path.join(dir, 'reverse-funding.json');
  if (fs.existsSync(fundingFile)) {
    log('a proved funding transaction is already saved; submitting that one unchanged');
    execFileSync(bin, ['submit', '--funding', fundingFile], { stdio: 'inherit' });
    return { resubmitted: true };
  }
  const session = await open();
  const terms = await (await fetch(`${env('ZECSWAP_RELAYER_URL')}/v1/terms`)).json();
  const sponsor = terms.reverseFunding;
  if (!sponsor) throw new Error('the relayer offers no sponsored reverse funding');
  const maxFee = BigInt(process.env.MAX_FUNDING_FEE ?? '250000');
  const maxDebit = BigInt(process.env.MAX_REVERSE_DEBIT ?? '1300000');
  if (BigInt(sponsor.fee) > maxFee) throw new Error('the quoted funding fee exceeds MAX_FUNDING_FEE');
  const config = NETWORK_CONFIG[NETWORK];
  if (terms.chainId !== chain.id || !same(terms.contract, contract) || !same(sponsor.token, token)) throw new Error('the relayer serves another deployment');
  if (!same(sponsor.relayAdapt, config.relayAdaptContract)) throw new Error('the funding adapter differs from the engine');
  const railgun = new Contract(config.proxyContract, ['function unshieldFee() view returns (uint120)'], new JsonRpcProvider(session.rpc));
  const basisPoints = BigInt(await railgun.unshieldFee());
  const estimate = fundingAmounts(BigInt(units) + BigInt(sponsor.fee), basisPoints);
  if (estimate.debit > maxDebit) throw new Error('the estimated token debit exceeds MAX_REVERSE_DEBIT');
  log(`unshield fee ${basisPoints} bps; about ${estimate.debit} needed for ${units} units plus the ${sponsor.fee} funding fee`);
  await waitSpendable(session.id, token, estimate.debit, Number(process.env.RAILGUN_WAIT_SECONDS ?? 1200));

  execFileSync(bin, ['prepare', '--units', String(units), '--max-funding-fee', maxFee.toString(), '--out', callsFile], { stdio: 'inherit' });
  const request = JSON.parse(fs.readFileSync(callsFile, 'utf8'));
  const calls = request.calls;
  if (calls.length !== 3 || !same(calls[0].to, token) || !same(calls[1].to, contract) || !same(calls[2].to, token)) throw new Error('expected approval, escrow open and relayer fee');
  if (!same(request.relayAdapt, config.relayAdaptContract) || !same(request.token, token)) throw new Error('prepared calls name another deployment');
  const cost = fundingAmounts(BigInt(request.amount) + BigInt(request.fee), basisPoints);
  if (cost.debit > maxDebit) throw new Error('the quoted token debit exceeds MAX_REVERSE_DEBIT');
  const { spendable } = await balance(session.id, token);
  if (spendable < cost.debit) throw new Error(`only ${spendable} spendable; ${cost.debit} needed`);
  const left = request.fundingDeadline - Math.floor(Date.now() / 1000);
  if (left < 180) throw new Error(`only ${left}s left before the funding deadline`);
  log(`proving: unshield ${cost.debit} (escrow ${request.amount}, funding fee ${request.fee}, Railgun fee ${cost.railgunFee}); ${left}s to the funding deadline`);

  const unshield = [{ tokenAddress: token, amount: cost.debit }];
  const shield = [{ tokenAddress: token, recipientAddress: session.address }];
  const transactions = calls.map(({ to, data }) => ({ to, data, value: 0n }));
  const evmGasType = getEVMGasTypeForTransaction(NETWORK, true);
  if (evmGasType !== EVMGasType.Type2) throw new Error('unsupported funding gas type');
  let shown = -1;
  const progress = (p) => { const step = Math.floor(p / 25) * 25; if (step !== shown) log(`proof ${step}%`); shown = step; };
  await W.generateCrossContractCallsProof(V2, NETWORK, session.id, session.encryptionKey, unshield, [], shield, [], transactions, undefined, true, undefined, undefined, progress);
  const { transaction } = await W.populateProvedCrossContractCalls(V2, NETWORK, session.id, unshield, [], shield, [], transactions, undefined, true, undefined,
    { evmGasType, gasEstimate: 0n, maxFeePerGas: 0n, maxPriorityFeePerGas: 0n });
  if (!same(transaction.to, config.relayAdaptContract) || BigInt(transaction.value ?? 0n) !== 0n) throw new Error('unexpected sponsored funding destination or value');
  if (!/^0x(?:[0-9a-fA-F]{2}){4,65536}$/.test(transaction.data)) throw new Error('invalid sponsored funding calldata');
  const prepared = { to: transaction.to, data: transaction.data, value: '0' };
  fs.writeFileSync(`${fundingFile}.tmp`, JSON.stringify(prepared), { mode: 0o600 });
  fs.renameSync(`${fundingFile}.tmp`, fundingFile);
  log(`proved ${(transaction.data.length - 2) / 2} bytes of calldata; saved before submission`);
  execFileSync(bin, ['submit', '--funding', fundingFile], { stdio: 'inherit' });
  return { swapId: request.swapId, debit: cost.debit.toString(), railgunFee: cost.railgunFee.toString(), escrow: request.amount, fundingFee: request.fee };
}

async function main() {
  const [command, arg] = process.argv.slice(2);
  if (command === 'balance') {
    const session = await open();
    const needed = BigInt(arg ?? 0);
    const result = needed > 0n
      ? { spendable: await waitSpendable(session.id, env('ZECSWAP_TOKEN'), needed, Number(process.env.RAILGUN_WAIT_SECONDS ?? 1200)) }
      : await balance(session.id, env('ZECSWAP_TOKEN'));
    return { address: session.address, spendable: result.spendable.toString(), held: result.held ?? [] };
  }
  if (command === 'fund') return fund(Number(arg));
  throw new Error('usage: node fund.cjs balance [needed] | fund <units>');
}

main().then(
  async (result) => { process.stdout.write(`${JSON.stringify(result)}\n`); await W.stopRailgunEngine().catch(() => {}); process.exit(0); },
  (error) => { console.error(error.message); process.exit(1); },
);
