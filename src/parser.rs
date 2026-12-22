//! Recursive-descent parser with Pratt (precedence-climbing) expression
//! parsing — the structure Ruff's Python parser uses. Compound statements
//! (`if`, `for`, `while`) consume indented blocks delimited by INDENT/DEDENT;
//! simple statements consume their trailing NEWLINE.

use crate::ast::{BinOp, CompClause, Expr, ExprKind, Handler, Method, Span, Stmt, StmtKind, UnOp};
use crate::error::CompileError;
use crate::lexer::{Tok, Token};
use crate::messages::CLASSES;

type Result<T> = std::result::Result<T, CompileError>;

/// One item of a subscript: `a[i]` or `a[1:3]`, or one part of `a[i, 1:3]`.
enum SubscriptItem {
    Value(Expr),
    Slice(Option<Box<Expr>>, Option<Box<Expr>>, Option<Box<Expr>>),
}

pub fn parse(tokens: &[Token]) -> Result<Vec<Stmt>> {
    let mut p = Parser {
        toks: tokens,
        pos: 0,
        next_tmp: 0,
        recovering: false,
        errors: Vec::new(),
        suppress_ternary: false,
        pending: Vec::new(),
        in_class: false,
        in_handler: false,
        error_names: Vec::new(),
    };
    let program = p.program()?;
    crate::tries::check(&program)?;
    Ok(program)
}

/// Parse as much as possible, never bailing on the first error. Returns the
/// statements that did parse (a partial AST) plus every error encountered. Used
/// by the IDE's text->blocks path so one typo doesn't blank the whole canvas —
/// the valid statements still become blocks, and each mistake is reported.
///
/// Recovery is at the top-level statement boundary: a broken statement (and, if
/// it was a block header, its orphaned indented body) is skipped, then parsing
/// resumes with the next statement.
pub fn parse_recovering(tokens: &[Token]) -> (Vec<Stmt>, Vec<CompileError>) {
    let mut p = Parser {
        toks: tokens,
        pos: 0,
        next_tmp: 0,
        recovering: true,
        errors: Vec::new(),
        suppress_ternary: false,
        pending: Vec::new(),
        in_class: false,
        in_handler: false,
        error_names: Vec::new(),
    };
    let (stmts, mut errors) = p.program_recovering();
    errors.extend(crate::tries::check(&stmts).err());
    (stmts, errors)
}

/// Parse a single expression (no trailing statement/newline) — used by the
/// step debugger to evaluate watch expressions in the current scope.
pub fn parse_expression(tokens: &[Token]) -> Result<Expr> {
    let mut p = Parser {
        toks: tokens,
        pos: 0,
        next_tmp: 0,
        recovering: false,
        errors: Vec::new(),
        suppress_ternary: false,
        pending: Vec::new(),
        in_class: false,
        in_handler: false,
        error_names: Vec::new(),
    };
    let e = p.expr(0)?;
    // Allow a trailing newline/EOF (the lexer appends one), but nothing else —
    // a watch is one expression, not a statement or a sequence.
    match p.peek() {
        Tok::Newline | Tok::Eof => Ok(e),
        other => Err(CompileError::at(
            p.line(),
            format!("a watch must be a single expression; found {other:?}"),
        )),
    }
}

struct Parser<'a> {
    toks: &'a [Token],
    pos: usize,
    /// Counter for compiler-introduced temporaries (e.g. desugaring a
    /// tuple-target `for` loop). The `.u` prefix can't collide with a Python
    /// name.
    next_tmp: usize,
    /// When true, a failed statement is recorded and skipped (at any nesting)
    /// instead of aborting the whole parse — see [`take_statement`].
    recovering: bool,
    /// Errors gathered while `recovering`.
    errors: Vec<CompileError>,
    /// Set while parsing a position that is an `or_test`, not a full `test` —
    /// a comprehension's `for … in <iter>` and `if <filter>` — so a trailing
    /// `… if … else …` is NOT swallowed as a conditional expression (Python's
    /// grammar forbids a bare ternary there; it needs parens). The element of
    /// a comprehension IS a full test, so ternary is allowed there.
    suppress_ternary: bool,
    /// Extra statements a single `statement()` desugared into (e.g. the tail of
    /// a chained assignment `x = y = e`). `take_statement` drains these after
    /// the primary statement, so `program`/`block` see them in order.
    pending: Vec<Stmt>,
    /// Parsing the statements directly inside a class body (not a method's
    /// body): the only place `@property` may stand.
    in_class: bool,
    /// Is `raise` alone allowed here: directly in an `except` clause?
    in_handler: bool,
    /// The names `as` has given errors in the clauses around this point.
    error_names: Vec<String>,
}

/// `as e` in an `except` clause sets `e` to this call: the text of the error
/// being handled. No program can write the name.
pub(crate) const ERROR_TEXT: &str = ".error_text";

/// The mark the parser puts on a `def` under `@property`; `class_stmt`
/// turns it into `Method { property: true }`. Only ever set on a def in a
/// class body, so it never reaches anything else.
const PROPERTY_MARK: &str = "@property ";

/// The name the parser gives a decorator's lambda: `@ensures(lambda n,
/// result: ...)` above a `def` becomes a `def` named `@decorator ensures`
/// holding the lambda, placed just before the decorated `def`. No program
/// can write the name; `contracts.rs` resolves it against the table of known
/// decorators and refuses any it doesn't know.
pub(crate) const DECORATOR_MARK: &str = "@decorator ";

