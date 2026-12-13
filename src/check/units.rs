//! Which module functions make a distance, an angle or a duration
//! (docs/UNITS.md, step 4), so the checker can say `d` is a distance.
//!
//! Derived from the modules themselves (`modules::MODULES`, the same text
//! the splicer uses), never listed by hand: a class is a unit if it is one
//! of the three in `units.py` or inherits from one (`AngleEnum`,
//! `robot.Tilt`); a function makes a unit if every `return <value>` in it
//! is a call to a unit class or a unit-making function, or a member of a
//! unit enum (`Tilt.FLIPPED`). Repeated until nothing changes, so
//! `robot.distance` (which returns `mm(...)`) is a distance because `mm`
//! is, because `_distance` returns `Distance(...)`.

use crate::ast::{Expr, ExprKind, Stmt, StmtKind};
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dim {
    Distance,
    Angle,
    Duration,
}

impl Dim {
    /// "a distance", for "`d` is a distance".
    pub(super) fn noun(self) -> &'static str {
        match self {
            Dim::Distance => "a distance",
            Dim::Angle => "an angle",
            Dim::Duration => "a duration",
        }
    }

    pub(super) fn plural(self) -> &'static str {
        match self {
            Dim::Distance => "distances",
            Dim::Angle => "angles",
            Dim::Duration => "durations",
        }
    }

    /// The unit to suggest when a value's own unit isn't known (an enum
    /// member): the one `units.py` stores it in.
    fn default_unit(self) -> &'static str {
        match self {
            Dim::Distance => "mm",
            Dim::Angle => "degrees",
            Dim::Duration => "ms",
        }
    }
}

/// The three classes in `units.py` every unit descends from.
const ROOTS: &[(&str, Dim)] = &[
    ("Distance", Dim::Distance),
    ("Angle", Dim::Angle),
    ("Duration", Dim::Duration),
];

/// A unit-making function or class: its dimension, and the unit to name in
/// a suggestion ("say which unit 12 is, like inches(12)").
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Made {
    pub(super) dim: Dim,
    pub(super) unit: String,
}

#[derive(Debug, Default)]
pub(super) struct UnitTable {
    /// (module, function) → what it returns.
    funcs: HashMap<(String, String), Made>,
    /// (module, class) → the dimension of its instances and enum members.
    classes: HashMap<(String, String), Dim>,
}

impl UnitTable {
    pub(super) fn func(&self, module: &str, name: &str) -> Option<&Made> {
        self.funcs.get(&(module.to_string(), name.to_string()))
    }

    /// A member of a unit enum, `Tilt.FLIPPED`: the class's dimension.
    pub(super) fn member(&self, module: &str, class: &str) -> Option<Made> {
        let dim = *self.classes.get(&(module.to_string(), class.to_string()))?;
        Some(Made {
            dim,
            unit: dim.default_unit().to_string(),
        })
    }
}

pub(super) fn table() -> &'static UnitTable {
    static T: OnceLock<UnitTable> = OnceLock::new();
    T.get_or_init(|| derive(crate::modules::MODULES))
}

fn parse(src: &str) -> Vec<Stmt> {
    crate::lexer::lex(src)
        .ok()
        .and_then(|t| crate::parser::parse(&t).ok())
        .unwrap_or_default()
}

fn returns<'a>(body: &'a [Stmt], out: &mut Vec<&'a Expr>) {
    for s in body {
        match &s.kind {
            StmtKind::Return(Some(e)) => out.push(e),
            _ => crate::lint::for_each_child_block(s, |b, _| returns(b, out)),
        }
    }
}

