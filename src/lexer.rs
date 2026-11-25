//! Tokenizer for the p2w Python subset.
//!
//! Design follows Ruff's Python lexer: tokens carry source position, newlines
//! are significant (statement terminators) and suppressed inside brackets, and
//! indentation is turned into INDENT/DEDENT tokens via an indentation stack
//! (the CPython approach). Blank and comment-only lines don't affect
//! indentation.

use crate::ast::BinOp;
use crate::error::CompileError;

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Int(i64),
    Float(f64),
    Str(String),
    /// An f-string, split into parts: (is_expression, text, format_spec).
    /// Literal parts are ready text; expression parts are raw source the parser
    /// re-parses, with an optional format spec (the part after `:`, empty if
    /// none).
    FStr(Vec<(bool, String, String)>),
    Name(String),

    // Arithmetic
    Plus,
    Minus,
    Star,
    /// `@`, the matrix-multiplication operator.
    At,
    DoubleStar,
    Slash,
    SlashSlash,
    Percent,
    Pipe,
    Amp,
    Caret,
    /// `<<` and `>>` — integer bit shifts.
    LtLt,
    GtGt,
    /// `~` — bitwise inversion (prefix unary).
    Tilde,

    // Comparison
    Lt,
    Le,
    Gt,
    Ge,
    EqEq,
    BangEq,

    // Punctuation
    Eq,
    /// Augmented assignment: `+=`, `-=`, `*=`, `/=`, `//=`, `%=`.
    AugAssign(BinOp),
    Colon,
    /// `->`, the return-type arrow in `def f() -> int:`.
    Arrow,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Dot,
    Comma,

    // Layout
    Newline,
    Indent,
    Dedent,
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub line: usize,
    /// Byte offset of the token's first character in the source. Used to give
    /// AST nodes source spans (e.g. for IDE set-notation glyphing).
    pub start: usize,
    /// Byte offset one past the token's last character, so a node's span is
    /// `(first_token.start, last_token.end)`. Layout tokens
    /// (Indent/Dedent/Newline/Eof) are zero-width (`end == start`).
    pub end: usize,
}

/// A `#` comment, collected during lexing (comments never become tokens, so the
/// AST drops them). Returned separately so the IDE / analysis layer can surface
/// what a *student* wrote — e.g. show their notes, or attach them as evidence.
/// `start` is the byte offset of the `#`; `text` is the body after `#`, trimmed.
#[derive(Debug, Clone, PartialEq)]
pub struct Comment {
    pub line: usize,
    pub start: usize,
    pub text: String,
}

/// Tokenize, discarding comments. The common entry point (the parser doesn't
/// need comments); use [`lex_with_comments`] to also recover them.
pub fn lex(src: &str) -> Result<Vec<Token>, CompileError> {
    lex_with_comments(src).map(|(tokens, _comments)| tokens)
}

