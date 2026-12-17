from dataclasses import replace
from itertools import accumulate
import random
import unittest

from timing import Chain, Costs, Policy, refund_example, replay, run


class TimingTests(unittest.TestCase):
    def setUp(self):
        rng = random.Random(20261202)
        self.eth = Chain("Ethereum", list(accumulate(rng.choice((12, 12, 24)) for _ in range(1500))))
        self.zec = Chain("Zcash", list(accumulate(rng.randint(1, 70) for _ in range(800))))
        self.starts = [rng.randrange(100, 6000) for _ in range(64)]
        self.policy = Policy(3, 2)

    def swap(self, start, costs=Costs(), policy=None):
        return replay(start, self.eth, self.zec, policy or self.policy, costs)

    def test_inclusion_and_confirmation_counts(self):
        for start in self.starts:
            trace = self.swap(start)
            future_eth = [t for t in self.eth.times if t > start]
            self.assertEqual(trace.funding.included, future_eth[0])
            self.assertEqual(trace.funding.confirmed, future_eth[self.policy.ethereum - 1])
            after_ready = [t for t in self.eth.times if t > trace.ready.included]
            self.assertEqual(trace.ready.confirmed, after_ready[3])
            self.assertGreater(trace.veylor_claim.included, trace.ready.confirmed)

    def test_repeated_and_regressing_timestamps_keep_all_heights(self):
        rng = random.Random(27)
        raw = [h + rng.randint(-4, 4) for h in range(300)]
        chain = Chain("Zcash", raw)
        observed = [max(raw[:h + 1]) for h in range(len(raw))]
        self.assertEqual(chain.clamped, sum(a != b for a, b in zip(observed, raw)))
        for start in range(0, 240, 3):
            following = [t for t in observed if t > start]
            for depth in range(1, 6):
                self.assertEqual(chain.transaction(start, depth).confirmed, following[depth - 1])

    def test_prework_can_delay_receipt_and_postpayment_work_is_independent(self):
        for start in self.starts:
            initial = self.swap(start)
            later_pay = self.swap(start, Costs(bundle_before_funding=11, prepayment=90))
            later_proof = self.swap(start, Costs(proof=100, proof_zec_confirmations=4))
            self.assertEqual(later_pay.sweep, initial.sweep)
            self.assertGreater(later_pay.direct.confirmed, initial.direct.confirmed)
            self.assertEqual(later_proof.direct, initial.direct)
            self.assertEqual(later_proof.veylor_claim, initial.veylor_claim)
            self.assertGreater(later_proof.flow_b_claim.confirmed, initial.flow_b_claim.confirmed)

    def test_parallel_checkpoint_and_proof_require_a_distinct_claim_block(self):
        for start in self.starts:
            for depth in (1, 2):
                base = Costs(checkpoint_eth_confirmations=depth)
                first = self.swap(start, base)
                gap = first.checkpoint.confirmed - first.evidence_confirmed
                for proof in (0, gap, gap + 60):
                    trace = self.swap(start, replace(base, proof=proof))
                    later = max(trace.evidence_confirmed + proof, trace.checkpoint.confirmed)
                    self.assertEqual(trace.flow_b_claim.submitted, later)
                    self.assertGreater(trace.flow_b_claim.included, later)
                    self.assertEqual(trace.phases()["flow_b.checkpoint_wait_after_proof"], max(gap - proof, 0))

    def test_both_confirmed_waits_for_the_slower_leg_in_each_flow(self):
        for start in self.starts:
            for depth in (1, 3, 8):
                for proof_depth in (1, 5):
                    trace = self.swap(start, Costs(proof_zec_confirmations=proof_depth), Policy(3, depth))
                    expected = (max(trace.sweep.confirmed, trace.veylor_claim.confirmed),
                                max(trace.direct.confirmed, trace.flow_b_claim.confirmed))
                    self.assertEqual(trace.milestones()["both_confirmed"], expected)

    def test_phase_times_reconstruct_wallet_and_maker_milestones(self):
        costs = Costs(funding_prep=5, bundle_before_funding=19, payment_prep=2, prepayment=14,
                      ready=8, sweep=9, proof=10, proof_zec_confirmations=4, checkpoint_eth_confirmations=2)
        for start in self.starts:
            trace = self.swap(start, costs)
            p = trace.phases()
            common = sum(value for phase, value in p.items() if phase.startswith("shared."))
            current_credit = common + sum(p["veylor." + name] for name in (
                "funding_inclusion", "funding_following_blocks", "joint_payment_inclusion",
                "joint_payment_following_blocks", "ready_approval", "ready_inclusion",
                "ready_four_more_blocks", "claim_inclusion",
            ))
            current_wallet = current_credit + sum(p["veylor." + name] for name in (
                "sweep_preparation", "sweep_inclusion", "sweep_following_blocks",
            ))
            direct_inclusion = common + sum(p["flow_b." + name] for name in (
                "bundle_before_funding", "funding_inclusion", "funding_following_blocks",
                "extra_before_payment", "direct_payment_inclusion",
            ))
            direct_wallet = direct_inclusion + p["flow_b.direct_payment_following_blocks"]
            direct_credit = direct_inclusion + sum(p["flow_b." + name] for name in (
                "inclusion_to_proof_depth", "proof_or_relay", "checkpoint_wait_after_proof", "claim_inclusion",
            ))
            self.assertEqual(trace.milestones()["wallet_spendable"], (start + current_wallet, start + direct_wallet))
            self.assertEqual(trace.milestones()["maker_credited"], (start + current_credit, start + direct_credit))

    def test_replay_is_repeatable_and_keeps_slow_trials(self):
        clocks = (self.eth, self.zec, {"source": "simulation"})
        for seed in (17, 99):
            first = run(clocks, [self.policy], Costs(), 64, seed, 0.75)
            self.assertEqual(first, run(clocks, [self.policy], Costs(), 64, seed, 0.75))
            for tally in first["scenarios"][0]["milestones_seconds"].values():
                self.assertEqual(tally["flow_b_faster"] + tally["tied"] + tally["flow_b_slower"], 64)
        with self.assertRaisesRegex(ValueError, "headers end"):
            run(clocks, [self.policy], Costs(proof=100_000), 1, 7, 0.75)

    def test_refund_is_decided_at_execution_while_customer_already_controls_zec(self):
        case = refund_example()
        for name, outcome in case["outcomes"].items():
            with self.subTest(name=name):
                accepted = outcome["claim_included"] < case["deadline"]
                self.assertEqual(outcome["claim_accepted"], accepted)
                self.assertEqual(outcome["maker_usdc_credited"] is not None, accepted)
                self.assertEqual(outcome["user_usdc_refunded"] is None, accepted)
                if not accepted:
                    self.assertLess(outcome["claim_submitted"], case["deadline"])
                    self.assertLess(outcome["user_zec_spendable"], outcome["user_usdc_refunded"])


if __name__ == "__main__":
    unittest.main()
