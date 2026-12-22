//! Step-through debugger engine — a resumable AST interpreter.
//!
//! This is the browser `InterpreterAdapter` from `DEBUGGER_ARCHITECTURE.md`: a
//! tree-walking interpreter that can **pause between statements** so the IDE can
//! single-step, run to breakpoints, inspect variables, and evaluate watch
//! expressions. The fast WASM-GC backend stays the "Run" path; this is the
//! "Debug" path.
//!
//! Because the IDE runs this compiled to WASM (single-threaded, no blocking),
//! the interpreter can't suspend a native call stack. Instead it keeps its own
//! explicit **control stack** (`Cont`) and a one-statement-ahead `pending` slot,
//! so each `step()` returns to the caller cleanly with all state preserved.
//!
//! Scope (MVP): the common teaching subset — assignment (incl. augmented, which
//! the parser desugars), `print`, `if`/`elif`/`else`, `while`, counted `for`,
//! for-each over lists/strings/dicts, `break`/`continue`, subscript get/set, list
//! `append`/`pop`, and the usual expressions (arithmetic with Python semantics,
//! comparisons, `and`/`or`/`not`, membership, lists, dicts, a few builtins).
//! Anything outside the subset (user functions, classes, ...) stops with a
//! friendly "not in the step debugger yet — use Run" message rather than
//! misbehaving. Semantics mirror the compiler/CPython; the same differential
//! corpus can later guard them.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::ast::{BinOp, Expr, ExprKind, Stmt, StmtKind, UnOp};
use crate::error::CompileError;

/// A set's items, and whether it is a frozenset: the same thing to read,
/// with nothing that changes it.
#[derive(Debug)]
pub struct SetCell {
    items: std::cell::RefCell<Vec<Value>>,
    frozen: bool,
}

impl std::ops::Deref for SetCell {
    type Target = std::cell::RefCell<Vec<Value>>;
    fn deref(&self) -> &Self::Target {
        &self.items
    }
}

/// A runtime value in the debugger's own little interpreter. Distinct from the
/// compiler's WASM representation — this one only needs to be inspectable and to
/// print like Python.
#[derive(Debug, Clone)]
pub enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    /// `Rc`-shared and `RefCell`-mutable, like `Object` below — Python lists
    /// are a reference type: binding one to a new name, or passing one as a
    /// function argument, must let both names see the same mutations. A
    /// site that means an actual copy (slicing, `list(x)`, `.copy()`,
    /// concatenation) builds a *fresh* `Rc` instead of cloning this one.
    List(Rc<std::cell::RefCell<Vec<Value>>>),
    /// An immutable tuple `(a, b)`. A distinct type from `List`: it has no item
    /// assignment and isn't equal to a list with the same elements. Tuples
    /// are immutable in Python, so (unlike `List`) a plain owned `Vec` is
    /// correct here — nothing can mutate it to make aliasing observable.
    Tuple(Vec<Value>),
    /// Insertion-ordered unique elements (matches the compiled backends; sets are
    /// conceptually unordered, so equality below ignores order). `Rc`-shared
    /// for the same reference-type reason as `List`. A frozenset is one of
    /// these with its cell marked frozen.
    Set(Rc<SetCell>),
    /// Insertion-ordered key/value pairs, like Python dicts. `Rc`-shared for
    /// the same reference-type reason as `List`.
    Dict(Rc<std::cell::RefCell<Vec<(Value, Value)>>>),
    /// A class instance. `Rc`-shared so aliases see each other's attribute
    /// writes (true reference semantics, like the compiled backends).
    Object(Rc<VmObj>),
    /// An open file: an index into `Vm::open_files`, not the file's state
    /// itself — mutation (reading advances a cursor) happens on that side
    /// table, the same reason `Value::Object` is `Rc`-shared, just simpler
    /// since nothing else can alias a given open handle.
    File(usize),
    /// An iterator, `iter(x)`: the items it will give, and how many it has
    /// given. Shared, so a loop and `next()` see the same position.
    Iter(Rc<std::cell::RefCell<VmIter>>),
    None,
}

/// An iterator's state. The items are taken when it is made (the step
/// debugger's for-each walks a snapshot too); `name` is CPython's type name.
#[derive(Debug)]
pub struct VmIter {
    items: Vec<Value>,
    pos: usize,
    name: &'static str,
}

impl VmIter {
    /// A fresh iterator over `items`, as a value.
    fn value(items: Vec<Value>, name: &'static str) -> Value {
        Value::Iter(Rc::new(std::cell::RefCell::new(VmIter {
            items,
            pos: 0,
            name,
        })))
    }

    /// The next item, if any, moving past it.
    fn next(&mut self) -> Option<Value> {
        let v = self.items.get(self.pos).cloned();
        if v.is_some() {
            self.pos += 1;
        }
        v
    }

    /// Everything not yet given, leaving it used up.
    fn rest(&mut self) -> Vec<Value> {
        let out = self.items[self.pos..].to_vec();
        self.pos = self.items.len();
        out
    }
}

/// One open file's state. Lines keep their trailing `\n` (matching real
/// Python's `readline()`/file iteration), except possibly the last one, the
/// same way a real text file may or may not end in a newline.
struct VmFile {
    name: String,
    lines: Vec<String>,
    cursor: usize,
    closed: bool,
    mode: FileMode,
    /// Accumulated `.write()` calls, in write mode — read back via
    /// `Vm::file_writes` after the run. The debugger has no real filesystem
    /// to commit this to; whatever embeds it (the IDE, a test) decides where
    /// it actually lands.
    writes: String,
}

#[derive(Clone, Copy, PartialEq)]
enum FileMode {
    Read,
    Write,
}

impl VmFile {
    fn new(name: String, content: &str, mode: FileMode) -> Self {
        let mut lines: Vec<String> = Vec::new();
        let mut rest = content;
        while let Some(i) = rest.find('\n') {
            lines.push(rest[..=i].to_string());
            rest = &rest[i + 1..];
        }
        if !rest.is_empty() {
            lines.push(rest.to_string());
        }
        VmFile {
            name,
            lines,
            cursor: 0,
            closed: false,
            mode,
            writes: String::new(),
        }
    }
}

/// A class instance's storage. Equality is IDENTITY (same allocation) — the
/// debugger dispatches `__eq__` at explicit `==`/`!=` sites, but `in` and
/// dict-key lookups fall back to identity for instances (a documented
/// debugger-only narrowing; the compiled backends dispatch there too).
#[derive(Debug)]
pub struct VmObj {
    pub class: String,
    pub attrs: std::cell::RefCell<HashMap<String, Value>>,
}

impl PartialEq for VmObj {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Value {
    /// Build a fresh, independently-owned list — use this (never
    /// `existing.clone()`) at every site that means a genuine copy (a
    /// literal, slicing, `list(x)`, `.copy()`, concatenation). Cloning an
    /// existing `Value::List` is correct only when the intent IS aliasing
    /// (binding a name, passing an argument) — `Value`'s derived `Clone`
    /// already does that right, since it clones the `Rc` (shares), not the
    /// `Vec` inside it.
    fn list(v: Vec<Value>) -> Value {
        Value::List(Rc::new(std::cell::RefCell::new(v)))
    }
    fn set(v: Vec<Value>) -> Value {
        Value::set_like(v, false)
    }
    fn frozenset(v: Vec<Value>) -> Value {
        Value::set_like(v, true)
    }
    /// A set (`frozen` false) or a frozenset of these items.
    fn set_like(v: Vec<Value>, frozen: bool) -> Value {
        Value::Set(Rc::new(SetCell {
            items: std::cell::RefCell::new(v),
            frozen,
        }))
    }
    fn is_frozen(&self) -> bool {
        matches!(self, Value::Set(s) if s.frozen)
    }
    fn dict(v: Vec<(Value, Value)>) -> Value {
        Value::Dict(Rc::new(std::cell::RefCell::new(v)))
    }

    /// Python truthiness.
    fn truthy(&self) -> bool {
        match self {
            Value::Int(n) => *n != 0,
            Value::Float(f) => *f != 0.0,
            Value::Bool(b) => *b,
            Value::Str(s) => !s.is_empty(),
            Value::List(v) => !v.borrow().is_empty(),
            Value::Tuple(v) => !v.is_empty(),
            Value::Set(v) => !v.borrow().is_empty(),
            Value::Dict(d) => !d.borrow().is_empty(),
            Value::Object(_) => true, // instances are truthy (CPython default)
            Value::File(_) => true,
            Value::Iter(_) => true,
            Value::None => false,
        }
    }

    /// `str()` form — how `print` shows it (strings are bare, no quotes).
    pub fn py_str(&self) -> String {
        match self {
            Value::Str(s) => s.clone(),
            other => other.py_repr(),
        }
    }

    /// `repr()` form — how a value shows *inside* a container (strings quoted).
    /// An instance shows its default `<Name object>`; the Vm runs a class's
    /// own __repr__ first and renders through `py_repr_with`.
    pub fn py_repr(&self) -> String {
        self.py_repr_with(&mut |_| None)
    }

    /// `repr()` with each nested instance's text supplied by `obj` (its
    /// __repr__ result, already computed), in display order — the order
    /// `nested_objects` lists them. `None` means the default display.
    fn py_repr_with(&self, obj: &mut dyn FnMut(&Value) -> Option<String>) -> String {
        match self {
            Value::Object(o) => obj(self)
                .unwrap_or_else(|| format!("<{} object>", crate::modules::display_name(&o.class))),
            Value::File(_) => "<file object>".to_string(),
            // CPython adds an address, which no program can rely on.
            Value::Iter(it) => format!("<{} object>", it.borrow().name),
            Value::Int(n) => n.to_string(),
            // CPython-exact float repr (shortest round-trip + sci-notation
            // thresholds); Rust's own `{:?}` disagrees on 16-digit ties and
            // never uses scientific notation.
            Value::Float(f) => crate::floatfmt::py_float_repr(*f),
            Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
            Value::Str(s) => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")),
            Value::None => "None".to_string(),
            Value::List(v) => {
                let items: Vec<String> = v.borrow().iter().map(|x| x.py_repr_with(obj)).collect();
                format!("[{}]", items.join(", "))
            }
            // A 1-tuple keeps its trailing comma: `(1,)`. Empty is `()`.
            Value::Tuple(v) => {
                let items: Vec<String> = v.iter().map(|x| x.py_repr_with(obj)).collect();
                if items.len() == 1 {
                    format!("({},)", items[0])
                } else {
                    format!("({})", items.join(", "))
                }
            }
            // Empty set prints `set()` (Python) — `{}` is an empty dict.
            Value::Set(v) if v.borrow().is_empty() => {
                if v.frozen { "frozenset()" } else { "set()" }.to_string()
            }
            Value::Set(v) => {
                // Canonical *sorted* display when elements are homogeneously
                // orderable; mixed-type sets fall back to insertion order. Display
                // only — storage/iteration keep insertion order. Matches the WASM
                // backend's `$print_set`.
                let borrowed = v.borrow();
                let items: Vec<String> = sorted_set_view(&borrowed)
                    .iter()
                    .map(|x| x.py_repr_with(obj))
                    .collect();
                if v.frozen {
                    format!("frozenset({{{}}})", items.join(", "))
                } else {
                    format!("{{{}}}", items.join(", "))
                }
            }
            Value::Dict(d) => {
                let items: Vec<String> = d
                    .borrow()
                    .iter()
                    .map(|(k, v)| format!("{}: {}", k.py_repr_with(obj), v.py_repr_with(obj)))
                    .collect();
                format!("{{{}}}", items.join(", "))
            }
        }
    }
}

/// A set's elements in display order: sorted when all are numbers or all are
/// strings (the canonical written form), else original (insertion) order — so a
/// mixed-type set never tries to order incomparable values.
fn sorted_set_view(items: &[Value]) -> Vec<&Value> {
    let mut view: Vec<&Value> = items.iter().collect();
    if items.iter().all(|x| as_num(x).is_some()) {
        view.sort_by(|a, b| {
            as_num(a)
                .unwrap()
                .partial_cmp(&as_num(b).unwrap())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    } else if items.iter().all(|x| matches!(x, Value::Str(_))) {
        view.sort_by(|a, b| match (a, b) {
            (Value::Str(x), Value::Str(y)) => x.cmp(y),
            _ => std::cmp::Ordering::Equal,
        });
    }
    view
}

/// The instances inside a container, in the order `py_repr_with` shows them
/// (a set in its display order, a dict key before its value).
fn nested_objects(v: &Value, out: &mut Vec<Value>) {
    match v {
        Value::Object(_) => out.push(v.clone()),
        Value::List(items) => items.borrow().iter().for_each(|x| nested_objects(x, out)),
        Value::Tuple(items) => items.iter().for_each(|x| nested_objects(x, out)),
        Value::Set(items) => {
            let borrowed = items.borrow();
            sorted_set_view(&borrowed)
                .into_iter()
                .for_each(|x| nested_objects(x, out));
        }
        Value::Dict(d) => d.borrow().iter().for_each(|(k, x)| {
            nested_objects(k, out);
            nested_objects(x, out);
        }),
        _ => {}
    }
}

/// Python equality across the numeric tower (int == float, bool == int), plus
/// structural equality for strings/lists/dicts.
fn py_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        // Instances compare by IDENTITY here. Where a class's own __eq__
        // decides (==, !=, `in`, index, count, remove), the call-stack mode
        // calls it before reaching this (see `schedule_eq`), and swaps a
        // dict key or set item for the equal one already held (see
        // `Task::Canon`), so identity is enough here.
        (Value::Object(x), Value::Object(y)) => Rc::ptr_eq(x, y),
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::None, Value::None) => true,
        (Value::List(x), Value::List(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| py_eq(p, q))
        }
        (Value::Tuple(x), Value::Tuple(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        // Sets are unordered: equal iff same size and every element is in both.
        (Value::Set(x), Value::Set(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            x.len() == y.len() && x.iter().all(|p| y.iter().any(|q| py_eq(p, q)))
        }
        (Value::Dict(x), Value::Dict(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.iter().any(|(k2, v2)| py_eq(k, k2) && py_eq(v, v2)))
        }
        _ => match (as_num(a), as_num(b)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
    }
}

/// A true deep copy — unlike `Value`'s derived `Clone`, which shares
/// `List`/`Set`/`Dict`'s `Rc` on purpose (ordinary aliasing). Needed
/// wherever an independent snapshot matters, e.g. `Stepper::clone_scope`'s
/// side-effect-free watch evaluation. `Object` is left sharing its `Rc` —
/// Python instances are reference types even under `copy.copy`-free code
/// like this debugger's subset, so there is no "deep copy an object"
/// operation to mirror here.
fn deep_clone(v: &Value) -> Value {
    match v {
        Value::List(items) => Value::list(items.borrow().iter().map(deep_clone).collect()),
        Value::Set(items) => Value::set_like(
            items.borrow().iter().map(deep_clone).collect(),
            items.frozen,
        ),
        Value::Dict(pairs) => Value::dict(
            pairs
                .borrow()
                .iter()
                .map(|(k, v)| (deep_clone(k), deep_clone(v)))
                .collect(),
        ),
        Value::Tuple(items) => Value::Tuple(items.iter().map(deep_clone).collect()),
        other => other.clone(),
    }
}

/// Numeric value of int/float/bool, or None for non-numbers (bool is 1/0 like
/// Python).
fn as_num(v: &Value) -> Option<f64> {
    match v {
        Value::Int(n) => Some(*n as f64),
        Value::Float(f) => Some(*f),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// Int value of int/bool (for `range`, indexing), or None.
fn as_int(v: &Value) -> Option<i64> {
    match v {
        Value::Int(n) => Some(*n),
        Value::Bool(b) => Some(if *b { 1 } else { 0 }),
        _ => None,
    }
}

/// True if both operands are integral (int/bool), so int op int stays int.
fn both_int(a: &Value, b: &Value) -> bool {
    as_int(a).is_some() && as_int(b).is_some()
}

/// One entry on the explicit control stack. The stack *is* the resumable
/// program counter: the topmost entry says what to do next.
enum Cont {
    /// Execute `block[ip..]` in order.
    Seq { block: Rc<Vec<Stmt>>, ip: usize },
    /// A `while`: re-check `cond`; if truthy, run `body` once more.
    While { cond: Expr, body: Rc<Vec<Stmt>> },
    /// A counted `for`: yield `next`, then advance by `step` until past `stop`.
    ForRange {
        var: String,
        next: i64,
        stop: i64,
        step: i64,
        body: Rc<Vec<Stmt>>,
    },
    /// A for-each loop. For a list, `items` IS the list, read afresh at
    /// every step (CPython's list iterator); other iterables are copied at
    /// loop entry.
    ForEach {
        var: String,
        items: Rc<std::cell::RefCell<Vec<Value>>>,
        idx: usize,
        body: Rc<Vec<Stmt>>,
    },
}

impl Cont {
    fn is_loop(&self) -> bool {
        matches!(
            self,
            Cont::While { .. } | Cont::ForRange { .. } | Cont::ForEach { .. }
        )
    }
}

/// What `step`/`run` left the program in.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// Paused, ready to run more. `line` is the statement about to execute.
    Paused { line: usize },
    /// Reached the end of the program.
    Finished,
    /// Stopped on an error (a runtime error, or a construct the debugger doesn't
    /// support yet). `line` is where it happened, when known.
    Error {
        line: Option<usize>,
        message: String,
    },
}

/// A resumable interpreter over the AST. Build with [`Stepper::new`], then drive
/// with [`Stepper::step`] / [`Stepper::run`], reading [`Stepper::status`],
/// [`Stepper::variables`], [`Stepper::output`], and [`Stepper::eval_watch`].
pub struct Stepper {
    stack: Vec<Cont>,
    scope: HashMap<String, Value>,
    output: String,
    /// The next statement to execute, already resolved from the control stack,
    /// so `status` can report the line *about to* run (and a breakpoint can stop
    /// before it executes).
    pending: Option<Stmt>,
    status: Status,
    /// User functions registered as their `def`s are stepped over.
    funcs: HashMap<String, FuncDef>,
    /// Data watchpoints: expressions whose value, when it changes, pauses a
    /// running program. Each remembers its last observed repr (None = it errored
    /// / was undefined last time).
    watchpoints: Vec<Watchpoint>,
    /// Set when `run` stopped because a watchpoint changed: (expr, old, new).
    watch_hit: Option<(String, String, String)>,
}

/// One break-on-change watchpoint.
struct Watchpoint {
    src: String,
    expr: Expr,
    last: Option<String>,
}

/// A user-defined function, captured when its `def` is stepped over. Calls to it
/// run atomically (step-over) — the body executes to completion in one step.
/// (True step-into / a call stack is the planned CPS rewrite; see
/// DEBUGGER_ARCHITECTURE.md.)
#[derive(Clone)]
struct FuncDef {
    params: Vec<String>,
    defaults: Vec<Expr>,
    body: Rc<Vec<Stmt>>,
}

/// How a statement finished inside the atomic function executor.
enum Flow {
    Normal,
    Break,
    Continue,
    Return(Value),
}

impl Stepper {
    /// Parse `source` and prepare to run its first statement. Returns a compile
    /// error if it doesn't lex/parse (the same front-end as the real compiler).
    pub fn new(source: &str) -> Result<Stepper, CompileError> {
        let tokens = crate::lexer::lex(source)?;
        let program = crate::parser::parse(&tokens)?;
        // Same closure conversion the compiler runs, so nested functions (and
        // their captures) behave identically here and under Run. The pass keeps
        // statement order, so stepping is unchanged for everything else.
        let mut program = crate::hoist::hoist_nested_functions(program, source)?;
        crate::fnval::resolve(&mut program)?; // same first-class-function desugar Run gets
        crate::check::gate(&program)?; // Step refuses what Run refuses
        let mut s = Stepper {
            stack: vec![Cont::Seq {
                block: Rc::new(program),
                ip: 0,
            }],
            scope: HashMap::new(),
            output: String::new(),
            pending: None,
            status: Status::Finished, // replaced by prime() below
            funcs: HashMap::new(),
            watchpoints: Vec::new(),
            watch_hit: None,
        };
        s.prime();
        s.skip_library();
        Ok(s)
    }

    /// Run spliced library definitions (`units.py`'s, `contracts.py`'s) at
    /// the top level without pausing: their line numbers are the library
    /// file's, not the student's. Calls already run as one step here.
    fn skip_library(&mut self) {
        while self.is_paused()
            && self
                .pending
                .as_ref()
                .is_some_and(crate::modules::is_library_stmt)
        {
            let stmt = self.pending.take().expect("a pending statement");
            if let Err(message) = self.exec(&stmt) {
                // The line would be the library file's: name none.
                self.status = Status::Error {
                    line: None,
                    message,
                };
                return;
            }
            self.prime();
        }
    }

    /// Set the break-on-change watchpoints (expression sources). Unparseable
    /// entries are skipped; each one's "last seen" value is seeded from the
    /// current scope so it only fires on a *future* change.
    pub fn set_watchpoints(&mut self, srcs: &[String]) {
        self.watch_hit = None;
        self.watchpoints = srcs
            .iter()
            .filter_map(|s| {
                let toks = crate::lexer::lex(s).ok()?;
                let expr = crate::parser::parse_expression(&toks).ok()?;
                let last = self.eval_repr(&expr);
                Some(Watchpoint {
                    src: s.clone(),
                    expr,
                    last,
                })
            })
            .collect();
    }

    /// If `run` last stopped on a watchpoint, the `(expression, old, new)` that
    /// changed.
    pub fn watch_hit(&self) -> Option<(String, String, String)> {
        self.watch_hit.clone()
    }

    /// Evaluate an expression against a scratch copy of the current scope,
    /// returning its repr, or None if it errors (e.g. an undefined name).
    fn eval_repr(&self, expr: &Expr) -> Option<String> {
        let mut scratch = self.scope.clone();
        Self::eval_in(&self.funcs, &mut scratch, &mut None, expr)
            .ok()
            .map(|v| v.py_repr())
    }

    /// Re-evaluate every watchpoint; if any changed since last time, record the
    /// first as `watch_hit`, resync all of them, and return true.
    fn check_watchpoints(&mut self) -> bool {
        if self.watchpoints.is_empty() {
            return false;
        }
        let curs: Vec<Option<String>> = self
            .watchpoints
            .iter()
            .map(|w| self.eval_repr(&w.expr))
            .collect();
        let mut hit = None;
        for (w, cur) in self.watchpoints.iter().zip(&curs) {
            if *cur != w.last {
                let shown = |o: &Option<String>| o.clone().unwrap_or_else(|| "(undefined)".into());
                hit = Some((w.src.clone(), shown(&w.last), shown(cur)));
                break;
            }
        }
        for (w, cur) in self.watchpoints.iter_mut().zip(curs) {
            w.last = cur;
        }
        if let Some(h) = hit {
            self.watch_hit = Some(h);
            true
        } else {
            false
        }
    }

    /// Everything written by `print` so far.
    pub fn output(&self) -> &str {
        &self.output
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn is_paused(&self) -> bool {
        matches!(self.status, Status::Paused { .. })
    }

    /// The line about to execute (when paused).
    pub fn current_line(&self) -> Option<usize> {
        match self.status {
            Status::Paused { line } => Some(line),
            _ => None,
        }
    }

    /// User variables in scope, as `(name, repr)` pairs sorted by name. Skips
    /// compiler-introduced temporaries (names containing `.`).
    pub fn variables(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .scope
            .iter()
            .filter(|(n, _)| !n.contains('.'))
            .map(|(n, v)| (n.clone(), v.py_repr()))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Evaluate a watch expression against the current scope, returning its
    /// `repr`. Read-only by construction (watches are expressions) — but note a
    /// watch that *calls* a mutating method would still mutate, like any
    /// debugger; the IDE restricts the UI accordingly.
    pub fn eval_watch(&self, expr_src: &str) -> Result<String, String> {
        let tokens = crate::lexer::lex(expr_src).map_err(|e| e.to_string())?;
        let expr = crate::parser::parse_expression(&tokens).map_err(|e| e.to_string())?;
        // Watches must not mutate, so evaluate against a scratch copy of scope.
        let mut scratch = self.clone_scope();
        Self::eval_in(&self.funcs, &mut scratch, &mut None, &expr).map(|v| v.py_repr())
    }

    /// A scratch copy of `scope` for `eval_watch` to evaluate against —
    /// **must** be a real deep copy, not `scope.clone()`. `Value`'s derived
    /// `Clone` shares `List`/`Set`/`Dict`'s `Rc` (that's the point, for
    /// ordinary aliasing); a watch evaluating a mutating method call (e.g.
    /// `xs.append(99)`) needs an independent copy instead, so the real
    /// program state stays untouched.
    fn clone_scope(&self) -> HashMap<String, Value> {
        self.scope
            .iter()
            .map(|(k, v)| (k.clone(), deep_clone(v)))
            .collect()
    }

    /// Execute exactly one statement, then re-prime to the next. No-op once the
    /// program has finished or errored.
    pub fn step(&mut self) {
        if !self.is_paused() {
            return;
        }
        self.watch_hit = None;
        let Some(stmt) = self.pending.take() else {
            self.status = Status::Finished;
            return;
        };
        if let Err(message) = self.exec(&stmt) {
            self.status = Status::Error {
                line: Some(stmt.line),
                message,
            };
            return;
        }
        self.prime();
        self.skip_library();
    }

    /// Run until the program finishes, errors, or is about to execute a line in
    /// `breakpoints` (after taking at least one step, so "Continue" from a line
    /// that is itself a breakpoint doesn't stall there).
    pub fn run(&mut self, breakpoints: &[usize]) {
        self.watch_hit = None;
        let mut took_step = false;
        while self.is_paused() {
            if took_step
                && let Status::Paused { line } = self.status
                && breakpoints.contains(&line)
            {
                return;
            }
            self.step();
            took_step = true;
            // A watchpoint changing pauses the run right after the step that
            // changed it.
            if self.check_watchpoints() {
                return;
            }
        }
    }

    /// Resolve the control stack down to the next concrete statement, storing it
    /// in `pending` and reporting its line as the paused position. Resolving may
    /// evaluate loop conditions (a side-effect-free operation for normal code);
    /// an error there moves to `Error`.
    fn prime(&mut self) {
        match self.resolve_next() {
            Ok(Some(stmt)) => {
                self.status = Status::Paused { line: stmt.line };
                self.pending = Some(stmt);
            }
            Ok(None) => {
                self.status = Status::Finished;
                self.pending = None;
            }
            Err((line, message)) => {
                self.status = Status::Error { line, message };
                self.pending = None;
            }
        }
    }

    /// Pop/advance the control stack until the next concrete statement surfaces.
    /// Loop entries push their body (and, for `while`/`for`, stay underneath to
    /// re-check) using the pop-and-rebuild pattern, which keeps the borrow
    /// checker happy and the counter advance explicit.
    #[allow(clippy::type_complexity)]
    fn resolve_next(&mut self) -> Result<Option<Stmt>, (Option<usize>, String)> {
        loop {
            let Some(top) = self.stack.last_mut() else {
                return Ok(None);
            };
            match top {
                Cont::Seq { block, ip } => {
                    if *ip >= block.len() {
                        self.stack.pop();
                        continue;
                    }
                    let stmt = block[*ip].clone();
                    *ip += 1;
                    return Ok(Some(stmt));
                }
                Cont::While { .. } => {
                    let Some(Cont::While { cond, body }) = self.stack.pop() else {
                        unreachable!()
                    };
                    let truthy = Self::eval_in(
                        &self.funcs,
                        &mut self.scope,
                        &mut Some(&mut self.output),
                        &cond,
                    )
                    .map_err(|m| (None, m))?
                    .truthy();
                    if truthy {
                        self.stack.push(Cont::While {
                            cond,
                            body: body.clone(),
                        });
                        self.stack.push(Cont::Seq { block: body, ip: 0 });
                    }
                    continue;
                }
                Cont::ForRange { .. } => {
                    let Some(Cont::ForRange {
                        var,
                        next,
                        stop,
                        step,
                        body,
                    }) = self.stack.pop()
                    else {
                        unreachable!()
                    };
                    let go = (step > 0 && next < stop) || (step < 0 && next > stop);
                    if go {
                        self.scope.insert(var.clone(), Value::Int(next));
                        self.stack.push(Cont::ForRange {
                            var,
                            next: next + step,
                            stop,
                            step,
                            body: body.clone(),
                        });
                        self.stack.push(Cont::Seq { block: body, ip: 0 });
                    }
                    continue;
                }
                Cont::ForEach { .. } => {
                    let Some(Cont::ForEach {
                        var,
                        items,
                        idx,
                        body,
                    }) = self.stack.pop()
                    else {
                        unreachable!()
                    };
                    let item = items.borrow().get(idx).cloned();
                    if let Some(item) = item {
                        self.scope.insert(var.clone(), item);
                        self.stack.push(Cont::ForEach {
                            var,
                            items: items.clone(),
                            idx: idx + 1,
                            body: body.clone(),
                        });
                        self.stack.push(Cont::Seq { block: body, ip: 0 });
                    }
                    continue;
                }
            }
        }
    }

    /// Execute one statement's effect (and, for compound statements, push the
    /// chosen branch/loop onto the control stack).
    fn exec(&mut self, s: &Stmt) -> Result<(), String> {
        match &s.kind {
            StmtKind::Assign(name, e) | StmtKind::AnnAssign { name, value: e, .. } => {
                let v = self.eval(e)?;
                self.scope.insert(name.clone(), v);
                Ok(())
            }
            StmtKind::Expr(e) => {
                // `print(...)` writes output; any other expression statement
                // (e.g. `xs.append(1)`) runs for its side effects.
                if let ExprKind::Call(name, args) = &e.kind
                    && name == "print"
                {
                    let parts: Result<Vec<String>, String> =
                        args.iter().map(|a| Ok(self.eval(a)?.py_str())).collect();
                    self.output.push_str(&parts?.join(" "));
                    self.output.push('\n');
                    return Ok(());
                }
                self.eval(e)?;
                Ok(())
            }
            StmtKind::SetIndex {
                target,
                index,
                value,
            } => {
                let idx = self.eval(index)?;
                let val = self.eval(value)?;
                self.assign_index(target, idx, val)
            }
            // `a, b = value` / `for k, v in …` — bind an iterable's elements to
            // the targets, one each (length must match, like CPython).
            StmtKind::UnpackAssign { targets, value } => {
                let v = self.eval(value)?;
                let items = to_elements(&v)?;
                if items.len() != targets.len() {
                    return Err(crate::messages::VALUE_UNPACK_COUNT.text.into());
                }
                for (target, item) in targets.iter().zip(items) {
                    match &target.kind {
                        ExprKind::Name(n) => {
                            self.scope.insert(n.clone(), item);
                        }
                        ExprKind::Index(obj, idx) => {
                            let index = self.eval(idx)?;
                            self.assign_index(obj, index, item)?;
                        }
                        _ => {
                            return Err("an unpacking target must be a variable or an index here"
                                .to_string());
                        }
                    }
                }
                Ok(())
            }
            StmtKind::If {
                cond,
                body,
                elifs,
                else_body,
            } => {
                if self.eval(cond)?.truthy() {
                    self.push_block(body);
                } else if let Some(branch) = self.pick_elif(elifs)? {
                    self.push_block(branch);
                } else if let Some(eb) = else_body {
                    self.push_block(eb);
                }
                Ok(())
            }
            StmtKind::While { cond, body } => {
                self.stack.push(Cont::While {
                    cond: cond.clone(),
                    body: Rc::new(body.clone()),
                });
                Ok(())
            }
            StmtKind::For {
                var,
                start,
                end,
                step,
                body,
                ..
            } => {
                let next = self.eval_int(start, "range() start")?;
                let stop = self.eval_int(end, "range() stop")?;
                let step = self.eval_int(step, "range() step")?;
                if step == 0 {
                    return Err("ValueError: range() step must not be zero".to_string());
                }
                self.stack.push(Cont::ForRange {
                    var: var.clone(),
                    next,
                    stop,
                    step,
                    body: Rc::new(body.clone()),
                });
                Ok(())
            }
            StmtKind::ForEach {
                var,
                iterable,
                body,
            } => {
                let items = self.iterable_items(iterable)?;
                self.stack.push(Cont::ForEach {
                    var: var.clone(),
                    items,
                    idx: 0,
                    body: Rc::new(body.clone()),
                });
                Ok(())
            }
            StmtKind::Break => {
                // Unwind through any nested blocks up to and including the
                // enclosing loop.
                while let Some(c) = self.stack.pop() {
                    if c.is_loop() {
                        break;
                    }
                }
                Ok(())
            }
            StmtKind::Continue => {
                // Unwind nested blocks until the enclosing loop is back on top,
                // so the next prime re-checks / advances it.
                while let Some(c) = self.stack.last() {
                    if c.is_loop() {
                        break;
                    }
                    self.stack.pop();
                }
                Ok(())
            }
            StmtKind::Pass | StmtKind::Global(_) => Ok(()),
            // Stepping over a `def` registers the function; calls to it run
            // atomically (see eval_call). The body isn't entered here.
            StmtKind::Def {
                name,
                params,
                defaults,
                body,
                ..
            } => {
                self.funcs.insert(
                    name.clone(),
                    FuncDef {
                        params: params.clone(),
                        defaults: defaults.clone(),
                        body: Rc::new(body.clone()),
                    },
                );
                Ok(())
            }
            StmtKind::Return(_) => {
                Err("`return` outside a function — did you mean to indent it?".to_string())
            }
            StmtKind::Raise { class, message } => {
                let m = self.eval(message)?;
                Err(raised(class, &m))
            }
            StmtKind::Import(names) => check_import(names),
            StmtKind::ClassDef { .. }
            | StmtKind::SetAttr { .. }
            | StmtKind::Reraise
            | StmtKind::Try { .. }
            | StmtKind::TryFinally { .. } => Err(format!(
                "{} isn't in the step debugger yet — use Run for that",
                describe_stmt(&s.kind)
            )),
        }
    }

    fn push_block(&mut self, body: &[Stmt]) {
        if !body.is_empty() {
            self.stack.push(Cont::Seq {
                block: Rc::new(body.to_vec()),
                ip: 0,
            });
        }
    }

    fn pick_elif<'a>(
        &mut self,
        elifs: &'a [(Expr, Vec<Stmt>)],
    ) -> Result<Option<&'a [Stmt]>, String> {
        for (cond, body) in elifs {
            if self.eval(cond)?.truthy() {
                return Ok(Some(body));
            }
        }
        Ok(None)
    }

    /// Assign into `target[index]` against the step machine's scope.
    fn assign_index(&mut self, target: &Expr, index: Value, value: Value) -> Result<(), String> {
        let t = self.eval(target)?;
        assign_index_value(&t, index, value)
    }

    fn eval_int(&mut self, e: &Expr, what: &str) -> Result<i64, String> {
        let v = self.eval(e)?;
        as_int(&v).ok_or_else(|| format!("TypeError: {what} must be an integer"))
    }

    /// What a for-each walks: the list itself (so the loop sees appends and
    /// pops, as in CPython), or a copy of any other iterable.
    fn iterable_items(&mut self, e: &Expr) -> Result<Rc<std::cell::RefCell<Vec<Value>>>, String> {
        let copy = |v: Vec<Value>| Ok(Rc::new(std::cell::RefCell::new(v)));
        match self.eval(e)? {
            Value::List(v) => Ok(v),
            Value::Set(v) => copy(v.borrow().clone()),
            Value::Tuple(v) => copy(v),
            Value::Str(s) => copy(s.chars().map(|c| Value::Str(c.to_string())).collect()),
            Value::Dict(d) => copy(d.borrow().iter().map(|(k, _)| k.clone()).collect()),
            other => Err(fill_msg(
                &crate::messages::TYPE_FOR_NOT_ITERABLE,
                &[("type", &type_label(&other))],
            )),
        }
    }

    fn eval(&mut self, e: &Expr) -> Result<Value, String> {
        Self::eval_in(&self.funcs, &mut self.scope, &mut Some(&mut self.output), e)
    }

    /// The expression evaluator. Takes the scope (and optional output sink, for
    /// the rare expression-with-output) explicitly so watches can run it against
    /// a scratch scope with no output.
    fn eval_in(
        funcs: &HashMap<String, FuncDef>,
        scope: &mut HashMap<String, Value>,
        out: &mut Option<&mut String>,
        e: &Expr,
    ) -> Result<Value, String> {
        match &e.kind {
            ExprKind::Int(n) => Ok(Value::Int(*n)),
            ExprKind::Float(f) => Ok(Value::Float(*f)),
            ExprKind::Bool(b) => Ok(Value::Bool(*b)),
            ExprKind::Str(s) => Ok(Value::Str(s.clone())),
            ExprKind::NoneLit => Ok(Value::None),
            ExprKind::Name(n) => scope
                .get(n)
                .cloned()
                .ok_or_else(|| format!("NameError: name '{n}' is not defined")),
            ExprKind::Unary(op, inner) => {
                let v = Self::eval_in(funcs, scope, out, inner)?;
                match op {
                    UnOp::Not => Ok(Value::Bool(!v.truthy())),
                    UnOp::Neg => match v {
                        Value::Int(n) => Ok(Value::Int(-n)),
                        Value::Float(f) => Ok(Value::Float(-f)),
                        Value::Bool(b) => Ok(Value::Int(if b { -1 } else { 0 })),
                        _ => Err(expected_number(&v)),
                    },
                    UnOp::Invert => match v {
                        Value::Int(n) => Ok(Value::Int(!n)),
                        Value::Bool(b) => Ok(Value::Int(!(b as i64))),
                        _ => Err(format!(
                            "TypeError: bad operand type for unary ~: '{}'",
                            type_name(&v)
                        )),
                    },
                }
            }
            ExprKind::Bin(op, a, b) => Self::eval_bin(funcs, scope, out, *op, a, b),
            // Left to right, one step at a time, as the nested form would.
            ExprKind::Chain(op, parts, _) => {
                let mut acc = Self::eval_in(funcs, scope, out, &parts[0])?;
                for p in &parts[1..] {
                    let r = Self::eval_in(funcs, scope, out, p)?;
                    acc = apply_bin(*op, &acc, &r)?;
                }
                Ok(acc)
            }
            ExprKind::List(items) => {
                let mut out_items = Vec::with_capacity(items.len());
                for it in items {
                    out_items.push(Self::eval_in(funcs, scope, out, it)?);
                }
                Ok(Value::list(out_items))
            }
            ExprKind::Tuple(items) => {
                let mut out_items = Vec::with_capacity(items.len());
                for it in items {
                    out_items.push(Self::eval_in(funcs, scope, out, it)?);
                }
                Ok(Value::Tuple(out_items))
            }
            ExprKind::Dict(pairs) => {
                let mut out_pairs = Vec::with_capacity(pairs.len());
                for (k, v) in pairs {
                    out_pairs.push((
                        Self::eval_in(funcs, scope, out, k)?,
                        Self::eval_in(funcs, scope, out, v)?,
                    ));
                }
                build_dict(out_pairs)
            }
            ExprKind::Index(obj, idx) => {
                let target = Self::eval_in(funcs, scope, out, obj)?;
                let index = Self::eval_in(funcs, scope, out, idx)?;
                index_get(&target, &index)
            }
            ExprKind::Slice {
                obj,
                start,
                stop,
                step,
            } => {
                let target = Self::eval_in(funcs, scope, out, obj)?;
                let mut bound =
                    |b: &Option<Box<Expr>>, what: &str| -> Result<Option<i64>, String> {
                        match b {
                            Some(e) => Ok(Some(
                                as_int(&Self::eval_in(funcs, scope, out, e)?).ok_or_else(|| {
                                    format!("TypeError: slice {what} must be an integer")
                                })?,
                            )),
                            None => Ok(None),
                        }
                    };
                let s = bound(start, "start")?;
                let t = bound(stop, "stop")?;
                let p = bound(step, "step")?;
                slice_value(&target, s, t, p)
            }
            ExprKind::Attr(obj, attr) => {
                // `math.pi` / `math.e` / `math.tau` (the stepper has no user
                // objects, so a module constant is the only attribute here).
                if let ExprKind::Name(m) = &obj.kind
                    && m == "math"
                    && !scope.contains_key(m)
                {
                    return math_const(attr)
                        .ok_or_else(|| format!("math has no attribute '{attr}'"));
                }
                if let ExprKind::Name(m) = &obj.kind
                    && let Some(hm) = crate::hostmod::module(m)
                    && !scope.contains_key(m)
                {
                    return host_const(hm, attr);
                }
                Err(
                    "attribute access isn't in the step debugger yet — use Run for that"
                        .to_string(),
                )
            }
            ExprKind::Call(name, args) => Self::eval_call(funcs, scope, out, name, args),
            ExprKind::MethodCall(obj, method, args) => {
                Self::eval_method(funcs, scope, out, obj, method, args)
            }
            ExprKind::IfExp { cond, then, orelse } => {
                let taken = if Self::eval_in(funcs, scope, out, cond)?.truthy() {
                    then
                } else {
                    orelse
                };
                Self::eval_in(funcs, scope, out, taken)
            }
            ExprKind::ListComp { .. } | ExprKind::SetComp { .. } | ExprKind::DictComp { .. } => {
                let spec = CompSpec::of(e);
                let saved = spec.save(scope);
                let mut acc = Vec::new();
                let walked = Self::comp_walk(funcs, scope, out, &spec, 0, &mut acc);
                comp_restore(scope, saved);
                walked?;
                spec.build(acc)
            }
            _ => Err(format!(
                "{} isn't in the step debugger yet — use Run for that",
                describe_expr(&e.kind)
            )),
        }
    }

    /// Clause `ci` onward of a comprehension, for the names bound so far.
    fn comp_walk(
        funcs: &HashMap<String, FuncDef>,
        scope: &mut HashMap<String, Value>,
        out: &mut Option<&mut String>,
        spec: &CompSpec,
        ci: usize,
        acc: &mut Vec<Value>,
    ) -> Result<(), String> {
        let Some(clause) = spec.clauses.get(ci) else {
            for e in &spec.elems {
                acc.push(Self::eval_in(funcs, scope, out, e)?);
            }
            return Ok(());
        };
        match clause {
            crate::ast::CompClause::For { vars, iter } => {
                let items = comp_items(&Self::eval_in(funcs, scope, out, iter)?)?;
                for item in items {
                    comp_bind(scope, vars, item)?;
                    Self::comp_walk(funcs, scope, out, spec, ci + 1, acc)?;
                }
            }
            crate::ast::CompClause::If(cond) => {
                if Self::eval_in(funcs, scope, out, cond)?.truthy() {
                    Self::comp_walk(funcs, scope, out, spec, ci + 1, acc)?;
                }
            }
        }
        Ok(())
    }

    fn eval_bin(
        funcs: &HashMap<String, FuncDef>,
        scope: &mut HashMap<String, Value>,
        out: &mut Option<&mut String>,
        op: BinOp,
        a: &Expr,
        b: &Expr,
    ) -> Result<Value, String> {
        // `and`/`or` short-circuit and return the deciding operand (Python).
        if op == BinOp::And {
            let l = Self::eval_in(funcs, scope, out, a)?;
            return if l.truthy() {
                Self::eval_in(funcs, scope, out, b)
            } else {
                Ok(l)
            };
        }
        if op == BinOp::Or {
            let l = Self::eval_in(funcs, scope, out, a)?;
            return if l.truthy() {
                Ok(l)
            } else {
                Self::eval_in(funcs, scope, out, b)
            };
        }

        let l = Self::eval_in(funcs, scope, out, a)?;
        let r = Self::eval_in(funcs, scope, out, b)?;
        match op {
            BinOp::Eq => Ok(Value::Bool(py_eq(&l, &r))),
            BinOp::Ne => Ok(Value::Bool(!py_eq(&l, &r))),
            BinOp::Is => Ok(Value::Bool(
                matches!(l, Value::None) && matches!(r, Value::None),
            )),
            BinOp::IsNot => Ok(Value::Bool(
                !(matches!(l, Value::None) && matches!(r, Value::None)),
            )),
            BinOp::In => Ok(Value::Bool(contains(&r, &l)?)),
            BinOp::NotIn => Ok(Value::Bool(!contains(&r, &l)?)),
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => compare(op, &l, &r),
            BinOp::Add => add(&l, &r),
            op @ (BinOp::IAdd
            | BinOp::IMul
            | BinOp::ISub
            | BinOp::IBitOr
            | BinOp::IBitAnd
            | BinOp::IBitXor) => in_place(op, &l, &r),
            BinOp::MatMul => Err(matmul_unsupported(&l, &r)),
            BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::FloorDiv | BinOp::Mod | BinOp::Pow => {
                arith(op, &l, &r)
            }
            BinOp::And | BinOp::Or => unreachable!("handled above"),
            BinOp::BitOr | BinOp::BitAnd | BinOp::BitXor => bitwise_or_set(op, &l, &r),
            BinOp::Shl | BinOp::Shr => int_shift(op, &l, &r),
        }
    }

    fn eval_call(
        funcs: &HashMap<String, FuncDef>,
        scope: &mut HashMap<String, Value>,
        out: &mut Option<&mut String>,
        name: &str,
        args: &[Expr],
    ) -> Result<Value, String> {
        // isinstance: classes don't run in this mode, so only built-in kinds.
        if name == "isinstance" && !funcs.contains_key(name) {
            let kinds = crate::builtins::isinstance_kinds(args, |_| false)?;
            let v = Self::eval_in(funcs, scope, out, &args[0])?;
            return Ok(Value::Bool(kinds.iter().any(
                |k| matches!(k, crate::builtins::IsKind::Builtin(b) if value_is_builtin(&v, b)),
            )));
        }
        // `sorted(seq, reverse=<bool>)` — the one builtin that takes a keyword.
        if let Some(call) = sorted_keywords(name, args) {
            let seq = Self::eval_in(funcs, scope, out, call.seq)?;
            let rev = match call.reverse {
                Some(e) => Self::eval_in(funcs, scope, out, e)?.truthy(),
                None => false,
            };
            let Some(key) = call.key else {
                return sorted_values(&seq, rev);
            };
            // key(item) for each item, as an ordinary call.
            let item = Expr {
                kind: ExprKind::Name(SORT_ITEM.to_string()),
                ..call.seq.clone()
            };
            let key_call = Expr {
                kind: ExprKind::Call(key.to_string(), vec![item]),
                ..call.seq.clone()
            };
            let items = to_elements(&seq)?;
            let mut keys = Vec::with_capacity(items.len());
            for it in &items {
                scope.insert(SORT_ITEM.to_string(), it.clone());
                let k = Self::eval_in(funcs, scope, out, &key_call);
                scope.remove(SORT_ITEM);
                keys.push(k?);
            }
            return sort_by_keys(items, keys, rev);
        }
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(Self::eval_in(funcs, scope, out, a)?);
        }
        // A call to a user-defined function runs its body atomically (step-over).
        if let Some(fdef) = funcs.get(name) {
            return Self::call_user(funcs, out, name, fdef, vals);
        }
        match (name, vals.as_slice()) {
            ("len", [v]) => match v {
                Value::Str(s) => Ok(Value::Int(s.chars().count() as i64)),
                Value::List(l) => Ok(Value::Int(l.borrow().len() as i64)),
                Value::Set(l) => Ok(Value::Int(l.borrow().len() as i64)),
                Value::Tuple(l) => Ok(Value::Int(l.len() as i64)),
                Value::Dict(d) => Ok(Value::Int(d.borrow().len() as i64)),
                _ => Err(fill_msg(
                    &crate::messages::TYPE_NO_LEN,
                    &[("type", &type_label(v))],
                )),
            },
            ("abs", [v]) => match v {
                Value::Int(n) => Ok(Value::Int(n.abs())),
                Value::Float(f) => Ok(Value::Float(f.abs())),
                Value::Bool(b) => Ok(Value::Int(if *b { 1 } else { 0 })),
                _ => Err(expected_number(v)),
            },
            ("str", [v]) => Ok(Value::Str(v.py_str())),
            ("int", [v]) => match v {
                Value::Int(n) => Ok(Value::Int(*n)),
                Value::Float(f) => float_to_int(*f),
                Value::Bool(b) => Ok(Value::Int(if *b { 1 } else { 0 })),
                Value::Str(s) => parse_int_str(s),
                _ => Err(expected_number(v)),
            },
            ("float", [v]) => match v {
                Value::Str(s) => s
                    .trim()
                    .parse::<f64>()
                    .map(Value::Float)
                    .map_err(|_| fill_msg(&crate::messages::VALUE_FLOAT_PARSE, &[("text", s)])),
                _ => as_num(v)
                    .map(Value::Float)
                    .ok_or_else(|| expected_number(v)),
            },
            ("bool", [v]) => Ok(Value::Bool(v.truthy())),
            ("set", []) => Ok(Value::set(Vec::new())),
            ("set", [v]) => make_set(v),
            ("frozenset", []) => Ok(Value::frozenset(Vec::new())),
            ("frozenset", [v]) => make_set(v).map(|s| frozen(&s)),
            ("list", []) => Ok(Value::list(Vec::new())),
            ("list", [v]) => Ok(Value::list(to_elements(v)?)),
            ("tuple", []) => Ok(Value::Tuple(Vec::new())),
            ("tuple", [v]) => Ok(Value::Tuple(to_elements(v)?)),
            ("dict", []) => Ok(Value::dict(Vec::new())),
            ("print", _) => {
                // print used as a value: write, return None.
                if let Some(sink) = out {
                    let parts: Vec<String> = vals.iter().map(Value::py_str).collect();
                    sink.push_str(&parts.join(" "));
                    sink.push('\n');
                }
                Ok(Value::None)
            }
            // Designer-authored layout call (see the Vm's twin arm): trace as a
            // no-op — the real move happens under Run.
            ("set_position", [_sel, _x, _y]) => Ok(Value::None),
            ("add_element", [_parent, _tag, _id]) => Ok(Value::None),
            ("pointer_x", []) | ("pointer_y", []) => Ok(Value::Int(0)),
            ("on_frame", [_h]) => Ok(Value::None),
            // No classes in this stepper, so no __repr__ to call.
            ("repr", [v]) => Ok(Value::Str(v.py_repr())),
            _ => match builtin_extra(name, vals.as_slice())? {
                Some(v) => Ok(v),
                None => Err(format!(
                    "calling {name}() isn't in the step debugger yet — use Run for that"
                )),
            },
        }
    }

    fn eval_method(
        funcs: &HashMap<String, FuncDef>,
        scope: &mut HashMap<String, Value>,
        out: &mut Option<&mut String>,
        obj: &Expr,
        method: &str,
        args: &[Expr],
    ) -> Result<Value, String> {
        let host_args;
        let args = if let ExprKind::Name(m) = &obj.kind
            && let Some(hm) = crate::hostmod::module(m)
            && !scope.contains_key(m)
        {
            host_args = host_handler_args(hm, method, args, |n| {
                funcs.get(n).is_some_and(|f| f.params.is_empty())
            })?;
            host_args.as_slice()
        } else {
            args
        };
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(Self::eval_in(funcs, scope, out, a)?);
        }
        // `math.sqrt(x)` etc. — a module function (unless `math` is a variable).
        if let ExprKind::Name(m) = &obj.kind
            && m == "math"
            && !scope.contains_key(m)
        {
            return math_call(method, vals.as_slice());
        }
        if let ExprKind::Name(m) = &obj.kind
            && let Some(hm) = crate::hostmod::module(m)
            && !scope.contains_key(m)
        {
            return host_call(hm, method, vals.as_slice());
        }
        // Mutating list/set/dict/string methods need the variable itself (for
        // the mutating ones to write back), so require a Name — delegates to
        // the same dispatcher the step machine's Task::MethodOnName uses, so
        // a method behaves identically whether it's stepped or run inside a
        // called function's atomic body.
        if let ExprKind::Name(name) = &obj.kind
            && let Some(v) = scope.get_mut(name)
            && matches!(
                v,
                Value::List(_) | Value::Tuple(_) | Value::Set(_) | Value::Dict(_) | Value::Str(_)
            )
        {
            return container_method(v, method, vals);
        }
        // General receiver (a literal, or a non-container/non-Name
        // expression): evaluate it and dispatch by value. Mutation is
        // harmless since the value is a temporary.
        let mut recv = Self::eval_in(funcs, scope, out, obj)?;
        container_method(&mut recv, method, vals)
    }

    /// Run a user function to completion (step-over): bind args (and defaults)
    /// into a fresh local scope, execute the body atomically, and return its
    /// value (None if it fell off the end). Recurses for nested/recursive calls.
    fn call_user(
        funcs: &HashMap<String, FuncDef>,
        out: &mut Option<&mut String>,
        name: &str,
        fdef: &FuncDef,
        args: Vec<Value>,
    ) -> Result<Value, String> {
        let nparams = fdef.params.len();
        let nrequired = nparams - fdef.defaults.len();
        if args.len() < nrequired || args.len() > nparams {
            return Err(format!(
                "{name}() takes {nparams} argument(s) but {} were given",
                args.len()
            ));
        }
        let mut local = HashMap::new();
        for (i, p) in fdef.params.iter().enumerate() {
            let v = if i < args.len() {
                args[i].clone()
            } else {
                // Trailing parameter with a default; evaluated in an empty scope
                // (good enough for the literal defaults beginners use).
                let mut empty = HashMap::new();
                Self::eval_in(funcs, &mut empty, out, &fdef.defaults[i - nrequired])?
            };
            local.insert(p.clone(), v);
        }
        match Self::exec_block(funcs, &mut local, out, &fdef.body)? {
            Flow::Return(v) => Ok(v),
            _ => Ok(Value::None), // ran off the end -> None
        }
    }

    /// Execute a block of statements atomically (for step-over function bodies),
    /// propagating break/continue/return as [`Flow`].
    fn exec_block(
        funcs: &HashMap<String, FuncDef>,
        scope: &mut HashMap<String, Value>,
        out: &mut Option<&mut String>,
        stmts: &[Stmt],
    ) -> Result<Flow, String> {
        for s in stmts {
            match Self::exec_atomic(funcs, scope, out, s)? {
                Flow::Normal => {}
                other => return Ok(other),
            }
        }
        Ok(Flow::Normal)
    }

    /// One statement, executed atomically (no pausing) — the executor used
    /// inside called functions. Mirrors the step machine's `exec`, but runs
    /// compounds to completion and returns control flow as [`Flow`].
    fn exec_atomic(
        funcs: &HashMap<String, FuncDef>,
        scope: &mut HashMap<String, Value>,
        out: &mut Option<&mut String>,
        s: &Stmt,
    ) -> Result<Flow, String> {
        match &s.kind {
            StmtKind::Assign(name, e) | StmtKind::AnnAssign { name, value: e, .. } => {
                let v = Self::eval_in(funcs, scope, out, e)?;
                scope.insert(name.clone(), v);
                Ok(Flow::Normal)
            }
            StmtKind::Expr(e) => {
                if let ExprKind::Call(name, args) = &e.kind
                    && name == "print"
                {
                    let mut parts = Vec::with_capacity(args.len());
                    for a in args {
                        parts.push(Self::eval_in(funcs, scope, out, a)?.py_str());
                    }
                    if let Some(sink) = out {
                        sink.push_str(&parts.join(" "));
                        sink.push('\n');
                    }
                    return Ok(Flow::Normal);
                }
                Self::eval_in(funcs, scope, out, e)?;
                Ok(Flow::Normal)
            }
            StmtKind::SetIndex {
                target,
                index,
                value,
            } => {
                let t = Self::eval_in(funcs, scope, out, target)?;
                let idx = Self::eval_in(funcs, scope, out, index)?;
                let val = Self::eval_in(funcs, scope, out, value)?;
                assign_index_value(&t, idx, val)?;
                Ok(Flow::Normal)
            }
            StmtKind::If {
                cond,
                body,
                elifs,
                else_body,
            } => {
                if Self::eval_in(funcs, scope, out, cond)?.truthy() {
                    return Self::exec_block(funcs, scope, out, body);
                }
                for (c, b) in elifs {
                    if Self::eval_in(funcs, scope, out, c)?.truthy() {
                        return Self::exec_block(funcs, scope, out, b);
                    }
                }
                match else_body {
                    Some(eb) => Self::exec_block(funcs, scope, out, eb),
                    None => Ok(Flow::Normal),
                }
            }
            StmtKind::While { cond, body } => {
                while Self::eval_in(funcs, scope, out, cond)?.truthy() {
                    match Self::exec_block(funcs, scope, out, body)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        Flow::Normal | Flow::Continue => {}
                    }
                }
                Ok(Flow::Normal)
            }
            StmtKind::For {
                var,
                start,
                end,
                step,
                body,
                ..
            } => {
                let int = |v: Value, what: &str| {
                    as_int(&v).ok_or(format!("TypeError: {what} must be an integer"))
                };
                let mut next = int(Self::eval_in(funcs, scope, out, start)?, "range() start")?;
                let stop = int(Self::eval_in(funcs, scope, out, end)?, "range() stop")?;
                let step = int(Self::eval_in(funcs, scope, out, step)?, "range() step")?;
                if step == 0 {
                    return Err("ValueError: range() step must not be zero".to_string());
                }
                while (step > 0 && next < stop) || (step < 0 && next > stop) {
                    scope.insert(var.clone(), Value::Int(next));
                    match Self::exec_block(funcs, scope, out, body)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        Flow::Normal | Flow::Continue => {}
                    }
                    next += step;
                }
                Ok(Flow::Normal)
            }
            StmtKind::ForEach {
                var,
                iterable,
                body,
            } => {
                // A list is read afresh at every step, as in CPython.
                let items = match Self::eval_in(funcs, scope, out, iterable)? {
                    Value::List(v) => v,
                    Value::Str(s) => Rc::new(std::cell::RefCell::new(
                        s.chars().map(|c| Value::Str(c.to_string())).collect(),
                    )),
                    Value::Dict(d) => Rc::new(std::cell::RefCell::new(
                        d.borrow().iter().map(|(k, _)| k.clone()).collect(),
                    )),
                    other => {
                        return Err(fill_msg(
                            &crate::messages::TYPE_FOR_NOT_ITERABLE,
                            &[("type", &type_label(&other))],
                        ));
                    }
                };
                let mut idx = 0;
                loop {
                    let Some(it) = items.borrow().get(idx).cloned() else {
                        break;
                    };
                    idx += 1;
                    scope.insert(var.clone(), it);
                    match Self::exec_block(funcs, scope, out, body)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        Flow::Normal | Flow::Continue => {}
                    }
                }
                Ok(Flow::Normal)
            }
            StmtKind::Break => Ok(Flow::Break),
            StmtKind::Continue => Ok(Flow::Continue),
            StmtKind::Pass | StmtKind::Global(_) => Ok(Flow::Normal),
            StmtKind::Return(opt) => {
                let v = match opt {
                    Some(e) => Self::eval_in(funcs, scope, out, e)?,
                    None => Value::None,
                };
                Ok(Flow::Return(v))
            }
            StmtKind::Raise { class, message } => {
                let m = Self::eval_in(funcs, scope, out, message)?;
                Err(raised(class, &m))
            }
            StmtKind::UnpackAssign { targets, value } => {
                let v = Self::eval_in(funcs, scope, out, value)?;
                let items = to_elements(&v)?;
                if items.len() != targets.len() {
                    return Err(crate::messages::VALUE_UNPACK_COUNT.text.into());
                }
                for (target, item) in targets.iter().zip(items) {
                    match &target.kind {
                        ExprKind::Name(n) => {
                            scope.insert(n.clone(), item);
                        }
                        ExprKind::Index(obj, idx) => {
                            let t = Self::eval_in(funcs, scope, out, obj)?;
                            let index = Self::eval_in(funcs, scope, out, idx)?;
                            assign_index_value(&t, index, item)?;
                        }
                        _ => {
                            return Err("an unpacking target must be a variable or an index here"
                                .to_string());
                        }
                    }
                }
                Ok(Flow::Normal)
            }
            StmtKind::Def { .. } => Err(
                "a nested function definition isn't in the step debugger yet — use Run".to_string(),
            ),
            StmtKind::Import(names) => check_import(names).map(|_| Flow::Normal),
            StmtKind::ClassDef { .. }
            | StmtKind::SetAttr { .. }
            | StmtKind::Reraise
            | StmtKind::Try { .. }
            | StmtKind::TryFinally { .. } => Err(format!(
                "{} isn't in the step debugger yet — use Run for that",
                describe_stmt(&s.kind)
            )),
        }
    }
}

/// Assign into `target[index] = value`, where `target` is an already-
/// evaluated value (a list or a dict — int index, negative ok, for a list;
/// any key for a dict). Works for ANY target expression, not just a bare
/// variable: `target` was evaluated like any other expression before this
/// runs, so `obj.attr[i] = v` arrives here holding the attribute's own
/// `Rc`-shared container — mutating it through `.borrow_mut()` here is
/// already mutating the real object's attribute, no write-back needed.
fn assign_index_value(target: &Value, index: Value, value: Value) -> Result<(), String> {
    match target {
        Value::List(items) => {
            let mut items = items.borrow_mut();
            let i = as_int(&index).ok_or_else(|| index_not_int(target, &index))?;
            let n = items.len() as i64;
            let real = if i < 0 { i + n } else { i };
            if real < 0 || real >= n {
                return Err(fill_msg(
                    &crate::messages::INDEX_OUT_OF_RANGE,
                    &[("seq", "list")],
                ));
            }
            items[real as usize] = value;
            Ok(())
        }
        Value::Dict(pairs) => {
            must_hash(&index)?;
            let mut pairs = pairs.borrow_mut();
            if let Some(slot) = pairs.iter_mut().find(|(k, _)| py_eq(k, &index)) {
                slot.1 = value;
            } else {
                pairs.push((index, value));
            }
            Ok(())
        }
        Value::Tuple(_) => Err(fill_msg(
            &crate::messages::TYPE_NO_ITEM_ASSIGN,
            &[("type", "tuple")],
        )),
        other => Err(fill_msg(
            &crate::messages::TYPE_NO_ITEM_ASSIGN,
            &[("type", &type_label(other))],
        )),
    }
}

/// `target[index]` read for lists (int, negative ok), strings (int -> 1-char
/// string), and dicts (any key).
fn index_get(target: &Value, index: &Value) -> Result<Value, String> {
    match target {
        Value::List(items) => {
            let items = items.borrow();
            let i = as_int(index).ok_or_else(|| index_not_int(target, index))?;
            let n = items.len() as i64;
            let real = if i < 0 { i + n } else { i };
            if real < 0 || real >= n {
                return Err(fill_msg(
                    &crate::messages::INDEX_OUT_OF_RANGE,
                    &[("seq", "list")],
                ));
            }
            Ok(items[real as usize].clone())
        }
        Value::Tuple(items) => {
            let i = as_int(index).ok_or_else(|| index_not_int(target, index))?;
            let n = items.len() as i64;
            let real = if i < 0 { i + n } else { i };
            if real < 0 || real >= n {
                return Err(fill_msg(
                    &crate::messages::INDEX_OUT_OF_RANGE,
                    &[("seq", "list")],
                ));
            }
            Ok(items[real as usize].clone())
        }
        Value::Str(s) => {
            let chars: Vec<char> = s.chars().collect();
            let i = as_int(index).ok_or_else(|| expected_number(index))?;
            let n = chars.len() as i64;
            let real = if i < 0 { i + n } else { i };
            if real < 0 || real >= n {
                return Err(fill_msg(
                    &crate::messages::INDEX_OUT_OF_RANGE,
                    &[("seq", "string")],
                ));
            }
            Ok(Value::Str(chars[real as usize].to_string()))
        }
        Value::Dict(pairs) => {
            must_hash(index)?;
            pairs
                .borrow()
                .iter()
                .find(|(k, _)| py_eq(k, index))
                .map(|(_, v)| v.clone())
                .ok_or_else(|| {
                    fill_msg(&crate::messages::KEY_MISSING, &[("key", &index.py_repr())])
                })
        }
        _ => Err(fill_msg(
            &crate::messages::TYPE_NOT_SUBSCRIPTABLE,
            &[("type", &type_label(target))],
        )),
    }
}

/// Membership test `needle in haystack` for strings (substring), lists, and dict
/// keys.
fn contains(haystack: &Value, needle: &Value) -> Result<bool, String> {
    match haystack {
        Value::List(items) => Ok(items.borrow().iter().any(|v| py_eq(v, needle))),
        Value::Set(items) => {
            must_hash_in_set(needle)?;
            Ok(items.borrow().iter().any(|v| py_eq(v, needle)))
        }
        Value::Tuple(items) => Ok(items.iter().any(|v| py_eq(v, needle))),
        Value::Dict(pairs) => {
            must_hash(needle)?;
            Ok(pairs.borrow().iter().any(|(k, _)| py_eq(k, needle)))
        }
        Value::Str(s) => match needle {
            Value::Str(sub) => Ok(s.contains(sub.as_str())),
            _ => Err(fill_msg(
                &crate::messages::TYPE_IN_STRING_LEFT,
                &[("type", &type_label(needle))],
            )),
        },
        _ => Err(fill_msg(
            &crate::messages::TYPE_ARG_NOT_ITERABLE,
            &[("type", &type_label(haystack))],
        )),
    }
}

fn compare(op: BinOp, l: &Value, r: &Value) -> Result<Value, String> {
    // Two sets: (proper) subset and superset.
    if let (Value::Set(x), Value::Set(y)) = (l, r) {
        let (x, y) = (x.borrow(), y.borrow());
        let within = |a: &[Value], b: &[Value]| a.iter().all(|e| b.iter().any(|f| py_eq(f, e)));
        return Ok(Value::Bool(match op {
            BinOp::Lt => x.len() < y.len() && within(&x, &y),
            BinOp::Le => within(&x, &y),
            BinOp::Gt => y.len() < x.len() && within(&y, &x),
            BinOp::Ge => within(&y, &x),
            _ => unreachable!(),
        }));
    }
    // Two lists or two tuples, item by item: the first pair that isn't
    // equal decides, by the same operator; if one runs out, the lengths do.
    let items = match (l, r) {
        (Value::List(x), Value::List(y)) => Some((x.borrow().clone(), y.borrow().clone())),
        (Value::Tuple(x), Value::Tuple(y)) => Some((x.clone(), y.clone())),
        _ => None,
    };
    if let Some((x, y)) = items {
        if let Some((p, q)) = x.iter().zip(&y).find(|(p, q)| !py_eq(p, q)) {
            return compare(op, p, q);
        }
        let (na, nb) = (x.len(), y.len());
        return Ok(Value::Bool(match op {
            BinOp::Lt => na < nb,
            BinOp::Le => na <= nb,
            BinOp::Gt => na > nb,
            BinOp::Ge => na >= nb,
            _ => unreachable!(),
        }));
    }
    let ord = match (l, r) {
        (Value::Str(x), Value::Str(y)) => x.cmp(y),
        _ => {
            let (x, y) = (as_num(l), as_num(r));
            match (x, y) {
                // nan is neither less than, greater than nor equal to
                // anything, so every one of these is False.
                (Some(x), Some(y)) => match x.partial_cmp(&y) {
                    Some(ord) => ord,
                    None => return Ok(Value::Bool(false)),
                },
                _ => return Err(expected_number_bin(op, l, r)),
            }
        }
    };
    use std::cmp::Ordering::*;
    let res = match op {
        BinOp::Lt => ord == Less,
        BinOp::Le => ord != Greater,
        BinOp::Gt => ord == Greater,
        BinOp::Ge => ord != Less,
        _ => unreachable!(),
    };
    Ok(Value::Bool(res))
}

/// `sum(items, start)`. Floats are added the way CPython adds them (3.12 on):
/// what each step loses to rounding is kept and put back at the end. The same
/// steps as `try_sum` in runtime/src/lib.rs, which says more.
fn sum_values(items: &Value, start: &Value) -> Result<Value, String> {
    if !matches!(start, Value::Int(_) | Value::Bool(_) | Value::Float(_)) {
        return Err(fill_msg(
            &crate::messages::TYPE_EXPECTED_NUMBER,
            &[("type", type_name(start))],
        ));
    }
    let put_back = |total: f64, lost: f64| {
        if lost != 0.0 && lost.is_finite() {
            total + lost
        } else {
            total
        }
    };
    let mut acc = start.clone();
    let mut lost = 0.0f64;
    for el in to_elements(items)? {
        if let (Value::Float(total), Value::Float(x)) = (&acc, &el) {
            let (total, x) = (*total, *x);
            let next = total + x;
            lost += if total.abs() >= x.abs() {
                (total - next) + x
            } else {
                (x - next) + total
            };
            acc = Value::Float(next);
            continue;
        }
        if let Value::Float(total) = acc
            && !matches!(el, Value::Int(_) | Value::Bool(_))
        {
            acc = Value::Float(put_back(total, lost));
            lost = 0.0;
        }
        acc = add(&acc, &el)?;
    }
    if let Value::Float(total) = acc {
        acc = Value::Float(put_back(total, lost));
    }
    Ok(acc)
}

/// `+` — numeric add, string concat, or list concat.
fn add(l: &Value, r: &Value) -> Result<Value, String> {
    match (l, r) {
        (Value::Str(x), Value::Str(y)) => Ok(Value::Str(format!("{x}{y}"))),
        (Value::List(x), Value::List(y)) => {
            let mut v = x.borrow().clone();
            v.extend(y.borrow().iter().cloned());
            Ok(Value::list(v))
        }
        _ => arith(BinOp::Add, l, r),
    }
}

/// `l OP= r` (`+=`, `*=`, `-=`, `|=`, `&=`, `^=`): the base operator's
/// result, and when `l` is a list or set it takes that result's contents
/// and is the answer, so every other name for it sees the change (CPython's
/// `__iadd__`, `__imul__`, `__ior__`, ...). Numbers and text are plain. The
/// result is computed from both operands first, so `xs += xs` doubles once.
fn in_place(op: BinOp, l: &Value, r: &Value) -> Result<Value, String> {
    let out = apply_bin(op.base(), l, r)?;
    match (l, &out) {
        (Value::List(x), Value::List(y)) => {
            let items = y.borrow().clone();
            *x.borrow_mut() = items;
            Ok(l.clone())
        }
        // (A frozenset never changes: `fs |= x` is a new one, and only the
        // name it is assigned to sees it.)
        (Value::Set(x), Value::Set(y)) if !x.frozen => {
            let items = y.borrow().clone();
            *x.borrow_mut() = items;
            Ok(l.clone())
        }
        (Value::Dict(x), Value::Dict(y)) => {
            let pairs = y.borrow().clone();
            *x.borrow_mut() = pairs;
            Ok(l.clone())
        }
        _ => Ok(out),
    }
}

/// Numeric arithmetic with Python semantics: `/` is always float, `//` floors,
/// `%` follows the divisor's sign, mixed int/float promotes to float.
fn arith(op: BinOp, l: &Value, r: &Value) -> Result<Value, String> {
    let op = op.base(); // an in-place form computes its base operator
    // `set - set` is set difference, not arithmetic.
    if op == BinOp::Sub && matches!((l, r), (Value::Set(_), Value::Set(_))) {
        return set_binop(BinOp::Sub, l, r);
    }
    // `seq * int` / `int * seq` — sequence repetition (str or list, either side).
    if op == BinOp::Mul {
        let rep = |seq: &Value, n: i64| {
            let n = n.max(0) as usize;
            match seq {
                Value::Str(s) => Value::Str(s.repeat(n)),
                Value::List(xs) => {
                    let xs = xs.borrow();
                    Value::list(xs.iter().cloned().cycle().take(xs.len() * n).collect())
                }
                _ => unreachable!("guarded to str/list"),
            }
        };
        match (l, r) {
            (Value::Str(_) | Value::List(_), _) if as_int(r).is_some() => {
                return Ok(rep(l, as_int(r).unwrap()));
            }
            (_, Value::Str(_) | Value::List(_)) if as_int(l).is_some() => {
                return Ok(rep(r, as_int(l).unwrap()));
            }
            _ => {}
        }
    }
    let (x, y) = match (as_num(l), as_num(r)) {
        (Some(x), Some(y)) => (x, y),
        _ => return Err(expected_number_bin(op, l, r)),
    };
    let ints = both_int(l, r);
    match op {
        // The int cases go through `int_result`, which enforces the same 32-bit
        // range the compiled backends do. The interpreter computes in f64 and
        // would otherwise happily return 1000000000000 for a program that traps
        // when compiled — the Stepper must not show an answer the run cannot
        // produce.
        BinOp::Add | BinOp::IAdd => int_result(x + y, ints),
        BinOp::Sub => int_result(x - y, ints),
        BinOp::Mul => int_result(x * y, ints),
        BinOp::Div => {
            if y == 0.0 {
                return Err(crate::messages::ZERO_DIVISION.text.into());
            }
            Ok(Value::Float(x / y)) // true division is always float
        }
        BinOp::FloorDiv => {
            if y == 0.0 {
                return Err(crate::messages::ZERO_DIVISION.text.into());
            }
            // Range-checked like + - *: -2147483648 // -1 leaves the 32-bit
            // range, and both compiled backends raise there.
            int_result((x / y).floor(), ints)
        }
        BinOp::Mod => {
            if y == 0.0 {
                return Err(crate::messages::ZERO_DIVISION.text.into());
            }
            // Python modulo: result takes the divisor's sign.
            Ok(num_result(x - (x / y).floor() * y, ints))
        }
        BinOp::Pow => {
            use crate::messages::{POW_COMPLEX, ZERO_DIVISION};
            // int ** non-negative int stays int.
            if ints && y >= 0.0 {
                int_result(crate::crmath::cr_pow(x, y), true)
            } else {
                checked_pow(x, y, &POW_COMPLEX, &ZERO_DIVISION).map(Value::Float)
            }
        }
        _ => unreachable!(),
    }
}

/// Wrap a numeric result as Int when both operands were integral, else Float.
fn num_result(v: f64, ints: bool) -> Value {
    if ints {
        Value::Int(v as i64)
    } else {
        Value::Float(v)
    }
}

/// Whole numbers are 32-bit on the compiled backends, so the interpreter has to
/// refuse the same values they refuse, in the same words: the message table's
/// `arith.int-overflow`, as `$raise_overflow` and `p2w_overflow` use it.
fn int_result(v: f64, ints: bool) -> Result<Value, String> {
    if ints && (v > i32::MAX as f64 || v < i32::MIN as f64) {
        return Err(crate::messages::INT_OVERFLOW.text.to_string());
    }
    Ok(num_result(v, ints))
}

/// A float toward zero as a whole number, as `int()` gives it: the compiled
/// backends' `$f_to_i` and `float_to_int`.
fn float_to_int(x: f64) -> Result<Value, String> {
    if x.is_nan() {
        return Err(crate::messages::INT_FROM_NAN.text.into());
    }
    if x.is_infinite() {
        return Err(crate::messages::INT_FROM_INFINITY.text.into());
    }
    int_result(x.trunc(), true)
}

/// `x` to the power `y`, or CPython's error: `no_answer` for a negative number
/// to a fractional power, `pole` for zero to a negative one.
fn checked_pow(
    x: f64,
    y: f64,
    no_answer: &crate::messages::Msg,
    pole: &crate::messages::Msg,
) -> Result<f64, String> {
    let r = crate::crmath::cr_pow(x, y);
    if r.is_nan() && !x.is_nan() && !y.is_nan() {
        return Err(no_answer.text.into());
    }
    if r.is_infinite() && x.is_finite() && y.is_finite() {
        let m = if x == 0.0 {
            pole
        } else {
            &crate::messages::MATH_RANGE
        };
        return Err(m.text.into());
    }
    Ok(r)
}

/// `int(<str>)` with the value model's range: a number outside i32 is an
/// OverflowError (matching both compiled backends), junk is a ValueError.
fn parse_int_str(s: &str) -> Result<Value, String> {
    match s.trim().parse::<i64>() {
        Ok(n) if (i32::MIN as i64..=i32::MAX as i64).contains(&n) => Ok(Value::Int(n)),
        Ok(_) => Err(crate::messages::INT_OVERFLOW.text.into()),
        Err(_) => {
            // An all-digit string that overflows even i64 is still an
            // overflow, not junk.
            let t = s.trim();
            let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                Err(crate::messages::INT_OVERFLOW.text.into())
            } else {
                Err(fill_msg(&crate::messages::VALUE_INT_PARSE, &[("text", s)]))
            }
        }
    }
}

/// Format-fill a table message (`crate::messages`): each `{slot}` replaced.
fn fill_msg(m: &crate::messages::Msg, vals: &[(&str, &str)]) -> String {
    let mut out = m.text.to_string();
    for (k, v) in vals {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

/// The type label the COMPILED backends print: instances report their class
/// name, everything else its type name.
fn type_label(v: &Value) -> String {
    match v {
        Value::Object(o) => crate::modules::display_name(&o.class).to_string(),
        Value::Iter(it) => it.borrow().name.to_string(),
        _ => type_name(v).to_string(),
    }
}

/// The compiled backends' wrong-type-in-numeric-context error.
/// A list or tuple index that isn't a whole number (`a[0, 1]` on a list of
/// lists): CPython's words.
fn index_not_int(target: &Value, index: &Value) -> String {
    fill_msg(
        &crate::messages::TYPE_INDEX_NOT_INT,
        &[("seq", &type_label(target)), ("type", &type_label(index))],
    )
}

fn expected_number(v: &Value) -> String {
    fill_msg(
        &crate::messages::TYPE_EXPECTED_NUMBER,
        &[("type", &type_label(v))],
    )
}

/// Same, for a binary op — mirroring the compiled blame order: `+` blames the
/// string operand (the string is the odd one out in a numeric context);
/// everything else blames left-to-right.
/// CPython's TypeError for an `@` neither operand supports.
fn matmul_unsupported(l: &Value, r: &Value) -> String {
    fill_msg(
        &crate::messages::TYPE_UNSUPPORTED_OPERAND,
        &[
            ("op", "@"),
            ("left", &type_label(l)),
            ("right", &type_label(r)),
        ],
    )
}

fn expected_number_bin(op: BinOp, l: &Value, r: &Value) -> String {
    let op = op.base(); // an in-place form computes its base operator
    let (lstr, rstr) = (matches!(l, Value::Str(_)), matches!(r, Value::Str(_)));
    let blame = if matches!(op, BinOp::Add | BinOp::IAdd) && lstr != rstr {
        if lstr { l } else { r }
    } else if as_num(l).is_none() {
        l
    } else {
        r
    };
    expected_number(blame)
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Object(_) => "object",
        Value::File(_) => "file",
        Value::Iter(it) => it.borrow().name,
        Value::Int(_) => "int",
        Value::Float(_) => "float",
        Value::Bool(_) => "bool",
        Value::Str(_) => "str",
        Value::List(_) => "list",
        Value::Tuple(_) => "tuple",
        Value::Set(s) if s.frozen => "frozenset",
        Value::Set(_) => "set",
        Value::Dict(_) => "dict",
        Value::None => "NoneType",
    }
}

/// The error line for `raise Class(message)`, as CPython's traceback ends:
/// `Class: message`, or just `Class` when the message is empty. `message` is
/// already `str()` of the argument (`repr()` for KeyError; see the parser).
fn raised(class: &str, message: &Value) -> String {
    let m = message.py_str();
    if m.is_empty() {
        class.to_string()
    } else {
        format!("{class}: {m}")
    }
}

fn describe_stmt(k: &StmtKind) -> &'static str {
    match k {
        StmtKind::Def { .. } => "defining a function",
        StmtKind::Return(_) => "`return`",
        StmtKind::Raise { .. } | StmtKind::Reraise => "`raise`",
        StmtKind::Try { .. } | StmtKind::TryFinally { .. } => "`try`",
        StmtKind::ClassDef { .. } => "classes",
        StmtKind::SetAttr { .. } => "attribute assignment",
        StmtKind::UnpackAssign { .. } => "tuple unpacking",
        StmtKind::Import(_) => "`import`",
        _ => "this statement",
    }
}

fn describe_expr(k: &ExprKind) -> &'static str {
    match k {
        ExprKind::Tuple(_) => "tuples",
        ExprKind::Slice { .. } => "slicing",
        ExprKind::Attr(..) => "attribute access",
        _ => "this expression",
    }
}

// --- Comprehensions, shared by both step modes ------------------------------
//
// A comprehension's loop names are its own, as in CPython: a name bound by
// its `for` is restored (or removed) when it ends, so `n` in
// `[n * n for n in xs]` never changes an outer `n`. There is no frame of its
// own on the call stack, as in CPython 3.12 (PEP 709). Clauses run in order,
// the element last: `[f(n) for n in xs if n]` runs the `for`, then the `if`,
// then `f(n)`.

#[derive(Clone, Copy)]
enum CompKind {
    List,
    Set,
    Dict,
}

/// A comprehension's parts. `elems` is the element, or a dict's key and
/// value (evaluated in that order).
struct CompSpec {
    kind: CompKind,
    elems: Vec<Expr>,
    clauses: Vec<crate::ast::CompClause>,
}

impl CompSpec {
    fn of(e: &Expr) -> CompSpec {
        match &e.kind {
            ExprKind::ListComp { element, clauses } => CompSpec {
                kind: CompKind::List,
                elems: vec![(**element).clone()],
                clauses: clauses.clone(),
            },
            ExprKind::SetComp { element, clauses } => CompSpec {
                kind: CompKind::Set,
                elems: vec![(**element).clone()],
                clauses: clauses.clone(),
            },
            ExprKind::DictComp {
                key,
                value,
                clauses,
            } => CompSpec {
                kind: CompKind::Dict,
                elems: vec![(**key).clone(), (**value).clone()],
                clauses: clauses.clone(),
            },
            _ => unreachable!("CompSpec::of a comprehension"),
        }
    }

    /// The names its `for` clauses bind, and what each was before.
    fn save(&self, scope: &HashMap<String, Value>) -> Vec<(String, Option<Value>)> {
        let mut saved: Vec<(String, Option<Value>)> = Vec::new();
        for c in &self.clauses {
            if let crate::ast::CompClause::For { vars, .. } = c {
                for v in vars {
                    if !saved.iter().any(|(n, _)| n == v) {
                        saved.push((v.clone(), scope.get(v).cloned()));
                    }
                }
            }
        }
        saved
    }

    /// What it built from the collected elements (a dict's come in pairs).
    fn build(&self, acc: Vec<Value>) -> Result<Value, String> {
        match self.kind {
            CompKind::List => Ok(Value::list(acc)),
            CompKind::Set => make_set(&Value::list(acc)),
            CompKind::Dict => {
                let mut pairs: Vec<(Value, Value)> = Vec::new();
                let mut it = acc.into_iter();
                while let (Some(k), Some(v)) = (it.next(), it.next()) {
                    pairs.push((k, v));
                }
                build_dict(pairs)
            }
        }
    }
}

fn comp_restore(scope: &mut HashMap<String, Value>, saved: Vec<(String, Option<Value>)>) {
    for (name, before) in saved {
        match before {
            Some(v) => {
                scope.insert(name, v);
            }
            None => {
                scope.remove(&name);
            }
        }
    }
}

/// The items a comprehension's `for` walks. An instance's own `__iter__`
/// is a call: the call-stack mode makes it before coming here, and the
/// step-over mode has no instances.
fn comp_items(v: &Value) -> Result<Vec<Value>, String> {
    match v {
        Value::Iter(_)
        | Value::List(_)
        | Value::Set(_)
        | Value::Tuple(_)
        | Value::Str(_)
        | Value::Dict(_) => to_elements(v),
        other => Err(fill_msg(
            &crate::messages::TYPE_FOR_NOT_ITERABLE,
            &[("type", &type_label(other))],
        )),
    }
}

/// Bind a `for` clause's names to one item: `for n in ...` or
/// `for a, b in ...`.
fn comp_bind(
    scope: &mut HashMap<String, Value>,
    vars: &[String],
    item: Value,
) -> Result<(), String> {
    if let [one] = vars {
        scope.insert(one.clone(), item);
        return Ok(());
    }
    let parts = match &item {
        Value::Tuple(x) => x.clone(),
        Value::List(x) => x.borrow().clone(),
        other => {
            return Err(fill_msg(
                &crate::messages::TYPE_OBJ_NOT_ITERABLE,
                &[("type", &type_label(other))],
            ));
        }
    };
    if parts.len() != vars.len() {
        return Err(crate::messages::VALUE_UNPACK_COUNT.text.to_string());
    }
    for (n, v) in vars.iter().zip(parts) {
        scope.insert(n.clone(), v);
    }
    Ok(())
}

// ======================================================================
// CPS VM — an explicit-stack interpreter that can step *into* functions
// and expose a live call stack (the destination from DEBUGGER_ARCHITECTURE.md).
//
// Unlike `Stepper` (a tree-walker that runs calls atomically), this keeps an
// explicit work stack of `Task`s plus an operand stack per call frame, so
// execution can suspend ANYWHERE — including mid-expression at a call — and
// resume. That's what makes true step-into and a call stack possible.
//
// Phase 1 scope: control flow (if/elif/else, while, counted for, break/continue,
// return), user functions (step-into, recursion, default args), arithmetic /
// comparison / and-or / unary, names with a global read-fallback, print, and a
// few builtins. Lists/dicts/indexing/methods/for-each come in Phase 2; they stop
// with a friendly message for now. The atomic `Stepper` stays the IDE engine
// until this reaches parity.
// ======================================================================

/// `f(a, dx=0.5)` as positional arguments: each keyword goes to its
/// parameter's position, and a parameter skipped before the last one given
/// takes its default (literal, as `eval_const` requires). The compiler has
/// already refused unknown or repeated keywords; these errors only guard.
fn keywords_to_positions(name: &str, f: &VmFunc, args: &[Expr]) -> Result<Vec<Expr>, String> {
    let mut slots: Vec<Option<Expr>> = vec![None; f.params.len()];
    let mut next = 0;
    for a in args {
        let at = match &a.kind {
            ExprKind::Kwarg(k, _) => f
                .params
                .iter()
                .position(|p| p == k)
                .ok_or_else(|| format!("{name}() got an unexpected keyword argument '{k}'"))?,
            _ => {
                next += 1;
                next - 1
            }
        };
        let value = match &a.kind {
            ExprKind::Kwarg(_, v) => (**v).clone(),
            _ => a.clone(),
        };
        match slots.get_mut(at) {
            Some(slot @ None) => *slot = Some(value),
            _ => return Err(format!("{name}() got multiple values for an argument")),
        }
    }
    let last = slots.iter().rposition(Option::is_some).map_or(0, |i| i + 1);
    let first_default = f.params.len() - f.defaults.len();
    let mut out = Vec::with_capacity(last);
    for (i, slot) in slots.into_iter().take(last).enumerate() {
        match slot {
            Some(e) => out.push(e),
            None if i >= first_default => out.push(f.defaults[i - first_default].clone()),
            None => {
                return Err(format!(
                    "{name}() missing required argument: '{}'",
                    f.params[i]
                ));
            }
        }
    }
    Ok(out)
}

/// A captured user function for the VM.
#[derive(Clone)]
struct VmFunc {
    params: Vec<String>,
    defaults: Vec<Expr>,
    body: Rc<Vec<Stmt>>,
}

/// Normalized `if`/`elif`/`else`: ordered branches, each `(condition, body)`
/// with `None` condition meaning the `else`.
type Branches = Rc<Vec<(Option<Expr>, Rc<Vec<Stmt>>)>>;

/// An error a `try` can catch, on its way out or being handled.
#[derive(Clone)]
struct Caught {
    /// Its number in `messages::CLASSES`.
    class: usize,
    /// `Class: message`, as it is printed if nothing catches it.
    text: String,
    /// The line that raised it, whatever raises it again.
    line: Option<usize>,
}

impl Caught {
    /// What `print(e)` shows.
    fn message(&self) -> &str {
        self.text.split_once(": ").map_or("", |(_, m)| m)
    }
}

/// The class of an error from its text, if `except` can catch it: not what
/// the subset refuses, nor the debugger's own limits (docs/EXCEPTIONS.md,
/// "The layers").
fn catchable_class(text: &str) -> Option<usize> {
    let name = match text.split(':').next().unwrap_or("") {
        "UnboundLocalError" => "NameError", // its child in CPython
        name => name,
    };
    let fatal = crate::messages::ALL
        .iter()
        .any(|m| !m.catchable && crate::kid_messages::match_template(m.text, text).is_some());
    if fatal {
        return None;
    }
    crate::messages::class_number(name)
}

/// The `except` clauses and `else` of a `try`.
struct Clauses {
    handlers: Vec<(Vec<String>, Rc<Vec<Stmt>>)>,
    else_body: Rc<Vec<Stmt>>,
}

/// Where a `finally` goes when it is done.
enum After {
    Nothing,
    Raise(Caught),
    Break,
    Continue,
    Return(Value),
}

/// What a walk along a list or tuple, comparing each item with one value,
/// is for.
enum EqGoal {
    /// `v in xs` (`negate`: `v not in xs`).
    In { negate: bool },
    /// `xs.index(v)`.
    Index,
    /// `xs.count(v)`.
    Count,
    /// `xs.remove(v)`, from this list.
    Remove(Rc<std::cell::RefCell<Vec<Value>>>),
    /// Where the first equal item is, or -1.
    Find,
}

/// Where a `Task::Canon` is with the key it is on.
enum CanonStage {
    /// Start the next key.
    Next,
    /// Call `__hash__` on each instance in the key (`waiting`: pop the last
    /// answer), then look for an equal key already held.
    Hash { waiting: bool },
    /// Pop where the equal key is.
    Found,
}

/// Where a finished `Task::Canon` puts its keys.
enum CanonThen {
    /// One key: the operand `depth` below the top.
    Key { depth: usize },
    /// The keys of the `n` key-value pairs on top of the operand stack.
    DictPairs(usize),
    /// The operand on top becomes a list of the keys.
    Items,
    /// The operand `depth` below the top, a whole set, dict, list or tuple
    /// of keys, becomes one holding these keys: a dict keeps its values,
    /// the others become a set. `hashed`: the keys came out of a set or
    /// dict, which doesn't ask for their hashes again.
    Whole { depth: usize, hashed: bool },
    /// A comprehension's collected elements (`dict`: every other one).
    Acc {
        acc: Rc<std::cell::RefCell<Vec<Value>>>,
        dict: bool,
    },
}

/// The instances a key is made of: itself, or those inside a tuple.
fn key_objects(v: &Value, out: &mut Vec<Value>) {
    match v {
        Value::Object(_) => out.push(v.clone()),
        Value::Tuple(items) => items.iter().for_each(|x| key_objects(x, out)),
        _ => {}
    }
}

/// Whether `recv.method(x)` is a set method that walks `x`, handed an
/// instance: its `__iter__` has to run first.
fn walks_an_instance(recv: &Value, method: &str, args: &[Value]) -> bool {
    matches!(recv, Value::Set(_))
        && matches!(args, [Value::Object(_)])
        && matches!(
            method,
            "union"
                | "intersection"
                | "difference"
                | "symmetric_difference"
                | "issubset"
                | "issuperset"
                | "isdisjoint"
                | "update"
                | "intersection_update"
                | "difference_update"
                | "symmetric_difference_update"
        )
}

/// A dict's keys or a set's items.
fn held_keys(v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::Dict(d) => Some(d.borrow().iter().map(|(k, _)| k.clone()).collect()),
        Value::Set(items) => Some(items.borrow().clone()),
        _ => None,
    }
}

/// The comparisons `a == b` comes down to, in the order CPython makes them:
/// lists and tuples pair their items up, dicts the values under each key,
/// anything else is one comparison.
/// `None` is a pair of different lengths, which is unequal on the spot.
fn eq_steps(a: &Value, b: &Value, out: &mut Vec<Option<(Value, Value)>>) {
    let mut pair_up = |x: &[Value], y: &[Value]| {
        if x.len() != y.len() {
            out.push(None);
        } else {
            for (p, q) in x.iter().zip(y) {
                eq_steps(p, q, out);
            }
        }
    };
    match (a, b) {
        (Value::List(x), Value::List(y)) => pair_up(&x.borrow(), &y.borrow()),
        (Value::Tuple(x), Value::Tuple(y)) => pair_up(x, y),
        // (Keys that are instances were matched up before this: `whole_keys`.)
        (Value::Dict(x), Value::Dict(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            if x.len() != y.len() {
                out.push(None);
                return;
            }
            for (k, v) in x.iter() {
                match y.iter().find(|(yk, _)| py_eq(yk, k)) {
                    Some((_, w)) => eq_steps(v, w, out),
                    None => out.push(None),
                }
            }
        }
        _ => out.push(Some((a.clone(), b.clone()))),
    }
}

/// One unit of pending work on a frame's continuation stack. Popped from the
/// back (top). Expression tasks push their result onto the operand stack.
enum Task {
    /// `a == b` where a list or tuple holds an instance with its own
    /// `__eq__`: when `waiting`, pop one comparison's answer (False ends
    /// it); then make comparison `idx`. Pushes a bool.
    EqAll {
        steps: Rc<Vec<Option<(Value, Value)>>>,
        idx: usize,
        waiting: bool,
    },
    /// Compare each of `items` with `needle`, `item == needle`, until
    /// `goal` is settled: when `waiting`, pop the answer for item `idx - 1`.
    EqSearch {
        items: Rc<Vec<Value>>,
        needle: Value,
        idx: usize,
        goal: EqGoal,
        found: i64,
        waiting: bool,
    },
    /// Ask the instances among `new` keys what a dict or set asks, as
    /// frames: each one's `__hash__` (a class with `__eq__` and no
    /// `__hash__` has one that raises, see hashing.rs), then `==` against
    /// the keys already `held`. A key equal to a held one is swapped for
    /// it, so the task underneath, which matches instances by identity,
    /// finds it. Then `then` puts the keys back for that task.
    Canon {
        new: Rc<Vec<Value>>,
        held: Vec<Value>,
        out: Vec<Value>,
        to_hash: Vec<Value>,
        stage: CanonStage,
        then: CanonThen,
    },
    /// Pop the reverse flag (if the call gave one) then the sequence of
    /// `sorted(seq, key=...)`.
    SortedByKey {
        key: String,
        has_reverse: bool,
    },
    /// Call `key` on each item in turn (when `waiting`, pop the last
    /// answer), then push the items ordered by those answers.
    SortKeys {
        key: String,
        items: Rc<Vec<Value>>,
        keys: Vec<Value>,
        reverse: bool,
        waiting: bool,
    },
    /// A comprehension from clause `ci` on, for the names bound so far;
    /// past the last clause, evaluate the element into `acc`.
    CompClause {
        spec: Rc<CompSpec>,
        ci: usize,
        acc: Rc<std::cell::RefCell<Vec<Value>>>,
    },
    /// Pop the iterable of `for` clause `ci` and walk it.
    CompFor {
        spec: Rc<CompSpec>,
        ci: usize,
        acc: Rc<std::cell::RefCell<Vec<Value>>>,
    },
    /// Pop what an instance's __iter__ returned for `for` clause `ci`; it
    /// must be an iterator. Then walk it.
    CompForIterResult {
        spec: Rc<CompSpec>,
        ci: usize,
        acc: Rc<std::cell::RefCell<Vec<Value>>>,
        owner_type: String,
    },
    /// A live `for` clause: bind item `idx`, then the clauses after it.
    CompForNext {
        spec: Rc<CompSpec>,
        ci: usize,
        acc: Rc<std::cell::RefCell<Vec<Value>>>,
        items: Rc<Vec<Value>>,
        idx: usize,
    },
    /// Pop an `if` clause's condition; go on only if it holds.
    CompIf {
        spec: Rc<CompSpec>,
        ci: usize,
        acc: Rc<std::cell::RefCell<Vec<Value>>>,
    },
    /// Pop the element (a dict's key and value) into `acc`.
    CompAppend {
        spec: Rc<CompSpec>,
        acc: Rc<std::cell::RefCell<Vec<Value>>>,
    },
    /// Put back the names it bound; push what it built.
    CompFinish {
        spec: Rc<CompSpec>,
        acc: Rc<std::cell::RefCell<Vec<Value>>>,
        saved: Vec<(String, Option<Value>)>,
    },
    /// Statement iterator over a block; `idx < len` is a step boundary.
    Next(Rc<Vec<Stmt>>, usize),
    Eval(Rc<Expr>),
    /// `isinstance(x, kinds)`: pops `x`, pushes the bool. The kinds were
    /// resolved when the call was queued (`builtins::isinstance_kinds`).
    IsInstance(Vec<crate::builtins::IsKind>),
    /// After a `__float__` frame returns: its result must be a float.
    FloatResult,
    /// `raise Class(...)`: pops the message (a string) and stops with it.
    Raise(String),
    Bin(BinOp),
    Unary(UnOp),
    /// Short-circuit `and`/`or`: inspect the operand on top, maybe eval the rhs.
    AndThen(Rc<Expr>),
    OrElse(Rc<Expr>),
    /// Conditional expression: pop the condition, eval `then` or `orelse`.
    Ternary(Rc<Expr>, Rc<Expr>),
    /// Pop a value and bind it to a name in the current scope.
    Store(String),
    /// Push an already-known value — for stitching a pre-resolved value
    /// into an operand-stack sequence built from other, still-pending
    /// `Eval` tasks (see `Task::Unpack`'s index-target case).
    Push(Value),
    /// Pop an iterable value, then assign its elements to these targets
    /// (one each). A `Name` target binds directly; anything else (e.g. an
    /// `Index` target, for `a[i], a[j] = a[j], a[i]`) schedules its own
    /// `obj`/`index` evaluation followed by `StoreIndex`, exactly like a
    /// single `target[index] = value` statement would.
    Unpack(Vec<Expr>),
    /// Pop the reverse flag then the sequence; push `sorted(seq, reverse=…)`.
    SortedKw,
    /// Pop one argument; push `math.<func>(arg)`.
    MathCall(String, usize),
    /// A host-module call: (module, function, argument count).
    HostCall(&'static str, String, usize),
    /// `random.<fn>` with N evaluated args (shuffle-on-a-variable is handled
    /// at dispatch, where the scope is reachable).
    RandomCall(String, usize),
    /// Pop `n` values and print them (space-joined + newline).
    Print(usize),
    /// Print the values left, the next one last; true for the first.
    PrintRest(Vec<Value>, bool),
    /// Pop a value ready for display and write it.
    WriteTop,
    /// Discard the top operand (an expression statement's result).
    Pop,
    /// Pop `argc` args and call `name` (user function -> new frame; else builtin).
    Call(String, usize),
    /// `if`/`elif`/`else` as a normalized branch list; decides which to run.
    IfChain(Branches, usize),
    /// Pop a bool: branch `idx` taken if true, else fall through to the next.
    IfTest(Branches, usize),
    /// `while`: (re)evaluate the condition, then decide.
    WhileHead(Rc<Expr>, Rc<Vec<Stmt>>),
    WhileTest(Rc<Expr>, Rc<Vec<Stmt>>),
    /// Pop start/end/step and start a counted loop.
    ForSetup(String, Rc<Vec<Stmt>>),
    /// A live counted loop (also the break/continue marker).
    ForHead {
        var: String,
        next: i64,
        stop: i64,
        step: i64,
        body: Rc<Vec<Stmt>>,
    },
    Break,
    Continue,
    Return,
    /// Below a `try` body: an error in it looks for its clause here, and the
    /// operands above this many are dropped. Reached when the body ends.
    Try(Rc<Clauses>, usize),
    /// Below a clause's body: the error it is handling.
    Handling(Caught),
    /// Below a `try` body with a `finally`, which every way out runs.
    Finally(Rc<Vec<Stmt>>, usize),
    /// Below that `finally`: carry on to where the body was going.
    AfterFinally(After),
    /// Pop `n` values and build a list.
    BuildList(usize),
    /// Pop `n` values and build a tuple.
    BuildTuple(usize),
    /// Pop `2n` values (key/value interleaved) and build a dict.
    BuildDict(usize),
    /// Pop index then target; push `target[index]`.
    IndexGet,
    /// Pop the present bounds (step, stop, start — only those flagged true) then
    /// the target; push `target[start:stop:step]`.
    Slice(bool, bool, bool),
    /// Pop `argc` args and call `name.method(...)` on a list variable.
    MethodOnName(String, String, usize),
    /// Pop the iterable value and start a for-each loop.
    ForEachSetup(String, Rc<Vec<Stmt>>),
    /// Pop what an instance's __iter__ returned (the loop's own instance
    /// underneath it is gone); it must be an iterator — then loop over it.
    ForEachIterResult(String, Rc<Vec<Stmt>>, String),
    /// A live for-each over an iterator: one item per pass, taken from the
    /// shared iterator (so after a `break`, `next()` goes on from there).
    ForEachIter {
        var: String,
        it: Value,
        body: Rc<Vec<Stmt>>,
    },
    /// Pop what an instance's __iter__ returned for `iter(x)`; check it.
    IterResult(String),
    /// A builtin that walks an iterable got an instance at `pos`: pop what
    /// its __iter__ returned, put its items there, and call `name` again.
    IterArgThen {
        name: String,
        args: Vec<Value>,
        pos: usize,
        owner_type: String,
    },
    /// A live for-each loop (also a break/continue marker). For a list,
    /// `items` IS the list, read afresh at every step, so a body that
    /// appends to or pops from it changes how many times the loop runs, as
    /// in CPython. Other iterables are copied when the loop starts.
    ForEachHead {
        var: String,
        items: Rc<std::cell::RefCell<Vec<Value>>>,
        idx: usize,
        body: Rc<Vec<Stmt>>,
    },
    /// Pop value, then index, then target; assign `target[index] = value`.
    /// `target` is evaluated like any other expression (so `obj.attr[i] = v`
    /// mutates through the SAME `Rc`-shared container the attribute holds,
    /// not a scope slot) — no restriction to a bare name.
    StoreIndex,
    /// Pop the (discarded) __init__ return and push the constructed instance.
    ReplaceTop(Value),
    /// Pop an instance; push its attribute's value.
    AttrGet(String),
    /// Pop value then instance; store the attribute.
    StoreAttr(String),
    /// Pop a value; an instance becomes its __str__/__repr__ (frame call) or
    /// default display string; a container holding instances becomes its
    /// text with each one's __repr__ (ReprOf + AssembleRepr) — everything
    /// else passes through untouched.
    ToDisplay,
    /// Push this instance's repr text: its __repr__ (a frame call), else
    /// the default `<Name object>`.
    ReprOf(Value),
    /// Pop the `n` repr texts ReprOf pushed and push the container's repr
    /// with them in place of its instances.
    AssembleRepr(Value, usize),
    /// Pop `argc` args then the receiver VALUE; dispatch a method on an
    /// instance (non-Name receivers — Name receivers use MethodOnName).
    CallMethodValue(String, usize),
    /// Pop `argc` args; call `owner.method` with the current frame's `self`
    /// (the compile-time-resolved `super().method(...)`).
    CallSuper(String, String, usize),
    /// Pop `argc` args then the base instance; call `method` on its ATTRIBUTE
    /// (`self.tricks.append(..)`): an instance attribute dispatches a frame,
    /// a container attribute mutates in place inside the attrs cell.
    CallMethodOnAttr(String, String, usize),
    /// Pop a value; store it as class `0`'s class variable `1`
    /// (`Counter.count = v` — resolved to the owning class at lowering).
    StoreClassVar(String, String),
}

impl Clauses {
    /// The body of the first clause that catches `e`.
    fn clause_for(&self, e: &Caught) -> Option<Rc<Vec<Stmt>>> {
        self.handlers
            .iter()
            .find(|(classes, _)| {
                classes.iter().any(|c| {
                    crate::messages::class_number(c).is_some_and(|n| {
                        (n..=n + crate::messages::CLASSES[n].below).contains(&e.class)
                    })
                })
            })
            .map(|(_, body)| body.clone())
    }
}

impl Task {
    /// Loop markers that `break`/`continue` unwind to.
    fn is_loop(&self) -> bool {
        matches!(
            self,
            Task::WhileHead(..)
                | Task::ForHead { .. }
                | Task::ForEachHead { .. }
                | Task::ForEachIter { .. }
        )
    }
}

/// A class as the debugger sees it: its base and directly-defined methods.
struct VmClass {
    base: Option<String>,
    methods: HashMap<String, VmFunc>,
    /// Class variables (evaluated at the class statement, like function
    /// defaults — simple constants). Instance attrs shadow these.
    class_vars: HashMap<String, Value>,
}

/// One call frame: its own continuation + operand stacks and local scope.
struct VmFrame {
    /// Display name for the call stack ("<module>" for the top level).
    func: String,
    work: Vec<Task>,
    operands: Vec<Value>,
    scope: HashMap<String, Value>,
    line: usize,
    /// The class whose method body this frame runs (None elsewhere) —
    /// `super()` resolves from this class's base at the call site.
    class_ctx: Option<String>,
    /// A function frame's own variables (params plus what it assigns, minus
    /// its `global`s). Reading one before it's set is UnboundLocalError, not
    /// a fall back to the module's variable of the same name.
    locals: HashSet<String>,
    /// Names this function declares `global`: assigning one sets the module
    /// frame's variable.
    globals: HashSet<String>,
}

impl VmFrame {
    fn function(
        func: String,
        params: &[String],
        body: Rc<Vec<Stmt>>,
        scope: HashMap<String, Value>,
        class_ctx: Option<String>,
    ) -> Self {
        let line = body.first().map(|s| s.line).unwrap_or(0);
        VmFrame {
            func,
            locals: crate::hoist::function_locals(params, &body)
                .into_iter()
                .collect(),
            globals: crate::hoist::declared_globals(&body).into_iter().collect(),
            work: vec![Task::Next(body, 0)],
            operands: Vec::new(),
            scope,
            line,
            class_ctx,
        }
    }
}

/// The CPS virtual machine. Same public surface as [`Stepper`], plus
/// [`Vm::call_stack`].
pub struct Vm {
    frames: Vec<VmFrame>,
    funcs: HashMap<String, VmFunc>,
    /// Classes registered by executed `class` statements: name -> (base,
    /// directly-defined methods). Lookup walks the base chain (hop-capped).
    classes: HashMap<String, VmClass>,
    /// Each class's fixed attribute set (`attrs::slot_layouts`): Run gives an
    /// object exactly these, so Step refuses a store outside them the same
    /// way, with Run's message.
    attr_sets: HashMap<String, HashSet<String>>,
    output: String,
    status: Status,
    watchpoints: Vec<Watchpoint>,
    watch_hit: Option<(String, String, String)>,
    /// The value most recently returned to a caller during the last step
    /// (cleared at the start of each step) — a teaching cue for "what came back".
    last_return: Option<Value>,
    /// Pre-supplied input lines served to `input()` during stepping (the VM has
    /// no real stdin; the IDE fills this from its input box via `set_stdin`).
    stdin: std::collections::VecDeque<String>,
    /// Pre-staged file content, keyed by the name a program's `open(name)`
    /// call uses — the debugger has no real filesystem underneath any more
    /// than it has real stdin; the embedder supplies what's answerable via
    /// `set_files` (a lesson's bundled example files, say) before running.
    file_sources: HashMap<String, String>,
    /// Handles created by `open()` so far, indexed by `Value::File`.
    open_files: Vec<VmFile>,
    /// xorshift64* state — the bit-exact mirror of the compiled backend's
    /// $rnd helpers. Seeded 42 like the test hosts' env.seed, so the Vm and
    /// the compiled module produce the SAME sequence under test.
    rnd: u64,
    /// The error being raised again: its first line and class, which its text
    /// can't say.
    again: Option<Caught>,
    /// Set by a finished `Task::Canon` for the one task after it: its keys
    /// have been asked, so it goes ahead instead of asking again.
    keys_ready: bool,
}

impl Vm {
    pub fn new(source: &str) -> Result<Vm, CompileError> {
        let tokens = crate::lexer::lex(source)?;
        let program = crate::parser::parse(&tokens)?;
        // Closure-convert like the compiler, so a nested function that captures
        // steps the same way it Runs (and a bad capture errors identically).
        let mut program = crate::hoist::hoist_nested_functions(program, source)?;
        crate::fnval::resolve(&mut program)?; // same first-class-function desugar Run gets
        crate::check::gate(&program)?; // Step refuses what Run refuses
        let attr_sets = crate::attrs::slot_layouts(&program)
            .into_iter()
            .map(|(class, slots)| (class, slots.into_iter().collect()))
            .collect();
        let module = VmFrame {
            func: "<module>".to_string(),
            work: vec![Task::Next(Rc::new(program), 0)],
            operands: Vec::new(),
            scope: HashMap::new(),
            line: 0,
            class_ctx: None,
            locals: HashSet::new(),
            globals: HashSet::new(),
        };
        let mut vm = Vm {
            frames: vec![module],
            funcs: HashMap::new(),
            classes: HashMap::new(),
            attr_sets,
            output: String::new(),
            status: Status::Finished,
            watchpoints: Vec::new(),
            watch_hit: None,
            last_return: None,
            stdin: std::collections::VecDeque::new(),
            file_sources: HashMap::new(),
            open_files: Vec::new(),
            rnd: rnd_seed(42),
            again: None,
            keys_ready: false,
        };
        vm.settle();
        vm.skip_library();
        Ok(vm)
    }

    /// Is the Vm about to run library code: a statement of a spliced module
    /// (`units.py`, `contracts.py`, ...) at the top level, or anything inside
    /// one of their functions or methods? Its line numbers are the library
    /// file's, not the student's, so the Vm never pauses there.
    fn in_library(&self) -> bool {
        let Some(f) = self.frames.last() else {
            return false;
        };
        if crate::modules::is_library_name(&f.func)
            || f.class_ctx
                .as_deref()
                .is_some_and(crate::modules::is_library_name)
        {
            return true;
        }
        matches!(f.work.last(), Some(Task::Next(stmts, idx))
            if stmts.get(*idx).is_some_and(crate::modules::is_library_stmt))
    }

    /// Run library code through to the next student statement, as one step.
    fn skip_library(&mut self) {
        while self.is_paused() && (self.in_library() || self.in_with_machinery()) {
            self.exec_current_statement();
            self.settle();
        }
    }

    /// Is the next statement one the parser made of a `with`, which the
    /// student never wrote? Not the calls of `__enter__` and `__exit__`.
    fn in_with_machinery(&self) -> bool {
        let Some(Task::Next(stmts, idx)) = self.frames.last().and_then(|f| f.work.last()) else {
            return false;
        };
        stmts.get(*idx).is_some_and(|s| {
            s.span == (0, 0)
                && match &s.kind {
                    StmtKind::Try { .. } | StmtKind::TryFinally { .. } | StmtKind::Reraise => true,
                    StmtKind::Assign(name, e) => {
                        name.starts_with('.')
                            && matches!(e.kind, ExprKind::NoneLit | ExprKind::Bool(_))
                    }
                    _ => false,
                }
        })
    }

    /// The line to blame for an error: the innermost frame that is the
    /// student's own, so an error raised inside library code (a contract's
    /// AssertionError, a unit's TypeError) points at the student's call.
    fn student_line(&self) -> Option<usize> {
        self.frames
            .iter()
            .rev()
            .find(|f| {
                !crate::modules::is_library_name(&f.func)
                    && !f
                        .class_ctx
                        .as_deref()
                        .is_some_and(crate::modules::is_library_name)
            })
            .map(|f| f.line)
    }

    /// Provide input lines for `input()` during debugging (one per line), so a
    /// student can step through an activity that reads input. The IDE calls this
    /// with its input box.
    pub fn set_stdin(&mut self, s: &str) {
        self.stdin = s.lines().map(|l| l.to_string()).collect();
    }

    /// Provide file content a program's `open(name)` may read, keyed by the
    /// name it opens — a lesson's bundled example files, say. Files not
    /// listed here are not openable (same shape as `set_stdin`: the debugger
    /// has no real filesystem, only what's staged before running).
    pub fn set_files(&mut self, files: HashMap<String, String>) {
        self.file_sources = files;
    }

    pub fn output(&self) -> &str {
        &self.output
    }
    pub fn status(&self) -> &Status {
        &self.status
    }
    pub fn is_paused(&self) -> bool {
        matches!(self.status, Status::Paused { .. })
    }
    pub fn current_line(&self) -> Option<usize> {
        match self.status {
            Status::Paused { line } => Some(line),
            _ => None,
        }
    }

    /// The call stack, innermost first: `(function name, current line)`.
    pub fn call_stack(&self) -> Vec<(String, usize)> {
        self.frames
            .iter()
            .rev()
            .map(|f| (f.func.clone(), f.line))
            .collect()
    }

    /// Variables in the current (innermost) frame, sorted, sans temporaries.
    pub fn variables(&self) -> Vec<(String, String)> {
        self.variables_at(0).unwrap_or_default()
    }

    /// Evaluate a watch expression against the current frame (read-only; no calls
    /// in Phase 1). Returns its repr.
    pub fn eval_watch(&self, src: &str) -> Result<String, String> {
        let tokens = crate::lexer::lex(src).map_err(|e| e.to_string())?;
        let expr = crate::parser::parse_expression(&tokens).map_err(|e| e.to_string())?;
        self.watch_eval(&expr).map(|v| v.py_repr())
    }

    pub fn set_watchpoints(&mut self, srcs: &[String]) {
        self.watch_hit = None;
        self.watchpoints = srcs
            .iter()
            .filter_map(|s| {
                let toks = crate::lexer::lex(s).ok()?;
                let expr = crate::parser::parse_expression(&toks).ok()?;
                let last = self.watch_eval(&expr).ok().map(|v| v.py_repr());
                Some(Watchpoint {
                    src: s.clone(),
                    expr,
                    last,
                })
            })
            .collect();
    }

    pub fn watch_hit(&self) -> Option<(String, String, String)> {
        self.watch_hit.clone()
    }

    /// Execute one statement, stepping *into* any function it calls.
    pub fn step(&mut self) {
        if !self.is_paused() {
            return;
        }
        self.watch_hit = None;
        self.last_return = None;
        self.exec_current_statement();
        self.settle();
        self.skip_library();
        self.check_watchpoints();
    }

    /// The value most recently returned to a caller during the last step, as its
    /// repr (e.g. after Step out / stepping past a `return`).
    pub fn last_return(&self) -> Option<String> {
        self.last_return.as_ref().map(Value::py_repr)
    }

    /// Step *over*: execute the current statement fully — running any functions
    /// it calls to completion — and stop at the next statement in this (or an
    /// outer) frame, rather than descending into the callee.
    pub fn step_over(&mut self) {
        if !self.is_paused() {
            return;
        }
        let depth = self.frames.len();
        self.step();
        while self.is_paused() && self.frames.len() > depth {
            self.step();
        }
    }

    /// Step *out*: run until the current function returns, pausing in the caller.
    /// At the top level this runs to the end.
    pub fn step_out(&mut self) {
        if !self.is_paused() {
            return;
        }
        let depth = self.frames.len();
        while self.is_paused() && self.frames.len() >= depth {
            self.step();
        }
    }

    /// Run until finished, errored, or about to execute a breakpoint line (after
    /// at least one step), or a watchpoint changes.
    pub fn run(&mut self, breakpoints: &[usize]) {
        self.watch_hit = None;
        let mut took = false;
        while self.is_paused() {
            if took
                && let Status::Paused { line } = self.status
                && breakpoints.contains(&line)
            {
                return;
            }
            self.step();
            took = true;
            if self.watch_hit.is_some() {
                return;
            }
        }
    }

    // --- internals --------------------------------------------------------

    fn top(&mut self) -> &mut VmFrame {
        self.frames.last_mut().expect("a frame")
    }

    fn push_op(&mut self, v: Value) {
        self.top().operands.push(v);
    }

    fn pop_op(&mut self) -> Result<Value, String> {
        self.top()
            .operands
            .pop()
            .ok_or_else(|| "internal: operand stack underflow".to_string())
    }

    fn push_task(&mut self, t: Task) {
        self.top().work.push(t);
    }

    /// Is the top frame poised at a statement to run? Returns its line.
    fn boundary_line(&self) -> Option<usize> {
        let f = self.frames.last()?;
        if let Some(Task::Next(stmts, idx)) = f.work.last()
            && *idx < stmts.len()
        {
            return Some(stmts[*idx].line);
        }
        None
    }

    /// Pump tasks until poised at the next statement, finished, or errored.
    fn settle(&mut self) {
        loop {
            if matches!(self.status, Status::Error { .. }) {
                return;
            }
            if let Some(line) = self.boundary_line() {
                // Keep the top frame's line current so the call stack is accurate
                // at the pause point (it otherwise only updates when a statement
                // is consumed).
                if let Some(f) = self.frames.last_mut() {
                    f.line = line;
                }
                self.status = Status::Paused { line };
                return;
            }
            if self.frames.is_empty() {
                self.status = Status::Finished;
                return;
            }
            if let Err(msg) = self.pump_one() {
                self.raise(msg);
            }
        }
    }

    /// Consume the boundary statement: set the line, schedule the continuation,
    /// and expand the statement into tasks.
    fn exec_current_statement(&mut self) {
        let frame = self.top();
        let Some(Task::Next(stmts, idx)) = frame.work.pop() else {
            return; // not at a boundary (shouldn't happen)
        };
        let stmt = stmts[idx].clone();
        frame.line = stmt.line;
        frame.work.push(Task::Next(stmts, idx + 1));
        if let Err(msg) = self.expand_stmt(&stmt) {
            self.raise(msg);
        }
    }

    /// An error: on to the clause or `finally` it reaches first, or, if there
    /// is none, stop with everything as it is, for the student to look at.
    fn raise(&mut self, text: String) {
        let caught = self.again.take().or_else(|| {
            Some(Caught {
                class: catchable_class(&text)?,
                line: self.student_line(),
                text: text.clone(),
            })
        });
        let (line, guarded) = match &caught {
            Some(c) => (c.line, self.first_guard(c)),
            None => (self.student_line(), false),
        };
        match caught {
            Some(c) if guarded => self.unwind(c),
            _ => {
                self.status = Status::Error {
                    line,
                    message: text,
                }
            }
        }
    }

    /// Is there a clause for this error, or any `finally`, around this point?
    fn first_guard(&self, e: &Caught) -> bool {
        self.frames.iter().flat_map(|f| &f.work).any(|t| match t {
            Task::Try(c, _) => c.clause_for(e).is_some(),
            Task::Finally(..) => true,
            _ => false,
        })
    }

    /// Drop the work above the first clause or `finally` for `e`, and run it.
    fn unwind(&mut self, e: Caught) {
        while let Some(frame) = self.frames.last_mut() {
            while let Some(task) = frame.work.pop() {
                match task {
                    Task::Try(clauses, operands) => {
                        if let Some(body) = clauses.clause_for(&e) {
                            frame.operands.truncate(operands);
                            frame.work.push(Task::Handling(e));
                            frame.work.push(Task::Next(body, 0));
                            return;
                        }
                    }
                    Task::Finally(body, operands) => {
                        frame.operands.truncate(operands);
                        frame.work.push(Task::AfterFinally(After::Raise(e)));
                        frame.work.push(Task::Next(body, 0));
                        return;
                    }
                    // A comprehension's names were only borrowed.
                    Task::CompFinish { saved, .. } => comp_restore(&mut frame.scope, saved),
                    _ => {}
                }
            }
            self.frames.pop();
        }
    }

    /// Leave for where `way` goes, if a `finally` is in between: run that
    /// first. `is_end` says where the way out stops looking.
    fn leaves_through_finally(&mut self, is_end: fn(&Task) -> bool) -> Option<Rc<Vec<Stmt>>> {
        let work = &mut self.top().work;
        let at = work
            .iter()
            .rposition(|t| is_end(t) || matches!(t, Task::Finally(..)))?;
        if !matches!(work[at], Task::Finally(..)) {
            return None;
        }
        work.truncate(at + 1);
        match work.pop() {
            Some(Task::Finally(body, _)) => Some(body),
            _ => None,
        }
    }

    /// Push the tasks that carry out one statement.
    fn expand_stmt(&mut self, s: &Stmt) -> Result<(), String> {
        match &s.kind {
            StmtKind::Assign(name, e) | StmtKind::AnnAssign { name, value: e, .. } => {
                self.push_task(Task::Store(name.clone()));
                self.push_task(Task::Eval(Rc::new(e.clone())));
            }
            StmtKind::Expr(e) => {
                if let ExprKind::Call(name, args) = &e.kind
                    && name == "print"
                {
                    self.push_task(Task::Print(args.len()));
                    for a in args.iter().rev() {
                        self.push_task(Task::Eval(Rc::new(a.clone())));
                    }
                } else {
                    self.push_task(Task::Pop);
                    self.push_task(Task::Eval(Rc::new(e.clone())));
                }
            }
            StmtKind::If {
                cond,
                body,
                elifs,
                else_body,
            } => {
                let mut branches: Vec<(Option<Expr>, Rc<Vec<Stmt>>)> =
                    vec![(Some(cond.clone()), Rc::new(body.clone()))];
                for (c, b) in elifs {
                    branches.push((Some(c.clone()), Rc::new(b.clone())));
                }
                if let Some(eb) = else_body {
                    branches.push((None, Rc::new(eb.clone())));
                }
                self.push_task(Task::IfChain(Rc::new(branches), 0));
            }
            StmtKind::While { cond, body } => {
                self.push_task(Task::WhileHead(
                    Rc::new(cond.clone()),
                    Rc::new(body.clone()),
                ));
            }
            StmtKind::For {
                var,
                start,
                end,
                step,
                body,
                ..
            } => {
                self.push_task(Task::ForSetup(var.clone(), Rc::new(body.clone())));
                self.push_task(Task::Eval(Rc::new(step.clone())));
                self.push_task(Task::Eval(Rc::new(end.clone())));
                self.push_task(Task::Eval(Rc::new(start.clone())));
            }
            StmtKind::Break => self.push_task(Task::Break),
            StmtKind::Continue => self.push_task(Task::Continue),
            StmtKind::Pass | StmtKind::Global(_) => {}
            StmtKind::Return(opt) => {
                self.push_task(Task::Return);
                let e = match opt {
                    Some(e) => e.clone(),
                    None => Expr {
                        kind: ExprKind::NoneLit,
                        line: s.line,
                        span: (0, 0),
                        full_span: (0, 0),
                    },
                };
                self.push_task(Task::Eval(Rc::new(e)));
            }
            StmtKind::Reraise => {
                let e = self.handled().ok_or("`raise` outside `except`")?;
                let text = e.text.clone();
                self.again = Some(e);
                return Err(text);
            }
            StmtKind::Try {
                body,
                handlers,
                else_body,
            } => {
                let clauses = Clauses {
                    handlers: handlers
                        .iter()
                        .map(|h| (h.classes.clone(), Rc::new(h.body.clone())))
                        .collect(),
                    else_body: Rc::new(else_body.clone()),
                };
                let operands = self.top().operands.len();
                self.push_task(Task::Try(Rc::new(clauses), operands));
                self.push_task(Task::Next(Rc::new(body.clone()), 0));
            }
            StmtKind::TryFinally { body, finally } => {
                let operands = self.top().operands.len();
                self.push_task(Task::Finally(Rc::new(finally.clone()), operands));
                self.push_task(Task::Next(Rc::new(body.clone()), 0));
            }
            StmtKind::Raise { class, message } => {
                self.push_task(Task::Raise(class.clone()));
                self.push_task(Task::Eval(Rc::new(message.clone())));
            }
            StmtKind::Def {
                name,
                params,
                defaults,
                body,
                ..
            } => {
                self.funcs.insert(
                    name.clone(),
                    VmFunc {
                        params: params.clone(),
                        defaults: defaults.clone(),
                        body: Rc::new(body.clone()),
                    },
                );
            }
            StmtKind::ForEach {
                var,
                iterable,
                body,
            } => {
                self.push_task(Task::ForEachSetup(var.clone(), Rc::new(body.clone())));
                self.push_task(Task::Eval(Rc::new(iterable.clone())));
            }
            StmtKind::SetIndex {
                target,
                index,
                value,
            } => {
                self.push_task(Task::StoreIndex);
                self.push_task(Task::Eval(Rc::new(value.clone())));
                self.push_task(Task::Eval(Rc::new(index.clone())));
                self.push_task(Task::Eval(Rc::new(target.clone())));
            }
            StmtKind::ClassDef {
                name,
                base,
                methods,
                class_vars,
                ..
            } => {
                let mut cvs = HashMap::new();
                for (vname, vexpr) in class_vars {
                    cvs.insert(vname.clone(), eval_const(vexpr)?);
                }
                let mut mm = HashMap::new();
                for m in methods {
                    let allowed = matches!(
                        m.name.as_str(),
                        "__init__"
                            | "__repr__"
                            | "__str__"
                            | "__float__"
                            | "__truediv__"
                            | "__neg__"
                            | "__radd__"
                            | "__rsub__"
                            | "__rmul__"
                            | "__rtruediv__"
                            | "__pow__"
                            | "__rpow__"
                            | "__matmul__"
                            | "__rmatmul__"
                            | "__add__"
                            | "__sub__"
                            | "__mul__"
                            | "__eq__"
                            | "__hash__"
                            | "__ne__"
                            | "__iter__"
                            | "__next__"
                            | "__lt__"
                            | "__le__"
                            | "__gt__"
                            | "__ge__"
                            | "__len__"
                            | "__getitem__"
                            | "__setitem__"
                            // Called via ordinary `.method()` syntax (the `with`
                            // statement desugars to plain MethodCall nodes), so
                            // no special operator-dunder wiring is needed here.
                            | "__enter__"
                            | "__exit__"
                    );
                    if m.name.starts_with("__") && m.name.ends_with("__") && !allowed {
                        return Err(format!(
                            "{} isn't dispatched in the step debugger yet — use Run",
                            m.name
                        ));
                    }
                    if m.params.first().map(String::as_str) != Some("self") {
                        return Err("a method's first parameter must be 'self'".to_string());
                    }
                    mm.insert(
                        m.name.clone(),
                        VmFunc {
                            params: m.params.clone(),
                            defaults: m.defaults.clone(),
                            body: Rc::new(m.body.clone()),
                        },
                    );
                }
                if let Some(b) = base
                    && !self.classes.contains_key(b)
                {
                    return Err(format!("class '{name}' inherits from unknown '{b}'"));
                }
                self.classes.insert(
                    name.clone(),
                    VmClass {
                        base: base.clone(),
                        methods: mm,
                        class_vars: cvs,
                    },
                );
            }
            StmtKind::SetAttr { obj, attr, value } => {
                // Class-name base: write the class variable itself.
                if let ExprKind::Name(cn) = &obj.kind
                    && self.classes.contains_key(cn)
                    && self.lookup(cn).is_none()
                {
                    let mut owner = None;
                    let mut cur = Some(cn.clone());
                    let mut hops = 0;
                    while let Some(cname) = cur {
                        hops += 1;
                        if hops > self.classes.len() + 1 {
                            break;
                        }
                        let Some(c) = self.classes.get(&cname) else {
                            break;
                        };
                        if c.class_vars.contains_key(attr) {
                            owner = Some(cname);
                            break;
                        }
                        cur = c.base.clone();
                    }
                    if owner.is_none() {
                        return Err(format!(
                            "'{attr}' isn't a class variable of '{cn}' — declare it in the class body first"
                        ));
                    }
                    // CPython sets the attribute on the class NAMED, even when
                    // a base defines it: `K.count = 7` gives K its own
                    // `count` and leaves the base's alone. Reads walk the
                    // chain nearest-first, so K and its subclasses see 7.
                    self.push_task(Task::StoreClassVar(cn.clone(), attr.clone()));
                    self.push_task(Task::Eval(Rc::new(value.clone())));
                    return Ok(());
                }
                self.push_task(Task::StoreAttr(attr.clone()));
                self.push_task(Task::Eval(Rc::new(value.clone())));
                self.push_task(Task::Eval(Rc::new(obj.clone())));
            }
            StmtKind::UnpackAssign { targets, value } => {
                // `a, b = value` / `for k, v in …`, and also the swap idiom
                // `a[i], a[j] = a[j], a[i]` — see Task::Unpack for how a
                // non-Name target is handled.
                self.push_task(Task::Unpack(targets.clone()));
                self.push_task(Task::Eval(Rc::new(value.clone())));
            }
            StmtKind::Import(names) => {
                check_import(names)?;
            }
        }
        Ok(())
    }

    /// Execute one task.
    fn pump_one(&mut self) -> Result<(), String> {
        // An empty frame returns None to its caller (implicit fall-off-the-end).
        if self.top().work.is_empty() {
            self.return_value(Value::None);
            return Ok(());
        }
        let task = self.top().work.pop().unwrap();
        let keys_ready = std::mem::take(&mut self.keys_ready);
        match task {
            Task::Next(stmts, idx) => {
                // Only reached for an exhausted block (idx >= len); a live one is
                // a boundary handled by step(). Exhausted -> just drop it.
                debug_assert!(idx >= stmts.len());
            }
            Task::Eval(e) => self.eval_task(&e)?,
            Task::Bin(op) => {
                let r = self.pop_op()?;
                let l = self.pop_op()?;
                if matches!(op, BinOp::Is | BinOp::IsNot) {
                    // Never dunder-dispatched (the parser only allows this
                    // against `None`, and identity against the singleton
                    // doesn't go through `__eq__`): a raw value-shape check.
                    let both_none = matches!(l, Value::None) && matches!(r, Value::None);
                    let is = if op == BinOp::Is {
                        both_none
                    } else {
                        !both_none
                    };
                    self.push_op(Value::Bool(is));
                } else if !keys_ready
                    && matches!(op, BinOp::In | BinOp::NotIn)
                    && let Some(held) = held_keys(&r)
                    && self.keys_ask(std::slice::from_ref(&l), &held)
                {
                    let key = l.clone();
                    self.ask_keys(
                        Task::Bin(op),
                        vec![l, r],
                        vec![key],
                        held,
                        CanonThen::Key { depth: 1 },
                    );
                } else if !keys_ready
                    && matches!(
                        op.base(),
                        BinOp::BitOr
                            | BinOp::BitAnd
                            | BinOp::BitXor
                            | BinOp::Sub
                            | BinOp::Eq
                            | BinOp::Ne
                    )
                    && matches!(
                        (&l, &r),
                        (Value::Set(_), Value::Set(_)) | (Value::Dict(_), Value::Dict(_))
                    )
                    && let Some((new, held, then)) = self.whole_keys(&l, &r, 0)
                {
                    self.ask_keys(Task::Bin(op), vec![l, r], new, held, then);
                } else if matches!(op, BinOp::In | BinOp::NotIn)
                    && matches!(r, Value::List(_) | Value::Tuple(_))
                    && (self.has_own_eq(&l) || self.has_own_eq(&r))
                {
                    self.push_task(Task::EqSearch {
                        items: Rc::new(to_elements(&r)?),
                        needle: l,
                        idx: 0,
                        goal: EqGoal::In {
                            negate: op == BinOp::NotIn,
                        },
                        found: 0,
                        waiting: false,
                    });
                } else if matches!(r, Value::Object(_))
                    || (matches!(l, Value::Object(_)) && !matches!(op, BinOp::In | BinOp::NotIn))
                {
                    // (An instance on the left of `in` is only looked for.)
                    self.bin_dunder(op, l, r)?;
                } else if matches!(op, BinOp::Eq | BinOp::Ne)
                    && (self.has_own_eq(&l) || self.has_own_eq(&r))
                {
                    if op == BinOp::Ne {
                        self.push_task(Task::Unary(UnOp::Not));
                    }
                    self.schedule_eq(l, r)?;
                } else {
                    self.push_op(apply_bin(op, &l, &r)?);
                }
            }
            Task::Unary(op) => {
                let v = self.pop_op()?;
                // `-v` on an instance runs its __neg__.
                if op == UnOp::Neg
                    && let Value::Object(o) = &v
                    && let Some((owner, _)) = self.resolve_method(&o.class, "__neg__")
                {
                    self.call_method_frame(&owner, "__neg__", v.clone(), Vec::new())?;
                } else {
                    self.push_op(apply_unary(op, v)?);
                }
            }
            Task::AndThen(b) => {
                let keep = self.top().operands.last().cloned().unwrap_or(Value::None);
                if keep.truthy() {
                    self.pop_op()?;
                    self.push_task(Task::Eval(b));
                }
            }
            Task::OrElse(b) => {
                let keep = self.top().operands.last().cloned().unwrap_or(Value::None);
                if !keep.truthy() {
                    self.pop_op()?;
                    self.push_task(Task::Eval(b));
                }
            }
            Task::Ternary(then, orelse) => {
                let c = self.pop_op()?;
                self.push_task(Task::Eval(if c.truthy() { then } else { orelse }));
            }
            Task::Store(name) => {
                let v = self.pop_op()?;
                self.set_var(name, v);
            }
            Task::Push(v) => self.push_op(v),
            Task::Unpack(targets) => {
                let v = self.pop_op()?;
                let items = to_elements(&v)?;
                if items.len() != targets.len() {
                    return Err(crate::messages::VALUE_UNPACK_COUNT.text.into());
                }
                for (target, item) in targets.into_iter().zip(items) {
                    match target.kind {
                        ExprKind::Name(n) => {
                            self.set_var(n, item);
                        }
                        ExprKind::Index(obj, idx) => {
                            self.push_task(Task::StoreIndex);
                            self.push_task(Task::Push(item));
                            self.push_task(Task::Eval(Rc::new(*idx)));
                            self.push_task(Task::Eval(Rc::new(*obj)));
                        }
                        _ => {
                            return Err("an unpacking target must be a variable or an index here"
                                .to_string());
                        }
                    }
                }
            }
            Task::SortedKw => {
                let reverse = self.pop_op()?.truthy();
                let seq = self.pop_op()?;
                self.push_op(sorted_values(&seq, reverse)?);
            }
            Task::SortedByKey { key, has_reverse } => {
                let reverse = has_reverse && self.pop_op()?.truthy();
                let seq = self.pop_op()?;
                self.push_task(Task::SortKeys {
                    key,
                    items: Rc::new(to_elements(&seq)?),
                    keys: Vec::new(),
                    reverse,
                    waiting: false,
                });
            }
            Task::SortKeys {
                key,
                items,
                mut keys,
                reverse,
                waiting,
            } => {
                if waiting {
                    keys.push(self.pop_op()?);
                }
                match items.get(keys.len()).cloned() {
                    // key(item) is an ordinary call: a `def` gets a frame.
                    Some(item) => {
                        self.push_task(Task::SortKeys {
                            key: key.clone(),
                            items,
                            keys,
                            reverse,
                            waiting: true,
                        });
                        self.push_op(item);
                        self.push_task(Task::Call(key, 1));
                    }
                    None => self.push_op(sort_by_keys(items.to_vec(), keys, reverse)?),
                }
            }
            Task::Canon {
                new,
                mut held,
                mut out,
                mut to_hash,
                mut stage,
                then,
            } => {
                while let Some(key) = new.get(out.len()).cloned() {
                    match stage {
                        CanonStage::Next => {
                            if !matches!(then, CanonThen::Whole { hashed: true, .. }) {
                                key_objects(&key, &mut to_hash);
                            }
                            to_hash.retain(|x| {
                                matches!(x, Value::Object(o)
                                    if self.resolve_method(&o.class, crate::hashing::HASH).is_some())
                            });
                            to_hash.reverse();
                            stage = CanonStage::Hash { waiting: false };
                        }
                        CanonStage::Hash { waiting } => {
                            if waiting {
                                self.pop_op()?;
                            }
                            if let Some(obj) = to_hash.pop() {
                                let Value::Object(o) = &obj else {
                                    unreachable!("only instances are asked")
                                };
                                let (owner, _) = self
                                    .resolve_method(&o.class, crate::hashing::HASH)
                                    .ok_or("internal: __hash__ went away")?;
                                self.push_task(Task::Canon {
                                    new,
                                    held,
                                    out,
                                    to_hash,
                                    stage: CanonStage::Hash { waiting: true },
                                    then,
                                });
                                return self.call_method_frame(
                                    &owner,
                                    crate::hashing::HASH,
                                    obj.clone(),
                                    Vec::new(),
                                );
                            }
                            if self.has_own_eq(&key) || held.iter().any(|h| self.has_own_eq(h)) {
                                let items = Rc::new(held.clone());
                                self.push_task(Task::Canon {
                                    new,
                                    held,
                                    out,
                                    to_hash,
                                    stage: CanonStage::Found,
                                    then,
                                });
                                self.push_task(Task::EqSearch {
                                    items,
                                    needle: key,
                                    idx: 0,
                                    goal: EqGoal::Find,
                                    found: 0,
                                    waiting: false,
                                });
                                return Ok(());
                            }
                            match held.iter().find(|h| py_eq(h, &key)) {
                                Some(h) => out.push(h.clone()),
                                None => {
                                    held.push(key.clone());
                                    out.push(key);
                                }
                            }
                            stage = CanonStage::Next;
                        }
                        CanonStage::Found => {
                            match self.pop_op()? {
                                Value::Int(i) if i >= 0 => out.push(held[i as usize].clone()),
                                _ => {
                                    held.push(key.clone());
                                    out.push(key);
                                }
                            }
                            stage = CanonStage::Next;
                        }
                    }
                }
                self.keys_ready = true;
                match then {
                    CanonThen::Key { depth } => {
                        let ops = &mut self.top().operands;
                        let at = ops.len() - 1 - depth;
                        ops[at] = out.swap_remove(0);
                    }
                    CanonThen::DictPairs(n) => {
                        let ops = &mut self.top().operands;
                        let base = ops.len() - 2 * n;
                        for (i, k) in out.into_iter().enumerate() {
                            ops[base + 2 * i] = k;
                        }
                    }
                    CanonThen::Items => {
                        self.pop_op()?;
                        self.push_op(Value::list(out));
                    }
                    CanonThen::Whole { depth, .. } => {
                        let ops = &mut self.top().operands;
                        let at = ops.len() - 1 - depth;
                        let whole = match &ops[at] {
                            Value::Dict(d) => {
                                let values = d
                                    .borrow()
                                    .iter()
                                    .map(|(_, v)| v.clone())
                                    .collect::<Vec<_>>();
                                Value::dict(out.into_iter().zip(values).collect())
                            }
                            whole => {
                                let frozen = whole.is_frozen();
                                let mut keys: Vec<Value> = Vec::new();
                                for k in out {
                                    if !keys.iter().any(|y| py_eq(y, &k)) {
                                        keys.push(k);
                                    }
                                }
                                Value::set_like(keys, frozen)
                            }
                        };
                        ops[at] = whole;
                    }
                    CanonThen::Acc { acc, dict } => {
                        let step = if dict { 2 } else { 1 };
                        let mut acc = acc.borrow_mut();
                        for (i, k) in out.into_iter().enumerate() {
                            acc[i * step] = k;
                        }
                    }
                }
            }
            Task::EqAll {
                steps,
                idx,
                waiting,
            } => {
                if waiting && !self.pop_op()?.truthy() {
                    self.push_op(Value::Bool(false));
                    return Ok(());
                }
                match steps.get(idx).cloned() {
                    None => self.push_op(Value::Bool(true)),
                    Some(None) => self.push_op(Value::Bool(false)),
                    Some(Some((a, b))) => {
                        self.push_task(Task::EqAll {
                            steps,
                            idx: idx + 1,
                            waiting: true,
                        });
                        self.item_eq(a, b)?;
                    }
                }
            }
            Task::EqSearch {
                items,
                needle,
                idx,
                goal,
                mut found,
                waiting,
            } => {
                if waiting && self.pop_op()?.truthy() {
                    match &goal {
                        EqGoal::In { negate } => {
                            self.push_op(Value::Bool(!negate));
                            return Ok(());
                        }
                        EqGoal::Index | EqGoal::Find => {
                            self.push_op(Value::Int(idx as i64 - 1));
                            return Ok(());
                        }
                        EqGoal::Remove(list) => {
                            // An __eq__ may have changed the list meanwhile.
                            let mut list = list.borrow_mut();
                            if idx - 1 < list.len() {
                                list.remove(idx - 1);
                            }
                            drop(list);
                            self.push_op(Value::None);
                            return Ok(());
                        }
                        EqGoal::Count => found += 1,
                    }
                }
                let Some(item) = items.get(idx).cloned() else {
                    match goal {
                        EqGoal::In { negate } => self.push_op(Value::Bool(negate)),
                        EqGoal::Count => self.push_op(Value::Int(found)),
                        EqGoal::Find => self.push_op(Value::Int(-1)),
                        EqGoal::Index => {
                            return Err(crate::messages::VALUE_NOT_IN_SEQUENCE.text.to_string());
                        }
                        EqGoal::Remove(_) => {
                            return Err(crate::messages::VALUE_LIST_REMOVE.text.to_string());
                        }
                    }
                    return Ok(());
                };
                self.push_task(Task::EqSearch {
                    items,
                    needle: needle.clone(),
                    idx: idx + 1,
                    goal,
                    found,
                    waiting: true,
                });
                self.schedule_eq(item, needle)?;
            }
            Task::HostCall(module, func, n) => {
                let mut args = Vec::with_capacity(n);
                for _ in 0..n {
                    args.push(self.pop_op()?);
                }
                args.reverse();
                let hm = crate::hostmod::module(module)
                    .ok_or_else(|| format!("module '{module}' isn't available"))?;
                self.push_op(host_call(hm, &func, &args)?);
            }
            Task::MathCall(func, n) => {
                let mut args = Vec::with_capacity(n);
                for _ in 0..n {
                    args.push(self.pop_op()?);
                }
                args.reverse();
                self.push_op(math_call(&func, &args)?);
            }
            Task::RandomCall(func, n) => {
                let mut args = Vec::with_capacity(n);
                for _ in 0..n {
                    args.push(self.pop_op()?);
                }
                args.reverse();
                let v = random_call(&mut self.rnd, &func, &mut args)?;
                self.push_op(v);
            }
            Task::Print(n) => {
                let mut vals = Vec::with_capacity(n);
                for _ in 0..n {
                    vals.push(self.pop_op()?);
                }
                // Popped last first, so the next to print is at the end.
                self.push_task(Task::PrintRest(vals, true));
            }
            Task::PrintRest(mut vals, first) => {
                let Some(v) = vals.pop() else {
                    self.output.push('\n');
                    return Ok(());
                };
                if !first {
                    self.output.push(' ');
                }
                // Each is written as soon as its text is ready: a later one's
                // `__repr__` can print, or raise.
                self.push_task(Task::PrintRest(vals, false));
                self.push_task(Task::WriteTop);
                self.push_task(Task::ToDisplay);
                self.push_op(v);
            }
            Task::WriteTop => {
                let text = self.pop_op()?.py_str();
                self.output.push_str(&text);
            }
            Task::Pop => {
                self.pop_op()?;
            }
            Task::Call(name, argc) => {
                if !keys_ready
                    && (name == "set" || name == "frozenset")
                    && argc == 1
                    && !self.funcs.contains_key(&name)
                    && let Some(arg) = self.top().operands.last().cloned()
                    && !matches!(arg, Value::Object(_))
                    && let Ok(items) = to_elements(&arg)
                {
                    // (An iterator is used up by that, so the list of what
                    // it gave takes its place either way.)
                    self.pop_op()?;
                    self.push_op(Value::list(items.clone()));
                    if self.keys_ask(&items, &[]) {
                        self.ask_keys(
                            Task::Call(name, argc),
                            Vec::new(),
                            items,
                            Vec::new(),
                            CanonThen::Items,
                        );
                        return Ok(());
                    }
                }
                self.do_call(&name, argc)?
            }
            Task::Raise(class) => {
                let m = self.pop_op()?;
                return Err(raised(&class, &m));
            }
            Task::FloatResult => {
                let v = self.pop_op()?;
                if !matches!(v, Value::Float(_)) {
                    return Err(fill_msg(
                        &crate::messages::TYPE_FLOAT_RETURNED_NON_FLOAT,
                        &[("type", &type_label(&v))],
                    ));
                }
                self.push_op(v);
            }
            Task::IsInstance(kinds) => {
                let v = self.pop_op()?;
                let yes = kinds.iter().any(|k| self.isinstance_kind(&v, k));
                self.push_op(Value::Bool(yes));
            }
            Task::IfChain(branches, idx) => {
                if idx < branches.len() {
                    match &branches[idx].0 {
                        None => {
                            let body = branches[idx].1.clone();
                            self.push_task(Task::Next(body, 0));
                        }
                        Some(cond) => {
                            self.push_task(Task::IfTest(branches.clone(), idx));
                            self.push_task(Task::Eval(Rc::new(cond.clone())));
                        }
                    }
                }
            }
            Task::IfTest(branches, idx) => {
                let v = self.pop_op()?;
                if v.truthy() {
                    let body = branches[idx].1.clone();
                    self.push_task(Task::Next(body, 0));
                } else {
                    self.push_task(Task::IfChain(branches, idx + 1));
                }
            }
            Task::WhileHead(cond, body) => {
                self.push_task(Task::WhileTest(cond.clone(), body));
                self.push_task(Task::Eval(cond));
            }
            Task::WhileTest(cond, body) => {
                let v = self.pop_op()?;
                if v.truthy() {
                    self.push_task(Task::WhileHead(cond, body.clone()));
                    self.push_task(Task::Next(body, 0));
                }
            }
            Task::ForSetup(var, body) => {
                let step =
                    as_int(&self.pop_op()?).ok_or("TypeError: range() step must be an integer")?;
                let stop =
                    as_int(&self.pop_op()?).ok_or("TypeError: range() stop must be an integer")?;
                let next =
                    as_int(&self.pop_op()?).ok_or("TypeError: range() start must be an integer")?;
                if step == 0 {
                    return Err("ValueError: range() step must not be zero".to_string());
                }
                self.push_task(Task::ForHead {
                    var,
                    next,
                    stop,
                    step,
                    body,
                });
            }
            Task::ForHead {
                var,
                next,
                stop,
                step,
                body,
            } => {
                let go = (step > 0 && next < stop) || (step < 0 && next > stop);
                if go {
                    self.set_var(var.clone(), Value::Int(next));
                    self.push_task(Task::ForHead {
                        var,
                        next: next + step,
                        stop,
                        step,
                        body: body.clone(),
                    });
                    self.push_task(Task::Next(body, 0));
                }
            }
            Task::Try(clauses, _) => {
                self.push_task(Task::Next(clauses.else_body.clone(), 0));
            }
            Task::Handling(_) => {}
            Task::Finally(body, _) => {
                self.push_task(Task::AfterFinally(After::Nothing));
                self.push_task(Task::Next(body, 0));
            }
            Task::AfterFinally(after) => match after {
                After::Nothing => {}
                After::Raise(e) => {
                    let text = e.text.clone();
                    self.again = Some(e);
                    return Err(text);
                }
                After::Break => self.push_task(Task::Break),
                After::Continue => self.push_task(Task::Continue),
                After::Return(v) => {
                    self.push_op(v);
                    self.push_task(Task::Return);
                }
            },
            Task::Break => {
                if let Some(body) = self.leaves_through_finally(Task::is_loop) {
                    self.push_task(Task::AfterFinally(After::Break));
                    self.push_task(Task::Next(body, 0));
                    return Ok(());
                }
                while let Some(t) = self.top().work.pop() {
                    if t.is_loop() {
                        break;
                    }
                }
            }
            Task::Continue => {
                if let Some(body) = self.leaves_through_finally(Task::is_loop) {
                    self.push_task(Task::AfterFinally(After::Continue));
                    self.push_task(Task::Next(body, 0));
                    return Ok(());
                }
                while let Some(t) = self.top().work.last() {
                    if t.is_loop() {
                        break;
                    }
                    self.top().work.pop();
                }
            }
            Task::Return => {
                let v = self.pop_op().unwrap_or(Value::None);
                if let Some(body) = self.leaves_through_finally(|_| false) {
                    self.push_task(Task::AfterFinally(After::Return(v)));
                    self.push_task(Task::Next(body, 0));
                    return Ok(());
                }
                self.return_value(v);
            }
            Task::BuildList(n) => {
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    items.push(self.pop_op()?);
                }
                items.reverse();
                self.push_op(Value::list(items));
            }
            Task::BuildTuple(n) => {
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    items.push(self.pop_op()?);
                }
                items.reverse();
                self.push_op(Value::Tuple(items));
            }
            Task::CompClause { spec, ci, acc } => match spec.clauses.get(ci) {
                None => {
                    let elems: Vec<Rc<Expr>> = spec
                        .elems
                        .iter()
                        .rev()
                        .map(|e| Rc::new(e.clone()))
                        .collect();
                    self.push_task(Task::CompAppend { spec, acc });
                    for e in elems {
                        self.push_task(Task::Eval(e));
                    }
                }
                Some(crate::ast::CompClause::For { iter, .. }) => {
                    let iter = Rc::new(iter.clone());
                    self.push_task(Task::CompFor { spec, ci, acc });
                    self.push_task(Task::Eval(iter));
                }
                Some(crate::ast::CompClause::If(cond)) => {
                    let cond = Rc::new(cond.clone());
                    self.push_task(Task::CompIf { spec, ci, acc });
                    self.push_task(Task::Eval(cond));
                }
            },
            Task::CompFor { spec, ci, acc } => {
                let v = self.pop_op()?;
                // An instance's own __iter__ runs as a frame, as in a `for`
                // statement.
                if let Value::Object(o) = &v {
                    let Some((owner, _)) = self.resolve_method(&o.class, "__iter__") else {
                        return Err(self.not_iterable(&v));
                    };
                    self.push_task(Task::CompForIterResult {
                        spec,
                        ci,
                        acc,
                        owner_type: type_label(&v),
                    });
                    return self.call_method_frame(&owner, "__iter__", v.clone(), Vec::new());
                }
                let items = Rc::new(comp_items(&v)?);
                self.push_task(Task::CompForNext {
                    spec,
                    ci,
                    acc,
                    items,
                    idx: 0,
                });
            }
            Task::CompForIterResult {
                spec,
                ci,
                acc,
                owner_type,
            } => {
                let r = self.pop_op()?;
                self.check_iterator(&r, &owner_type)?;
                let items = Rc::new(comp_items(&r)?);
                self.push_task(Task::CompForNext {
                    spec,
                    ci,
                    acc,
                    items,
                    idx: 0,
                });
            }
            Task::CompForNext {
                spec,
                ci,
                acc,
                items,
                idx,
            } => {
                if let Some(item) = items.get(idx).cloned() {
                    let Some(crate::ast::CompClause::For { vars, .. }) = spec.clauses.get(ci)
                    else {
                        return Err("a comprehension lost its `for`".to_string());
                    };
                    let scope = &mut self.frames.last_mut().expect("a running frame").scope;
                    comp_bind(scope, vars, item)?;
                    self.push_task(Task::CompForNext {
                        spec: spec.clone(),
                        ci,
                        acc: acc.clone(),
                        items,
                        idx: idx + 1,
                    });
                    self.push_task(Task::CompClause {
                        spec,
                        ci: ci + 1,
                        acc,
                    });
                }
            }
            Task::CompIf { spec, ci, acc } => {
                if self.pop_op()?.truthy() {
                    self.push_task(Task::CompClause {
                        spec,
                        ci: ci + 1,
                        acc,
                    });
                }
            }
            Task::CompAppend { spec, acc } => {
                let mut vals = Vec::with_capacity(spec.elems.len());
                for _ in 0..spec.elems.len() {
                    vals.push(self.pop_op()?);
                }
                vals.reverse();
                acc.borrow_mut().extend(vals);
            }
            Task::CompFinish { spec, acc, saved } => {
                let step = match spec.kind {
                    CompKind::List => 0,
                    CompKind::Set => 1,
                    CompKind::Dict => 2,
                };
                if !keys_ready && step > 0 {
                    let keys: Vec<Value> = acc.borrow().iter().step_by(step).cloned().collect();
                    if self.keys_ask(&keys, &[]) {
                        let then = CanonThen::Acc {
                            acc: acc.clone(),
                            dict: step == 2,
                        };
                        self.ask_keys(
                            Task::CompFinish { spec, acc, saved },
                            Vec::new(),
                            keys,
                            Vec::new(),
                            then,
                        );
                        return Ok(());
                    }
                }
                let scope = &mut self.frames.last_mut().expect("a running frame").scope;
                comp_restore(scope, saved);
                let built = spec.build(std::mem::take(&mut *acc.borrow_mut()))?;
                self.push_op(built);
            }
            Task::BuildDict(n) => {
                let mut flat = Vec::with_capacity(2 * n);
                for _ in 0..(2 * n) {
                    flat.push(self.pop_op()?);
                }
                flat.reverse(); // now [k0, v0, k1, v1, ...]
                let keys: Vec<Value> = flat.iter().step_by(2).cloned().collect();
                if !keys_ready && self.keys_ask(&keys, &[]) {
                    self.ask_keys(
                        Task::BuildDict(n),
                        flat,
                        keys,
                        Vec::new(),
                        CanonThen::DictPairs(n),
                    );
                    return Ok(());
                }
                let mut pairs = Vec::with_capacity(n);
                let mut i = 0;
                while i + 1 < flat.len() {
                    pairs.push((flat[i].clone(), flat[i + 1].clone()));
                    i += 2;
                }
                self.push_op(build_dict(pairs)?);
            }
            Task::IndexGet => {
                let idx = self.pop_op()?;
                let obj = self.pop_op()?;
                if !keys_ready
                    && let Value::Dict(_) = &obj
                    && let Some(held) = held_keys(&obj)
                    && self.keys_ask(std::slice::from_ref(&idx), &held)
                {
                    let key = idx.clone();
                    self.ask_keys(
                        Task::IndexGet,
                        vec![obj, idx],
                        vec![key],
                        held,
                        CanonThen::Key { depth: 0 },
                    );
                    return Ok(());
                }
                if let Value::Object(o) = &obj {
                    let (owner, _) = self
                        .resolve_method(&o.class, "__getitem__")
                        .ok_or("TypeError: this object can't be indexed (no __getitem__)")?;
                    self.call_method_frame(&owner, "__getitem__", obj.clone(), vec![idx])?;
                } else {
                    self.push_op(index_get(&obj, &idx)?);
                }
            }
            Task::Slice(has_start, has_stop, has_step) => {
                // Pop top-first: step, stop, start (only the present ones), then
                // the target underneath.
                let mut bound = |present: bool| -> Result<Value, String> {
                    if present {
                        self.pop_op()
                    } else {
                        Ok(Value::None)
                    }
                };
                let step = bound(has_step)?;
                let stop = bound(has_stop)?;
                let start = bound(has_start)?;
                let target = self.pop_op()?;
                // `obj[1:3]` on an instance is obj.__getitem__(slice(1, 3,
                // None)), as in CPython. The slice is built here with its
                // three fields set directly: the spliced class's __init__
                // only assigns them, and a kid stepping `a[1:3]` should land
                // in their own __getitem__, not in the built-in's constructor.
                if let Value::Object(o) = &target {
                    let (owner, _) = self
                        .resolve_method(&o.class, "__getitem__")
                        .ok_or("TypeError: this object can't be indexed (no __getitem__)")?;
                    let fields = HashMap::from([
                        ("start".to_string(), start),
                        ("stop".to_string(), stop),
                        ("step".to_string(), step),
                    ]);
                    let s = Value::Object(Rc::new(VmObj {
                        class: crate::modules::SLICE_CLASS.to_string(),
                        attrs: std::cell::RefCell::new(fields),
                    }));
                    self.call_method_frame(&owner, "__getitem__", target.clone(), vec![s])?;
                    return Ok(());
                }
                let int = |v: Value, what: &str| -> Result<Option<i64>, String> {
                    match v {
                        Value::None => Ok(None),
                        v => Ok(Some(as_int(&v).ok_or_else(|| {
                            format!("TypeError: slice {what} must be an integer")
                        })?)),
                    }
                };
                let (start, stop, step) =
                    (int(start, "start")?, int(stop, "stop")?, int(step, "step")?);
                self.push_op(slice_value(&target, start, stop, step)?);
            }
            Task::MethodOnName(name, method, argc) => {
                let mut args = Vec::with_capacity(argc);
                for _ in 0..argc {
                    args.push(self.pop_op()?);
                }
                args.reverse();
                // A file's mutable state (the read cursor) lives on the Vm's
                // own side table, not inside the `Value` — see `Value::File`.
                if let Some(Value::File(idx)) = self.lookup(&name) {
                    let result = self.file_method(idx, &method, &args)?;
                    self.push_op(result);
                } else if let Some(recv @ Value::Object(_)) = self.lookup(&name) {
                    let owner = match &recv {
                        Value::Object(o) => self
                            .resolve_method(&o.class, &method)
                            .map(|(w, _)| w)
                            .ok_or_else(|| {
                                format!("AttributeError: this object has no method '{method}' (or wrong arguments)")
                            })?,
                        _ => unreachable!(),
                    };
                    self.call_method_frame(&owner, &method, recv, args)?;
                } else {
                    // A function can call a method on a module variable. A
                    // list, dict or set is shared, so a copy changes it too.
                    let mut recv = self.lookup(&name).ok_or_else(|| self.unbound(&name))?;
                    if walks_an_instance(&recv, &method, &args) {
                        self.walk_then(Task::MethodOnName(name, method, argc), args);
                        return Ok(());
                    }
                    if !keys_ready
                        && let Some((new, held, then)) = self.keyed_method(&recv, &method, &args)
                    {
                        self.ask_keys(
                            Task::MethodOnName(name, method, argc),
                            args,
                            new,
                            held,
                            then,
                        );
                        return Ok(());
                    }
                    if self.eq_method(&recv, &method, &args) {
                        return Ok(());
                    }
                    let result = container_method(&mut recv, &method, args)?;
                    self.push_op(result);
                }
            }
            Task::ForEachSetup(var, body) => {
                let v = self.pop_op()?;
                if let Value::Iter(_) = v {
                    self.push_task(Task::ForEachIter { var, it: v, body });
                    return Ok(());
                }
                if let Value::Object(o) = &v {
                    let ty = type_label(&v);
                    match self.resolve_method(&o.class, "__iter__") {
                        Some((owner, _)) => {
                            self.push_task(Task::ForEachIterResult(var, body, ty));
                            return self.call_method_frame(
                                &owner,
                                "__iter__",
                                v.clone(),
                                Vec::new(),
                            );
                        }
                        None => return Err(self.not_iterable(&v)),
                    }
                }
                let items = match v {
                    Value::List(v) => v,
                    Value::Set(v) => Rc::new(std::cell::RefCell::new(v.borrow().clone())),
                    Value::Tuple(v) => Rc::new(std::cell::RefCell::new(v)),
                    Value::Str(s) => Rc::new(std::cell::RefCell::new(
                        s.chars().map(|c| Value::Str(c.to_string())).collect(),
                    )),
                    Value::Dict(d) => Rc::new(std::cell::RefCell::new(
                        d.borrow().iter().map(|(k, _)| k.clone()).collect(),
                    )),
                    other => {
                        return Err(fill_msg(
                            &crate::messages::TYPE_FOR_NOT_ITERABLE,
                            &[("type", &type_label(&other))],
                        ));
                    }
                };
                self.push_task(Task::ForEachHead {
                    var,
                    items,
                    idx: 0,
                    body,
                });
            }
            Task::ForEachIterResult(var, body, ty) => {
                let r = self.pop_op()?;
                self.check_iterator(&r, &ty)?;
                self.push_task(Task::ForEachIter { var, it: r, body });
            }
            Task::ForEachIter { var, it, body } => {
                let next = match &it {
                    Value::Iter(state) => state.borrow_mut().next(),
                    _ => None,
                };
                if let Some(v) = next {
                    self.set_var(var.clone(), v);
                    self.push_task(Task::ForEachIter {
                        var,
                        it: it.clone(),
                        body: body.clone(),
                    });
                    self.push_task(Task::Next(body, 0));
                }
            }
            Task::IterResult(ty) => {
                let r = self.pop_op()?;
                self.check_iterator(&r, &ty)?;
                self.push_op(r);
            }
            Task::IterArgThen {
                name,
                mut args,
                pos,
                owner_type,
            } => {
                let r = self.pop_op()?;
                self.check_iterator(&r, &owner_type)?;
                args[pos] = Value::list(to_elements(&r)?);
                let argc = args.len();
                for a in args {
                    self.push_op(a);
                }
                self.do_call(&name, argc)?;
            }
            Task::ForEachHead {
                var,
                items,
                idx,
                body,
            } => {
                let item = items.borrow().get(idx).cloned();
                if let Some(item) = item {
                    self.set_var(var.clone(), item);
                    self.push_task(Task::ForEachHead {
                        var,
                        items: items.clone(),
                        idx: idx + 1,
                        body: body.clone(),
                    });
                    self.push_task(Task::Next(body, 0));
                }
            }
            Task::StoreIndex => {
                let value = self.pop_op()?;
                let index = self.pop_op()?;
                let target = self.pop_op()?;
                if !keys_ready
                    && let Value::Dict(_) = &target
                    && let Some(held) = held_keys(&target)
                    && self.keys_ask(std::slice::from_ref(&index), &held)
                {
                    let key = index.clone();
                    self.ask_keys(
                        Task::StoreIndex,
                        vec![target, index, value],
                        vec![key],
                        held,
                        CanonThen::Key { depth: 1 },
                    );
                    return Ok(());
                }
                // An instance: its __setitem__ runs as a real frame (step
                // into it); its None result is discarded.
                if let Value::Object(o) = &target
                    && let Some((owner, _)) = self.resolve_method(&o.class, "__setitem__")
                {
                    self.push_task(Task::Pop);
                    self.call_method_frame(
                        &owner,
                        "__setitem__",
                        target.clone(),
                        vec![index, value],
                    )?;
                } else {
                    assign_index_value(&target, index, value)?;
                }
            }
            Task::ReplaceTop(v) => {
                self.pop_op()?; // the discarded __init__ return value
                self.push_op(v);
            }
            Task::AttrGet(attr) => {
                let v = self.pop_op()?;
                let got = self.get_attr(&v, &attr)?;
                self.push_op(got);
            }
            Task::StoreAttr(attr) => {
                let value = self.pop_op()?;
                let objv = self.pop_op()?;
                let Value::Object(o) = &objv else {
                    return Err(fill_msg(
                        &crate::messages::ATTR_MISSING,
                        &[("type", &type_label(&objv)), ("name", &attr)],
                    ));
                };
                if self
                    .attr_sets
                    .get(&o.class)
                    .is_some_and(|set| !set.contains(&attr))
                {
                    return Err(fill_msg(
                        &crate::messages::ATTR_MISSING,
                        &[("type", &o.class), ("name", &attr)],
                    ));
                }
                o.attrs.borrow_mut().insert(attr, value);
            }
            Task::ToDisplay => {
                let v = self.pop_op()?;
                if self.schedule_container_repr(&v) {
                    return Ok(());
                }
                if let Value::Object(o) = &v {
                    let shown = self
                        .resolve_method(&o.class, "__str__")
                        .map(|(w, _)| (w, "__str__"))
                        .or_else(|| {
                            self.resolve_method(&o.class, "__repr__")
                                .map(|(w, _)| (w, "__repr__"))
                        });
                    if let Some((owner, m)) = shown {
                        self.call_method_frame(&owner, m, v.clone(), Vec::new())?;
                        return Ok(());
                    }
                }
                self.push_op(v);
            }
            Task::ReprOf(v) => {
                if let Value::Object(o) = &v
                    && let Some((owner, _)) = self.resolve_method(&o.class, "__repr__")
                {
                    self.call_method_frame(&owner, "__repr__", v.clone(), Vec::new())?;
                } else {
                    self.push_op(Value::Str(v.py_repr()));
                }
            }
            Task::AssembleRepr(v, n) => {
                let mut texts = Vec::with_capacity(n);
                for _ in 0..n {
                    texts.push(self.pop_op()?.py_str());
                }
                texts.reverse();
                let mut next = texts.into_iter();
                let shown = v.py_repr_with(&mut |_| next.next());
                self.push_op(Value::Str(shown));
            }
            Task::CallMethodValue(method, argc) => {
                let mut args = Vec::with_capacity(argc);
                for _ in 0..argc {
                    args.push(self.pop_op()?);
                }
                args.reverse();
                let mut recv = self.pop_op()?;
                let Value::Object(o) = &recv else {
                    // Not an instance: a literal/temporary receiver (e.g.
                    // `"abc".upper()`, `[3, 1].sort()`) — mutation is
                    // harmless since the value is discarded after.
                    if walks_an_instance(&recv, &method, &args) {
                        let mut operands = vec![recv];
                        operands.extend(args);
                        self.walk_then(Task::CallMethodValue(method, argc), operands);
                        return Ok(());
                    }
                    if !keys_ready
                        && let Some((new, held, then)) = self.keyed_method(&recv, &method, &args)
                    {
                        let mut operands = vec![recv];
                        operands.extend(args);
                        self.ask_keys(
                            Task::CallMethodValue(method, argc),
                            operands,
                            new,
                            held,
                            then,
                        );
                        return Ok(());
                    }
                    if self.eq_method(&recv, &method, &args) {
                        return Ok(());
                    }
                    let out = container_method(&mut recv, &method, args)?;
                    self.push_op(out);
                    return Ok(());
                };
                let (owner, _) = self.resolve_method(&o.class, &method).ok_or_else(|| {
                    format!(
                        "AttributeError: this object has no method '{method}' (or wrong arguments)"
                    )
                })?;
                self.call_method_frame(&owner, &method, recv.clone(), args)?;
            }
            Task::CallMethodOnAttr(attr, method, argc) => {
                let mut args = Vec::with_capacity(argc);
                for _ in 0..argc {
                    args.push(self.pop_op()?);
                }
                args.reverse();
                let basev = self.pop_op()?;
                let Value::Object(o) = &basev else {
                    return Err(format!(
                        "only objects have attributes, not {}",
                        type_name(&basev)
                    ));
                };
                // An instance attribute dispatches through its class; a
                // container attribute mutates in place inside the cell.
                let attr_is_obj = matches!(o.attrs.borrow().get(&attr), Some(Value::Object(_)));
                if attr_is_obj {
                    let recv = o.attrs.borrow().get(&attr).cloned().unwrap();
                    let Value::Object(inner) = &recv else {
                        unreachable!()
                    };
                    let (owner, _) =
                        self.resolve_method(&inner.class, &method).ok_or_else(|| {
                            fill_msg(
                                &crate::messages::ATTR_MISSING,
                                &[("type", &inner.class), ("name", &method)],
                            )
                        })?;
                    self.call_method_frame(&owner, &method, recv.clone(), args)?;
                } else {
                    let held = o.attrs.borrow().get(&attr).cloned();
                    if let Some(recv) = &held
                        && walks_an_instance(recv, &method, &args)
                    {
                        let mut operands = vec![basev.clone()];
                        operands.extend(args);
                        self.walk_then(Task::CallMethodOnAttr(attr, method, argc), operands);
                        return Ok(());
                    }
                    if !keys_ready
                        && let Some(recv) = &held
                        && let Some((new, keys, then)) = self.keyed_method(recv, &method, &args)
                    {
                        let mut operands = vec![basev.clone()];
                        operands.extend(args);
                        self.ask_keys(
                            Task::CallMethodOnAttr(attr, method, argc),
                            operands,
                            new,
                            keys,
                            then,
                        );
                        return Ok(());
                    }
                    if let Some(held) = held
                        && self.eq_method(&held, &method, &args)
                    {
                        return Ok(());
                    }
                    let mut cell = o.attrs.borrow_mut();
                    let slot = cell.get_mut(&attr).ok_or_else(|| {
                        fill_msg(
                            &crate::messages::ATTR_MISSING,
                            &[("type", &o.class), ("name", &attr)],
                        )
                    })?;
                    let out = container_method(slot, &method, args)?;
                    drop(cell);
                    self.push_op(out);
                }
            }
            Task::StoreClassVar(owner, attr) => {
                let v = self.pop_op()?;
                if let Some(c) = self.classes.get_mut(&owner) {
                    c.class_vars.insert(attr, v);
                }
            }
            Task::CallSuper(owner, method, argc) => {
                let mut args = Vec::with_capacity(argc);
                for _ in 0..argc {
                    args.push(self.pop_op()?);
                }
                args.reverse();
                let selfv = self
                    .lookup("self")
                    .ok_or("super() only works inside a method")?;
                self.call_method_frame(&owner, &method, selfv, args)?;
            }
        }
        Ok(())
    }

    /// Expand one expression into evaluation tasks (or push a literal directly).
    fn eval_task(&mut self, e: &Expr) -> Result<(), String> {
        match &e.kind {
            ExprKind::Int(n) => self.push_op(Value::Int(*n)),
            ExprKind::Float(f) => self.push_op(Value::Float(*f)),
            ExprKind::Bool(b) => self.push_op(Value::Bool(*b)),
            ExprKind::Str(s) => self.push_op(Value::Str(s.clone())),
            ExprKind::NoneLit => self.push_op(Value::None),
            ExprKind::Name(n) => {
                let v = self.lookup(n).ok_or_else(|| self.unbound(n))?;
                self.push_op(v);
            }
            ExprKind::Unary(op, inner) => {
                self.push_task(Task::Unary(*op));
                self.push_task(Task::Eval(Rc::new((**inner).clone())));
            }
            ExprKind::Bin(BinOp::And, a, b) => {
                self.push_task(Task::AndThen(Rc::new((**b).clone())));
                self.push_task(Task::Eval(Rc::new((**a).clone())));
            }
            ExprKind::Bin(BinOp::Or, a, b) => {
                self.push_task(Task::OrElse(Rc::new((**b).clone())));
                self.push_task(Task::Eval(Rc::new((**a).clone())));
            }
            ExprKind::IfExp { cond, then, orelse } => {
                self.push_task(Task::Ternary(
                    Rc::new((**then).clone()),
                    Rc::new((**orelse).clone()),
                ));
                self.push_task(Task::Eval(Rc::new((**cond).clone())));
            }
            // A chain as the same tasks the nested form makes, flat: the
            // stack runs last-pushed first, so the steps go on in reverse
            // (it then runs Eval p0, Eval p1, Bin, Eval p2, Bin, ...).
            ExprKind::Chain(op, parts, _) => {
                for p in parts[1..].iter().rev() {
                    self.push_task(Task::Bin(*op));
                    self.push_task(Task::Eval(Rc::new(p.clone())));
                }
                self.push_task(Task::Eval(Rc::new(parts[0].clone())));
            }
            ExprKind::Bin(op, a, b) => {
                self.push_task(Task::Bin(*op));
                self.push_task(Task::Eval(Rc::new((**b).clone())));
                self.push_task(Task::Eval(Rc::new((**a).clone())));
            }
            ExprKind::Call(name, _) if name == crate::parser::ERROR_TEXT => {
                let e = self.handled().ok_or("no error is being handled")?;
                self.push_op(Value::Str(e.message().to_string()));
            }
            ExprKind::Call(name, args) => {
                // `sorted(seq, reverse=<expr>, key=<name>)`: evaluate seq
                // (bottom) then the reverse flag (top), if there is one.
                if let Some(call) = sorted_keywords(name, args) {
                    self.push_task(match call.key {
                        Some(key) => Task::SortedByKey {
                            key: key.to_string(),
                            has_reverse: call.reverse.is_some(),
                        },
                        None => Task::SortedKw,
                    });
                    if let Some(rev_e) = call.reverse {
                        self.push_task(Task::Eval(Rc::new(rev_e.clone())));
                    }
                    self.push_task(Task::Eval(Rc::new(call.seq.clone())));
                    return Ok(());
                }
                // isinstance's kinds are names resolved now, never evaluated;
                // only `x` runs.
                if name == "isinstance" && !self.funcs.contains_key(name.as_str()) {
                    let kinds =
                        crate::builtins::isinstance_kinds(args, |c| self.classes.contains_key(c))?;
                    self.push_task(Task::IsInstance(kinds));
                    self.push_task(Task::Eval(Rc::new(args[0].clone())));
                    return Ok(());
                }
                // Keyword arguments to a user function: put each in its
                // parameter's place, defaults filling any gap before it.
                let args = match self.funcs.get(name.as_str()) {
                    Some(f) if args.iter().any(|a| matches!(a.kind, ExprKind::Kwarg(..))) => {
                        keywords_to_positions(name, f, args)?
                    }
                    // `sum(items, start=x)` is `sum(items, x)`.
                    None if name == "sum" && args.len() == 2 => {
                        vec![args[0].clone(), crate::ast::sum_start(&args[1]).clone()]
                    }
                    _ => args.clone(),
                };
                self.push_task(Task::Call(name.clone(), args.len()));
                for a in args.iter().rev() {
                    self.push_task(Task::Eval(Rc::new(a.clone())));
                }
            }
            ExprKind::List(items) => {
                self.push_task(Task::BuildList(items.len()));
                for it in items.iter().rev() {
                    self.push_task(Task::Eval(Rc::new(it.clone())));
                }
            }
            ExprKind::Tuple(items) => {
                self.push_task(Task::BuildTuple(items.len()));
                for it in items.iter().rev() {
                    self.push_task(Task::Eval(Rc::new(it.clone())));
                }
            }
            ExprKind::Dict(pairs) => {
                self.push_task(Task::BuildDict(pairs.len()));
                // Push so each pair evaluates key-then-value, in source order.
                for (k, v) in pairs.iter().rev() {
                    self.push_task(Task::Eval(Rc::new(v.clone())));
                    self.push_task(Task::Eval(Rc::new(k.clone())));
                }
            }
            ExprKind::Index(obj, idx) => {
                self.push_task(Task::IndexGet);
                self.push_task(Task::Eval(Rc::new((**idx).clone())));
                self.push_task(Task::Eval(Rc::new((**obj).clone())));
            }
            ExprKind::Slice {
                obj,
                start,
                stop,
                step,
            } => {
                // Evaluate target, then present bounds in source order (so the
                // op stack holds target, start, stop, step bottom-to-top); the
                // Slice task pops them back off top-first.
                self.push_task(Task::Slice(start.is_some(), stop.is_some(), step.is_some()));
                if let Some(e) = step {
                    self.push_task(Task::Eval(Rc::new((**e).clone())));
                }
                if let Some(e) = stop {
                    self.push_task(Task::Eval(Rc::new((**e).clone())));
                }
                if let Some(e) = start {
                    self.push_task(Task::Eval(Rc::new((**e).clone())));
                }
                self.push_task(Task::Eval(Rc::new((**obj).clone())));
            }
            ExprKind::Attr(obj, attr) => {
                // `math.pi` / `math.e` / `math.tau` — module constant, unless a
                // variable named `math` shadows the module.
                if let ExprKind::Name(m) = &obj.kind
                    && m == "math"
                    && self.lookup(m).is_none()
                {
                    let c = math_const(attr)
                        .ok_or_else(|| format!("math has no attribute '{attr}'"))?;
                    self.push_op(c);
                    return Ok(());
                }
                if let ExprKind::Name(m) = &obj.kind
                    && let Some(hm) = crate::hostmod::module(m)
                    && self.lookup(m).is_none()
                {
                    let c = host_const(hm, attr)?;
                    self.push_op(c);
                    return Ok(());
                }
                // `Counter.limit` — a class-name base resolves against the
                // registry (a same-named variable shadows, like CPython).
                if let ExprKind::Name(cn) = &obj.kind
                    && self.classes.contains_key(cn)
                    && self.lookup(cn).is_none()
                {
                    let mut cur = Some(cn.clone());
                    let mut hops = 0;
                    while let Some(cname) = cur {
                        hops += 1;
                        if hops > self.classes.len() + 1 {
                            break;
                        }
                        let Some(c) = self.classes.get(&cname) else {
                            break;
                        };
                        if let Some(v) = c.class_vars.get(attr) {
                            let v = v.clone();
                            self.push_op(v);
                            return Ok(());
                        }
                        if c.methods.contains_key(attr) {
                            return Err(
                                "a method isn't a value yet — call it: obj.method(...)".to_string()
                            );
                        }
                        cur = c.base.clone();
                    }
                    return Err(format!(
                        "AttributeError: class '{cn}' has no attribute '{attr}'"
                    ));
                }
                self.push_task(Task::AttrGet(attr.clone()));
                self.push_task(Task::Eval(Rc::new((**obj).clone())));
            }
            ExprKind::MethodCall(obj, method, args) => {
                // `super().m(...)` — resolved from the running method's class.
                if let ExprKind::Call(n, cargs) = &obj.kind
                    && n == "super"
                    && cargs.is_empty()
                {
                    let class = self
                        .frames
                        .last()
                        .and_then(|f| f.class_ctx.clone())
                        .ok_or("super() only works inside a method")?;
                    let base = self
                        .classes
                        .get(&class)
                        .and_then(|c| c.base.clone())
                        .ok_or_else(|| format!("'{class}' has no base class for super()"))?;
                    let (owner, _) = self
                        .resolve_method(&base, method)
                        .ok_or_else(|| format!("super() found no method '{method}'"))?;
                    self.push_task(Task::CallSuper(owner, method.clone(), args.len()));
                    for a in args.iter().rev() {
                        self.push_task(Task::Eval(Rc::new(a.clone())));
                    }
                    return Ok(());
                }
                // `robot.tilt()` — a host-module call: arguments are
                // evaluated like any call, then the stand-in host answers.
                if let ExprKind::Name(m) = &obj.kind
                    && let Some(hm) = crate::hostmod::module(m)
                    && self.lookup(m).is_none()
                {
                    let funcs = &self.funcs;
                    let args = host_handler_args(hm, method, args, |n| {
                        funcs.get(n).is_some_and(|f| f.params.is_empty())
                    })?;
                    self.push_task(Task::HostCall(hm.name, method.clone(), args.len()));
                    for a in args.iter().rev() {
                        self.push_task(Task::Eval(Rc::new(a.clone())));
                    }
                    return Ok(());
                }
                // `math.sqrt(x)` / `random.randint(...)` — a module function
                // (unless shadowed by a variable). Arity checked in the call.
                if let ExprKind::Name(m) = &obj.kind
                    && (m == "math" || m == "random")
                    && self.lookup(m).is_none()
                {
                    // shuffle on a named list mutates through the scope NOW
                    // (the append precedent) — everything else goes through a
                    // task over evaluated args.
                    if m == "random"
                        && method == "shuffle"
                        && let [arg] = args.as_slice()
                        && let ExprKind::Name(xs) = &arg.kind
                    {
                        let items = match self.lookup(xs) {
                            Some(Value::List(items)) => items,
                            _ => return Err("random.shuffle() needs a list variable".into()),
                        };
                        let mut items = items.borrow_mut();
                        let mut i = items.len().saturating_sub(1);
                        while i > 0 {
                            let j = (rnd_next(&mut self.rnd) % (i as u64 + 1)) as usize;
                            items.swap(i, j);
                            i -= 1;
                        }
                        drop(items);
                        self.push_op(Value::None);
                        return Ok(());
                    }
                    let task = if m == "random" {
                        Task::RandomCall(method.clone(), args.len())
                    } else {
                        Task::MathCall(method.clone(), args.len())
                    };
                    self.push_task(task);
                    for a in args.iter().rev() {
                        self.push_task(Task::Eval(Rc::new(a.clone())));
                    }
                    return Ok(());
                }
                if let ExprKind::Name(recv) = &obj.kind {
                    self.push_task(Task::MethodOnName(recv.clone(), method.clone(), args.len()));
                    for a in args.iter().rev() {
                        self.push_task(Task::Eval(Rc::new(a.clone())));
                    }
                } else if let ExprKind::Attr(base, attr) = &obj.kind
                    // `Light.GREEN.is_stop()`: a CLASS-name base is a class
                    // variable, not an instance attribute — take the general
                    // path below, which evaluates `Light.GREEN` first.
                    && !matches!(&base.kind, ExprKind::Name(cn)
                        if self.classes.contains_key(cn) && self.lookup(cn).is_none())
                {
                    // `self.tricks.append(t)` — the receiver lives in an
                    // instance's attrs cell, so mutations write back there.
                    self.push_task(Task::CallMethodOnAttr(
                        attr.clone(),
                        method.clone(),
                        args.len(),
                    ));
                    for a in args.iter().rev() {
                        self.push_task(Task::Eval(Rc::new(a.clone())));
                    }
                    self.push_task(Task::Eval(Rc::new((**base).clone())));
                } else {
                    // General receiver: evaluate it, then dispatch by value —
                    // instances only (lists still need the name-based path).
                    self.push_task(Task::CallMethodValue(method.clone(), args.len()));
                    for a in args.iter().rev() {
                        self.push_task(Task::Eval(Rc::new(a.clone())));
                    }
                    self.push_task(Task::Eval(Rc::new((**obj).clone())));
                }
            }
            ExprKind::ListComp { .. } | ExprKind::SetComp { .. } | ExprKind::DictComp { .. } => {
                let spec = Rc::new(CompSpec::of(e));
                let saved = spec.save(&self.frames.last().expect("a running frame").scope);
                let acc = Rc::new(std::cell::RefCell::new(Vec::new()));
                self.push_task(Task::CompFinish {
                    spec: spec.clone(),
                    acc: acc.clone(),
                    saved,
                });
                self.push_task(Task::CompClause { spec, ci: 0, acc });
            }
            _ => {
                return Err(format!(
                    "{} isn't in the step debugger's call-stack mode yet — use Run",
                    describe_expr(&e.kind)
                ));
            }
        }
        Ok(())
    }

    /// The error the innermost clause around this point is handling.
    fn handled(&self) -> Option<Caught> {
        self.frames.last()?.work.iter().rev().find_map(|t| match t {
            Task::Handling(e) => Some(e.clone()),
            _ => None,
        })
    }

    /// Resolve a name: current frame, then module globals (read fallback) —
    /// except a function's own variable, which never falls back.
    fn lookup(&self, name: &str) -> Option<Value> {
        let top = self.frames.last()?;
        if let Some(v) = top.scope.get(name) {
            return Some(v.clone());
        }
        if self.frames.len() > 1 && !top.locals.contains(name) {
            return self.frames[0].scope.get(name).cloned();
        }
        None
    }

    /// Bind a name: in the current frame, or in the module frame when the
    /// current function declared it `global`.
    fn set_var(&mut self, name: String, v: Value) {
        let to_module = self.frames.len() > 1 && self.top().globals.contains(&name);
        if to_module {
            self.frames[0].scope.insert(name, v);
        } else {
            self.top().scope.insert(name, v);
        }
    }

    /// The error for reading `name` when it has no value: CPython's
    /// UnboundLocalError wording for a function's own variable.
    fn unbound(&self, name: &str) -> String {
        match self.frames.last() {
            Some(top) if self.frames.len() > 1 && top.locals.contains(name) => format!(
                "UnboundLocalError: cannot access local variable '{name}' where it is not associated with a value"
            ),
            _ => format!("NameError: name '{name}' is not defined"),
        }
    }

    /// Perform a call: user function -> push a new frame (step-into); builtin ->
    /// compute and push the result.
    fn do_call(&mut self, name: &str, argc: usize) -> Result<(), String> {
        let mut args = Vec::with_capacity(argc);
        for _ in 0..argc {
            args.push(self.pop_op()?);
        }
        args.reverse();

        // Construction: `Dog(args)` — build the instance, run __init__ (a
        // real frame, so kids step INTO their constructor), then deliver the
        // instance as the call's value (ReplaceTop discards __init__'s None).
        if self.classes.contains_key(name) {
            let obj = Value::Object(Rc::new(VmObj {
                class: name.to_string(),
                attrs: std::cell::RefCell::new(HashMap::new()),
            }));
            if let Some((owner, f)) = self.resolve_method(name, "__init__") {
                let total = f.params.len() - 1;
                if args.len() > total || args.len() + f.defaults.len() < total {
                    return Err(format!(
                        "{name}() takes {total} argument(s) but {} were given",
                        args.len()
                    ));
                }
                self.push_task(Task::ReplaceTop(obj.clone()));
                return self.call_method_frame(&owner, "__init__", obj, args);
            }
            if !args.is_empty() {
                return Err(format!(
                    "{name}() takes 0 arguments but {} were given",
                    args.len()
                ));
            }
            self.push_op(obj);
            return Ok(());
        }
        // iter(x) / next(it[, default]).
        if name == "iter" && args.len() == 1 {
            let x = args.remove(0);
            return match &x {
                Value::Iter(_) => {
                    self.push_op(x);
                    Ok(())
                }
                Value::Object(o) => match self.resolve_method(&o.class, "__iter__") {
                    Some((owner, _)) => {
                        self.push_task(Task::IterResult(type_label(&x)));
                        self.call_method_frame(&owner, "__iter__", x.clone(), Vec::new())
                    }
                    None => Err(self.not_iterable(&x)),
                },
                _ => {
                    let name = match &x {
                        Value::Tuple(_) => "tuple_iterator",
                        Value::Str(_) => "str_ascii_iterator",
                        Value::Dict(_) => "dict_keyiterator",
                        Value::Set(_) => "set_iterator",
                        _ => "list_iterator",
                    };
                    let items = to_elements(&x).map_err(|_| {
                        fill_msg(
                            &crate::messages::TYPE_FOR_NOT_ITERABLE,
                            &[("type", &type_label(&x))],
                        )
                    })?;
                    self.push_op(VmIter::value(items, name));
                    Ok(())
                }
            };
        }
        if name == "next" && (1..=2).contains(&args.len()) {
            let x = args[0].clone();
            if let Value::Iter(state) = &x {
                let v = state.borrow_mut().next();
                return match (v, args.get(1)) {
                    (Some(v), _) => {
                        self.push_op(v);
                        Ok(())
                    }
                    (None, Some(d)) => {
                        self.push_op(d.clone());
                        Ok(())
                    }
                    (None, None) => Err(crate::messages::STOP_ITERATION.text.to_string()),
                };
            }
            if let Value::Object(o) = &x
                && let Some((owner, _)) = self.resolve_method(&o.class, "__next__")
            {
                return self.call_method_frame(&owner, "__next__", x.clone(), Vec::new());
            }
            return Err(fill_msg(
                &crate::messages::TYPE_NOT_AN_ITERATOR,
                &[("type", &type_label(&x))],
            ));
        }
        // A builtin that walks an iterable, handed an instance: its __iter__
        // runs as a frame, then the call is made again with the items.
        let walks: &[usize] = match name {
            "list" | "tuple" | "set" | "frozenset" | "sum" | "sorted" | "any" | "all"
            | "enumerate" => &[0],
            "min" | "max" if args.len() == 1 => &[0],
            "zip" => &[0, 1],
            _ => &[],
        };
        for &pos in walks {
            if let Some(x @ Value::Object(o)) = args.get(pos) {
                let x = x.clone();
                let Some((owner, _)) = self.resolve_method(&o.class, "__iter__") else {
                    return Err(self.not_iterable(&x));
                };
                self.push_task(Task::IterArgThen {
                    name: name.to_string(),
                    args: args.clone(),
                    pos,
                    owner_type: type_label(&x),
                });
                return self.call_method_frame(&owner, "__iter__", x, Vec::new());
            }
        }
        // len()/str() on an instance dispatch __len__ / __str__-then-__repr__.
        if name == "len"
            && args.len() == 1
            && let Value::Object(o) = &args[0]
        {
            let (owner, _) = self
                .resolve_method(&o.class, "__len__")
                .ok_or_else(|| fill_msg(&crate::messages::TYPE_NO_LEN, &[("type", &o.class)]))?;
            return self.call_method_frame(&owner, "__len__", args[0].clone(), Vec::new());
        }
        // repr(x): an instance runs its __repr__ (CPython: never __str__);
        // anything else is its quoted form.
        if name == "repr" && args.len() == 1 {
            if let Value::Object(o) = &args[0]
                && let Some((owner, _)) = self.resolve_method(&o.class, "__repr__")
            {
                return self.call_method_frame(&owner, "__repr__", args[0].clone(), Vec::new());
            }
            if self.schedule_container_repr(&args[0]) {
                return Ok(());
            }
            self.push_op(Value::Str(args[0].py_repr()));
            return Ok(());
        }
        // float() on an instance dispatches __float__; the result is
        // checked when the frame returns (Task::FloatResult).
        if name == "float"
            && args.len() == 1
            && let Value::Object(o) = &args[0]
            && let Some((owner, _)) = self.resolve_method(&o.class, "__float__")
        {
            self.push_task(Task::FloatResult);
            return self.call_method_frame(&owner, "__float__", args[0].clone(), Vec::new());
        }
        if name == "str"
            && args.len() == 1
            && let Value::Object(o) = &args[0]
        {
            let shown = self
                .resolve_method(&o.class, "__str__")
                .map(|(w, _)| (w, "__str__"))
                .or_else(|| {
                    self.resolve_method(&o.class, "__repr__")
                        .map(|(w, _)| (w, "__repr__"))
                });
            if let Some((owner, m)) = shown {
                return self.call_method_frame(&owner, m, args[0].clone(), Vec::new());
            }
            self.push_op(Value::Str(args[0].py_repr()));
            return Ok(());
        }
        // str() of a container holding instances: each shows its __repr__.
        if name == "str" && args.len() == 1 && self.schedule_container_repr(&args[0]) {
            return Ok(());
        }
        if let Some(f) = self.funcs.get(name).cloned() {
            let nparams = f.params.len();
            let nrequired = nparams - f.defaults.len();
            if args.len() < nrequired || args.len() > nparams {
                return Err(format!(
                    "{name}() takes {nparams} argument(s) but {} were given",
                    args.len()
                ));
            }
            let mut scope = HashMap::new();
            for (i, p) in f.params.iter().enumerate() {
                let v = if i < args.len() {
                    args[i].clone()
                } else {
                    eval_const(&f.defaults[i - nrequired])?
                };
                scope.insert(p.clone(), v);
            }
            self.frames.push(VmFrame::function(
                name.to_string(),
                &f.params,
                f.body,
                scope,
                None,
            ));
            Ok(())
        } else if name == "input" {
            // Host INPUT capability in the debugger: print the optional prompt,
            // then serve a pre-supplied line (set_stdin); none left is EOFError.
            if let [Value::Str(p)] = args.as_slice() {
                self.output.push_str(p);
            }
            let Some(line) = self.stdin.pop_front() else {
                return Err(crate::messages::INPUT_END.text.into());
            };
            self.push_op(Value::Str(line));
            Ok(())
        } else if name == "open" {
            // `open(name[, mode])` — the debugger has no real filesystem, only
            // what `set_files` staged (same shape as `input`'s `set_stdin`)
            // plus whatever this run has itself written and closed. Read
            // mode ("r", the default) needs the name pre-staged OR already
            // written-and-closed earlier in this same run (see `close`'s
            // `file_sources` commit below); write mode ("w") always succeeds
            // and starts from an empty buffer. `Vm::file_writes` still
            // surfaces every write-mode file's final content after the run,
            // for the embedder, independent of this in-run commit.
            let filename = match args.first() {
                Some(Value::Str(s)) => s.clone(),
                _ => return Err("TypeError: open() needs a text filename".to_string()),
            };
            let mode_str = match args.get(1) {
                Some(Value::Str(m)) => m.as_str(),
                None => "r",
                Some(_) => return Err("TypeError: open()'s mode must be text".to_string()),
            };
            let (mode, content) = match mode_str {
                "r" => {
                    let Some(content) = self.file_sources.get(&filename) else {
                        return Err(fill_msg(
                            &crate::messages::FILE_NOT_FOUND,
                            &[("name", &filename)],
                        ));
                    };
                    (FileMode::Read, content.clone())
                }
                "w" => (FileMode::Write, String::new()),
                other => {
                    return Err(format!(
                        "open() mode '{other}' isn't supported yet — use 'r' or 'w'"
                    ));
                }
            };
            self.open_files.push(VmFile::new(filename, &content, mode));
            self.push_op(Value::File(self.open_files.len() - 1));
            Ok(())
        } else {
            let v = call_builtin(name, &args)?;
            self.push_op(v);
            Ok(())
        }
    }

    /// `.readline()` / `.read()` / `.write()` / `.close()` / `__enter__` /
    /// `__exit__` on an open file (`Value::File` indexes here, not into the
    /// value itself — see its doc comment).
    fn file_method(&mut self, idx: usize, method: &str, args: &[Value]) -> Result<Value, String> {
        // `__enter__` returns the same handle — not touched through `f`.
        if method == "__enter__" && args.is_empty() {
            return Ok(Value::File(idx));
        }
        let f = self
            .open_files
            .get_mut(idx)
            .ok_or("this file handle doesn't exist")?;
        match (method, args) {
            ("readline", []) => {
                if f.closed {
                    return Err("this file is already closed".to_string());
                }
                if f.mode != FileMode::Read {
                    return Err("this file isn't open for reading".to_string());
                }
                if f.cursor < f.lines.len() {
                    let line = f.lines[f.cursor].clone();
                    f.cursor += 1;
                    Ok(Value::Str(line))
                } else {
                    Ok(Value::Str(String::new()))
                }
            }
            ("read", []) => {
                if f.closed {
                    return Err("this file is already closed".to_string());
                }
                if f.mode != FileMode::Read {
                    return Err("this file isn't open for reading".to_string());
                }
                let rest = f.lines[f.cursor..].concat();
                f.cursor = f.lines.len();
                Ok(Value::Str(rest))
            }
            ("write", [Value::Str(text)]) => {
                if f.closed {
                    return Err("this file is already closed".to_string());
                }
                if f.mode != FileMode::Write {
                    return Err("this file isn't open for writing".to_string());
                }
                f.writes.push_str(text);
                Ok(Value::Int(text.chars().count() as i64))
            }
            ("write", [v]) => Err(fill_msg(
                &crate::messages::TYPE_FILE_TEXT,
                &[("what", "what write() is given"), ("type", &type_label(v))],
            )),
            ("close", []) => {
                f.closed = true;
                if f.mode == FileMode::Write {
                    let (name, writes) = (f.name.clone(), f.writes.clone());
                    self.file_sources.insert(name, writes);
                }
                Ok(Value::None)
            }
            ("__exit__", [_, _, _]) => {
                f.closed = true;
                if f.mode == FileMode::Write {
                    let (name, writes) = (f.name.clone(), f.writes.clone());
                    self.file_sources.insert(name, writes);
                }
                Ok(Value::None)
            }
            (m, _) => Err(format!("a file object has no method '{m}' yet")),
        }
    }

    /// What every file opened in write mode accumulated, keyed by name —
    /// read back after the run. The debugger never commits this anywhere
    /// real; whatever embeds it (the IDE, a test) decides where it lands.
    pub fn file_writes(&self) -> HashMap<String, String> {
        // Multiple opens of the same name in write mode overwrite — later
        // open wins, matching real Python's truncate-on-open "w" semantics.
        let mut out = HashMap::new();
        for f in &self.open_files {
            if f.mode == FileMode::Write {
                out.insert(f.name.clone(), f.writes.clone());
            }
        }
        out
    }

    /// Pop the current frame, delivering `v` to the caller (or finishing the
    /// program if the module frame returns).
    fn return_value(&mut self, v: Value) {
        self.frames.pop();
        if let Some(caller) = self.frames.last_mut() {
            caller.operands.push(v.clone());
            self.last_return = Some(v); // a real return to a caller
        }
        // else: module frame ended -> settle() will report Finished.
    }

    /// Where `class.method` resolves: the OWNING class and its function,
    /// walking the single-inheritance chain (hop-capped, so a registration
    /// cycle can't loop).
    /// One `isinstance` kind: a class matches its subclasses through the
    /// base chain (hop-capped, like `resolve_method`).
    fn isinstance_kind(&self, v: &Value, k: &crate::builtins::IsKind) -> bool {
        match k {
            crate::builtins::IsKind::Builtin(b) => value_is_builtin(v, b),
            crate::builtins::IsKind::Class(want) => {
                let Value::Object(o) = v else { return false };
                let mut cur = Some(o.class.clone());
                for _ in 0..=self.classes.len() {
                    let Some(c) = cur else { return false };
                    if &c == want {
                        return true;
                    }
                    cur = self.classes.get(&c).and_then(|vc| vc.base.clone());
                }
                false
            }
        }
    }

    fn resolve_method(&self, class: &str, method: &str) -> Option<(String, VmFunc)> {
        let mut cur = class.to_string();
        for _ in 0..=self.classes.len() {
            let c = self.classes.get(&cur)?;
            if let Some(f) = c.methods.get(method) {
                return Some((cur, f.clone()));
            }
            cur = c.base.clone()?;
        }
        None
    }

    /// Push a frame running `owner.method` with `self` + `args` bound —
    /// construction, dispatch, dunders, and super() all funnel through here,
    /// so every one of them is step-into-able like a plain function call.
    fn call_method_frame(
        &mut self,
        owner: &str,
        method: &str,
        selfv: Value,
        args: Vec<Value>,
    ) -> Result<(), String> {
        let f = self
            .classes
            .get(owner)
            .and_then(|c| c.methods.get(method))
            .cloned()
            .ok_or_else(|| {
                fill_msg(
                    &crate::messages::ATTR_MISSING,
                    &[("type", owner), ("name", method)],
                )
            })?;
        let total = f.params.len() - 1;
        let required = total - f.defaults.len();
        if args.len() < required || args.len() > total {
            return Err(format!(
                "{method}() takes {total} argument(s) but {} were given",
                args.len()
            ));
        }
        let mut scope = HashMap::new();
        scope.insert(f.params[0].clone(), selfv);
        let given = args.len();
        for (i, a) in args.into_iter().enumerate() {
            scope.insert(f.params[i + 1].clone(), a);
        }
        for i in given..total {
            scope.insert(
                f.params[i + 1].clone(),
                eval_const(&f.defaults[i - required])?,
            );
        }
        self.frames.push(VmFrame::function(
            format!("{owner}.{method}"),
            &f.params,
            f.body,
            scope,
            Some(owner.to_string()),
        ));
        Ok(())
    }

    /// Going through an instance with no __iter__: CPython's "not iterable",
    /// or, when it has __next__ or __getitem__ (whose iteration ends with an
    /// exception p2w can't catch yet), why it can't.
    fn not_iterable(&self, v: &Value) -> String {
        if let Value::Object(o) = v
            && (self.resolve_method(&o.class, "__next__").is_some()
                || self.resolve_method(&o.class, "__getitem__").is_some())
        {
            return fill_msg(
                &crate::messages::ITER_NEEDS_EXCEPTIONS,
                &[("type", &type_label(v))],
            );
        }
        fill_msg(
            &crate::messages::TYPE_OBJ_NOT_ITERABLE,
            &[("type", &type_label(v))],
        )
    }

    /// What an instance's __iter__ returned must be an iterator, as CPython
    /// requires; an instance with __next__ could only end by StopIteration.
    fn check_iterator(&self, r: &Value, owner_type: &str) -> Result<(), String> {
        match r {
            Value::Iter(_) => Ok(()),
            Value::Object(o) if self.resolve_method(&o.class, "__next__").is_some() => {
                Err(fill_msg(
                    &crate::messages::ITER_NEEDS_EXCEPTIONS,
                    &[("type", owner_type)],
                ))
            }
            _ => Err(fill_msg(
                &crate::messages::TYPE_ITER_NON_ITERATOR,
                &[("type", &type_label(r))],
            )),
        }
    }

    /// A container holding instances shows each one's __repr__, as in
    /// CPython: schedule ReprOf for each (in display order) and then
    /// AssembleRepr. False (nothing scheduled) for anything else.
    fn schedule_container_repr(&mut self, v: &Value) -> bool {
        if matches!(v, Value::Object(_)) {
            return false;
        }
        let mut objs = Vec::new();
        nested_objects(v, &mut objs);
        if objs.is_empty() {
            return false;
        }
        self.push_task(Task::AssembleRepr(v.clone(), objs.len()));
        for o in objs.into_iter().rev() {
            self.push_task(Task::ReprOf(o));
        }
        true
    }

    /// Whether `v` is, or holds, an instance whose class has its own
    /// `__eq__`: comparing it means calling that method.
    fn has_own_eq(&self, v: &Value) -> bool {
        let mut objs = Vec::new();
        nested_objects(v, &mut objs);
        objs.iter().any(
            |x| matches!(x, Value::Object(o) if self.resolve_method(&o.class, "__eq__").is_some()),
        )
    }

    /// Whether using `keys` in a dict or set that holds `held` means asking
    /// an instance something: a key's `__hash__` or `__eq__`, or a held
    /// key's `__eq__`.
    fn keys_ask(&self, keys: &[Value], held: &[Value]) -> bool {
        let hashes = |k: &Value| {
            let mut objs = Vec::new();
            key_objects(k, &mut objs);
            objs.iter().any(|x| {
                matches!(x, Value::Object(o)
                    if self.resolve_method(&o.class, crate::hashing::HASH).is_some())
            })
        };
        keys.iter().any(|k| hashes(k) || self.has_own_eq(k))
            || (!keys.is_empty() && held.iter().any(|h| self.has_own_eq(h)))
    }

    /// Put `operands` back and run `again` after the operand on top, an
    /// instance, has been walked through its `__iter__` into a list (as
    /// `list(x)` does, each call a frame).
    fn walk_then(&mut self, again: Task, operands: Vec<Value>) {
        for v in operands {
            self.push_op(v);
        }
        self.push_task(again);
        self.push_task(Task::Call("list".to_string(), 1));
    }

    /// Put `operands` back and run `again` after the `new` keys are asked.
    fn ask_keys(
        &mut self,
        again: Task,
        operands: Vec<Value>,
        new: Vec<Value>,
        held: Vec<Value>,
        then: CanonThen,
    ) {
        for v in operands {
            self.push_op(v);
        }
        self.push_task(again);
        self.push_task(Task::Canon {
            new: Rc::new(new),
            held,
            out: Vec::new(),
            to_hash: Vec::new(),
            stage: CanonStage::Next,
            then,
        });
    }

    /// For `recv.method(key, ...)` that looks a key up, or
    /// `recv.method(other)` that takes a whole set or dict, when that means
    /// asking an instance (see `keys_ask`): the keys to ask, the keys
    /// `recv` holds, and where the asked keys go.
    fn keyed_method(
        &self,
        recv: &Value,
        method: &str,
        args: &[Value],
    ) -> Option<(Vec<Value>, Vec<Value>, CanonThen)> {
        let key = args.first()?;
        let (keyed, whole) = match recv {
            Value::Dict(_) => (
                matches!(method, "get" | "pop" | "setdefault"),
                method == "update",
            ),
            Value::Set(_) => (
                matches!(method, "add" | "remove" | "discard"),
                matches!(
                    method,
                    "union"
                        | "intersection"
                        | "difference"
                        | "symmetric_difference"
                        | "issubset"
                        | "issuperset"
                        | "isdisjoint"
                        | "update"
                        | "intersection_update"
                        | "difference_update"
                        | "symmetric_difference_update"
                ),
            ),
            _ => (false, false),
        };
        if whole && args.len() == 1 {
            return self.whole_keys(recv, key, 0);
        }
        let held = held_keys(recv).filter(|_| keyed)?;
        let depth = args.len() - 1;
        self.keys_ask(std::slice::from_ref(key), &held)
            .then(|| (vec![key.clone()], held, CanonThen::Key { depth }))
    }

    /// For a set or dict `recv` combined or compared with a whole `other`
    /// (the operand `depth` below the top), when that means asking an
    /// instance: `other`'s keys, `recv`'s, and where the asked keys go. A
    /// set also takes a list or tuple of items, which are hashed first.
    fn whole_keys(
        &self,
        recv: &Value,
        other: &Value,
        depth: usize,
    ) -> Option<(Vec<Value>, Vec<Value>, CanonThen)> {
        let held = held_keys(recv)?;
        let (new, hashed) = match (recv, other) {
            (Value::Set(_), Value::Set(_)) | (Value::Dict(_), Value::Dict(_)) => {
                (held_keys(other)?, true)
            }
            (Value::Set(_), Value::List(_) | Value::Tuple(_)) => (to_elements(other).ok()?, false),
            _ => return None,
        };
        self.keys_ask(&new, &held)
            .then_some((new, held, CanonThen::Whole { depth, hashed }))
    }

    /// `a == b` for two values met inside a container: the same instance is
    /// equal without asking, as in CPython; another instance answers through
    /// its `__eq__`.
    fn item_eq(&mut self, a: Value, b: Value) -> Result<(), String> {
        if let (Value::Object(x), Value::Object(y)) = (&a, &b)
            && Rc::ptr_eq(x, y)
        {
            self.push_op(Value::Bool(true));
            return Ok(());
        }
        if matches!(a, Value::Object(_)) || matches!(b, Value::Object(_)) {
            return self.bin_dunder(BinOp::Eq, a, b);
        }
        self.push_op(Value::Bool(py_eq(&a, &b)));
        Ok(())
    }

    /// Push `a == b`, calling each `__eq__` it takes as a frame.
    fn schedule_eq(&mut self, a: Value, b: Value) -> Result<(), String> {
        if !self.has_own_eq(&a) && !self.has_own_eq(&b) {
            self.push_op(Value::Bool(py_eq(&a, &b)));
            return Ok(());
        }
        let mut steps = Vec::new();
        eq_steps(&a, &b, &mut steps);
        self.push_task(Task::EqAll {
            steps: Rc::new(steps),
            idx: 0,
            waiting: false,
        });
        Ok(())
    }

    /// `xs.index(v)`, `xs.count(v)` or `xs.remove(v)` where an instance's
    /// own `__eq__` decides: start the walk and say so (true). Otherwise
    /// false, and the caller answers it directly.
    fn eq_method(&mut self, recv: &Value, method: &str, args: &[Value]) -> bool {
        let [needle] = args else {
            return false;
        };
        let (items, goal) = match (recv, method) {
            (Value::List(l), "remove") => (l.borrow().clone(), EqGoal::Remove(l.clone())),
            (Value::List(l), "index") => (l.borrow().clone(), EqGoal::Index),
            (Value::List(l), "count") => (l.borrow().clone(), EqGoal::Count),
            (Value::Tuple(t), "index") => (t.clone(), EqGoal::Index),
            (Value::Tuple(t), "count") => (t.clone(), EqGoal::Count),
            _ => return false,
        };
        if !self.has_own_eq(recv) && !self.has_own_eq(needle) {
            return false;
        }
        self.push_task(Task::EqSearch {
            items: Rc::new(items),
            needle: needle.clone(),
            idx: 0,
            goal,
            found: 0,
            waiting: false,
        });
        true
    }

    /// A binary operator with an instance operand: dispatch the dunder.
    /// `==`/`!=` try direct, then reflected, then identity (`!=` negates via
    /// a pre-pushed `not` task, so the method's own result flows through it).
    fn bin_dunder(&mut self, op: BinOp, l: Value, r: Value) -> Result<(), String> {
        let op = op.base(); // an in-place form computes its base operator
        let dunder = match op {
            BinOp::Add | BinOp::IAdd => "__add__",
            BinOp::Sub => "__sub__",
            BinOp::Mul => "__mul__",
            BinOp::Div => "__truediv__",
            BinOp::Pow => "__pow__",
            BinOp::MatMul => "__matmul__",
            BinOp::Lt => "__lt__",
            BinOp::Le => "__le__",
            BinOp::Gt => "__gt__",
            BinOp::Ge => "__ge__",
            BinOp::Eq | BinOp::Ne => "__eq__",
            _ => return Err(expected_number_bin(op, &l, &r)),
        };
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            if matches!(op, BinOp::Ne) {
                // `!=`: __ne__ (direct, then reflected) answers with its own
                // value; with neither, it is `not (a == b)`, CPython's default.
                for (recv, other) in [(&l, &r), (&r, &l)] {
                    if let Value::Object(o) = recv
                        && let Some((owner, _)) = self.resolve_method(&o.class, "__ne__")
                    {
                        return self.call_method_frame(
                            &owner,
                            "__ne__",
                            recv.clone(),
                            vec![other.clone()],
                        );
                    }
                }
                self.push_task(Task::Unary(UnOp::Not));
            }
            if let Value::Object(o) = &l
                && let Some((owner, _)) = self.resolve_method(&o.class, "__eq__")
            {
                return self.call_method_frame(&owner, "__eq__", l.clone(), vec![r]);
            }
            if let Value::Object(o) = &r
                && let Some((owner, _)) = self.resolve_method(&o.class, "__eq__")
            {
                return self.call_method_frame(&owner, "__eq__", r.clone(), vec![l]);
            }
            // Identity fallback (both instances: same allocation; mixed: False).
            let same = match (&l, &r) {
                (Value::Object(a), Value::Object(b)) => Rc::ptr_eq(a, b),
                _ => false,
            };
            self.push_op(Value::Bool(same));
            return Ok(());
        }
        if let Value::Object(o) = &l
            && let Some((owner, _)) = self.resolve_method(&o.class, dunder)
        {
            return self.call_method_frame(&owner, dunder, l.clone(), vec![r]);
        }
        // Reflected: `2 * v` runs v.__rmul__(2) (CPython's order).
        let reflected = match op {
            BinOp::Add | BinOp::IAdd => Some("__radd__"),
            BinOp::Sub => Some("__rsub__"),
            BinOp::Mul => Some("__rmul__"),
            BinOp::Div => Some("__rtruediv__"),
            BinOp::Pow => Some("__rpow__"),
            BinOp::MatMul => Some("__rmatmul__"),
            // Comparisons reflect into each other: `2 < v` is v.__gt__(2).
            BinOp::Lt => Some("__gt__"),
            BinOp::Le => Some("__ge__"),
            BinOp::Gt => Some("__lt__"),
            BinOp::Ge => Some("__le__"),
            _ => None,
        };
        if let (Some(rname), Value::Object(o)) = (reflected, &r)
            && let Some((owner, _)) = self.resolve_method(&o.class, rname)
        {
            return self.call_method_frame(&owner, rname, r.clone(), vec![l]);
        }
        if op == BinOp::MatMul {
            return Err(matmul_unsupported(&l, &r));
        }
        Err(expected_number_bin(op, &l, &r))
    }

    fn check_watchpoints(&mut self) {
        if self.watchpoints.is_empty() {
            return;
        }
        let curs: Vec<Option<String>> = self
            .watchpoints
            .iter()
            .map(|w| self.watch_eval(&w.expr).ok().map(|v| v.py_repr()))
            .collect();
        let mut hit = None;
        for (w, cur) in self.watchpoints.iter().zip(&curs) {
            if *cur != w.last {
                let shown = |o: &Option<String>| o.clone().unwrap_or_else(|| "(undefined)".into());
                hit = Some((w.src.clone(), shown(&w.last), shown(cur)));
                break;
            }
        }
        for (w, cur) in self.watchpoints.iter_mut().zip(curs) {
            w.last = cur;
        }
        self.watch_hit = hit;
    }

    /// Read-only watch evaluation against the current frame (+ globals). No
    /// calls in Phase 1.
    fn watch_eval(&self, e: &Expr) -> Result<Value, String> {
        match &e.kind {
            ExprKind::Int(n) => Ok(Value::Int(*n)),
            ExprKind::Float(f) => Ok(Value::Float(*f)),
            ExprKind::Bool(b) => Ok(Value::Bool(*b)),
            ExprKind::Str(s) => Ok(Value::Str(s.clone())),
            ExprKind::NoneLit => Ok(Value::None),
            ExprKind::Name(n) => self
                .lookup(n)
                .ok_or_else(|| format!("NameError: name '{n}' is not defined")),
            ExprKind::Unary(op, inner) => apply_unary(*op, self.watch_eval(inner)?),
            ExprKind::Bin(BinOp::And, a, b) => {
                let l = self.watch_eval(a)?;
                if l.truthy() {
                    self.watch_eval(b)
                } else {
                    Ok(l)
                }
            }
            ExprKind::Bin(BinOp::Or, a, b) => {
                let l = self.watch_eval(a)?;
                if l.truthy() {
                    Ok(l)
                } else {
                    self.watch_eval(b)
                }
            }
            ExprKind::Bin(op, a, b) => apply_bin(*op, &self.watch_eval(a)?, &self.watch_eval(b)?),
            ExprKind::Chain(op, parts, _) => {
                let mut acc = self.watch_eval(&parts[0])?;
                for p in &parts[1..] {
                    acc = apply_bin(*op, &acc, &self.watch_eval(p)?)?;
                }
                Ok(acc)
            }
            ExprKind::Index(obj, idx) => index_get(&self.watch_eval(obj)?, &self.watch_eval(idx)?),
            ExprKind::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    out.push(self.watch_eval(it)?);
                }
                Ok(Value::list(out))
            }
            ExprKind::Tuple(items) => {
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    out.push(self.watch_eval(it)?);
                }
                Ok(Value::Tuple(out))
            }
            ExprKind::Dict(pairs) => {
                let mut out = Vec::with_capacity(pairs.len());
                for (k, v) in pairs {
                    out.push((self.watch_eval(k)?, self.watch_eval(v)?));
                }
                build_dict(out)
            }
            ExprKind::Attr(obj, name) => self.get_attr(&self.watch_eval(obj)?, name),
            _ => Err("that watch isn't supported in call-stack mode yet".to_string()),
        }
    }

    /// Read an attribute: instance attrs shadow class variables, then the
    /// inheritance chain is searched, nearest class first.
    fn get_attr(&self, v: &Value, attr: &str) -> Result<Value, String> {
        let Value::Object(o) = v else {
            return Err(fill_msg(
                &crate::messages::ATTR_MISSING,
                &[("type", &type_label(v)), ("name", attr)],
            ));
        };
        if let Some(got) = o.attrs.borrow().get(attr).cloned() {
            return Ok(got);
        }
        let mut cur = Some(o.class.clone());
        let mut hops = 0;
        while let Some(cname) = cur {
            hops += 1;
            if hops > self.classes.len() + 1 {
                break;
            }
            let Some(c) = self.classes.get(&cname) else {
                break;
            };
            if let Some(cv) = c.class_vars.get(attr) {
                return Ok(cv.clone());
            }
            if c.methods.contains_key(attr) {
                return Err(fill_msg(
                    &crate::messages::TYPE_METHOD_AS_VALUE,
                    &[("name", attr)],
                ));
            }
            cur = c.base.clone();
        }
        Err(fill_msg(
            &crate::messages::ATTR_MISSING,
            &[("type", &o.class), ("name", attr)],
        ))
    }

    /// Evaluate a watch to an instance and list its fields, sorted by name.
    /// `id`s let a caller spot a cycle such as a node's `.parent`. They're
    /// addresses, so compare them only within one paused state.
    pub fn watch_object_fields(&self, src: &str) -> Result<ObjectFields, String> {
        let tokens = crate::lexer::lex(src).map_err(|e| e.to_string())?;
        let expr = crate::parser::parse_expression(&tokens).map_err(|e| e.to_string())?;
        let v = self.watch_eval(&expr)?;
        let Value::Object(o) = &v else {
            return Err(format!("{} is not an instance", v.py_repr()));
        };
        let mut fields: Vec<(String, FieldValue)> = o
            .attrs
            .borrow()
            .iter()
            .map(|(k, fv)| (k.clone(), FieldValue::from(fv)))
            .collect();
        fields.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(ObjectFields {
            class: o.class.clone(),
            id: Rc::as_ptr(o) as usize,
            fields,
        })
    }

    /// Variables in frame `depth`, sorted, sans temporaries. 0 is the
    /// innermost, matching `call_stack`. `None` if out of range.
    pub fn variables_at(&self, depth: usize) -> Option<Vec<(String, String)>> {
        let frame = self.frames.iter().rev().nth(depth)?;
        let mut out: Vec<(String, String)> = frame
            .scope
            .iter()
            .filter(|(n, _)| !n.contains('.'))
            .map(|(n, v)| (n.clone(), v.py_repr()))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Some(out)
    }
}

/// A field in [`ObjectFields`].
#[derive(Debug, Clone, PartialEq)]
pub enum FieldValue {
    /// Any non-instance value, as its repr.
    Scalar(String),
    /// An instance, which a caller can expand.
    Object { class: String, id: usize },
}

impl From<&Value> for FieldValue {
    fn from(v: &Value) -> Self {
        match v {
            Value::Object(o) => FieldValue::Object {
                class: o.class.clone(),
                id: Rc::as_ptr(o) as usize,
            },
            other => FieldValue::Scalar(other.py_repr()),
        }
    }
}

/// An instance as returned by [`Vm::watch_object_fields`].
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectFields {
    pub class: String,
    pub id: usize,
    pub fields: Vec<(String, FieldValue)>,
}

/// Does CPython's type for `v` have `method`? Says whether a method this
/// debugger doesn't run is one it lacks or one the value never had. (The
/// names are `dir()`'s in 3.14; a bool has int's.)
fn cpython_has_method(v: &Value, method: &str) -> bool {
    let names = match v {
        Value::Str(_) => {
            "capitalize casefold center count encode endswith expandtabs find format format_map index isalnum isalpha isascii isdecimal isdigit isidentifier islower isnumeric isprintable isspace istitle isupper join ljust lower lstrip maketrans partition removeprefix removesuffix replace rfind rindex rjust rpartition rsplit rstrip split splitlines startswith strip swapcase title translate upper zfill"
        }
        Value::List(_) => "append clear copy count extend index insert pop remove reverse sort",
        Value::Dict(_) => "clear copy fromkeys get items keys pop popitem setdefault update values",
        Value::Set(s) if s.frozen => {
            "copy difference intersection isdisjoint issubset issuperset symmetric_difference union"
        }
        Value::Set(_) => {
            "add clear copy difference difference_update discard intersection intersection_update isdisjoint issubset issuperset pop remove symmetric_difference symmetric_difference_update union update"
        }
        Value::Tuple(_) => "count index",
        Value::Int(_) => {
            "as_integer_ratio bit_count bit_length conjugate from_bytes is_integer to_bytes"
        }
        Value::Float(_) => "as_integer_ratio conjugate from_number fromhex hex is_integer",
        Value::Bool(_) => return cpython_has_method(&Value::Int(0), method),
        Value::None => "",
        _ => return true,
    };
    names.split(' ').any(|n| n == method)
}

/// A dict key or set member can't be something that changes: a list, dict or
/// set, or a tuple holding one. Mirrors the compiled backends' `$must_hash`.
fn must_hash(v: &Value) -> Result<(), String> {
    match v {
        Value::Set(s) if s.frozen => Ok(()),
        Value::List(_) | Value::Dict(_) | Value::Set(_) => Err(fill_msg(
            &crate::messages::TYPE_UNHASHABLE,
            &[("type", &type_label(v))],
        )),
        Value::Tuple(items) => items.iter().try_for_each(must_hash),
        _ => Ok(()),
    }
}

/// A dict from pairs in order: a key given twice keeps its first place and
/// takes the last value, as in CPython.
fn build_dict(pairs: Vec<(Value, Value)>) -> Result<Value, String> {
    let mut out: Vec<(Value, Value)> = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        must_hash(&k)?;
        match out.iter_mut().find(|(x, _)| py_eq(x, &k)) {
            Some(slot) => slot.1 = v,
            None => out.push((k, v)),
        }
    }
    Ok(Value::dict(out))
}

/// The same for looking something up in a set, where CPython allows a set.
fn must_hash_in_set(v: &Value) -> Result<(), String> {
    match v {
        Value::Set(_) => Ok(()),
        _ => must_hash(v),
    }
}

/// Build a set from any iterable value, de-duplicating by Python equality and
/// keeping first-seen (insertion) order — matching the compiled backends.
/// The elements of any iterable value, in order (dicts yield keys) — shared by
/// `set()`, `list()`, and `tuple()`.
fn to_elements(v: &Value) -> Result<Vec<Value>, String> {
    match v {
        Value::Iter(it) => Ok(it.borrow_mut().rest()),
        Value::List(x) => Ok(x.borrow().clone()),
        Value::Set(x) => Ok(x.borrow().clone()),
        Value::Tuple(x) => Ok(x.clone()),
        Value::Str(s) => Ok(s.chars().map(|c| Value::Str(c.to_string())).collect()),
        Value::Dict(d) => Ok(d.borrow().iter().map(|(k, _)| k.clone()).collect()),
        _ => Err(fill_msg(
            &crate::messages::TYPE_NO_LEN,
            &[("type", &type_label(v))],
        )),
    }
}

/// `target[start:stop:step]` with CPython slice semantics — shared by the step
/// debugger's two evaluators (matching the compiled backends). A list/tuple
/// slice returns the same kind; a string slice returns a string.
fn slice_value(
    target: &Value,
    start: Option<i64>,
    stop: Option<i64>,
    step: Option<i64>,
) -> Result<Value, String> {
    let step = step.unwrap_or(1);
    if step == 0 {
        return Err("ValueError: slice step cannot be zero".to_string());
    }
    // Clamp one bound the way CPython's PySlice_AdjustIndices does.
    let adjust = |idx: i64, n: i64| -> i64 {
        let (lower, upper) = if step < 0 { (-1, n - 1) } else { (0, n) };
        if idx < 0 {
            (idx + n).max(lower)
        } else {
            idx.min(upper)
        }
    };
    let bounds = |n: i64| -> (i64, i64) {
        let s = match start {
            Some(v) => adjust(v, n),
            None if step < 0 => n - 1,
            None => 0,
        };
        let e = match stop {
            Some(v) => adjust(v, n),
            None if step < 0 => -1,
            None => n,
        };
        (s, e)
    };
    let in_range = |i: i64, e: i64| (step > 0 && i < e) || (step < 0 && i > e);
    match target {
        Value::List(xs) => {
            let xs = xs.borrow();
            let (s, e) = bounds(xs.len() as i64);
            let mut out = Vec::new();
            let mut i = s;
            while in_range(i, e) {
                out.push(xs[i as usize].clone());
                i += step;
            }
            Ok(Value::list(out))
        }
        Value::Tuple(xs) => {
            let (s, e) = bounds(xs.len() as i64);
            let mut out = Vec::new();
            let mut i = s;
            while in_range(i, e) {
                out.push(xs[i as usize].clone());
                i += step;
            }
            Ok(Value::Tuple(out))
        }
        Value::Str(sv) => {
            let chars: Vec<char> = sv.chars().collect();
            let (s, e) = bounds(chars.len() as i64);
            let mut out = String::new();
            let mut i = s;
            while in_range(i, e) {
                out.push(chars[i as usize]);
                i += step;
            }
            Ok(Value::Str(out))
        }
        _ => Err(fill_msg(
            &crate::messages::TYPE_NOT_SUBSCRIPTABLE,
            &[("type", &type_label(target))],
        )),
    }
}

/// True-if-less-than for sorting/min/max (numeric or lexicographic strings) —
/// same ordering as the compiled backends.
fn py_lt(a: &Value, b: &Value) -> Result<bool, String> {
    Ok(matches!(compare(BinOp::Lt, a, b)?, Value::Bool(true)))
}

/// `math.<name>` module constant (`pi`/`e`/`tau`), matching the compiled
/// backends. `None` if `name` isn't a known constant.
fn math_const(name: &str) -> Option<Value> {
    match name {
        "pi" => Some(Value::Float(std::f64::consts::PI)),
        "e" => Some(Value::Float(std::f64::consts::E)),
        "tau" => Some(Value::Float(std::f64::consts::TAU)),
        _ => None,
    }
}

/// `robot.FLIPPED` — a host-module constant: an int for a state, a float
/// for a threshold, as the compiled backends make them.
fn host_const(hm: &crate::hostmod::HostModule, name: &str) -> Result<Value, String> {
    let c = hm
        .constant_def(name)
        .ok_or_else(|| format!("{} has no attribute '{name}'", hm.name))?;
    Ok(if c.ty == crate::hostmod::HostTy::Int {
        Value::Int(c.value as i64)
    } else {
        Value::Float(c.value)
    })
}

/// `robot.tilt()` in the debugger: the step debugger has no hardware and no
/// simulator, so it answers with the table's stand-ins, the same values
/// every other host without hardware returns.
fn host_call(hm: &crate::hostmod::HostModule, func: &str, args: &[Value]) -> Result<Value, String> {
    use crate::hostmod::HostTy;
    let hf = hm
        .func(func)
        .ok_or_else(|| format!("{} has no attribute '{func}'", hm.name))?;
    if args.len() != hf.params.len() {
        return Err(format!(
            "{}.{}() takes {} argument(s), got {}",
            hm.name,
            hf.name,
            hf.params.len(),
            args.len()
        ));
    }
    Ok(match hf.ret {
        HostTy::None => Value::None,
        HostTy::Int => Value::Int(hf.stand_in as i64),
        HostTy::Bool => Value::Bool(hf.stand_in != 0.0),
        HostTy::Float => Value::Float(hf.stand_in),
        HostTy::Handler => unreachable!("a handler is a parameter, never a result"),
    })
}

/// A host call's arguments with each handler checked and replaced by a
/// placeholder. The debugger has no simulator, so no event ever fires and a
/// subscription only needs to be valid: the name of a function with no
/// arguments, as the compiled backends require.
fn host_handler_args(
    hm: &crate::hostmod::HostModule,
    func: &str,
    args: &[Expr],
    is_handler: impl Fn(&str) -> bool,
) -> Result<Vec<Expr>, String> {
    use crate::hostmod::HostTy;
    let Some(hf) = hm.func(func) else {
        return Ok(args.to_vec());
    };
    args.iter()
        .zip(
            hf.params
                .iter()
                .map(|(_, t)| *t)
                .chain(std::iter::repeat(HostTy::None)),
        )
        .map(|(a, ty)| {
            if ty != HostTy::Handler {
                return Ok(a.clone());
            }
            match &a.kind {
                ExprKind::Name(h) if is_handler(h) => Ok(Expr {
                    kind: ExprKind::Int(0),
                    ..a.clone()
                }),
                ExprKind::Name(h) => Err(crate::hostmod::handler_error(hm.name, func, Some(h))),
                _ => Err(crate::hostmod::handler_error(hm.name, func, None)),
            }
        })
        .collect()
}

/// `math.<func>(args)` — matching the compiled backends' `gen_math_call`:
/// sqrt/fabs/exp/log/log2/log10/pow and the trig family return floats,
/// floor/ceil/trunc ints.
///
/// Transcendentals ported from CORE-MATH (src/crmath.rs) are correctly
/// rounded, the same bits the compiled backends compute from the same
/// source, wherever the Stepper runs. The rest (sqrt, fabs, floor, ceil,
/// trunc) are std's f64 methods: exact operations with one right answer, so
/// the same everywhere too.
fn math_call(func: &str, args: &[Value]) -> Result<Value, String> {
    // math.pow is the one two-argument function; always float (CPython).
    if matches!(func, "pow" | "atan2" | "hypot") {
        let [a, b] = args else {
            return Err(format!("math.{func}() takes two arguments"));
        };
        let x = as_num(a).ok_or_else(|| format!("TypeError: math.{func}() needs numbers"))?;
        let y = as_num(b).ok_or_else(|| format!("TypeError: math.{func}() needs numbers"))?;
        return Ok(Value::Float(match func {
            "pow" => {
                let domain = &crate::messages::MATH_DOMAIN;
                checked_pow(x, y, domain, domain)?
            }
            "atan2" => crate::crmath::cr_atan2(x, y),
            _ => crate::crmath::cr_hypot(x, y),
        }));
    }
    let [arg] = args else {
        return Err(format!("math.{func}() takes one argument"));
    };
    let x = as_num(arg).ok_or_else(|| format!("TypeError: math.{func}() needs a number"))?;
    let r = match func {
        "sqrt" => Value::Float(x.sqrt()),
        "exp" => Value::Float(crate::crmath::cr_exp(x)),
        "log" => Value::Float(crate::crmath::cr_log(x)),
        "log2" => Value::Float(crate::crmath::cr_log2(x)),
        "log10" => Value::Float(crate::crmath::cr_log10(x)),
        "fabs" => Value::Float(x.abs()),
        "sin" => Value::Float(crate::crmath::cr_sin(x)),
        "cos" => Value::Float(crate::crmath::cr_cos(x)),
        "tan" => Value::Float(crate::crmath::cr_tan(x)),
        "asin" => Value::Float(crate::crmath::cr_asin(x)),
        "acos" => Value::Float(crate::crmath::cr_acos(x)),
        "atan" => Value::Float(crate::crmath::cr_atan(x)),
        "tanh" => Value::Float(crate::crmath::cr_tanh(x)),
        "radians" => Value::Float(x * crate::codegen::RAD_PER_DEG),
        "degrees" => Value::Float(x * crate::codegen::DEG_PER_RAD),
        "floor" => float_to_int(x.floor())?,
        "ceil" => float_to_int(x.ceil())?,
        "trunc" => float_to_int(x.trunc())?,
        "isfinite" => Value::Bool(x.is_finite()),
        "isinf" => Value::Bool(x.is_infinite()),
        "isnan" => Value::Bool(x.is_nan()),
        _ => return Err(format!("math has no function '{func}'")),
    };
    // CPython's rule for a function with no answer, or one too large: nan from
    // a number, or infinity from a finite one (at log's pole, 0, also "no
    // answer"). degrees() of a huge number is infinity there too.
    if let Value::Float(v) = r
        && !matches!(func, "degrees" | "radians")
    {
        if v.is_nan() && !x.is_nan() {
            return Err(crate::messages::MATH_DOMAIN.text.into());
        }
        if v.is_infinite() && x.is_finite() {
            let pole = func.starts_with("log");
            let m = if pole {
                &crate::messages::MATH_DOMAIN
            } else {
                &crate::messages::MATH_RANGE
            };
            return Err(m.text.into());
        }
    }
    Ok(r)
}

/// `import name1, name2, …` — `math` and `random` exist in the subset
/// (from-imports arrive colon-encoded, e.g. "random:randint"). A no-op on
/// success (the compiled backends treat it the same); a bad module is an error.
fn check_import(names: &[String]) -> Result<(), String> {
    for m in names {
        let module = m.split_once(':').map_or(m.as_str(), |(md, _)| md);
        if module != "math" && module != "random" && crate::hostmod::module(module).is_none() {
            return Err(format!(
                "module '{module}' isn't available (only {} for now)",
                crate::hostmod::available_modules()
            ));
        }
    }
    Ok(())
}

/// `sorted(seq, reverse=<expr>, key=<name>)`: one keyword or both, in
/// either order.
struct SortedCall<'a> {
    seq: &'a Expr,
    reverse: Option<&'a Expr>,
    /// A function's name, as the compiler requires: a `def`, or a builtin.
    key: Option<&'a str>,
}

/// This call's parts if it is `sorted` with keywords, so both evaluators can
/// handle the one keyword builtin. Anything else (another keyword, a `key=`
/// that isn't a name) falls through to the normal unsupported-keyword path.
fn sorted_keywords<'a>(name: &str, args: &'a [Expr]) -> Option<SortedCall<'a>> {
    if name != "sorted" || !(2..=3).contains(&args.len()) {
        return None;
    }
    let mut call = SortedCall {
        seq: &args[0],
        reverse: None,
        key: None,
    };
    for a in &args[1..] {
        match &a.kind {
            ExprKind::Kwarg(k, v) if k == "reverse" && call.reverse.is_none() => {
                call.reverse = Some(&**v);
            }
            ExprKind::Kwarg(k, v) if k == "key" && call.key.is_none() => match &v.kind {
                ExprKind::Name(f) => call.key = Some(f.as_str()),
                _ => return None,
            },
            _ => return None,
        }
    }
    Some(call)
}

/// The name the step-over mode binds each item to while it calls a `key=`
/// function. No program can spell it.
const SORT_ITEM: &str = "sorted item";

/// Builtins beyond both debug evaluators' inline core set — numeric reductions,
/// sorting, and the range/enumerate/zip materializers. Returns `Ok(None)` if
/// `name` isn't one of these, so the caller falls through to its own error.
/// Seed exactly like the WAT `$rnd_init`: odd nonzero state, churned 3x.
fn rnd_seed(s: i32) -> u64 {
    let mut st = ((s as u32 as u64) << 1) | 1;
    for _ in 0..3 {
        rnd_next(&mut st);
    }
    st
}

/// xorshift64* (12/25/27, Vigna's multiplier) — must stay bit-identical to
/// the WAT `$rnd_next`; a divergence here is a language fork.
fn rnd_next(st: &mut u64) -> u64 {
    let mut x = *st;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *st = x;
    x.wrapping_mul(2685821657736338717)
}

/// `random.<fn>(args)` in the Vm — same arms as `gen_random_call`.
fn random_call(st: &mut u64, func: &str, args: &mut [Value]) -> Result<Value, String> {
    match (func, &mut *args) {
        ("random", []) => Ok(Value::Float(
            (rnd_next(st) >> 11) as f64 * 1.110_223_024_625_156_5e-16,
        )),
        ("randint", [Value::Int(a), Value::Int(b)]) => {
            let (a, b) = (*a, *b);
            if a > b {
                return Err(crate::messages::VALUE_RANDINT_ORDER.text.into());
            }
            let span = ((b as i128) - (a as i128) + 1) as u64;
            Ok(Value::Int(a + (rnd_next(st) % span) as i64))
        }
        ("choice", [Value::List(items)]) => {
            let items = items.borrow();
            if items.is_empty() {
                return Err(crate::messages::INDEX_CHOICE_EMPTY.text.into());
            }
            let i = (rnd_next(st) % items.len() as u64) as usize;
            Ok(items[i].clone())
        }
        ("shuffle", [Value::List(items)]) => {
            let mut items = items.borrow_mut();
            let mut i = items.len().saturating_sub(1);
            while i > 0 {
                let j = (rnd_next(st) % (i as u64 + 1)) as usize;
                items.swap(i, j);
                i -= 1;
            }
            Ok(Value::None)
        }
        ("seed", [Value::Int(n)]) => {
            *st = rnd_seed(*n as i32);
            Ok(Value::None)
        }
        _ => Err(format!(
            "random.{func}() got arguments it doesn't understand"
        )),
    }
}

fn builtin_extra(name: &str, args: &[Value]) -> Result<Option<Value>, String> {
    // Bare math names bound by `from math import ...`. The COMPILER enforces
    // that the import is present (unknown function otherwise); the
    // interpreters trust programs that compile, so the name alone suffices.
    if matches!(
        name,
        "sqrt"
            | "fabs"
            | "floor"
            | "ceil"
            | "trunc"
            | "exp"
            | "log"
            | "log2"
            | "log10"
            | "pow"
            | "sin"
            | "cos"
            | "tan"
            | "asin"
            | "acos"
            | "atan"
            | "atan2"
            | "hypot"
            | "tanh"
            | "radians"
            | "degrees"
    ) {
        return math_call(name, args).map(Some);
    }
    let int_arg = |v: &Value, what: &str| {
        as_int(v).ok_or_else(|| format!("TypeError: {what} must be an integer"))
    };
    let v = match (name, args) {
        ("range", a) if (1..=3).contains(&a.len()) => {
            let (start, stop, step) = match a {
                [b] => (0, int_arg(b, "range() stop")?, 1),
                [a, b] => (int_arg(a, "range() start")?, int_arg(b, "range() stop")?, 1),
                [a, b, c] => (
                    int_arg(a, "range() start")?,
                    int_arg(b, "range() stop")?,
                    int_arg(c, "range() step")?,
                ),
                _ => unreachable!(),
            };
            if step == 0 {
                return Err("ValueError: range() step must not be zero".to_string());
            }
            let mut out = Vec::new();
            let mut i = start;
            while (step > 0 && i < stop) || (step < 0 && i > stop) {
                out.push(Value::Int(i));
                i += step;
            }
            Value::list(out)
        }
        ("sum", [v]) => sum_values(v, &Value::Int(0))?,
        ("sum", [v, start]) => sum_values(v, start)?,
        // any()/all(): the truth of the items. An iterator handed in is used
        // up entirely (to_elements), as on the other surfaces; CPython stops
        // at the item that decides (docs/PYTHON_COMPAT.md, "Iteration").
        ("any", [v]) => Value::Bool(to_elements(v)?.iter().any(Value::truthy)),
        ("all", [v]) => Value::Bool(to_elements(v)?.iter().all(Value::truthy)),
        ("min", a) if !a.is_empty() => min_max_values(a, true)?,
        ("max", a) if !a.is_empty() => min_max_values(a, false)?,
        ("sorted", [v]) => sorted_values(v, false)?,
        ("format", [v, Value::Str(spec)]) => format_value(v, spec)?,
        ("round", [v]) => round_value(v, None)?,
        ("round", [v, nd]) => round_value(v, Some(int_arg(nd, "round() ndigits")?))?,
        ("enumerate", [v]) => enumerate_values(v, 0)?,
        ("enumerate", [v, s]) => enumerate_values(v, int_arg(s, "enumerate() start")?)?,
        ("zip", [a, b]) => {
            let (ea, eb) = (to_elements(a)?, to_elements(b)?);
            let n = ea.len().min(eb.len());
            Value::list(
                (0..n)
                    .map(|i| Value::Tuple(vec![ea[i].clone(), eb[i].clone()]))
                    .collect(),
            )
        }
        _ => return Ok(None),
    };
    Ok(Some(v))
}

fn min_max_values(args: &[Value], want_min: bool) -> Result<Value, String> {
    // One iterable, or several positional args (like CPython).
    let items = if args.len() == 1 {
        to_elements(&args[0])?
    } else {
        args.to_vec()
    };
    let mut best: Option<Value> = None;
    for el in items {
        best = Some(match best {
            None => el,
            Some(b) => {
                let take = if want_min {
                    py_lt(&el, &b)?
                } else {
                    py_lt(&b, &el)?
                };
                if take { el } else { b }
            }
        });
    }
    best.ok_or_else(|| {
        format!(
            "ValueError: {}() arg is an empty sequence",
            if want_min { "min" } else { "max" }
        )
    })
}

fn sorted_values(seq: &Value, reverse: bool) -> Result<Value, String> {
    let items = to_elements(seq)?;
    let keys = items.clone();
    sort_by_keys(items, keys, reverse)
}

/// `items` as a new list, ordered by `keys` (one per item).
fn sort_by_keys(
    mut items: Vec<Value>,
    mut keys: Vec<Value>,
    reverse: bool,
) -> Result<Value, String> {
    // Stable insertion sort — same shape as the compiled backends.
    for i in 1..keys.len() {
        let mut j = i;
        while j > 0 {
            let shift = if reverse {
                py_lt(&keys[j - 1], &keys[j])?
            } else {
                py_lt(&keys[j], &keys[j - 1])?
            };
            if !shift {
                break;
            }
            keys.swap(j, j - 1);
            items.swap(j, j - 1);
            j -= 1;
        }
    }
    Ok(Value::list(items))
}

/// `format(v, spec)` — what an f-string field with a spec becomes. The
/// compiler's own spec parser, the float formats from the float's exact
/// value (decimal.rs, as on the other two surfaces), and the same padding
/// as the WASM `$str_pad` and native `p2w_format`: left, right, centre
/// (the extra space on the right), or auto (numbers right, the rest left).
fn format_value(v: &Value, spec: &str) -> Result<Value, String> {
    let (kind, prec, width, fill, align) = crate::codegen::parse_format_spec(spec)?;
    let text = if kind != 0 {
        let x = as_num(v).ok_or_else(|| {
            format!(
                "format code '{}' needs a number, not {}",
                kind as u8 as char,
                type_name(v)
            )
        })?;
        let mut out = Vec::new();
        crate::decimal::format(x, kind as u8, prec.max(0) as u32, &mut |b| out.push(b));
        String::from_utf8(out).unwrap_or_default()
    } else {
        v.py_str()
    };
    let n = text.chars().count();
    let w = width.max(0) as usize;
    if n >= w {
        return Ok(Value::Str(text));
    }
    let align = if align == 3 {
        if matches!(v, Value::Int(_) | Value::Float(_) | Value::Bool(_)) {
            1
        } else {
            0
        }
    } else {
        align
    };
    let pad = w - n;
    let left = match align {
        1 => pad,
        2 => pad / 2,
        _ => 0,
    };
    let fill = char::from_u32(fill as u32).unwrap_or(' ');
    let mut out = String::new();
    out.extend(std::iter::repeat_n(fill, left));
    out.push_str(&text);
    out.extend(std::iter::repeat_n(fill, pad - left));
    Ok(Value::Str(out))
}

fn round_value(v: &Value, ndigits: Option<i64>) -> Result<Value, String> {
    let x = as_num(v)
        .ok_or_else(|| format!("TypeError: round() needs a number, not {}", type_name(v)))?;
    match ndigits {
        None => float_to_int(x.round_ties_even()),
        // The float's exact value, rounded (decimal.rs): the same code as the
        // browser's host and the board, so 2.675 rounds to 2.67 here too.
        Some(nd) => crate::decimal::round(x, nd)
            .map(Value::Float)
            .map_err(|()| crate::messages::ROUND_OVERFLOW.text.into()),
    }
}

fn enumerate_values(seq: &Value, start: i64) -> Result<Value, String> {
    Ok(Value::list(
        to_elements(seq)?
            .into_iter()
            .enumerate()
            .map(|(i, el)| Value::Tuple(vec![Value::Int(start + i as i64), el]))
            .collect(),
    ))
}

fn make_set(v: &Value) -> Result<Value, String> {
    let items = to_elements(v)?;
    let mut out: Vec<Value> = Vec::new();
    for it in items {
        must_hash(&it)?;
        if !out.iter().any(|y| py_eq(y, &it)) {
            out.push(it);
        }
    }
    Ok(Value::set(out))
}

/// A frozenset with a set's items.
fn frozen(set: &Value) -> Value {
    match set {
        Value::Set(items) => Value::frozenset(items.borrow().clone()),
        other => other.clone(),
    }
}

/// A set-theory operation on two sets: `|` union, `&` intersection, `^`
/// symmetric difference, `-` difference. Insertion-order preserving.
fn set_binop(op: BinOp, l: &Value, r: &Value) -> Result<Value, String> {
    let op = op.base(); // an in-place form computes its base operator
    let (Value::Set(a), Value::Set(b)) = (l, r) else {
        return Err(expected_number_bin(op, l, r));
    };
    let (a, b) = (a.borrow(), b.borrow());
    let in_set = |set: &[Value], v: &Value| set.iter().any(|y| py_eq(y, v));
    let res: Vec<Value> = match op {
        BinOp::BitOr => {
            let mut v = a.clone();
            for x in b.iter() {
                if !in_set(&v, x) {
                    v.push(x.clone());
                }
            }
            v
        }
        BinOp::BitAnd => a.iter().filter(|x| in_set(&b, x)).cloned().collect(),
        BinOp::Sub => a.iter().filter(|x| !in_set(&b, x)).cloned().collect(),
        BinOp::BitXor => a
            .iter()
            .filter(|x| !in_set(&b, x))
            .chain(b.iter().filter(|x| !in_set(&a, x)))
            .cloned()
            .collect(),
        _ => unreachable!("non-set-op passed to set_binop"),
    };
    // The result is the kind on the left: a frozenset gives a frozenset.
    Ok(Value::set_like(res, l.is_frozen()))
}

/// `&`/`|`/`^`: a set operation when both sides are sets, else integer bitwise
/// (matching Python and the native backend).
fn bitwise_or_set(op: BinOp, l: &Value, r: &Value) -> Result<Value, String> {
    let op = op.base(); // an in-place form computes its base operator
    if matches!((l, r), (Value::Set(_), Value::Set(_))) {
        return set_binop(op, l, r);
    }
    // `a | b` for dicts: a new dict, a's pairs then b's; b wins on a shared
    // key, which keeps its place from a (Python 3.9's dict union).
    if let (BinOp::BitOr, Value::Dict(a), Value::Dict(b)) = (op, l, r) {
        let mut pairs = a.borrow().clone();
        for (k, v) in b.borrow().iter() {
            match pairs.iter_mut().find(|(pk, _)| py_eq(pk, k)) {
                Some(slot) => slot.1 = v.clone(),
                None => pairs.push((k.clone(), v.clone())),
            }
        }
        return Ok(Value::dict(pairs));
    }
    match (as_int(l), as_int(r)) {
        (Some(x), Some(y)) => {
            let z = match op {
                BinOp::BitOr => x | y,
                BinOp::BitAnd => x & y,
                BinOp::BitXor => x ^ y,
                _ => unreachable!(),
            };
            Ok(Value::Int(z))
        }
        _ => Err(expected_number_bin(op, l, r)),
    }
}

/// `<<` / `>>` — integer shifts (both operands integral, like Python and the
/// native/viper machine-word path). Negative shift counts are an error, as in
/// CPython; `>>` is arithmetic (sign-preserving).
fn int_shift(op: BinOp, l: &Value, r: &Value) -> Result<Value, String> {
    match (as_int(l), as_int(r)) {
        (Some(x), Some(y)) => {
            if y < 0 {
                return Err(crate::messages::SHIFT_NEGATIVE.text.into());
            }
            match op {
                BinOp::Shr => Ok(Value::Int(x >> y.min(31))),
                _ if x == 0 => Ok(Value::Int(0)),
                _ if y > 31 => Err(crate::messages::INT_OVERFLOW.text.into()),
                _ => int_result((x << y) as f64, true),
            }
        }
        _ => Err(expected_number_bin(op, l, r)),
    }
}

/// Whether every element of `a` is in `b` (both must be sets).
fn set_subset(a: &Value, b: &Value) -> Result<bool, String> {
    match (a, b) {
        (Value::Set(x), Value::Set(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            Ok(x.iter().all(|e| y.iter().any(|f| py_eq(f, e))))
        }
        _ => Err("TypeError: issubset/issuperset need a set argument".to_string()),
    }
}

/// ASCII whitespace, matching the compiled backends' `$is_space` (not Rust's
/// fuller `is_ascii_whitespace`, which also treats form-feed/vertical-tab as
/// space).
fn is_ascii_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

/// Does `sub` occur in `s` at byte offset `pos`? Shared by find/count/replace/
/// starts/ends, mirroring the runtime's `str_match_at`.
fn str_match_at(s: &[u8], pos: usize, sub: &[u8]) -> bool {
    pos + sub.len() <= s.len() && s[pos..pos + sub.len()] == *sub
}

/// Byte index of the first occurrence of `sub` in `s`, or -1. An empty `sub`
/// matches at 0 (CPython's rule).
fn str_find_idx(s: &str, sub: &str) -> i64 {
    let (b, sb) = (s.as_bytes(), sub.as_bytes());
    let (n, sl) = (b.len(), sb.len());
    let mut i = 0;
    while i + sl <= n {
        if str_match_at(b, i, sb) {
            return i as i64;
        }
        i += 1;
    }
    -1
}

/// Non-overlapping occurrences of `sub` in `s`. An empty `sub` counts every
/// gap between bytes plus the two ends (CPython's `"abc".count("") == 4`).
/// A string method's argument, type-checked. `method` is only used for the
/// error text.
fn arg_str<'a>(v: &'a Value, method: &str) -> Result<&'a str, String> {
    match v {
        Value::Str(s) => Ok(s.as_str()),
        _ => Err(format!(
            ".{method}() needs a string argument, not {}",
            type_name(v)
        )),
    }
}

fn str_count_sub(s: &str, sub: &str) -> i64 {
    let (b, sb) = (s.as_bytes(), sub.as_bytes());
    let (n, sl) = (b.len(), sb.len());
    if sl == 0 {
        return (n + 1) as i64;
    }
    let mut i = 0;
    let mut cnt = 0i64;
    while i + sl <= n {
        if str_match_at(b, i, sb) {
            cnt += 1;
            i += sl;
        } else {
            i += 1;
        }
    }
    cnt
}

/// Non-mutating string methods — strings are immutable, so there is no
/// separate mutating variant. Transforms are byte-wise and ASCII-only
/// (upper/lower/strip/capitalize/title), matching the compiled backends'
/// deliberate simplification exactly: a UTF-8 continuation/lead byte is
/// always >= 0x80 and never equals an ASCII letter, so this generalizes
/// correctly to non-ASCII text too, same as `runtime/src/lib.rs`'s
/// `str_case_shift` et al. Returns `None` if `method` isn't a string method.
/// `s.ljust(w, fill)` / `rjust` / `center`. Width counts characters.
/// CPython's center puts the odd extra fill on the left when the width is
/// odd: left = pad // 2 + (pad & width & 1).
fn str_just(s: &str, method: &str, w: &Value, fill: Option<&Value>) -> Result<Value, String> {
    let w = as_int(w).ok_or_else(|| expected_number(w))?;
    let fill = match fill {
        None | Some(Value::None) => ' ',
        Some(Value::Str(f)) if f.chars().count() == 1 => f.chars().next().unwrap(),
        Some(_) => return Err(crate::messages::TYPE_FILL_CHAR.text.to_string()),
    };
    let n = s.chars().count() as i64;
    if w <= n {
        return Ok(Value::Str(s.to_string()));
    }
    let pad = w - n;
    let left = match method {
        "ljust" => 0,
        "rjust" => pad,
        _ => pad / 2 + (pad & w & 1),
    };
    let mut out = String::new();
    out.extend(std::iter::repeat_n(fill, left as usize));
    out.push_str(s);
    out.extend(std::iter::repeat_n(fill, (pad - left) as usize));
    Ok(Value::Str(out))
}

fn str_method_val(s: &str, method: &str, args: &[Value]) -> Option<Result<Value, String>> {
    let r: Result<Value, String> = match (method, args) {
        ("upper", []) | ("lower", []) => {
            let upper = method == "upper";
            let bytes: Vec<u8> = s
                .bytes()
                .map(|c| {
                    if upper && (97..=122).contains(&c) {
                        c - 32
                    } else if !upper && (65..=90).contains(&c) {
                        c + 32
                    } else {
                        c
                    }
                })
                .collect();
            Ok(Value::Str(String::from_utf8(bytes).unwrap()))
        }
        ("strip", [Value::Str(set)])
        | ("lstrip", [Value::Str(set)])
        | ("rstrip", [Value::Str(set)]) => {
            let mut out = s;
            if method != "rstrip" {
                out = out.trim_start_matches(|c| set.contains(c));
            }
            if method != "lstrip" {
                out = out.trim_end_matches(|c| set.contains(c));
            }
            Ok(Value::Str(out.to_string()))
        }
        ("strip", [a]) | ("lstrip", [a]) | ("rstrip", [a]) if !matches!(a, Value::None) => {
            Err(crate::messages::TYPE_STRIP_ARG.text.to_string())
        }
        ("ljust", [w]) | ("rjust", [w]) | ("center", [w]) => str_just(s, method, w, None),
        ("ljust", [w, f]) | ("rjust", [w, f]) | ("center", [w, f]) => {
            str_just(s, method, w, Some(f))
        }
        ("strip", [])
        | ("lstrip", [])
        | ("rstrip", [])
        | ("strip", [_])
        | ("lstrip", [_])
        | ("rstrip", [_]) => {
            let (left, right) = (method != "rstrip", method != "lstrip");
            let b = s.as_bytes();
            let (mut start, mut end) = (0usize, b.len());
            if left {
                while start < end && is_ascii_space(b[start]) {
                    start += 1;
                }
            }
            if right {
                while end > start && is_ascii_space(b[end - 1]) {
                    end -= 1;
                }
            }
            Ok(Value::Str(
                String::from_utf8(b[start..end].to_vec()).unwrap(),
            ))
        }
        ("capitalize", []) => {
            let bytes: Vec<u8> = s
                .bytes()
                .enumerate()
                .map(|(i, c)| {
                    if i == 0 {
                        if (97..=122).contains(&c) { c - 32 } else { c }
                    } else if (65..=90).contains(&c) {
                        c + 32
                    } else {
                        c
                    }
                })
                .collect();
            Ok(Value::Str(String::from_utf8(bytes).unwrap()))
        }
        ("title", []) => {
            let mut prev_alpha = false;
            let bytes: Vec<u8> = s
                .bytes()
                .map(|c| {
                    let is_alpha = (65..=90).contains(&c) || (97..=122).contains(&c);
                    let out = if !is_alpha {
                        c
                    } else if prev_alpha {
                        if (65..=90).contains(&c) { c + 32 } else { c }
                    } else if (97..=122).contains(&c) {
                        c - 32
                    } else {
                        c
                    };
                    prev_alpha = is_alpha;
                    out
                })
                .collect();
            Ok(Value::Str(String::from_utf8(bytes).unwrap()))
        }
        ("split", []) => Ok(Value::list(
            s.split_ascii_whitespace()
                .map(|w| Value::Str(w.to_string()))
                .collect(),
        )),
        ("split", [sepv]) => match arg_str(sepv, method) {
            Err(e) => Err(e),
            Ok("") => Err(crate::messages::VALUE_EMPTY_SEPARATOR.text.to_string()),
            Ok(sep) => Ok(Value::list(
                s.split(sep).map(|w| Value::Str(w.to_string())).collect(),
            )),
        },
        ("join", [it]) => match to_elements(it) {
            Err(e) => Err(e),
            Ok(elems) => {
                let mut parts = Vec::with_capacity(elems.len());
                for (i, e) in elems.iter().enumerate() {
                    match e {
                        Value::Str(w) => parts.push(w.as_str()),
                        _ => {
                            return Some(Err(fill_msg(
                                &crate::messages::TYPE_JOIN_ITEM,
                                &[("index", &i.to_string()), ("type", &type_label(e))],
                            )));
                        }
                    }
                }
                Ok(Value::Str(parts.join(s)))
            }
        },
        ("find", [subv]) => arg_str(subv, method).map(|sub| Value::Int(str_find_idx(s, sub))),
        ("count", [subv]) => arg_str(subv, method).map(|sub| Value::Int(str_count_sub(s, sub))),
        ("index", [subv]) => arg_str(subv, method).and_then(|sub| {
            let idx = str_find_idx(s, sub);
            if idx < 0 {
                Err(crate::messages::VALUE_NOT_IN_SEQUENCE.text.to_string())
            } else {
                Ok(Value::Int(idx))
            }
        }),
        ("startswith", [p]) => arg_str(p, method).map(|p| {
            Value::Bool(p.len() <= s.len() && str_match_at(s.as_bytes(), 0, p.as_bytes()))
        }),
        ("endswith", [p]) => arg_str(p, method).map(|p| {
            let (n, pl) = (s.len(), p.len());
            Value::Bool(pl <= n && str_match_at(s.as_bytes(), n - pl, p.as_bytes()))
        }),
        ("isdigit", []) => Ok(Value::Bool(
            !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()),
        )),
        ("isalpha", []) => Ok(Value::Bool(
            !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphabetic()),
        )),
        ("zfill", [w]) => match as_int(w) {
            None => Err(expected_number(w)),
            Some(w) => {
                let w = w.max(0) as usize;
                let n = s.len();
                if n >= w {
                    Ok(Value::Str(s.to_string()))
                } else {
                    let pad = w - n;
                    let b = s.as_bytes();
                    let first = if n > 0 { b[0] } else { 0 };
                    let has_sign = first == b'+' || first == b'-';
                    let mut out = Vec::with_capacity(w);
                    if has_sign {
                        out.push(first);
                        out.extend(std::iter::repeat_n(b'0', pad));
                        out.extend_from_slice(&b[1..]);
                    } else {
                        out.extend(std::iter::repeat_n(b'0', pad));
                        out.extend_from_slice(b);
                    }
                    Ok(Value::Str(String::from_utf8(out).unwrap()))
                }
            }
        },
        ("replace", [oldv, newv]) => match (arg_str(oldv, method), arg_str(newv, method)) {
            (Ok(""), Ok(_)) => Ok(Value::Str(s.to_string())),
            (Ok(old), Ok(new)) => {
                let (b, ob) = (s.as_bytes(), old.as_bytes());
                let (n, ol) = (b.len(), ob.len());
                let mut out = Vec::new();
                let mut i = 0;
                while i < n {
                    if i + ol <= n && str_match_at(b, i, ob) {
                        out.extend_from_slice(new.as_bytes());
                        i += ol;
                    } else {
                        out.push(b[i]);
                        i += 1;
                    }
                }
                Ok(Value::Str(String::from_utf8(out).unwrap()))
            }
            (Err(e), _) | (_, Err(e)) => Err(e),
        },
        _ => return None,
    };
    Some(r)
}

/// Mutating set methods on the set's elements (the receiver is a set variable).
/// Returns `None` if `method` isn't a mutating set method.
fn set_method_mut(
    items: &std::cell::RefCell<Vec<Value>>,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    if let ("discard" | "remove", [v]) = (method, args)
        && let Err(e) = must_hash_in_set(v)
    {
        return Some(Err(e));
    }
    let mut items = items.borrow_mut();
    let r = match (method, args) {
        ("add", [v]) => match must_hash(v) {
            Err(e) => Err(e),
            Ok(()) => {
                if !items.iter().any(|y| py_eq(y, v)) {
                    items.push(v.clone());
                }
                Ok(Value::None)
            }
        },
        ("discard", [v]) => {
            items.retain(|y| !py_eq(y, v));
            Ok(Value::None)
        }
        ("remove", [v]) => match items.iter().position(|y| py_eq(y, v)) {
            Some(i) => {
                items.remove(i);
                Ok(Value::None)
            }
            None => Err(fill_msg(
                &crate::messages::KEY_MISSING,
                &[("key", &v.py_repr())],
            )),
        },
        // Our sets are insertion-ordered, so pop removes the last element.
        ("pop", []) => items
            .pop()
            .ok_or_else(|| crate::messages::KEY_POP_EMPTY_SET.text.to_string()),
        ("clear", []) => {
            items.clear();
            Ok(Value::None)
        }
        _ => return None,
    };
    Some(r)
}

/// Non-mutating set methods on a set value. Returns `None` if `recv` isn't a set
/// or `method` isn't a non-mutating set method. The argument is anything a loop
/// takes, as in CPython.
fn set_method_val(recv: &Value, method: &str, args: &[Value]) -> Option<Result<Value, String>> {
    if !matches!(recv, Value::Set(_)) {
        return None;
    }
    let other;
    let args = match args {
        [o] if !matches!(o, Value::Set(_)) => match make_set(o) {
            Ok(s) => {
                other = [s];
                &other[..]
            }
            Err(e) => return Some(Err(e)),
        },
        _ => args,
    };
    let r = match (method, args) {
        ("union", [o]) => set_binop(BinOp::BitOr, recv, o),
        ("intersection", [o]) => set_binop(BinOp::BitAnd, recv, o),
        ("difference", [o]) => set_binop(BinOp::Sub, recv, o),
        ("symmetric_difference", [o]) => set_binop(BinOp::BitXor, recv, o),
        ("issubset", [o]) => set_subset(recv, o).map(Value::Bool),
        ("issuperset", [o]) => set_subset(o, recv).map(Value::Bool),
        ("isdisjoint", [o]) => set_binop(BinOp::BitAnd, recv, o)
            .map(|both| Value::Bool(matches!(&both, Value::Set(s) if s.borrow().is_empty()))),
        ("copy", []) => match recv {
            Value::Set(items) => Ok(Value::set_like(items.borrow().clone(), items.frozen)),
            _ => unreachable!("guarded by the matches! check above"),
        },
        _ => return None,
    };
    Some(r)
}

/// Apply a binary operator to two evaluated values (shared by the VM).
fn apply_bin(op: BinOp, l: &Value, r: &Value) -> Result<Value, String> {
    match op {
        BinOp::Eq => Ok(Value::Bool(py_eq(l, r))),
        BinOp::Ne => Ok(Value::Bool(!py_eq(l, r))),
        // Restricted to `None` by the parser; never dunder-dispatched, so
        // this is correct even when called directly (bypassing Task::Bin's
        // own identity shortcut, e.g. from `watch_eval`).
        BinOp::Is => Ok(Value::Bool(
            matches!(l, Value::None) && matches!(r, Value::None),
        )),
        BinOp::IsNot => Ok(Value::Bool(
            !(matches!(l, Value::None) && matches!(r, Value::None)),
        )),
        BinOp::In => Ok(Value::Bool(contains(r, l)?)),
        BinOp::NotIn => Ok(Value::Bool(!contains(r, l)?)),
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => compare(op, l, r),
        BinOp::Add => add(l, r),
        op @ (BinOp::IAdd
        | BinOp::IMul
        | BinOp::ISub
        | BinOp::IBitOr
        | BinOp::IBitAnd
        | BinOp::IBitXor) => in_place(op, l, r),
        BinOp::MatMul => Err(matmul_unsupported(l, r)),
        BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::FloorDiv | BinOp::Mod | BinOp::Pow => {
            arith(op, l, r)
        }
        BinOp::And | BinOp::Or => unreachable!("short-circuited before apply"),
        BinOp::BitOr | BinOp::BitAnd | BinOp::BitXor => bitwise_or_set(op, l, r),
        BinOp::Shl | BinOp::Shr => int_shift(op, l, r),
    }
}

fn apply_unary(op: UnOp, v: Value) -> Result<Value, String> {
    match op {
        UnOp::Not => Ok(Value::Bool(!v.truthy())),
        UnOp::Neg => match v {
            Value::Int(n) => Ok(Value::Int(-n)),
            Value::Float(f) => Ok(Value::Float(-f)),
            Value::Bool(b) => Ok(Value::Int(if b { -1 } else { 0 })),
            _ => Err(expected_number(&v)),
        },
        // `~x` == `-x - 1` (Rust's `!` on a signed int is bitwise NOT). Ints
        // (and bools, which act as 0/1) only — matches CPython and viper.
        UnOp::Invert => match v {
            Value::Int(n) => Ok(Value::Int(!n)),
            Value::Bool(b) => Ok(Value::Int(!(b as i64))),
            _ => Err(format!(
                "TypeError: bad operand type for unary ~: '{}'",
                type_name(&v)
            )),
        },
    }
}

/// Evaluate a constant expression (for default arguments) — literals only.
fn eval_const(e: &Expr) -> Result<Value, String> {
    match &e.kind {
        ExprKind::Int(n) => Ok(Value::Int(*n)),
        ExprKind::Float(f) => Ok(Value::Float(*f)),
        ExprKind::Bool(b) => Ok(Value::Bool(*b)),
        ExprKind::Str(s) => Ok(Value::Str(s.clone())),
        ExprKind::NoneLit => Ok(Value::None),
        ExprKind::Unary(op, inner) => apply_unary(*op, eval_const(inner)?),
        _ => Err("only literal default arguments are supported in call-stack mode yet".to_string()),
    }
}

/// `isinstance(v, b)` for a built-in type name from
/// `builtins::ISINSTANCE_BUILTINS`. As in CPython, a bool is an int.
fn value_is_builtin(v: &Value, b: &str) -> bool {
    match b {
        "int" => matches!(v, Value::Int(_) | Value::Bool(_)),
        "bool" => matches!(v, Value::Bool(_)),
        "float" => matches!(v, Value::Float(_)),
        "str" => matches!(v, Value::Str(_)),
        "list" => matches!(v, Value::List(_)),
        "tuple" => matches!(v, Value::Tuple(_)),
        "set" => matches!(v, Value::Set(s) if !s.frozen),
        "frozenset" => v.is_frozen(),
        "dict" => matches!(v, Value::Dict(_)),
        _ => false,
    }
}

/// The VM's builtin functions (a curated K-12 subset).
fn call_builtin(name: &str, args: &[Value]) -> Result<Value, String> {
    match (name, args) {
        ("len", [v]) => match v {
            Value::Str(s) => Ok(Value::Int(s.chars().count() as i64)),
            Value::List(l) => Ok(Value::Int(l.borrow().len() as i64)),
            Value::Set(l) => Ok(Value::Int(l.borrow().len() as i64)),
            Value::Tuple(l) => Ok(Value::Int(l.len() as i64)),
            Value::Dict(d) => Ok(Value::Int(d.borrow().len() as i64)),
            _ => Err(fill_msg(
                &crate::messages::TYPE_NO_LEN,
                &[("type", &type_label(v))],
            )),
        },
        ("abs", [v]) => match v {
            Value::Int(n) => Ok(Value::Int(n.abs())),
            Value::Float(f) => Ok(Value::Float(f.abs())),
            Value::Bool(b) => Ok(Value::Int(if *b { 1 } else { 0 })),
            _ => Err(expected_number(v)),
        },
        ("str", [v]) => Ok(Value::Str(v.py_str())),
        ("int", [v]) => match v {
            Value::Int(n) => Ok(Value::Int(*n)),
            Value::Float(f) => float_to_int(*f),
            Value::Bool(b) => Ok(Value::Int(if *b { 1 } else { 0 })),
            Value::Str(s) => parse_int_str(s),
            _ => Err(expected_number(v)),
        },
        ("float", [v]) => match v {
            Value::Str(s) => s
                .trim()
                .parse::<f64>()
                .map(Value::Float)
                .map_err(|_| fill_msg(&crate::messages::VALUE_FLOAT_PARSE, &[("text", s)])),
            _ => as_num(v)
                .map(Value::Float)
                .ok_or_else(|| expected_number(v)),
        },
        ("bool", [v]) => Ok(Value::Bool(v.truthy())),
        ("set", []) => Ok(Value::set(Vec::new())),
        ("set", [v]) => make_set(v),
        ("frozenset", []) => Ok(Value::frozenset(Vec::new())),
        ("frozenset", [v]) => make_set(v).map(|s| frozen(&s)),
        ("list", []) => Ok(Value::list(Vec::new())),
        ("list", [v]) => Ok(Value::list(to_elements(v)?)),
        ("tuple", []) => Ok(Value::Tuple(Vec::new())),
        ("tuple", [v]) => Ok(Value::Tuple(to_elements(v)?)),
        ("dict", []) => Ok(Value::dict(Vec::new())),
        // Host-capability builtins (seed/report lower to env.* at runtime). The
        // step debugger has no host, so they no-op with a placeholder — the
        // control flow still traces; the real effect happens under Run.
        ("seed", []) => Ok(Value::Int(0)),
        ("read_temperature", []) => Ok(Value::Float(crate::builtins::SIMULATED_TEMPERATURE_C)),
        ("report", [_score, _trace]) => Ok(Value::None),
        ("evidence", [_key, _value]) => Ok(Value::None),
        ("emit_html", [_html]) => Ok(Value::None),
        ("show", [_value]) => Ok(Value::None),
        ("set_field", [_key, _value]) => Ok(Value::None),
        ("get_field", [_key]) => Ok(Value::Str(String::new())),
        // The designer's drag feature AUTHORS module-level set_position calls
        // (the IDE's pycode::upsert_position), so any drag-touched program hits
        // this on its first steps — it must trace as a no-op, not kill the
        // session (the feature's whole point is that layout is steppable).
        ("set_position", [_sel, _x, _y]) => Ok(Value::None),
        ("add_element", [_parent, _tag, _id]) => Ok(Value::None),
        ("pointer_x", []) | ("pointer_y", []) => Ok(Value::Int(0)),
        ("on_frame", [_h]) => Ok(Value::None),
        _ => match builtin_extra(name, args)? {
            Some(v) => Ok(v),
            None => Err(format!(
                "calling {name}() isn't in the step debugger's call-stack mode yet — use Run"
            )),
        },
    }
}

/// A container method against a mutable VALUE — shared by variable receivers
/// (`xs.append(..)`, via the scope slot) and attribute receivers
/// (`self.tricks.append(..)`, via the instance's attrs cell).
fn container_method(recv: &mut Value, method: &str, args: Vec<Value>) -> Result<Value, String> {
    if !cpython_has_method(recv, method) {
        return Err(fill_msg(
            &crate::messages::ATTR_MISSING,
            &[("type", &type_label(recv)), ("name", method)],
        ));
    }
    let unsupported =
        || format!(".{method}() isn't in the step debugger's call-stack mode yet — use Run");
    match recv {
        Value::List(items) => {
            let mut items = items.borrow_mut();
            match (method, args.as_slice()) {
                ("append", [v]) => {
                    items.push(v.clone());
                    Ok(Value::None)
                }
                ("clear", []) => {
                    items.clear();
                    Ok(Value::None)
                }
                // The first element equal to `v` (by ==, so 2.0 finds a 2).
                ("remove", [v]) => match items.iter().position(|y| py_eq(y, v)) {
                    Some(i) => {
                        items.remove(i);
                        Ok(Value::None)
                    }
                    None => Err(crate::messages::VALUE_LIST_REMOVE.text.into()),
                },
                ("pop", []) => items
                    .pop()
                    .ok_or_else(|| crate::messages::INDEX_POP_EMPTY.text.to_string()),
                ("pop", [i]) => {
                    // CPython checks emptiness before the index.
                    if items.is_empty() {
                        return Err(crate::messages::INDEX_POP_EMPTY.text.into());
                    }
                    let i = as_int(i).ok_or_else(|| expected_number(i))?;
                    let n = items.len() as i64;
                    let real = if i < 0 { i + n } else { i };
                    if real < 0 || real >= n {
                        return Err(crate::messages::INDEX_POP_RANGE.text.into());
                    }
                    Ok(items.remove(real as usize))
                }
                // Stable insertion sort via `py_lt` — same shape as `sorted()`.
                // On a copy: if two can't be compared, the list stays as it was.
                ("sort", []) => {
                    let mut sorted = items.clone();
                    for i in 1..sorted.len() {
                        let mut j = i;
                        while j > 0 && py_lt(&sorted[j], &sorted[j - 1])? {
                            sorted.swap(j, j - 1);
                            j -= 1;
                        }
                    }
                    *items = sorted;
                    Ok(Value::None)
                }
                ("reverse", []) => {
                    items.reverse();
                    Ok(Value::None)
                }
                ("extend", [it]) => {
                    items.extend(to_elements(it)?);
                    Ok(Value::None)
                }
                ("insert", [idx, v]) => {
                    let i = as_int(idx).ok_or_else(|| expected_number(idx))?;
                    let n = items.len() as i64;
                    let real = i.clamp(0, n);
                    items.insert(real as usize, v.clone());
                    Ok(Value::None)
                }
                ("count", [v]) => Ok(Value::Int(
                    items.iter().filter(|x| py_eq(x, v)).count() as i64
                )),
                ("index", [v]) => items
                    .iter()
                    .position(|x| py_eq(x, v))
                    .map(|i| Value::Int(i as i64))
                    .ok_or_else(|| crate::messages::VALUE_NOT_IN_SEQUENCE.text.to_string()),
                ("copy", []) => Ok(Value::list(items.clone())),
                _ => Err(unsupported()),
            }
        }
        // Tuples are immutable, so only the non-mutating element queries apply.
        Value::Tuple(items) => match (method, args.as_slice()) {
            ("count", [v]) => Ok(Value::Int(
                items.iter().filter(|x| py_eq(x, v)).count() as i64
            )),
            ("index", [v]) => items
                .iter()
                .position(|x| py_eq(x, v))
                .map(|i| Value::Int(i as i64))
                .ok_or_else(|| crate::messages::VALUE_NOT_IN_SEQUENCE.text.to_string()),
            _ => Err(unsupported()),
        },
        Value::Set(items) => {
            if args.len() > 1
                && matches!(
                    method,
                    "union"
                        | "intersection"
                        | "difference"
                        | "update"
                        | "intersection_update"
                        | "difference_update"
                )
            {
                return Err(crate::messages::TYPE_SET_ONE_ARGUMENT.text.to_string());
            }
            if let Some(res) = set_method_mut(items, method, &args) {
                return res;
            }
            // The in-place forms: the operator, and the set takes the result.
            let in_place = match method {
                "update" => Some(BinOp::BitOr),
                "intersection_update" => Some(BinOp::BitAnd),
                "difference_update" => Some(BinOp::Sub),
                "symmetric_difference_update" => Some(BinOp::BitXor),
                _ => None,
            };
            if let (Some(op), [o]) = (in_place, args.as_slice()) {
                let other = match o {
                    Value::Set(_) => o.clone(),
                    _ => make_set(o)?,
                };
                let result = set_binop(op, &Value::Set(items.clone()), &other)?;
                let Value::Set(result) = result else {
                    unreachable!("set_binop makes a set")
                };
                let result = result.borrow().clone();
                *items.borrow_mut() = result;
                return Ok(Value::None);
            }
            // Non-mutating methods need the value; clone the set and dispatch.
            let recv = Value::Set(items.clone());
            set_method_val(&recv, method, &args).unwrap_or_else(|| Err(unsupported()))
        }
        Value::Dict(pairs) => {
            let mut pairs = pairs.borrow_mut();
            if let ("get" | "pop" | "setdefault", [k, ..]) = (method, args.as_slice()) {
                must_hash(k)?;
            }
            match (method, args.as_slice()) {
                ("get", [k] | [k, _]) => Ok(pairs
                    .iter()
                    .find(|(dk, _)| py_eq(dk, k))
                    .map(|(_, v)| v.clone())
                    .or_else(|| args.get(1).cloned())
                    .unwrap_or(Value::None)),
                ("pop", [k, default]) => match pairs.iter().position(|(dk, _)| py_eq(dk, k)) {
                    Some(i) => Ok(pairs.remove(i).1),
                    None => Ok(default.clone()),
                },
                ("pop", [k]) => match pairs.iter().position(|(dk, _)| py_eq(dk, k)) {
                    Some(i) => Ok(pairs.remove(i).1),
                    None => Err(fill_msg(
                        &crate::messages::KEY_MISSING,
                        &[("key", &k.py_repr())],
                    )),
                },
                ("update", [other]) => {
                    let Value::Dict(extra) = other else {
                        return Err(match other {
                            Value::Str(_) | Value::List(_) | Value::Set(_) | Value::Tuple(_) => {
                                crate::messages::TYPE_UPDATE_PAIRS.text.to_string()
                            }
                            _ => fill_msg(
                                &crate::messages::TYPE_OBJ_NOT_ITERABLE,
                                &[("type", &type_label(other))],
                            ),
                        });
                    };
                    for (k, v) in extra.borrow().iter() {
                        match pairs.iter_mut().find(|(dk, _)| py_eq(dk, k)) {
                            Some(slot) => slot.1 = v.clone(),
                            None => pairs.push((k.clone(), v.clone())),
                        }
                    }
                    Ok(Value::None)
                }
                ("clear", []) => {
                    pairs.clear();
                    Ok(Value::None)
                }
                ("setdefault", [k, default]) => match pairs.iter().find(|(dk, _)| py_eq(dk, k)) {
                    Some((_, v)) => Ok(v.clone()),
                    None => {
                        pairs.push((k.clone(), default.clone()));
                        Ok(default.clone())
                    }
                },
                ("keys", []) => Ok(Value::list(pairs.iter().map(|(k, _)| k.clone()).collect())),
                ("values", []) => Ok(Value::list(pairs.iter().map(|(_, v)| v.clone()).collect())),
                ("items", []) => Ok(Value::list(
                    pairs
                        .iter()
                        .map(|(k, v)| Value::Tuple(vec![k.clone(), v.clone()]))
                        .collect(),
                )),
                _ => Err(unsupported()),
            }
        }
        Value::Str(s) => {
            str_method_val(s.as_str(), method, &args).unwrap_or_else(|| Err(unsupported()))
        }
        // `x.is_integer()`: a finite float with no fraction.
        Value::Float(f) if method == "is_integer" && args.is_empty() => {
            Ok(Value::Bool(f.is_finite() && f.trunc() == *f))
        }
        _ => Err(unsupported()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run a program to completion (stepping one statement at a time) and return
    /// its output — asserting it actually finished.
    fn run_to_end(src: &str) -> String {
        let mut s = Stepper::new(src).expect("parse");
        let mut guard = 0;
        while s.is_paused() {
            s.step();
            guard += 1;
            assert!(guard < 100_000, "ran away");
        }
        assert_eq!(*s.status(), Status::Finished, "did not finish cleanly");
        s.output().to_string()
    }

    #[test]
    fn steps_assignment_and_print() {
        assert_eq!(run_to_end("x = 5\nprint(x)\n"), "5\n");
    }

    /// A comparison's value is whatever the dunder returns (NumPy's `==` is
    /// an array), the right operand's reflected dunder answers when the
    /// left has none (`2 < v` is `v.__gt__(2)`), and `__ne__` runs for `!=`.
    #[test]
    fn comparisons_return_the_dunders_value() {
        let src = "class V:\n    def __init__(self, xs):\n        self.xs = xs\n\
                   \x20   def __eq__(self, other):\n        out = []
        for x in self.xs:
            out.append(x == other)
        return out\n\
                   \x20   def __lt__(self, other):\n        out = []
        for x in self.xs:
            out.append(x < other)
        return out\n\
                   \x20   def __gt__(self, other):\n        out = []
        for x in self.xs:
            out.append(x > other)
        return out\n\
                   class N:\n    def __ne__(self, other):\n        return \"ne called\"\n\
                   v = V([1, 2, 3])\nprint(v == 2, v < 3, v > 1, 2 < v)\nprint(N() != 5)\n\
                   if v == 2:\n    print(\"a non-empty list is true\")\nprint(5 == 5, \"a\" < \"b\", 2 >= 3)\n";
        assert_eq!(
            vm_run(src),
            "[False, True, False] [True, True, False] [False, True, True] [False, False, True]\n\
             ne called\na non-empty list is true\nTrue True False\n"
        );
    }

    /// Iteration without exceptions: iter() and next() on the built-in
    /// sequences, an instance gone through via its __iter__, builtins that
    /// walk iterables, and an iterator a `break` leaves part-used. CPython's
    /// output, minus the address CPython puts in an iterator's repr.
    #[test]
    fn iteration_matches_cpython() {
        let src = "class Rows:\n    def __init__(self, rows):\n        self.rows = rows\n\n    def __iter__(self):\n        return iter(self.rows)\n\n\nr = Rows([3, 1, 2])\nit = iter([10, 20, 30, 40])\nfor x in it:\n    if x == 20:\n        break\nprint(next(it), next(it), next(it, \"done\"))\ndoubled = []\nfor x in r:\n    doubled.append(x * 2)\nprint(doubled, sorted(r), min(r), max(r), sum(r))\nprint(list(enumerate(r)), list(zip(r, \"abc\")), any(r), all(r), set(r), tuple(r))\nprint(\"-\".join(iter([\"a\", \"b\"])), list(iter({\"k\": 1, \"j\": 2})), list(iter((1, 2))), list(iter(\"hi\")))\nd = iter({\"a\": 1})\nprint(next(d), next(d, None))\nprint(iter([1]), iter((1,)), iter(\"x\"), iter({}), iter({1}))\nprint(list(iter(iter([5]))), [iter([1])], str(iter({1})))\n";
        assert_eq!(
            vm_run(src),
            "30 40 done\n[6, 2, 4] [1, 2, 3] 1 3 6\n[(0, 3), (1, 1), (2, 2)] [(3, 'a'), (1, 'b'), (2, 'c')] True True {1, 2, 3} (3, 1, 2)\na-b ['k', 'j'] [1, 2] ['h', 'i']\na None\n<list_iterator object> <tuple_iterator object> <str_ascii_iterator object> <dict_keyiterator object> <set_iterator object>\n[5] [<list_iterator object>] <set_iterator object>\n"
        );
    }

    /// `@property` reads as an attribute, stepping into the method as in
    /// CPython (inheritance and chaining included).
    #[test]
    fn properties_read_as_attributes() {
        let src = "class Mat:\n    def __init__(self, rows):\n        self.rows = rows\n\
                   \x20   @property\n    def shape(self):\n        return (len(self.rows), len(self.rows[0]))\n\
                   \x20   @property\n    def first(self):\n        return Mat([self.rows[0]])\n\
                   class Sq(Mat):\n    @property\n    def size(self):\n        return self.shape[0]\n\
                   a = Mat([[1, 2, 3], [4, 5, 6]])\nprint(a.shape, a.first.shape, a.shape[0] * 2)\n\
                   print(Sq([[1, 2], [3, 4]]).size)\n";
        assert_eq!(vm_run(src), "(2, 3) (1, 3) 4\n2\n");
    }

    /// Format specs work in the step debugger, the same text as Run and
    /// CPython: every float type from the exact value, widths and fills.
    #[test]
    fn format_specs_match_cpython() {
        let src = "x = 0.000123456\n\
                   print(f\"{x:.3e}\", f\"{x:g}\", f\"{x:E}\", f\"{6.02e23:.2e}\")\n\
                   print(f\"{100.0:.3}\", f\"{3.14159:.3}\", f\"{9.9996:.3g}\", f\"{1234567.0:g}\")\n\
                   print(f\"{0.125:.1%}\", f\"{7:%}\", f\"{5:.2e}\", f\"{-0.0:g}\")\n\
                   print(f\"[{3.14159:>10.3e}]\", f\"[{0.5:*^9.1%}]\", f\"[{2.5:<8g}]\")\n\
                   print(\"{:.4g}\".format(2.675), format(1e-7, \".2e\"), f\"{2.675:.2f}|{42:5d}|{'ab':>4}|\")\n";
        assert_eq!(
            vm_run(src),
            "1.235e-04 0.000123456 1.234560E-04 6.02e+23\n\
             1e+02 3.14 10 1.23457e+06\n\
             12.5% 700.000000% 5.00e+00 -0\n\
             [ 3.142e+00] [**50.0%**] [2.5     ]\n\
             2.675 1.00e-07 2.67|   42|  ab|\n"
        );
    }

    /// An instance inside a list, tuple or dict shows its own __repr__, as in
    /// CPython (it used to show `<P object>` here, a debugger-only narrowing).
    #[test]
    fn containers_show_their_instances_repr() {
        let src = "class P:\n    def __init__(self, x):\n        self.x = x\n\
                   \x20   def __repr__(self):\n        return \"P(\" + repr(self.x) + \")\"\n\
                   class Q:\n    pass\n\
                   class G:\n    def __getitem__(self, key):\n        return key\n\
                   g = G()\na = P(1)\nprint([a, P(\"s\")], (a,), {\"k\": a})\n\
                   print(g[0, 2:], [[a], (P(2.5), 3)])\n\
                   print(repr([a]), str({1: a}), len(str([Q()])) > 0)\n";
        assert_eq!(
            vm_run(src),
            "[P(1), P('s')] (P(1),) {'k': P(1)}\n\
             (0, slice(2, None, None)) [[P(1)], (P(2.5), 3)]\n\
             [P(1)] {1: P(1)} True\n"
        );
    }

    /// `//` and `%` round toward minus infinity, so a negative divisor gives
    /// CPython's signs; divmod is the pair (a prelude function).
    #[test]
    fn floor_division_signs_and_divmod() {
        assert_eq!(
            vm_run(
                "print(7 // -2, 7 % -2, -7 // 2, -7 % 2, -7 // -2, -7 % -2)\n\
                 print(divmod(7, -2), divmod(-7.5, 2), divmod(10, 0.75))\n"
            ),
            "-4 -1 -4 1 3 -1\n(-4, -1) (-4.0, 0.5) (13.0, 0.25)\n"
        );
    }

    /// print evaluates every argument before writing any, as CPython does:
    /// the list shows after the pop.
    #[test]
    fn print_evaluates_all_arguments_first() {
        assert_eq!(
            vm_run("l = [1, 2, 3]\nprint(l, l.pop())\nx = [5]\nprint(x, x.append(6), x)\n"),
            "[1, 2] 3\n[5, 6] None [5, 6]\n"
        );
    }

    /// `obj[1:3]` and `obj[i, 1:3]` hand __getitem__ a `slice`, as in CPython
    /// (and as on the other two surfaces). On the Vm, which runs classes.
    #[test]
    fn slices_reach_getitem() {
        let src = "class G:\n    def __getitem__(self, key):\n        return key\n\
                   g = G()\nprint(g[1:3], g[::-1], g[0, 2:][1])\n\
                   k = g[:4]\nprint(isinstance(k, slice), k.stop, k.indices(10), slice(3))\n\
                   print([1, 2, 3][None:2])\n";
        assert_eq!(
            vm_run(src),
            "slice(1, 3, None) slice(None, None, -1) slice(2, None, None)\n\
             True 4 (0, 4, 1) slice(None, 3, None)\n[1, 2]\n"
        );
    }

    /// round(x, n) works from the float's exact value, as on the other two
    /// surfaces: 2.675 is 2.67499…, so it rounds down.
    #[test]
    fn round_uses_the_exact_value() {
        assert_eq!(
            run_to_end("print(round(2.675, 2), round(25.0, -1), round(-0.001, 2))\n"),
            "2.67 20.0 -0.0\n"
        );
    }

    #[test]
    fn a_plain_function_alias_steps_like_calling_it_directly() {
        assert_eq!(
            run_to_end("def double(x):\n    return x * 2\ng = double\nprint(g(7))\n"),
            "14\n"
        );
    }

    #[test]
    fn a_callback_parameter_steps_like_calling_it_directly() {
        assert_eq!(
            run_to_end(
                "def double(x):\n    return x * 2\ndef apply(f, x):\n    return f(x)\nprint(apply(double, 5))\n"
            ),
            "10\n"
        );
    }

    #[test]
    fn list_tuple_dict_constructors_in_the_step_debugger() {
        assert_eq!(run_to_end("print(list(\"abc\"))\n"), "['a', 'b', 'c']\n");
        assert_eq!(run_to_end("print(tuple([1, 2]))\n"), "(1, 2)\n");
        assert_eq!(run_to_end("print(list())\n"), "[]\n");
        assert_eq!(
            run_to_end("d = dict()\nd[\"a\"] = 1\nprint(d)\n"),
            "{'a': 1}\n"
        );
    }

    #[test]
    fn sequence_repetition_in_the_step_debugger() {
        assert_eq!(run_to_end("print(\"=\" * 5)\n"), "=====\n");
        assert_eq!(run_to_end("print(3 * \"ab\")\n"), "ababab\n");
        assert_eq!(run_to_end("print([0] * 3)\n"), "[0, 0, 0]\n");
        assert_eq!(run_to_end("print(2 * [1, 2])\n"), "[1, 2, 1, 2]\n");
    }

    #[test]
    fn slicing_in_the_step_debugger() {
        // Lists, strings, negative bounds, and steps (incl. the reverse slice
        // that `reversed()` and starred unpack desugar to).
        assert_eq!(run_to_end("print([1, 2, 3, 4][1:3])\n"), "[2, 3]\n");
        assert_eq!(run_to_end("print([1, 2, 3, 4][:2])\n"), "[1, 2]\n");
        assert_eq!(run_to_end("print([1, 2, 3, 4][2:])\n"), "[3, 4]\n");
        assert_eq!(run_to_end("print([1, 2, 3, 4][-2:])\n"), "[3, 4]\n");
        assert_eq!(run_to_end("print([1, 2, 3][::-1])\n"), "[3, 2, 1]\n");
        assert_eq!(run_to_end("print(\"hello\"[1:4])\n"), "ell\n");
        assert_eq!(run_to_end("print(\"abc\"[::-1])\n"), "cba\n");
    }

    #[test]
    fn reversed_and_starred_unpack_now_run_in_the_stepper() {
        // Both desugar to slices, so both work now that slicing is in.
        assert_eq!(
            run_to_end("for x in reversed([1, 2, 3]):\n    print(x)\n"),
            "3\n2\n1\n"
        );
        assert_eq!(
            run_to_end("a, *rest = [1, 2, 3, 4]\nprint(a)\nprint(rest)\n"),
            "1\n[2, 3, 4]\n"
        );
    }

    #[test]
    fn closures_run_in_the_step_debugger() {
        // The debugger runs the same closure conversion as the compiler, so
        // captures behave identically here (values match CPython).
        assert_eq!(
            run_to_end(
                "def outer():\n    x = 5\n    def inner():\n        return x + 1\n    return inner()\nprint(outer())\n"
            ),
            "6\n"
        );
        assert_eq!(
            run_to_end(
                "def f(n):\n    def dbl():\n        return n * 2\n    return dbl()\nprint(f(21))\n"
            ),
            "42\n"
        );
        // A rebind before the call is seen, like Python's cell capture.
        assert_eq!(
            run_to_end(
                "def f():\n    x = 1\n    def s():\n        return x\n    x = 2\n    return s()\nprint(f())\n"
            ),
            "2\n"
        );
    }

    #[test]
    fn float_display_matches_cpython_in_the_debugger() {
        assert_eq!(run_to_end("print(1.5)\n"), "1.5\n");
        assert_eq!(run_to_end("print(3.0)\n"), "3.0\n");
        assert_eq!(run_to_end("print(1234567.891)\n"), "1234567.891\n"); // was ...061467
        assert_eq!(run_to_end("print(0.00001)\n"), "1e-05\n");
        assert_eq!(
            run_to_end("print([0.1, 2.0, 0.25])\n"),
            "[0.1, 2.0, 0.25]\n"
        );
        assert_eq!(run_to_end("print(10.0 / 4.0)\n"), "2.5\n");
    }

    #[test]
    fn import_math_in_the_step_debugger() {
        assert_eq!(run_to_end("import math\nprint(math.sqrt(9.0))\n"), "3.0\n");
        assert_eq!(run_to_end("import math\nprint(math.floor(3.7))\n"), "3\n");
        assert_eq!(run_to_end("import math\nprint(math.ceil(3.2))\n"), "4\n");
        // A constant, and a value named `math` shadows the module (like CPython).
        assert_eq!(
            run_to_end("import math\nx = math.pi\nprint(x > 3.14)\nprint(x < 3.15)\n"),
            "True\nTrue\n"
        );
        // math inside a function body (the atomic executor).
        assert_eq!(
            run_to_end("import math\ndef h(n):\n    return math.sqrt(n)\nprint(h(16.0))\n"),
            "4.0\n"
        );
        // An unavailable module is a clean error, not a crash.
        let mut s = Stepper::new("import pandas\n").unwrap();
        while s.is_paused() {
            s.step();
        }
        assert!(matches!(s.status(), Status::Error { message, .. } if message.contains("pandas")));
    }

    #[test]
    fn slicing_and_unpack_inside_a_called_function() {
        // Exercises the atomic step-over executor used for function bodies.
        let src = "def head(xs):\n    a, *rest = xs\n    return a\n\
                   def mid(s):\n    return s[1:-1]\n\
                   print(head([10, 20, 30]))\nprint(mid(\"hello\"))\n";
        assert_eq!(run_to_end(src), "10\nell\n");
    }

    #[test]
    fn range_and_reduction_builtins_in_the_step_debugger() {
        assert_eq!(run_to_end("print(list(range(4)))\n"), "[0, 1, 2, 3]\n");
        assert_eq!(
            run_to_end("print(sorted(list(range(5))))\n"),
            "[0, 1, 2, 3, 4]\n"
        );
        assert_eq!(run_to_end("print(sum([1, 2, 3]))\n"), "6\n");
        assert_eq!(run_to_end("print(min([3, 1, 2]))\n"), "1\n");
        assert_eq!(run_to_end("print(max(4, 9, 2))\n"), "9\n");
        assert_eq!(run_to_end("print(sorted([3, 1, 2]))\n"), "[1, 2, 3]\n");
        assert_eq!(
            run_to_end("print(sorted([3, 1, 2], reverse=True))\n"),
            "[3, 2, 1]\n"
        );
        assert_eq!(
            run_to_end("print(sorted([3, 1, 2], reverse=False))\n"),
            "[1, 2, 3]\n"
        );
        assert_eq!(run_to_end("print(round(3.7))\n"), "4\n");
        assert_eq!(run_to_end("print(round(2.5))\n"), "2\n");
        assert_eq!(
            run_to_end("for i, x in enumerate([\"a\", \"b\"]):\n    print(i, x)\n"),
            "0 a\n1 b\n"
        );
        assert_eq!(
            run_to_end("for a, b in zip([1, 2], [3, 4]):\n    print(a, b)\n"),
            "1 3\n2 4\n"
        );
    }

    #[test]
    fn del_removes_list_and_dict_items() {
        // `del` desugars to a discarded `.pop(...)`; the step debugger must
        // execute both the list-index and dict-key forms.
        let src = "xs = [1, 2, 3, 4]\ndel xs[1]\nprint(xs)\n\
                   d = {\"a\": 1, \"b\": 2}\ndel d[\"a\"]\nprint(len(d))\nprint(d[\"b\"])\n";
        assert_eq!(run_to_end(src), "[1, 3, 4]\n1\n2\n");
    }

    #[test]
    fn each_step_advances_one_statement() {
        let mut s = Stepper::new("a = 1\nb = 2\nprint(a + b)\n").unwrap();
        assert_eq!(s.current_line(), Some(1));
        s.step(); // a = 1
        assert_eq!(s.current_line(), Some(2));
        s.step(); // b = 2
        assert_eq!(s.current_line(), Some(3));
        s.step(); // print
        assert_eq!(*s.status(), Status::Finished);
        assert_eq!(s.output(), "3\n");
    }

    #[test]
    fn arithmetic_matches_python() {
        assert_eq!(run_to_end("print(7 // 2)\n"), "3\n");
        assert_eq!(run_to_end("print(7 / 2)\n"), "3.5\n"); // true division -> float
        assert_eq!(run_to_end("print(7 % 3)\n"), "1\n");
        assert_eq!(run_to_end("print(-7 % 3)\n"), "2\n"); // divisor's sign
        assert_eq!(run_to_end("print(2 ** 10)\n"), "1024\n");
        assert_eq!(run_to_end("print(5.0)\n"), "5.0\n"); // float keeps .0
    }

    #[test]
    fn and_or_return_operands() {
        assert_eq!(run_to_end("print(2 and 1)\n"), "1\n");
        assert_eq!(run_to_end("print(0 or 7)\n"), "7\n");
    }

    #[test]
    fn loops_and_break_continue() {
        // sum 1..5 -> 15
        let src = "total = 0\nfor i in range(1, 6):\n    total = total + i\nprint(total)\n";
        assert_eq!(run_to_end(src), "15\n");

        // continue skips evens, break stops at 7
        let src = "i = 0\nwhile i < 100:\n    i = i + 1\n    if i % 2 == 0:\n        continue\n    if i > 7:\n        break\n    print(i)\n";
        assert_eq!(run_to_end(src), "1\n3\n5\n7\n");
    }

    #[test]
    fn lists_dicts_indexing_and_methods() {
        assert_eq!(
            run_to_end("xs = [1, 2, 3]\nxs[0] = 9\nprint(xs[0])\n"),
            "9\n"
        );
        assert_eq!(
            run_to_end("xs = [1]\nxs.append(2)\nprint(xs)\n"),
            "[1, 2]\n"
        );
        assert_eq!(
            run_to_end("d = {\"a\": 1}\nd[\"b\"] = 2\nprint(d[\"b\"])\n"),
            "2\n"
        );
        assert_eq!(run_to_end("print(\"cat\" in \"category\")\n"), "True\n");
    }

    #[test]
    fn string_methods_in_the_step_debugger() {
        // Closes the step debugger's string-method gap (this session's
        // native closure for the same gap): every method here must agree
        // byte-for-byte with the compiled backends (see BACKEND_DIVERGENCE.md).
        assert_eq!(run_to_end("print('Hello'.upper())\n"), "HELLO\n");
        assert_eq!(run_to_end("print('Hello'.lower())\n"), "hello\n");
        assert_eq!(run_to_end("print('  hi  '.strip())\n"), "hi\n");
        assert_eq!(run_to_end("print('  hi  '.lstrip())\n"), "hi  \n");
        assert_eq!(run_to_end("print('  hi  '.rstrip())\n"), "  hi\n");
        assert_eq!(
            run_to_end("print('hello world'.capitalize())\n"),
            "Hello world\n"
        );
        assert_eq!(
            run_to_end("print('hello world'.title())\n"),
            "Hello World\n"
        );
        assert_eq!(run_to_end("print('a b  c'.split())\n"), "['a', 'b', 'c']\n");
        assert_eq!(
            run_to_end("print('a,b,,c'.split(','))\n"),
            "['a', 'b', '', 'c']\n"
        );
        assert_eq!(run_to_end("print(','.join(['a', 'b', 'c']))\n"), "a,b,c\n");
        assert_eq!(run_to_end("print('abcabc'.find('bc'))\n"), "1\n");
        assert_eq!(run_to_end("print('abcabc'.find('zz'))\n"), "-1\n");
        assert_eq!(run_to_end("print('abcabc'.count('bc'))\n"), "2\n");
        assert_eq!(run_to_end("print('abcabc'.index('bc'))\n"), "1\n");
        assert_eq!(run_to_end("print('abc'.startswith('ab'))\n"), "True\n");
        assert_eq!(run_to_end("print('abc'.endswith('bc'))\n"), "True\n");
        assert_eq!(run_to_end("print('123'.isdigit())\n"), "True\n");
        assert_eq!(run_to_end("print('abc'.isalpha())\n"), "True\n");
        assert_eq!(run_to_end("print('42'.zfill(5))\n"), "00042\n");
        assert_eq!(run_to_end("print('-42'.zfill(5))\n"), "-0042\n");
        assert_eq!(
            run_to_end("print('abcabc'.replace('a', 'X'))\n"),
            "XbcXbc\n"
        );
        // A literal receiver (not a variable) — exercises the general
        // (non-Name) dispatch path, not the name-bound one.
        assert_eq!(run_to_end("print('ABC'.lower())\n"), "abc\n");
    }

    #[test]
    fn string_index_of_a_missing_substring_errors_in_the_step_debugger() {
        let mut s = Stepper::new("'abc'.index('zz')\n").unwrap();
        while s.is_paused() {
            s.step();
        }
        assert!(matches!(s.status(), Status::Error { message, .. } if message.contains("not in")));
    }

    #[test]
    fn list_methods_in_the_step_debugger() {
        assert_eq!(
            run_to_end("xs = [3, 1, 2]\nxs.sort()\nprint(xs)\n"),
            "[1, 2, 3]\n"
        );
        assert_eq!(
            run_to_end("xs = [1, 2, 3]\nxs.reverse()\nprint(xs)\n"),
            "[3, 2, 1]\n"
        );
        assert_eq!(
            run_to_end("xs = [1, 2]\nxs.extend([3, 4])\nprint(xs)\n"),
            "[1, 2, 3, 4]\n"
        );
        assert_eq!(
            run_to_end("xs = [1, 2, 3]\nxs.insert(1, 9)\nprint(xs)\n"),
            "[1, 9, 2, 3]\n"
        );
        assert_eq!(run_to_end("xs = [1, 2, 1, 3]\nprint(xs.count(1))\n"), "2\n");
        assert_eq!(run_to_end("xs = [1, 2, 3]\nprint(xs.index(2))\n"), "1\n");
    }

    #[test]
    fn dict_methods_in_the_step_debugger() {
        assert_eq!(
            run_to_end("d = {\"a\": 1}\nd.update({\"b\": 2})\nprint(d)\n"),
            "{'a': 1, 'b': 2}\n"
        );
        assert_eq!(run_to_end("d = {\"a\": 1}\nd.clear()\nprint(d)\n"), "{}\n");
        assert_eq!(
            run_to_end(
                "d = {\"a\": 1}\nprint(d.setdefault(\"a\", 9))\nprint(d.setdefault(\"b\", 9))\nprint(d)\n"
            ),
            "1\n9\n{'a': 1, 'b': 9}\n"
        );
        assert_eq!(
            run_to_end("d = {\"a\": 1, \"b\": 2}\nprint(d.keys())\n"),
            "['a', 'b']\n"
        );
        assert_eq!(
            run_to_end("d = {\"a\": 1, \"b\": 2}\nprint(d.values())\n"),
            "[1, 2]\n"
        );
        assert_eq!(
            run_to_end("d = {\"a\": 1, \"b\": 2}\nprint(d.items())\n"),
            "[('a', 1), ('b', 2)]\n"
        );
    }

    #[test]
    fn container_methods_also_work_inside_a_called_function() {
        // The atomic step-over executor (`eval_method`) is a SEPARATE, smaller
        // interpreter from the step machine above — it must support the same
        // methods or a call inside a user function would silently diverge.
        let src = "def f(xs):\n    xs.sort()\n    return xs\nprint(f([3, 1, 2]))\n\
                   def g(s):\n    return s.upper()\nprint(g('ok'))\n";
        assert_eq!(run_to_end(src), "[1, 2, 3]\nOK\n");
    }

    #[test]
    fn variables_panel_reflects_scope() {
        let mut s = Stepper::new("x = 10\ny = x * 2\n").unwrap();
        s.step(); // x = 10
        s.step(); // y = 20
        let vars = s.variables();
        assert_eq!(
            vars,
            vec![("x".into(), "10".into()), ("y".into(), "20".into())]
        );
    }

    #[test]
    fn watch_evaluates_in_current_scope() {
        let mut s = Stepper::new("xs = [3, 1, 2]\ntotal = 6\n").unwrap();
        s.step(); // xs = ...
        s.step(); // total = 6
        assert_eq!(s.eval_watch("len(xs)").unwrap(), "3");
        assert_eq!(s.eval_watch("total > 5").unwrap(), "True");
        assert_eq!(s.eval_watch("xs[0] + total").unwrap(), "9");
        assert!(s.eval_watch("nope").is_err()); // undefined name
    }

    #[test]
    fn watch_does_not_mutate_program_state() {
        let mut s = Stepper::new("xs = [1, 2]\n").unwrap();
        s.step();
        // Evaluating a mutating method in a watch runs on a scratch copy, so the
        // real list is untouched.
        let _ = s.eval_watch("xs.append(99)");
        assert_eq!(s.eval_watch("len(xs)").unwrap(), "2");
    }

    #[test]
    fn watchpoint_breaks_on_change() {
        let mut s = Stepper::new("x = 0\nx = 1\nx = 9\nprint(x)\n").unwrap();
        s.set_watchpoints(&["x".to_string()]);

        s.run(&[]); // x: undefined -> 0
        let (src, old, new) = s.watch_hit().expect("watchpoint should fire");
        assert_eq!(src, "x");
        assert_eq!((old.as_str(), new.as_str()), ("(undefined)", "0"));

        s.run(&[]); // x: 0 -> 1
        assert_eq!(s.watch_hit().unwrap().2, "1");

        s.run(&[]); // x: 1 -> 9
        assert_eq!(s.watch_hit().unwrap().2, "9");

        s.run(&[]); // no more changes -> runs to the end
        assert_eq!(s.watch_hit(), None);
        assert_eq!(*s.status(), Status::Finished);
        assert_eq!(s.output(), "9\n");
    }

    #[test]
    fn watchpoint_on_loop_variable_fires_each_iteration() {
        // Classic "watch i change" — break each time the loop var advances.
        let mut s = Stepper::new("for i in range(3):\n    print(i)\n").unwrap();
        s.set_watchpoints(&["i".to_string()]);
        let mut seen = Vec::new();
        for _ in 0..3 {
            s.run(&[]);
            if let Some((_, _, new)) = s.watch_hit() {
                seen.push(new);
            }
        }
        assert_eq!(seen, vec!["0", "1", "2"]);
    }

    #[test]
    fn run_stops_at_breakpoint() {
        let src = "a = 1\nb = 2\nc = 3\nd = 4\n";
        let mut s = Stepper::new(src).unwrap();
        s.run(&[3]); // run until line 3 is about to execute
        assert_eq!(s.current_line(), Some(3));
        assert_eq!(s.eval_watch("b").unwrap(), "2"); // a,b ran; c didn't
        assert!(s.eval_watch("c").is_err());
        s.run(&[]); // finish
        assert_eq!(*s.status(), Status::Finished);
    }

    #[test]
    fn unsupported_construct_stops_friendly() {
        // A class def isn't in the stepper (step-over mode) — friendly stop,
        // not a panic. (The call-stack Vm does run classes.)
        let mut s =
            Stepper::new("class C:\n    def m(self):\n        return 1\nprint(1)\n").unwrap();
        for _ in 0..10 {
            if !s.is_paused() {
                break;
            }
            s.step();
        }
        match s.status() {
            Status::Error { message, .. } => assert!(message.contains("step debugger")),
            other => panic!("expected a friendly error, got {other:?}"),
        }
    }

    #[test]
    fn functions_run_over_with_return_values() {
        // Calls to user functions execute atomically (step-over) and yield their
        // return value.
        assert_eq!(
            run_to_end("def double(n):\n    return n * 2\nprint(double(21))\n"),
            "42\n"
        );
        // Void function with a side effect.
        assert_eq!(
            run_to_end("def greet(name):\n    print(\"Hi \" + name)\ngreet(\"Bo\")\n"),
            "Hi Bo\n"
        );
        // Falling off the end returns None.
        assert_eq!(
            run_to_end("def nothing():\n    x = 1\nprint(nothing())\n"),
            "None\n"
        );
    }

    #[test]
    fn functions_support_recursion_and_defaults() {
        assert_eq!(
            run_to_end(
                "def fact(n):\n    if n <= 1:\n        return 1\n    return n * fact(n - 1)\nprint(fact(5))\n"
            ),
            "120\n"
        );
        assert_eq!(
            run_to_end("def inc(x, by=1):\n    return x + by\nprint(inc(5))\nprint(inc(5, 10))\n"),
            "6\n15\n"
        );
    }

    #[test]
    fn a_call_is_a_single_step_over() {
        // def registers (step 1); the call line runs the whole function in one
        // step (step 2), leaving the result in scope.
        let mut s = Stepper::new("def double(n):\n    return n * 2\nx = double(21)\n").unwrap();
        assert_eq!(s.current_line(), Some(1)); // def
        s.step(); // register def
        assert_eq!(s.current_line(), Some(3)); // body line 2 is not stepped
        s.step(); // x = double(21), function runs atomically
        assert_eq!(*s.status(), Status::Finished);
        assert_eq!(s.eval_watch("x").unwrap(), "42");
    }

    #[test]
    fn nested_loops_produce_correct_output() {
        let src = "for i in range(2):\n    for j in range(2):\n        print(i * 10 + j)\n";
        assert_eq!(run_to_end(src), "0\n1\n10\n11\n");
    }

    // --- CPS VM (step-into + call stack) ---

    /// Comprehensions in both step modes, against CPython's output for the
    /// same programs.
    #[test]
    fn comprehensions_step_in_both_modes() {
        for (src, want) in [
            (
                "xs = [n * n for n in range(4)]\nprint(xs)\n",
                "[0, 1, 4, 9]\n",
            ),
            // The loop name is the comprehension's own.
            (
                "n = 10\nxs = [n for n in range(3)]\nprint(n, xs)\n",
                "10 [0, 1, 2]\n",
            ),
            (
                "print([(a, b) for a in range(3) for b in range(a)])\nprint([c for w in [\"hi\", \"yo\"] for c in w if c != \"o\"])\n",
                "[(1, 0), (2, 0), (2, 1)]\n['h', 'i', 'y']\n",
            ),
            (
                "print({n % 3 for n in range(10)})\nprint({k: v for k, v in [(1, 2), (3, 4), (1, 5)]})\n",
                "{0, 1, 2}\n{1: 5, 3: 4}\n",
            ),
            (
                "def f(xs):\n    return [x * 2 for x in xs if x > 0]\nprint(f([1, -2, 3]))\n",
                "[2, 6]\n",
            ),
        ] {
            assert_eq!(vm_run(src), want, "call-stack mode: {src}");
            assert_eq!(run_to_end(src), want, "step-over mode: {src}");
        }
    }

    /// A comprehension over an instance calls its `__iter__` as a frame,
    /// once per time the `for` clause starts, as a `for` statement does.
    /// Expected output is CPython's.
    #[test]
    fn a_comprehension_walks_an_instance_through_its_iter() {
        let src = "class Route:\n    def __init__(self, stops):\n        self.stops = stops\n\n    def __iter__(self):\n        print(\"asked\")\n        return iter(self.stops)\n\n\nclass Bare:\n    pass\n\n\nclass Wrong:\n    def __iter__(self):\n        return 5\n\n\nr = Route([3, 8, 5])\nprint([s * 2 for s in r if s != 8])\nprint([(a, b) for a in r for b in r if a < b])\nfor bad in [Bare(), Wrong()]:\n    try:\n        print([x for x in bad])\n    except TypeError as e:\n        print(\"TypeError:\", e)\n";
        assert_eq!(
            vm_run(src),
            "asked\n[6, 10]\nasked\nasked\nasked\nasked\n[(3, 8), (3, 5), (5, 8)]\nTypeError: 'Bare' object is not iterable\nTypeError: iter() returned non-iterator of type 'int'\n"
        );
    }

    /// A class's own `__eq__` decides `in`, `index`, `count`, `remove` and
    /// `==` of lists and tuples that hold its instances, called as a frame
    /// in CPython's order (the item on the left, the same instance equal
    /// without asking); `sorted(key=...)` calls its function the same way.
    /// Expected output is CPython's.
    #[test]
    fn containers_ask_a_class_for_its_eq_and_sorted_calls_its_key() {
        let src = "class Stop:\n    def __init__(self, name, km):\n        self.name = name\n        self.km = km\n\n    def __eq__(self, other):\n        print(\"compare\", self.name, other.name)\n        return self.name == other.name\n\n    def __repr__(self):\n        return \"Stop(\" + self.name + \")\"\n\n\nclass Plain:\n    pass\n\n\nclass Trip:\n    def __init__(self):\n        self.stops = [Stop(\"dock\", 4), Stop(\"ramp\", 1)]\n\n    def drop(self, name):\n        self.stops.remove(Stop(name, 0))\n        return self.stops.count(Stop(\"ramp\", 0))\n\n\ndef by_km(stop):\n    return stop.km\n\n\ndef name_of(stop):\n    print(\"key\", stop.name)\n    return stop.name\n\n\nroute = [Stop(\"dock\", 4), Stop(\"ramp\", 1), Stop(\"goal\", 9)]\nprint(Stop(\"ramp\", 0) in route)\nprint(Stop(\"pit\", 0) not in route)\nprint(route[2] in route)\nprint(route.index(Stop(\"goal\", 0)))\nprint(route.count(Stop(\"ramp\", 0)))\nprint(Stop(\"a\", 1) in (Stop(\"a\", 2), Stop(\"b\", 3)))\nprint((Stop(\"a\", 1), Stop(\"b\", 1)).index(Stop(\"b\", 0)))\nprint(route == [Stop(\"dock\", 0), Stop(\"ramp\", 0), Stop(\"goal\", 0)])\nprint(route != [Stop(\"dock\", 0), Stop(\"ramp\", 0), Stop(\"x\", 0)])\nprint(route == [Stop(\"dock\", 0), Stop(\"ramp\", 0)])\nprint((Stop(\"a\", 1), 2) == (Stop(\"a\", 5), 2))\nprint((Stop(\"a\", 1), 2) == (Stop(\"a\", 5), 3))\nprint([[Stop(\"a\", 1)], 7] == [[Stop(\"a\", 2)], 7])\nprint([Stop(\"a\", 1)] in [[Stop(\"b\", 1)], [Stop(\"a\", 1)]])\np = Plain()\nprint(p in [Plain(), p], Plain() in [p], [p] == [p], [p] == [Plain()])\nprint(sorted(route, key=by_km))\nprint(sorted(route, key=by_km, reverse=True))\nprint(sorted(route, reverse=True, key=name_of))\nprint(sorted([\"ramp\", \"to\", \"goal\"], key=len), sorted([-3, 1, -2], key=abs, reverse=True))\nroute.remove(Stop(\"ramp\", 0))\nprint(route)\nt = Trip()\nprint(t.drop(\"dock\"), t.stops)\ntry:\n    route.remove(Stop(\"pit\", 0))\nexcept ValueError as e:\n    print(\"ValueError:\", e)\ntry:\n    print(route.index(Stop(\"pit\", 0)))\nexcept ValueError as e:\n    print(\"ValueError\")\n";
        let want = "compare dock ramp\ncompare ramp ramp\nTrue\ncompare dock pit\ncompare ramp pit\ncompare goal pit\nTrue\ncompare dock goal\ncompare ramp goal\nTrue\ncompare dock goal\ncompare ramp goal\ncompare goal goal\n2\ncompare dock ramp\ncompare ramp ramp\ncompare goal ramp\n1\ncompare a a\nTrue\ncompare a b\ncompare b b\n1\ncompare dock dock\ncompare ramp ramp\ncompare goal goal\nTrue\ncompare dock dock\ncompare ramp ramp\ncompare goal x\nTrue\nFalse\ncompare a a\nTrue\ncompare a a\nFalse\ncompare a a\nTrue\ncompare b a\ncompare a a\nTrue\nTrue False True False\n[Stop(ramp), Stop(dock), Stop(goal)]\n[Stop(goal), Stop(dock), Stop(ramp)]\nkey dock\nkey ramp\nkey goal\n[Stop(ramp), Stop(goal), Stop(dock)]\n['to', 'ramp', 'goal'] [-3, -2, 1]\ncompare dock ramp\ncompare ramp ramp\n[Stop(dock), Stop(goal)]\ncompare dock dock\ncompare ramp ramp\n1 [Stop(ramp)]\ncompare dock pit\ncompare goal pit\nValueError: list.remove(x): x not in list\ncompare dock pit\ncompare goal pit\nValueError\n";
        assert_eq!(vm_run(src), want);
    }

    /// `sorted(key=...)` in the step-over mode, which has no classes.
    #[test]
    fn sorted_with_a_key_in_step_over_mode() {
        let src = "def last(word):\n    return word[-1]\nwords = [\"ramp\", \"to\", \"goal\"]\nprint(sorted(words, key=len), sorted(words, key=last, reverse=True))\nprint(sorted([-3, 1, -2], reverse=True, key=abs), words)\n";
        let want =
            "['to', 'ramp', 'goal'] ['ramp', 'to', 'goal']\n[-3, -2, 1] ['ramp', 'to', 'goal']\n";
        assert_eq!(run_to_end(src), want);
        assert_eq!(vm_run(src), want);
    }

    /// A call inside a comprehension is stepped into, and the comprehension
    /// has no frame of its own, as in CPython 3.12 (PEP 709).
    #[test]
    fn a_call_inside_a_comprehension_steps_in() {
        let src =
            "def sq(n):\n    return n * n\nxs = [sq(n) for n in range(4) if n != 1]\nprint(xs)\n";
        let mut vm = Vm::new(src).expect("parse");
        let mut inside = Vec::new();
        while vm.is_paused() {
            let stack = vm.call_stack();
            if stack[0].0 == "sq" {
                inside.push((stack.len(), vm.variables()));
            }
            vm.step();
        }
        let n = |v: &str| vec![("n".to_string(), v.to_string())];
        assert_eq!(inside, [(2, n("0")), (2, n("2")), (2, n("3"))]);
        assert_eq!(vm.output(), "[0, 4, 9]\n");
    }

    #[test]
    fn a_comprehension_unpacks_with_runs_words() {
        let src = "print([a for a, b in [(1, 2, 3)]])\n";
        let (_, status) = run_vm_to_end(src);
        assert!(
            matches!(&status, Status::Error { message, .. } if message == "ValueError: wrong number of values to unpack"),
            "{status:?}"
        );
        let mut st = Stepper::new(src).expect("parse");
        while st.is_paused() {
            st.step();
        }
        assert!(
            matches!(st.status(), Status::Error { message, .. } if message == "ValueError: wrong number of values to unpack"),
            "{:?}",
            st.status()
        );
    }

    #[test]
    fn robot_module_steps_with_the_same_stand_ins() {
        // CPython's output for the same program, with stdlib/ on its path.
        let src = "import robot\nrobot.set_motor(50, -50)\nprint(robot.distance(0))\nprint(robot.read_line(1))\nprint(robot.tilt())\nprint(robot.tilt() >= robot.Tilt.FLIPPED)\nprint(robot.Tilt.FLIPPED)\nprint(robot.tilt_state() == robot.Tilt.LEVEL)\nprint(robot.tag_state())\nprint(robot.tag_state() == robot.Tag.FREE)\nrobot.stop()\n";
        assert_eq!(
            vm_run(src),
            "2000.0 mm\nFalse\n0.0 degrees\nFalse\nTilt.FLIPPED\nTrue\nTag.FREE\nTrue\n"
        );
        // Inside a function the atomic evaluator answers too.
        let src = "import robot\nfrom units import mm\ndef far():\n    return robot.distance(0) > mm(1000)\nprint(far())\n";
        assert_eq!(vm_run(src), "True\n");
        // Subscriptions register, at module level and inside a function, and
        // never fire: the debugger has no events.
        assert_eq!(
            vm_run(
                "import robot\ndef tilt_changed():\n    if robot.tilt_state() == robot.Tilt.FLIPPED:\n        print(\"help!\")\ndef tag_changed():\n    if robot.tag_state() == robot.Tag.TAGGED:\n        print(\"frozen\")\ndef setup():\n    robot.on_tag(tag_changed)\nrobot.on_tilt(tilt_changed)\nsetup()\nprint(\"waiting\")\n"
            ),
            "waiting\n"
        );
    }

    /// A subscription needs a no-argument function, with the compiled
    /// backends' wording.
    #[test]
    fn robot_subscriptions_need_a_no_argument_function() {
        for (src, want) in [
            (
                "import robot\nrobot.on_tilt(3)\n",
                "robot.on_tilt() needs the name of a function, like robot.on_tilt(tilt_changed)",
            ),
            (
                "import robot\ndef f(x):\n    return x\nrobot.on_tag(f)\n",
                "'f' must be a function with no arguments to run with robot.on_tag()",
            ),
            (
                "import robot\ndef f(x):\n    return x\ndef setup():\n    robot.on_tag(f)\nsetup()\n",
                "'f' must be a function with no arguments to run with robot.on_tag()",
            ),
        ] {
            let (_, status) = run_vm_to_end(src);
            match status {
                Status::Error { message, .. } => assert!(message.contains(want), "{message}"),
                other => panic!("expected an error for {src:?}, got {other:?}"),
            }
        }
    }

    fn vm_run(src: &str) -> String {
        let mut vm = Vm::new(src).expect("parse");
        let mut guard = 0;
        while vm.is_paused() {
            vm.step();
            guard += 1;
            assert!(guard < 100_000, "ran away");
        }
        assert_eq!(
            *vm.status(),
            Status::Finished,
            "did not finish: {:?}",
            vm.status()
        );
        vm.output().to_string()
    }

    #[test]
    fn watch_reads_attribute_chains_object_fields_and_outer_frame_locals() {
        let mut vm = Vm::new(
            "class Node:\n    def __init__(self, key):\n        self.key = key\n        self.left = None\n        self.parent = None\n\
             def rebalance_up(n):\n    old = n.key\n    return old\n\
             def update(start):\n    cur = start\n    return rebalance_up(cur)\n\
             low = Node(5)\ntop = Node(9)\ntop.left = low\nlow.parent = top\nprint(update(top))\n",
        )
        .expect("parse");

        let mut guard = 0;
        while !vm
            .variables_at(0)
            .is_some_and(|vs| vs.iter().any(|(n, _)| n == "old"))
        {
            assert!(vm.is_paused(), "finished without reaching rebalance_up");
            vm.step();
            guard += 1;
            assert!(guard < 1000, "ran away");
        }

        assert_eq!(vm.eval_watch("n.key").unwrap(), "9");
        assert_eq!(vm.eval_watch("n.left.key").unwrap(), "5");
        assert!(vm.eval_watch("n.nope").is_err());

        // 0 = rebalance_up, 1 = update, 2 = <module>, same order as call_stack().
        let names = |d: usize| -> Vec<String> {
            vm.variables_at(d)
                .unwrap()
                .into_iter()
                .map(|(n, _)| n)
                .collect()
        };
        assert_eq!(names(0), vec!["n", "old"]);
        assert_eq!(names(1), vec!["cur", "start"]);
        assert!(names(2).contains(&"top".to_string()));
        assert_eq!(vm.variables_at(3), None);
        assert_eq!(vm.call_stack()[1].0, "update");

        let n = vm.watch_object_fields("n").unwrap();
        assert_eq!(n.class, "Node");
        let field = |o: &ObjectFields, name: &str| {
            o.fields
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
                .unwrap()
        };
        assert_eq!(field(&n, "key"), FieldValue::Scalar("9".to_string()));
        assert_eq!(field(&n, "parent"), FieldValue::Scalar("None".to_string()));
        let FieldValue::Object { class, id: left_id } = field(&n, "left") else {
            panic!("left should be an instance");
        };
        assert_eq!(class, "Node");

        // The cycle identity exists for: n.left.parent IS n.
        let left = vm.watch_object_fields("n.left").unwrap();
        assert_eq!(left.id, left_id);
        assert_ne!(left.id, n.id);
        let FieldValue::Object { id: back, .. } = field(&left, "parent") else {
            panic!("parent should be an instance");
        };
        assert_eq!(back, n.id);

        assert!(vm.watch_object_fields("n.key").is_err());
    }

    /// isinstance in the call-stack VM: classes match their subclasses,
    /// bool is an int, tuples of kinds, and the kinds are never evaluated.
    /// Expected output is CPython's.
    #[test]
    fn vm_isinstance_matches_cpython() {
        assert_eq!(
            vm_run(
                "class Shape:\n    def __init__(self):\n        self.n = 0\n\nclass Wheel(Shape):\n    def __init__(self):\n        self.n = 1\n\nclass Tag:\n    def __init__(self):\n        self.n = 2\n\nw = Wheel()\ns = Shape()\nprint(isinstance(w, Wheel), isinstance(w, Shape), isinstance(s, Wheel), isinstance(w, Tag))\nprint(isinstance(3, int), isinstance(True, int), isinstance(True, bool), isinstance(3, bool))\nprint(isinstance(2.5, float), isinstance(3, float), isinstance(\"a\", str), isinstance(3, str))\nprint(isinstance([1], list), isinstance((1, 2), tuple), isinstance({1}, set), isinstance({\"a\": 1}, dict))\nprint(isinstance(3, (str, float)), isinstance(3.0, (str, float)), isinstance(w, (int, Tag, Shape)))\nprint(isinstance(None, int), isinstance(w, int), isinstance(3, Shape))\ndef f(x):\n    if isinstance(x, (int, float)):\n        return x * 2\n    return 0\nprint(f(4), f(1.5), f(\"s\"))\nxs: list[int] = [1, 2]\nprint(isinstance(xs, list))\n"
            ),
            "True True False False\nTrue True True False\nTrue False True False\nTrue True True True\nFalse True True\nFalse False False\n8 3.0 0\nTrue\n"
        );
    }

    /// The statement stepper has no classes, but built-in kinds work.
    #[test]
    fn stepper_isinstance_on_builtin_kinds() {
        assert_eq!(
            run_to_end(
                "print(isinstance(3, int), isinstance(True, int), isinstance(3, (str, float)), isinstance([1], list))\n"
            ),
            "True True False True\n"
        );
    }

    /// Docstrings are dropped in the front end; triple-quoted text keeps
    /// its line breaks. Expected output is CPython's.
    #[test]
    fn vm_skips_docstrings_and_keeps_multiline_text() {
        assert_eq!(
            vm_run(
                "\"\"\"A robot that counts laps.\n\nThe module docstring is skipped, like every docstring.\n\"\"\"\n\n\nclass Robot:\n    \"\"\"Tracks laps around the pond.\"\"\"\n\n    def __init__(self):\n        \"\"\"Start with no laps.\"\"\"\n        self.laps = 0\n\n    def lap(self):\n        \"\"\"Add one lap.\"\"\"\n        self.laps = self.laps + 1\n\n\ndef area(w, h):\n    \"\"\"Return the area of a w by h rectangle.\n\n    Two lines of description.\n    \"\"\"\n    return w * h\n\n\ndef nothing():\n    \"\"\"Only a docstring.\"\"\"\n\n\nbanner = \"\"\"+--------+\n| ROBOT  |\n+--------+\"\"\"\nprint(banner)\nr = Robot()\nr.lap()\nr.lap()\nprint(r.laps, area(3, 4), nothing())\nprint('''it's \"quoted\"''')\nprint(\"\"\"a \\\njoined line\"\"\")\nprint(len(\"\"\"x\ny\"\"\"))\n"
            ),
            "+--------+\n| ROBOT  |\n+--------+\n2 12 None\nit's \"quoted\"\na joined line\n3\n"
        );
    }

    /// Angles and durations from stdlib/units.py. Expected output is
    /// CPython's, with stdlib/ on its path.
    #[test]
    fn vm_runs_angles_and_durations_like_cpython() {
        assert_eq!(
            vm_run(
                "from units import degrees, radians, Angle, ms, seconds, minutes, hours, Duration\nimport math\n\nturn = degrees(90)\nprint(turn, float(turn))\nprint(radians(turn))\nprint(degrees(radians(turn)))\nprint(degrees(45) + degrees(45) == turn, turn > degrees(30))\nprint(turn * 2, turn - degrees(10))\nprint(math.sin(float(radians(degrees(30)))))\nprint(isinstance(turn, Angle), isinstance(turn, Duration))\nprint(ms(minutes(10)))\nprint(seconds(ms(50)))\nprint(minutes(hours(1.5)))\nprint(seconds(0.05) == ms(50), minutes(1) < seconds(90))\nprint(repr(seconds(2)), float(hours(1)))\nheading = degrees(0)\nfor step in range(4):\n    heading = heading + degrees(90)\nprint(heading)\n"
            ),
            "90.0 degrees 90.0\n1.5707963267948966 radians\n90.0 degrees\nTrue True\n180.0 degrees 80.0 degrees\n0.49999999999999994\nTrue False\n600000.0 ms\n0.05 seconds\n90.0 minutes\nTrue True\nseconds(2.0) 1.0\n360.0 degrees\n"
        );
    }

    /// A Python-written module (stdlib/units.py), spliced in the shared
    /// front end (modules.rs). Expected output is CPython's, with stdlib/
    /// on its path.
    #[test]
    fn vm_runs_the_units_module_like_cpython() {
        assert_eq!(
            vm_run(
                "from units import mm, cm, inches, feet, Distance\n\nprint(feet(inches(12)))\nprint(inches(feet(1)))\nprint(feet(inches(18)))\nprint(inches(cm(30)))\nd = mm(250)\nprint(d, float(d))\nprint(d + cm(5))\nprint(d < cm(30), d > cm(30), d == cm(25))\nprint(d * 2)\nprint(repr(inches(3)))\nprint(isinstance(d, Distance), isinstance(5, Distance))\ntotal = mm(0)\nfor step in [mm(100), cm(2), inches(1)]:\n    total = total + step\nprint(total)\n"
            ),
            "1.0 feet\n12.0 inches\n1.5 feet\n11.811023622047244 inches\n250.0 mm 250.0\n300.0 mm\nTrue False True\n500.0 mm\ninches(3.0)\nTrue False\n145.4 mm\n"
        );
    }

    /// Enum, lowered in the shared front end (enums.rs): members print as
    /// `Light.RED`, compare by identity, iterate in order. CPython's output.
    #[test]
    fn vm_runs_an_enum_like_cpython() {
        assert_eq!(
            vm_run(
                "from enum import Enum\n\nclass Light(Enum):\n    RED = 1\n    YELLOW = 2\n    GREEN = 3\n\n    def is_stop(self):\n        return self == Light.RED\n\ndef next_light(l):\n    if l == Light.RED:\n        return Light.GREEN\n    if l == Light.GREEN:\n        return Light.YELLOW\n    return Light.RED\n\nnow = Light.RED\nprint(now)\nprint(now.name, now.value)\nprint(next_light(now))\nprint(now == Light.RED, now == Light.GREEN, now != Light.GREEN)\nprint(isinstance(now, Light))\nfor l in Light:\n    print(l.name, l.value)\nprint(len(Light))\nprint(repr(Light.GREEN))\nprint(now.is_stop(), Light.GREEN.is_stop())\nfor i in range(4):\n    now = next_light(now)\nprint(now)\n"
            ),
            "Light.RED\nRED 1\nLight.GREEN\nTrue False True\nTrue\nRED 1\nYELLOW 2\nGREEN 3\n3\n<Light.GREEN: 3>\nTrue False\nLight.GREEN\n"
        );
    }

    /// `@`: __matmul__, else the right operand's __rmatmul__; `@=` too.
    /// Expected output is CPython's.
    #[test]
    fn vm_runs_matmul_like_cpython() {
        assert_eq!(
            vm_run(
                "class Mat2:\n    def __init__(self, a, b, c, d):\n        self.a = a\n        self.b = b\n        self.c = c\n        self.d = d\n\n    def __str__(self):\n        return \"Mat2(\" + str(self.a) + \", \" + str(self.b) + \", \" + str(self.c) + \", \" + str(self.d) + \")\"\n\n    def __matmul__(self, o):\n        if isinstance(o, Mat2):\n            return Mat2(self.a * o.a + self.b * o.c, self.a * o.b + self.b * o.d,\n                        self.c * o.a + self.d * o.c, self.c * o.b + self.d * o.d)\n        return Vec2(self.a * o.x + self.b * o.y, self.c * o.x + self.d * o.y)\n\n\nclass Vec2:\n    def __init__(self, x, y):\n        self.x = x\n        self.y = y\n\n    def __str__(self):\n        return \"Vec2(\" + str(self.x) + \", \" + str(self.y) + \")\"\n\n    def __rmatmul__(self, m):\n        return Vec2(m[0] * self.x + m[1] * self.y, m[2] * self.x + m[3] * self.y)\n\n\nturn_left = Mat2(0, -1, 1, 0)\nfacing = Vec2(1, 0)\nprint(turn_left @ facing)\nprint(turn_left @ turn_left)\nprint(turn_left @ (turn_left @ facing))\nheading = Mat2(1, 0, 0, 1)\nheading @= turn_left\nprint(heading)\nprint([0, -1, 1, 0] @ facing)\n"
            ),
            "Vec2(0, 1)\nMat2(-1, 0, 0, -1)\nVec2(-1, 0)\nMat2(0, -1, 1, 0)\nVec2(0, 1)\n"
        );
        let mut vm = Vm::new("print([1, 2] @ [3, 4])\n").expect("parse");
        while vm.is_paused() {
            vm.step();
        }
        let Status::Error { message, .. } = vm.status().clone() else {
            panic!("expected an error, got {:?}", vm.status());
        };
        assert_eq!(
            message,
            "TypeError: unsupported operand type(s) for @: 'list' and 'list'"
        );
    }

    /// `/`, unary `-` and the reflected operators on instances: a.__op__(b)
    /// first, else b.__rop__(a) (CPython's order). Expected output is
    /// CPython's.
    #[test]
    fn vm_runs_reflected_and_unary_dunders() {
        assert_eq!(
            vm_run(
                "class Vec2:\n    def __init__(self, x, y):\n        self.x = x\n        self.y = y\n\n    def __str__(self):\n        return \"Vec2(\" + str(self.x) + \", \" + str(self.y) + \")\"\n\n    def __add__(self, o):\n        return Vec2(self.x + o.x, self.y + o.y)\n\n    def __radd__(self, k):\n        return Vec2(k + self.x, k + self.y)\n\n    def __sub__(self, o):\n        return Vec2(self.x - o.x, self.y - o.y)\n\n    def __rsub__(self, k):\n        return Vec2(k - self.x, k - self.y)\n\n    def __mul__(self, k):\n        return Vec2(self.x * k, self.y * k)\n\n    def __rmul__(self, k):\n        return Vec2(k * self.x, k * self.y)\n\n    def __truediv__(self, k):\n        return Vec2(self.x / k, self.y / k)\n\n    def __rtruediv__(self, k):\n        return Vec2(k / self.x, k / self.y)\n\n    def __neg__(self):\n        return Vec2(-self.x, -self.y)\n\n\nposition = Vec2(3, 4)\nfacing = Vec2(1, 0)\nprint(position + facing)\nprint(position - facing)\nprint(position * 2)\nprint(2 * position)\nprint(10 + position)\nprint(10 - position)\nprint(position / 2)\nprint(12 / position)\nprint(-facing)\nprint(-(position * 2) + facing)\nstep = 0.5 * facing\nprint(position + step)\n"
            ),
            "Vec2(4, 4)\nVec2(2, 4)\nVec2(6, 8)\nVec2(6, 8)\nVec2(13, 14)\nVec2(7, 6)\nVec2(1.5, 2.0)\nVec2(4.0, 3.0)\nVec2(-1, 0)\nVec2(-5, -8)\nVec2(3.5, 4.0)\n"
        );
    }

    /// `g[i, j]` reads and writes through __getitem__/__setitem__ with one
    /// tuple index; `+=` reads then writes. Expected output is CPython's.
    /// `**` on an instance: __pow__, else the right operand's __rpow__
    /// (`2 ** c`). CPython's output.
    /// Keyword arguments to a user function, in any order, with a
    /// default filling a skipped parameter. CPython's output.
    #[test]
    fn vm_runs_keyword_arguments() {
        assert_eq!(
            vm_run(
                "def strip_area(left, right, width=1.0, scale=1):\n    return (left + right) / 2 * width * scale\nprint(strip_area(2, 4, width=0.5))\nprint(strip_area(2, 4, scale=3))\nprint(strip_area(right=4, left=2))\ntotal = strip_area(1, 3, scale=2, width=0.25)\nprint(total)\n"
            ),
            "1.5\n9.0\n3.0\n1.0\n"
        );
    }

    #[test]
    fn vm_runs_pow_and_rpow() {
        assert_eq!(
            vm_run(
                "class Cell:\n    def __init__(self, v):\n        self.v = v\n    def __repr__(self):\n        return \"Cell(\" + repr(self.v) + \")\"\n    def __pow__(self, k):\n        return Cell(self.v ** k)\n    def __rpow__(self, base):\n        return Cell(base ** self.v)\nc = Cell(3)\nprint(c ** 2)\nprint(2 ** c)\nprint(c ** 0.5)\nprint(Cell(2.0) ** -1)\n"
            ),
            "Cell(9)\nCell(8)\nCell(1.7320508075688772)\nCell(0.5)\n"
        );
    }

    #[test]
    fn vm_runs_tuple_index_and_setitem() {
        assert_eq!(
            vm_run(
                "class Grid:\n    def __init__(self, rows, cols):\n        self.cols = cols\n        self.cells = [0.0] * (rows * cols)\n    def __getitem__(self, at):\n        r, c = at\n        return self.cells[r * self.cols + c]\n    def __setitem__(self, at, value):\n        r, c = at\n        self.cells[r * self.cols + c] = value\ng = Grid(2, 3)\ng[1, 2] = 7.5\ng[0, 1] += 2\nprint(g[1, 2], g[0, 1], g.cells)\nd = {}\nd[2, 3] = 'goal'\nprint(d[2, 3])\n"
            ),
            "7.5 2.0 [0.0, 2.0, 0.0, 0.0, 0.0, 7.5]\ngoal\n"
        );
        let err = vm_err("a = [[1, 2], [3, 4]]\nprint(a[0, 1])\n").expect("an error");
        assert!(
            err.contains("list indices must be integers or slices, not tuple"),
            "{err}"
        );
    }

    /// Method defaults: construction, dispatch, super() and an inherited
    /// override each fill missing trailing arguments. Expected output is
    /// CPython's.
    #[test]
    fn vm_fills_method_defaults() {
        assert_eq!(
            vm_run(
                "class Sensor:\n    def __init__(self, name, every_ms=100, unit='cm'):\n        self.name = name\n        self.every_ms = every_ms\n        self.unit = unit\n    def describe(self, prefix='> '):\n        return prefix + self.name + ' ' + str(self.every_ms) + self.unit\nclass Sonar(Sensor):\n    def __init__(self, name):\n        super().__init__(name)\n    def describe(self, prefix='sonar: '):\n        return super().describe(prefix) + '|' + super().describe()\nprint(Sonar('front').describe())\nprint(Sensor('ir', 20).describe())\nprint(Sensor('ir', 20, 'mm').describe('*'))\n"
            ),
            "sonar: front 100cm|> front 100cm\n> ir 20cm\n*ir 20mm\n"
        );
    }

    /// float(instance) runs the class's __float__ (CPython).
    #[test]
    fn vm_float_dispatches_dunder_float() {
        assert_eq!(
            vm_run(
                "class Inches:\n    def __init__(self, n):\n        self.n = n\n    def __float__(self):\n        return self.n * 2.54\nprint(float(Inches(10)))\nprint(float(Inches(1)) + 1.0)\n"
            ),
            "25.4\n3.54\n"
        );
    }

    /// A __float__ that returns a non-float is a TypeError, as in CPython.
    #[test]
    fn vm_float_dunder_must_return_a_float() {
        let mut vm = Vm::new("class Count:\n    def __init__(self, n):\n        self.n = n\n    def __float__(self):\n        return self.n\nprint(float(Count(3)))\n").expect("parse");
        while vm.is_paused() {
            vm.step();
        }
        let Status::Error { message, .. } = vm.status().clone() else {
            panic!("expected an error, got {:?}", vm.status());
        };
        assert_eq!(
            message,
            "TypeError: __float__ returned non-float (type int)"
        );
    }

    /// A kind that isn't a class or built-in type is refused with the
    /// shared message (builtins::isinstance_kinds).
    #[test]
    fn isinstance_refuses_an_unknown_kind() {
        let mut vm = Vm::new("print(isinstance(3, Robot))\n").expect("parse");
        while vm.is_paused() {
            vm.step();
        }
        let Status::Error { message, .. } = vm.status().clone() else {
            panic!("expected an error, got {:?}", vm.status());
        };
        assert!(
            message.contains("`Robot` isn't a kind of value"),
            "{message}"
        );
    }

    #[test]
    fn vm_runs_classes_end_to_end() {
        // The canonical curriculum program: inheritance, override,
        // super().__init__, attrs, methods, list-in-attr — same output as
        // the compiled backends.
        let out = vm_run(
            "class Animal:\n    def __init__(self, name):\n        self.name = name\n    def speak(self):\n        return self.name + \" makes a sound\"\nclass Dog(Animal):\n    def __init__(self, name):\n        super().__init__(name)\n        self.tricks = []\n    def speak(self):\n        return self.name + \" barks\"\n    def learn(self, t):\n        self.tricks.append(t)\nd = Dog(\"Rex\")\nd.learn(\"sit\")\nprint(d.speak())\nprint(d.tricks)\na = Animal(\"Cat\")\nprint(a.speak())\n",
        );
        assert_eq!(out, "Rex barks\n['sit']\nCat makes a sound\n");
    }

    #[test]
    fn vm_objects_have_reference_semantics_and_dunders() {
        // Aliasing: writes through one name are visible through the other.
        let out = vm_run(
            "class Box:\n    def __init__(self):\n        self.v = 0\nb = Box()\nc = b\nc.v = 9\nprint(b.v)\n",
        );
        assert_eq!(out, "9\n");
        // __add__ + __str__ (print dispatches __str__ via a frame call).
        let out2 = vm_run(
            "class Vec:\n    def __init__(self, x, y):\n        self.x = x\n        self.y = y\n    def __add__(self, o):\n        return Vec(self.x + o.x, self.y + o.y)\n    def __str__(self):\n        return \"Vec(\" + str(self.x) + \", \" + str(self.y) + \")\"\nv = Vec(1, 2) + Vec(3, 4)\nprint(v)\n",
        );
        assert_eq!(out2, "Vec(4, 6)\n");
        // __eq__ (direct + !=), and identity/int-mix for a class WITHOUT
        // __eq__ (CPython's default) — same shapes as the native oracle.
        let out3 = vm_run(
            "class Pt:\n    def __init__(self, x):\n        self.x = x\n    def __eq__(self, o):\n        return self.x == o.x\nprint(Pt(3) == Pt(3))\nprint(Pt(3) == Pt(4))\nprint(Pt(3) != Pt(4))\n",
        );
        assert_eq!(out3, "True\nFalse\nTrue\n");
        let out3b = vm_run(
            "class Tag:\n    def __init__(self):\n        self.z = 0\nt1 = Tag()\nt2 = Tag()\nprint(t1 == t1)\nprint(t1 == t2)\nprint(t1 == 5)\n",
        );
        assert_eq!(out3b, "True\nFalse\nFalse\n");
        let out4 = vm_run(
            "class Deck:\n    def __init__(self):\n        self.cards = [\"A\", \"K\"]\n    def __len__(self):\n        return len(self.cards)\n    def __getitem__(self, i):\n        return self.cards[i]\nd = Deck()\nprint(len(d))\nprint(d[1])\n",
        );
        assert_eq!(out4, "2\nK\n");
    }

    #[test]
    fn vm_class_variables_shadow_and_inherit() {
        // Instance attrs shadow; the class var stays untouched for others;
        // base-class vars are visible through the chain.
        let out = vm_run(
            "class Counter:\n    kind = \"counter\"\n    limit = 10\n    def __init__(self):\n        self.n = 0\nc = Counter()\nprint(c.kind)\nprint(c.limit)\nc.limit = 3\nprint(c.limit)\nd = Counter()\nprint(d.limit)\n",
        );
        assert_eq!(out, "counter\n10\n3\n10\n");
        let out2 = vm_run(
            "class Base:\n    tag = \"b\"\nclass Kid(Base):\n    extra = 1\n    def __init__(self):\n        self.z = 0\nk = Kid()\nprint(k.tag)\nprint(k.extra)\n",
        );
        assert_eq!(out2, "b\n1\n");
    }

    #[test]
    fn vm_class_name_access_reads_and_writes() {
        // The instance-counter idiom + chain read + shadow guard.
        let out = vm_run(
            "class Counter:\n    made = 0\n    def __init__(self):\n        Counter.made = Counter.made + 1\na = Counter()\nb = Counter()\nprint(Counter.made)\nprint(a.made)\n",
        );
        assert_eq!(out, "2\n2\n");
        let out2 = vm_run(
            "class Base:\n    tag = \"b\"\nclass Kid(Base):\n    def __init__(self):\n        self.z = 0\nprint(Kid.tag)\n",
        );
        assert_eq!(out2, "b\n");
        let out3 = vm_run("class K:\n    v = 1\nK = 5\nprint(K)\n");
        assert_eq!(out3, "5\n");
    }

    #[test]
    fn vm_class_errors_are_friendly() {
        // A dunder the debugger doesn't dispatch is a clean error at the
        // class statement (parity with the native backend's guard).
        let mut vm =
            Vm::new("class V:\n    def __delitem__(self, k):\n        return 0\n").unwrap();
        while vm.is_paused() {
            vm.step();
        }
        assert!(
            matches!(vm.status(), Status::Error { message, .. } if message.contains("__delitem__")),
            "{:?}",
            vm.status()
        );
    }

    #[test]
    fn vm_opens_a_staged_file_and_reads_it_line_by_line() {
        // readline() returns each line WITH its trailing newline (matching
        // real Python), then "" forever after EOF — never an error, the same
        // way a real file object behaves at end of file.
        let mut vm = Vm::new(
            "f = open(\"data.txt\")\n\
             print(f.readline())\n\
             print(f.readline())\n\
             print(f.readline())\n\
             f.close()\n",
        )
        .unwrap();
        vm.set_files(HashMap::from([(
            "data.txt".to_string(),
            "one\ntwo".to_string(),
        )]));
        let mut guard = 0;
        while vm.is_paused() {
            vm.step();
            guard += 1;
            assert!(guard < 100_000, "ran away");
        }
        assert_eq!(*vm.status(), Status::Finished, "{:?}", vm.status());
        // print() adds its own newline, so "one\n" shows as a blank line after it.
        assert_eq!(vm.output(), "one\n\ntwo\n\n");
    }

    #[test]
    fn vm_reads_the_whole_remaining_content_at_once() {
        let mut vm = Vm::new(
            "f = open(\"data.txt\")\n\
             print(f.readline())\n\
             print(f.read())\n\
             f.close()\n",
        )
        .unwrap();
        vm.set_files(HashMap::from([(
            "data.txt".to_string(),
            "one\ntwo\nthree".to_string(),
        )]));
        while vm.is_paused() {
            vm.step();
        }
        assert_eq!(*vm.status(), Status::Finished, "{:?}", vm.status());
        // readline() took "one\n"; read() takes everything left ("two\nthree").
        assert_eq!(vm.output(), "one\n\ntwo\nthree\n");
    }

    #[test]
    fn vm_writes_are_readable_back_both_after_the_run_and_within_it() {
        // write -> close -> reopen for read -> read, all in one run: close
        // commits into file_sources, so the reopen sees it immediately —
        // the single most common file-I/O exercise ("did I save it right?").
        let mut vm = Vm::new(
            "f = open(\"out.txt\", \"w\")\n\
             n = f.write(\"hi\")\n\
             print(n)\n\
             f.close()\n\
             g = open(\"out.txt\", \"r\")\n\
             print(g.read())\n\
             g.close()\n",
        )
        .unwrap();
        while vm.is_paused() {
            vm.step();
        }
        assert_eq!(*vm.status(), Status::Finished, "{:?}", vm.status());
        assert_eq!(vm.output(), "2\nhi\n"); // write() returns the character count
        // Still surfaced after the run too, unaffected by the in-run commit.
        assert_eq!(
            vm.file_writes().get("out.txt").map(String::as_str),
            Some("hi")
        );
        // A read-mode file's writes never appear (nothing was opened "w").
        assert!(!vm.file_writes().contains_key("missing.txt"));
    }

    #[test]
    fn vm_runs_with_statement_on_a_real_file_object() {
        // The with-statement test elsewhere uses a user-defined class; this
        // confirms the SAME desugaring also works against the compiler's own
        // File object, closing the loop `with open(...) as f:` promises.
        let mut vm =
            Vm::new("with open(\"data.txt\") as f:\n    print(f.readline())\nprint(\"done\")\n")
                .unwrap();
        vm.set_files(HashMap::from([(
            "data.txt".to_string(),
            "hello".to_string(),
        )]));
        while vm.is_paused() {
            vm.step();
        }
        assert_eq!(*vm.status(), Status::Finished, "{:?}", vm.status());
        assert_eq!(vm.output(), "hello\ndone\n");
    }

    #[test]
    fn vm_rejects_opening_a_file_that_was_never_staged() {
        let mut vm = Vm::new("f = open(\"missing.txt\")\n").unwrap();
        while vm.is_paused() {
            vm.step();
        }
        assert!(
            matches!(vm.status(), Status::Error { message, .. } if message.contains("missing.txt")),
            "{:?}",
            vm.status()
        );
    }

    #[test]
    fn vm_runs_with_statement_via_enter_exit() {
        // `with` desugars (parser.rs) to plain `.method()` calls, so any
        // class implementing the protocol works, not just a compiler-special
        // one — this is the debugger-engine half of that claim; codegen.rs
        // (WASM) and llvm.rs (native) are the other two.
        let out = vm_run(
            "class Guard:\n    def __init__(self, label):\n        self.label = label\n    \
             def __enter__(self):\n        print(\"enter \" + self.label)\n        return self\n    \
             def __exit__(self, a, b, c):\n        print(\"exit \" + self.label)\n    \
             def ping(self):\n        print(\"ping \" + self.label)\n\n\
             with Guard(\"outer\") as g:\n    g.ping()\n    print(\"inside\")\n\
             print(\"after\")\n",
        );
        assert_eq!(out, "enter outer\nping outer\ninside\nexit outer\nafter\n");
    }

    #[test]
    fn both_engines_support_sets() {
        // Literal dedup + len + membership + print (sorted display, like Run).
        let basics = "s = {3, 1, 2, 1}\nprint(s)\nprint(len(s))\nprint(2 in s)\nprint(9 in s)\n";
        let want = "{1, 2, 3}\n3\nTrue\nFalse\n";
        assert_eq!(run_to_end(basics), want);
        assert_eq!(vm_run(basics), want);
        // Strings sort lexicographically; mixed types keep insertion order.
        assert_eq!(
            vm_run("print({\"c\", \"a\", \"b\"})\n"),
            "{'a', 'b', 'c'}\n"
        );
        assert_eq!(vm_run("print({2, \"a\", 1})\n"), "{2, 'a', 1}\n");

        // Set theory operators.
        let ops = "a = {1, 2, 3}\nb = {2, 3, 4}\n\
                   print(len(a & b))\nprint(len(a | b))\nprint(len(a - b))\nprint(len(a ^ b))\n";
        assert_eq!(run_to_end(ops), "2\n4\n1\n2\n");
        assert_eq!(vm_run(ops), "2\n4\n1\n2\n");

        // Iteration, empty set, set()/set-from-list, and int bitwise (not a set op).
        assert_eq!(
            vm_run("s = {1, 2, 3}\nt = 0\nfor x in s:\n    t = t + x\nprint(t)\n"),
            "6\n"
        );
        assert_eq!(vm_run("print(set())\n"), "set()\n");
        assert_eq!(vm_run("print(len(set([1, 1, 2])))\n"), "2\n");
        assert_eq!(vm_run("print(6 & 3)\n"), "2\n");
    }

    /// Run to completion, returning the error message if it stopped on one.
    fn vm_err(src: &str) -> Option<String> {
        let mut vm = Vm::new(src).expect("parse");
        let mut guard = 0;
        while vm.is_paused() {
            vm.step();
            guard += 1;
            assert!(guard < 100_000, "ran away");
        }
        match vm.status() {
            Status::Error { message, .. } => Some(message.clone()),
            _ => None,
        }
    }

    #[test]
    fn both_engines_support_real_tuples() {
        // Build, print (parens), len, index-read, membership, iteration.
        let t = "t = (1, 2, 3)\nprint(t)\nprint(len(t))\nprint(t[0])\nprint(2 in t)\n";
        assert_eq!(run_to_end(t), "(1, 2, 3)\n3\n1\nTrue\n");
        assert_eq!(vm_run(t), "(1, 2, 3)\n3\n1\nTrue\n");
        // 1-tuple keeps its comma; empty is ().
        assert_eq!(vm_run("print((5,))\nprint(())\n"), "(5,)\n()\n");
        // A tuple is NOT equal to a list with the same elements.
        assert_eq!(vm_run("print((1, 2) == [1, 2])\n"), "False\n");
        // Sum a tuple via iteration.
        assert_eq!(
            vm_run("t = (1, 2, 3)\ns = 0\nfor x in t:\n    s = s + x\nprint(s)\n"),
            "6\n"
        );
    }

    /// Without a `global`, a function can still change what a module variable
    /// holds.
    #[test]
    fn a_function_calls_methods_on_module_variables() {
        assert_eq!(
            vm_run(
                "import random\nd = {1: 1}\nxs = [1]\ns = {1}\nw = \"hi\"\n\
                 def f(a):\n    d.update(a)\n    xs.append(2)\n    s.add(5)\n    \
                 random.shuffle(xs)\n    return w.upper()\n\
                 print(f({2: 2}), d, len(xs), s)\n"
            ),
            "HI {1: 1, 2: 2} 2 {1, 5}\n"
        );
    }

    #[test]
    fn sets_reject_mutable_elements() {
        // A list/dict/set can't be a set member; a tuple can.
        for src in [
            "s = {[1, 2]}\n",
            "s = set()\ns.add([1])\n",
            "s = {(1, [2])}\n",
        ] {
            assert!(vm_err(src).is_some_and(|e| e == "TypeError: unhashable type: 'list'"));
        }
        // Tuples are valid set elements.
        assert_eq!(vm_run("s = {(1, 2), (3, 4)}\nprint(len(s))\n"), "2\n");
    }

    #[test]
    fn tuples_are_immutable() {
        // Item assignment to a tuple is an error, not a silent mutation — and
        // the words are the compiled backends' words (the message table).
        let err = vm_err("t = (1, 2)\nt[0] = 9\n").expect("should error");
        assert!(
            err.contains("'tuple' object does not support item assignment"),
            "{err}"
        );
    }

    #[test]
    fn a_set_method_takes_one_argument() {
        let (_, status) = run_vm_to_end("a = {1}\na.update({2}, {3})\n");
        let Status::Error { message, .. } = status else {
            panic!("expected an error");
        };
        assert_eq!(message, crate::messages::TYPE_SET_ONE_ARGUMENT.text);
        assert_eq!(
            vm_run(
                "class Crew:\n    def union(self, a, b):\n        return a + b\n\n\nprint(Crew().union(2, 3))\n"
            ),
            "5\n"
        );
    }

    #[test]
    fn vm_error_messages_are_the_compiled_backends_messages() {
        // One row per converged family: the Stepper's words ARE the message
        // table's words, which are the compiled backends' words. Before the
        // table the Vm said e.g. "list index out of range" (no exception
        // name) and "unsupported operand types for -: int and str" where the
        // compiled program said "TypeError: expected a number, got 'str'".
        let cases = [
            (
                "xs = [1, 2]\nprint(xs[9])\n",
                "IndexError: list index out of range",
            ),
            (
                "s = 'abc'\nprint(s[9])\n",
                "IndexError: string index out of range",
            ),
            ("d = {'a': 1}\nprint(d['b'])\n", "KeyError: 'b'"),
            ("print(1 / 0)\n", "ZeroDivisionError: division by zero"),
            ("print(1 // 0)\n", "ZeroDivisionError: division by zero"),
            (
                "xs = [1, 'one']\nprint(xs[0] - xs[1])\n",
                "TypeError: expected a number, got 'str'",
            ),
            (
                "xs = [1, 'one']\nprint(xs[0] < xs[1])\n",
                "TypeError: expected a number, got 'str'",
            ),
            // Via a mixed list (Dyn to the checker) — the static shapes are
            // compile errors since phase C, rule 3.
            (
                "xs = [5, 'a']\nprint(len(xs[0]))\n",
                "TypeError: object of type 'int' has no len()",
            ),
            (
                "xs = [5, 'a']\nprint(xs[0][0])\n",
                "TypeError: 'int' object is not subscriptable",
            ),
            (
                "a, b = 1, 2, 3\nprint(a)\n",
                "ValueError: wrong number of values to unpack",
            ),
            (
                "print(int('abc'))\n",
                "ValueError: invalid literal for int() with base 10: 'abc'",
            ),
            (
                "print(int('99999999999'))\n",
                "OverflowError: this calculation went outside the range of whole numbers we can store (-2147483648 to 2147483647)",
            ),
            (
                "print(int('2147483648'))\n",
                "OverflowError: this calculation went outside the range of whole numbers we can store (-2147483648 to 2147483647)",
            ),
            (
                "print(float('abc'))\n",
                "ValueError: could not convert string to float: 'abc'",
            ),
            // Straggler copies in the shared value ops (verified against the
            // compiled backend by running it):
            (
                "n = 5\nprint(list(n))\n",
                "TypeError: object of type 'int' has no len()",
            ),
            (
                "xs = [1, 'a']\nprint(xs[0] & xs[1])\n",
                "TypeError: expected a number, got 'str'",
            ),
            ("xs = []\nxs.pop()\n", "IndexError: pop from empty list"),
            ("d = {'a': 1}\nprint(d.pop('b'))\n", "KeyError: 'b'"),
        ];
        for (src, want) in cases {
            let err = vm_err(src).unwrap_or_else(|| panic!("no error for {src}"));
            assert_eq!(err, want, "for {src}");
        }
    }

    #[test]
    fn both_engines_support_set_methods() {
        // add / discard / remove / len, then membership.
        let m = "s = {1, 2}\ns.add(3)\ns.add(2)\ns.discard(1)\nprint(len(s))\nprint(2 in s)\nprint(1 in s)\n";
        assert_eq!(run_to_end(m), "2\nTrue\nFalse\n");
        assert_eq!(vm_run(m), "2\nTrue\nFalse\n");
        // union / intersection / issubset (non-mutating, set arg).
        let n = "a = {1, 2}\nb = {2, 3}\nprint(len(a.union(b)))\nprint(len(a.intersection(b)))\nprint(a.issubset({1, 2, 3}))\n";
        assert_eq!(run_to_end(n), "3\n1\nTrue\n");
        assert_eq!(vm_run(n), "3\n1\nTrue\n");
        // pop shrinks; clear empties.
        assert_eq!(
            vm_run("s = {7}\nx = s.pop()\nprint(x)\nprint(len(s))\n"),
            "7\n0\n"
        );
        assert_eq!(vm_run("s = {1, 2}\ns.clear()\nprint(len(s))\n"), "0\n");
    }

    #[test]
    fn vm_slicing_range_and_unpack() {
        // The same step-debugger fixes in call-stack (Vm) mode: slices, range
        // as a value, reductions, and tuple unpacking (enumerate/zip loops).
        assert_eq!(vm_run("print([1, 2, 3, 4][1:3])\n"), "[2, 3]\n");
        assert_eq!(vm_run("print([1, 2, 3][::-1])\n"), "[3, 2, 1]\n");
        assert_eq!(vm_run("print(\"hello\"[1:4])\n"), "ell\n");
        assert_eq!(vm_run("print(list(range(4)))\n"), "[0, 1, 2, 3]\n");
        assert_eq!(
            vm_run("print(sum([1, 2, 3]))\nprint(max([4, 9, 2]))\n"),
            "6\n9\n"
        );
        assert_eq!(
            vm_run("print(sorted([3, 1, 2], reverse=True))\n"),
            "[3, 2, 1]\n"
        );
        // import math, and classes + nested def already run in call-stack mode.
        assert_eq!(
            vm_run("import math\nprint(math.sqrt(16.0))\nprint(math.floor(2.9))\n"),
            "4.0\n2\n"
        );
        assert_eq!(
            vm_run(
                "class C:\n    def __init__(self, n):\n        self.n = n\n    def two(self):\n        return self.n * 2\nprint(C(5).two())\n"
            ),
            "10\n"
        );
        assert_eq!(
            vm_run(
                "def outer():\n    def inner():\n        return 7\n    return inner()\nprint(outer())\n"
            ),
            "7\n"
        );
        assert_eq!(vm_run("a, *rest = [1, 2, 3]\nprint(rest)\n"), "[2, 3]\n");
        assert_eq!(
            vm_run("for i, x in enumerate([\"a\", \"b\"]):\n    print(i, x)\n"),
            "0 a\n1 b\n"
        );
        assert_eq!(
            vm_run("for a, b in zip([1, 2], [3, 4]):\n    print(a, b)\n"),
            "1 3\n2 4\n"
        );
    }

    #[test]
    fn vm_runs_control_flow() {
        assert_eq!(vm_run("x = 5\nprint(x)\n"), "5\n");
        assert_eq!(vm_run("print(7 // 2)\nprint(7 / 2)\n"), "3\n3.5\n");
        assert_eq!(vm_run("print(2 and 0 or 9)\n"), "9\n");
        let src = "total = 0\nfor i in range(1, 6):\n    total = total + i\nprint(total)\n";
        assert_eq!(vm_run(src), "15\n");
        let src =
            "i = 0\nwhile i < 5:\n    i = i + 1\n    if i == 3:\n        continue\n    print(i)\n";
        assert_eq!(vm_run(src), "1\n2\n4\n5\n");
    }

    /// `for x in xs` reads the list afresh at every step, as CPython's list
    /// iterator does: appending inside the body adds iterations, popping
    /// removes them. Expected output is CPython's. (Both steppers used to
    /// copy the list at loop entry and printed `3 ...` and `15`.)
    #[test]
    fn for_each_sees_the_list_change_under_it() {
        let grow = "xs = [1, 2, 3]\nn = 0\nfor x in xs:\n    n = n + 1\n    if n < 6:\n        xs.append(x)\nprint(n, xs)\n";
        let shrink = "def walk(xs):\n    t = 0\n    for x in xs:\n        t = t + x\n        if x == 5:\n            xs.pop()\n    return t\nprint(walk([4, 5, 6]))\n";
        assert_eq!(vm_run(grow), "8 [1, 2, 3, 1, 2, 3, 1, 2]\n");
        assert_eq!(vm_run(shrink), "9\n");
        assert_eq!(run_to_end(grow), "8 [1, 2, 3, 1, 2, 3, 1, 2]\n");
        assert_eq!(run_to_end(shrink), "9\n");
    }

    /// `xs += ys` extends the list xs names, so every other name for it sees
    /// the change (CPython's list.__iadd__); `xs = xs + ys` builds a new
    /// list and leaves the others alone. Expected output is CPython's.
    #[test]
    fn plus_equals_extends_the_list_in_place() {
        let cases = [
            (
                "zs = [5, 3]\nws = zs\nws += [1]\nprint(zs, ws)\n",
                "[5, 3, 1] [5, 3, 1]\n",
            ),
            (
                "def add(xs):\n    xs += [1]\nzs = [5, 3]\nadd(zs)\nprint(zs)\n",
                "[5, 3, 1]\n",
            ),
            (
                "xs = [1, 2]\nys = xs\nxs += xs\nprint(xs, ys)\n",
                "[1, 2, 1, 2] [1, 2, 1, 2]\n",
            ),
            (
                "zs = [5, 3]\nws = zs\nws = ws + [1]\nprint(zs, ws)\n",
                "[5, 3] [5, 3, 1]\n",
            ),
            (
                "grid = [[1], [2]]\nrow = grid[0]\ngrid[0] += [9]\nprint(grid, row)\n",
                "[[1, 9], [2]] [1, 9]\n",
            ),
            ("s = 'ab'\nt = s\ns += 'c'\nprint(s, t)\n", "abc ab\n"),
        ];
        for (src, want) in cases {
            assert_eq!(vm_run(src), want, "vm: {src}");
            assert_eq!(run_to_end(src), want, "stepper: {src}");
        }
        let attr = "class Bag:\n    def __init__(self):\n        self.items = []\nb = Bag()\nkept = b.items\nb.items += [4]\nprint(b.items, kept)\n";
        assert_eq!(vm_run(attr), "[4] [4]\n");
    }

    /// The other in-place operators work the same way on lists and sets
    /// (`*=`, `|=`, `&=`, `^=`, `-=`), and stay plain on numbers. Expected
    /// output is CPython's.
    #[test]
    fn in_place_operators_change_the_shared_container() {
        let cases = [
            (
                "xs = [1, 2]\nys = xs\nxs *= 2\nprint(xs, ys)\n",
                "[1, 2, 1, 2] [1, 2, 1, 2]\n",
            ),
            (
                "s = {1}\nt = s\ns |= {2}\nprint(sorted(s), sorted(t))\n",
                "[1, 2] [1, 2]\n",
            ),
            ("s = {1, 2}\nt = s\ns &= {2}\nprint(sorted(t))\n", "[2]\n"),
            (
                "s = {1, 2}\nt = s\ns ^= {2, 3}\nprint(sorted(t))\n",
                "[1, 3]\n",
            ),
            ("s = {1, 2}\nt = s\ns -= {2}\nprint(sorted(t))\n", "[1]\n"),
            (
                "n = 6\nm = n\nn *= 2\nn |= 1\nn &= 13\nn ^= 4\nn -= 1\nprint(n, m)\n",
                "8 6\n",
            ),
        ];
        for (src, want) in cases {
            assert_eq!(vm_run(src), want, "vm: {src}");
            assert_eq!(run_to_end(src), want, "stepper: {src}");
        }
    }

    /// `list.clear()`, `list.remove(x)` and dict `|`/`|=`, as CPython does
    /// them: in place where CPython is, so another name sees the change.
    #[test]
    fn list_clear_remove_and_dict_union() {
        let cases = [
            (
                "xs = [1, 2, 3]\nys = xs\nxs.clear()\nprint(xs, ys)\n",
                "[] []\n",
            ),
            (
                "xs = [3, 1, 3, 2]\nxs.remove(3)\nprint(xs)\n",
                "[1, 3, 2]\n",
            ),
            ("xs = [1, 2]\nxs.remove(2.0)\nprint(xs)\n", "[1]\n"),
            (
                "d = {'a': 1}\ne = d | {'b': 2, 'a': 9}\nprint(d, e)\n",
                "{'a': 1} {'a': 9, 'b': 2}\n",
            ),
            (
                "d = {'a': 1}\nf = d\nd |= {'b': 2}\nprint(f)\n",
                "{'a': 1, 'b': 2}\n",
            ),
        ];
        for (src, want) in cases {
            assert_eq!(vm_run(src), want, "vm: {src}");
            assert_eq!(run_to_end(src), want, "stepper: {src}");
        }
        assert_eq!(
            vm_err("xs = [1]\nxs.remove(5)\n").as_deref(),
            Some("ValueError: list.remove(x): x not in list")
        );
    }

    /// Going past 32-bit whole numbers says what kind of error it is, in the
    /// same words as the browser and the board (the message table's entry).
    #[test]
    fn int_overflow_names_its_error() {
        for src in ["x = 2147483647\nx = x + 1\n", "y = 65536\nz = y * y\n"] {
            assert_eq!(
                vm_err(src).as_deref(),
                Some(crate::messages::INT_OVERFLOW.text),
                "for {src}"
            );
        }
    }

    /// `pop` keeps CPython's own wording, apart from subscript errors.
    /// Emptiness is checked before the index, so `[].pop(5)` is "empty".
    #[test]
    fn pop_errors_use_cpythons_words() {
        let cases = [
            ("xs = []\nxs.pop()\n", "IndexError: pop from empty list"),
            ("xs = []\nxs.pop(5)\n", "IndexError: pop from empty list"),
            (
                "xs = [1]\nxs.pop(1)\n",
                "IndexError: pop index out of range",
            ),
            (
                "xs = [1]\nxs.pop(-2)\n",
                "IndexError: pop index out of range",
            ),
            ("s = set()\ns.pop()\n", "KeyError: 'pop from an empty set'"),
        ];
        for (src, want) in cases {
            assert_eq!(vm_err(src).as_deref(), Some(want), "for {src}");
        }
        assert_eq!(
            vm_run("xs = [4, 5, 6]\nprint(xs.pop(-3), xs)\n"),
            "4 [5, 6]\n"
        );
    }

    #[test]
    fn vm_runs_functions_with_recursion_and_defaults() {
        assert_eq!(
            vm_run("def double(n):\n    return n * 2\nprint(double(21))\n"),
            "42\n"
        );
        assert_eq!(
            vm_run(
                "def fact(n):\n    if n <= 1:\n        return 1\n    return n * fact(n - 1)\nprint(fact(5))\n"
            ),
            "120\n"
        );
        assert_eq!(
            vm_run("def inc(x, by=1):\n    return x + by\nprint(inc(5))\nprint(inc(5, 10))\n"),
            "6\n15\n"
        );
    }

    #[test]
    fn vm_evaluates_a_ternary() {
        // The CPS machine handles `then if cond else orelse` via Task::Ternary.
        let mut vm = Vm::new("x = 5\ny = \"big\" if x > 3 else \"small\"\nprint(y)\n").unwrap();
        while vm.is_paused() {
            vm.step();
        }
        assert_eq!(vm.output(), "big\n");
        // The other branch is never evaluated (would divide by zero here).
        let mut vm2 = Vm::new("x = 0\nprint(-1 if x == 0 else 7 // x)\n").unwrap();
        while vm2.is_paused() {
            vm2.step();
        }
        assert_eq!(vm2.output(), "-1\n");
    }

    #[test]
    fn vm_random_matches_the_compiled_backend_bit_for_bit() {
        // The Vm's xorshift mirror seeded 42 must reproduce EXACTLY the
        // digits the compiled module produces under the test hosts'
        // env.seed = 42 — pinned in tests/exec.rs
        // (random_is_deterministic_from_the_host_seed). A drift here is a
        // language fork between Run and Step.
        let src = "import random\nprint(random.randint(1, 100))\nprint(random.random())\nxs = [1, 2, 3, 4, 5]\nrandom.shuffle(xs)\nprint(xs)\nprint(random.choice(xs))\n";
        let mut vm = Vm::new(src).unwrap();
        while vm.is_paused() {
            vm.step();
        }
        assert_eq!(vm.output(), "70\n0.3458877553122256\n[1, 2, 3, 5, 4]\n1\n");
    }

    #[test]
    fn vm_steps_into_a_function_and_shows_the_call_stack() {
        let mut vm = Vm::new("def f(n):\n    return n + 1\nprint(f(10))\n").unwrap();
        assert_eq!(vm.current_line(), Some(1)); // def
        vm.step(); // register def -> next is line 3 (print)
        assert_eq!(vm.current_line(), Some(3));
        // At line 3 only the module frame exists.
        assert_eq!(vm.call_stack(), vec![("<module>".to_string(), 3)]);
        vm.step(); // step INTO f -> paused on line 2 (return), inside f
        assert_eq!(vm.current_line(), Some(2));
        let stack = vm.call_stack();
        assert_eq!(stack.len(), 2, "should be inside f: {stack:?}");
        assert_eq!(stack[0].0, "f");
        assert_eq!(stack[1].0, "<module>");
        // n is visible in f's frame.
        assert_eq!(vm.eval_watch("n").unwrap(), "10");
        // Finish.
        while vm.is_paused() {
            vm.step();
        }
        assert_eq!(vm.output(), "11\n");
    }

    #[test]
    fn vm_call_stack_deepens_with_recursion() {
        let mut vm =
            Vm::new("def down(n):\n    if n > 0:\n        down(n - 1)\ndown(3)\n").unwrap();
        let mut max_depth = 0;
        while vm.is_paused() {
            max_depth = max_depth.max(vm.call_stack().len());
            vm.step();
        }
        // module + down(3)+down(2)+down(1)+down(0) = 5 frames at the deepest.
        assert!(
            max_depth >= 5,
            "recursion should deepen the stack, got {max_depth}"
        );
    }

    #[test]
    fn vm_lists_dicts_indexing_methods_foreach() {
        assert_eq!(vm_run("xs = [1, 2, 3]\nxs[0] = 9\nprint(xs[0])\n"), "9\n");
        assert_eq!(vm_run("xs = [1]\nxs.append(2)\nprint(xs)\n"), "[1, 2]\n");
        assert_eq!(
            vm_run("d = {\"a\": 1}\nd[\"b\"] = 2\nprint(d[\"b\"])\n"),
            "2\n"
        );
        assert_eq!(
            vm_run("total = 0\nfor v in [10, 20, 30]:\n    total = total + v\nprint(total)\n"),
            "60\n"
        );
        // A function that builds and returns a list, stepped over by Continue.
        assert_eq!(
            vm_run(
                "def squares(n):\n    out = []\n    for i in range(n):\n        out.append(i * i)\n    return out\nprint(squares(4))\n"
            ),
            "[0, 1, 4, 9]\n"
        );
    }

    #[test]
    fn vm_watch_reads_index_into_a_list() {
        let mut vm = Vm::new("xs = [5, 6, 7]\nprint(xs)\n").unwrap();
        vm.step(); // xs = ...
        assert_eq!(vm.eval_watch("xs[1]").unwrap(), "6");
        assert!(vm.eval_watch("len(xs)").unwrap_err().contains("call-stack"));
    }

    #[test]
    fn vm_step_over_runs_a_call_without_descending() {
        let mut vm = Vm::new("def f(n):\n    return n + 1\nx = f(10)\nprint(x)\n").unwrap();
        vm.step(); // def -> line 3 (x = f(10))
        assert_eq!(vm.current_line(), Some(3));
        vm.step_over(); // run f(10) atomically -> line 4 (print), still top-level
        assert_eq!(vm.current_line(), Some(4));
        assert_eq!(
            vm.call_stack().len(),
            1,
            "step-over must not descend into f"
        );
        while vm.is_paused() {
            vm.step();
        }
        assert_eq!(vm.output(), "11\n");
    }

    #[test]
    fn vm_step_out_returns_to_the_caller() {
        let mut vm =
            Vm::new("def f(n):\n    a = n + 1\n    return a\nx = f(5)\nprint(x)\n").unwrap();
        vm.step(); // def -> line 4 (x = f(5))
        vm.step(); // step INTO f -> line 2 (a = n + 1)
        assert_eq!(vm.call_stack().len(), 2);
        assert_eq!(vm.current_line(), Some(2));
        vm.step_out(); // finish f, back in the caller -> line 5 (print)
        assert_eq!(
            vm.call_stack().len(),
            1,
            "step-out should return to <module>"
        );
        assert_eq!(vm.current_line(), Some(5));
        assert_eq!(vm.last_return().as_deref(), Some("6"), "f returned 6");
        while vm.is_paused() {
            vm.step();
        }
        assert_eq!(vm.output(), "6\n");
    }

    #[test]
    fn vm_watchpoint_breaks_on_change() {
        let mut vm = Vm::new("x = 0\nx = 1\nx = 9\nprint(x)\n").unwrap();
        vm.set_watchpoints(&["x".to_string()]);
        vm.run(&[]);
        assert_eq!(vm.watch_hit().unwrap().2, "0");
        vm.run(&[]);
        assert_eq!(vm.watch_hit().unwrap().2, "1");
    }

    /// Contracts (docs/CONTRACTS.md) stop the debugger with CPython's
    /// AssertionError and message, as they stop Run: the front end rewrote
    /// them before either saw the program.
    #[test]
    fn contracts_stop_both_steppers_with_cpythons_message() {
        let src = "from contracts import requires, invariant\n\n\ndef total(n: int) -> int:\n    requires(n >= 0)\n    t = 0\n    i = 0\n    while i < n:\n        invariant(t >= i)\n        t = t + i - 3\n        i = i + 1\n    return t\n\n\nprint(total(5))\n";
        let want = "the loop on line 8 should keep t >= i, but t = -3, i = 1 (line 9).";
        let mut s = Stepper::new(src).expect("parse");
        while s.is_paused() {
            s.step();
        }
        assert!(
            matches!(s.status(), Status::Error { message, .. } if message.contains(want)),
            "{:?}",
            s.status()
        );
        let (_, status) = run_vm_to_end(src);
        assert!(
            matches!(&status, Status::Error { message, .. } if message.contains(want)),
            "{status:?}"
        );
    }

    #[test]
    fn decreases_stops_both_steppers_with_cpythons_message() {
        for (src, want) in [
            (
                "from contracts import decreases\n\n\ndef spin(n: int) -> int:\n    turns = 0\n    while turns < n:\n        decreases(n - turns)\n        if turns == 2:\n            turns = turns - 1\n        turns = turns + 1\n    return turns\n\n\nprint(spin(2))\nprint(spin(5))\n",
                "the loop on line 6 should make n - turns smaller each time round, but it went from 3 to 3 (line 7).",
            ),
            (
                "from contracts import decreases\n\n\ndef back(n: int) -> int:\n    while n != 0:\n        decreases(n)\n        n = n - 2\n    return n\n\n\nprint(back(4))\nprint(back(3))\n",
                "the loop on line 5 should keep n at 0 or more, but it is -1 (line 6).",
            ),
        ] {
            let mut s = Stepper::new(src).expect("parse");
            while s.is_paused() {
                s.step();
            }
            assert!(
                matches!(s.status(), Status::Error { message, .. } if message.contains(want)),
                "{:?}",
                s.status()
            );
            let (_, status) = run_vm_to_end(src);
            assert!(
                matches!(&status, Status::Error { message, .. } if message.contains(want)),
                "{status:?}"
            );
        }
        let (out, status) = run_vm_to_end(
            "from contracts import invariant, decreases\n\n\ndef grid(rows: int, cols: int) -> int:\n    cells = 0\n    r = 0\n    while True:\n        c = 0\n        while c < cols:\n            decreases(cols - c)\n            cells = cells + 1\n            c = c + 1\n        r = r + 1\n        if r >= rows:\n            break\n    for k in range(rows):\n        for j in range(cols):\n            invariant(cells > 0)\n            decreases(cols - j)\n            cells = cells + 1\n    return cells\n\n\nprint(grid(3, 2), grid(2, 4))\nm = 3\nwhile m > 0:\n    decreases(m)\n    m = m - 1\nm = 3\nwhile m > 0:\n    decreases(m)\n    m = m - 1\nprint(m)\n",
        );
        assert_eq!(out, "12 16\n0\n", "{status:?}");
    }

    #[test]
    fn ensures_stops_both_steppers_with_cpythons_message() {
        let src = "from contracts import ensures\n\n\n@ensures(lambda n, result: result * 2 == n)\ndef half(n: int) -> int:\n    return n // 2\n\n\nprint(half(8))\nprint(half(9))\n";
        let want = "`half` promised result * 2 == n, but returned 4 for n = 9 (line 4).";
        let mut s = Stepper::new(src).expect("parse");
        while s.is_paused() {
            s.step();
        }
        assert!(
            matches!(s.status(), Status::Error { message, .. } if message.contains(want)),
            "{:?}",
            s.status()
        );
        let (out, status) = run_vm_to_end(src);
        assert_eq!(out, "4\n");
        assert!(
            matches!(&status, Status::Error { message, .. } if message.contains(want)),
            "{status:?}"
        );
    }

    /// Spliced library code (units.py, contracts.py) keeps its own file's
    /// line numbers, so neither stepper may pause in it: every pause is on
    /// one of the student's lines, and an error raised inside library code
    /// blames the student's line.
    #[test]
    fn steppers_never_pause_in_library_code() {
        fn stepper_lines(src: &str) -> (Vec<usize>, Status) {
            let mut s = Stepper::new(src).expect("parse");
            let mut lines = Vec::new();
            while let Some(l) = s.current_line() {
                lines.push(l);
                s.step();
            }
            (lines, s.status().clone())
        }
        fn vm_lines(src: &str) -> (Vec<usize>, Status) {
            let mut v = Vm::new(src).expect("parse");
            let mut lines = Vec::new();
            while let Some(l) = v.current_line() {
                lines.push(l);
                v.step();
            }
            (lines, v.status().clone())
        }
        let units = "from units import mm\n\n\nd = mm(5)\nprint(d)\n";
        assert_eq!(vm_lines(units), (vec![4, 5], Status::Finished));
        // The Stepper doesn't run classes, and units.py defines some: it
        // refuses, without pointing at a line of units.py.
        assert!(
            matches!(stepper_lines(units), (lines, Status::Error { line: None, message })
                if lines.is_empty() && message.contains("classes")),
        );

        let contracts = "from contracts import requires\n\n\ndef half(n: int) -> int:\n    requires(n >= 0)\n    return n // 2\n\n\nprint(half(4))\nprint(half(-3))\n";
        let (lines, status) = vm_lines(contracts);
        // Line 5 twice on the failing call: the contract's test, then the
        // call that reports it, both on the student's `requires` line.
        assert_eq!(lines, vec![4, 9, 5, 6, 10, 5, 5]);
        assert!(
            matches!(&status, Status::Error { line: Some(5), message } if message.contains("`half` needs n >= 0")),
            "{status:?}"
        );
        let (lines, status) = stepper_lines(contracts);
        assert_eq!(lines, vec![4, 9, 10]);
        assert!(
            matches!(&status, Status::Error { line: Some(10), message } if message.contains("`half` needs n >= 0")),
            "{status:?}"
        );
    }

    fn run_vm_to_end(src: &str) -> (String, Status) {
        let mut v = Vm::new(src).expect("parse");
        let mut guard = 0;
        while v.is_paused() {
            v.step();
            guard += 1;
            assert!(guard < 100_000, "ran away");
        }
        (v.output().to_string(), v.status().clone())
    }

    /// A unit meeting a plain number where the checker can't see it (an
    /// unannotated parameter): units.py's TypeError, the same text as
    /// CPython (docs/UNITS.md, step 4). The call-stack debugger, since the
    /// plain stepper doesn't run classes.
    #[test]
    fn unit_mistakes_stop_the_debugger_with_the_unit_question() {
        let src = "from units import inches, mm\ndef show(x, y):\n    print(x < y)\nprint(inches(12) + mm(10))\nshow(inches(3), 4)\n";
        let want = "a distance can only be added to, taken from or compared with another distance: say which unit a plain number is, like mm(12)";
        let (out, status) = run_vm_to_end(src);
        assert_eq!(out, "12.393700787401574 inches\n");
        assert!(
            matches!(&status, Status::Error { message, .. } if message.contains(want)),
            "{status:?}"
        );
    }

    /// `raise` stops both steppers with CPython's last traceback line, after
    /// whatever the program printed first.
    #[test]
    fn raise_stops_both_steppers_with_cpythons_last_line() {
        let cases = [
            (
                "print(1)\nraise ValueError(\"bad\")\nprint(2)\n",
                "1\n",
                "ValueError: bad",
            ),
            ("raise ValueError\n", "", "ValueError"),
            ("raise ValueError(\"\")\n", "", "ValueError"),
            ("raise KeyError(\"x\")\n", "", "KeyError: 'x'"),
            ("raise IndexError(42)\n", "", "IndexError: 42"),
            (
                "def check(n):\n    if n > 3:\n        raise ValueError(\"too big: \" + str(n))\n    return n\nprint(check(2))\nprint(check(7))\n",
                "2\n",
                "ValueError: too big: 7",
            ),
        ];
        for (src, out, msg) in cases {
            let (got, status) = run_vm_to_end(src);
            assert_eq!(got, out, "Vm output for:\n{src}");
            match status {
                Status::Error { message, .. } => assert_eq!(message, msg, "Vm, for:\n{src}"),
                other => panic!("Vm should stop with {msg:?}, got {other:?}"),
            }
            let mut s = Stepper::new(src).expect("parse");
            let mut guard = 0;
            while s.is_paused() {
                s.step();
                guard += 1;
                assert!(guard < 100_000, "ran away");
            }
            assert_eq!(s.output(), out, "Stepper output for:\n{src}");
            match s.status() {
                Status::Error { message, .. } => assert_eq!(message, msg, "Stepper, for:\n{src}"),
                other => panic!("Stepper should stop with {msg:?}, got {other:?}"),
            }
        }
    }

    /// **Fixed 2026-11-01**: a list passed into a function and mutated
    /// there (`xs.append(v)`) now mutates the caller's list, matching
    /// Python's shared-binding semantics — `Value::List` is `Rc`-shared
    /// (like `Value::Object` already was), so `args[i].clone()` at the
    /// call-binding site shares the list instead of deep-copying it.
    #[test]
    fn list_mutated_through_function_param_persists_to_the_caller() {
        let (out, status) =
            run_vm_to_end("def add(xs, v):\n    xs.append(v)\nh = []\nadd(h, 1)\nprint(h)\n");
        assert_eq!(status, Status::Finished);
        assert_eq!(out, "[1]\n");
    }

    /// **Known bug, not yet fixed**: assigning through a subscript whose
    /// base isn't a bare name (`obj.attr[i] = v`) is rejected outright,
    /// even though reading `obj.attr[i]` and calling `obj.attr.append(v)`
    /// both work. Once fixed, this should run cleanly instead of erroring.
    #[test]
    fn item_assignment_through_attribute_subscript_works() {
        let (out, status) = run_vm_to_end(
            "class Node:\n    def __init__(self):\n        self.children = [1, 2, 3]\nn = Node()\nn.children[0] = 9\nprint(n.children)\n",
        );
        assert_eq!(status, Status::Finished);
        assert_eq!(out, "[9, 2, 3]\n");
    }

    /// **Known bug, not yet fixed**: unpacking into subscript targets
    /// (`a[i], a[j] = a[j], a[i]`, the classic swap idiom) is rejected —
    /// at plain module level, not just inside a function call despite the
    /// error message's "call-stack mode" wording.
    #[test]
    fn tuple_unpack_into_subscript_targets_swaps_correctly() {
        let (out, status) = run_vm_to_end("a = [1, 2, 3]\na[0], a[1] = a[1], a[0]\nprint(a)\n");
        assert_eq!(status, Status::Finished);
        assert_eq!(out, "[2, 1, 3]\n");
    }

    /// The swap idiom still works from inside a function call (`call-stack
    /// mode`, the case the old rejection message specifically named).
    #[test]
    fn tuple_unpack_into_subscript_targets_swaps_correctly_inside_a_function() {
        let (out, status) = run_vm_to_end(
            "def swap(a):\n    a[0], a[1] = a[1], a[0]\na = [1, 2, 3]\nswap(a)\nprint(a)\n",
        );
        assert_eq!(status, Status::Finished);
        assert_eq!(out, "[2, 1, 3]\n");
    }

    /// Binding a list to a second name aliases it — mutating through
    /// either name is visible through the other, matching Python.
    #[test]
    fn two_names_bound_to_one_list_share_mutations_vm() {
        let (out, status) = run_vm_to_end("h = []\nk = h\nk.append(1)\nprint(h)\nprint(k)\n");
        assert_eq!(status, Status::Finished);
        assert_eq!(out, "[1]\n[1]\n");
    }

    /// Slicing, `list(x)`, and `+` concatenation must each produce an
    /// independent list — the representation change that made plain
    /// binding alias (above) must NOT make an actual copy operation
    /// alias too.
    #[test]
    fn slicing_and_list_and_concat_still_produce_independent_copies_vm() {
        let (out, status) = run_vm_to_end(
            "a = [1, 2, 3]\nb = a[0:2]\nb.append(99)\nprint(a)\nc = list(a)\nc.append(99)\nprint(a)\nd = a + []\nd.append(99)\nprint(a)\n",
        );
        assert_eq!(status, Status::Finished);
        assert_eq!(out, "[1, 2, 3]\n[1, 2, 3]\n[1, 2, 3]\n");
    }

    /// Same two properties for dicts and sets.
    #[test]
    fn dict_and_set_alias_on_bind_but_not_through_dict_and_set_constructors_vm() {
        let (out, status) = run_vm_to_end(
            "d1 = {\"x\": 1}\nd2 = d1\nd2[\"x\"] = 2\nprint(d1[\"x\"])\ns1 = {1, 2}\ns2 = s1\ns2.add(3)\nprint(len(s1))\n",
        );
        assert_eq!(status, Status::Finished);
        assert_eq!(out, "2\n3\n");
    }

    /// The same generalized assignment-target path for a dict attribute,
    /// not just a list — `assign_index_value` doesn't special-case either
    /// container type by how its target expression was spelled.
    #[test]
    fn item_assignment_through_a_dict_attribute_works() {
        let (out, status) = run_vm_to_end(
            "class Node:\n    def __init__(self):\n        self.fields = {\"x\": 1}\nn = Node()\nn.fields[\"x\"] = 2\nprint(n.fields[\"x\"])\n",
        );
        assert_eq!(status, Status::Finished);
        assert_eq!(out, "2\n");
    }

    /// A doubly-nested subscript target (`a[0][1] = v`) — `target` here is
    /// itself an `Index` expression, not a bare name or an attribute,
    /// confirming `assign_index_value` really does work for ANY expression
    /// that evaluates to a mutable container, not just the two shapes the
    /// fix specifically set out to unblock.
    #[test]
    fn nested_subscript_assignment_works_vm() {
        let (out, status) = run_vm_to_end("a = [[1, 2], [3, 4]]\na[0][1] = 99\nprint(a)\n");
        assert_eq!(status, Status::Finished);
        assert_eq!(out, "[[1, 99], [3, 4]]\n");
    }

    /// `global` in the debugger matches CPython: assigning a declared global
    /// sets the module frame's variable, from a def, a method, a loop
    /// variable, an unpacking, and a nested def.
    #[test]
    fn vm_global_statements_match_cpython() {
        for (name, src, want) in [
            (
                "counter",
                "score = 0\ndef hit():\n    global score\n    score = score + 1\nhit()\nhit()\nprint(score)\n",
                "2\n",
            ),
            (
                "created",
                "def setup():\n    global name\n    name = \"robot\"\nsetup()\nprint(name)\n",
                "robot\n",
            ),
            (
                "retype",
                "x = 1\ndef f():\n    global x\n    x = \"now a string\"\nf()\nprint(x)\n",
                "now a string\n",
            ),
            (
                "loopvar",
                "total = 0\ndef add_all():\n    global total, i\n    for i in range(4):\n        total += i\nadd_all()\nprint(total, i)\n",
                "6 3\n",
            ),
            (
                "method",
                "best = 0\nclass Bot:\n    def score(self, n):\n        global best\n        if n > best:\n            best = n\nb = Bot()\nb.score(3)\nb.score(1)\nprint(best)\n",
                "3\n",
            ),
            (
                "nested",
                "x = 5\ndef outer():\n    x = 1\n    def inner():\n        global x\n        x = x + 10\n    inner()\n    return x\nprint(outer(), x)\n",
                "1 15\n",
            ),
            (
                "unpack",
                "a = 0\nb = 0\ndef swap():\n    global a, b\n    a, b = 1, 2\nswap()\nprint(a, b)\n",
                "1 2\n",
            ),
            ("toplevel", "global q\nq = 3\nprint(q)\n", "3\n"),
        ] {
            let (out, status) = run_vm_to_end(src);
            assert_eq!(status, Status::Finished, "{name}");
            assert_eq!(out, want, "{name}");
        }
    }

    /// A function that assigns a module name without `global` owns that name
    /// for its whole body: reading it first is CPython's UnboundLocalError,
    /// not a silent read of the module's variable.
    #[test]
    fn vm_reading_an_own_variable_first_is_unbound_local() {
        let (_, status) = run_vm_to_end("score = 0\ndef hit():\n    score = score + 1\nhit()\n");
        match status {
            Status::Error { message, .. } => assert!(
                message.contains("cannot access local variable 'score'"),
                "{message}"
            ),
            other => panic!("expected an error, got {other:?}"),
        }
        // Reading without assigning still reaches the module variable.
        let (out, _) = run_vm_to_end("score = 4\ndef show():\n    print(score)\nshow()\n");
        assert_eq!(out, "4\n");
    }

    /// `K.count = 7` where only a base declares `count`: CPython gives K its
    /// own and leaves the base's alone, as the compiled backends now do.
    #[test]
    fn vm_class_variable_set_through_a_subclass_stays_on_it() {
        let (out, status) = run_vm_to_end(
            "class G:\n    count = 20\n    def bump(self):\n        return self.count\nclass K(G):\n    pass\nclass L(K):\n    pass\nprint(G.count, K.count, L.count)\nK.count = 7\nprint(G.count, K.count, L.count)\nprint(G().bump(), K().bump(), L().bump())\nG.count = 30\nprint(G.count, K.count, L.count)\nL.count = L.count + 1\nprint(G.count, K.count, L.count)\n",
        );
        assert_eq!(status, Status::Finished, "{out}");
        assert_eq!(out, "20 20 20\n20 7 7\n20 7 7\n30 7 7\n30 7 8\n");
    }

    #[test]
    fn small_builtins_match_cpython() {
        // strip(chars), ljust/rjust/center (width in characters, CPython's
        // odd-width centring), list/set copy, float.is_integer, math.is*.
        let src = r#"import math
print("  x ".strip(), "x--".rstrip("-"), "--x".lstrip("-"), "xxhixx".strip("x"), "abcba".strip("ab"), "x  ".rstrip(), "hi".strip(None))
print("ab".center(5), "ab".center(6, "*"), "abc".center(6), "abc".center(7, "-"), "x".ljust(3, "."), "x".rjust(3, "."), "long".center(2))
print("[" + "ab".ljust(5) + "]", "[" + "ab".rjust(5) + "]")
xs = [1, 2]
ys = xs.copy()
ys.append(3)
s = {1, 2}
t = s.copy()
t.add(3)
print(xs, ys, s, t)
print((2.5).is_integer(), (3.0).is_integer(), (-4.0).is_integer(), float("inf").is_integer())
print(math.isfinite(1.0), math.isfinite(float("inf")), math.isinf(-float("inf")), math.isinf(2.0), math.isnan(float("nan")), math.isnan(1.0), math.isfinite(3))
print("é".center(4, "ñ"), "[" + "ññx".strip("ñ") + "]", "aé".rjust(4, "é"))
"#;
        let want = r#"x x x hi c x hi
  ab  **ab**  abc   --abc-- x.. ..x long
[ab   ] [   ab]
[1, 2] [1, 2, 3] {1, 2} {1, 2, 3}
False True True False
True False True False True False True
ñéññ [x] ééaé
"#;
        assert_eq!(vm_run(src), want);
        assert_eq!(
            vm_err("x = 'x'.strip(5)").as_deref(),
            Some(crate::messages::TYPE_STRIP_ARG.text)
        );
        assert_eq!(
            vm_err("x = 'x'.center(3, 'ab')").as_deref(),
            Some(crate::messages::TYPE_FILL_CHAR.text)
        );
    }

    #[test]
    fn floor_division_signs_and_the_one_overflowing_quotient() {
        let src = "lo = -2147483647 - 1\n\
                   print(7 // -2, 7 % -2, -7 // 2, -7 % 2, -7 // 8, -7 % 8, lo % -1)\n";
        assert_eq!(vm_run(src), "-4 -1 -4 1 -1 1 0\n");
        let err = vm_err("lo = -2147483647 - 1\nx = lo // -1\n").unwrap();
        assert!(err.contains("outside the range of whole numbers"), "{err}");
    }
}
