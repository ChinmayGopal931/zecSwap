"""Paired block-timestamp replay for Veylor and a direct-payment escrow."""

import argparse
from bisect import bisect_right
from collections import defaultdict
from dataclasses import asdict, dataclass, replace
from hashlib import sha256
from itertools import accumulate
import json
import math
from pathlib import Path
import random
from statistics import fmean, median
from typing import NamedTuple, Optional


READY_BLOCKS_ABOVE = 4
ZEC_TARGET_SECONDS = 25
DEFAULT_HEADERS = Path(__file__).with_name("block-times.json")


class Transaction(NamedTuple):
    submitted: float
    included: float
    confirmed: float


class Chain:
    def __init__(self, name, timestamps):
        raw = list(timestamps)
        if len(raw) < 2 or any(type(t) not in (int, float) or not math.isfinite(t) for t in raw):
            raise ValueError(f"{name} needs a height-ordered array of finite block timestamps")
        self.name = name
        self.times = list(accumulate(raw, max))
        self.clamped = sum(t != observed for t, observed in zip(raw, self.times))

    def transaction(self, submitted, confirmations):
        if confirmations < 1:
            raise ValueError("confirmation counts start at one")
        first = bisect_right(self.times, submitted)
        last = first + confirmations - 1
        if last >= len(self.times):
            raise ValueError(
                f"{self.name} headers end before all events can be observed. "
                "Use a longer fixture or a smaller --start-fraction."
            )
        return Transaction(submitted, self.times[first], self.times[last])


class Policy(NamedTuple):
    ethereum: int
    zcash: int


@dataclass(frozen=True)
class Costs:
    funding_prep: float = 0
    bundle_before_funding: float = 0
    payment_prep: float = 0
    prepayment: float = 0
    ready: float = 0
    sweep: float = 0
    proof: float = 0
    proof_zec_confirmations: Optional[int] = None
    checkpoint_eth_confirmations: int = 0


@dataclass
class Trace:
    start: float
    funding: Transaction
    joint: Transaction
    ready: Transaction
    veylor_claim: Transaction
    sweep: Transaction
    flow_b_funding: Transaction
    direct: Transaction
    evidence_confirmed: float
    proof_ready: float
    checkpoint: Optional[Transaction]
    flow_b_claim: Transaction

    def milestones(self):
        return {
            "wallet_note_included": (self.sweep.included, self.direct.included),
            "wallet_spendable": (self.sweep.confirmed, self.direct.confirmed),
            "maker_credited": (self.veylor_claim.included, self.flow_b_claim.included),
            "maker_confirmed": (self.veylor_claim.confirmed, self.flow_b_claim.confirmed),
            "both_confirmed": (
                max(self.sweep.confirmed, self.veylor_claim.confirmed),
                max(self.direct.confirmed, self.flow_b_claim.confirmed),
            ),
        }

    def phases(self):
        return {
            "shared.funding_preparation": self.funding.submitted - self.start,
            "veylor.funding_inclusion": self.funding.included - self.funding.submitted,
            "veylor.funding_following_blocks": self.funding.confirmed - self.funding.included,
            "shared.payment_preparation": self.joint.submitted - self.funding.confirmed,
            "veylor.joint_payment_inclusion": self.joint.included - self.joint.submitted,
            "veylor.joint_payment_following_blocks": self.joint.confirmed - self.joint.included,
            "veylor.ready_approval": self.ready.submitted - self.joint.confirmed,
            "veylor.ready_inclusion": self.ready.included - self.ready.submitted,
            "veylor.ready_four_more_blocks": self.ready.confirmed - self.ready.included,
            "veylor.claim_inclusion": self.veylor_claim.included - self.veylor_claim.submitted,
            "veylor.sweep_preparation": self.sweep.submitted - self.veylor_claim.included,
            "veylor.sweep_inclusion": self.sweep.included - self.sweep.submitted,
            "veylor.sweep_following_blocks": self.sweep.confirmed - self.sweep.included,
            "veylor.claim_following_blocks": self.veylor_claim.confirmed - self.veylor_claim.included,
            "flow_b.bundle_before_funding": self.flow_b_funding.submitted - self.funding.submitted,
            "flow_b.funding_inclusion": self.flow_b_funding.included - self.flow_b_funding.submitted,
            "flow_b.funding_following_blocks": self.flow_b_funding.confirmed - self.flow_b_funding.included,
            "flow_b.extra_before_payment": ((self.direct.submitted - self.flow_b_funding.confirmed)
                                              - (self.joint.submitted - self.funding.confirmed)),
            "flow_b.direct_payment_inclusion": self.direct.included - self.direct.submitted,
            "flow_b.direct_payment_following_blocks": self.direct.confirmed - self.direct.included,
            "flow_b.inclusion_to_proof_depth": self.evidence_confirmed - self.direct.included,
            "flow_b.proof_or_relay": self.proof_ready - self.evidence_confirmed,
            "flow_b.checkpoint_inclusion": self.checkpoint.included - self.evidence_confirmed if self.checkpoint else 0,
            "flow_b.checkpoint_following_blocks": self.checkpoint.confirmed - self.checkpoint.included if self.checkpoint else 0,
            "flow_b.checkpoint_wait_after_proof": self.flow_b_claim.submitted - self.proof_ready,
            "flow_b.claim_inclusion": self.flow_b_claim.included - self.flow_b_claim.submitted,
            "flow_b.claim_following_blocks": self.flow_b_claim.confirmed - self.flow_b_claim.included,
        }


