//! A picture of a theorem's A and B (docs/VERIFY.md, "Pictures").
//!
//! Two of the theorem's parts, A and B, drawn as the whole-number points
//! where each holds: two hypotheses, or a hypothesis and the goal, or the
//! two sides of a goal `P ∧ Q`. A ∧ B is where they overlap. The first two
//! variables are the axes; any others are fixed at values the student
//! chooses. The same four regions (A only, both, B only, neither) are what a
//! Venn diagram shows; here each is a set of squares that can be counted.
//!
//! Every square is decided by evaluating the parts at that point, the same
//! evaluator `#eval` uses, so the picture is exact on the squares it shows.
//! It shows a window, not the whole plane: the description says which.

use super::{Checker, E, Entry, Ty, subst, text};
use std::collections::BTreeMap;

/// One of the two parts drawn: where it came from, and what it says.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    /// `h1`, `the goal`, `the left of ∧`, `the right of ∧`.
    pub name: String,
    pub text: String,
}

/// One whole-number point of the window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cell {
    pub x: i128,
    pub y: i128,
    pub in_a: bool,
    pub in_b: bool,
    /// In both A and B, and the goal is false here: a counterexample. Only
    /// when A and B are two hypotheses.
    pub goal_fails: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    AOnly,
    Both,
    BOnly,
    Neither,
}

impl Region {
    pub const ALL: [Region; 4] = [Region::AOnly, Region::Both, Region::BOnly, Region::Neither];

    pub fn label(self) -> &'static str {
        match self {
            Region::AOnly => "A only",
            Region::Both => "A and B",
            Region::BOnly => "B only",
            Region::Neither => "neither",
        }
    }
}

