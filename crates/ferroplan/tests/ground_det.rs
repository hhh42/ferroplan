//! The grounder is a function (0.32 Lane G): one domain and one problem
//! ground to ONE task, fact for fact, every time.
//!
//! Until 0.32 they did not. The complementary `(NOT (p ...))` facts of the
//! negative-precondition compilation were numbered by walking a std
//! `HashSet`, whose order is a fresh random draw per set: one binary
//! grounded caldera 1 into three differently-numbered tasks in three runs
//! (`FF_GROUND_DEBUG`'s fingerprint is how it was seen). Every tie-break in
//! search that falls back on fact-id order inherited the draw, so two runs
//! of one cell were never guaranteed to be the same search.
//!
//! The fixture: twenty-four negated atoms. Each grounding builds its own
//! set, so before the fix two groundings in one process agreed on the
//! order of those facts with probability 1/24!.

use ferroplan::ground::{self, Outcome};
use ferroplan::parser::{parse_domain, parse_problem};

const DOMAIN: &str = "
(define (domain lamps)
  (:requirements :strips :typing :negative-preconditions)
  (:types lamp)
  (:predicates (lit ?l - lamp) (done))
  (:action light
    :parameters (?l - lamp)
    :precondition (not (lit ?l))
    :effect (lit ?l))
  (:action douse
    :parameters (?l - lamp)
    :precondition (lit ?l)
    :effect (not (lit ?l))))
";

fn problem() -> String {
    let lamps: Vec<String> = (0..24).map(|i| format!("l{i}")).collect();
    let goal: String = lamps.iter().map(|l| format!(" (lit {l})")).collect();
    format!(
        "(define (problem p) (:domain lamps) (:objects {} - lamp) (:init) (:goal (and{goal})))",
        lamps.join(" ")
    )
}

fn fact_names() -> Vec<String> {
    let d = parse_domain(DOMAIN).expect("domain parses");
    let p = parse_problem(&problem()).expect("problem parses");
    match ground::ground(&d, &p, 1) {
        Outcome::Task(t) => t.fact_names.to_vec(),
        _ => panic!("the lamps ground to a task"),
    }
}

#[test]
fn one_problem_grounds_to_one_task() {
    let first = fact_names();
    assert_eq!(
        first.iter().filter(|n| n.starts_with("(NOT (")).count(),
        24,
        "the fixture is its twenty-four complementary facts: {first:?}"
    );
    for round in 0..4 {
        assert_eq!(
            fact_names(),
            first,
            "grounding {round} numbered its facts differently from the first"
        );
    }
}

// A SECOND draw, found by the flat leaf's differential (0.32 Lane G): the
// metric fold mirrors every `(increase f X)` of a metric fluent onto
// total-cost, and walked its fluents as a hash map holds them -- an action
// that increases several got its mirrors in a different order each run
// (settlers-numeric 4: one binary, two fingerprints in six runs).
const METRIC_DOMAIN: &str = "
(define (domain tolls)
  (:requirements :strips :numeric-fluents)
  (:predicates (done))
  (:functions (fa) (fb) (fc) (fd) (fe) (ff) (fg) (fh))
  (:action pay
    :parameters ()
    :precondition (and)
    :effect (and (done)
      (increase (fa) 1) (increase (fb) 1) (increase (fc) 1) (increase (fd) 1)
      (increase (fe) 1) (increase (ff) 1) (increase (fg) 1) (increase (fh) 1))))
";
const METRIC_PROBLEM: &str = "
(define (problem p) (:domain tolls)
  (:init (= (fa) 0) (= (fb) 0) (= (fc) 0) (= (fd) 0) (= (fe) 0) (= (ff) 0) (= (fg) 0) (= (fh) 0))
  (:goal (done))
  (:metric minimize (+ (* 2 (fa)) (+ (* 3 (fb)) (+ (* 4 (fc)) (+ (* 5 (fd))
    (+ (* 6 (fe)) (+ (* 7 (ff)) (+ (* 8 (fg)) (* 9 (fh)))))))))))
";

fn folded_effect() -> String {
    let d = parse_domain(METRIC_DOMAIN).expect("domain parses");
    let p = parse_problem(METRIC_PROBLEM).expect("problem parses");
    let c = ferroplan::pddl3::compile(&d, &p);
    format!("{:?}", c.domain.actions[0].effect)
}

#[test]
fn the_metric_fold_mirrors_in_one_order() {
    let first = folded_effect();
    assert!(
        first.matches("total-cost").count() >= 8 || first.matches("TOTAL-COST").count() >= 8,
        "the fixture is its eight mirrors: {first}"
    );
    for round in 0..6 {
        assert_eq!(
            folded_effect(),
            first,
            "fold {round} ordered its mirrors differently from the first"
        );
    }
}