def replay(start, ethereum, zcash, policy, costs):
    funding = ethereum.transaction(start + costs.funding_prep, policy.ethereum)
    pay_at = funding.confirmed + costs.payment_prep

    joint = zcash.transaction(pay_at, policy.zcash)
    ready = ethereum.transaction(joint.confirmed + costs.ready, 1 + READY_BLOCKS_ABOVE)
    veylor_claim = ethereum.transaction(ready.confirmed, policy.ethereum)
    sweep = zcash.transaction(veylor_claim.included + costs.sweep, policy.zcash)

    flow_b_funding = ethereum.transaction(funding.submitted + costs.bundle_before_funding, policy.ethereum)
    direct = zcash.transaction(flow_b_funding.confirmed + costs.payment_prep + costs.prepayment, policy.zcash)
    proof_depth = costs.proof_zec_confirmations or policy.zcash
    evidence_confirmed = zcash.transaction(direct.submitted, proof_depth).confirmed
    proof_ready = evidence_confirmed + costs.proof
    checkpoint = None
    claim_ready = proof_ready
    if costs.checkpoint_eth_confirmations:
        checkpoint = ethereum.transaction(evidence_confirmed, costs.checkpoint_eth_confirmations)
        claim_ready = max(proof_ready, checkpoint.confirmed)
    flow_b_claim = ethereum.transaction(claim_ready, policy.ethereum)
    return Trace(start, funding, joint, ready, veylor_claim, sweep, flow_b_funding, direct,
                 evidence_confirmed, proof_ready, checkpoint, flow_b_claim)


def historical_clocks(path):
    contents = path.read_bytes()
    data = json.loads(contents)
    metadata = data.get("metadata", {})
    for chain in ("ethereum", "zcash"):
        info = metadata.get(chain, {})
        if "first_height" in info and len(data[chain]) != info["last_height"] - info["first_height"] + 1:
            raise ValueError(f"{chain} header count differs from its recorded height range")
    return (
        Chain("Ethereum", data["ethereum"]),
        Chain("Zcash", data["zcash"]),
        {
            "source": "historical block headers",
            "fixture": path.name,
            "sha256": sha256(contents).hexdigest(),
            "metadata": metadata,
        },
    )


def synthetic_clocks(seed):
    duration = 7 * 24 * 60 * 60
    rng = random.Random(seed)
    blocks = [0.0]
    while blocks[-1] < duration:
        blocks.append(blocks[-1] + rng.expovariate(1 / ZEC_TARGET_SECONDS))
    return (
        Chain("Ethereum", range(0, duration + 1, 12)),
        Chain("Zcash", blocks),
        {"source": "synthetic clock", "ethereum_slot_seconds": 12, "zcash_exponential_mean_seconds": ZEC_TARGET_SECONDS},
    )


def distribution(values):
    ordered = sorted(values)
    result = {"mean": round(fmean(ordered), 3)}
    for percent in (10, 50, 90, 95):
        position = (len(ordered) - 1) * percent / 100
        lo, hi = math.floor(position), math.ceil(position)
        value = ordered[lo] + (ordered[hi] - ordered[lo]) * (position - lo)
        result[f"p{percent}"] = round(value, 3)
    return result


