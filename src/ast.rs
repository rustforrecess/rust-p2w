//! Typed AST for the p2w Python subset.
//!
//! Deliberately small: it contains only the nodes the codegen handles, so the
//! parser and codegen grow together. Every node carries the 1-based source
//! line it started on, so any later stage can report a located error.
//!
//! `PartialEq` compares structure only (lines are ignored): two programs are
//! "equal" when they mean the same thing, which is also what tests want.

#[derive(Debug, Clone)]
pub struct Stmt {
    pub kind: StmtKind,
    pub line: usize,
    /// Byte range `[start, end)` of the statement in the source — full extent,
    /// i.e. header through the last line of the body for compound statements.
    /// `(0, 0)` when unset (e.g. a desugared statement with no single origin).
    pub span: Span,
}

impl PartialEq for Stmt {
    // Structure only — line and span are positional metadata, not meaning.
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    /// A bare expression used as a statement, e.g. `print("hi")`.
    Expr(Expr),
    /// Assignment to a simple name, e.g. `x = 5`.
    Assign(String, Expr),
    /// Annotated assignment, e.g. `x: int = 5`. Behaves like `Assign` in every
    /// backend except the native one, which uses `ann` to pick an unboxed
    /// representation for the slot (see VALUE_MODEL.md).
    AnnAssign {
        name: String,
        ann: Expr,
        value: Expr,
    },
    /// `if cond: ... [elif cond: ...]* [else: ...]`
    If {
        cond: Expr,
        body: Vec<Stmt>,
        elifs: Vec<(Expr, Vec<Stmt>)>,
        else_body: Option<Vec<Stmt>>,
    },
    /// `for var in range(start, end, step): ...` — the counted fast path.
    For {
        var: String,
        start: Expr,
        end: Expr,
        step: Expr,
        body: Vec<Stmt>,
        /// The `for var in range(...)` text, which no single `Expr` covers.
        header: Span,
    },
    /// `for var in iterable: ...` over a sequence (list or string).
    ForEach {
        var: String,
        iterable: Expr,
        body: Vec<Stmt>,
    },
    /// `while cond: ...`
    While { cond: Expr, body: Vec<Stmt> },
    /// `break` (inside a loop)
    Break,
    /// `continue` (inside a loop)
    Continue,
    /// `pass` — an explicit no-op statement (empty-body placeholder).
    Pass,
    /// `global a, b` — inside a function, these names mean the module's
    /// variables, so assigning one rebinds the module variable instead of
    /// making a local. At module level it changes nothing, as in Python.
    Global(Vec<String>),
    /// `def name(params) [-> ret]: ...` (top level only). `defaults` holds the
    /// default expressions for the trailing parameters (so `params[params.len()
    /// - defaults.len() ..]` each have one).
    ///
    /// `param_types` runs parallel to `params` — each entry is that parameter's
    /// `: T` annotation, or `None` if unannotated — and `return_type` is the
    /// `-> T`. Annotations are *hints*: codegen ignores them, exactly as Python
    /// does at runtime. They're kept so block surfaces can show types (the
    /// roadmap's typed-ports layer) and as groundwork for Mojo.
    Def {
        name: String,
        params: Vec<String>,
        param_types: Vec<Option<Expr>>,
        defaults: Vec<Expr>,
        return_type: Option<Expr>,
        body: Vec<Stmt>,
    },
    /// `return [expr]` (inside a function; bare return yields None)
    Return(Option<Expr>),
    /// `raise Name(argument)`: stop with one of Python's built-in errors
    /// (`messages::CLASSES`). `message` is the text CPython prints after
    /// `Name: `: `str()` of the argument (`repr()` for `KeyError`), or `""`
    /// with no argument, in which case only `Name` is printed.
    Raise { class: String, message: Expr },
    /// `raise` alone: the error of the `except` clause it is written in, again.
    Reraise,
    /// `try: body`, its `except` clauses and its `else` (empty if it has
    /// none). A `finally` as well puts this inside a `TryFinally`.
    Try {
        body: Vec<Stmt>,
        handlers: Vec<Handler>,
        else_body: Vec<Stmt>,
    },
    /// `try: body finally: finally`: `finally` runs once, however `body` ends.
    TryFinally { body: Vec<Stmt>, finally: Vec<Stmt> },
    /// `target[index] = value`
    SetIndex {
        target: Expr,
        index: Expr,
        value: Expr,
    },
    /// `class Name[(Base)]: ...` (top level only). Body splits into methods
    /// and class-level variable assignments.
    ClassDef {
        name: String,
        base: Option<String>,
        /// `class E(T, Enum)`: the data type `T` every member is, the
        /// pattern `IntEnum` packages (`base` is then `Enum`). The only
        /// two-base class the parser accepts; `enums.rs` lowers it to a
        /// subclass of `T`.
        mixin: Option<String>,
        methods: Vec<Method>,
        class_vars: Vec<(String, Expr)>,
    },
    /// `obj.attr = value`
    SetAttr {
        obj: Expr,
        attr: String,
        value: Expr,
    },
    /// Tuple-unpacking assignment, e.g. `a, b = pair` or `a, b = b, a`. Each
    /// target is a `Name`, `Index`, or `Attr`; `value` is any iterable.
    UnpackAssign { targets: Vec<Expr>, value: Expr },
    /// `import name[, name]*` (only `math` is supported for now).
    Import(Vec<String>),
}