impl<'a> Parser<'a> {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }

    fn peek2(&self) -> &Tok {
        &self.toks[(self.pos + 1).min(self.toks.len() - 1)].tok
    }

    fn line(&self) -> usize {
        self.toks[self.pos].line
    }

    /// Byte offset of the current token's first character (for AST node spans).
    fn byte(&self) -> usize {
        self.toks[self.pos].start
    }

    /// Byte offset one past the last *consumed* token — i.e. the end of a node
    /// that has just finished parsing at the current position.
    fn prev_end(&self) -> usize {
        self.toks[self.pos.saturating_sub(1)].end
    }

    /// A located error at the current token, carrying its byte span so the editor
    /// can underline exactly the offending token (up to the next token's start).
    fn err(&self, message: impl Into<String>) -> CompileError {
        let start = self.byte();
        let end = self
            .toks
            .get(self.pos + 1)
            .map(|t| t.start)
            .filter(|&e| e > start)
            .unwrap_or(start + 1);
        CompileError::at_span(self.line(), (start, end), message)
    }

    fn advance(&mut self) -> &Tok {
        let t = &self.toks[self.pos].tok;
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn expect(&mut self, want: &Tok, what: &str) -> Result<()> {
        if self.peek() == want {
            self.advance();
            Ok(())
        } else {
            Err(self.err(format!(
                "expected {what}, but found {}",
                describe(self.peek())
            )))
        }
    }

    /// Like `expect(Colon)`, but speaks the student's language: a header line
    /// (`if`/`for`/`def`/…) that runs straight into the end of the line almost
    /// always means a forgotten colon.
    fn expect_colon(&mut self) -> Result<()> {
        match self.peek() {
            Tok::Colon => {
                self.advance();
                Ok(())
            }
            Tok::Newline | Tok::Eof => {
                Err(self.err("did you forget a colon ':' at the end of this line?"))
            }
            other => Err(self.err(format!(
                "expected a ':' here, but found {}",
                describe(other)
            ))),
        }
    }

    /// If a statement failed to parse and it began with a word that looks like a
    /// misspelled keyword — immediately followed by another value, e.g. `fro i`,
    /// which is never valid Python — replace the error with a focused "did you
    /// mean" suggestion. The "two values in a row" guard keeps this from
    /// second-guessing valid code (`total = 0` never trips it). `start` is the
    /// token index where the statement began.
    fn suggest_keyword(&self, err: CompileError, start: usize) -> CompileError {
        let Some(Tok::Name(n)) = self.toks.get(start).map(|t| &t.tok) else {
            return err;
        };
        let next_is_value = matches!(
            self.toks.get(start + 1).map(|t| &t.tok),
            Some(Tok::Name(_) | Tok::Int(_) | Tok::Float(_) | Tok::Str(_) | Tok::FStr(_))
        );
        if !next_is_value {
            return err;
        }
        let line = self.toks[start].line;
        if n == "print" {
            return CompileError::at(line, "`print` needs parentheses, like `print(x)`");
        }
        match did_you_mean(n, STMT_KEYWORDS) {
            Some(kw) => CompileError::at(
                line,
                format!("`{n}` isn't a keyword — did you mean `{kw}`?"),
            ),
            None => err,
        }
    }

    /// After an imported name: ` as other`, kept in the import entry as
    /// `"numpy as np"` / `"math:sqrt as root"` until the front end rewrites
    /// it away (`modules::lower_import_aliases`). Empty when there is none.
    fn import_alias(&mut self) -> Result<String> {
        if !matches!(self.peek(), Tok::Name(n) if n == "as") {
            return Ok(String::new());
        }
        self.advance();
        match self.peek().clone() {
            Tok::Name(a)
                if !STMT_KEYWORDS.contains(&a.as_str())
                    && ![
                        "as", "in", "is", "not", "and", "or", "lambda", "None", "True", "False",
                    ]
                    .contains(&a.as_str()) =>
            {
                self.advance();
                Ok(format!(" as {a}"))
            }
            other => Err(self.err(format!("expected a name after `as`, found {other:?}"))),
        }
    }

    fn is_keyword(&self, kw: &str) -> bool {
        matches!(self.peek(), Tok::Name(n) if n == kw)
    }

    fn eat_keyword(&mut self, kw: &str) -> Result<()> {
        if self.is_keyword(kw) {
            self.advance();
            Ok(())
        } else {
            Err(self.err(format!("expected '{kw}'")))
        }
    }

    fn program(&mut self) -> Result<Vec<Stmt>> {
        let mut stmts = Vec::new();
        loop {
            while matches!(self.peek(), Tok::Newline) {
                self.advance();
            }
            if matches!(self.peek(), Tok::Eof) {
                break;
            }
            self.take_statement(&mut stmts)?;
        }
        Ok(stmts)
    }

    /// Parse one statement into `stmts`. In recovering mode a failure is
    /// recorded and the parser resynchronizes (returning Ok so the loop
    /// continues); in strict mode the error propagates. Shared by `program` and
    /// `block`, so recovery works at every nesting level.
    fn take_statement(&mut self, stmts: &mut Vec<Stmt>) -> Result<()> {
        let start = self.pos;
        match self.statement() {
            Ok(s) => {
                stmts.push(s);
                // Drain any statements the primary one desugared into (chained
                // assignment tail), preserving order.
                stmts.append(&mut self.pending);
                Ok(())
            }
            Err(e) => {
                let e = self.suggest_keyword(e, start);
                if !self.recovering {
                    return Err(e);
                }
                self.errors.push(e);
                let before = self.pos;
                self.synchronize();
                // Guarantee forward progress so we can't loop forever.
                if self.pos == before {
                    self.advance();
                }
                Ok(())
            }
        }
    }

    /// Like [`program`], but recovers after a bad statement and keeps going,
    /// accumulating every error instead of returning the first. (Recovery
    /// happens at every nesting level — see [`take_statement`] and [`block`].)
    fn program_recovering(&mut self) -> (Vec<Stmt>, Vec<CompileError>) {
        // `program` never returns Err while `recovering` (take_statement
        // swallows statement errors).
        let stmts = self.program().unwrap_or_default();
        (stmts, std::mem::take(&mut self.errors))
    }

    /// Skip past a broken statement to the next safe restart point: the rest of
    /// the current line, plus — if the broken statement was a block header — its
    /// orphaned indented body (a balanced INDENT..DEDENT), so the token stream
    /// stays in sync.
    fn synchronize(&mut self) {
        while !matches!(self.peek(), Tok::Newline | Tok::Dedent | Tok::Eof) {
            self.advance();
        }
        if matches!(self.peek(), Tok::Newline) {
            self.advance();
        }
        if matches!(self.peek(), Tok::Indent) {
            let mut depth = 0usize;
            loop {
                match self.peek() {
                    Tok::Indent => {
                        depth += 1;
                        self.advance();
                    }
                    Tok::Dedent => {
                        self.advance();
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    Tok::Eof => break,
                    _ => {
                        self.advance();
                    }
                }
            }
        }
    }

    /// An indented block: INDENT, one or more statements, DEDENT.
    fn block(&mut self) -> Result<Vec<Stmt>> {
        self.expect(&Tok::Indent, "an indented block")?;
        let mut stmts = Vec::new();
        loop {
            while matches!(self.peek(), Tok::Newline) {
                self.advance();
            }
            if matches!(self.peek(), Tok::Dedent | Tok::Eof) {
                break;
            }
            self.take_statement(&mut stmts)?;
        }
        self.expect(&Tok::Dedent, "the end of the indented block")?;
        // While recovering, every statement in the body may have been skipped;
        // an empty body is fine (the compound still renders). Strict mode still
        // rejects a genuinely empty block.
        if stmts.is_empty() && !self.recovering {
            return Err(self.err("this block is empty"));
        }
        Ok(stmts)
    }

    /// Parse one statement and stamp its full source span (header through the
    /// end of any body). Desugared statements pushed to `pending` keep `(0, 0)`
    /// since they have no single source origin.
    fn statement(&mut self) -> Result<Stmt> {
        let lo = self.byte();
        let mut s = self.statement_inner()?;
        if s.span == (0, 0) {
            s.span = (lo, self.prev_end());
        }
        Ok(s)
    }

    /// A line `match SOMETHING:`. `match` is an ordinary name in Python
    /// (`match = 3`, `match(x)`), and a statement keyword only in this
    /// shape: at the start of a line that ends in a colon.
    fn starts_match_statement(&self) -> bool {
        if !matches!(self.peek(), Tok::Name(n) if n == "match") {
            return false;
        }
        let mut last = None;
        for t in &self.toks[self.pos + 1..] {
            if matches!(t.tok, Tok::Newline) {
                break;
            }
            last = Some(&t.tok);
        }
        matches!(last, Some(Tok::Colon))
            && !matches!(
                self.toks.get(self.pos + 1).map(|t| &t.tok),
                Some(Tok::Colon) | None
            )
    }

    fn statement_inner(&mut self) -> Result<Stmt> {
        let line = self.line();
        if self.starts_match_statement() {
            return Err(self.err(
                "`match` isn't supported: write the choices with `if`, `elif` and `else`, \
                 like `if x == 1:` then `elif x == 2:`",
            ));
        }
        // `@name` above a `def` is a decorator; `@` elsewhere is matrix
        // multiplication, so a statement can only start with it as one.
        if matches!(self.peek(), Tok::At) {
            let is_property = matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Name(n)) if n == "property")
                && matches!(
                    self.toks.get(self.pos + 2).map(|t| &t.tok),
                    Some(Tok::Newline)
                );
            if !is_property && !self.in_class && self.decorator_with_lambda() {
                return self.decorator(line);
            }
            if is_property && self.in_class {
                self.advance(); // @
                self.advance(); // property
                self.advance(); // newline
                if !self.is_keyword("def") {
                    return Err(
                        self.err("`@property` goes on the line just above a method's `def`")
                    );
                }
                let mut def = self.def_stmt()?;
                if let StmtKind::Def { name, .. } = &mut def.kind {
                    *name = format!("{PROPERTY_MARK}{name}");
                }
                return Ok(def);
            }
            return Err(CompileError::at(
                line,
                if is_property {
                    "`@property` only goes on a method, inside a class"
                } else {
                    "decorators (an `@name` line above a `def`) aren't supported yet, \
                     except `@property` on a method and `@ensures(lambda ...)` from \
                     contracts: call the function yourself instead, like `g = d(g)` after \
                     the `def`"
                },
            )
            .with_kind(crate::error::ErrorKind::NotSupported));
        }
        if self.is_keyword("try") {
            return self.try_stmt();
        }
        if self.is_keyword("raise") {
            return self.raise_stmt();
        }
        if self.is_keyword("assert") {
            return self.assert_stmt();
        }
        if self.is_keyword("if") {
            return self.if_stmt();
        }
        if self.is_keyword("for") {
            return self.for_stmt();
        }
        if self.is_keyword("while") {
            return self.while_stmt();
        }
        if self.is_keyword("with") {
            return self.with_stmt();
        }
        if self.is_keyword("def") {
            return self.def_stmt();
        }
        if self.is_keyword("class") {
            return self.class_stmt();
        }
        if self.is_keyword("from") {
            self.advance();
            let module = match self.peek().clone() {
                Tok::Name(m) => {
                    self.advance();
                    m
                }
                other => {
                    return Err(self.err(format!(
                        "expected a module name after 'from', found {other:?}"
                    )));
                }
            };
            if !self.is_keyword("import") {
                return Err(self.err(format!("expected 'import' after 'from {module}'")));
            }
            self.advance();
            if matches!(self.peek(), Tok::Star) {
                return Err(self.err(
                    "`from module import *` isn't supported — name what you need, \
                     e.g. `from math import sqrt`"
                        .to_string(),
                ));
            }
            let mut names = Vec::new();
            loop {
                match self.peek().clone() {
                    Tok::Name(n) if n == "as" => {
                        return Err(self.err(format!(
                            "name what to import before `as`, like `from {module} import sqrt as root`"
                        )));
                    }
                    Tok::Name(n) => {
                        self.advance();
                        let alias = self.import_alias()?;
                        names.push(format!("{module}:{n}{alias}"));
                    }
                    other => {
                        return Err(self.err(format!("expected a name to import, found {other:?}")));
                    }
                }
                match self.peek().clone() {
                    Tok::Comma => {
                        self.advance();
                    }
                    _ => break,
                }
            }
            self.expect(&Tok::Newline, "a new line")?;
            return Ok(Stmt {
                kind: StmtKind::Import(names),
                line,
                span: (0, 0),
            });
        }
        if self.is_keyword("import") {
            self.advance();
            let mut names = Vec::new();
            loop {
                match self.peek().clone() {
                    Tok::Name(m) => {
                        self.advance();
                        let alias = self.import_alias()?;
                        names.push(format!("{m}{alias}"));
                    }
                    other => {
                        return Err(self.err(format!(
                            "expected a module name after 'import', found {other:?}"
                        )));
                    }
                }
                if matches!(self.peek(), Tok::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            self.expect(&Tok::Newline, "a new line")?;
            return Ok(Stmt {
                kind: StmtKind::Import(names),
                line,
                span: (0, 0),
            });
        }
        if self.is_keyword("return") {
            self.advance();
            let value = if matches!(self.peek(), Tok::Newline) {
                None
            } else {
                Some(self.expr_list()?)
            };
            self.expect(&Tok::Newline, "a new line")?;
            return Ok(Stmt {
                kind: StmtKind::Return(value),
                line,
                span: (0, 0),
            });
        }
        if self.is_keyword("break") {
            self.advance();
            self.expect(&Tok::Newline, "a new line")?;
            return Ok(Stmt {
                kind: StmtKind::Break,
                line,
                span: (0, 0),
            });
        }
        if self.is_keyword("continue") {
            self.advance();
            self.expect(&Tok::Newline, "a new line")?;
            return Ok(Stmt {
                kind: StmtKind::Continue,
                line,
                span: (0, 0),
            });
        }
        if self.is_keyword("del") {
            self.advance();
            let mut targets = vec![self.expr(0)?];
            while matches!(self.peek(), Tok::Comma) {
                self.advance();
                targets.push(self.expr(0)?);
            }
            self.expect(&Tok::Newline, "a new line")?;
            // `del container[index]` desugars to `container.pop(index)` with the
            // result discarded — same effect, and reuses the pop machinery
            // (list pop-by-index, dict pop-by-key) so no backend change. A bare
            // `del name` (unbinding a whole variable) isn't supported.
            let mut stmts = Vec::new();
            for t in targets {
                let ExprKind::Index(container, index) = t.kind else {
                    return Err(CompileError::at(
                        line,
                        "`del` removes an item like `del xs[0]` or `del d[key]` — \
                         deleting a whole variable isn't supported",
                    ));
                };
                stmts.push(Stmt {
                    kind: StmtKind::Expr(Expr {
                        kind: ExprKind::MethodCall(container, "pop".into(), vec![*index]),
                        line,
                        span: (0, 0),
                        full_span: (0, 0),
                    }),
                    line,
                    span: (0, 0),
                });
            }
            let first = stmts.remove(0);
            self.pending.extend(stmts);
            return Ok(first);
        }
        if self.is_keyword("pass") {
            self.advance();
            self.expect(&Tok::Newline, "a new line")?;
            return Ok(Stmt {
                kind: StmtKind::Pass,
                line,
                span: (0, 0),
            });
        }
        if self.is_keyword("global") {
            self.advance();
            let mut names = Vec::new();
            loop {
                match self.peek().clone() {
                    Tok::Name(n) => {
                        self.advance();
                        names.push(n);
                    }
                    _ => {
                        return Err(CompileError::at(
                            line,
                            "`global` needs the name of a variable, like `global score`",
                        ));
                    }
                }
                if !matches!(self.peek(), Tok::Comma) {
                    break;
                }
                self.advance();
            }
            self.expect(&Tok::Newline, "a new line")?;
            return Ok(Stmt {
                kind: StmtKind::Global(names),
                line,
                span: (0, 0),
            });
        }
        // Assignment or expression statement: parse the expression first,
        // then decide based on what follows. `target_list` makes a bare comma
        // list (`a, b` / `1, 2`) into a tuple and allows one starred target.
        let (e, star) = self.target_list()?;
        // A starred target is only meaningful as the left of `a, *rest = xs`.
        // Anywhere else (`*x += 1`, `*x`, `*x: T`) it's a mistake.
        if star.is_some() && !matches!(self.peek(), Tok::Eq) {
            return Err(CompileError::at(
                line,
                "a starred target (*x) is only allowed on the left of an unpacking assignment, like `a, *rest = xs`",
            ));
        }
        // Augmented assignment `target OP= rhs` desugars to `target = target OP
        // rhs`. Python works out the parts of the target once, before `rhs`;
        // `target_once` stores them where reading them again could differ.
        // `+=`, `*=`, `-=`,
        // `|=`, `&=`, `^=` keep their own in-place operators (IAdd, ...): on
        // a list or set they change that object, which `target = target OP
        // rhs` must not.
        if let Tok::AugAssign(op) = self.peek().clone() {
            self.advance();
            let op = op.in_place_form();
            let rhs = self.expr(0)?;
            self.expect(&Tok::Newline, "a new line")?;
            let combined = |read: Expr, rhs: Expr| Expr {
                kind: ExprKind::Bin(op, Box::new(read), Box::new(rhs)),
                line,
                span: (0, 0),
                full_span: (0, 0),
            };
            return match e.kind {
                ExprKind::Name(name) => {
                    let read = Expr {
                        kind: ExprKind::Name(name.clone()),
                        line,
                        span: (0, 0),
                        full_span: (0, 0),
                    };
                    Ok(Stmt {
                        kind: StmtKind::Assign(name, combined(read, rhs)),
                        line,
                        span: (0, 0),
                    })
                }
                ExprKind::Index(mut target, mut index) => {
                    let stored = self.target_once([&mut *target, &mut *index], &rhs);
                    let read = Expr {
                        kind: ExprKind::Index(target.clone(), index.clone()),
                        line,
                        span: (0, 0),
                        full_span: (0, 0),
                    };
                    Ok(self.after(
                        stored,
                        Stmt {
                            kind: StmtKind::SetIndex {
                                target: *target,
                                index: *index,
                                value: combined(read, rhs),
                            },
                            line,
                            span: (0, 0),
                        },
                    ))
                }
                ExprKind::Attr(mut obj, attr) => {
                    let stored = self.target_once([&mut *obj], &rhs);
                    let read = Expr {
                        kind: ExprKind::Attr(obj.clone(), attr.clone()),
                        line,
                        span: (0, 0),
                        full_span: (0, 0),
                    };
                    Ok(self.after(
                        stored,
                        Stmt {
                            kind: StmtKind::SetAttr {
                                obj: *obj,
                                attr,
                                value: combined(read, rhs),
                            },
                            line,
                            span: (0, 0),
                        },
                    ))
                }
                _ => Err(CompileError::at(
                    line,
                    "can only use += on a variable, an index like xs[i], or an attribute",
                )),
            };
        }
        // Annotated assignment `name: T = value`. The native backend uses `T` to
        // pick an unboxed representation; other backends treat it as a plain
        // assignment. Only a bare name may be annotated.
        if matches!(self.peek(), Tok::Colon) {
            if let ExprKind::Name(name) = e.kind {
                self.advance(); // ':'
                let ann = self.type_expr()?;
                self.expect(&Tok::Eq, "'=' after a type annotation")?;
                let value = self.expr_list()?;
                self.expect(&Tok::Newline, "a new line")?;
                return Ok(Stmt {
                    kind: StmtKind::AnnAssign { name, ann, value },
                    line,
                    span: (0, 0),
                });
            }
            return Err(CompileError::at(
                line,
                "a type annotation ':' can only follow a variable name",
            ));
        }
        if matches!(self.peek(), Tok::Eq) {
            self.advance();
            // `name = lambda params: expr` desugars to `def name(params):
            // return expr` — functions aren't first-class in the subset, so
            // the assigned-to-a-name form is THE lambda form, and the
            // desugaring gives it to all three backends (WASM, native,
            // debugger) at once. Blocks/text round-trips canonicalize it to
            // the def spelling.
            if self.is_keyword("lambda") {
                let ExprKind::Name(name) = e.kind else {
                    return Err(CompileError::at(
                        line,
                        "a lambda can only be assigned to a simple name (f = lambda x: ...)",
                    ));
                };
                return self.lambda_def(name, line);
            }
            let value = self.expr_list()?;
            // Chained assignment `x = y = … = value`: the just-parsed `value` is
            // actually another TARGET when another `=` follows. Collect the whole
            // chain; the last item is the real value.
            if matches!(self.peek(), Tok::Eq) {
                let mut chain = vec![e, value];
                while matches!(self.peek(), Tok::Eq) {
                    self.advance();
                    chain.push(self.expr_list()?);
                }
                self.expect(&Tok::Newline, "a new line")?;
                let value = chain.pop().expect("chain has the value");
                // Targets must be simple names (the K-12 form). Extract them.
                let mut names = Vec::with_capacity(chain.len());
                for t in chain {
                    match t.kind {
                        ExprKind::Name(n) => names.push(n),
                        _ => {
                            return Err(CompileError::at(
                                line,
                                "chained assignment (a = b = …) only works with simple names",
                            ));
                        }
                    }
                }
                // Bind every name to `value`, evaluated ONCE: the last name takes
                // the value, each earlier name copies from the next. (Binding
                // order is unobservable for plain names, and this keeps refcounts
                // exact — every name owns one reference.)
                let last = names.pop().expect("at least two targets");
                let first = Stmt {
                    kind: StmtKind::Assign(last.clone(), value),
                    line,
                    span: (0, 0),
                };
                let mut prev = last;
                for name in names.into_iter().rev() {
                    self.pending.push(Stmt {
                        kind: StmtKind::Assign(
                            name.clone(),
                            Expr {
                                kind: ExprKind::Name(prev),
                                line,
                                span: (0, 0),
                                full_span: (0, 0),
                            },
                        ),
                        line,
                        span: (0, 0),
                    });
                    prev = name;
                }
                return Ok(first);
            }
            self.expect(&Tok::Newline, "a new line")?;
            // A star is only valid inside a tuple target (`*a = xs` is an error,
            // caught here now that we know `e` isn't a `Tuple`).
            if star.is_some() && !matches!(e.kind, ExprKind::Tuple(_)) {
                return Err(CompileError::at(
                    line,
                    "a starred target (*x) must be part of a list, like `*rest, last = xs`",
                ));
            }
            return match e.kind {
                ExprKind::Name(name) => Ok(Stmt {
                    kind: StmtKind::Assign(name, value),
                    line,
                    span: (0, 0),
                }),
                ExprKind::Index(target, index) => Ok(Stmt {
                    kind: StmtKind::SetIndex {
                        target: *target,
                        index: *index,
                        value,
                    },
                    line,
                    span: (0, 0),
                }),
                ExprKind::Attr(obj, attr) => Ok(Stmt {
                    kind: StmtKind::SetAttr {
                        obj: *obj,
                        attr,
                        value,
                    },
                    line,
                    span: (0, 0),
                }),
                // `a, b = ...` unpacks; each target must be assignable.
                ExprKind::Tuple(targets) => {
                    for t in &targets {
                        if !matches!(
                            t.kind,
                            ExprKind::Name(_) | ExprKind::Index(..) | ExprKind::Attr(..)
                        ) {
                            return Err(CompileError::at(
                                line,
                                "unpacking targets must be variables, indices, or attributes",
                            ));
                        }
                    }
                    match star {
                        None => Ok(Stmt {
                            kind: StmtKind::UnpackAssign { targets, value },
                            line,
                            span: (0, 0),
                        }),
                        Some(k) => self.build_starred_unpack(targets, k, value, line),
                    }
                }
                ExprKind::Slice { .. } => Err(CompileError::at(
                    line,
                    "slice assignment (xs[a:b] = ...) isn't supported yet",
                )),
                _ => Err(CompileError::at(
                    line,
                    "can only assign to a variable, an index like xs[i], or an attribute like obj.x",
                )),
            };
        }
        self.expect(&Tok::Newline, "a new line")?;
        Ok(Stmt {
            kind: StmtKind::Expr(e),
            line,
            span: (0, 0),
        })
    }

    /// `raise Name`, `raise Name()` or `raise Name(argument)`, for a built-in
    /// error class. The argument becomes the message CPython prints after
    /// `Name: `, so the backends only print text (see `StmtKind::Raise`).
    fn raise_stmt(&mut self) -> Result<Stmt> {
        use crate::error::ErrorKind::NotSupported;
        let line = self.line();
        self.eat_keyword("raise")?;
        if matches!(self.peek(), Tok::Newline) {
            self.advance();
            if !self.in_handler {
                return Err(CompileError::at(
                    line,
                    "`raise` on its own repeats the error being handled, so it only works \
                     inside `except`. Name an error, like `raise ValueError(\"too big\")`.",
                )
                .with_kind(NotSupported));
            }
            return Ok(Stmt {
                kind: StmtKind::Reraise,
                line,
                span: (0, 0),
            });
        }
        let what = self.expr(0)?;
        if self.is_keyword("from") {
            return Err(CompileError::at(
                line,
                "`raise ... from ...` isn't supported: raise the error on its own",
            )
            .with_kind(NotSupported));
        }
        self.expect(&Tok::Newline, "a new line")?;
        let (class, args) = match what.kind {
            ExprKind::Name(n) => (n, Vec::new()),
            ExprKind::Call(n, args) => (n, args),
            _ => {
                return Err(CompileError::at(
                    line,
                    "`raise` needs an error to raise, like `raise ValueError(\"too big\")`",
                ));
            }
        };
        if args.is_empty() && self.error_names.contains(&class) {
            return Err(CompileError::at(
                line,
                "To raise the same error again, write `raise` on its own.",
            )
            .with_kind(NotSupported));
        }
        if !CLASSES.iter().any(|c| c.raised && c.name == class) {
            return Err(CompileError::at(
                line,
                format!(
                    "`{class}` isn't one of Python's built-in errors that `raise` can use \
                     here; try `ValueError`, `TypeError` or `IndexError` \
                     (your own error classes aren't supported yet)"
                ),
            )
            .with_kind(NotSupported));
        }
        if args.iter().any(|a| matches!(a.kind, ExprKind::Kwarg(..))) {
            return Err(CompileError::at(
                line,
                format!("give `{class}` its message without a name, like `{class}(\"...\")`"),
            )
            .with_kind(NotSupported));
        }
        let message = match args.len() {
            0 => Expr {
                kind: ExprKind::Str(String::new()),
                line,
                span: (0, 0),
                full_span: (0, 0),
            },
            1 => {
                let arg = args.into_iter().next().expect("one argument");
                // CPython prints str(argument), except KeyError, whose
                // message is the key's repr (`KeyError: 'x'`).
                let f = if class == "KeyError" { "repr" } else { "str" };
                Expr {
                    kind: ExprKind::Call(f.into(), vec![arg]),
                    line,
                    span: (0, 0),
                    full_span: (0, 0),
                }
            }
            _ => {
                return Err(CompileError::at(
                    line,
                    format!("give `{class}` one message, like `{class}(\"what went wrong\")`"),
                )
                .with_kind(NotSupported));
            }
        };
        Ok(Stmt {
            kind: StmtKind::Raise { class, message },
            line,
            span: (0, 0),
        })
    }

    /// `assert test` and `assert test, message`: what it means, which is
    /// `if not test: raise AssertionError(message)`. The message is only
    /// worked out when the test fails, as in CPython. `Stmt::assert_parts`
    /// tells this `if` from one the program wrote, by the `not` having no
    /// place in the source.
    fn assert_stmt(&mut self) -> Result<Stmt> {
        let line = self.line();
        self.eat_keyword("assert")?;
        let test = self.expr(0)?;
        let message = if matches!(self.peek(), Tok::Comma) {
            self.advance();
            Some(self.expr(0)?)
        } else {
            None
        };
        if message.is_none() && matches!(test.kind, ExprKind::Tuple(_)) {
            return Err(CompileError::at(
                line,
                "this `assert` can never fail: the brackets make the test and its message \
                 one tuple, and a tuple with something in it counts as true. Write it \
                 without them, like `assert speed > 0, \"speed must be positive\"`.",
            )
            .with_kind(crate::error::ErrorKind::NotSupported));
        }
        self.expect(&Tok::Newline, "a new line")?;
        let made = |kind: ExprKind| Expr {
            kind,
            line,
            span: (0, 0),
            full_span: (0, 0),
        };
        let message = match message {
            Some(m) => made(ExprKind::Call("str".into(), vec![m])),
            None => made(ExprKind::Str(String::new())),
        };
        let failed = Stmt {
            kind: StmtKind::Raise {
                class: "AssertionError".into(),
                message,
            },
            line,
            span: (0, 0),
        };
        Ok(Stmt {
            kind: StmtKind::If {
                cond: made(ExprKind::Unary(UnOp::Not, Box::new(test))),
                body: vec![failed],
                elifs: Vec::new(),
                else_body: None,
            },
            line,
            span: (0, 0),
        })
    }

    /// `try:` with its `except`, `else` and `finally` parts
    /// (docs/EXCEPTIONS.md). `try/except/finally` is a `try/except` inside a
    /// `try/finally`, which is what it means.
    fn try_stmt(&mut self) -> Result<Stmt> {
        let line = self.line();
        let lo = self.byte();
        self.eat_keyword("try")?;
        self.expect_colon()?;
        self.expect(&Tok::Newline, "a new line")?;
        let body = self.block()?;
        let mut handlers = Vec::new();
        while self.is_keyword("except") {
            handlers.push(self.except_clause()?);
        }
        let mut else_body = Vec::new();
        if self.is_keyword("else") {
            if handlers.is_empty() {
                return Err(
                    self.err("`else` runs when nothing went wrong, so it comes after an `except`")
                );
            }
            self.advance();
            self.expect_colon()?;
            self.expect(&Tok::Newline, "a new line")?;
            else_body = self.block()?;
        }
        let end = self.prev_end();
        let stmt = |kind, span| Stmt { kind, line, span };
        let whole = |body, handlers, else_body| StmtKind::Try {
            body,
            handlers,
            else_body,
        };
        if !self.is_keyword("finally") {
            if handlers.is_empty() {
                return Err(self.err(
                    "a `try:` needs an `except` after it, at the same indentation, like \
                     `except ValueError:`",
                ));
            }
            return Ok(stmt(whole(body, handlers, else_body), (0, 0)));
        }
        self.advance();
        self.expect_colon()?;
        self.expect(&Tok::Newline, "a new line")?;
        let was_in_handler = std::mem::replace(&mut self.in_handler, false);
        let finally = self.block();
        self.in_handler = was_in_handler;
        let finally = finally?;
        let body = if handlers.is_empty() {
            body
        } else {
            vec![stmt(whole(body, handlers, else_body), (lo, end))]
        };
        Ok(stmt(StmtKind::TryFinally { body, finally }, (0, 0)))
    }

    /// One `except` clause.
    fn except_clause(&mut self) -> Result<Handler> {
        let line = self.line();
        let refuse = |words: String| {
            Err(CompileError::at(line, words).with_kind(crate::error::ErrorKind::NotSupported))
        };
        self.eat_keyword("except")?;
        if matches!(self.peek(), Tok::Colon) {
            return refuse(CATCH_ALL.into());
        }
        if matches!(self.peek(), Tok::Star) {
            return refuse("`except*` isn't supported: use `except` and one error".into());
        }
        let what = self.expr(0)?;
        if matches!(self.peek(), Tok::Comma) {
            return refuse(
                "To catch either error, put them in brackets: \
                 `except (ValueError, KeyError):`."
                    .into(),
            );
        }
        let named = match what.kind {
            ExprKind::Tuple(items) if !items.is_empty() => items,
            _ => vec![what],
        };
        let mut classes = Vec::new();
        for e in named {
            let name = match &e.kind {
                ExprKind::Name(n) => n.clone(),
                ExprKind::Attr(_, n) => n.clone(),
                _ => {
                    return refuse(
                        "`except` needs the name of an error, like `except ValueError:`".into(),
                    );
                }
            };
            match CLASSES.iter().find(|c| c.name == name) {
                Some(c) if c.caught && matches!(e.kind, ExprKind::Name(_)) => classes.push(name),
                Some(c) if c.name == "AssertionError" => {
                    return refuse(
                        "This error means a promise in the program was broken. Fix the line it \
                         names; catching it would hide the mistake."
                            .into(),
                    );
                }
                Some(c) if !c.caught => return refuse(CATCH_ALL.into()),
                _ if name == "BaseException" => return refuse(CATCH_ALL.into()),
                _ => {
                    let names: Vec<&str> = CLASSES
                        .iter()
                        .filter(|c| c.caught)
                        .map(|c| c.name)
                        .collect();
                    let hint = did_you_mean(&name, &names)
                        .map(|n| format!(" Did you mean `{n}`?"))
                        .unwrap_or_default();
                    return refuse(format!(
                        "`{name}` isn't one of Python's built-in errors that `except` can use \
                         here.{hint}"
                    ));
                }
            }
        }
        let name = if self.is_keyword("as") {
            self.advance();
            match self.peek().clone() {
                Tok::Name(n) if !STMT_KEYWORDS.contains(&n.as_str()) => {
                    self.advance();
                    Some(n)
                }
                other => {
                    return Err(self.err(format!(
                        "expected a name after `as`, found {}",
                        describe(&other)
                    )));
                }
            }
        } else {
            None
        };
        self.expect_colon()?;
        self.expect(&Tok::Newline, "a new line")?;
        let was_in_handler = std::mem::replace(&mut self.in_handler, true);
        self.error_names.extend(name.clone());
        let body = self.block();
        self.in_handler = was_in_handler;
        if name.is_some() {
            self.error_names.pop();
        }
        let mut body = body?;
        if !body.is_empty() && body.iter().all(|s| matches!(s.kind, StmtKind::Pass)) {
            return refuse(
                "If this goes wrong, your program will carry on as if it had worked. Show a \
                 message, use another value, or try again."
                    .into(),
            );
        }
        if let Some(n) = name {
            let text = Expr {
                kind: ExprKind::Call(ERROR_TEXT.into(), Vec::new()),
                line,
                span: (0, 0),
                full_span: (0, 0),
            };
            body.insert(
                0,
                Stmt {
                    kind: StmtKind::Assign(n, text),
                    line,
                    span: (0, 0),
                },
            );
        }
        Ok(Handler {
            classes,
            body,
            line,
        })
    }

    fn if_stmt(&mut self) -> Result<Stmt> {
        let line = self.line();
        self.eat_keyword("if")?;
        let cond = self.expr(0)?;
        self.expect_colon()?;
        self.expect(&Tok::Newline, "a new line")?;
        let body = self.block()?;

        let mut elifs = Vec::new();
        let mut else_body = None;
        loop {
            if self.is_keyword("elif") {
                self.advance();
                let c = self.expr(0)?;
                self.expect_colon()?;
                self.expect(&Tok::Newline, "a new line")?;
                let b = self.block()?;
                elifs.push((c, b));
            } else if self.is_keyword("else") {
                self.advance();
                self.expect_colon()?;
                self.expect(&Tok::Newline, "a new line")?;
                else_body = Some(self.block()?);
                break;
            } else {
                break;
            }
        }
        Ok(Stmt {
            kind: StmtKind::If {
                cond,
                body,
                elifs,
                else_body,
            },
            line,
            span: (0, 0),
        })
    }

    fn def_stmt(&mut self) -> Result<Stmt> {
        let line = self.line();
        self.eat_keyword("def")?;
        let name = match self.peek().clone() {
            Tok::Name(n) => {
                self.advance();
                n
            }
            other => {
                return Err(self.err(format!(
                    "expected a function name after 'def', found {other:?}"
                )));
            }
        };
        self.expect(&Tok::LParen, "'(' after the function name")?;
        let mut params = Vec::new();
        let mut param_types: Vec<Option<Expr>> = Vec::new();
        let mut defaults: Vec<Expr> = Vec::new();
        if !matches!(self.peek(), Tok::RParen) {
            loop {
                match self.peek().clone() {
                    Tok::Name(p) => {
                        self.advance();
                        if params.contains(&p) {
                            return Err(self.err(format!("duplicate parameter name '{p}'")));
                        }
                        params.push(p);
                        // Optional type annotation (`: T`). A hint only — see
                        // StmtKind::Def — but parsed so the signature is faithful.
                        if matches!(self.peek(), Tok::Colon) {
                            self.advance();
                            param_types.push(Some(self.type_expr()?));
                        } else {
                            param_types.push(None);
                        }
                        // Optional default value (`= expr`).
                        if matches!(self.peek(), Tok::Eq) {
                            self.advance();
                            defaults.push(self.expr(0)?);
                        } else if !defaults.is_empty() {
                            return Err(self.err(
                                "a parameter without a default can't follow one with a default",
                            ));
                        }
                    }
                    other => {
                        return Err(self.err(format!("expected a parameter name, found {other:?}")));
                    }
                }
                if matches!(self.peek(), Tok::Comma) {
                    self.advance();
                    if matches!(self.peek(), Tok::RParen) {
                        break; // trailing comma
                    }
                } else {
                    break;
                }
            }
        }
        self.expect(&Tok::RParen, "')'")?;
        // Optional return annotation (`-> T`).
        let return_type = if matches!(self.peek(), Tok::Arrow) {
            self.advance();
            Some(self.type_expr()?)
        } else {
            None
        };
        self.expect_colon()?;
        self.expect(&Tok::Newline, "a new line")?;
        let was_in_class = std::mem::replace(&mut self.in_class, false);
        let was_in_handler = std::mem::replace(&mut self.in_handler, false);
        let body = self.block();
        self.in_handler = was_in_handler;
        self.in_class = was_in_class;
        let body = body?;
        Ok(Stmt {
            kind: StmtKind::Def {
                name,
                params,
                param_types,
                defaults,
                return_type,
                body,
            },
            line,
            span: (0, 0),
        })
    }

    /// Parse a type annotation (the `T` in `x: T` or `-> T`). A type is just an
    /// expression here — `int`, `str`, `list[int]`, `dict[str, int]` — so we
    /// reuse the expression parser; it stops cleanly at `,`, `=`, `)`, or `:`.
    fn type_expr(&mut self) -> Result<Expr> {
        self.expr(0)
    }

    fn class_stmt(&mut self) -> Result<Stmt> {
        let line = self.line();
        self.eat_keyword("class")?;
        let name = match self.peek().clone() {
            Tok::Name(n) => {
                self.advance();
                n
            }
            other => {
                return Err(self.err(format!(
                    "expected a class name after 'class', found {other:?}"
                )));
            }
        };
        // Optional single base class: `class Name(Base):`, or an enum with a
        // data-type mixin: `class Name(T, Enum):`.
        let mut base = None;
        let mut mixin = None;
        if matches!(self.peek(), Tok::LParen) {
            self.advance();
            if !matches!(self.peek(), Tok::RParen) {
                match self.peek().clone() {
                    Tok::Name(b) => {
                        self.advance();
                        base = Some(b);
                    }
                    other => {
                        return Err(
                            self.err(format!("expected a base class name, found {other:?}"))
                        );
                    }
                }
                if matches!(self.peek(), Tok::Comma) {
                    self.advance();
                    if matches!(self.peek(), Tok::Name(n) if n == "Enum") {
                        self.advance();
                        mixin = base.replace("Enum".to_string());
                    } else {
                        return Err(self.err(
                            "multiple inheritance isn't supported — one base class only \
                             (or `(T, Enum)`, an Enum whose members are `T`s)",
                        ));
                    }
                }
            }
            self.expect(&Tok::RParen, "')'")?;
        }
        self.expect_colon()?;
        self.expect(&Tok::Newline, "a new line")?;
        // Reuse the normal block parser, then split the body into methods and
        // class-level variable assignments.
        let was_in_class = std::mem::replace(&mut self.in_class, true);
        let body = self.block();
        self.in_class = was_in_class;
        let body = body?;
        let mut methods = Vec::new();
        let mut class_vars = Vec::new();
        for stmt in body {
            match stmt.kind {
                StmtKind::Def {
                    name,
                    params,
                    defaults,
                    body,
                    // Method annotations are accepted but, like Python at
                    // runtime, ignored (the Method struct stays untyped).
                    ..
                } => {
                    let first = params.len() - defaults.len();
                    let defaults = defaults
                        .into_iter()
                        .zip(&params[first..])
                        .map(|(d, p)| method_default(d, p))
                        .collect::<Result<Vec<_>>>()?;
                    let (name, property) = match name.strip_prefix(PROPERTY_MARK) {
                        Some(n) => (n.to_string(), true),
                        None => (name, false),
                    };
                    if property && params.len() != 1 {
                        return Err(CompileError::at(
                            stmt.line,
                            format!("a property takes only `self`: `def {name}(self):`"),
                        ));
                    }
                    methods.push(Method {
                        name,
                        params,
                        defaults,
                        body,
                        property,
                    })
                }
                StmtKind::Assign(n, v) => class_vars.push((n, v)),
                // A docstring: the class's first statement, just a string.
                StmtKind::Expr(Expr {
                    kind: ExprKind::Str(_),
                    ..
                }) if methods.is_empty() && class_vars.is_empty() => {}
                // `class Triangle(Shape): pass` — a variant with nothing of
                // its own, the shape a data definition's leaf usually takes.
                StmtKind::Pass => {}
                _ => {
                    return Err(CompileError::at(
                        stmt.line,
                        "a class body can only contain methods (def), variable assignments, and pass",
                    ));
                }
            }
        }
        Ok(Stmt {
            kind: StmtKind::ClassDef {
                name,
                base,
                mixin,
                methods,
                class_vars,
            },
            line,
            span: (0, 0),
        })
    }

    fn while_stmt(&mut self) -> Result<Stmt> {
        let line = self.line();
        self.eat_keyword("while")?;
        let cond = self.expr(0)?;
        self.expect_colon()?;
        self.expect(&Tok::Newline, "a new line")?;
        let body = self.block()?;
        Ok(Stmt {
            kind: StmtKind::While { cond, body },
            line,
            span: (0, 0),
        })
    }

    /// `with EXPR as NAME: BODY` means, as in Python:
    ///
    /// ```python
    /// .u0 = EXPR
    /// NAME = .u0.__enter__()
    /// .u1 = None
    /// try:
    ///     try:
    ///         BODY
    ///     except Exception:      # any error
    ///         .u1 = True
    ///         raise
    /// finally:
    ///     .u0.__exit__(.u1, .u1, .u1)
    /// ```
    ///
    /// `__exit__` may only ask whether its arguments are `None`, and can't
    /// hide the error (`tries.rs`). `__enter__`/`__exit__` are ordinary
    /// method calls here: whatever dispatches `.append()` to a builtin list
    /// or a user class's own method handles these the same way, so this works
    /// for any object implementing the protocol. `as NAME` is required for
    /// now (every context manager this subset ships wants the bound value);
    /// bare `with EXPR:` can be added if a real case needs it.
    fn with_stmt(&mut self) -> Result<Stmt> {
        let line = self.line();
        self.eat_keyword("with")?;
        let ctx_expr = self.expr(0)?;
        self.eat_keyword("as")?;
        let name = match self.peek().clone() {
            Tok::Name(n) => {
                self.advance();
                n
            }
            other => {
                return Err(self.err(format!("expected a name after 'as', found {other:?}")));
            }
        };
        self.expect_colon()?;
        self.expect(&Tok::Newline, "a new line")?;
        let body = self.block()?;

        let expr = |kind| Expr {
            kind,
            line,
            span: (0, 0),
            full_span: (0, 0),
        };
        let stmt = |kind| Stmt {
            kind,
            line,
            span: (0, 0),
        };
        let manager = self.fresh_tmp();
        let failed = self.fresh_tmp();
        let call = |method: &str, args| {
            expr(ExprKind::MethodCall(
                Box::new(expr(ExprKind::Name(manager.clone()))),
                method.into(),
                args,
            ))
        };
        let set_failed = |v| stmt(StmtKind::Assign(failed.clone(), expr(v)));
        let told = || expr(ExprKind::Name(failed.clone()));
        let watched = stmt(StmtKind::Try {
            body,
            handlers: vec![Handler {
                classes: vec![CLASSES[0].name.to_string()],
                body: vec![set_failed(ExprKind::Bool(true)), stmt(StmtKind::Reraise)],
                line,
            }],
            else_body: Vec::new(),
        });
        let exit = call("__exit__", vec![told(), told(), told()]);
        self.pending.extend([
            stmt(StmtKind::Assign(name, call("__enter__", Vec::new()))),
            set_failed(ExprKind::NoneLit),
            stmt(StmtKind::TryFinally {
                body: vec![watched],
                finally: vec![stmt(StmtKind::Expr(exit))],
            }),
        ]);
        Ok(stmt(StmtKind::Assign(manager.clone(), ctx_expr)))
    }

    fn for_stmt(&mut self) -> Result<Stmt> {
        let line = self.line();
        let lo = self.byte();
        self.eat_keyword("for")?;
        // One or more comma-separated loop variables (`for k, v in ...`).
        let mut targets = vec![self.for_target_name()?];
        while matches!(self.peek(), Tok::Comma) {
            self.advance();
            targets.push(self.for_target_name()?);
        }
        let var = targets[0].clone();
        self.eat_keyword("in")?;
        // `range(...)` is the counted fast path; any other expression
        // iterates a sequence (list or string). A tuple target never uses the
        // range path (you can't unpack an int).
        if targets.len() == 1 && self.is_keyword("range") && *self.peek2() == Tok::LParen {
            self.advance(); // range
            self.advance(); // (
            let args = self.call_args()?;
            let header = (lo, self.prev_end());
            let int = |n: i64| Expr {
                kind: ExprKind::Int(n),
                line,
                span: (0, 0),
                full_span: (0, 0),
            };
            let (start, end, step) = match args.len() {
                1 => (int(0), args[0].clone(), int(1)),
                2 => (args[0].clone(), args[1].clone(), int(1)),
                3 => (args[0].clone(), args[1].clone(), args[2].clone()),
                n => {
                    return Err(self.err(format!("range() takes 1 to 3 arguments, got {n}")));
                }
            };
            self.expect_colon()?;
            self.expect(&Tok::Newline, "a new line")?;
            let body = self.block()?;
            return Ok(Stmt {
                kind: StmtKind::For {
                    var,
                    start,
                    end,
                    step,
                    body,
                    header,
                },
                line,
                span: (0, 0),
            });
        }
        let iterable = self.expr(0)?;
        self.expect_colon()?;
        self.expect(&Tok::Newline, "a new line")?;
        let mut body = self.block()?;
        // A tuple target desugars to a single hidden loop variable plus an
        // unpacking assignment at the top of the body: `for k, v in it:` ->
        // `for .u in it: (k, v) = .u; <body>`.
        if targets.len() > 1 {
            let tmp = self.fresh_tmp();
            let unpack = Stmt {
                kind: StmtKind::UnpackAssign {
                    targets: targets
                        .into_iter()
                        .map(|n| Expr {
                            kind: ExprKind::Name(n),
                            line,
                            span: (0, 0),
                            full_span: (0, 0),
                        })
                        .collect(),
                    value: Expr {
                        kind: ExprKind::Name(tmp.clone()),
                        line,
                        span: (0, 0),
                        full_span: (0, 0),
                    },
                },
                line,
                span: (0, 0),
            };
            body.insert(0, unpack);
            return Ok(Stmt {
                kind: StmtKind::ForEach {
                    var: tmp,
                    iterable,
                    body,
                },
                line,
                span: (0, 0),
            });
        }
        Ok(Stmt {
            kind: StmtKind::ForEach {
                var,
                iterable,
                body,
            },
            line,
            span: (0, 0),
        })
    }

    /// A single `for` loop variable name (rejecting keywords like `in`).
    fn for_target_name(&mut self) -> Result<String> {
        match self.peek().clone() {
            Tok::Name(n) if !matches!(n.as_str(), "in" | "True" | "False" | "None") => {
                self.advance();
                Ok(n)
            }
            other => Err(self.err(format!("expected a loop variable, found {other:?}"))),
        }
    }

    /// Store the parts of an augmented assignment's target in temporaries,
    /// returning the assignments, when reading a part a second time could do
    /// something again or give something else: it makes a call, or `rhs` makes
    /// one that could change what it reads (an attribute, an item, a variable
    /// some function declares `global`). All parts are stored or none, so they
    /// keep their order. Plain targets such as `xs[i] += 1` are left as they
    /// are, the shape the block view and the native fast paths look for.
    fn target_once<const N: usize>(&mut self, parts: [&mut Expr; N], rhs: &Expr) -> Vec<Stmt> {
        let rhs_calls = contains_call(rhs);
        if !parts
            .iter()
            .any(|p| contains_call(p) || (rhs_calls && self.a_call_could_change(p)))
        {
            return Vec::new();
        }
        let mut stored = Vec::new();
        for part in parts {
            if matches!(part.kind, ExprKind::Int(_) | ExprKind::Str(_)) {
                continue;
            }
            let tmp = self.fresh_tmp();
            let name = Expr {
                kind: ExprKind::Name(tmp.clone()),
                line: part.line,
                span: part.span,
                full_span: part.full_span,
            };
            let line = part.line;
            stored.push(Stmt {
                kind: StmtKind::Assign(tmp, std::mem::replace(part, name)),
                line,
                span: (0, 0),
            });
        }
        stored
    }

    /// Could a call made between two readings of `e` change its value? Not
    /// for a literal, nor for a variable no function declares `global`.
    fn a_call_could_change(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::NoneLit
            | ExprKind::Str(_) => false,
            ExprKind::Name(n) => self.declared_global(n),
            ExprKind::Unary(_, a) => self.a_call_could_change(a),
            ExprKind::Bin(_, a, b) => self.a_call_could_change(a) || self.a_call_could_change(b),
            _ => true,
        }
    }

    /// Is `name` listed in a `global` statement anywhere in the program?
    fn declared_global(&self, name: &str) -> bool {
        let mut in_global = false;
        self.toks.iter().any(|t| {
            match &t.tok {
                Tok::Newline => in_global = false,
                Tok::Name(n) if n == "global" => in_global = true,
                Tok::Name(n) => return in_global && n == name,
                _ => {}
            }
            false
        })
    }

    /// `last` as one statement's result, after the statements in `first`.
    fn after(&mut self, mut first: Vec<Stmt>, last: Stmt) -> Stmt {
        if first.is_empty() {
            return last;
        }
        let primary = first.remove(0);
        self.pending.extend(first);
        self.pending.push(last);
        primary
    }

    fn fresh_tmp(&mut self) -> String {
        let n = self.next_tmp;
        self.next_tmp += 1;
        format!(".u{n}")
    }

    /// Parse one expression, or a comma-separated list as a `Tuple` (a bare
    /// `a, b` / `1, 2,`). A single expression with no comma passes through
    /// unwrapped. Stops at tokens that can't start an expression (so a trailing
    /// comma before `=`, newline, `:`, or `)` is handled).
    fn expr_list(&mut self) -> Result<Expr> {
        let line = self.line();
        let lo = self.byte();
        let first = self.expr(0)?;
        if !matches!(self.peek(), Tok::Comma) {
            return Ok(first);
        }
        let mut items = vec![first];
        while matches!(self.peek(), Tok::Comma) {
            self.advance();
            if matches!(
                self.peek(),
                Tok::Newline | Tok::Eq | Tok::Colon | Tok::RParen | Tok::Eof
            ) {
                break; // trailing comma
            }
            items.push(self.expr(0)?);
        }
        Ok(Expr {
            kind: ExprKind::Tuple(items),
            line,
            span: (0, 0),
            full_span: (lo, self.prev_end()),
        })
    }

    /// Like [`expr_list`], but for the *left* side of a possible assignment: one
    /// element may be starred (`a, *rest = xs`). Returns the target expression
    /// plus the index of the starred element within a `Tuple`, if any. The star
    /// is consumed here (the inner target keeps its plain kind); the caller
    /// decides whether a star is legal in the context it ended up in.
    fn target_list(&mut self) -> Result<(Expr, Option<usize>)> {
        let line = self.line();
        let mut star = None;
        let first = if matches!(self.peek(), Tok::Star) {
            self.advance();
            star = Some(0);
            self.expr(0)?
        } else {
            self.expr(0)?
        };
        if !matches!(self.peek(), Tok::Comma) {
            return Ok((first, star));
        }
        let mut items = vec![first];
        while matches!(self.peek(), Tok::Comma) {
            self.advance();
            if matches!(
                self.peek(),
                Tok::Newline | Tok::Eq | Tok::Colon | Tok::RParen | Tok::Eof
            ) {
                break; // trailing comma
            }
            if matches!(self.peek(), Tok::Star) {
                self.advance();
                if star.is_some() {
                    return Err(CompileError::at(
                        self.line(),
                        "only one starred target (*x) is allowed in an unpacking assignment",
                    ));
                }
                star = Some(items.len());
            }
            items.push(self.expr(0)?);
        }
        Ok((
            Expr {
                kind: ExprKind::Tuple(items),
                line,
                span: (0, 0),
                full_span: (0, 0),
            },
            star,
        ))
    }

    /// Desugar a starred unpack `a, *mid, b = value` into a temp plus indexed /
    /// sliced assignments — reusing existing `Assign`/`SetIndex`/`Slice` nodes,
    /// so every backend (and the step debugger) gets it for free. The value is
    /// evaluated once into a fresh `.u` temp; leading targets read `t[i]`, the
    /// star reads the slice `t[lead:len-trail]`, trailing targets read the
    /// negative indices `t[-k]`. The first statement is returned; the rest ride
    /// the `pending` queue.
    fn build_starred_unpack(
        &mut self,
        targets: Vec<Expr>,
        star: usize,
        value: Expr,
        line: usize,
    ) -> Result<Stmt> {
        if !matches!(targets[star].kind, ExprKind::Name(_)) {
            return Err(CompileError::at(
                line,
                "the starred target (*x) must be a simple variable",
            ));
        }
        let n = targets.len();
        let n_trail = n - star - 1;
        let tmp = self.fresh_tmp();
        let mk = |k: ExprKind| Expr {
            kind: k,
            line,
            span: (0, 0),
            full_span: (0, 0),
        };
        let tmp_ref = |mk: &dyn Fn(ExprKind) -> Expr| mk(ExprKind::Name(tmp.clone()));
        let mut stmts = vec![Stmt {
            kind: StmtKind::Assign(tmp.clone(), value),
            line,
            span: (0, 0),
        }];
        for (i, target) in targets.into_iter().enumerate() {
            let elem = if i < star {
                mk(ExprKind::Index(
                    Box::new(tmp_ref(&mk)),
                    Box::new(mk(ExprKind::Int(i as i64))),
                ))
            } else if i == star {
                // t[lead:]  (no trailing) or t[lead:-trail]  (some trailing).
                let stop = (n_trail > 0).then(|| Box::new(mk(ExprKind::Int(-(n_trail as i64)))));
                mk(ExprKind::Slice {
                    obj: Box::new(tmp_ref(&mk)),
                    start: Some(Box::new(mk(ExprKind::Int(star as i64)))),
                    stop,
                    step: None,
                })
            } else {
                // trailing: count from the end so length is irrelevant.
                mk(ExprKind::Index(
                    Box::new(tmp_ref(&mk)),
                    Box::new(mk(ExprKind::Int(-((n - i) as i64)))),
                ))
            };
            stmts.push(Self::target_assign_stmt(target, elem, line)?);
        }
        let first = stmts.remove(0);
        self.pending.extend(stmts);
        Ok(first)
    }

    /// Build the assignment statement that binds `value` to a single unpack
    /// target (`Name` / `Index` / `Attr`).
    fn target_assign_stmt(target: Expr, value: Expr, line: usize) -> Result<Stmt> {
        Ok(match target.kind {
            ExprKind::Name(n) => Stmt {
                kind: StmtKind::Assign(n, value),
                line,
                span: (0, 0),
            },
            ExprKind::Index(o, idx) => Stmt {
                kind: StmtKind::SetIndex {
                    target: *o,
                    index: *idx,
                    value,
                },
                line,
                span: (0, 0),
            },
            ExprKind::Attr(o, a) => Stmt {
                kind: StmtKind::SetAttr {
                    obj: *o,
                    attr: a,
                    value,
                },
                line,
                span: (0, 0),
            },
            _ => {
                return Err(CompileError::at(
                    line,
                    "unpacking targets must be variables, indices, or attributes",
                ));
            }
        })
    }

    /// Pratt expression parser.
    fn expr(&mut self, min_bp: u8) -> Result<Expr> {
        let lo = self.byte();
        let mut lhs = self.prefix()?;
        lhs.full_span = (lo, self.prev_end());
        // Whether `lhs` is a binary node this loop built (so a `+` onto a `+`
        // may join it into a chain), rather than an operand from `prefix`.
        let mut built_here = false;
        while let Some((op, l_bp, r_bp)) = self.peek_infix() {
            if l_bp < min_bp {
                break;
            }
            let op_line = self.line();
            // Span of the operator token itself (single-char for the set ops
            // `& | - ^`), so the IDE can locate exactly which character to glyph.
            let op_byte = self.byte();
            self.advance();
            if op == BinOp::NotIn {
                self.advance(); // the `in` of `not in`
            }
            if op == BinOp::IsNot {
                self.advance(); // the `not` of `is not`
            }
            let op_end = self.prev_end();
            let rhs = self.expr(r_bp)?;
            if matches!(op, BinOp::Is | BinOp::IsNot)
                && !matches!(lhs.kind, ExprKind::NoneLit)
                && !matches!(rhs.kind, ExprKind::NoneLit)
            {
                return Err(CompileError::at_span(
                    op_line,
                    (op_byte, op_end),
                    "`is`/`is not` only compares to `None` here — use `==`/`!=` \
                     to compare values",
                ));
            }
            let op_span = (op_byte, op_byte + 1);
            if is_comparison(op) {
                lhs = self.comparison_chain(lhs, op, rhs, op_line, (op_byte, op_end))?;
                built_here = false;
            } else if op == BinOp::Add && built_here {
                // A third `+` (or later) onto a `+` this loop just built: keep
                // the operands flat (see `ExprKind::Chain`). A parenthesized
                // `(a + b)` on the left came from `prefix`, so it isn't ours.
                lhs = match lhs.kind {
                    ExprKind::Bin(BinOp::Add, a, b) => Expr {
                        kind: ExprKind::Chain(
                            BinOp::Add,
                            vec![*a, *b, rhs],
                            vec![(lhs.line, lhs.span), (op_line, op_span)],
                        ),
                        line: op_line,
                        span: op_span,
                        full_span: (0, 0),
                    },
                    ExprKind::Chain(BinOp::Add, mut parts, mut ops) => {
                        parts.push(rhs);
                        ops.push((op_line, op_span));
                        Expr {
                            kind: ExprKind::Chain(BinOp::Add, parts, ops),
                            line: op_line,
                            span: op_span,
                            full_span: (0, 0),
                        }
                    }
                    kind => Expr {
                        kind: ExprKind::Bin(op, Box::new(Expr { kind, ..lhs }), Box::new(rhs)),
                        line: op_line,
                        span: op_span,
                        full_span: (0, 0),
                    },
                };
            } else {
                lhs = Expr {
                    kind: ExprKind::Bin(op, Box::new(lhs), Box::new(rhs)),
                    line: op_line,
                    span: op_span,
                    full_span: (0, 0),
                };
                built_here = true;
            }
            lhs.full_span = (lo, self.prev_end());
        }
        // Conditional expression (ternary): `<then> if <cond> else <orelse>`.
        // Python's lowest precedence, so only at the test level (min_bp == 0),
        // and not where an `or_test` is required (comprehension for/if — see
        // `suppress_ternary`). Right-associative: the `else` branch is a full
        // test, so `a if p else b if q else c` nests to the right.
        if min_bp == 0 && !self.suppress_ternary && self.is_keyword("if") {
            let line = self.line();
            self.advance(); // `if`
            // The condition is an `or_test` (a nested ternary here needs
            // parens), so suppress while parsing it.
            let saved = self.suppress_ternary;
            self.suppress_ternary = true;
            let cond = self.expr(0)?;
            self.suppress_ternary = saved;
            self.eat_keyword("else")?;
            let orelse = self.expr(0)?; // full test (right-assoc)
            // Full extent: from the `then` operand's start to the `orelse` end.
            let span = (lhs.full_span.0, orelse.full_span.1);
            lhs = Expr {
                kind: ExprKind::IfExp {
                    cond: Box::new(cond),
                    then: Box::new(lhs),
                    orelse: Box::new(orelse),
                },
                line,
                span,
                full_span: span,
            };
        }
        Ok(lhs)
    }

    /// Python chains comparisons: `a < b < c` means `a < b and b < c` (each
    /// middle operand evaluated once — safe to duplicate here because the
    /// supported expressions have no side effects).
    fn comparison_chain(
        &mut self,
        lhs: Expr,
        op: BinOp,
        rhs: Expr,
        line: usize,
        op_span: Span,
    ) -> Result<Expr> {
        let mut chain = Expr {
            kind: ExprKind::Bin(op, Box::new(lhs), Box::new(rhs.clone())),
            line,
            span: op_span,
            full_span: (0, 0),
        };
        let mut prev = rhs;
        while let Some((next_op, _, r_bp)) = self.peek_infix() {
            if !is_comparison(next_op) {
                break;
            }
            let op_line = self.line();
            // The middle operand is cloned into both pairwise comparisons; a
            // function call there would run twice, so refuse it.
            if contains_call(&prev) {
                return Err(CompileError::at(
                    op_line,
                    "chained comparisons around a function call aren't supported — \
                     store the call's result in a variable first",
                ));
            }
            let next_byte = self.byte();
            self.advance();
            let next_span = (next_byte, self.prev_end());
            let next = self.expr(r_bp)?;
            let pair = Expr {
                kind: ExprKind::Bin(next_op, Box::new(prev), Box::new(next.clone())),
                line: op_line,
                span: next_span,
                full_span: (0, 0),
            };
            chain = Expr {
                kind: ExprKind::Bin(BinOp::And, Box::new(chain), Box::new(pair)),
                line: op_line,
                span: (0, 0),
                full_span: (0, 0),
            };
            prev = next;
        }
        Ok(chain)
    }

    /// Parse a unary/postfix expression, then stamp its full span if the inner
    /// parse left it unset (covers unary ops and subscript/attr/slice nodes;
    /// `Call` keeps its callee-name span for diagnostics).
    fn prefix(&mut self) -> Result<Expr> {
        let lo = self.byte();
        let mut e = self.prefix_inner()?;
        if e.span == (0, 0) {
            e.span = (lo, self.prev_end());
        }
        Ok(e)
    }

    fn prefix_inner(&mut self) -> Result<Expr> {
        let line = self.line();
        if matches!(self.peek(), Tok::Minus) {
            self.advance();
            let operand = self.expr(PREFIX_BP)?;
            return Ok(Expr {
                kind: ExprKind::Unary(UnOp::Neg, Box::new(operand)),
                line,
                span: (0, 0),
                full_span: (0, 0),
            });
        }
        if matches!(self.peek(), Tok::Tilde) {
            self.advance();
            // `~` binds like unary minus (tighter than `*`, looser than `**`).
            let operand = self.expr(PREFIX_BP)?;
            return Ok(Expr {
                kind: ExprKind::Unary(UnOp::Invert, Box::new(operand)),
                line,
                span: (0, 0),
                full_span: (0, 0),
            });
        }
        if self.is_keyword("not") {
            self.advance();
            // `not` binds looser than comparisons but tighter than and/or.
            let operand = self.expr(7)?;
            return Ok(Expr {
                kind: ExprKind::Unary(UnOp::Not, Box::new(operand)),
                line,
                span: (0, 0),
                full_span: (0, 0),
            });
        }
        let atom = self.primary()?;
        self.postfix(atom)
    }

    /// One item between `[` and `]`: an expression, or a slice `a:b:c` with
    /// any part left out.
    fn subscript_item(&mut self, line: usize) -> Result<SubscriptItem> {
        let first = if matches!(self.peek(), Tok::Colon) {
            None
        } else if matches!(self.peek(), Tok::RBracket | Tok::Comma) {
            return Err(CompileError::at(
                line,
                "empty subscript: write xs[i] or a slice xs[a:b]",
            ));
        } else {
            Some(Box::new(self.expr(0)?))
        };
        if !matches!(self.peek(), Tok::Colon) {
            return Ok(SubscriptItem::Value(*first.expect("checked above")));
        }
        self.advance(); // first ':'
        let ends = |t: &Tok| matches!(t, Tok::Colon | Tok::RBracket | Tok::Comma);
        let stop = if ends(self.peek()) {
            None
        } else {
            Some(Box::new(self.expr(0)?))
        };
        let step = if matches!(self.peek(), Tok::Colon) {
            self.advance(); // second ':'
            if matches!(self.peek(), Tok::RBracket | Tok::Comma) {
                None
            } else {
                Some(Box::new(self.expr(0)?))
            }
        } else {
            None
        };
        Ok(SubscriptItem::Slice(first, stop, step))
    }

    /// Postfix operators: `xs[i]` subscripts and `xs.method(args)` calls,
    /// chaining left to right (`grid[0][1]`, `xs.append(v)`).
    fn postfix(&mut self, mut e: Expr) -> Result<Expr> {
        loop {
            match self.peek() {
                Tok::LBracket => {
                    let line = self.line();
                    self.advance();
                    // Items separated by commas, each an expression or a
                    // slice (`a:b:c`, any part omitted). One item is a plain
                    // index or slice; several are one tuple index, as in
                    // CPython: `a[i, 1:3]` is `a[(i, slice(1, 3, None))]`.
                    let mut items = vec![self.subscript_item(line)?];
                    let mut tuple = false;
                    while matches!(self.peek(), Tok::Comma) {
                        self.advance();
                        tuple = true;
                        if matches!(self.peek(), Tok::RBracket) {
                            break; // `a[i,]`: a one-item tuple
                        }
                        items.push(self.subscript_item(line)?);
                    }
                    self.expect(&Tok::RBracket, "']'")?;
                    let mk = |kind| Expr {
                        kind,
                        line,
                        span: (0, 0),
                        full_span: (0, 0),
                    };
                    e = if !tuple {
                        match items.pop().expect("one item") {
                            SubscriptItem::Value(index) => {
                                mk(ExprKind::Index(Box::new(e), Box::new(index)))
                            }
                            SubscriptItem::Slice(start, stop, step) => mk(ExprKind::Slice {
                                obj: Box::new(e),
                                start,
                                stop,
                                step,
                            }),
                        }
                    } else {
                        let parts = items
                            .into_iter()
                            .map(|it| match it {
                                SubscriptItem::Value(v) => v,
                                SubscriptItem::Slice(start, stop, step) => {
                                    let part = |p: Option<Box<Expr>>| {
                                        p.map_or_else(|| mk(ExprKind::NoneLit), |b| *b)
                                    };
                                    mk(ExprKind::Call(
                                        crate::modules::SLICE_CLASS.to_string(),
                                        vec![part(start), part(stop), part(step)],
                                    ))
                                }
                            })
                            .collect();
                        mk(ExprKind::Index(
                            Box::new(e),
                            Box::new(mk(ExprKind::Tuple(parts))),
                        ))
                    };
                }
                Tok::Dot => {
                    let line = self.line();
                    self.advance();
                    let name = match self.peek().clone() {
                        Tok::Name(m) => {
                            self.advance();
                            m
                        }
                        other => {
                            return Err(
                                self.err(format!("expected a name after '.', found {other:?}"))
                            );
                        }
                    };
                    // `.name(...)` is a method call; bare `.name` is an
                    // attribute read.
                    if matches!(self.peek(), Tok::LParen) {
                        self.advance();
                        let args = self.call_args()?;
                        // `"literal".format(...)` canonicalizes to the same
                        // AST an equivalent f-string produces, when the
                        // template can be resolved at parse time — see
                        // `desugar_format_literal`.
                        if name == "format"
                            && let ExprKind::Str(template) = &e.kind
                            && let Some(desugared) = desugar_format_literal(template, &args, line)
                        {
                            e = desugared;
                        } else {
                            e = Expr {
                                kind: ExprKind::MethodCall(Box::new(e), name, args),
                                line,
                                span: (0, 0),
                                full_span: (0, 0),
                            };
                        }
                    } else {
                        e = Expr {
                            kind: ExprKind::Attr(Box::new(e), name),
                            line,
                            span: (0, 0),
                            full_span: (0, 0),
                        };
                    }
                }
                _ => return Ok(e),
            }
        }
    }

    /// At `@`: is this `@name(lambda ...` or `@module.name(lambda ...`?
    fn decorator_with_lambda(&self) -> bool {
        let tok = |i: usize| self.toks.get(self.pos + i).map(|t| &t.tok);
        let mut i = 1;
        if !matches!(tok(i), Some(Tok::Name(_))) {
            return false;
        }
        i += 1;
        while matches!(tok(i), Some(Tok::Dot)) && matches!(tok(i + 1), Some(Tok::Name(_))) {
            i += 2;
        }
        matches!(tok(i), Some(Tok::LParen))
            && matches!(tok(i + 1), Some(Tok::Name(n)) if n == "lambda")
    }

    /// `@name(lambda params: expr)` on its own line above a `def` (or above
    /// another such decorator): the lambda becomes a `def` named
    /// `DECORATOR_MARK + name`, returned now, with the decorated `def`
    /// queued after it.
    fn decorator(&mut self, line: usize) -> Result<Stmt> {
        self.advance(); // @
        let Tok::Name(first) = self.peek().clone() else {
            unreachable!("checked by decorator_with_lambda")
        };
        self.advance();
        let mut name = first;
        while matches!(self.peek(), Tok::Dot) {
            self.advance();
            let Tok::Name(part) = self.peek().clone() else {
                unreachable!("checked by decorator_with_lambda")
            };
            self.advance();
            name = format!("{name}.{part}");
        }
        self.expect(&Tok::LParen, "'('")?;
        let (params, defaults, body) = self.lambda_parts(line)?;
        self.expect(
            &Tok::RParen,
            "')' after the lambda: a decorator here takes one lambda, like @ensures(lambda n, result: result >= 0)",
        )?;
        self.expect(&Tok::Newline, "a new line after the decorator")?;
        if !(self.is_keyword("def") || matches!(self.peek(), Tok::At)) {
            return Err(CompileError::at(
                line,
                format!("`@{name}` goes on the line just above a `def`"),
            ));
        }
        let next = self.statement()?;
        self.pending.insert(0, next);
        Ok(Self::lambda_as_def(
            format!("{DECORATOR_MARK}{name}"),
            params,
            defaults,
            body,
            line,
        ))
    }

    /// `name = lambda [params]: expr` — parse from the `lambda` keyword and
    /// build the equivalent `def` (untyped params, optional defaults, a
    /// single-expression `return` body).
    fn lambda_def(&mut self, name: String, line: usize) -> Result<Stmt> {
        let (params, defaults, body_expr) = self.lambda_parts(line)?;
        self.expect(&Tok::Newline, "a new line")?;
        Ok(Self::lambda_as_def(name, params, defaults, body_expr, line))
    }

    /// `lambda [params]: expr`, from the `lambda` keyword through the
    /// expression.
    fn lambda_parts(&mut self, line: usize) -> Result<(Vec<String>, Vec<Expr>, Expr)> {
        self.advance(); // the `lambda` keyword
        let mut params = Vec::new();
        let mut defaults = Vec::new();
        if !matches!(self.peek(), Tok::Colon) {
            loop {
                let Tok::Name(p) = self.peek().clone() else {
                    return Err(CompileError::at(line, "expected a lambda parameter name"));
                };
                self.advance();
                params.push(p);
                if matches!(self.peek(), Tok::Eq) {
                    self.advance();
                    defaults.push(self.expr(0)?);
                } else if !defaults.is_empty() {
                    return Err(CompileError::at(
                        line,
                        "a parameter without a default can't follow one with a default",
                    ));
                }
                if matches!(self.peek(), Tok::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        self.expect(&Tok::Colon, "':' after the lambda parameters")?;
        let body_expr = self.expr(0)?;
        Ok((params, defaults, body_expr))
    }

    fn lambda_as_def(
        name: String,
        params: Vec<String>,
        defaults: Vec<Expr>,
        body_expr: Expr,
        line: usize,
    ) -> Stmt {
        let n = params.len();
        Stmt {
            kind: StmtKind::Def {
                name,
                params,
                param_types: vec![None; n],
                defaults,
                return_type: None,
                body: vec![Stmt {
                    kind: StmtKind::Return(Some(body_expr)),
                    line,
                    span: (0, 0),
                }],
            },
            line,
            span: (0, 0),
        }
    }

    /// Parse an atom, then stamp its full source span — but only if the inner
    /// parse didn't already set a *purposeful* span (e.g. a `Call` records its
    /// callee-name range for the "did you mean" squiggle). `(0, 0)` means unset.
    fn primary(&mut self) -> Result<Expr> {
        let lo = self.byte();
        let mut e = self.primary_inner()?;
        if e.span == (0, 0) {
            e.span = (lo, self.prev_end());
        }
        Ok(e)
    }

    fn primary_inner(&mut self) -> Result<Expr> {
        let line = self.line();
        let start = self.byte();
        let expr = |kind| Expr {
            kind,
            line,
            span: (0, 0),
            full_span: (0, 0),
        };
        match self.peek().clone() {
            Tok::Int(n) => {
                self.advance();
                Ok(expr(ExprKind::Int(n)))
            }
            Tok::Float(f) => {
                self.advance();
                Ok(expr(ExprKind::Float(f)))
            }
            Tok::Str(s) => {
                self.advance();
                Ok(expr(ExprKind::Str(s)))
            }
            Tok::FStr(parts) => {
                self.advance();
                // Desugar to a str(...) concatenation chain: each literal
                // part is a Str, each {expr} part re-parses as a real
                // expression wrapped in str().
                let mut acc: Option<Expr> = None;
                for (is_expr, text, spec) in parts {
                    let piece = if is_expr {
                        let inner = parse_fragment(&text, line)?;
                        if spec.is_empty() {
                            expr(ExprKind::Call("str".into(), vec![inner]))
                        } else {
                            // `{x:spec}` -> format(x, "spec")
                            expr(ExprKind::Call(
                                "format".into(),
                                vec![
                                    inner,
                                    Expr {
                                        kind: ExprKind::Str(spec),
                                        line,
                                        span: (0, 0),
                                        full_span: (0, 0),
                                    },
                                ],
                            ))
                        }
                    } else {
                        expr(ExprKind::Str(text))
                    };
                    acc = Some(match acc {
                        None => piece,
                        Some(prev) => {
                            expr(ExprKind::Bin(BinOp::Add, Box::new(prev), Box::new(piece)))
                        }
                    });
                }
                Ok(acc.unwrap_or_else(|| expr(ExprKind::Str(String::new()))))
            }
            Tok::LParen => {
                self.advance();
                // `()` is the empty tuple.
                if matches!(self.peek(), Tok::RParen) {
                    self.advance();
                    return Ok(expr(ExprKind::Tuple(Vec::new())));
                }
                let first = self.expr(0)?;
                // `(x for x in xs)` is a (parenthesized) generator expression,
                // treated as an eager list here.
                if self.is_keyword("for") {
                    let clauses = self.comp_clauses()?;
                    self.expect(&Tok::RParen, "')'")?;
                    return Ok(expr(ExprKind::ListComp {
                        element: Box::new(first),
                        clauses,
                    }));
                }
                // A comma makes it a tuple; otherwise it's a grouping paren.
                if matches!(self.peek(), Tok::Comma) {
                    let mut items = vec![first];
                    while matches!(self.peek(), Tok::Comma) {
                        self.advance();
                        if matches!(self.peek(), Tok::RParen) {
                            break; // trailing comma (incl. the `(x,)` singleton)
                        }
                        items.push(self.expr(0)?);
                    }
                    self.expect(&Tok::RParen, "')'")?;
                    return Ok(expr(ExprKind::Tuple(items)));
                }
                self.expect(&Tok::RParen, "')'")?;
                Ok(first)
            }
            Tok::LBracket => {
                self.advance();
                if matches!(self.peek(), Tok::RBracket) {
                    self.advance();
                    return Ok(expr(ExprKind::List(Vec::new())));
                }
                let first = self.expr(0)?;
                // `[elem for ...]` is a comprehension; otherwise a list literal.
                if self.is_keyword("for") {
                    let clauses = self.comp_clauses()?;
                    self.expect(&Tok::RBracket, "']'")?;
                    return Ok(expr(ExprKind::ListComp {
                        element: Box::new(first),
                        clauses,
                    }));
                }
                let mut elements = vec![first];
                while matches!(self.peek(), Tok::Comma) {
                    self.advance();
                    if matches!(self.peek(), Tok::RBracket) {
                        break; // trailing comma
                    }
                    elements.push(self.expr(0)?);
                }
                self.expect(&Tok::RBracket, "']'")?;
                Ok(expr(ExprKind::List(elements)))
            }
            Tok::LBrace => {
                self.advance();
                // `{}` is an empty dict (an empty set is `set()`).
                if matches!(self.peek(), Tok::RBrace) {
                    self.advance();
                    return Ok(expr(ExprKind::Dict(Vec::new())));
                }
                let first = self.expr(0)?;
                // A `:` after the first element means a dict; otherwise a set.
                if matches!(self.peek(), Tok::Colon) {
                    self.advance();
                    let value = self.expr(0)?;
                    if self.is_keyword("for") {
                        let clauses = self.comp_clauses()?;
                        self.expect(&Tok::RBrace, "'}'")?;
                        return Ok(expr(ExprKind::DictComp {
                            key: Box::new(first),
                            value: Box::new(value),
                            clauses,
                        }));
                    }
                    let mut entries = vec![(first, value)];
                    while matches!(self.peek(), Tok::Comma) {
                        self.advance();
                        if matches!(self.peek(), Tok::RBrace) {
                            break; // trailing comma
                        }
                        let k = self.expr(0)?;
                        self.expect(&Tok::Colon, "':' between a dict key and its value")?;
                        let v = self.expr(0)?;
                        entries.push((k, v));
                    }
                    self.expect(&Tok::RBrace, "'}'")?;
                    return Ok(expr(ExprKind::Dict(entries)));
                }
                // Set comprehension `{elem for …}` — a first-class node so the
                // `{…}` spelling survives a blocks round-trip (it lowers the
                // same way `set(<listcomp>)` would). A set LITERAL `{1, 2}`
                // still desugars to `set([…])` below (reusing the set() path).
                if self.is_keyword("for") {
                    let clauses = self.comp_clauses()?;
                    self.expect(&Tok::RBrace, "'}'")?;
                    return Ok(expr(ExprKind::SetComp {
                        element: Box::new(first),
                        clauses,
                    }));
                }
                let set_of = |arg: Expr| Expr {
                    kind: ExprKind::Call("set".into(), vec![arg]),
                    line,
                    span: (0, 0),
                    full_span: (0, 0),
                };
                let mut elements = vec![first];
                while matches!(self.peek(), Tok::Comma) {
                    self.advance();
                    if matches!(self.peek(), Tok::RBrace) {
                        break; // trailing comma
                    }
                    elements.push(self.expr(0)?);
                }
                self.expect(&Tok::RBrace, "'}'")?;
                Ok(set_of(Expr {
                    kind: ExprKind::List(elements),
                    line,
                    span: (0, 0),
                    full_span: (0, 0),
                }))
            }
            Tok::Name(name) => {
                self.advance();
                match name.as_str() {
                    "True" => Ok(expr(ExprKind::Bool(true))),
                    "False" => Ok(expr(ExprKind::Bool(false))),
                    "None" => Ok(expr(ExprKind::NoneLit)),
                    // Functions aren't first-class in the subset, so a lambda
                    // anywhere except `name = lambda ...` (handled in the
                    // assignment statement) gets a friendly, specific error.
                    "lambda" => Err(CompileError::at(
                        line,
                        "a lambda only works as `name = lambda ...` here — for anything \
                         bigger, use `def`",
                    )),
                    _ if matches!(self.peek(), Tok::LParen) => {
                        // Span covers the callee name, so a "did you mean…?" typo
                        // squiggles exactly the misspelled name.
                        let name_span = (start, start + name.len());
                        self.advance();
                        let args = self.call_args()?;
                        // `reversed(seq)` desugars to the reverse slice `seq[::-1]`
                        // — one lowering already shared by every backend. It
                        // materializes a reversed copy rather than a lazy
                        // iterator (kinder to `print`, and identical when
                        // iterated); ranges aren't sliceable, so wrap a list.
                        if name == "reversed"
                            && args.len() == 1
                            && !matches!(args[0].kind, ExprKind::Kwarg(..))
                        {
                            let arg = args.into_iter().next().unwrap();
                            return Ok(Expr {
                                kind: ExprKind::Slice {
                                    obj: Box::new(arg),
                                    start: None,
                                    stop: None,
                                    step: Some(Box::new(Expr {
                                        kind: ExprKind::Int(-1),
                                        line,
                                        span: (0, 0),
                                        full_span: (0, 0),
                                    })),
                                },
                                line,
                                span: name_span,
                                full_span: (0, 0),
                            });
                        }
                        Ok(Expr {
                            kind: ExprKind::Call(name, args),
                            line,
                            span: name_span,
                            full_span: (0, 0),
                        })
                    }
                    _ => Ok(expr(ExprKind::Name(name))),
                }
            }
            other => Err(CompileError::at(
                line,
                format!("expected a value, found {}", describe(&other)),
            )),
        }
    }

    fn call_args(&mut self) -> Result<Vec<Expr>> {
        let mut args = Vec::new();
        if matches!(self.peek(), Tok::RParen) {
            self.advance();
            return Ok(args);
        }
        let mut seen_kwarg = false;
        loop {
            let line = self.line();
            // `name=value` is a keyword argument (but `name==value` is not).
            if let (Tok::Name(k), Tok::Eq) = (self.peek().clone(), self.peek2().clone()) {
                self.advance(); // name
                self.advance(); // =
                let value = self.expr(0)?;
                args.push(Expr {
                    kind: ExprKind::Kwarg(k, Box::new(value)),
                    line,
                    span: (0, 0),
                    full_span: (0, 0),
                });
                seen_kwarg = true;
                match self.peek() {
                    Tok::Comma => {
                        self.advance();
                        if matches!(self.peek(), Tok::RParen) {
                            break;
                        }
                        continue;
                    }
                    Tok::RParen => break,
                    other => {
                        return Err(
                            self.err(format!("expected ',' or ')' in call, found {other:?}"))
                        );
                    }
                }
            }
            if seen_kwarg {
                return Err(self.err("positional argument can't follow a keyword argument"));
            }
            let e = self.expr(0)?;
            // A bare generator expression as the sole argument, e.g.
            // `sum(x * x for x in xs)`, is treated as an (eager) list.
            if args.is_empty() && self.is_keyword("for") {
                let clauses = self.comp_clauses()?;
                self.expect(&Tok::RParen, "')'")?;
                return Ok(vec![Expr {
                    kind: ExprKind::ListComp {
                        element: Box::new(e),
                        clauses,
                    },
                    line,
                    span: (0, 0),
                    full_span: (0, 0),
                }]);
            }
            args.push(e);
            match self.peek() {
                Tok::Comma => {
                    self.advance();
                    if matches!(self.peek(), Tok::RParen) {
                        break;
                    }
                }
                Tok::RParen => break,
                other => {
                    return Err(self.err(format!("expected ',' or ')' in call, found {other:?}")));
                }
            }
        }
        self.expect(&Tok::RParen, "')'")?;
        Ok(args)
    }

    /// The `for x in iter` / `if cond` clauses of a comprehension. The cursor
    /// is on the first `for`; parsing stops at the closing bracket/brace.
    fn comp_clauses(&mut self) -> Result<Vec<CompClause>> {
        let mut clauses = Vec::new();
        loop {
            if self.is_keyword("for") {
                self.advance();
                let mut vars = vec![self.for_target_name()?];
                while matches!(self.peek(), Tok::Comma) {
                    self.advance();
                    vars.push(self.for_target_name()?);
                }
                self.eat_keyword("in")?;
                // `for … in <or_test>` / `if <or_test>` — a trailing
                // `if…else` here is not a ternary (Python's grammar), so
                // suppress it so the comprehension clause loop can see the
                // next `for`/`if`.
                let saved = self.suppress_ternary;
                self.suppress_ternary = true;
                let iter = self.expr(0)?;
                self.suppress_ternary = saved;
                clauses.push(CompClause::For { vars, iter });
            } else if self.is_keyword("if") {
                self.advance();
                let saved = self.suppress_ternary;
                self.suppress_ternary = true;
                let filter = self.expr(0)?;
                self.suppress_ternary = saved;
                clauses.push(CompClause::If(filter));
            } else {
                break;
            }
        }
        Ok(clauses)
    }

    /// Infix operator at the cursor, as `(op, left_bp, right_bp)`. Handles the
    /// `and` / `or` keyword operators alongside symbolic ones.
    fn peek_infix(&self) -> Option<(BinOp, u8, u8)> {
        let (op, bp) = match self.peek() {
            Tok::Name(n) if n == "or" => (BinOp::Or, 3),
            Tok::Name(n) if n == "and" => (BinOp::And, 4),
            Tok::Name(n) if n == "in" => (BinOp::In, 7),
            // `not` in infix position can only start `not in` (two tokens;
            // expr() eats the second).
            Tok::Name(n) if n == "not" && matches!(self.peek2(), Tok::Name(m) if m == "in") => {
                (BinOp::NotIn, 7)
            }
            // `is not` (two tokens; expr() eats the second), checked before
            // bare `is` so it isn't swallowed by that arm first.
            Tok::Name(n) if n == "is" && matches!(self.peek2(), Tok::Name(m) if m == "not") => {
                (BinOp::IsNot, 7)
            }
            Tok::Name(n) if n == "is" => (BinOp::Is, 7),
            Tok::Lt => (BinOp::Lt, 7),
            Tok::Le => (BinOp::Le, 7),
            Tok::Gt => (BinOp::Gt, 7),
            Tok::Ge => (BinOp::Ge, 7),
            Tok::EqEq => (BinOp::Eq, 7),
            Tok::BangEq => (BinOp::Ne, 7),
            // Set operators sit between comparisons and `+`/`-` (Python's
            // order: `|` looser than `^` looser than `&`).
            Tok::Pipe => (BinOp::BitOr, 8),
            Tok::Caret => (BinOp::BitXor, 9),
            Tok::Amp => (BinOp::BitAnd, 10),
            // Shifts bind tighter than `&` but looser than `+`/`-` (Python's
            // order): `1 & 2 << 3` is `1 & (2 << 3)`, `1 + 2 << 3` is
            // `(1 + 2) << 3`.
            Tok::LtLt => (BinOp::Shl, 11),
            Tok::GtGt => (BinOp::Shr, 11),
            Tok::Plus => (BinOp::Add, 12),
            Tok::Minus => (BinOp::Sub, 12),
            Tok::Star => (BinOp::Mul, 20),
            Tok::At => (BinOp::MatMul, 20),
            Tok::Slash => (BinOp::Div, 20),
            Tok::SlashSlash => (BinOp::FloorDiv, 20),
            Tok::Percent => (BinOp::Mod, 20),
            // `**` is right-associative and binds tighter than unary minus, so
            // `2 ** 3 ** 2` is `2 ** (3 ** 2)` and `-2 ** 2` is `-(2 ** 2)`.
            Tok::DoubleStar => return Some((BinOp::Pow, 30, 29)),
            _ => return None,
        };
        Some((op, bp, bp + 1)) // left-associative
    }
}

/// Unary prefix binding power — tighter than `*`/`/`/`%` but looser than `**`
/// (so `-2 ** 2` is `-(2 ** 2)`, matching Python).
const PREFIX_BP: u8 = 25;

fn is_comparison(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne
    )
}

/// `"template".format(args...)` and an equivalent f-string compile to the
/// same thing — this rewrites the literal-template, safely-resolvable case
/// into the exact `str(...) + ...` chain the `Tok::FStr` arm above builds,
/// so the AST only ever has one shape to carry through codegen/llvm/debug,
/// the same move already made for `lambda` vs `def`. Returns `None` —
/// leaving the original `.format()` method call in place, which still
/// works via its own codegen path — for anything this can't safely resolve
/// at parse time: a `!conversion` flag, a field with `.`/`[` in it
/// (attribute/index access into an argument), mixed auto/explicit
/// numbering (Python itself rejects that combination), or a field that
/// doesn't resolve to one of the call's arguments.
fn desugar_format_literal(template: &str, args: &[Expr], line: usize) -> Option<Expr> {
    let positional: Vec<Expr> = args
        .iter()
        .filter(|a| !matches!(a.kind, ExprKind::Kwarg(_, _)))
        .cloned()
        .collect();

    let piece = |kind| Expr {
        kind,
        line,
        span: (0, 0),
        full_span: (0, 0),
    };

    let mut pieces: Vec<Expr> = Vec::new();
    let mut text = String::new();
    let mut auto_index = 0usize;
    let mut used_auto = false;
    let mut used_explicit = false;

    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                text.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                text.push('}');
            }
            '}' => return None, // stray unmatched '}'
            '{' => {
                if !text.is_empty() {
                    pieces.push(piece(ExprKind::Str(std::mem::take(&mut text))));
                }
                let mut field = String::new();
                let mut spec = String::new();
                let mut in_spec = false;
                let mut closed = false;
                for fc in chars.by_ref() {
                    if fc == '}' {
                        closed = true;
                        break;
                    } else if fc == '!' && !in_spec {
                        return None; // conversion flag, not handled here
                    } else if fc == ':' && !in_spec {
                        in_spec = true;
                    } else if in_spec {
                        spec.push(fc);
                    } else {
                        field.push(fc);
                    }
                }
                if !closed || field.contains('.') || field.contains('[') {
                    return None;
                }
                let arg = if field.is_empty() {
                    if used_explicit {
                        return None;
                    }
                    used_auto = true;
                    let a = positional.get(auto_index).cloned()?;
                    auto_index += 1;
                    a
                } else if let Ok(idx) = field.parse::<usize>() {
                    if used_auto {
                        return None;
                    }
                    used_explicit = true;
                    positional.get(idx).cloned()?
                } else {
                    args.iter().find_map(|a| match &a.kind {
                        ExprKind::Kwarg(k, v) if k == &field => Some((**v).clone()),
                        _ => None,
                    })?
                };
                pieces.push(if spec.is_empty() {
                    piece(ExprKind::Call("str".into(), vec![arg]))
                } else {
                    piece(ExprKind::Call(
                        "format".into(),
                        vec![arg, piece(ExprKind::Str(spec))],
                    ))
                });
            }
            other => text.push(other),
        }
    }
    if !text.is_empty() {
        pieces.push(piece(ExprKind::Str(text)));
    }

    let mut acc: Option<Expr> = None;
    for p in pieces {
        acc = Some(match acc {
            None => p,
            Some(prev) => piece(ExprKind::Bin(BinOp::Add, Box::new(prev), Box::new(p))),
        });
    }
    Some(acc.unwrap_or_else(|| piece(ExprKind::Str(String::new()))))
}