def summarize(starts, ethereum, zcash, policy, costs):
    milestones = defaultdict(lambda: defaultdict(list))
    phases = defaultdict(list)
    for start in starts:
        trace = replay(start, ethereum, zcash, policy, costs)
        for name, (veylor, flow_b) in trace.milestones().items():
            milestones[name]["veylor"].append(veylor - start)
            milestones[name]["flow_b"].append(flow_b - start)
            milestones[name]["paired_saving"].append(veylor - flow_b)
        for name, elapsed in trace.phases().items():
            phases[name].append(elapsed)

    results = {}
    for name, times in milestones.items():
        savings = times["paired_saving"]
        results[name] = {
            **{arm: distribution(values) for arm, values in times.items()},
            "flow_b_faster": sum(s > 0 for s in savings),
            "tied": sum(s == 0 for s in savings),
            "flow_b_slower": sum(s < 0 for s in savings),
        }
    return {
        "ethereum_confirmations": policy.ethereum,
        "zcash_confirmations": policy.zcash,
        "proof_zec_confirmations": costs.proof_zec_confirmations or policy.zcash,
        "checkpoint_eth_confirmations": costs.checkpoint_eth_confirmations,
        "milestones_seconds": results,
        "phase_seconds": {name: distribution(values) for name, values in phases.items()},
    }


def refund_example():
    ethereum = Chain("Ethereum", range(0, 601, 12))
    zcash = Chain("Zcash", range(0, 601, ZEC_TARGET_SECONDS))
    policy = Policy(3, 2)
    trace = replay(1, ethereum, zcash, policy, Costs())
    deadline = trace.funding.included + 300
    cases = {}
    for label, submitted in (("one_block_earlier", deadline - 13), ("at_cutoff", deadline - 1)):
        costs = Costs(proof=submitted - trace.evidence_confirmed)
        delayed = replay(trace.start, ethereum, zcash, policy, costs)
        attempt = delayed.flow_b_claim.included
        accepted = attempt < deadline
        cases[label] = {
            "user_zec_spendable": delayed.direct.confirmed,
            "proof_or_relay_delay": costs.proof,
            "claim_submitted": delayed.flow_b_claim.submitted,
            "claim_included": attempt,
            "claim_accepted": accepted,
            "maker_usdc_credited": attempt if accepted else None,
            "user_usdc_refunded": None if accepted else ethereum.transaction(deadline, 1).included,
        }
    return {
        "clock": f"constructed 12s ETH / {ZEC_TARGET_SECONDS}s ZEC, seconds from clock origin",
        "rule": "Claim before the deadline. The user submits a refund at the deadline.",
        "swap_start": trace.start,
        "funding_included": trace.funding.included,
        "escrow_verified": trace.funding.confirmed,
        "deadline": deadline,
        "outcomes": cases,
    }


def run(clocks, policies, costs, samples, seed, start_fraction):
    ethereum, zcash, clock_info = clocks
    lo = max(ethereum.times[0], zcash.times[0])
    end = min(ethereum.times[-1], zcash.times[-1])
    if lo >= end:
        raise ValueError("the two clocks need an overlapping time interval")
    hi = lo + (end - lo) * start_fraction
    for policy in policies:
        replay(hi, ethereum, zcash, policy, costs)
    rng = random.Random(seed)
    starts = [lo + (hi - lo) * rng.random() for _ in range(samples)]
    return {
        "method": {
            "sample": "Uniform wall-time starts with replacement, shared by both flows and all policies.",
            "inclusion": "Simulated transactions land in the first block strictly after submission.",
            "block_times": "Each timestamp uses the running maximum in height order.",
            "confirmations": "Confirmation one is inclusion. Extra confirmations count following heights.",
            "latency": "Successful-path elapsed seconds from the start of funding preparation.",
            "paired_saving": "Veylor elapsed seconds minus Flow B elapsed seconds for the same start.",
            "flow_b_branches": "Wallet confirmation and proof depth both count from direct ZEC inclusion.",
            "checkpoint": "If enabled, proof and checkpoint publication run in parallel after evidence depth.",
        },
        "clock": {
            **clock_info,
            "overlap_seconds": [lo, end],
            "sample_start_interval_seconds": [lo, hi],
            "start_fraction": start_fraction,
            "header_counts": {"ethereum": len(ethereum.times), "zcash": len(zcash.times)},
            "clamped_header_counts": {"ethereum": ethereum.clamped, "zcash": zcash.clamped},
        },
        "samples_per_scenario": samples,
        "seed": seed,
        "delay_seconds": {key: value for key, value in asdict(costs).items() if not key.endswith("_confirmations")},
        "veylor_ready_blocks_above": READY_BLOCKS_ABOVE,
        "scenarios": [summarize(starts, ethereum, zcash, policy, costs) for policy in policies],
        "flow_b_refund_example": refund_example(),
    }


