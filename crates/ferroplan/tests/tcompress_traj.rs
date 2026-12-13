//! The compression rung under hard trajectory constraints (0.32 Lane K,
//! default on, `FF_TCOMPRESS_TRAJ=0` off; `tcompress::relax_timed`).
//!
//! The probe's finding (docs/roadmap-0.32.md, Lane K): `tpp-metric-time-
//! constraints` i1 is solved by the rung in a hundredth of a second with
//! its constraints taken out and never by the decision-epoch ladder, and
//! the rung declined every constrained task. Here it takes them: the
//! classical search runs under the constraints' untimed shadow, and the
//! validator referees the original block on the clock.
//!
//! One test, because the switch is an environment variable and the
//! phases must not race: (1) off, the rung declines as it always has;
//! (2) on, a `sometime` forces the second truck out and an `always` keeps
//! the two apart, and the plan validates against the ORIGINAL pair; (3) a
//! `within` the plan can meet is met; (4) a `within` no plan can meet is a
//! refusal, never a plan; (5) a soft constraint is declined by name.

use ferroplan::parser::{parse_domain, parse_problem};
use ferroplan::tcompress::{self, Bet};
use ferroplan::temporal;

fn domain(constraints: &str) -> String {
    format!(
        "(define (domain haul)
 (:requirements :typing :adl :durative-actions :constraints)
 (:types truck place)
 (:predicates (at ?t - truck ?p - place) (market ?p - place) (depot ?p - place)
              (has ?t - truck) (delivered))
 {constraints}
 (:durative-action drive
   :parameters (?t - truck ?from ?to - place)
   :duration (= ?duration 5)
   :condition (and (at start (at ?t ?from)))
   :effect (and (at start (not (at ?t ?from))) (at end (at ?t ?to))))
 (:durative-action fetch
   :parameters (?t - truck ?m - place)
   :duration (= ?duration 1)
   :condition (and (at start (market ?m)) (over all (at ?t ?m)))
   :effect (and (at end (has ?t))))
 (:durative-action deliver
   :parameters (?t - truck ?d - place)
   :duration (= ?duration 1)
   :condition (and (at start (depot ?d)) (at start (has ?t)) (over all (at ?t ?d)))
   :effect (and (at end (delivered)))))"
    )
}

const PROBLEM: &str = "(define (problem h) (:domain haul)
 (:objects t1 t2 - truck d m - place)
 (:init (at t1 d) (at t2 d) (depot d) (market m))
 (:goal (delivered)))";

const BOTH_OUT_AND_APART: &str = "(forall (?t - truck) (sometime (has ?t)))
   (forall (?a ?b - truck ?p - place)
     (always (imply (and (market ?p) (at ?a ?p) (at ?b ?p)) (= ?a ?b))))";

fn rung(constraints: &str) -> Option<temporal::TimedPlan> {
    let d = parse_domain(&domain(&format!("(:constraints (and {constraints}))"))).unwrap();
    let p = parse_problem(PROBLEM).unwrap();
    assert_eq!(tcompress::declines(&d, &p), None, "{constraints}");
    let plan = tcompress::solve(&d, &p, 1, Bet::Rest)?;
    temporal::validate(&d, &p, &plan).expect("the original pair's validator");
    Some(plan)
}

#[test]
fn hard_constraints_ride_the_compressed_task() {
    let d = parse_domain(&domain(&format!(
        "(:constraints (and {BOTH_OUT_AND_APART}))"
    )))
    .unwrap();
    let p = parse_problem(PROBLEM).unwrap();

    // (1) the hatch: declined, by the old name.
    std::env::set_var("FF_TCOMPRESS_TRAJ", "0");
    assert_eq!(tcompress::declines(&d, &p), Some("trajectory constraints"));

    std::env::set_var("FF_TCOMPRESS_TRAJ", "1");

    // (2) both trucks fetch, never at the market together.
    let plan = rung(BOTH_OUT_AND_APART).expect("a plan under the constraints");
    for t in ["t1", "t2"] {
        assert!(
            plan.steps.iter().any(|s| {
                let a = s.action.to_ascii_lowercase();
                a.starts_with("fetch") && a.contains(t)
            }),
            "{t} never fetched: {:?}",
            plan.steps.iter().map(|s| &s.action).collect::<Vec<_>>()
        );
    }

    // (3) a deadline the plan meets (the one-truck plan is 12 long).
    let plan = rung("(within 100 (delivered))").expect("a plan inside the deadline");
    assert!(plan.makespan <= 100.0);

    // (4) a deadline nothing meets: the shadow is solvable, the validator
    // refuses the layout, and the rung returns nothing.
    assert!(rung("(within 3 (delivered))").is_none());

    // (5) soft constraints are the preference tiers', not this rung's.
    let soft = parse_domain(&domain(
        "(:constraints (forall (?t - truck) (preference p (sometime (has ?t)))))",
    ));
    if let Ok(soft) = soft {
        assert_eq!(
            tcompress::declines(&soft, &p),
            Some("soft trajectory constraints")
        );
    }
    std::env::remove_var("FF_TCOMPRESS_TRAJ");
}
