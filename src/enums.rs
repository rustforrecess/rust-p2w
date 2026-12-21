//! `class C(Enum)` lowered to an ordinary class before any backend runs, so
//! every surface (WASM, native, the Stepper) gets the same enum from one
//! implementation ("both targets or neither").
//!
//! ```python
//! from enum import Enum
//! class Light(Enum):
//!     RED = 1
//!     GREEN = 2
//! ```
//!
//! becomes a class with a generated `__init__(name, value)`, `__str__`
//! (`Light.RED`) and `__repr__` (`<Light.RED: 1>`); each member is a class
//! variable holding one member object, made once, so `==` (identity, the
//! default) is CPython's member comparison; and `_members` lists them in
//! declaration order. `for m in Light` and `len(Light)` read `_members`.
//!
//! `class E(T, Enum)` gives members that are `T`s too (the pattern
//! `IntEnum` packages): `E` becomes a subclass of `T` whose generated
//! `__init__` builds the `T` from the value (`super().__init__(value)`), so
//! `T`'s comparisons, arithmetic and `isinstance` apply to members, and
//! `__repr__` is `T`'s, as in CPython. An enum without members can be
//! extended (`class Tilt(AngleEnum)`), again as in CPython; one with members
//! can't. In an enum's body, `__str__ = Enum.__str__` and
//! `__hash__ = Enum.__hash__` say what these enums already do, so they are
//! accepted and dropped: a mixin enum written for CPython needs them.
//!
//! Refused, each with a message: looking a member up by value
//! (`Light(2)`), a user `__init__`, two members with the same value
//! (CPython makes the second a silent alias), members named `name` or
//! `value`, and any other name from `enum` (`IntEnum`, `auto`).

use crate::ast::{BinOp, Expr, ExprKind, Method, Stmt, StmtKind};
use crate::error::{CompileError, ErrorKind};
use std::collections::BTreeSet;

const MEMBERS: &str = "_members";

fn ex(kind: ExprKind, line: usize) -> Expr {
    Expr {
        kind,
        line,
        span: (0, 0),
        full_span: (0, 0),
    }
}

fn st(kind: StmtKind, line: usize) -> Stmt {
    Stmt {
        kind,
        line,
        span: (0, 0),
    }
}

fn name(n: &str, line: usize) -> Expr {
    ex(ExprKind::Name(n.to_string()), line)
}

fn attr(obj: Expr, a: &str) -> Expr {
    let line = obj.line;
    ex(ExprKind::Attr(Box::new(obj), a.to_string()), line)
}

fn add(a: Expr, b: Expr) -> Expr {
    let line = a.line;
    ex(ExprKind::Bin(BinOp::Add, Box::new(a), Box::new(b)), line)
}

fn text(s: &str, line: usize) -> Expr {
    ex(ExprKind::Str(s.to_string()), line)
}

fn refuse(line: usize, msg: String) -> CompileError {
    CompileError::at(line, msg).with_kind(ErrorKind::NotSupported)
}

/// How an enum class's generated `__init__` reaches its parent, if it has
/// one: a member-less enum it extends gets `(name, value)`, a mixin type
/// gets the value alone.
enum Parent {
    None,
    Enum,
    Mixin,
}

fn super_init(args: Vec<Expr>, line: usize) -> Stmt {
    st(
        StmtKind::Expr(ex(
            ExprKind::MethodCall(
                Box::new(ex(ExprKind::Call("super".into(), Vec::new()), line)),
                "__init__".into(),
                args,
            ),
            line,
        )),
        line,
    )
}