impl Cell {
    pub fn region(&self) -> Region {
        match (self.in_a, self.in_b) {
            (true, true) => Region::Both,
            (true, false) => Region::AOnly,
            (false, true) => Region::BOnly,
            (false, false) => Region::Neither,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    pub theorem: String,
    /// The axes: `x` across, `y` up.
    pub x: String,
    pub y: String,
    /// Both axes run from `from` to `to`.
    pub from: i128,
    pub to: i128,
    /// The other variables and the values they are fixed at.
    pub fixed: Vec<(String, i128)>,
    pub a: Part,
    pub b: Part,
    /// True when B is the goal, so A only is where the goal fails.
    pub b_is_goal: bool,
    /// Top row first (y = to), left to right (x = from..=to).
    pub cells: Vec<Cell>,
}

/// Widest window drawn; a theorem whose numbers need more gets no picture.
const MAX_SPAN: i128 = 24;
/// Room left around the numbers in the theorem.
const MARGIN: i128 = 3;

impl Picture {
    pub fn count(&self, r: Region) -> usize {
        self.cells.iter().filter(|c| c.region() == r).count()
    }

    pub fn fails(&self) -> usize {
        self.cells.iter().filter(|c| c.goal_fails).count()
    }

    /// The grid as text, top row first: `A`, `B`, `#` for both, `.` for
    /// neither, `x` where the goal fails.
    pub fn grid(&self) -> String {
        let width = (self.to - self.from + 1) as usize;
        let mut out = String::new();
        for (i, c) in self.cells.iter().enumerate() {
            out.push(if c.goal_fails {
                'x'
            } else {
                match c.region() {
                    Region::AOnly => 'A',
                    Region::BOnly => 'B',
                    Region::Both => '#',
                    Region::Neither => '.',
                }
            });
            if (i + 1) % width == 0 {
                out.push('\n');
            }
        }
        out
    }

    /// The picture in words: what a screen reader says, and what a test
    /// checks.
    pub fn describe(&self) -> String {
        let mut s = format!(
            "A is {}: {}. B is {}: {}. Each square is one point: {} across and {} up, from {} to {}",
            self.a.name, self.a.text, self.b.name, self.b.text, self.x, self.y, self.from, self.to
        );
        if !self.fixed.is_empty() {
            let f: Vec<String> = self
                .fixed
                .iter()
                .map(|(n, v)| format!("{n} = {v}"))
                .collect();
            s.push_str(&format!(", with {}", f.join(", ")));
        }
        s.push_str(". ");
        let counts: Vec<String> = Region::ALL
            .iter()
            .map(|r| format!("{}: {}", r.label(), self.count(*r)))
            .collect();
        s.push_str(&counts.join(", "));
        s.push('.');
        if self.count(Region::Both) == 0 {
            s.push_str(" No square is in both A and B.");
        }
        if self.b_is_goal && self.count(Region::AOnly) > 0 {
            s.push_str(&format!(
                " A only is where {} holds and the goal doesn't: each of those squares is a counterexample.",
                self.a.name
            ));
        }
        let fails = self.fails();
        if fails > 0 {
            s.push_str(&format!(
                " ✗ marks {fails} square{} in both where the goal is false.",
                if fails == 1 { "" } else { "s" }
            ));
        }
        s
    }
}

fn vars(e: &E, out: &mut Vec<String>) {
    match e {
        E::Var(n) => {
            if !out.contains(n) {
                out.push(n.clone());
            }
        }
        E::Num(_) | E::True | E::False => {}
        E::App(_, args) => args.iter().for_each(|a| vars(a, out)),
        E::Neg(x) | E::Not(x) => vars(x, out),
        E::Arith(_, x, y)
        | E::Cmp(_, x, y)
        | E::And(x, y)
        | E::Or(x, y)
        | E::Imp(x, y)
        | E::Iff(x, y) => {
            vars(x, out);
            vars(y, out);
        }
        E::Forall(_, body) => vars(body, out),
        E::Ite(c, x, y) => {
            vars(c, out);
            vars(x, out);
            vars(y, out);
        }
    }
}

fn numbers(e: &E, out: &mut Vec<i128>) {
    match e {
        E::Num(n) => out.push(*n),
        E::Var(_) | E::True | E::False => {}
        E::App(_, args) => args.iter().for_each(|a| numbers(a, out)),
        E::Neg(x) => {
            let mut inner = Vec::new();
            numbers(x, &mut inner);
            out.extend(inner.into_iter().map(|n| -n));
        }
        E::Not(x) | E::Forall(_, x) => numbers(x, out),
        E::Arith(_, x, y)
        | E::Cmp(_, x, y)
        | E::And(x, y)
        | E::Or(x, y)
        | E::Imp(x, y)
        | E::Iff(x, y) => {
            numbers(x, out);
            numbers(y, out);
        }
        E::Ite(c, x, y) => {
            numbers(c, out);
            numbers(x, out);
            numbers(y, out);
        }
    }
}

impl Checker {
    /// The picture of a theorem, if it has one: A and B over at least two
    /// whole-number variables, at most two hypotheses, and every square
    /// computable.
    pub(super) fn picture(&self, name: &str, ctx: &[Entry], target: &E) -> Option<Picture> {
        let mut goal = target.clone();
        while let E::Forall(_, body) = goal {
            goal = *body;
        }
        let hyps: Vec<(String, E)> = ctx
            .iter()
            .filter_map(|e| match (&e.name, &e.ty) {
                (Some(n), Ty::Prop(p)) => Some((n.clone(), p.clone())),
                _ => None,
            })
            .collect();
        let part = |n: &str, p: &E| Part {
            name: n.to_string(),
            text: text(p),
        };
        let (a, b, b_is_goal, two_hyps) = match hyps.as_slice() {
            [] => match &goal {
                E::And(p, q) => (
                    ((**p).clone(), part("the left of ∧", p)),
                    ((**q).clone(), part("the right of ∧", q)),
                    false,
                    false,
                ),
                _ => return None,
            },
            [(n, h)] => (
                (h.clone(), part(n, h)),
                (goal.clone(), part("the goal", &goal)),
                true,
                false,
            ),
            [(n1, h1), (n2, h2)] => (
                (h1.clone(), part(n1, h1)),
                (h2.clone(), part(n2, h2)),
                false,
                true,
            ),
            _ => return None,
        };
        // Axes: the first two variables A and B use, in the order the
        // theorem names them; every other variable is fixed.
        let mut order: Vec<String> = ctx
            .iter()
            .filter(|e| e.ty == Ty::Int)
            .filter_map(|e| e.name.clone())
            .collect();
        let mut all = Vec::new();
        vars(target, &mut all);
        for (_, h) in &hyps {
            vars(h, &mut all);
        }
        for v in all {
            if !order.contains(&v) {
                order.push(v);
            }
        }
        let mut used = Vec::new();
        vars(&a.0, &mut used);
        vars(&b.0, &mut used);
        let axes: Vec<&String> = order.iter().filter(|v| used.contains(v)).take(2).collect();
        let [x, y] = axes.as_slice() else {
            return None;
        };
        let (x, y) = ((*x).clone(), (*y).clone());
        let fixed: Vec<(String, i128)> = order
            .iter()
            .filter(|v| **v != x && **v != y)
            .map(|v| {
                let key = format!("{name}.{v}");
                (v.clone(), self.fixed.get(&key).copied().unwrap_or(0))
            })
            .collect();
        let mut nums = vec![0];
        numbers(&a.0, &mut nums);
        numbers(&b.0, &mut nums);
        nums.extend(fixed.iter().map(|(_, v)| *v));
        let from = nums.iter().min()? - MARGIN;
        let to = nums.iter().max()? + MARGIN;
        if to - from > MAX_SPAN {
            return None;
        }
        let mut cells = Vec::new();
        for yv in (from..=to).rev() {
            for xv in from..=to {
                let mut map: BTreeMap<String, E> =
                    fixed.iter().map(|(n, v)| (n.clone(), E::Num(*v))).collect();
                map.insert(x.clone(), E::Num(xv));
                map.insert(y.clone(), E::Num(yv));
                let in_a = self.truth(&subst(&a.0, &map), 0).ok()?;
                let in_b = self.truth(&subst(&b.0, &map), 0).ok()?;
                let goal_fails =
                    two_hyps && in_a && in_b && !self.truth(&subst(&goal, &map), 0).ok()?;
                cells.push(Cell {
                    x: xv,
                    y: yv,
                    in_a,
                    in_b,
                    goal_fails,
                });
            }
        }
        Some(Picture {
            theorem: name.to_string(),
            x,
            y,
            from,
            to,
            fixed,
            a: a.1,
            b: b.1,
            b_is_goal,
            cells,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{check, check_theorems_at};
    use super::Region;
    use std::collections::BTreeMap;

    const CLAMP: &str = "def clamp (x lo hi : Int) : Int :=\n  if x < lo then\n    lo\n  else if x > hi then\n    hi\n  else\n    x\n";

    #[test]
    fn two_hypotheses_that_cannot_both_hold_do_not_overlap() {
        let c = check(
            "theorem t (lo hi : Int) (h1 : lo ≤ hi) (h2 : hi < lo) : lo = 42 := by\n  omega\n",
        );
        let p = &c.pictures[0];
        assert_eq!(
            (p.x.as_str(), p.y.as_str(), p.from, p.to),
            ("lo", "hi", -3, 3)
        );
        assert_eq!(p.count(Region::Both), 0);
        assert_eq!(p.count(Region::AOnly) + p.count(Region::BOnly), 49);
        assert!(
            p.describe().contains("No square is in both A and B."),
            "{}",
            p.describe()
        );
        // Bottom row (hi = -3): only lo = -3 has lo ≤ hi.
        assert!(p.grid().ends_with("ABBBBBB\n"), "{}", p.grid());
    }

    #[test]
    fn the_goal_fails_inside_the_overlap() {
        // a ≥ 0 and b ≥ 0 don't give a + b ≥ 1: the origin is a counterexample.
        let c =
            check("theorem t (a b : Int) (h1 : a ≥ 0) (h2 : b ≥ 0) : a + b ≥ 1 := by\n  omega\n");
        let p = &c.pictures[0];
        assert_eq!(p.fails(), 1);
        let bad: Vec<(i128, i128)> = p
            .cells
            .iter()
            .filter(|c| c.goal_fails)
            .map(|c| (c.x, c.y))
            .collect();
        assert_eq!(bad, [(0, 0)]);
        assert!(
            p.describe().contains("✗ marks 1 square in both"),
            "{}",
            p.describe()
        );
    }

    #[test]
    fn other_variables_are_fixed_and_can_be_moved() {
        let thm = "theorem keeps (x lo hi : Int) (h1 : lo ≤ x) (h2 : x ≤ hi) :\n    clamp x lo hi = x := by\n  unfold clamp\n  omega\n";
        let c = check_theorems_at(CLAMP, thm, &BTreeMap::new());
        let p = &c.pictures[0];
        assert_eq!(p.fixed, [("hi".to_string(), 0)]);
        let both_at_0 = p.count(Region::Both);
        let fixed = BTreeMap::from([("keeps.hi".to_string(), 2)]);
        let c = check_theorems_at(CLAMP, thm, &fixed);
        let p = &c.pictures[0];
        assert_eq!(p.fixed, [("hi".to_string(), 2)]);
        // The window grows to include 2, and B (x ≤ hi) moves right.
        assert_eq!((p.from, p.to), (-3, 5));
        assert!(p.count(Region::Both) > both_at_0);
        assert!(c.ok(), "{:?}", c.errors);
    }

    #[test]
    fn a_hypothesis_and_the_goal_name_the_counterexamples() {
        let thm = "theorem no_h (x lo hi : Int) (h : x ≥ 0) : clamp x lo hi = x := by\n  unfold clamp\n  omega\n";
        let c = check_theorems_at(CLAMP, thm, &BTreeMap::new());
        let p = &c.pictures[0];
        assert!(p.b_is_goal);
        assert!(p.count(Region::AOnly) > 0);
        assert!(
            p.describe()
                .contains("A only is where h holds and the goal doesn't"),
            "{}",
            p.describe()
        );
    }

    #[test]
    fn no_picture_without_two_variables() {
        assert!(
            check("theorem t (a : Int) (h : a > 0) : a ≥ 1 := by\n  omega\n")
                .pictures
                .is_empty()
        );
        assert!(
            check("theorem t : 2 + 2 = 4 := by\n  rfl\n")
                .pictures
                .is_empty()
        );
    }
}