/// Parse one f-string `{...}` fragment as an expression. Errors are
/// reported at the f-string's line.
fn parse_fragment(src: &str, line: usize) -> Result<Expr> {
    let tokens = crate::lexer::lex(src).map_err(|e| CompileError::at(line, e.message))?;
    let mut p = Parser {
        toks: &tokens,
        pos: 0,
        next_tmp: 0,
        recovering: false,
        errors: Vec::new(),
        suppress_ternary: false,
        pending: Vec::new(),
        in_class: false,
        in_handler: false,
        error_names: Vec::new(),
    };
    let mut e = p.expr(0).map_err(|e| CompileError::at(line, e.message))?;
    if !matches!(p.peek(), Tok::Newline | Tok::Eof) {
        return Err(CompileError::at(
            line,
            "couldn't parse the expression inside the f-string braces",
        ));
    }
    // The fragment lexed as its own line 1 — re-line every node onto the
    // f-string's line so codegen errors point at the right place.
    set_lines(&mut e, line);
    Ok(e)
}

fn set_lines(e: &mut Expr, line: usize) {
    e.line = line;
    match &mut e.kind {
        ExprKind::Unary(_, inner) => set_lines(inner, line),
        ExprKind::Bin(_, a, b) | ExprKind::Index(a, b) => {
            set_lines(a, line);
            set_lines(b, line);
        }
        ExprKind::Chain(_, parts, ops) => {
            for p in parts {
                set_lines(p, line);
            }
            for at in ops {
                at.0 = line;
            }
        }
        ExprKind::Call(_, args) => {
            for a in args {
                set_lines(a, line);
            }
        }
        ExprKind::Kwarg(_, v) => set_lines(v, line),
        ExprKind::MethodCall(recv, _, args) => {
            set_lines(recv, line);
            for a in args {
                set_lines(a, line);
            }
        }
        ExprKind::List(elems) | ExprKind::Tuple(elems) => {
            for el in elems {
                set_lines(el, line);
            }
        }
        ExprKind::Dict(entries) => {
            for (k, v) in entries {
                set_lines(k, line);
                set_lines(v, line);
            }
        }
        _ => {}
    }
}