/// The generated methods of enum class `c`.
fn enum_methods(c: &str, parent: Parent, with_repr: bool, line: usize) -> Vec<Method> {
    let slf = || name("self", line);
    // CPython's __name__: `Tilt`, not the spliced `robot.Tilt`.
    let shown = crate::modules::display_name(c);
    let mut body = match parent {
        Parent::None => Vec::new(),
        Parent::Enum => vec![super_init(
            vec![name("name", line), name("value", line)],
            line,
        )],
        Parent::Mixin => vec![super_init(vec![name("value", line)], line)],
    };
    let init = Method {
        name: "__init__".into(),
        params: vec!["self".into(), "name".into(), "value".into()],
        defaults: Vec::new(),
        property: false,
        body: {
            body.extend([
                st(
                    StmtKind::SetAttr {
                        obj: slf(),
                        attr: "name".into(),
                        value: name("name", line),
                    },
                    line,
                ),
                st(
                    StmtKind::SetAttr {
                        obj: slf(),
                        attr: "value".into(),
                        value: name("value", line),
                    },
                    line,
                ),
            ]);
            body
        },
    };
    // __str__: "Light.RED"
    let to_str = Method {
        name: "__str__".into(),
        params: vec!["self".into()],
        defaults: Vec::new(),
        property: false,
        body: vec![st(
            StmtKind::Return(Some(add(
                text(&format!("{shown}."), line),
                attr(slf(), "name"),
            ))),
            line,
        )],
    };
    // __repr__: "<Light.RED: 1>"
    let repr_value = ex(
        ExprKind::Call("repr".into(), vec![attr(slf(), "value")]),
        line,
    );
    let to_repr = Method {
        name: "__repr__".into(),
        params: vec!["self".into()],
        defaults: Vec::new(),
        property: false,
        body: vec![st(
            StmtKind::Return(Some(add(
                add(
                    add(
                        add(text(&format!("<{shown}."), line), attr(slf(), "name")),
                        text(": ", line),
                    ),
                    repr_value,
                ),
                text(">", line),
            ))),
            line,
        )],
    };
    if with_repr {
        vec![init, to_str, to_repr]
    } else {
        vec![init, to_str]
    }
}

/// What the lowering knows about one enum class.
struct EnumInfo {
    has_members: bool,
    /// The data type members are, from this class or the enum it extends.
    mixin: Option<String>,
    /// The member-less enum this one extends.
    parent: Option<String>,
}

/// `__str__ = Enum.__str__`: a dunder a class body aliases to Enum's own.
fn enum_alias(m: &str, v: &Expr) -> bool {
    matches!(&v.kind, ExprKind::Attr(o, a)
        if a == m && matches!(&o.kind, ExprKind::Name(n) if n == "Enum"))
}

fn is_dunder(m: &str) -> bool {
    m.len() > 4 && m.starts_with("__") && m.ends_with("__")
}

/// Visit every expression in `stmts`, children before parents, descending
/// into nested blocks and method bodies.
fn each_expr(
    stmts: &mut [Stmt],
    f: &mut impl FnMut(&mut Expr) -> Result<(), CompileError>,
) -> Result<(), CompileError> {
    fn visit(
        e: &mut Expr,
        f: &mut impl FnMut(&mut Expr) -> Result<(), CompileError>,
        err: &mut Option<CompileError>,
    ) {
        crate::fnval::each_child_expr_mut(e, &mut |c| visit(c, f, err));
        if err.is_none()
            && let Err(x) = f(e)
        {
            *err = Some(x);
        }
    }
    let mut err = None;
    for s in stmts.iter_mut() {
        crate::hoist::stmt_exprs_mut(s, &mut |e| visit(e, f, &mut err));
        crate::hoist::child_blocks_mut(s, &mut |b| {
            if err.is_none()
                && let Err(x) = each_expr(b, f)
            {
                err = Some(x);
            }
        });
    }
    err.map_or(Ok(()), Err)
}

/// Rewrite `for m in C` (any depth) to iterate `C._members`.
fn rewrite_for(stmts: &mut [Stmt], enums: &BTreeSet<String>) {
    for s in stmts.iter_mut() {
        if let StmtKind::ForEach { iterable, .. } = &mut s.kind
            && let ExprKind::Name(n) = &iterable.kind
            && enums.contains(n)
        {
            let line = iterable.line;
            *iterable = attr(name(n, line), MEMBERS);
        }
        crate::hoist::child_blocks_mut(s, &mut |b| rewrite_for(b, enums));
    }
}

/// A literal member value, for the duplicate check.
fn literal_key(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Int(i) => Some(format!("int:{i}")),
        ExprKind::Str(s) => Some(format!("str:{s}")),
        ExprKind::Bool(b) => Some(format!("bool:{b}")),
        ExprKind::Float(x) => Some(format!("float:{x:?}")),
        _ => None,
    }
}

