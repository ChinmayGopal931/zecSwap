use std::collections::BTreeSet;
use std::fmt::Debug;

use zecswap_sim::hunt::{Hunt, Kind, Told, folder, seated, spread};
use zecswap_sim::shrink::{self, Shrinks};
use zecswap_sim::{End, Plan, Report, cli, deposits, guards, lightwallet, reverse, run, run_with};

fn listed(spec: &str) -> Vec<u64> {
    match spec.split_once("..") {
        Some((from, to)) => (from.parse().unwrap()..to.parse().unwrap()).collect(),
        None => spec.split(',').map(|seed| seed.parse().unwrap()).collect(),
    }
}

fn seeds(var: &str, default: impl IntoIterator<Item = u64>) -> Vec<u64> {
    match std::env::var(var) {
        Ok(spec) => listed(&spec),
        Err(_) => default.into_iter().collect(),
    }
}

fn regressions(list: &str) -> Vec<u64> {
    list.lines()
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .collect()
}

fn hold<P: Debug + Send, E: Debug + Send>(seeds: &[u64], run: fn(u64) -> Report<P, E>) {
    assert!(!seeds.is_empty(), "no simulation seeds selected");
    let mut failed = Vec::new();
    spread(seeds, run, |report| {
        if !report.failures.is_empty() {
            failed.push(report);
        }
    });
    for report in &failed {
        eprintln!("{}\n", report.story());
    }
    let seeds: Vec<u64> = failed.iter().map(|report| report.seed).collect();
    assert!(
        seeds.is_empty(),
        "seeds {seeds:?} broke an invariant: replay one with ZECSWAP_SIM_SEEDS=<seed>, and once fixed add it to its regressions list"
    );
}

fn digested<P: Debug, E: Debug>(report: &Report<P, E>)
where
    Report<P, E>: Told,
{
    if std::env::var("ZECSWAP_SIM_DIGEST").is_ok() {
        let kind = <Report<P, E>>::KIND.told();
        println!("digest of {kind} {}: {}", report.seed, report.digest());
    }
}

fn tell<P: Shrinks>()
where
    Report<P, P::Ended>: Told,
{
    let steps = std::env::var("ZECSWAP_SIM_STEPS").unwrap_or_default();
    for seed in seeds("ZECSWAP_SIM_SEEDS", 0..1) {
        let plan = shrink::stepped(P::of(seed), &steps);
        let report = P::run(seed, plan.unwrap_or_else(|refused| panic!("{refused}")));
        println!("{}\n", report.story());
        if std::env::var("ZECSWAP_SIM_TRACE").is_ok() {
            println!("{}", report.trace.join("\n"));
        }
        digested(&report);
    }
}

fn surveyed<P: Debug + Send, E: Debug + Send>(run: fn(u64) -> Report<P, E>)
where
    Report<P, E>: Told,
{
    spread(&seeds("ZECSWAP_SIM_SEEDS", 0..24), run, |report| {
        println!("{}", report.line());
        digested(&report);
    });
}

fn replays<P: Debug + Send, E: Debug + Send + PartialEq>(
    run: fn(u64) -> Report<P, E>,
    some: impl IntoIterator<Item = u64>,
) {
    let twice = |seed| (run(seed), run(seed));
    let selected = seeds("ZECSWAP_SIM_REPLAY", some);
    assert!(!selected.is_empty(), "no replay seeds selected");
    spread(&selected, twice, |(first, second)| {
        let seed = first.seed;
        assert_eq!(first.trace, second.trace, "seed {seed} ran two ways");
        assert_eq!(
            first.failures, second.failures,
            "seed {seed} judged two ways"
        );
        assert!(first.failures.is_empty(), "{}", first.story());
        assert_eq!(first.ended, second.ended, "seed {seed} ended two ways");
        assert_eq!(
            first.stage, second.stage,
            "seed {seed} left two chain stages"
        );
    });
}