/// Whether the expression contains a function call (side effects possible).
/// Does control never get past `s`? It jumps away, or loops forever.
pub(crate) fn never_finishes(s: &Stmt) -> bool {
    match &s.kind {
        StmtKind::Return(_) | StmtKind::Break | StmtKind::Continue => true,
        StmtKind::If {
            body,
            elifs,
            else_body: Some(else_body),
            ..
        } => {
            let ends = |b: &[Stmt]| b.iter().any(never_finishes);
            ends(body) && elifs.iter().all(|(_, b)| ends(b)) && ends(else_body)
        }
        // The clauses guard the body, so each way past it must end.
        StmtKind::Try {
            body,
            handlers,
            else_body,
        } => {
            let ends = |b: &[Stmt]| b.iter().any(never_finishes);
            (ends(body) || ends(else_body)) && handlers.iter().all(|h| ends(&h.body))
        }
        StmtKind::TryFinally { body, finally } => body.iter().chain(finally).any(never_finishes),
        _ => crate::check::diverges(s),
    }
}

fn contains_call(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Call(..) | ExprKind::MethodCall(..) => true,
        ExprKind::Unary(_, inner) => contains_call(inner),
        ExprKind::Bin(_, a, b) | ExprKind::Index(a, b) => contains_call(a) || contains_call(b),
        ExprKind::Chain(_, parts, _) => parts.iter().any(contains_call),
        ExprKind::List(elems) | ExprKind::Tuple(elems) => elems.iter().any(contains_call),
        ExprKind::Dict(entries) => entries
            .iter()
            .any(|(k, v)| contains_call(k) || contains_call(v)),
        ExprKind::Attr(inner, _) => contains_call(inner),
        ExprKind::Kwarg(_, v) => contains_call(v),
        ExprKind::Slice {
            obj,
            start,
            stop,
            step,
        } => {
            contains_call(obj)
                || [start, stop, step]
                    .into_iter()
                    .flatten()
                    .any(|b| contains_call(b))
        }
        // Comprehensions evaluate a loop; treat as potentially side-effecting.
        ExprKind::ListComp { .. } | ExprKind::DictComp { .. } | ExprKind::SetComp { .. } => true,
        ExprKind::IfExp { cond, then, orelse } => {
            contains_call(cond) || contains_call(then) || contains_call(orelse)
        }
        _ => false,
    }
}