pub fn lower_enums(program: &mut Vec<Stmt>) -> Result<(), CompileError> {
    // 1. `from enum import Enum`: accept and remove; refuse other names.
    let mut imported = false;
    for s in program.iter_mut() {
        if let StmtKind::Import(names) = &mut s.kind {
            for n in names.iter() {
                if let Some(rest) = n.strip_prefix("enum:") {
                    if rest == "Enum" {
                        imported = true;
                    } else {
                        return Err(refuse(
                            s.line,
                            format!(
                                "from enum, only `Enum` is supported so far (not `{rest}`): \
                                 write `from enum import Enum` and give each member its own value"
                            ),
                        ));
                    }
                } else if n == "enum" {
                    return Err(refuse(
                        s.line,
                        "write `from enum import Enum`, then `class Name(Enum):`".into(),
                    ));
                }
            }
            names.retain(|n| !n.starts_with("enum:"));
        }
    }
    program.retain(|s| !matches!(&s.kind, StmtKind::Import(names) if names.is_empty()));

    // 2. Which classes are enums: `(Enum)`, `(T, Enum)`, or extending an
    //    enum defined earlier that has no members.
    let mut info: std::collections::BTreeMap<String, EnumInfo> = Default::default();
    for s in program.iter() {
        let StmtKind::ClassDef {
            name: c,
            base: Some(b),
            mixin,
            class_vars,
            ..
        } = &s.kind
        else {
            continue;
        };
        let has_members = class_vars.iter().any(|(m, _)| !is_dunder(m));
        if b == "Enum" {
            info.insert(
                c.clone(),
                EnumInfo {
                    has_members,
                    mixin: mixin.clone(),
                    parent: None,
                },
            );
        } else if let Some(p) = info.get(b) {
            if p.has_members {
                let (shown, from) = (
                    crate::modules::display_name(c),
                    crate::modules::display_name(b),
                );
                return Err(refuse(
                    s.line,
                    format!(
                        "`{shown}` can't extend `{from}`: an Enum that already has members can't \
                         be extended (Python refuses it too)"
                    ),
                ));
            }
            let mixin = p.mixin.clone();
            info.insert(
                c.clone(),
                EnumInfo {
                    has_members,
                    mixin,
                    parent: Some(b.clone()),
                },
            );
        }
    }
    let enums: BTreeSet<String> = info.keys().cloned().collect();
    if enums.is_empty() {
        return Ok(());
    }
    if !imported {
        let line = program
            .iter()
            .find(|s| matches!(&s.kind, StmtKind::ClassDef { base: Some(b), .. } if b == "Enum"))
            .map_or(1, |s| s.line);
        return Err(CompileError::at(
            line,
            "`Enum` needs `from enum import Enum` at the top of the program".to_string(),
        )
        .with_kind(ErrorKind::Name));
    }

    // 3. Refuse what isn't supported, before generating anything.
    each_expr(program, &mut |e| {
        if let ExprKind::Call(c, args) = &e.kind
            && enums.contains(c)
        {
            let shown = args
                .first()
                .map(|a| match &a.kind {
                    ExprKind::Int(i) => i.to_string(),
                    ExprKind::Str(s) => format!("{s:?}"),
                    _ => "...".into(),
                })
                .unwrap_or_default();
            return Err(refuse(
                e.line,
                format!(
                    "`{c}({shown})` looks a member up by its value, which isn't supported yet: \
                     name the member instead, like `{c}.SOME_MEMBER`"
                ),
            ));
        }
        Ok(())
    })?;

    // 4. Lower each enum class. Members are declared as class variables
    // (`None` at first, so the class's attribute set is fixed) and assigned
    // by module-level statements right after the class: a class variable's
    // initializer runs before the class object exists on some surfaces, so
    // it cannot construct an instance of its own class.
    let old = std::mem::take(program);
    for mut s in old {
        let line = s.line;
        let mut after: Vec<Stmt> = Vec::new();
        if let StmtKind::ClassDef {
            name: c,
            base,
            mixin,
            methods,
            class_vars,
        } = &mut s.kind
            && let Some(e) = info.get(c.as_str())
        {
            lower_one(c, e, base, methods, class_vars, line, &mut after)?;
            *mixin = None;
        }
        program.push(s);
        program.append(&mut after);
    }

    // 5. Uses: `for m in C`, `[... for m in C]`, `len(C)`, `list(C)` (and
    //    `tuple`, `set`, `sorted`).
    rewrite_for(program, &enums);
    each_expr(program, &mut |e| {
        if let ExprKind::ListComp { clauses, .. }
        | ExprKind::SetComp { clauses, .. }
        | ExprKind::DictComp { clauses, .. } = &mut e.kind
        {
            for cl in clauses.iter_mut() {
                if let crate::ast::CompClause::For { iter, .. } = cl
                    && let ExprKind::Name(n) = &iter.kind
                    && enums.contains(n)
                {
                    let line = iter.line;
                    *iter = attr(name(n, line), MEMBERS);
                }
            }
        }
        if let ExprKind::Call(f, args) = &mut e.kind
            && matches!(
                f.as_str(),
                "len" | "list" | "tuple" | "set" | "frozenset" | "sorted"
            )
            && args.len() == 1
            && let ExprKind::Name(n) = &args[0].kind
            && enums.contains(n)
        {
            let line = args[0].line;
            args[0] = attr(name(n, line), MEMBERS);
        }
        Ok(())
    })?;
    Ok(())
}