fn asked(all: &[u64]) -> Vec<(Kind, Vec<u64>)> {
    let run = |asked: &str| {
        let (name, own) = asked.split_once('=').unzip();
        let kind = Kind::named(name.unwrap_or(asked));
        let kind = kind.expect("a run: forward, reverse, deposits, zcash, guards or cli");
        (kind, own.map_or_else(|| all.to_vec(), listed))
    };
    match std::env::var("ZECSWAP_SIM_RUNS") {
        Ok(runs) => runs.split(',').map(run).collect(),
        Err(_) => Kind::ALL.map(|kind| (kind, all.to_vec())).to_vec(),
    }
}

fn shrunk(kind: Kind, seed: u64, way: Option<&str>) {
    let shrunk = shrink::shrink(kind, seed, way, &folder());
    let shrunk = shrunk.expect("a folder to keep the shrunk plan in");
    if shrunk.is_empty() {
        let so = way.map_or(String::new(), |way| format!(" as [{way}]"));
        let run = kind.name();
        println!("{run} seed {seed} does not fail{so} on this tree: nothing to shrink\n");
    }
    for shrunk in shrunk {
        let kept = match shrunk.earlier {
            true => "kept from an earlier shrink on this tree in",
            false => "kept in",
        };
        println!("{}{kept} {}\n", shrunk.text, shrunk.kept.display());
    }
}

#[test]
#[ignore = "hunts seeds over the six runs, ZECSWAP_SIM_THREADS at once: ZECSWAP_SIM_SEEDS=0..4000 cargo test -p zecswap-sim hunt -- --exact --ignored --nocapture"]
fn hunt() {
    let asked = Hunt {
        runs: asked(&seeds("ZECSWAP_SIM_SEEDS", 0..200)),
        folder: folder(),
    };
    let summary = zecswap_sim::hunt::hunt(&asked).expect("a folder to keep the hunt in");
    println!("{summary}");
    if std::env::var("ZECSWAP_SIM_SHRINK").is_ok() {
        for (kind, seed, way) in &summary.new {
            shrunk(*kind, *seed, Some(way));
        }
    }
    let new: Vec<&str> = summary.new.iter().map(|(.., way)| way.as_str()).collect();
    assert!(
        new.is_empty(),
        "the hunt met ways of failing with no label in {}: {}",
        folder().join("labels.txt").display(),
        new.join(" ")
    );
}

#[test]
#[ignore = "shrinks failing seeds to the simplest plans that fail the same way: ZECSWAP_SIM_SEEDS=<seed> ZECSWAP_SIM_RUNS=<run> cargo test -p zecswap-sim shrink -- --exact --ignored --nocapture"]
fn shrink() {
    let seeds = std::env::var("ZECSWAP_SIM_SEEDS").expect("ZECSWAP_SIM_SEEDS, the seeds to shrink");
    for (kind, seeds) in asked(&listed(&seeds)) {
        for seed in seeds {
            shrunk(kind, seed, None);
        }
    }
}

#[test]
fn a_swap_with_nothing_wrong_pays_the_users_note() {
    let report = seated(|| run_with(1, Plan::plain()));
    assert!(report.failures.is_empty(), "{}", report.story());
    assert!(
        matches!(report.ended, Some(End::Paid(_))),
        "{}",
        report.story()
    );
}

#[test]
fn every_seed_keeps_the_invariants() {
    hold(&seeds("ZECSWAP_SIM_SEEDS", 0..32), run);
}

#[test]
fn seeds_that_once_failed_still_hold() {
    hold(&regressions(include_str!("../regressions.txt")), run);
}

#[test]
#[ignore = "tells a seed's story: ZECSWAP_SIM_SEEDS=<seed> cargo test -p zecswap-sim story -- --ignored --nocapture"]
fn story() {
    tell::<Plan>();
}

#[test]
#[ignore = "one line a seed: ZECSWAP_SIM_SEEDS=0..200 cargo test -p zecswap-sim survey -- --ignored --nocapture"]
fn survey() {
    surveyed(run);
}

#[test]
#[ignore = "tells the story of a swap with nothing wrong"]
fn plain_story() {
    let report = run_with(1, Plan::plain());
    println!("{}\n{}", report.story(), report.trace.join("\n"));
}

#[test]
fn a_seed_replays_to_the_same_trace() {
    replays(run, 3..6);
}

