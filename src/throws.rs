//! `try` in the browser backend (docs/EXCEPTIONS.md, "The Wasm exceptions
//! spike"): how an error is thrown, and what is shown of one.
//!
//! In a program without `try`, each error prints its message and stops, right
//! where it happens (`Body::mark_raise` says where those places are). In one
//! with `try`, [`throw_errors`] rewrites every such place to throw `$error`
//! instead: an `$ERROR` holding the class, which message, and the values the
//! message quotes. The code that printed the message moves to a function of
//! its own, run only if something shows the error.

use crate::emit::{Body, Func, Module};
use crate::messages::{self, Msg};

/// The class, the message, the values it quotes, and a number it quotes.
const ERROR_TYPE: &str = "(type $ERROR (struct (field i32) (field i32) (field (ref null any)) \
                          (field (ref null any)) (field (ref null any)) (field i32)))";
const VALUES: usize = 3;

/// Catch `$error` around `body`: it arrives on `$caught`.
pub(crate) fn tried(body: Body, result: &str, n: impl std::fmt::Display, depth: usize) -> Body {
    let mut b = Body::new();
    b.push_in(
        depth,
        format!("(try_table{result} (catch $error $caught{n})"),
    );
    b.append(body, depth + 1);
    b.push_in(depth, ")");
    b
}

/// Is the class in `$ERROR` `e` this one, or below it?
pub(crate) fn is_class(e: &str, first: usize) -> String {
    format!(
        "(i32.le_u (i32.sub (struct.get $ERROR 0 {e}) (i32.const {first})) (i32.const {}))",
        messages::CLASSES[first].below
    )
}

/// The locals a piece of code reads, each with its type in `f`.
fn locals_read(code: &[(usize, String)], f: &Func) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (_, line) in code {
        for part in line.split("(local.get $").skip(1) {
            let name = part.split(')').next().unwrap_or("");
            if out.iter().any(|(n, _)| n == name) {
                continue;
            }
            let ty = std::iter::once(&f.signature)
                .chain(&f.locals)
                .flat_map(|s| ["(param $", "(local $"].map(|k| (s, format!("{k}{name} "))))
                .find_map(|(s, at)| {
                    let rest = &s[s.find(&at)? + at.len()..];
                    let mut depth = 0;
                    let end = rest.find(|c| {
                        depth += (c == '(') as i32 - (c == ')') as i32;
                        depth < 0
                    })?;
                    Some(rest[..end].to_string())
                })
                .unwrap_or_else(|| panic!("no local ${name} in {}", f.signature));
            out.push((name.to_string(), ty));
        }
    }
    out
}

/// Make every error a `try` can catch a throw. `shows_text`: does the program
/// use `e` anywhere? `empty` is the text "".
pub(crate) fn throw_errors(module: &mut Module, shows_text: bool, empty: &str) {
    module.types.push(ERROR_TYPE.into());
    module
        .globals
        .insert(0, "(tag $error (param (ref $ERROR)))".into());
    let mut says: Vec<Func> = Vec::new();
    for f in &mut module.funcs {
        while let Some((at, msg)) = f.body.take_raise(|m| m.catchable) {
            let k = says.len();
            let code = f.body.lines_of(at.clone());
            let used = locals_read(&code, f);
            let (numbers, values): (Vec<_>, Vec<_>) = used.iter().partition(|(_, ty)| ty == "i32");
            assert!(
                values.len() <= VALUES && numbers.len() <= 1,
                "an error with too much to quote: {}",
                msg.key
            );
            let mut fields: Vec<String> = values
                .iter()
                .map(|(n, _)| format!("(local.get ${n})"))
                .collect();
            fields.resize(VALUES, "(ref.null any)".into());
            fields.push(match numbers.first() {
                Some((n, _)) => format!("(local.get ${n})"),
                None => "(i32.const 0)".into(),
            });
            let depth = code.first().map_or(0, |(d, _)| *d);
            f.body.replace(
                at,
                (
                    depth,
                    format!(
                        "(throw $error (struct.new $ERROR {} (i32.const {k}) {}))",
                        class_of(msg),
                        fields.join(" ")
                    ),
                ),
            );
            // Its message, without the line breaks around it and the stop.
            let mut body = Body::new();
            for (d, line) in &code[1..code.len() - 2] {
                body.push_in(d - depth, line.clone());
            }
            let params: String = values
                .iter()
                .map(|(n, _)| format!(" (param ${n} (ref null any))"))
                .chain(numbers.iter().map(|(n, _)| format!(" (param ${n} i32)")))
                .collect();
            let given: String = (0..values.len())
                .map(|i| format!(" (struct.get $ERROR {} (local.get $e))", i + 2))
                .chain(
                    numbers
                        .iter()
                        .map(|_| " (struct.get $ERROR 5 (local.get $e))".to_string()),
                )
                .collect();
            says.push(Func {
                signature: format!("(func $say{k}{params}"),
                locals: vec![given], // moved out below: the call, not a local
                body,
            });
        }
    }
    // $say_error: print an error's `Class: message`.
    let mut b = Body::new();
    for (k, say) in says.iter_mut().enumerate() {
        let given = say.locals.pop().unwrap_or_default();
        b.push(format!(
            "(if (i32.eq (struct.get $ERROR 1 (local.get $e)) (i32.const {k})) (then (call $say{k}{given}) (return)))"
        ));
    }
    module.funcs.extend(says);
    module.funcs.push(Func {
        signature: "(func $say_error (param $e (ref $ERROR))".into(),
        locals: vec![],
        body: b,
    });
    // $uncaught: nothing caught it, so print it and stop, as at any error in
    // a program without `try`.
    let mut b = Body::new();
    b.push("(call $write_char (i32.const 10))");
    b.push("(call $say_error (local.get $e))");
    b.push("(call $write_char (i32.const 10))");
    b.push("unreachable");
    module.funcs.push(Func {
        signature: "(func $uncaught (param $e (ref $ERROR))".into(),
        locals: vec![],
        body: b,
    });
    // Where the host comes in, an error can't go out.
    for f in &mut module.funcs {
        let result = if f.signature.contains("(export \"_start\")") {
            " (result i32)"
        } else if f.signature.contains("(export \"__dispatch\")") {
            ""
        } else {
            continue;
        };
        let body = std::mem::take(&mut f.body);
        f.body.push("(block $caught (result (ref $ERROR))");
        f.body.append(tried(body, result, "", 1), 0);
        f.body.push_in(1, "return)");
        f.body.push("call $uncaught");
        if !result.is_empty() {
            f.body.push("unreachable");
        }
    }
    if shows_text {
        error_text(module, empty);
    }
}