fn derive(modules: &[(&str, &str)]) -> UnitTable {
    let parsed: Vec<(&str, Vec<Stmt>)> = modules.iter().map(|(m, s)| (*m, parse(s))).collect();
    // By bare name across the modules: robot.py imports AngleEnum, degrees
    // and mm from units, and the names don't collide.
    let mut classes: HashMap<String, Dim> =
        ROOTS.iter().map(|(n, d)| (n.to_string(), *d)).collect();
    let mut funcs: HashMap<String, Made> = HashMap::new();
    loop {
        let mut changed = false;
        for (module, stmts) in &parsed {
            for s in stmts {
                match &s.kind {
                    StmtKind::ClassDef {
                        name, base, mixin, ..
                    } if !classes.contains_key(name) => {
                        let dim = [base, mixin]
                            .into_iter()
                            .flatten()
                            .find_map(|b| classes.get(b).copied());
                        if let Some(d) = dim {
                            classes.insert(name.clone(), d);
                            changed = true;
                        }
                    }
                    StmtKind::Def { name, body, .. } if !funcs.contains_key(name) => {
                        let mut rs = Vec::new();
                        returns(body, &mut rs);
                        let made: Vec<Option<Made>> = rs
                            .iter()
                            .map(|e| match &e.kind {
                                ExprKind::Call(f, _) => funcs.get(f).cloned().or_else(|| {
                                    classes.get(f).map(|d| Made {
                                        dim: *d,
                                        unit: d.default_unit().to_string(),
                                    })
                                }),
                                ExprKind::Attr(obj, _) => match &obj.kind {
                                    ExprKind::Name(c) => classes.get(c).map(|d| Made {
                                        dim: *d,
                                        unit: d.default_unit().to_string(),
                                    }),
                                    _ => None,
                                },
                                _ => None,
                            })
                            .collect();
                        let Some(Some(first)) = made.first().cloned() else {
                            continue;
                        };
                        if made
                            .iter()
                            .all(|m| m.as_ref().map(|m| m.dim) == Some(first.dim))
                        {
                            // A public units function is its own unit
                            // (`inches`); anything else shows its result in
                            // the unit it returns through (`robot.distance`
                            // returns `mm(...)`).
                            let unit = if *module == "units" && !name.starts_with('_') {
                                name.clone()
                            } else {
                                first.unit
                            };
                            funcs.insert(
                                name.clone(),
                                Made {
                                    dim: first.dim,
                                    unit,
                                },
                            );
                            changed = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        if !changed {
            break;
        }
    }
    let mut table = UnitTable::default();
    for (module, stmts) in &parsed {
        for s in stmts {
            match &s.kind {
                StmtKind::Def { name, .. } if !name.starts_with('_') => {
                    if let Some(m) = funcs.get(name) {
                        table
                            .funcs
                            .insert((module.to_string(), name.clone()), m.clone());
                    }
                }
                StmtKind::ClassDef { name, .. } => {
                    if let Some(d) = classes.get(name) {
                        table.classes.insert((module.to_string(), name.clone()), *d);
                    }
                }
                _ => {}
            }
        }
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_comes_from_units_py_and_robot_py() {
        let t = table();
        let f = |m: &str, n: &str| t.func(m, n).map(|x| (x.dim, x.unit.as_str()));
        for d in ["mm", "cm", "m", "inches", "feet"] {
            assert_eq!(f("units", d), Some((Dim::Distance, d)), "{d}");
        }
        for a in ["degrees", "radians"] {
            assert_eq!(f("units", a), Some((Dim::Angle, a)), "{a}");
        }
        for d in ["ms", "seconds", "minutes", "hours"] {
            assert_eq!(f("units", d), Some((Dim::Duration, d)), "{d}");
        }
        // Through another function: distance() returns mm(...).
        assert_eq!(f("robot", "distance"), Some((Dim::Distance, "mm")));
        assert_eq!(f("robot", "tilt"), Some((Dim::Angle, "degrees")));
        // Through an enum member: tilt_state() returns Tilt.FLIPPED.
        assert_eq!(f("robot", "tilt_state"), Some((Dim::Angle, "degrees")));
        // Not units: a Tag isn't a measurement; private helpers aren't listed.
        assert_eq!(f("robot", "tag_state"), None);
        assert_eq!(f("units", "_distance"), None);
        assert_eq!(t.member("robot", "Tilt").map(|m| m.dim), Some(Dim::Angle));
        assert_eq!(t.member("robot", "Tag"), None);
    }
}