/// One `except` clause. `as e` is the first statement of its body, setting `e`
/// to the error's text (`parser::ERROR_TEXT`): `e` is only ever text
/// (docs/EXCEPTIONS.md, rule 5).
#[derive(Debug, Clone, PartialEq)]
pub struct Handler {
    /// Built-in class names; each also catches the classes below it.
    pub classes: Vec<String>,
    pub body: Vec<Stmt>,
    pub line: usize,
}

impl Stmt {
    /// The body of a `with`, if this is the `try` the parser makes of one
    /// (`Parser::with_stmt`): a `try` the program wrote has its source span.
    pub fn with_body(&self) -> Option<&Vec<Stmt>> {
        match &self.kind {
            StmtKind::TryFinally { body, .. } if self.span == (0, 0) => {
                body.first().and_then(|s| match &s.kind {
                    StmtKind::Try { body, .. } if s.span == (0, 0) => Some(body),
                    _ => None,
                })
            }
            _ => None,
        }
    }

    /// The test and message of an `assert`, if this is the `if` the parser
    /// makes of one (`Parser::assert_stmt`). No message is the empty text.
    pub fn assert_parts(&self) -> Option<(&Expr, &Expr)> {
        let StmtKind::If { cond, body, .. } = &self.kind else {
            return None;
        };
        // A `not` the program wrote has its place in the source.
        if cond.full_span != (0, 0) {
            return None;
        }
        match (&cond.kind, body.as_slice()) {
            (
                ExprKind::Unary(UnOp::Not, test),
                [
                    Stmt {
                        kind: StmtKind::Raise { class, message },
                        ..
                    },
                ],
            ) if class == "AssertionError" => Some((test, message)),
            _ => None,
        }
    }

    /// The blocks of a `try` statement, in the order written; none for any
    /// other statement.
    pub fn try_blocks(&self) -> Vec<&Vec<Stmt>> {
        match &self.kind {
            StmtKind::Try {
                body,
                handlers,
                else_body,
            } => std::iter::once(body)
                .chain(handlers.iter().map(|h| &h.body))
                .chain([else_body])
                .collect(),
            StmtKind::TryFinally { body, finally } => vec![body, finally],
            _ => Vec::new(),
        }
    }

    pub fn try_blocks_mut(&mut self) -> Vec<&mut Vec<Stmt>> {
        match &mut self.kind {
            StmtKind::Try {
                body,
                handlers,
                else_body,
            } => std::iter::once(body)
                .chain(handlers.iter_mut().map(|h| &mut h.body))
                .chain([else_body])
                .collect(),
            StmtKind::TryFinally { body, finally } => vec![body, finally],
            _ => Vec::new(),
        }
    }
}

/// A method inside a class body. `params[0]` is conventionally `self`.
#[derive(Debug, Clone, PartialEq)]
pub struct Method {
    pub name: String,
    pub params: Vec<String>,
    /// Defaults for the LAST `defaults.len()` params. Always plain values
    /// (a number, a string, `True`/`False`/`None`): the parser refuses
    /// anything else, so every backend can fill one in at the dispatch
    /// point, where no caller's scope exists.
    pub defaults: Vec<Expr>,
    pub body: Vec<Stmt>,
    /// Defined under `@property`: `obj.name` reads it by calling it
    /// (`modules::lower_properties` rewrites the reads into calls).
    pub property: bool,
}

/// Byte range `[start, end)` of a node in the source. `(0, 0)` means none.
pub type Span = (usize, usize);

#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub line: usize,
    /// Where a diagnostic should point: the operator of a binary expression,
    /// the callee name of a call, otherwise the whole node.
    pub span: Span,
    /// The whole expression's source text. `(0, 0)` if the parser synthesized
    /// it.
    pub full_span: Span,
}