#[test]
fn a_reverse_swap_with_nothing_wrong_sends_the_zec() {
    let report = seated(|| reverse::run_with(1, reverse::Plan::plain()));
    assert!(report.failures.is_empty(), "{}", report.story());
    assert!(
        matches!(report.ended, Some(reverse::Ended::Received(_))),
        "{}",
        report.story()
    );
}

#[test]
fn every_reverse_seed_keeps_the_invariants() {
    hold(&seeds("ZECSWAP_SIM_SEEDS", 0..32), reverse::run);
}

#[test]
fn reverse_seeds_that_once_failed_still_hold() {
    let seeds = regressions(include_str!("../reverse-regressions.txt"));
    hold(&seeds, reverse::run);
}

#[test]
#[ignore = "tells a reverse seed's story: ZECSWAP_SIM_SEEDS=<seed> cargo test -p zecswap-sim reverse_story -- --ignored --nocapture"]
fn reverse_story() {
    tell::<reverse::Plan>();
}

#[test]
#[ignore = "one line a reverse seed: ZECSWAP_SIM_SEEDS=0..200 cargo test -p zecswap-sim reverse_survey -- --ignored --nocapture"]
fn reverse_survey() {
    surveyed(reverse::run);
}

#[test]
#[ignore = "tells the story of a reverse swap with nothing wrong"]
fn plain_reverse_story() {
    let report = reverse::run_with(1, reverse::Plan::plain());
    println!("{}\n{}", report.story(), report.trace.join("\n"));
}

#[test]
fn a_reverse_seed_replays_to_the_same_trace() {
    replays(reverse::run, 3..6);
}

#[test]
fn a_deposit_with_nothing_wrong_reaches_the_wallets_note() {
    let report = seated(|| deposits::run_with(1, deposits::Plan::plain()));
    assert!(report.failures.is_empty(), "{}", report.story());
    let ended = report.ended.as_ref().expect("a tally");
    assert!(
        ended.private > 0 && ended.waiting == 0 && ended.believed == 1,
        "{}",
        report.story()
    );
}

#[test]
fn every_deposit_seed_keeps_the_invariants() {
    hold(&seeds("ZECSWAP_SIM_SEEDS", 0..16), deposits::run);
}

#[test]
fn deposit_seeds_that_once_failed_still_hold() {
    let seeds = regressions(include_str!("../deposit-regressions.txt"));
    hold(&seeds, deposits::run);
}

#[test]
#[ignore = "tells a deposit seed's story: ZECSWAP_SIM_SEEDS=<seed> cargo test -p zecswap-sim deposit_story -- --ignored --nocapture"]
fn deposit_story() {
    tell::<deposits::Plan>();
}

#[test]
#[ignore = "one line a deposit seed: ZECSWAP_SIM_SEEDS=0..200 cargo test -p zecswap-sim deposit_survey -- --ignored --nocapture"]
fn deposit_survey() {
    surveyed(deposits::run);
}

#[test]
#[ignore = "tells the story of a deposit with nothing wrong"]
fn plain_deposit_story() {
    let report = deposits::run_with(1, deposits::Plan::plain());
    println!("{}\n{}", report.story(), report.trace.join("\n"));
}

#[test]
fn a_deposit_seed_replays_to_the_same_trace() {
    replays(deposits::run, 3..6);
}

#[test]
fn a_zcash_wallet_with_nothing_wrong_sweeps_its_deposit() {
    let report = seated(|| lightwallet::run_with(1, lightwallet::Plan::plain()));
    assert!(report.failures.is_empty(), "{}", report.story());
    let ended = report.ended.as_ref().expect("a tally");
    assert!(
        ended.errands == [Some(lightwallet::End::Swept(500_000))] && ended.own == 1_490_000,
        "{}",
        report.story()
    );
}

#[test]
fn every_zcash_seed_keeps_the_invariants() {
    hold(&seeds("ZECSWAP_SIM_SEEDS", 0..6), lightwallet::run);
}

#[test]
fn zcash_seeds_that_once_failed_still_hold() {
    let seeds = regressions(include_str!("../zcash-regressions.txt"));
    hold(&seeds, lightwallet::run);
}

#[test]
#[ignore = "tells a Zcash wallet seed's story: ZECSWAP_SIM_SEEDS=<seed> cargo test -p zecswap-sim zcash_story -- --ignored --nocapture"]
fn zcash_story() {
    tell::<lightwallet::Plan>();
}

