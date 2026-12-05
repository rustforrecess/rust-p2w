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

/// The generated methods of enum class `c`.
fn enum_methods(c: &str, line: usize) -> Vec<Method> {
    let slf = || name("self", line);
    let init = Method {
        name: "__init__".into(),
        params: vec!["self".into(), "name".into(), "value".into()],
        defaults: Vec::new(),
        property: false,
        body: vec![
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
        ],
    };
    // __str__: "Light.RED"
    let to_str = Method {
        name: "__str__".into(),
        params: vec!["self".into()],
        defaults: Vec::new(),
        property: false,
        body: vec![st(
            StmtKind::Return(Some(add(text(&format!("{c}."), line), attr(slf(), "name")))),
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
                        add(text(&format!("<{c}."), line), attr(slf(), "name")),
                        text(": ", line),
                    ),
                    repr_value,
                ),
                text(">", line),
            ))),
            line,
        )],
    };
    vec![init, to_str, to_repr]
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

    // 2. Which classes are enums.
    let enums: BTreeSet<String> = program
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::ClassDef {
                name,
                base: Some(b),
                ..
            } if b == "Enum" => Some(name.clone()),
            _ => None,
        })
        .collect();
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
            methods,
            class_vars,
        } = &mut s.kind
            && base.as_deref() == Some("Enum")
        {
            lower_one(c, base, methods, class_vars, line, &mut after)?;
        }
        program.push(s);
        program.append(&mut after);
    }

    // 5. Uses: `for m in C`, `len(C)`.
    rewrite_for(program, &enums);
    each_expr(program, &mut |e| {
        if let ExprKind::Call(f, args) = &mut e.kind
            && f == "len"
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
        let mut ms = enum_methods(c, line);
        ms.append(methods);
        *methods = ms;
        *base = None;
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