def print_report(result):
    clock = result["clock"]
    samples = result["samples_per_scenario"]
    print(f"{clock['source']}, {samples} shared wall-time starts per policy, seed {result['seed']}.")
    print("Modeled successful swaps qualify for the first strictly later block. Confirmation 1 is inclusion.")
    print("Times in seconds. Positive paired savings mean Flow B finished earlier on the same start.")
    print(f"Start interval {clock['sample_start_interval_seconds']}, "
          f"clamped headers {clock['clamped_header_counts']}.")
    for scenario in result["scenarios"]:
        print(f"\nETH {scenario['ethereum_confirmations']} / ZEC {scenario['zcash_confirmations']}"
              f" / proof ZEC {scenario['proof_zec_confirmations']} / checkpoint ETH {scenario['checkpoint_eth_confirmations']}")
        print(f"{'Milestone':<24} {'Veylor p50/p95':>16} {'Flow B p50/p95':>16} "
              f"{'Paired p10/p50/p90':>22} {'B faster':>9}")
        for name, value in scenario["milestones_seconds"].items():
            veylor = value["veylor"]
            flow_b = value["flow_b"]
            saving = value["paired_saving"]
            spread = "/".join(f"{saving[q]:.1f}" for q in ("p10", "p50", "p90"))
            pairs = [f"{arm['p50']:.1f}/{arm['p95']:.1f}" for arm in (veylor, flow_b)]
            print(f"{name:<24} {pairs[0]:>16} {pairs[1]:>16} {spread:>22} "
                  f"{value['flow_b_faster'] / samples:>9.1%}")
        print(f"{'Phase':<40} {'mean':>7} {'p50':>7} {'p95':>7}")
        for name, value in scenario["phase_seconds"].items():
            print(f"{name:<40} {value['mean']:7.1f} {value['p50']:7.1f} {value['p95']:7.1f}")
    case = result["flow_b_refund_example"]
    late = case["outcomes"]["at_cutoff"]
    print(f"\nIn the constructed cutoff case, user ZEC is spendable at {late['user_zec_spendable']}s. "
          f"The maker submits at {late['claim_submitted']}s and the claim fails at the {case['deadline']}s "
          f"deadline. The user receives the USDC refund at {late['user_usdc_refunded']}s.")


def positive_int(raw):
    value = int(raw)
    if value < 1:
        raise argparse.ArgumentTypeError("expected a positive integer")
    return value


def parse_policy(raw):
    try:
        parts = raw.split("/")
        if len(parts) == 1:
            parts *= 2
        ethereum, zcash = map(positive_int, parts)
        return Policy(ethereum, zcash)
    except (ValueError, argparse.ArgumentTypeError) as error:
        raise argparse.ArgumentTypeError("use ETH/ZEC, e.g. 3/2, or one positive count for both") from error


def seconds(raw):
    value = float(raw)
    if not math.isfinite(value) or value < 0:
        raise argparse.ArgumentTypeError("seconds must be finite and nonnegative")
    return value