#[test]
#[ignore = "one line a Zcash wallet seed: ZECSWAP_SIM_SEEDS=0..200 cargo test -p zecswap-sim zcash_survey -- --ignored --nocapture"]
fn zcash_survey() {
    surveyed(lightwallet::run);
}

#[test]
#[ignore = "tells the story of a Zcash wallet with nothing wrong"]
fn plain_zcash_story() {
    let report = lightwallet::run_with(1, lightwallet::Plan::plain());
    println!("{}\n{}", report.story(), report.trace.join("\n"));
}

#[test]
fn a_zcash_seed_replays_to_the_same_trace() {
    replays(lightwallet::run, 3..5);
}

#[test]
fn a_relayer_asked_nothing_wrong_serves_each_request() {
    let report = seated(|| guards::run_with(1, guards::Plan::plain()));
    assert!(report.failures.is_empty(), "{}", report.story());
    let ended = report.ended.as_ref().expect("a tally");
    assert!(
        ended.landed == 2 && ended.reverted == 0 && ended.refused == 0,
        "{}",
        report.story()
    );
}

#[test]
fn overlapping_relayer_requests_settle_once() {
    let schedules = seeds("ZECSWAP_SIM_SEEDS", 0..24);
    assert!(!schedules.is_empty(), "no relayer schedules selected");
    let mut orders = BTreeSet::new();
    let mut concurrent = BTreeSet::new();
    spread(
        &schedules,
        |seed| guards::run_with(seed, guards::Plan::overlapping(seed)),
        |report| {
            let ended = report.ended.as_ref().expect("a tally");
            assert!(
                report.failures.is_empty()
                    && ended.landed == 2
                    && ended.reverted == 0
                    && ended.refused > 0,
                "{}",
                report.story()
            );
            let seed = report.seed;
            let traffic = &ended.traffic;
            let copies = seed % 12 >= 6;
            let restart = seed % 24 >= 12;
            let mut expected: Vec<_> = report.plan.requests.iter().enumerate().collect();
            expected.sort_by_key(|(_, request)| request.at);
            let expected: Vec<_> = expected.iter().map(|(number, _)| *number).collect();
            let order: Vec<_> = traffic.arrivals.iter().map(|(number, _)| *number).collect();
            assert_eq!(order, expected, "handler arrival order in seed {seed}");
            assert_eq!(
                order.len(),
                3,
                "both valid requests and the refusal must arrive"
            );
            let first = traffic.arrivals[0].1;
            let last = traffic.arrivals[2].1;
            assert!(
                last - first <= 2,
                "requests missed their two-second burst in seed {seed}"
            );
            let mut delivered = traffic.duplicate_deliveries.clone();
            delivered.sort_unstable();
            assert_eq!(
                delivered,
                if copies { vec![0, 1, 2] } else { vec![] },
                "extra deliveries in seed {seed}"
            );
            if copies {
                assert!(
                    traffic.overlapping.iter().any(|(a, b)| a == b),
                    "no duplicate was in flight in seed {seed}"
                );
            }
            assert_eq!(
                traffic.lifetimes.len(),
                1 + usize::from(restart),
                "relayer lifetimes in seed {seed}"
            );
            if restart {
                let stopped = traffic.lifetimes[0].1.expect("first relayer stopped");
                assert!(
                    (first..=last).contains(&stopped) && traffic.lifetimes[1].0 > stopped,
                    "restart missed the burst in seed {seed}"
                );
            }
            orders.insert((copies, restart, order));
            if traffic.overlapping.contains(&(0, 1)) {
                concurrent.insert((copies, restart));
            }
        },
    );
    if schedules
        .iter()
        .map(|s| s % 24)
        .collect::<BTreeSet<_>>()
        .len()
        == 24
    {
        assert_eq!(
            orders.len(),
            24,
            "each fault combination must exercise all six arrival orders"
        );
        assert_eq!(
            concurrent.len(),
            4,
            "the two valid handlers must overlap under each fault combination"
        );
    }
}