/// Lower one enum class in place; the member assignments go to `after`.
fn lower_one(
    c: &str,
    e: &EnumInfo,
    base: &mut Option<String>,
    methods: &mut Vec<Method>,
    class_vars: &mut Vec<(String, Expr)>,
    line: usize,
    after: &mut Vec<Stmt>,
) -> Result<(), CompileError> {
    {
        if let Some(m) = methods.iter().find(|m| m.name == "__init__") {
            let _ = m;
            return Err(refuse(
                line,
                format!(
                    "`{c}` is an Enum, so its members are made from their values: remove `__init__`"
                ),
            ));
        }
        // `__str__ = Enum.__str__` / `__hash__ = Enum.__hash__`: already so.
        if let Some((m, v)) = class_vars.iter().find(|(m, v)| {
            is_dunder(m) && !(matches!(m.as_str(), "__str__" | "__hash__") && enum_alias(m, v))
        }) {
            return Err(refuse(
                v.line,
                format!(
                    "in an Enum, `{m}` here isn't supported: only `__str__ = Enum.__str__` and \
                     `__hash__ = Enum.__hash__`, which say what p2w's enums already do"
                ),
            ));
        }
        class_vars.retain(|(m, _)| !is_dunder(m));
        let mut seen: Vec<(String, String)> = Vec::new();
        for (m, v) in class_vars.iter() {
            if m == "name" || m == "value" || m == MEMBERS {
                return Err(refuse(
                    v.line,
                    format!(
                        "`{c}.{m}`: `{m}` is what every member uses for its own {m}; pick another member name"
                    ),
                ));
            }
            if let Some(k) = literal_key(v) {
                if let Some((first, _)) = seen.iter().find(|(_, key)| *key == k) {
                    return Err(refuse(
                        v.line,
                        format!(
                            "`{c}.{m}` has the same value as `{c}.{first}`; in Python that makes `{m}` \
                             another name for `{first}`, not a new member. Give each member its own value"
                        ),
                    ));
                }
                seen.push((m.clone(), k));
            }
        }
        let members: Vec<(String, Expr)> = std::mem::take(class_vars);
        let mut vars: Vec<(String, Expr)> = members
            .iter()
            .map(|(m, v)| (m.clone(), ex(ExprKind::NoneLit, v.line)))
            .collect();
        vars.push((MEMBERS.into(), ex(ExprKind::NoneLit, line)));
        *class_vars = vars;
        for (m, v) in &members {
            after.push(st(
                StmtKind::SetAttr {
                    obj: name(c, v.line),
                    attr: m.clone(),
                    value: ex(
                        ExprKind::Call(c.to_string(), vec![text(m, v.line), v.clone()]),
                        v.line,
                    ),
                },
                v.line,
            ));
        }
        after.push(st(
            StmtKind::SetAttr {
                obj: name(c, line),
                attr: MEMBERS.into(),
                value: ex(
                    ExprKind::List(
                        members
                            .iter()
                            .map(|(m, v)| attr(name(c, v.line), m))
                            .collect(),
                    ),
                    line,
                ),
            },
            line,
        ));
        let parent = if e.parent.is_some() {
            Parent::Enum
        } else if e.mixin.is_some() {
            Parent::Mixin
        } else {
            Parent::None
        };
        let mut ms = enum_methods(c, parent, e.mixin.is_none(), line);
        ms.append(methods);
        *methods = ms;
        *base = e.parent.clone().or_else(|| e.mixin.clone());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn refuses_lookup_by_value() {
        let err = crate::compile_to_wat("from enum import Enum\nclass Light(Enum):\n    RED = 1\n    GREEN = 2\nprint(Light(2))\n").unwrap_err().to_string();
        assert!(err.contains("looks a member up by its value"), "{err}");
    }

    #[test]
    fn refuses_a_user_init() {
        let err = crate::compile_to_wat("from enum import Enum\nclass Light(Enum):\n    RED = 1\n    def __init__(self):\n        self.x = 0\n").unwrap_err().to_string();
        assert!(err.contains("remove `__init__`"), "{err}");
    }

    #[test]
    fn refuses_duplicate_values() {
        let err = crate::compile_to_wat(
            "from enum import Enum\nclass Light(Enum):\n    RED = 1\n    STOP = 1\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("another name for `RED`"), "{err}");
    }

    #[test]
    fn refuses_a_member_named_value() {
        let err = crate::compile_to_wat("from enum import Enum\nclass K(Enum):\n    value = 1\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("pick another member name"), "{err}");
    }

    #[test]
    fn a_mixin_enum_is_a_subclass_of_its_type() {
        // Compiles on every backend; the probe in tests/common checks output.
        let src = "from enum import Enum\nclass T:\n    def __init__(self, v, u=\"x\"):\n        self.v = v\n\
                   class E(T, Enum):\n    __str__ = Enum.__str__\n    __hash__ = Enum.__hash__\n\
                   class F(E):\n    A = 1\n    B = 2\nprint(F.B, F.B.v, isinstance(F.A, T), len(F))\n";
        crate::compile_to_wat(src).expect("wasm");
        crate::compile_to_llvm_ir(src).expect("native");
    }

    #[test]
    fn refuses_extending_an_enum_with_members() {
        let err = crate::compile_to_wat(
            "from enum import Enum\nclass Light(Enum):\n    RED = 1\nclass More(Light):\n    BLUE = 3\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("`More` can't extend `Light`"), "{err}");
    }

    #[test]
    fn refuses_other_dunders_in_an_enum() {
        let err = crate::compile_to_wat(
            "from enum import Enum\nclass Light(Enum):\n    __repr__ = Enum.__repr__\n    RED = 1\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("`__repr__` here isn't supported"), "{err}");
    }

    #[test]
    fn two_bases_only_when_the_second_is_enum() {
        let err = crate::compile_to_wat(
            "class A:\n    pass\nclass B:\n    pass\nclass C(A, B):\n    pass\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("one base class only"), "{err}");
    }

    #[test]
    fn a_comprehension_iterates_the_members() {
        let src = "from enum import Enum\nclass Light(Enum):\n    RED = 1\n    GREEN = 2\n\
                   print([str(m) for m in Light], {m.name for m in Light}, {m.name: m.value for m in Light})\n";
        crate::compile_to_wat(src).expect("wasm");
        crate::compile_to_llvm_ir(src).expect("native");
    }

    #[test]
    fn refuses_auto() {
        let err = crate::compile_to_wat("from enum import Enum, auto\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("only `Enum` is supported"), "{err}");
    }

    #[test]
    fn needs_the_import() {
        let err = crate::compile_to_wat("class Light(Enum):\n    RED = 1\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("from enum import Enum"), "{err}");
    }

    #[test]
    fn an_enum_compiles_on_both_backends() {
        let src = "from enum import Enum\nclass Light(Enum):\n    RED = 1\n    GREEN = 2\nfor l in Light:\n    print(l)\nprint(len(Light))\n";
        crate::compile_to_wat(src).expect("wasm");
        crate::compile_to_llvm_ir(src).expect("native");
    }
}