def measured_costs(profile):
    if profile == "blocks":
        return Costs()
    data = json.loads(Path(__file__).with_name("measurements.json").read_text())
    wallet_runs = (s["maker_payment"] for s in data["wallet"]["samples"][1:])
    wallet_seconds = median(r["prepare_and_prove_ms"] + r["sign_extract_store_ms"] +
                            r["in_process_submit_and_verify_ms"] for r in wallet_runs) / 1000
    if profile == "direct-proof":
        proof = median(r["prove_ms"] for r in data["payment"]["runs"]) / 1000
        return Costs(payment_prep=wallet_seconds, proof=proof, checkpoint_eth_confirmations=1)
    rows = data["praxis"]["runs"]
    rows = rows[:1] if profile == "praxis-cold" else rows[1:]
    return Costs(payment_prep=wallet_seconds, bundle_before_funding=median(r["lock_ms"] for r in rows) / 1000,
                 prepayment=median(r["verify_ms"] for r in rows) / 1000,
                 proof=median(r["claim_ms"] for r in rows) / 1000)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", choices=("praxis", "praxis-cold", "direct-proof", "blocks"),
                        default="praxis", help="use recorded component timings (default: warm Praxis)")
    clock = parser.add_mutually_exclusive_group()
    clock.add_argument("--headers", type=Path, default=DEFAULT_HEADERS,
                       help="height-ordered timestamp fixture (defaults to sibling block-times.json)")
    clock.add_argument("--synthetic", action="store_true",
                       help=f"generate 12s ETH slots and exponential ZEC intervals averaging {ZEC_TARGET_SECONDS}s")
    parser.add_argument("--confirmations", type=parse_policy, nargs="+", metavar="ETH/ZEC",
                        default=[Policy(2, 2), Policy(3, 2), Policy(3, 3)])
    parser.add_argument("--samples", type=positive_int, default=2000)
    parser.add_argument("--seed", type=int, default=20261202)
    parser.add_argument("--start-fraction", type=float, default=0.75,
                        help="sample uniform wall time in this first fraction of the overlap")
    parser.add_argument("--funding-prep-seconds", type=seconds, default=0,
                        help="time for either wallet to prepare and submit signed ETH funding")
    parser.add_argument("--payment-prep-seconds", type=seconds,
                        help="override common ZEC payment work remaining after escrow confirmation")
    parser.add_argument("--bundle-before-funding-seconds", type=seconds,
                        help="override Flow B bundle generation before funding submission")
    parser.add_argument("--prepayment-seconds", type=seconds,
                        help="override extra Flow B verification or transfer time after escrow confirmation")
    parser.add_argument("--ready-seconds", type=seconds, default=0,
                        help="time for Veylor to sign and submit Ready after the joint deposit matures")
    parser.add_argument("--sweep-seconds", type=seconds, default=0,
                        help="time for Veylor to prepare and submit the sweep after the share appears")
    parser.add_argument("--proof-zec-confirmations", type=positive_int,
                        help="ZEC depth required for Flow B claim evidence (defaults to the wallet's depth)")
    parser.add_argument("--proof-seconds", type=seconds,
                        help="override the total proof and relay time after the required ZEC depth")
    parser.add_argument("--checkpoint-eth-confirmations", type=int, metavar="N",
                        help="wait for a separate ETH checkpoint at depth N, submitted when proving starts (0 disables)")
    parser.add_argument("--format", choices=("text", "json"), default="text")
    args = parser.parse_args()
    if not 0 < args.start_fraction < 1:
        parser.error("--start-fraction must be between zero and one, exclusive")
    if args.checkpoint_eth_confirmations is not None and args.checkpoint_eth_confirmations < 0:
        parser.error("--checkpoint-eth-confirmations must be nonnegative")
    defaults = measured_costs(args.profile)
    overrides = {name: value for name, value in {
        "payment_prep": args.payment_prep_seconds,
        "bundle_before_funding": args.bundle_before_funding_seconds,
        "prepayment": args.prepayment_seconds,
        "proof": args.proof_seconds,
        "checkpoint_eth_confirmations": args.checkpoint_eth_confirmations,
    }.items() if value is not None}
    costs = replace(
        defaults,
        funding_prep=args.funding_prep_seconds,
        ready=args.ready_seconds,
        sweep=args.sweep_seconds,
        proof_zec_confirmations=args.proof_zec_confirmations,
        **overrides,
    )
    try:
        clocks = synthetic_clocks(args.seed) if args.synthetic else historical_clocks(args.headers)
        result = run(clocks, args.confirmations, costs, args.samples, args.seed, args.start_fraction)
        result["profile"] = args.profile
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.exit(2, f"timing: {error}\n")
    if args.format == "json":
        print(json.dumps(result, indent=2, allow_nan=False))
    else:
        print(f"Timing profile: {args.profile}.")
        print_report(result)


if __name__ == "__main__":
    main()