/// Statement-starting keywords we offer "did you mean" suggestions for.
const STMT_KEYWORDS: &[&str] = &[
    "if", "elif", "else", "for", "while", "def", "class", "return", "import", "from", "pass",
    "break", "continue", "del", "global", "raise", "try", "except", "finally", "assert",
];

/// What `except:` and `except Exception:` are told.
const CATCH_ALL: &str = "Which error do you expect here? Name it, like `except ValueError:`. \
                         Catching everything would also hide mistakes you didn't expect.";

/// Closest candidate within an edit-distance threshold that scales with word
/// length (short words must match almost exactly, to avoid wild guesses).
/// Exact matches are excluded — those aren't typos.
pub(crate) fn did_you_mean<'a>(word: &str, candidates: &[&'a str]) -> Option<&'a str> {
    // An exact match is a real word, not a typo — even if a *different*
    // candidate is one edit away (`del` is valid though `def` is adjacent).
    if candidates.contains(&word) {
        return None;
    }
    let threshold = if word.chars().count() <= 4 { 1 } else { 2 };
    candidates
        .iter()
        .map(|c| (*c, edit_distance(word, c)))
        .filter(|(_, d)| *d >= 1 && *d <= threshold)
        .min_by_key(|(_, d)| *d)
        .map(|(c, _)| c)
}

