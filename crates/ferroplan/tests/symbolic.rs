//! The symbolic search (0.32 Lane V.2, docs/roadmap-0.32.md;
//! `symbolic.rs`, `bdd.rs`).
//!
//! The fixtures, before any board is read. (1) THE COST IS THE A*'s: on
//! the agent ring, a gripper with a costed and a free action, and a
//! switch puzzle with deletes that have no add beside them, the symbolic
//! search proves the cost optimal A* proves -- forward, backward and
//! from both ends, with the variables placed by the ordering pass and as
//! the variable layer lists them -- and its plan replays (the search refuses any plan
//! that does not, so a returned plan is a replayed one). (2) NO PLAN is
//! proven, not timed out. (3) OUT OF SCOPE is a refusal with its reason.
//! (4) THE NODE BUDGET is a stop with its reason, never a wrong answer.

use ferroplan::packed::PackedTask;
use ferroplan::symbolic::{self, Config, Direction};
use ferroplan::vars::Variables;

fn ground(dom: &str, prb: &str) -> (ferroplan::types::Domain, Option<usize>, PackedTask) {
    let d = ferroplan::parser::parse_domain(dom).unwrap();
    let p = ferroplan::parser::parse_problem(prb).unwrap();
    let t = ferroplan::ground::ground_task(&d, &p, 1).unwrap();
    let cf = ferroplan::costs::metric_fluent(&p).and_then(|f| t.fluent_id(&f));
    (d, cf, t)
}

fn cfg(direction: Direction, max_nodes: usize) -> Config {
    cfg_ordered(direction, max_nodes, true)
}

fn cfg_ordered(direction: Direction, max_nodes: usize, reorder: bool) -> Config {
    cfg_with(direction, max_nodes, reorder, Vec::new())
}

fn cfg_with(
    direction: Direction,
    max_nodes: usize,
    reorder: bool,
    mutex_groups: Vec<Vec<u32>>,
) -> Config {
    Config {
        mutex_groups,
        // merged on the arms that reorder, apart on the others
        merge: reorder,
        max_nodes,
        direction,
        relation_cap: 100_000,
        reorder,
        out_of_time: std::rc::Rc::new(|| false),
    }
}

/// The A*'s proven cost (`None`: proven unsolvable).
fn astar(task: &PackedTask, cf: Option<usize>) -> Option<f64> {
    let o = ferroplan::optimal::solve(task, cf, 5_000_000, None);
    assert!(o.proven, "the A* did not finish on a fixture");
    o.ops.map(|_| o.cost)
}

/// Every direction against the A*; the plan's cost re-added here.
fn agree(dom: &str, prb: &str) {
    let (d, cf, t) = ground(dom, prb);
    let vars = Variables::from_task(&d, &t);
    let costs = ferroplan::optimal::op_costs(&t, cf).unwrap();
    let want = astar(&t, cf);
    let arms = [
        (Direction::Forward, true),
        (Direction::Backward, true),
        (Direction::Both, true),
        (Direction::Forward, false),
        (Direction::Backward, false),
        (Direction::Both, false),
    ];
    // With the mutex groups on the odd arms, without on the even.
    let groups = ferroplan::invariants::synthesize(&d, &t);
    for (n, (d, reorder)) in arms.into_iter().enumerate() {
        let mx = if n % 2 == 1 {
            groups.clone()
        } else {
            Vec::new()
        };
        let dir = format!("{d:?}, reorder {reorder}, {} mutex group(s)", mx.len());
        let o = symbolic::solve(&t, &vars, cf, &costs, &cfg_with(d, 1 << 22, reorder, mx));
        assert!(o.stopped.is_none(), "{dir:?} stopped: {:?}", o.stopped);
        assert!(o.proven, "{dir:?} did not finish");
        match (want, &o.ops) {
            (None, None) => {}
            (Some(c), Some(ops)) => {
                assert!((o.cost - c).abs() < 1e-9, "{dir:?}: {} against {c}", o.cost);
                let sum: f64 = ops.iter().map(|&x| costs[x as usize]).sum();
                assert!((sum - c).abs() < 1e-9, "{dir:?}: the plan sums to {sum}");
                let mut s = t.initial();
                for &x in ops {
                    assert!(t.op_applicable(x as usize, &s));
                    s = t.apply(x as usize, &s);
                }
                assert!(t.goal_met(&s));
            }
            (w, g) => panic!("{dir:?}: A* says {w:?}, symbolic {:?}", g.is_some()),
        }
    }
}

fn ring(m: usize, k: usize) -> (String, String) {
    let dom = "(define (domain agentring)
      (:requirements :strips)
      (:predicates (at ?a ?c) (free ?c) (adj ?c1 ?c2))
      (:action move
        :parameters (?a ?from ?to)
        :precondition (and (at ?a ?from) (adj ?from ?to) (free ?to))
        :effect (and (not (at ?a ?from)) (at ?a ?to) (free ?from) (not (free ?to)))))"
        .to_string();
    let (mut objs, mut init, mut goal) = (String::new(), String::new(), String::new());
    for c in 0..m {
        objs.push_str(&format!(" c{c}"));
        let n = (c + 1) % m;
        init.push_str(&format!(" (adj c{c} c{n}) (adj c{n} c{c})"));
        if c >= k {
            init.push_str(&format!(" (free c{c})"));
        }
    }
    for a in 0..k {
        objs.push_str(&format!(" a{a}"));
        init.push_str(&format!(" (at a{a} c{a})"));
        goal.push_str(&format!(" (at a{a} c{})", (a + 1) % m));
    }
    let prb = format!(
        "(define (problem r) (:domain agentring) (:objects{objs}) (:init{init}) (:goal (and{goal})))"
    );
    (dom, prb)
}