/// The class of a message's error, as an instruction: from its text, or for
/// the program's own `raise` from `$raise_user`'s parameter.
fn class_of(msg: &Msg) -> String {
    if msg.key == messages::RAISED.key {
        return "(local.get $class)".into();
    }
    let name = msg.text.split(':').next().unwrap_or("");
    let n = messages::class_number(name)
        .unwrap_or_else(|| panic!("{}: an error `except` can't name", msg.key));
    format!("(i32.const {n})")
}

/// `$error_text`: what `print(e)` shows, as a string. The functions that write
/// to the host write to `$sink` instead while there is one.
fn error_text(module: &mut Module, empty: &str) {
    const WRITERS: [(&str, &str, &str); 4] = [
        (
            "write_char",
            "i32",
            "(call $js_fromCharCode (local.get $v))",
        ),
        ("write_str", "externref", "(local.get $v)"),
        (
            "write_i32",
            "i32",
            "(call $unwrap (call $to_str (call $box (local.get $v))))",
        ),
        ("write_f64", "f64", "(call $fmt_f64 (local.get $v))"),
    ];
    for (name, ty, text) in WRITERS {
        let (from, to) = (format!("(func ${name} "), format!("(func $host_{name} "));
        let imp = module
            .imports
            .iter_mut()
            .find(|i| i.contains(&from))
            .unwrap_or_else(|| panic!("no import {name}"));
        *imp = imp.replace(&from, &to);
        let mut b = Body::new();
        b.push("(if (ref.is_null (global.get $sink))");
        b.push_in(1, format!("(then (call $host_{name} (local.get $v)))"));
        b.push_in(
            1,
            format!("(else (global.set $sink (call $js_concat (global.get $sink) {text}))))"),
        );
        module.funcs.push(Func {
            signature: format!("(func ${name} (param $v {ty})"),
            locals: vec![],
            body: b,
        });
    }
    module
        .globals
        .push("(global $sink (mut externref) (ref.null extern))".into());
    // Making the text can itself raise (a `__repr__` of the program's): the
    // sink must not stay behind.
    let mut say = Body::new();
    say.push("(call $say_error (local.get $e))");
    let mut b = Body::new();
    b.push("(local.set $was (global.get $sink))");
    b.push(format!("(global.set $sink (call $unwrap {empty}))"));
    b.push("(block $said");
    b.push_in(1, "(block $caught (result (ref $ERROR))");
    b.append(tried(say, "", "", 2), 0);
    b.push_in(2, "(br $said))");
    b.push_in(1, "(global.set $sink (local.get $was))");
    b.push_in(1, "(throw $error))");
    b.push("(local.set $text (global.get $sink))");
    b.push("(global.set $sink (local.get $was))");
    // `Class: message`: from after the first ": ", or nothing.
    b.push("(local.set $n (call $js_length (local.get $text)))");
    b.push("(block $found (loop $next");
    b.push_in(1, "(br_if $found (i32.ge_u (local.get $i) (local.get $n)))");
    b.push_in(
        1,
        "(br_if $found (i32.eq (call $js_charCodeAt (local.get $text) (local.get $i)) (i32.const 58)))",
    );
    b.push_in(1, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(1, "(br $next)))");
    b.push(format!(
        "(if (i32.ge_u (i32.add (local.get $i) (i32.const 2)) (local.get $n)) (then (return {empty})))"
    ));
    b.push(
        "(struct.new $JSSTR (call $js_substring (local.get $text) (i32.add (local.get $i) (i32.const 2)) (local.get $n)))",
    );
    module.funcs.push(Func {
        signature: "(func $error_text (param $e (ref $ERROR)) (result (ref null any))".into(),
        locals: vec![
            "(local $was externref)".into(),
            "(local $text externref)".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
        ],
        body: b,
    });
}