/// Optimal string alignment distance — Levenshtein plus *adjacent
/// transpositions* counted as one edit, so the most common typos (`fro`->`for`,
/// `improt`->`import`) score distance 1 instead of 2.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (n, m) = (a.len(), b.len());
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            // Adjacent transposition (e.g. ...ab... vs ...ba...).
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
        }
    }
    d[n][m]
}

/// A short, student-friendly name for a token, for error messages (so a kid
/// sees "the end of the line" instead of `Newline`, or "`for`" instead of
/// `Name("for")`).
fn describe(tok: &Tok) -> String {
    match tok {
        Tok::Int(n) => format!("the number {n}"),
        Tok::Float(f) => format!("the number {f}"),
        Tok::Str(_) => "a piece of text (a string)".to_string(),
        Tok::FStr(_) => "an f-string".to_string(),
        Tok::Name(n) => format!("`{n}`"),
        Tok::Plus => "`+`".to_string(),
        Tok::Minus => "`-`".to_string(),
        Tok::Star => "`*`".to_string(),
        Tok::At => "`@`".to_string(),
        Tok::DoubleStar => "`**`".to_string(),
        Tok::Slash => "`/`".to_string(),
        Tok::SlashSlash => "`//`".to_string(),
        Tok::Percent => "`%`".to_string(),
        Tok::Pipe => "`|`".to_string(),
        Tok::Amp => "`&`".to_string(),
        Tok::Caret => "`^`".to_string(),
        Tok::LtLt => "`<<`".to_string(),
        Tok::GtGt => "`>>`".to_string(),
        Tok::Tilde => "`~`".to_string(),
        Tok::Lt => "`<`".to_string(),
        Tok::Le => "`<=`".to_string(),
        Tok::Gt => "`>`".to_string(),
        Tok::Ge => "`>=`".to_string(),
        Tok::EqEq => "`==`".to_string(),
        Tok::BangEq => "`!=`".to_string(),
        Tok::Eq => "`=`".to_string(),
        Tok::AugAssign(_) => "an augmented assignment (like `+=`)".to_string(),
        Tok::Colon => "`:`".to_string(),
        Tok::Arrow => "`->`".to_string(),
        Tok::LParen => "`(`".to_string(),
        Tok::RParen => "`)`".to_string(),
        Tok::LBracket => "`[`".to_string(),
        Tok::RBracket => "`]`".to_string(),
        Tok::LBrace => "`{`".to_string(),
        Tok::RBrace => "`}`".to_string(),
        Tok::Dot => "`.`".to_string(),
        Tok::Comma => "`,`".to_string(),
        Tok::Newline => "the end of the line".to_string(),
        Tok::Indent => "an indented block".to_string(),
        Tok::Dedent => "less indentation (the end of a block)".to_string(),
        Tok::Eof => "the end of your program".to_string(),
    }
}