impl Expr {
    /// One step of a [`ExprKind::Chain`] as an ordinary binary node: `acc`
    /// (the result so far, usually a temporary) `op` operand `i`, with the
    /// line and operator span a `Bin` at that position would have had. A pass
    /// that walks a chain step by step builds each step this way and hands it
    /// to its existing `Bin` code, so a chain behaves exactly like the nested
    /// form, one level deep at a time. `start` is the chain's first byte.
    pub fn chain_step(
        op: BinOp,
        acc: Expr,
        operand: &Expr,
        at: (usize, Span),
        start: usize,
    ) -> Expr {
        Expr {
            kind: ExprKind::Bin(op, Box::new(acc), Box::new(operand.clone())),
            line: at.0,
            span: at.1,
            full_span: (start, operand.full_span.1),
        }
    }
}

impl PartialEq for Expr {
    // Structure only — line and span are positional metadata, not meaning.
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    /// `True` / `False` — a distinct runtime type (prints as True/False),
    /// numerically equal to 1/0 like Python.
    Bool(bool),
    /// `None` — the singleton a function returns when it doesn't `return`.
    NoneLit,
    Str(String),
    Name(String),
    Unary(UnOp, Box<Expr>),
    Bin(BinOp, Box<Expr>, Box<Expr>),
    /// `a + b + c + ...`: one operator repeated over three or more operands,
    /// kept flat so that no pass recurses once per term (a long string build
    /// otherwise overflowed a 1 MB stack near 150 terms). It means exactly
    /// the left-nested `((a + b) + c) + ...`, evaluated left to right; see
    /// [`Expr::chain_step`] for the binary form of each step. `ops[i]` is the
    /// line and span of the operator between operands `i` and `i + 1`.
    ///
    /// The parser makes one only for `+`, and never across parentheses:
    /// `(a + b) + c` keeps its inner node. Two operands stay a `Bin`.
    Chain(BinOp, Vec<Expr>, Vec<(usize, Span)>),
    /// A call by name, e.g. `print(...)`. Callee is a bare name for now.
    /// Keyword arguments appear in the arg list as `Kwarg` entries.
    Call(String, Vec<Expr>),
    /// A keyword argument `name=value`, only valid inside a call's arg list.
    Kwarg(String, Box<Expr>),
    /// A list literal, e.g. `[1, 2, 3]`.
    List(Vec<Expr>),
    /// A tuple, e.g. `(1, 2)`, `(1,)`, `()`, or a bare `1, 2`. Immutable.
    Tuple(Vec<Expr>),
    /// A dict literal, e.g. `{"a": 1}` (insertion-ordered, like Python).
    Dict(Vec<(Expr, Expr)>),
    /// Subscript read, e.g. `xs[i]` (lists and strings).
    Index(Box<Expr>, Box<Expr>),
    /// Slice read, e.g. `xs[1:3]`, `s[::-1]` (lists and strings). Any of the
    /// three bounds may be omitted (`None`).
    Slice {
        obj: Box<Expr>,
        start: Option<Box<Expr>>,
        stop: Option<Box<Expr>>,
        step: Option<Box<Expr>>,
    },
    /// A method call, e.g. `xs.append(v)`.
    MethodCall(Box<Expr>, String, Vec<Expr>),
    /// Attribute read, e.g. `obj.attr` (a `.name` not followed by `(`).
    Attr(Box<Expr>, String),
    /// `[element for x in it if cond ...]`
    ListComp {
        element: Box<Expr>,
        clauses: Vec<CompClause>,
    },
    /// `{key: value for x in it if cond ...}`
    DictComp {
        key: Box<Expr>,
        value: Box<Expr>,
        clauses: Vec<CompClause>,
    },
    /// `{element for x in it if cond ...}` — a set comprehension (deduped).
    SetComp {
        element: Box<Expr>,
        clauses: Vec<CompClause>,
    },
    /// A conditional expression `then if cond else orelse` (Python's ternary).
    /// Only the taken branch is evaluated.
    IfExp {
        cond: Box<Expr>,
        then: Box<Expr>,
        orelse: Box<Expr>,
    },
}

