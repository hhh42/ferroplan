//! The grounder's routes (0.32 Lane G).
//!
//! THE OVERFLOW ROUTE. The plain enumeration keeps every binding the static
//! literals admit and lets reachability throw most of them away -- caldera 3
//! kept 2.1M candidate ops (44 s, 8 GB) for a task of 8,497. The fixpoint
//! enumeration joins on what is reached and grounds that task in a second,
//! but numbers its facts and orders its ops its own way, so it cannot be
//! the default. The plain route therefore runs first under a candidate
//! meter (`FF_FIXPOINT_CANDIDATES`, 250,000): under it a task is grounded
//! exactly as before; over it, the fixpoint enumeration grounds it instead.
//! Pinned: (a) under the meter nothing moves, fact for fact and op for op;
//! (b) over it the task has the same ops and the same facts as the plain
//! route's, as sets.
//!
//! SEMI-NAIVE ROUNDS. A fixpoint round re-enumerated every action against
//! everything reached (openstacks 29: 0.8 s plain, 13.7 s by rounds). From
//! round two each action is now enumerated once per gating literal, that
//! literal against the NEW atoms only. Pinned: the op stream and the fact
//! table are the full rounds', in order -- including where a domain lists
//! an object twice (pathways: a domain constant the problem declares again)
//! and one binding is emitted once per copy.
//!
//! One test, children per scenario: the knobs are process-global env.

use ferroplan::ground::{self, Outcome};
use ferroplan::parser::{parse_domain, parse_problem};
use std::process::Command;

/// A walk out from the middle of a chain of forty rooms: twenty rounds, two
/// new atoms each, reached in an order that is not the rooms' own.
/// `meet` has two gating literals; `far` has a static-admitted binding for
/// every pair of rooms (1,600 candidates) of which the walk reaches few.
/// `r7` is a domain constant the problem declares again.
fn chain() -> (String, String) {
    let rooms: Vec<String> = (0..40).map(|i| format!("r{i}")).collect();
    let next: String = (0..39)
        .map(|i| format!(" (next r{i} r{}) (next r{} r{i})", i + 1, i + 1))
        .collect();
    let dom = "
(define (domain chain)
  (:requirements :strips :typing :negative-preconditions)
  (:types room)
  (:constants r7 - room)
  (:predicates (next ?a ?b - room) (at ?a - room) (met ?a ?b - room) (lamp ?a - room) (seen ?a ?b - room))
  (:action step
    :parameters (?a ?b - room)
    :precondition (and (at ?a) (next ?a ?b))
    :effect (at ?b))
  (:action meet
    :parameters (?a ?b - room)
    :precondition (and (at ?a) (at ?b) (next ?a ?b) (not (met ?a ?b)))
    :effect (met ?a ?b))
  (:action far
    :parameters (?a ?b - room)
    :precondition (and (lamp ?a) (lamp ?b))
    :effect (seen ?a ?b))
  (:action light
    :parameters (?a - room)
    :precondition (and (at ?a) (next ?a r7))
    :effect (lamp ?a)))
"
    .to_string();
    let prb = format!(
        "(define (problem p) (:domain chain) (:objects {} - room)
           (:init (at r20){next}) (:goal (and (at r39) (met r38 r39))))",
        rooms.join(" ")
    );
    (dom, prb)
}

fn child(scenario: &str, envs: &[(&str, &str)]) -> Vec<String> {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "the_routes_ground_one_task", "--nocapture"])
        .env("GROUND_ROUTE_CHILD", scenario);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "child {scenario} failed");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.starts_with("OP ") || l.starts_with("FACT "))
        .map(str::to_string)
        .collect()
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    // The table position is part of a FACT line; the set is the names.
    v.sort();
    v
}

#[test]
fn the_routes_ground_one_task() {
    if let Ok(scenario) = std::env::var("GROUND_ROUTE_CHILD") {
        let (dom, prb) = chain();
        let d = parse_domain(&dom).expect("domain parses");
        let p = parse_problem(&prb).expect("problem parses");
        let out = if scenario.starts_with("fixpoint") {
            ground::ground_fixpoint(&d, &p, 1)
        } else {
            ground::ground(&d, &p, 1)
        };
        let Outcome::Task(t) = out else {
            panic!("the chain grounds to a task")
        };
        for o in t.op_display.iter() {
            println!("OP {o}");
        }
        for f in t.fact_names.iter() {
            println!("FACT {f}");
        }
        return;
    }

    // (a) Under the meter the plain route is untouched: the route switched on grounds
    // the hatch's task, in order.
    let hatch = child("plain", &[("FF_NO_FIXPOINT_OVERFLOW", "1")]);
    let default = child("plain", &[("FF_FIXPOINT_OVERFLOW", "1")]);
    assert!(
        hatch.iter().any(|l| l.starts_with("OP STEP")) && hatch.len() > 100,
        "the fixture grounds: {} lines",
        hatch.len()
    );
    assert_eq!(default, hatch, "a task under the meter moved");

    // (b) Over it (the meter set to 50 candidates) the fixpoint enumeration
    // grounds the same ops and the same facts.
    let over = child(
        "plain",
        &[
            ("FF_FIXPOINT_OVERFLOW", "1"),
            ("FF_FIXPOINT_CANDIDATES", "50"),
        ],
    );
    assert_ne!(over, hatch, "the meter at 50 must re-route this task");
    assert_eq!(
        sorted(over),
        sorted(hatch),
        "the overflow route grounded a different task"
    );

    // Semi-naive rounds are the full rounds', op for op and fact for fact.
    let full = child("fixpoint", &[("FF_NO_SEMINAIVE", "1")]);
    let semi = child("fixpoint", &[]);
    assert!(
        full.len() > 100,
        "the fixpoint entry grounds: {}",
        full.len()
    );
    assert_eq!(semi, full, "semi-naive rounds changed the op stream");
}