/// A method's default value, checked and folded: `-2` becomes the literal
/// `-2`. Only plain values are allowed. A method is reached through
/// dispatch, where the default is filled in without the caller's scope, so
/// a name or a call has nothing to be evaluated in; and a list or dict
/// default is the classic Python trap (made once, shared by every call).
fn method_default(e: Expr, param: &str) -> Result<Expr> {
    let line = e.line;
    let folded = match &e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::NoneLit => return Ok(e),
        ExprKind::Unary(UnOp::Neg, inner) => match inner.kind {
            ExprKind::Int(n) => Some(ExprKind::Int(-n)),
            ExprKind::Float(f) => Some(ExprKind::Float(-f)),
            _ => None,
        },
        _ => None,
    };
    if let Some(kind) = folded {
        return Ok(Expr { kind, ..e });
    }
    let msg = match &e.kind {
        ExprKind::List(_) | ExprKind::ListComp { .. } => format!(
            "`{param}` can't default to a list: Python makes that list once and every \
             call shares it. Write `{param}=None`, then inside the method: \
             `if {param} is None: {param} = []`"
        ),
        ExprKind::Dict(_) => format!(
            "`{param}` can't default to a dict: Python makes that dict once and every \
             call shares it. Write `{param}=None`, then inside the method: \
             `if {param} is None: {param} = {{}}`"
        ),
        _ => format!(
            "`{param}`'s default must be a plain value: a number, a string, True, \
             False or None"
        ),
    };
    Err(CompileError::at(line, msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;

    fn parse_src(src: &str) -> Result<Vec<Stmt>> {
        parse(&lex(src).unwrap())
    }

    fn pe(src: &str) -> Expr {
        parse_expression(&lex(src).unwrap()).unwrap()
    }

    /// Three or more `+` operands parse flat (one `Chain`); two stay a
    /// `Bin`; a parenthesized `(a + b)` keeps its own node; another
    /// operator ends the chain.
    #[test]
    fn plus_chains_parse_flat() {
        let parts = |e: Expr| match e.kind {
            ExprKind::Chain(BinOp::Add, parts, ops) => {
                assert_eq!(ops.len(), parts.len() - 1);
                parts.len()
            }
            other => panic!("not a chain: {other:?}"),
        };
        assert_eq!(parts(pe("a + b + c")), 3);
        assert_eq!(parts(pe("a + b * c + d + e")), 4, "`*` binds tighter");
        assert!(matches!(pe("a + b").kind, ExprKind::Bin(BinOp::Add, ..)));
        // `(a + b) + c`: the left operand is the parenthesized node, kept.
        match pe("(a + b) + c").kind {
            ExprKind::Bin(BinOp::Add, l, _) => {
                assert!(matches!(l.kind, ExprKind::Bin(BinOp::Add, ..)))
            }
            other => panic!("{other:?}"),
        }
        // `a - b + c`: `+` onto a `-` is an ordinary binary node.
        assert!(matches!(
            pe("a - b + c").kind,
            ExprKind::Bin(BinOp::Add, ..)
        ));
        // Each operator's own position is kept, in order.
        match pe("a + b + c").kind {
            ExprKind::Chain(_, _, ops) => assert_eq!(
                ops.iter().map(|o| o.1).collect::<Vec<_>>(),
                vec![(2, 3), (6, 7)]
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn statements_carry_source_spans() {
        // Two simple statements: distinct, source-ordered spans.
        let s = parse_src("a = 1\nb = 22\n").unwrap();
        assert_eq!(s[0].span.0, 0); // `a`
        assert!(s[0].span.1 >= 5); // at least through "a = 1"
        assert_eq!(s[1].span.0, 6); // `b`, just after "a = 1\n"
        assert!(s[1].span.1 >= 12); // through "b = 22"
        // Compound statement spans the header through its body.
        let c = parse_src("if x:\n    y = 1\n").unwrap();
        assert_eq!(c[0].span.0, 0); // `if`
        assert!(c[0].span.1 >= 15); // through the indented "y = 1"
    }

    #[test]
    fn nodes_carry_source_spans() {
        // Leaf name: the whole identifier.
        assert_eq!(pe("hello").span, (0, 5));
        // Unary: operator + operand.
        assert_eq!(pe("-x").span, (0, 2));
        assert_eq!(pe("~n").span, (0, 2));
        // Subscript spans the whole `xs[10]`, and its child nodes span exactly.
        let e = pe("xs[10]");
        assert_eq!(e.span, (0, 6));
        if let ExprKind::Index(base, idx) = &e.kind {
            assert_eq!(base.span, (0, 2)); // xs
            assert_eq!(idx.span, (3, 5)); // 10
        } else {
            panic!("expected Index, got {:?}", e.kind);
        }
        // Ternary spans then..orelse.
        assert_eq!(pe("a if c else bb").span, (0, 14));
        // A list literal and its elements.
        let l = pe("[1, 22]");
        assert_eq!(l.span, (0, 7));
        if let ExprKind::List(items) = &l.kind {
            assert_eq!(items[0].span, (1, 2)); // 1
            assert_eq!(items[1].span, (4, 6)); // 22
        } else {
            panic!("expected List");
        }
    }

    #[test]
    fn chained_assignment_desugars_to_sequential_assigns() {
        // `x = y = z = 5` -> `z = 5; y = z; x = y` (single eval, exact order).
        let stmts = parse_src("x = y = z = 5\n").unwrap();
        assert_eq!(stmts.len(), 3);
        let names: Vec<(&str, &ExprKind)> = stmts
            .iter()
            .map(|s| match &s.kind {
                StmtKind::Assign(n, v) => (n.as_str(), &v.kind),
                other => panic!("expected assign, got {other:?}"),
            })
            .collect();
        assert_eq!(names[0].0, "z");
        assert_eq!(names[0].1, &ExprKind::Int(5));
        assert_eq!(names[1], ("y", &ExprKind::Name("z".into())));
        assert_eq!(names[2], ("x", &ExprKind::Name("y".into())));
        // A non-name chained target is a clean error, not a miscompile.
        let err = parse_src("x = xs[0] = 5\n").unwrap_err();
        assert!(err.to_string().contains("simple names"), "{err}");
    }

    #[test]
    fn is_and_is_not_only_accept_none() {
        // `x is None` / `x is not None`, either operand order.
        assert_eq!(
            pe("x is None").kind,
            ExprKind::Bin(
                BinOp::Is,
                Box::new(Expr {
                    kind: ExprKind::Name("x".into()),
                    line: 0,
                    span: (0, 0),
                    full_span: (0, 0),
                }),
                Box::new(Expr {
                    kind: ExprKind::NoneLit,
                    line: 0,
                    span: (0, 0),
                    full_span: (0, 0),
                })
            )
        );
        assert!(matches!(
            pe("x is not None").kind,
            ExprKind::Bin(BinOp::IsNot, _, _)
        ));
        assert!(matches!(
            pe("None is x").kind,
            ExprKind::Bin(BinOp::Is, _, _)
        ));
        assert!(matches!(
            pe("None is not x").kind,
            ExprKind::Bin(BinOp::IsNot, _, _)
        ));
        // Anything else is a clear error, not a silent miscompile — this
        // subset doesn't implement general object identity (see the
        // `id()` note in `BinOp::Is`'s doc comment).
        let err = parse_expression(&lex("a is b\n").unwrap()).unwrap_err();
        assert!(err.to_string().contains("only compares to `None`"), "{err}");
        let err = parse_expression(&lex("a is not b\n").unwrap()).unwrap_err();
        assert!(err.to_string().contains("only compares to `None`"), "{err}");
    }

    #[test]
    fn literal_format_canonicalizes_to_the_fstring_shape() {
        // `"...".format(...)` on a literal template desugars to the exact
        // same AST an equivalent f-string produces — one shape downstream,
        // same move as `lambda` -> `def`. `Expr`'s PartialEq is structural
        // (ignores line/span), so this compares shape, not source position.
        assert_eq!(
            pe(r#""Hello {}, you have {} items".format(name, count)"#),
            pe(r#"f"Hello {name}, you have {count} items""#)
        );
        // Explicit indices, out of order.
        assert_eq!(
            pe(r#""{1} then {0}".format(a, b)"#),
            pe(r#"f"{b} then {a}""#)
        );
        // Keyword fields.
        assert_eq!(
            pe(r#""{x} and {y}".format(y=2, x=1)"#),
            pe(r#"f"{1} and {2}""#)
        );
        // A format spec.
        assert_eq!(
            pe(r#""pi is {:.2f}".format(pi)"#),
            pe(r#"f"pi is {pi:.2f}""#)
        );
        // No placeholders at all.
        assert_eq!(pe(r#""plain text".format()"#), pe(r#""plain text""#));
        // Escaped braces survive.
        assert_eq!(pe(r#""{{brace}}".format()"#), pe(r#""{brace}""#));
        // What this canonicalization deliberately leaves alone: a non-literal
        // receiver still compiles as a real `.format()` method call.
        let e = pe(r#"template.format(x)"#);
        assert!(matches!(e.kind, ExprKind::MethodCall(_, ref m, _) if m == "format"));
        // Mixed auto/explicit numbering is invalid Python — left as a method
        // call rather than guessed at; codegen's own `.format()` path is
        // what reports it.
        let e = pe(r#""{} and {0}".format(a, b)"#);
        assert!(matches!(e.kind, ExprKind::MethodCall(_, ref m, _) if m == "format"));
    }

    #[test]
    fn starred_unpack_desugars_and_is_position_checked() {
        // `a, *rest = xs` -> temp assign + a=t[0] + rest=t[1:].
        let stmts = parse_src("a, *rest = xs\n").unwrap();
        assert_eq!(stmts.len(), 3, "temp + two targets");
        // first: `.u0 = xs`
        assert!(matches!(&stmts[0].kind, StmtKind::Assign(n, _) if n.starts_with(".u")));
        // rest gets a slice, not a plain index.
        let StmtKind::Assign(rest_name, rest_val) = &stmts[2].kind else {
            panic!("expected rest = <slice>");
        };
        assert_eq!(rest_name, "rest");
        assert!(matches!(rest_val.kind, ExprKind::Slice { .. }));
        // Every legal shape parses.
        assert_eq!(parse_src("*init, last = xs\n").unwrap().len(), 3);
        assert_eq!(parse_src("a, *mid, b = xs\n").unwrap().len(), 4);
        // Two stars is an error; a star outside an unpack is an error.
        assert!(parse_src("a, *b, *c = xs\n").is_err());
        assert!(parse_src("*a = xs\n").is_err());
        assert!(parse_src("*a\n").is_err());
    }

    #[test]
    fn with_statement_is_a_try_finally() {
        let stmts = parse_src("with ctx() as x:\n    use(x)\n").unwrap();
        let name = |e: &Expr| match &e.kind {
            ExprKind::Name(n) => n.clone(),
            other => panic!("expected a name, got {other:?}"),
        };
        // .u0 = ctx(); x = .u0.__enter__(); .u1 = None; the try
        let [made, entered, unfailed, rest] = stmts.as_slice() else {
            panic!("{stmts:?}");
        };
        let StmtKind::Assign(manager, _) = &made.kind else {
            panic!("{made:?}");
        };
        let StmtKind::Assign(x, enter) = &entered.kind else {
            panic!("{entered:?}");
        };
        assert_eq!(x, "x");
        assert!(matches!(&enter.kind, ExprKind::MethodCall(m, f, a)
            if name(m) == *manager && f == "__enter__" && a.is_empty()));
        let StmtKind::Assign(failed, none) = &unfailed.kind else {
            panic!("{unfailed:?}");
        };
        assert_eq!(none.kind, ExprKind::NoneLit);
        // The body is as written, and __exit__ is told by the variable.
        assert_eq!(rest.with_body().map(Vec::len), Some(1));
        let StmtKind::TryFinally { finally, .. } = &rest.kind else {
            panic!("{rest:?}");
        };
        let StmtKind::Expr(exit) = &finally[0].kind else {
            panic!("{finally:?}");
        };
        assert!(matches!(&exit.kind, ExprKind::MethodCall(m, f, a)
            if name(m) == *manager && f == "__exit__" && a.len() == 3
                && a.iter().all(|e| name(e) == *failed)));
        // A `try` the program wrote isn't taken for one.
        let own = parse_src("try:\n    f()\nfinally:\n    g()\n").unwrap();
        assert!(own[0].with_body().is_none());
        // `as NAME` is required for now.
        assert!(parse_src("with ctx():\n    pass\n").is_err());
    }

    #[test]
    fn del_desugars_to_pop_and_rejects_a_bare_name() {
        // `del xs[1]` -> `xs.pop(1)` (result discarded).
        let stmts = parse_src("del xs[1]\n").unwrap();
        assert_eq!(stmts.len(), 1);
        let StmtKind::Expr(ex) = &stmts[0].kind else {
            panic!("expected an expr statement");
        };
        match &ex.kind {
            ExprKind::MethodCall(recv, m, args) => {
                assert_eq!(m, "pop");
                assert_eq!(recv.kind, ExprKind::Name("xs".into()));
                assert_eq!(args[0].kind, ExprKind::Int(1));
            }
            other => panic!("expected xs.pop(1), got {other:?}"),
        }
        // `del d[a], d[b]` -> two pops (second queued).
        assert_eq!(parse_src("del d[0], d[1]\n").unwrap().len(), 2);
        // Deleting a whole variable is a clean, specific error.
        let err = parse_src("x = 1\ndel x\n").unwrap_err();
        assert!(err.to_string().contains("removes an item"), "{err}");
    }

    /// Build an expectation node; line is irrelevant (PartialEq ignores it).
    fn e(kind: ExprKind) -> Expr {
        Expr {
            kind,
            line: 0,
            span: (0, 0),
            full_span: (0, 0),
        }
    }

    fn bin(op: BinOp, a: Expr, b: Expr) -> Expr {
        e(ExprKind::Bin(op, Box::new(a), Box::new(b)))
    }

    fn int(n: i64) -> Expr {
        e(ExprKind::Int(n))
    }

    fn name(n: &str) -> Expr {
        e(ExprKind::Name(n.into()))
    }

    fn one_expr(src: &str) -> Expr {
        match parse_src(src).unwrap().pop().unwrap().kind {
            StmtKind::Expr(e) => e,
            other => panic!("expected expression statement, got {other:?}"),
        }
    }

    #[test]
    fn precedence_mul_over_add() {
        let got = one_expr("2 + 3 * 4");
        assert_eq!(
            got,
            bin(BinOp::Add, int(2), bin(BinOp::Mul, int(3), int(4)))
        );
    }

    #[test]
    fn comparison_binds_looser_than_arithmetic() {
        // x + 1 < 10  ==>  Lt(Add(x,1), 10)
        let got = one_expr("x + 1 < 10");
        assert_eq!(
            got,
            bin(BinOp::Lt, bin(BinOp::Add, name("x"), int(1)), int(10))
        );
    }

    #[test]
    fn and_binds_looser_than_comparison() {
        // a < b and c  ==> And(Lt(a,b), c)
        let got = one_expr("a < b and c");
        assert_eq!(
            got,
            bin(BinOp::And, bin(BinOp::Lt, name("a"), name("b")), name("c"))
        );
    }

    #[test]
    fn def_parses_param_and_return_annotations() {
        // `: T` per param (parallel to params, None when absent) and `-> T`.
        let stmts = parse_src("def greet(name: str, loud: bool, times=2) -> str:\n    return name")
            .unwrap();
        let StmtKind::Def {
            params,
            param_types,
            defaults,
            return_type,
            ..
        } = &stmts[0].kind
        else {
            panic!("expected a def, got {:?}", stmts[0].kind);
        };
        assert_eq!(params, &["name", "loud", "times"]);
        assert_eq!(
            param_types,
            &[Some(name("str")), Some(name("bool")), None],
            "annotations run parallel to params, None where absent (the default param)"
        );
        assert_eq!(defaults, &[int(2)], "the one default is unaffected");
        assert_eq!(return_type, &Some(name("str")));
    }

    #[test]
    fn def_subscripted_type_annotation_parses() {
        // A generic type like `list[int]` is just an expression to the parser
        // (a subscript), so it's accepted and stored without special-casing.
        let stmts = parse_src("def f(xs: list[int]):\n    return xs").unwrap();
        let StmtKind::Def { param_types, .. } = &stmts[0].kind else {
            panic!("expected a def");
        };
        assert_eq!(
            param_types[0],
            Some(e(ExprKind::Index(
                Box::new(name("list")),
                Box::new(name("int"))
            )))
        );
    }

    #[test]
    fn def_without_annotations_still_parses() {
        // Regression: the untyped form must be unchanged (no annotations).
        let stmts = parse_src("def add(a, b):\n    return a + b").unwrap();
        let StmtKind::Def {
            param_types,
            return_type,
            ..
        } = &stmts[0].kind
        else {
            panic!("expected a def");
        };
        assert_eq!(param_types, &[None, None]);
        assert_eq!(return_type, &None);
    }

    #[test]
    fn chained_comparison_desugars_to_and() {
        // 1 < 2 < 3  ==>  And(Lt(1,2), Lt(2,3)), like Python — NOT Lt(Lt(1,2), 3)
        let got = one_expr("1 < 2 < 3");
        assert_eq!(
            got,
            bin(
                BinOp::And,
                bin(BinOp::Lt, int(1), int(2)),
                bin(BinOp::Lt, int(2), int(3))
            )
        );
    }

    #[test]
    fn parses_assignment() {
        let s = parse_src("x = 2 + 3").unwrap().pop().unwrap();
        assert_eq!(
            s.kind,
            StmtKind::Assign("x".into(), bin(BinOp::Add, int(2), int(3)))
        );
    }

    #[test]
    fn parses_annotated_assignment() {
        let s = parse_src("x: int = 5").unwrap().pop().unwrap();
        match s.kind {
            StmtKind::AnnAssign { name, ann, value } => {
                assert_eq!(name, "x");
                assert_eq!(ann.kind, ExprKind::Name("int".into()));
                assert_eq!(value.kind, ExprKind::Int(5));
            }
            other => panic!("expected AnnAssign, got {other:?}"),
        }
    }

    #[test]
    fn parses_if_else() {
        let src = "if x:\n    print(1)\nelse:\n    print(2)\n";
        let s = parse_src(src).unwrap().pop().unwrap();
        match s.kind {
            StmtKind::If {
                body,
                else_body,
                elifs,
                ..
            } => {
                assert_eq!(body.len(), 1);
                assert!(elifs.is_empty());
                assert_eq!(else_body.unwrap().len(), 1);
            }
            other => panic!("expected if, got {other:?}"),
        }
    }

    #[test]
    fn parses_for_range() {
        let src = "for i in range(3):\n    print(i)\n";
        let s = parse_src(src).unwrap().pop().unwrap();
        match s.kind {
            StmtKind::For {
                var, start, end, ..
            } => {
                assert_eq!(var, "i");
                assert_eq!(start, int(0));
                assert_eq!(end, int(3));
            }
            other => panic!("expected for, got {other:?}"),
        }
    }

    #[test]
    fn nodes_carry_source_lines() {
        let stmts = parse_src("x = 1\ny = 2\nif x:\n    z = 3\n").unwrap();
        assert_eq!(stmts[0].line, 1);
        assert_eq!(stmts[1].line, 2);
        assert_eq!(stmts[2].line, 3);
        if let StmtKind::If { body, .. } = &stmts[2].kind {
            assert_eq!(body[0].line, 4);
        } else {
            panic!("expected if");
        }
    }

    #[test]
    fn errors_carry_lines() {
        let err = parse_src("x = 1\ny = +\n").unwrap_err();
        assert_eq!(err.line, Some(2));
    }

    #[test]
    fn missing_colon_is_coached() {
        // Every compound-statement header should suggest the forgotten colon.
        for src in [
            "for i in range(5)\n    print(i)\n",
            "if x\n    print(x)\n",
            "while x\n    print(x)\n",
            "def f()\n    return 1\n",
        ] {
            let err = parse_src(src).unwrap_err();
            assert!(
                err.message.contains("colon"),
                "expected colon coaching for {src:?}, got: {}",
                err.message
            );
            assert_eq!(err.line, Some(1), "colon error should point at the header");
        }
    }

    #[test]
    fn error_messages_name_tokens_in_plain_language() {
        // No raw `Newline`/`Tok::…` debug output leaks to the student.
        let err = parse_src("if x:\nprint(x)\n").unwrap_err();
        assert!(
            !err.message.contains("Tok") && !err.message.contains("Newline"),
            "message should be student-friendly: {}",
            err.message
        );
    }

    #[test]
    fn describe_is_friendly() {
        assert_eq!(describe(&Tok::Newline), "the end of the line");
        assert_eq!(describe(&Tok::Colon), "`:`");
        assert_eq!(describe(&Tok::Name("foo".into())), "`foo`");
        assert_eq!(describe(&Tok::Eof), "the end of your program");
    }

    #[test]
    fn misspelled_keyword_is_suggested() {
        let cases = [
            ("fro i in range(5):\n    print(i)\n", "for"),
            ("whil x:\n    print(x)\n", "while"),
            ("retrun x\n", "return"),
            ("improt math\n", "import"),
        ];
        for (src, want) in cases {
            let err = parse_src(src).unwrap_err();
            assert!(
                err.message.contains(&format!("`{want}`")) && err.message.contains("did you mean"),
                "for {src:?} expected a suggestion of `{want}`, got: {}",
                err.message
            );
        }
    }

    #[test]
    fn print_without_parens_is_coached() {
        let err = parse_src("print x\n").unwrap_err();
        assert!(err.message.contains("parentheses"), "got: {}", err.message);
    }

    #[test]
    fn near_keyword_names_are_not_second_guessed() {
        // These are all valid; the suggester must never fire on them.
        for src in [
            "fi = 5\n",          // `fi` is edit-distance 1 from `if`
            "whil = 3\n",        // `whil` is 1 from `while`
            "fro = fro + 1\n",   // `fro` is 1 from `for`
            "x = 5\nprint(x)\n", // ordinary program
        ] {
            assert!(
                parse_src(src).is_ok(),
                "suggester wrongly rejected valid code: {src:?}"
            );
        }
    }

    #[test]
    fn recovery_keeps_valid_statements_around_a_bad_one() {
        // Missing colon on the `for`: the loop (and its orphaned body) is
        // skipped, but the assignment before and the print after still parse.
        let src = "total = 0\nfor i in range(1, 6)\n    total = total + 1\nprint(total)\n";
        let (stmts, errors) = parse_recovering(&lex(src).unwrap());
        assert_eq!(errors.len(), 1, "expected exactly one error");
        assert!(errors[0].message.contains("colon"), "{}", errors[0].message);
        assert_eq!(stmts.len(), 2, "assignment + print should survive");
        assert!(matches!(stmts[0].kind, StmtKind::Assign(..)));
        assert!(matches!(stmts[1].kind, StmtKind::Expr(_))); // print(total)
    }

    #[test]
    fn recovery_collects_multiple_errors() {
        // Two lines that lex fine but don't parse (`1 2 3`, `4 5 6` — numbers
        // with no operators between them), between three clean assignments.
        let src = "x = 1\n1 2 3\ny = 2\n4 5 6\nz = 3\n";
        let (stmts, errors) = parse_recovering(&lex(src).unwrap());
        assert!(errors.len() >= 2, "expected several errors, got {errors:?}");
        assert_eq!(stmts.len(), 3, "the three clean assignments should survive");
    }

    #[test]
    fn recovery_inside_a_block_keeps_the_compound() {
        // A syntax error in the loop body drops only that line; the `for` and
        // its other statements survive (per-block recovery).
        let src = "for i in range(3):\n    print(i)\n    1 2 3\n    print(i)\n";
        let (stmts, errors) = parse_recovering(&lex(src).unwrap());
        assert_eq!(stmts.len(), 1, "the for loop should survive: {stmts:?}");
        assert_eq!(errors.len(), 1, "{errors:?}");
        match &stmts[0].kind {
            StmtKind::For { body, .. } => {
                assert_eq!(body.len(), 2, "two prints survive, bad line dropped");
            }
            other => panic!("expected a for loop, got {other:?}"),
        }
    }

    #[test]
    fn recovery_on_clean_program_has_no_errors() {
        let src = "x = 1\nfor i in range(3):\n    print(i)\n";
        let (stmts, errors) = parse_recovering(&lex(src).unwrap());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(stmts.len(), 2);
    }

    #[test]
    fn edit_distance_basics() {
        assert_eq!(edit_distance("for", "for"), 0);
        assert_eq!(edit_distance("fro", "for"), 1); // transposition = 1 (OSA)
        assert_eq!(edit_distance("retrun", "return"), 1); // transposition
        assert_eq!(edit_distance("whil", "while"), 1); // insertion
        assert_eq!(did_you_mean("fro", STMT_KEYWORDS), Some("for"));
        assert_eq!(did_you_mean("x", STMT_KEYWORDS), None); // too short/far
        assert_eq!(did_you_mean("for", STMT_KEYWORDS), None); // exact = not a typo
    }
}