/// A gripper with action costs: a move costs 3, a pick 1, a drop is free.
fn gripper(balls: usize) -> (String, String) {
    let dom = "(define (domain grip)
      (:requirements :strips :action-costs)
      (:predicates (room ?r) (ball ?b) (at-robby ?r) (at ?b ?r) (free) (carry ?b))
      (:functions (total-cost))
      (:action move :parameters (?from ?to)
        :precondition (and (room ?from) (room ?to) (at-robby ?from))
        :effect (and (at-robby ?to) (not (at-robby ?from)) (increase (total-cost) 3)))
      (:action pick :parameters (?b ?r)
        :precondition (and (ball ?b) (room ?r) (at ?b ?r) (at-robby ?r) (free))
        :effect (and (carry ?b) (not (at ?b ?r)) (not (free)) (increase (total-cost) 1)))
      (:action drop :parameters (?b ?r)
        :precondition (and (ball ?b) (room ?r) (carry ?b) (at-robby ?r))
        :effect (and (at ?b ?r) (free) (not (carry ?b)) (increase (total-cost) 0))))"
        .to_string();
    let (mut objs, mut init, mut goal) = (String::new(), String::new(), String::new());
    for b in 0..balls {
        objs.push_str(&format!(" b{b}"));
        init.push_str(&format!(" (ball b{b}) (at b{b} ra)"));
        goal.push_str(&format!(" (at b{b} rb)"));
    }
    let prb = format!(
        "(define (problem g) (:domain grip) (:objects ra rb{objs})
           (:init (room ra) (room rb) (at-robby ra) (free) (= (total-cost) 0){init})
           (:goal (and{goal})) (:metric minimize (total-cost)))"
    );
    (dom, prb)
}

/// Lamps that go off with no fact added beside the delete, and a goal
/// that wants some on and reaches them only through others.
fn lamps(n: usize) -> (String, String) {
    let dom = "(define (domain lamps)
      (:requirements :strips)
      (:predicates (on ?l) (next ?a ?b) (lamp ?l) (done ?l))
      (:action light :parameters (?a ?b)
        :precondition (and (next ?a ?b) (on ?a))
        :effect (and (on ?b) (not (on ?a))))
      (:action spark :parameters (?l)
        :precondition (lamp ?l)
        :effect (on ?l))
      (:action snuff :parameters (?l)
        :precondition (lamp ?l)
        :effect (not (on ?l)))
      (:action mark :parameters (?a ?b)
        :precondition (and (next ?a ?b) (on ?a) (on ?b))
        :effect (and (done ?b) (not (on ?a)))))"
        .to_string();
    let (mut objs, mut init, mut goal) = (String::new(), String::new(), String::new());
    for l in 0..n {
        objs.push_str(&format!(" l{l}"));
        init.push_str(&format!(" (lamp l{l})"));
        if l + 1 < n {
            init.push_str(&format!(" (next l{l} l{})", l + 1));
        }
        if l % 2 == 1 {
            goal.push_str(&format!(" (done l{l})"));
        }
    }
    let prb = format!(
        "(define (problem p) (:domain lamps) (:objects{objs}) (:init{init}) (:goal (and{goal})))"
    );
    (dom, prb)
}

#[test]
fn the_cost_is_the_astars_on_the_ring() {
    for (m, k) in [(5, 2), (6, 3), (7, 4)] {
        let (d, p) = ring(m, k);
        agree(&d, &p);
    }
}

#[test]
fn the_cost_is_the_astars_with_action_costs_and_a_free_action() {
    for balls in 1..=4 {
        let (d, p) = gripper(balls);
        agree(&d, &p);
    }
}

#[test]
fn the_cost_is_the_astars_where_a_delete_stands_alone() {
    for n in 2..=5 {
        let (d, p) = lamps(n);
        agree(&d, &p);
    }
}

#[test]
fn no_plan_is_proven() {
    // A full ring cannot rotate: no cell is free.
    let (d, p) = ring(4, 4);
    agree(&d, &p);
    let (d, cf, t) = ground(&d, &p);
    let vars = Variables::from_task(&d, &t);
    let costs = ferroplan::optimal::op_costs(&t, cf).unwrap();
    let o = symbolic::solve(&t, &vars, cf, &costs, &cfg(Direction::Both, 1 << 20));
    assert!(o.proven && o.ops.is_none() && o.stopped.is_none());
}

#[test]
fn a_conditional_effect_is_out_of_scope() {
    let dom = "(define (domain c)
      (:requirements :adl)
      (:predicates (a) (b) (g))
      (:action go :parameters ()
        :precondition (a)
        :effect (and (when (b) (g)) (b))))";
    let prb = "(define (problem p) (:domain c) (:init (a)) (:goal (g)))";
    let (d, cf, t) = ground(dom, prb);
    let vars = Variables::from_task(&d, &t);
    let costs = ferroplan::optimal::op_costs(&t, cf).unwrap();
    let o = symbolic::solve(&t, &vars, cf, &costs, &cfg(Direction::Both, 1 << 20));
    assert!(!o.proven && o.ops.is_none());
    let why = o.stopped.expect("a refusal");
    assert!(
        why.contains("out of scope") && why.contains("conditional"),
        "{why}"
    );
}

#[test]
fn the_node_budget_is_a_stop_with_its_reason() {
    let (d, p) = ring(9, 5);
    let (d, cf, t) = ground(&d, &p);
    let vars = Variables::from_task(&d, &t);
    let costs = ferroplan::optimal::op_costs(&t, cf).unwrap();
    let o = symbolic::solve(&t, &vars, cf, &costs, &cfg(Direction::Both, 200));
    assert!(!o.proven && o.ops.is_none(), "200 nodes proved a 9-ring");
    assert!(o.stopped.expect("a stop").contains("node budget"));
}