pub fn lex_with_comments(src: &str) -> Result<(Vec<Token>, Vec<Comment>), CompileError> {
    let chars: Vec<char> = src.chars().collect();
    // Byte offset of each char index (plus the end), so tokens can record where
    // they start in the source. `byte_of[k]` is the byte offset of `chars[k]`.
    let byte_of: Vec<usize> = {
        let mut v = Vec::with_capacity(chars.len() + 1);
        let mut b = 0usize;
        for c in &chars {
            v.push(b);
            b += c.len_utf8();
        }
        v.push(b);
        v
    };
    let mut out: Vec<Token> = Vec::new();
    let mut comments: Vec<Comment> = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut paren_depth: i32 = 0;
    let mut indent_stack: Vec<usize> = vec![0];
    let mut at_line_start = true;

    while i < chars.len() {
        // --- Indentation handling at the start of a logical line ---
        if at_line_start && paren_depth == 0 {
            let mut col = 0usize;
            while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
                col += 1;
                i += 1;
            }
            if i >= chars.len() {
                break;
            }
            // Blank line — no indent effect.
            if chars[i] == '\n' {
                i += 1;
                line += 1;
                continue;
            }
            if chars[i] == '\r' {
                i += 1;
                continue;
            }
            // Comment-only line — no indent effect (but recover the comment).
            if chars[i] == '#' {
                let cstart = byte_of[i];
                let body_start = i + 1;
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                comments.push(Comment {
                    line,
                    start: cstart,
                    text: chars[body_start..i]
                        .iter()
                        .collect::<String>()
                        .trim()
                        .to_string(),
                });
                continue;
            }
            // Real content: reconcile against the indentation stack.
            let top = *indent_stack.last().unwrap();
            if col > top {
                indent_stack.push(col);
                out.push(Token {
                    tok: Tok::Indent,
                    line,
                    start: byte_of[i],
                    end: byte_of[i],
                });
            } else if col < top {
                while col < *indent_stack.last().unwrap() {
                    indent_stack.pop();
                    out.push(Token {
                        tok: Tok::Dedent,
                        line,
                        start: byte_of[i],
                        end: byte_of[i],
                    });
                }
                if col != *indent_stack.last().unwrap() {
                    return Err(CompileError::at(line, "inconsistent indentation"));
                }
            }
            at_line_start = false;
        }

        let tok_start = byte_of[i];
        let c = chars[i];
        // Tokens pushed by the match below get their real `end` backfilled after
        // it (once `i` has advanced past the token). `mark` bounds that range.
        let mark = out.len();
        match c {
            ' ' | '\t' | '\r' => {
                i += 1;
            }
            // Line continuation: `\` before a line ending (LF or CRLF).
            '\\' if chars.get(i + 1) == Some(&'\n')
                || (chars.get(i + 1) == Some(&'\r') && chars.get(i + 2) == Some(&'\n')) =>
            {
                i += if chars[i + 1] == '\r' { 3 } else { 2 };
                line += 1;
            }
            '\n' => {
                i += 1;
                if paren_depth == 0 {
                    // Emit NEWLINE only after content on the line.
                    if !matches!(out.last().map(|t| &t.tok), None | Some(Tok::Newline)) {
                        out.push(Token {
                            tok: Tok::Newline,
                            line,
                            start: tok_start,
                            end: tok_start,
                        });
                    }
                    at_line_start = true;
                }
                line += 1;
            }
            '#' => {
                let cstart = byte_of[i];
                let body_start = i + 1;
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                comments.push(Comment {
                    line,
                    start: cstart,
                    text: chars[body_start..i]
                        .iter()
                        .collect::<String>()
                        .trim()
                        .to_string(),
                });
            }
            '+' => {
                let (tok, w) = aug_or(&chars, i, Tok::Plus, BinOp::Add);
                out.push(Token {
                    tok,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += w;
            }
            '-' => {
                if i + 1 < chars.len() && chars[i + 1] == '>' {
                    // `->` (return-type arrow) before `-` / `-=`.
                    out.push(Token {
                        tok: Tok::Arrow,
                        line,
                        start: tok_start,
                        end: tok_start,
                    });
                    i += 2;
                } else {
                    let (tok, w) = aug_or(&chars, i, Tok::Minus, BinOp::Sub);
                    out.push(Token {
                        tok,
                        line,
                        start: tok_start,
                        end: tok_start,
                    });
                    i += w;
                }
            }
            '*' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    // `**=` (3 chars) before `**`.
                    if i + 2 < chars.len() && chars[i + 2] == '=' {
                        out.push(Token {
                            tok: Tok::AugAssign(BinOp::Pow),
                            line,
                            start: tok_start,
                            end: tok_start,
                        });
                        i += 3;
                    } else {
                        out.push(Token {
                            tok: Tok::DoubleStar,
                            line,
                            start: tok_start,
                            end: tok_start,
                        });
                        i += 2;
                    }
                } else {
                    let (tok, w) = aug_or(&chars, i, Tok::Star, BinOp::Mul);
                    out.push(Token {
                        tok,
                        line,
                        start: tok_start,
                        end: tok_start,
                    });
                    i += w;
                }
            }
            '@' => {
                let (tok, w) = aug_or(&chars, i, Tok::At, BinOp::MatMul);
                out.push(Token {
                    tok,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += w;
            }
            '/' => {
                if i + 1 < chars.len() && chars[i + 1] == '/' {
                    // `//=` (3 chars) before `//`.
                    if i + 2 < chars.len() && chars[i + 2] == '=' {
                        out.push(Token {
                            tok: Tok::AugAssign(BinOp::FloorDiv),
                            line,
                            start: tok_start,
                            end: tok_start,
                        });
                        i += 3;
                    } else {
                        out.push(Token {
                            tok: Tok::SlashSlash,
                            line,
                            start: tok_start,
                            end: tok_start,
                        });
                        i += 2;
                    }
                } else {
                    let (tok, w) = aug_or(&chars, i, Tok::Slash, BinOp::Div);
                    out.push(Token {
                        tok,
                        line,
                        start: tok_start,
                        end: tok_start,
                    });
                    i += w;
                }
            }
            '%' => {
                let (tok, w) = aug_or(&chars, i, Tok::Percent, BinOp::Mod);
                out.push(Token {
                    tok,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += w;
            }
            '|' => {
                let (tok, w) = aug_or(&chars, i, Tok::Pipe, BinOp::BitOr);
                out.push(Token {
                    tok,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += w;
            }
            '&' => {
                let (tok, w) = aug_or(&chars, i, Tok::Amp, BinOp::BitAnd);
                out.push(Token {
                    tok,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += w;
            }
            '^' => {
                let (tok, w) = aug_or(&chars, i, Tok::Caret, BinOp::BitXor);
                out.push(Token {
                    tok,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += w;
            }
            '~' => {
                // `~` — bitwise invert; prefix unary, no augmented form.
                out.push(Token {
                    tok: Tok::Tilde,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += 1;
            }
            '<' => {
                if i + 1 < chars.len() && chars[i + 1] == '<' {
                    // `<<=` (3 chars) before `<<`.
                    if i + 2 < chars.len() && chars[i + 2] == '=' {
                        out.push(Token {
                            tok: Tok::AugAssign(BinOp::Shl),
                            line,
                            start: tok_start,
                            end: tok_start,
                        });
                        i += 3;
                    } else {
                        out.push(Token {
                            tok: Tok::LtLt,
                            line,
                            start: tok_start,
                            end: tok_start,
                        });
                        i += 2;
                    }
                } else if i + 1 < chars.len() && chars[i + 1] == '=' {
                    out.push(Token {
                        tok: Tok::Le,
                        line,
                        start: tok_start,
                        end: tok_start,
                    });
                    i += 2;
                } else {
                    out.push(Token {
                        tok: Tok::Lt,
                        line,
                        start: tok_start,
                        end: tok_start,
                    });
                    i += 1;
                }
            }
            '>' => {
                if i + 1 < chars.len() && chars[i + 1] == '>' {
                    // `>>=` (3 chars) before `>>`.
                    if i + 2 < chars.len() && chars[i + 2] == '=' {
                        out.push(Token {
                            tok: Tok::AugAssign(BinOp::Shr),
                            line,
                            start: tok_start,
                            end: tok_start,
                        });
                        i += 3;
                    } else {
                        out.push(Token {
                            tok: Tok::GtGt,
                            line,
                            start: tok_start,
                            end: tok_start,
                        });
                        i += 2;
                    }
                } else if i + 1 < chars.len() && chars[i + 1] == '=' {
                    out.push(Token {
                        tok: Tok::Ge,
                        line,
                        start: tok_start,
                        end: tok_start,
                    });
                    i += 2;
                } else {
                    out.push(Token {
                        tok: Tok::Gt,
                        line,
                        start: tok_start,
                        end: tok_start,
                    });
                    i += 1;
                }
            }
            '=' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    out.push(Token {
                        tok: Tok::EqEq,
                        line,
                        start: tok_start,
                        end: tok_start,
                    });
                    i += 2;
                } else {
                    out.push(Token {
                        tok: Tok::Eq,
                        line,
                        start: tok_start,
                        end: tok_start,
                    });
                    i += 1;
                }
            }
            '!' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    out.push(Token {
                        tok: Tok::BangEq,
                        line,
                        start: tok_start,
                        end: tok_start,
                    });
                    i += 2;
                } else {
                    return Err(CompileError::at(line, "use 'not' instead of '!'"));
                }
            }
            ':' => {
                out.push(Token {
                    tok: Tok::Colon,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += 1;
            }
            '(' => {
                paren_depth += 1;
                out.push(Token {
                    tok: Tok::LParen,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += 1;
            }
            ')' => {
                paren_depth -= 1;
                if paren_depth < 0 {
                    return Err(CompileError::at(line, "unmatched ')'"));
                }
                out.push(Token {
                    tok: Tok::RParen,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += 1;
            }
            // Brackets suppress newlines exactly like parens (Python allows
            // multi-line list literals).
            '[' => {
                paren_depth += 1;
                out.push(Token {
                    tok: Tok::LBracket,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += 1;
            }
            ']' => {
                paren_depth -= 1;
                if paren_depth < 0 {
                    return Err(CompileError::at(line, "unmatched ']'"));
                }
                out.push(Token {
                    tok: Tok::RBracket,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += 1;
            }
            '.' => {
                out.push(Token {
                    tok: Tok::Dot,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += 1;
            }
            '{' => {
                paren_depth += 1;
                out.push(Token {
                    tok: Tok::LBrace,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += 1;
            }
            '}' => {
                paren_depth -= 1;
                if paren_depth < 0 {
                    return Err(CompileError::at(line, "unmatched '}'"));
                }
                out.push(Token {
                    tok: Tok::RBrace,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += 1;
            }
            ',' => {
                out.push(Token {
                    tok: Tok::Comma,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i += 1;
            }
            '"' | '\'' if chars.get(i + 1) == Some(&c) && chars.get(i + 2) == Some(&c) => {
                // Triple-quoted: may span lines. The token keeps its start
                // line; the lines inside still count for what follows.
                let (s, ni, newlines) = lex_triple_string(&chars, i, line)?;
                out.push(Token {
                    tok: Tok::Str(s),
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i = ni;
                line += newlines;
            }
            '"' | '\'' => {
                let (s, ni) = lex_string(&chars, i, line)?;
                out.push(Token {
                    tok: Tok::Str(s),
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i = ni;
            }
            c if c.is_ascii_digit() => {
                let (tok, ni) = lex_number(&chars, i, line)?;
                out.push(Token {
                    tok,
                    line,
                    start: tok_start,
                    end: tok_start,
                });
                i = ni;
            }
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let name: String = chars[start..i].iter().collect();
                // f"..." / f'...' is an f-string, not the name `f`.
                if (name == "f" || name == "F")
                    && i < chars.len()
                    && (chars[i] == '"' || chars[i] == '\'')
                {
                    let (parts, ni) = lex_fstring(&chars, i, line)?;
                    out.push(Token {
                        tok: Tok::FStr(parts),
                        line,
                        start: tok_start,
                        end: tok_start,
                    });
                    i = ni;
                    continue;
                }
                out.push(Token {
                    tok: Tok::Name(name),
                    line,
                    start: tok_start,
                    end: tok_start,
                });
            }
            other => {
                let span = (tok_start, tok_start + other.len_utf8());
                // Math/set-theory glyphs (often pasted from a textbook) aren't
                // valid Python — point at the ASCII operator that runs.
                if let Some(hint) = set_glyph_hint(other) {
                    return Err(CompileError::at_span(line, span, hint));
                }
                return Err(CompileError::at_span(
                    line,
                    span,
                    format!("unexpected character '{other}'"),
                ));
            }
        }

        // After the match, `i` points one past the token just lexed, so its byte
        // offset is that token's `end`. Content tokens share this line so a
        // multi-token line can't span iterations; zero-width layout tokens were
        // pushed outside `mark..` and keep `end == start`.
        let e = byte_of[i];
        for t in out[mark..].iter_mut() {
            t.end = e;
        }
    }

    if paren_depth != 0 {
        return Err(CompileError::at(line, "unclosed '('"));
    }

    // Terminate the final line, then unwind any open indentation.
    if !matches!(out.last().map(|t| &t.tok), None | Some(Tok::Newline)) {
        out.push(Token {
            tok: Tok::Newline,
            line,
            start: byte_of[chars.len()],
            end: byte_of[chars.len()],
        });
    }
    while *indent_stack.last().unwrap() > 0 {
        indent_stack.pop();
        out.push(Token {
            tok: Tok::Dedent,
            line,
            start: byte_of[chars.len()],
            end: byte_of[chars.len()],
        });
    }
    out.push(Token {
        tok: Tok::Eof,
        line,
        start: byte_of[chars.len()],
        end: byte_of[chars.len()],
    });
    Ok((out, comments))
}

/// If `c` is a set-theory / math glyph, return a "did you mean ...?" message
/// naming the ASCII operator that compiles. These glyphs are *not* valid Python;
/// the IDE rewrites them to ASCII on paste, but a hand-typed one should still get
/// a helpful pointer rather than a bare "unexpected character".
fn set_glyph_hint(c: char) -> Option<String> {
    let (ascii, meaning) = match c {
        '∩' => ("&", "set intersection"),
        '∪' => ("|", "set union"),
        '∖' | '⧵' => ("-", "set difference"),
        '∆' | '△' | '⊕' => ("^", "symmetric difference"),
        '∈' => ("in", "membership"),
        '∉' => ("not in", "non-membership"),
        '⊆' => ("<=", "subset"),
        '⊇' => (">=", "superset"),
        '⊂' => ("<", "proper subset"),
        '⊃' => (">", "proper superset"),
        '∅' => ("set()", "the empty set"),
        '≤' => ("<=", "less-than-or-equal"),
        '≥' => (">=", "greater-than-or-equal"),
        '≠' => ("!=", "not-equal"),
        _ => return None,
    };
    Some(format!(
        "'{c}' isn't Python — did you mean '{ascii}' ({meaning})?"
    ))
}

/// A single-char operator at `i`: `AugAssign(op)` (width 2) if followed by
/// `=`, otherwise `plain` (width 1).
fn aug_or(chars: &[char], i: usize, plain: Tok, op: BinOp) -> (Tok, usize) {
    if i + 1 < chars.len() && chars[i + 1] == '=' {
        (Tok::AugAssign(op), 2)
    } else {
        (plain, 1)
    }
}

fn lex_number(chars: &[char], start: usize, line: usize) -> Result<(Tok, usize), CompileError> {
    let mut i = start;
    let mut digits = String::new();
    let mut is_float = false;
    while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
        if chars[i] != '_' {
            digits.push(chars[i]);
        }
        i += 1;
    }
    // A '.' makes it a float literal: `3.14`, and Python's `3.` too.
    if i < chars.len() && chars[i] == '.' {
        is_float = true;
        digits.push('.');
        i += 1;
        while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
            if chars[i] != '_' {
                digits.push(chars[i]);
            }
            i += 1;
        }
    }
    // An exponent also makes it a float, with or without a point (`1e16` is a
    // float in Python, like `1.5e-3` / `2E+8`). Only consume the `e` when a
    // real exponent follows — otherwise `1else` must still lex as `1`, `else`
    // (CPython's tokenizer backs off the same way).
    if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
        let mut j = i + 1;
        let mut exp = String::new();
        if j < chars.len() && (chars[j] == '+' || chars[j] == '-') {
            exp.push(chars[j]);
            j += 1;
        }
        let mut any_digit = false;
        while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == '_') {
            if chars[j] != '_' {
                exp.push(chars[j]);
                any_digit = true;
            }
            j += 1;
        }
        if any_digit {
            is_float = true;
            digits.push('e');
            digits.push_str(&exp);
            i = j;
        }
    }
    if is_float {
        let f: f64 = digits
            .parse()
            .map_err(|_| CompileError::at(line, format!("invalid number '{digits}'")))?;
        return Ok((Tok::Float(f), i));
    }
    let n: i64 = digits
        .parse()
        .map_err(|_| CompileError::at(line, format!("invalid integer '{digits}'")))?;
    Ok((Tok::Int(n), i))
}

/// Lex `f"...{expr[:spec]}..."` into (is_expression, text, spec) parts.
/// `{{`/`}}` are literal braces. Bracket depth is tracked so a slice colon
/// (`{xs[1:3]}`) and nested braces (`{ {1:2} }`) aren't mistaken for a spec.
///
/// Each part is `(is_expression, text, format_spec)`.
type FStrParts = Vec<(bool, String, String)>;

fn lex_fstring(
    chars: &[char],
    start: usize,
    line: usize,
) -> Result<(FStrParts, usize), CompileError> {
    let quote = chars[start];
    let mut i = start + 1;
    let mut parts: Vec<(bool, String, String)> = Vec::new();
    let mut lit = String::new();
    while i < chars.len() {
        let c = chars[i];
        if c == quote {
            if !lit.is_empty() {
                parts.push((false, lit, String::new()));
            }
            return Ok((parts, i + 1));
        }
        if c == '\n' {
            break;
        }
        if c == '{' {
            if chars.get(i + 1) == Some(&'{') {
                lit.push('{');
                i += 2;
                continue;
            }
            if !lit.is_empty() {
                parts.push((false, std::mem::take(&mut lit), String::new()));
            }
            let expr_start = i + 1;
            let mut j = expr_start;
            let mut depth = 0i32;
            let mut colon: Option<usize> = None;
            while j < chars.len() && chars[j] != quote && chars[j] != '\n' {
                match chars[j] {
                    '(' | '[' | '{' => depth += 1,
                    ')' | ']' => depth -= 1,
                    '}' if depth == 0 => break,
                    '}' => depth -= 1,
                    ':' if depth == 0 && colon.is_none() => colon = Some(j),
                    _ => {}
                }
                j += 1;
            }
            if j >= chars.len() || chars[j] != '}' {
                return Err(CompileError::at(line, "missing '}' in f-string"));
            }
            let end = colon.unwrap_or(j);
            let src: String = chars[expr_start..end].iter().collect();
            if src.trim().is_empty() {
                return Err(CompileError::at(line, "empty expression in f-string"));
            }
            let spec: String = match colon {
                Some(ci) => chars[ci + 1..j].iter().collect(),
                None => String::new(),
            };
            parts.push((true, src, spec));
            i = j + 1;
            continue;
        }
        if c == '}' {
            if chars.get(i + 1) == Some(&'}') {
                lit.push('}');
                i += 2;
                continue;
            }
            return Err(CompileError::at(line, "single '}' in f-string — use '}}'"));
        }
        if c == '\\' && i + 1 < chars.len() {
            let e = chars[i + 1];
            lit.push(match e {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                '0' => '\0',
                '\\' => '\\',
                '\'' => '\'',
                '"' => '"',
                other => other,
            });
            i += 2;
            continue;
        }
        lit.push(c);
        i += 1;
    }
    Err(CompileError::at(line, "unterminated f-string"))
}

/// A `'''...'''` or `"""..."""` string starting at `start`: its text, the
/// index after it, and how many line breaks it spans. CRLF inside reads as
/// `\n` (as CPython reads source); a backslash before a line break joins
/// the lines; other escapes are `lex_string`'s.
fn lex_triple_string(
    chars: &[char],
    start: usize,
    line: usize,
) -> Result<(String, usize, usize), CompileError> {
    let quote = chars[start];
    let mut i = start + 3;
    let mut s = String::new();
    let mut newlines = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == quote && chars.get(i + 1) == Some(&quote) && chars.get(i + 2) == Some(&quote) {
            return Ok((s, i + 3, newlines));
        }
        if c == '\\' && i + 1 < chars.len() {
            let e = chars[i + 1];
            if e == '\n' || (e == '\r' && chars.get(i + 2) == Some(&'\n')) {
                i += if e == '\r' { 3 } else { 2 };
                newlines += 1;
                continue;
            }
            s.push(match e {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                '0' => '\0',
                '\\' => '\\',
                '\'' => '\'',
                '"' => '"',
                other => other,
            });
            i += 2;
            continue;
        }
        if c == '\r' && chars.get(i + 1) == Some(&'\n') {
            i += 1;
            continue;
        }
        if c == '\n' {
            newlines += 1;
        }
        s.push(c);
        i += 1;
    }
    let q: String = std::iter::repeat_n(quote, 3).collect();
    Err(CompileError::at(
        line,
        format!("this {q} text never ends: add the closing {q}"),
    ))
}

fn lex_string(chars: &[char], start: usize, line: usize) -> Result<(String, usize), CompileError> {
    let quote = chars[start];
    let mut i = start + 1;
    let mut s = String::new();
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() {
            let e = chars[i + 1];
            s.push(match e {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                '0' => '\0',
                '\\' => '\\',
                '\'' => '\'',
                '"' => '"',
                other => other,
            });
            i += 2;
            continue;
        }
        if c == quote {
            return Ok((s, i + 1));
        }
        if c == '\n' {
            break;
        }
        s.push(c);
        i += 1;
    }
    Err(CompileError::at(line, "unterminated string literal"))
}

#[cfg(test)]
mod tests {
    fn str_tokens(src: &str) -> Vec<(String, usize)> {
        lex(src)
            .unwrap()
            .into_iter()
            .filter_map(|t| match t.tok {
                Tok::Str(s) => Some((s, t.line)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn triple_quoted_strings_span_lines_and_keep_line_numbers() {
        let src = "a = \"\"\"one\ntwo\"\"\"\nb = 'x'\n";
        // The string keeps its START line; the next token is on line 3.
        assert_eq!(
            str_tokens(src),
            vec![("one\ntwo".to_string(), 1), ("x".to_string(), 3)]
        );
        let names: Vec<usize> = lex(src)
            .unwrap()
            .into_iter()
            .filter(|t| matches!(&t.tok, Tok::Name(n) if n == "b"))
            .map(|t| t.line)
            .collect();
        assert_eq!(names, vec![3]);
    }

    #[test]
    fn triple_quoted_crlf_reads_as_newline_and_backslash_joins() {
        assert_eq!(str_tokens("s = '''a\r\nb'''\n")[0].0, "a\nb");
        assert_eq!(str_tokens("s = '''a \\\nb'''\n")[0].0, "a b");
        assert_eq!(str_tokens("s = '''it's \"x\"'''\n")[0].0, "it's \"x\"");
    }

    #[test]
    fn unterminated_triple_quoted_string_says_what_to_add() {
        let e = lex("s = \"\"\"never ends\nmore\n").unwrap_err();
        assert_eq!(e.line, Some(1));
        assert!(
            e.message.contains("add the closing \"\"\""),
            "{}",
            e.message
        );
    }

    use super::*;

    fn toks(src: &str) -> Vec<Tok> {
        lex(src).unwrap().into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn comments_are_recovered_and_strings_are_not() {
        // A comment-only line, a trailing comment, and a `#` INSIDE a string
        // (which must NOT be treated as a comment — why this lives in the lexer).
        let src = "# header note\nx = 5  # set x\ns = \"a # b\"\n";
        let (_toks, cs) = lex_with_comments(src).unwrap();
        let texts: Vec<&str> = cs.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["header note", "set x"]);
        assert_eq!((cs[0].line, cs[1].line), (1, 2));
        // `start` is the byte offset of the `#` on line 2 ("x = 5  #...").
        assert_eq!(&src[cs[1].start..cs[1].start + 1], "#");
    }

    #[test]
    fn numbers_and_ops() {
        assert_eq!(
            toks("2 + 3 * 4"),
            vec![
                Tok::Int(2),
                Tok::Plus,
                Tok::Int(3),
                Tok::Star,
                Tok::Int(4),
                Tok::Newline,
                Tok::Eof
            ]
        );
    }

    #[test]
    fn newline_suppressed_in_parens() {
        assert_eq!(
            toks("print(\n1\n)"),
            vec![
                Tok::Name("print".into()),
                Tok::LParen,
                Tok::Int(1),
                Tok::RParen,
                Tok::Newline,
                Tok::Eof
            ]
        );
    }

    #[test]
    fn indentation_tokens() {
        // a / indented b / back to c
        assert_eq!(
            toks("a\n    b\nc"),
            vec![
                Tok::Name("a".into()),
                Tok::Newline,
                Tok::Indent,
                Tok::Name("b".into()),
                Tok::Newline,
                Tok::Dedent,
                Tok::Name("c".into()),
                Tok::Newline,
                Tok::Eof
            ]
        );
    }

    #[test]
    fn blank_and_comment_lines_ignored_for_indent() {
        // Blank line and comment between two top-level statements must not
        // produce INDENT/DEDENT.
        let t = toks("a\n\n   # note\nb");
        assert_eq!(
            t,
            vec![
                Tok::Name("a".into()),
                Tok::Newline,
                Tok::Name("b".into()),
                Tok::Newline,
                Tok::Eof
            ]
        );
    }

    #[test]
    fn comparison_operators() {
        assert_eq!(
            toks("a <= b == c != d >= e"),
            vec![
                Tok::Name("a".into()),
                Tok::Le,
                Tok::Name("b".into()),
                Tok::EqEq,
                Tok::Name("c".into()),
                Tok::BangEq,
                Tok::Name("d".into()),
                Tok::Ge,
                Tok::Name("e".into()),
                Tok::Newline,
                Tok::Eof
            ]
        );
    }

    #[test]
    fn float_literals_lex() {
        assert_eq!(
            toks("x = 2.75"),
            vec![
                Tok::Name("x".into()),
                Tok::Eq,
                Tok::Float(2.75),
                Tok::Newline,
                Tok::Eof
            ]
        );
        // Python's trailing-dot form.
        assert_eq!(toks("3.")[0], Tok::Float(3.0));
        assert_eq!(toks("1_000.5")[0], Tok::Float(1000.5));
    }

    #[test]
    fn scientific_notation_literals_lex() {
        // An exponent makes it a float even with no point (Python: 1e16 is a float).
        assert_eq!(toks("1e16")[0], Tok::Float(1e16));
        assert_eq!(toks("2E+8")[0], Tok::Float(2e8));
        assert_eq!(toks("1.5e-3")[0], Tok::Float(0.0015));
        assert_eq!(toks("6.02e23")[0], Tok::Float(6.02e23));
        assert_eq!(toks("3.e5")[0], Tok::Float(3e5));
        // Underscores are allowed in the exponent too.
        assert_eq!(toks("1e1_0")[0], Tok::Float(1e10));
        // Correctly rounded, like CPython.
        assert_eq!(toks("1.7976931348623157e308")[0], Tok::Float(f64::MAX));

        // A bare `e` with no exponent digits is NOT consumed: the number ends
        // and `e` lexes as its own name (so `1else` stays `1`, `else`).
        assert_eq!(
            toks("1e"),
            vec![Tok::Int(1), Tok::Name("e".into()), Tok::Newline, Tok::Eof]
        );
        assert_eq!(toks("1if")[0], Tok::Int(1));
    }

    #[test]
    fn unterminated_string_errors() {
        assert!(lex("\"oops").is_err());
    }

    #[test]
    fn set_glyphs_suggest_the_ascii_operator() {
        // Pasted math notation isn't valid Python — the error names the operator
        // that runs, rather than a bare "unexpected character".
        let msg = lex("A = B ∩ C\n").unwrap_err().message;
        assert!(msg.contains("'&'"), "{msg}");
        assert!(msg.contains("intersection"), "{msg}");

        let msg = lex("x = a ∪ b\n").unwrap_err().message;
        assert!(msg.contains("'|'"), "{msg}");

        let msg = lex("print(x ∈ s)\n").unwrap_err().message;
        assert!(msg.contains("'in'"), "{msg}");

        // A genuinely unknown char still gets the generic message.
        let msg = lex("x = `y`\n").unwrap_err().message;
        assert!(msg.contains("unexpected character"), "{msg}");
    }
}