#[test]
fn every_guard_seed_keeps_the_invariants() {
    hold(&seeds("ZECSWAP_SIM_SEEDS", 0..24), guards::run);
}

#[test]
fn guard_seeds_that_once_failed_still_hold() {
    let seeds = regressions(include_str!("../guard-regressions.txt"));
    hold(&seeds, guards::run);
}

#[test]
#[ignore = "tells a relayer seed's story: ZECSWAP_SIM_SEEDS=<seed> cargo test -p zecswap-sim guard_story -- --ignored --nocapture"]
fn guard_story() {
    tell::<guards::Plan>();
}

#[test]
#[ignore = "one line a relayer seed: ZECSWAP_SIM_SEEDS=0..200 cargo test -p zecswap-sim guard_survey -- --ignored --nocapture"]
fn guard_survey() {
    surveyed(guards::run);
}

#[test]
#[ignore = "tells the story of a relayer asked nothing wrong"]
fn plain_guard_story() {
    let report = guards::run_with(1, guards::Plan::plain());
    println!("{}\n{}", report.story(), report.trace.join("\n"));
}

#[test]
fn a_guard_seed_replays_to_the_same_trace() {
    replays(guards::run, 3..6);
}

fn check_cli_payout(service: zecswap_sim::Service) {
    let plan = cli::Plan {
        service,
        ..cli::Plan::plain()
    };
    let report = seated(|| cli::run_with(1, plan));
    assert!(report.failures.is_empty(), "{}", report.story());
    let ended = report.ended.as_ref().expect("a tally");
    assert_eq!(ended.swaps, [cli::Finish::Paid(5_000_000)]);
    // The relayer takes 150,000 units and Railgun takes 25 basis points of the rest.
    assert_eq!(ended.shielded, 4_837_875);
}

#[test]
fn a_command_line_swap_with_nothing_wrong_pays_the_users_note() {
    check_cli_payout(zecswap_sim::Service::Honest);
}

#[test]
fn the_cli_recovers_the_note_when_the_first_payout_is_skipped() {
    check_cli_payout(zecswap_sim::Service::SkipsPayouts);
}

#[test]
fn every_cli_seed_keeps_the_invariants() {
    hold(&seeds("ZECSWAP_SIM_SEEDS", 0..2), cli::run);
}

#[test]
fn cli_seeds_that_once_failed_still_hold() {
    let seeds = regressions(include_str!("../cli-regressions.txt"));
    hold(&seeds, cli::run);
}

#[test]
#[ignore = "tells a command-line seed's story: ZECSWAP_SIM_SEEDS=<seed> cargo test -p zecswap-sim cli_story -- --ignored --nocapture"]
fn cli_story() {
    tell::<cli::Plan>();
}

#[test]
#[ignore = "one line a command-line seed: ZECSWAP_SIM_SEEDS=0..200 cargo test -p zecswap-sim cli_survey -- --ignored --nocapture"]
fn cli_survey() {
    surveyed(cli::run);
}

#[test]
#[ignore = "tells the story of a command-line swap with nothing wrong"]
fn plain_cli_story() {
    let report = cli::run_with(1, cli::Plan::plain());
    println!("{}\n{}", report.story(), report.trace.join("\n"));
}

#[test]
fn a_cli_seed_replays_to_the_same_trace() {
    replays(cli::run, 1..2);
}

#[test]
fn reverse_wallet_recovers_on_the_canonical_chains() {
    let schedules = seeds("ZECSWAP_SIM_SEEDS", 0..reverse::recovery::SCHEDULES);
    assert!(!schedules.is_empty(), "no recovery schedules selected");
    hold(&schedules, reverse::recovery::run);
}

#[test]
fn a_reverse_wallet_recovery_replays() {
    replays(reverse::recovery::run, [0, 1, 15, 292, 293]);
}

#[test]
fn reverse_wallet_recovers_after_a_completed_subtree_changes() {
    let report = seated(|| reverse::recovery::run(15));
    assert!(
        report.failures.is_empty()
            && report
                .trace
                .iter()
                .any(|line| line == "reorg replaced a completed subtree root")
            && report
                .trace
                .iter()
                .any(|line| line == "inconsistent subtree roots blocked ready"),
        "{}",
        report.story()
    );
}