/// One clause of a comprehension: a `for` binding or an `if` filter, in source
/// order (a comprehension is `element` followed by one or more of these).
#[derive(Debug, Clone, PartialEq)]
pub enum CompClause {
    /// `for v in iter` or `for a, b in iter` (one or more name targets).
    For { vars: Vec<String>, iter: Expr },
    /// `if cond`
    If(Expr),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UnOp {
    Neg,
    Not,
    /// `~x` — bitwise inversion (`-x - 1`), integers only. Matches CPython and
    /// MicroPython/viper (machine-word invert on the native path).
    Invert,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinOp {
    // Arithmetic
    Add,
    /// The `+` of `target += value`. Exactly `Add`, except when the left
    /// side is a list: then it extends that list in place and the result IS
    /// that list (CPython's `list.__iadd__`), so every other name for the
    /// list sees the change. `target = target + value` builds a new list
    /// instead; the parser emits `IAdd` only for `+=`. The other in-place
    /// forms below work the same way; see [`BinOp::base`].
    IAdd,
    /// `*=`: on a list, repeats THAT list in place.
    IMul,
    /// `-=`: on a set, removes from THAT set in place.
    ISub,
    /// `|=`: on a set, adds to THAT set in place.
    IBitOr,
    /// `&=`: on a set, keeps only the shared members of THAT set.
    IBitAnd,
    /// `^=`: on a set, THAT set becomes the symmetric difference.
    IBitXor,
    Sub,
    Mul,
    /// `@`: matrix multiplication. No built-in type defines it (as in
    /// CPython); it dispatches `__matmul__` / `__rmatmul__` on instances.
    MatMul,
    Div,
    FloorDiv,
    Mod,
    Pow,
    // Bitwise on ints (or / and / xor) *or* set operations (union /
    // intersection / symmetric difference) — dispatched by operand type, the
    // same way `+` chooses int-add vs str/list-concat. This is CPython-exact
    // and matches viper's integer bit manipulation.
    BitOr,
    BitAnd,
    BitXor,
    // Bit shifts on integers: `<<`, `>>` (machine-word on the native/viper
    // path; arithmetic right shift, like CPython on non-negative ints).
    Shl,
    Shr,
    // Comparison (yield 0/1)
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    /// `x is None` / `x is not None` — identity against the `None` singleton
    /// specifically, not general object identity (parser rejects any other
    /// right-hand side; see the `is`/`is not` arms in `peek_infix`). Kept
    /// distinct from `Eq`/`Ne` because unlike those, this never dispatches to
    /// a class's `__eq__` override — it's a raw representation-level check
    /// (`ref.eq` against the `$NONE` global on WASM, a sentinel-value compare
    /// on native), the same reason real Python's `is` exists apart from `==`.
    Is,
    IsNot,
    // Logical (Python value semantics: the result is the deciding operand,
    // e.g. `2 and 1` is 1, `4 or 2` is 4; the right side is short-circuited)
    And,
    Or,
    // Membership: `x in seq` / `x not in seq` (lists, dict keys, substrings)
    In,
    NotIn,
}

impl BinOp {
    /// The plain operator an in-place form computes (`IMul` -> `Mul`);
    /// any other operator is its own base. Typing, lints and every numeric
    /// path use the base: an in-place form differs from it only when the
    /// left side is a list or a set, and only at run time.
    pub fn base(self) -> BinOp {
        match self {
            BinOp::IAdd => BinOp::Add,
            BinOp::IMul => BinOp::Mul,
            BinOp::ISub => BinOp::Sub,
            BinOp::IBitOr => BinOp::BitOr,
            BinOp::IBitAnd => BinOp::BitAnd,
            BinOp::IBitXor => BinOp::BitXor,
            op => op,
        }
    }

    /// Whether this is the operator of `target OP= value` that changes a
    /// list or set in place (CPython's `__iadd__`, `__imul__`, `__ior__`,
    /// ...): the result IS the left-hand container, changed, so every other
    /// name for it sees the change.
    pub fn in_place(self) -> bool {
        self.base() != self
    }

    /// The operator the parser gives `target OP= value`: the in-place form
    /// where one exists. `/=`, `//=`, `%=`, `**=`, `<<=`, `>>=` have none (no
    /// list or set defines them), so they stay plain.
    pub fn in_place_form(self) -> BinOp {
        match self {
            BinOp::Add => BinOp::IAdd,
            BinOp::Mul => BinOp::IMul,
            BinOp::Sub => BinOp::ISub,
            BinOp::BitOr => BinOp::IBitOr,
            BinOp::BitAnd => BinOp::IBitAnd,
            BinOp::BitXor => BinOp::IBitXor,
            op => op,
        }
    }
}

/// The second argument of `sum(items, start)`, which may be written
/// `start=...`.
pub fn sum_start(arg: &Expr) -> &Expr {
    match &arg.kind {
        ExprKind::Kwarg(k, v) if k == "start" => v,
        _ => arg,
    }
}
