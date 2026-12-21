//! Native code that passes an error out of a function.
//!
//! A runtime or program function that fails returns 0 and leaves an error
//! current (`runtime/src/lib.rs`, "errors"). This pass takes a finished LLVM
//! function and adds what follows from that: after each call that can fail, a
//! check; and one exit, `err`, that releases everything the function still
//! holds and returns 0 itself.
//!
//! **What it holds** is found from the text, not from the ~130 places that
//! emit a call. [`effect`] says for each callee which arguments it takes over
//! and whether its result is ours. A value we hold lives in a slot of its own,
//! filled when it becomes ours and emptied when it is handed on, so the exit
//! can release every slot without knowing how it was reached: an empty one is
//! 0, and releasing 0 does nothing. LLVM turns the slots into registers and
//! drops the ones that can't matter.
//!
//! A value handed on from a variable or another slot empties that one. So a
//! loop variable released just before a call that fails is not released twice.
//!
//! A `try` body is a region, between two marks the emitter leaves as comments:
//! `; try 3` and `; end 3 catch4`. A call that fails in it goes to the region's
//! own exit, which releases what the region took and goes on to `catch4`. The
//! function's variables stay: the handler reads them.
//!
//! Only functions an error can come back to need this: those that code in a
//! `try` can reach ([`reached`]), and in the others the `try` bodies themselves
//! (docs/EXCEPTIONS.md, "How native carries an error out").

use std::collections::{HashMap, HashSet};

use crate::ast::{Expr, ExprKind, Stmt, StmtKind};

/// What the pass must know about the program's own functions.
#[derive(Default)]
pub(crate) struct Program {
    /// Per function, which parameters stay the caller's.
    pub borrows: HashMap<String, Vec<bool>>,
    /// Functions that return a raw int, so 0 is an answer and not an error.
    pub raw_int: HashSet<String>,
    /// For tests: before each call that can fail, ask the host whether this
    /// one should (`tools/native_run.sh`, P2W_INJECT).
    pub inject: bool,
    /// The functions and methods code in a `try` can reach, by name; `None`
    /// for all of them.
    pub reached: Option<HashSet<String>>,
}

impl Program {
    /// Can an error come back to all of this function, not only its `try`s?
    pub fn reaches(&self, name: &str) -> bool {
        self.inject || self.reached.as_ref().is_none_or(|r| r.contains(name))
    }
}

/// The functions and methods (by their own names, whatever the class) that
/// code in a `try` body can call, directly or not. `None` if there is no `try`.
///
/// The runtime calls the special methods by itself, for `a + b` or `print(a)`,
/// so they all count.
pub(crate) fn reached(program: &[Stmt]) -> Option<HashSet<String>> {
    let mut bodies: HashMap<&str, Vec<&[Stmt]>> = HashMap::new();
    let mut tries: Vec<&[Stmt]> = Vec::new();
    crate::roles::each_stmt(program, &mut |s| match &s.kind {
        StmtKind::Def { name, body, .. } => bodies.entry(name).or_default().push(body),
        StmtKind::ClassDef { methods, .. } => {
            for m in methods {
                bodies.entry(&m.name).or_default().push(&m.body);
            }
        }
        StmtKind::Try { body, .. } | StmtKind::TryFinally { body, .. } => tries.push(body),
        _ => {}
    });
    if tries.is_empty() {
        return None;
    }
    fn names(e: &Expr, out: &mut Vec<String>) {
        if let ExprKind::Call(n, _) | ExprKind::Name(n) | ExprKind::MethodCall(_, n, _) = &e.kind {
            out.push(n.clone());
        }
        crate::lint::each_child_expr(e, &mut |c| names(c, out));
    }
    let mut next: Vec<String> = bodies
        .keys()
        .filter(|n| n.starts_with("__"))
        .map(|n| n.to_string())
        .collect();
    let called = |body: &[Stmt], next: &mut Vec<String>| {
        crate::roles::for_each_stmt(body, &mut |s| {
            crate::lint::stmt_exprs(s, &mut |e| names(e, next));
        });
    };
    for t in tries {
        called(t, &mut next);
    }
    let mut out = HashSet::new();
    while let Some(n) = next.pop() {
        if let Some(found) = bodies.get(n.as_str())
            && out.insert(n)
        {
            for body in found {
                called(body, &mut next);
            }
        }
    }
    Some(out)
}

/// What [`unwind`] must know about one function.
#[derive(Default)]
pub(crate) struct Frame {
    /// The slots of the variables it releases when it returns.
    pub variables: Vec<String>,
    /// Where it keeps errors (`p2w_error_save`).
    pub saved: Vec<String>,
    /// The parameters it was handed.
    pub owned: Vec<String>,
    /// Can an error come back only to its `try` bodies?
    pub only_tries: bool,
}

/// A `try` body being read.
struct Region {
    /// Where a failed call in it goes.
    exit: String,
    /// How many slots and carriers there were before it.
    slots: usize,
    carriers: usize,
}

/// What a call does with ownership, and whether it can fail.
struct Effect {
    /// Per argument: does the callee take it over, whether or not it fails?
    takes: Vec<bool>,
    /// The result is a value we then hold.
    gives: bool,
    fails: Fails,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fails {
    Never,
    /// Returns 0, which is no value's word.
    Zero,
    /// Its result can't say so (a raw number, or none): look at the error.
    Ask,
}

/// The effect of calling `name` with `n` arguments, returning `ret`.
fn effect(name: &str, ret: &str, n: usize, program: &Program) -> Effect {
    use Fails::{Ask, Never, Zero};
    let these = |taken: &[usize]| (0..n).map(|i| taken.contains(&i)).collect();
    let made = |takes, gives, fails| Effect {
        takes,
        gives,
        fails,
    };
    // A method, or the generated choice between methods, takes every argument.
    if name.starts_with("m_") || name.starts_with("dyn_") {
        return made(vec![true; n], true, Zero);
    }
    if let Some(f) = name.strip_prefix("u_") {
        let kept = program.borrows.get(f);
        let takes = (0..n)
            .map(|i| !kept.and_then(|k| k.get(i)).copied().unwrap_or(false))
            .collect();
        return if ret == "i32" && !program.raw_int.contains(f) {
            made(takes, true, Zero)
        } else {
            made(takes, false, Ask)
        };
    }
    let Some(f) = name.strip_prefix("p2w_") else {
        return made(these(&[]), false, Never); // LLVM's own: overflow arithmetic
    };
    let (taken, gives, fails): (&[usize], bool, Fails) = match f {
        // Make a value; can't fail.
        "int" | "float" | "bool" | "none" | "str" | "list_new" | "dict_new" | "set_new"
        | "tuple_new" | "iarray_new" | "farray_new" | "obj_new" | "random" | "not"
        | "range_list" => (&[], true, Never),
        // Take a fresh list or set and give the same object back, frozen.
        "freeze" | "frozenset" => (&[0], true, Never),
        // Answer a question, or do something that can't fail. `slot_peek`'s
        // value is borrowed from the object, and its 0 means "not set".
        "try_enter" | "try_leave" | "error_class" | "error_clear" | "error_save" | "error_drop"
        | "truthy" | "iter_has" | "unique" | "can_reuse_list" | "can_reuse_iarray"
        | "can_reuse_farray" | "class_id" | "isinstance_builtin" | "str_eq_lit" | "write_char"
        | "rnd_init" | "overflow" | "slot_peek" | "iarray_push" | "farray_push" => {
            (&[], false, Never)
        }
        "unbox_int" | "iarray_get" => (&[], false, Ask), // a raw number
        "list_append" => (&[1], true, Zero),
        "inplace" => (&[1], true, Zero),
        // Sorts a list it only borrows, and gives back the same one.
        "sorted_by_key" => (&[], false, Zero),
        "setindex" => (&[1, 2], false, Ask),
        "setattr" | "slot_set" => (&[2], false, Ask),
        "method1" => (&[3], true, Zero),
        "method2" => (&[3, 4], true, Zero),
        "file_exit" => (&[1, 2, 3], true, Zero),
        // `add_assign` and its kind take over a variable's old value only if
        // they succeed, and the new value is stored in its place: after
        // `s = s + x` fails, `s` is as it was. Nothing to empty here.
        // A host's own number functions return raw numbers.
        _ if f.starts_with("robot_") || f.starts_with("host_pointer") => (&[], false, Ask),
        _ if ret == "i32" => (&[], true, Zero),
        _ => (&[], false, Ask),
    };
    made(these(taken), gives, fails)
}

/// A call in a line of IR: `%t3 = call i32 @f(i32 %t1, i32 7)`.
struct Call<'a> {
    result: Option<&'a str>,
    ret: &'a str,
    name: &'a str,
    args: Vec<&'a str>,
}

fn parse_call(line: &str) -> Option<Call<'_>> {
    let s = line.trim();
    let (result, s) = match s.split_once(" = ") {
        Some((r, rest)) if r.starts_with('%') => (Some(r), rest),
        _ => (None, s),
    };
    let s = s.strip_prefix("call ")?;
    let at = s.find('@')?;
    let open = at + s[at..].find('(')?;
    let close = s.rfind(')')?;
    let args = s[open + 1..close]
        .split(", ")
        .filter(|a| !a.is_empty())
        .map(|a| a.rsplit(' ').next().unwrap_or(a))
        .collect();
    Some(Call {
        result,
        ret: s[..at].trim(),
        name: &s[at + 1..open],
        args,
    })
}

/// Where a value we hold is kept, so that handing it on can empty the place.
struct Holding {
    /// Temporary -> the slots that hold it, newest last (a value retained
    /// twice is held twice).
    of: HashMap<String, Vec<String>>,
    /// Temporary -> the slot it was last handed on from. When each branch of an
    /// `if` releases the same value, each must empty its place.
    last: HashMap<String, String>,
    /// Every slot made, for the exit to release.
    slots: Vec<String>,
}

impl Holding {
    /// We hold `temp` from here: the line that says so.
    fn take(&mut self, temp: &str) -> String {
        let slot = format!("%held{}", self.slots.len());
        self.of.entry(temp.into()).or_default().push(slot.clone());
        self.slots.push(slot.clone());
        format!("  store i32 {temp}, ptr {slot}\n")
    }
    /// `temp` is handed on: the line that empties its place, if it had one.
    fn give(&mut self, temp: &str) -> String {
        if let Some(slot) = self.of.get_mut(temp).and_then(Vec::pop) {
            self.last.insert(temp.into(), slot);
        }
        match self.last.get(temp) {
            Some(slot) => format!("  store i32 0, ptr {slot}\n"),
            None => String::new(),
        }
    }
}

/// Add the checks and the exits to one function, `def` (its whole text).
pub(crate) fn unwind(def: &str, frame: &Frame, program: &Program) -> String {
    let Frame {
        variables,
        saved,
        owned,
        only_tries,
    } = frame;
    let mut regions: Vec<Region> = Vec::new();
    let mut loads = 0usize;
    // Did any check outside a `try` need the function's own exit?
    let mut leaves = false;
    // Is there a `try` body? Then its marks must go, checks or not.
    let mut tried = false;
    let mut held = Holding {
        of: HashMap::new(),
        last: HashMap::new(),
        slots: Vec::new(),
    };
    let mut out = String::new();
    let mut checks = 0usize;
    // Slots the function made itself to carry a value between blocks
    // (`and`/`or`, the conditional expression): they hold what is stored.
    let variable = |p: &str| variables.iter().any(|v| v == p);
    let mut carriers: Vec<String> = Vec::new();
    // Module variables, under the name they have in this function. They outlive
    // it, so the exit leaves them alone, but a released one is emptied too.
    let mut globals: Vec<&str> = Vec::new();
    let mut ret_type = "i32";
    let mut lines = def.lines();
    for line in lines.by_ref() {
        let s = line.trim();
        if let Some(rest) = line.strip_prefix("define ") {
            ret_type = rest.split(' ').next().unwrap_or("i32");
        }
        if let Some(n) = s.strip_prefix("; try ") {
            tried = true;
            regions.push(Region {
                exit: format!("tried{n}"),
                slots: held.slots.len(),
                carriers: carriers.len(),
            });
            continue;
        }
        if let Some((_, catch)) = s.strip_prefix("; end ").and_then(|r| r.split_once(' '))
            && let Some(r) = regions.pop()
        {
            out.push_str(&format!("{}:\n", r.exit));
            for p in held.slots[r.slots..].iter().chain(&carriers[r.carriers..]) {
                out.push_str(&format!(
                    "  %gone{loads} = load i32, ptr {p}\n  store i32 0, ptr {p}\n  \
                     call void @p2w_release(i32 %gone{loads})\n"
                ));
                loads += 1;
            }
            out.push_str(&format!("  br label %{catch}\n"));
            continue;
        }
        // An error can't come back here: raising one stops the program.
        if *only_tries && regions.is_empty() {
            if let Some((p, _)) = s.split_once(" = getelementptr i8, ptr @g_") {
                globals.push(p);
            }
            if s == "}" {
                break;
            }
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let exit = regions
            .last()
            .map_or("err", |r| r.exit.as_str())
            .to_string();
        if let Some(c) = parse_call(line) {
            match c.name {
                "p2w_retain" => {
                    out.push_str(line);
                    out.push('\n');
                    out.push_str(&held.take(c.args[0]));
                    continue;
                }
                "p2w_release" => {
                    // Empty first: the release itself can't fail, but nothing
                    // may be released twice.
                    out.push_str(&held.give(c.args[0]));
                    out.push_str(line);
                    out.push('\n');
                    continue;
                }
                _ => {}
            }
            let e = effect(c.name, c.ret, c.args.len(), program);
            let mut handed_over = Vec::new();
            for (a, taken) in c.args.iter().zip(&e.takes) {
                let emptied = if *taken { held.give(a) } else { String::new() };
                if !emptied.is_empty() {
                    out.push_str(&emptied);
                    handed_over.push(*a);
                }
            }
            if program.inject && e.fails != Fails::Never {
                // Fail as the callee would: what it took over, it releases.
                out.push_str(&format!(
                    "  %fail{checks} = call i1 @p2w_test_fails()\n  \
                     br i1 %fail{checks}, label %failing{checks}, label %calling{checks}\n\
                     failing{checks}:\n"
                ));
                for a in &handed_over {
                    out.push_str(&format!("  call void @p2w_release(i32 {a})\n"));
                }
                out.push_str(&format!(
                    "  call void @p2w_zero_div()\n  br label %{exit}\ncalling{checks}:\n"
                ));
            }
            out.push_str(line);
            out.push('\n');
            if e.fails != Fails::Never {
                let n = checks;
                checks += 1;
                leaves |= regions.is_empty();
                match (e.fails, c.result) {
                    (Fails::Zero, Some(r)) => {
                        out.push_str(&format!("  %bad{n} = icmp eq i32 {r}, 0\n"));
                    }
                    _ => out.push_str(&format!(
                        "  %now{n} = load i32, ptr @P2W_ERROR\n  %bad{n} = icmp ne i32 %now{n}, 0\n"
                    )),
                }
                out.push_str(&format!(
                    "  br i1 %bad{n}, label %{exit}, label %ok{n}\nok{n}:\n"
                ));
            }
            if e.gives
                && let Some(r) = c.result
            {
                out.push_str(&held.take(r));
            }
            continue;
        }
        // `store i32 %t, ptr %slot`: a value we hold moves into the slot.
        if let Some(rest) = s.strip_prefix("store i32 ")
            && let Some((v, p)) = rest.split_once(", ptr ")
            && held.of.get(v).is_some_and(|h| !h.is_empty())
        {
            out.push_str(line);
            out.push('\n');
            out.push_str(&held.give(v));
            if p.starts_with('%') && !p.starts_with("%v_") {
                // The value's place is now this slot, under either name.
                held.of.entry(v.into()).or_default().push(p.into());
                if !carriers.iter().any(|c| c == p) {
                    carriers.push(p.into());
                }
            }
            continue;
        }
        if let Some((p, _)) = s.split_once(" = getelementptr i8, ptr @g_") {
            globals.push(p);
        }
        // `%t = load i32, ptr %slot`: what the slot holds, under a new name.
        if let Some((t, p)) = s.split_once(" = load i32, ptr ") {
            let kept_there = variable(p) || globals.contains(&p) || carriers.iter().any(|c| c == p);
            if kept_there {
                held.of.entry(t.into()).or_default().push(p.into());
            }
        }
        // Returned: handed to the caller.
        if let Some(v) = s.strip_prefix("ret i32 ") {
            out.push_str(&held.give(v));
        }
        if s == "}" {
            break;
        }
        out.push_str(line);
        out.push('\n');
        if s == "entry:" {
            for p in owned {
                out.push_str(&held.take(p));
            }
        }
    }
    if checks == 0 && !tried {
        return def.to_string();
    }
    if leaves {
        function_exit(&mut out, ret_type, &held, &carriers, variables, saved);
    } else {
        out.push_str("}\n");
    }
    // The slots, empty from the start.
    let mut made = String::new();
    for s in &held.slots {
        made.push_str(&format!("  {s} = alloca i32\n  store i32 0, ptr {s}\n"));
    }
    let mut out = out.replacen("entry:\n", &format!("entry:\n{made}"), 1);
    for c in &carriers {
        let a = format!("  {c} = alloca i32\n");
        out = out.replacen(&a, &format!("{a}  store i32 0, ptr {c}\n"), 1);
    }
    out
}

/// The exit: everything still held, then the variables.
fn function_exit(
    out: &mut String,
    ret_type: &str,
    held: &Holding,
    carriers: &[String],
    variables: &[String],
    saved: &[String],
) {
    let zero = if ret_type == "double" { "0.0" } else { "0" };
    out.push_str("err:\n");
    for (n, p) in held
        .slots
        .iter()
        .chain(carriers)
        .chain(variables)
        .enumerate()
    {
        out.push_str(&format!(
            "  %left{n} = load i32, ptr {p}\n  call void @p2w_release(i32 %left{n})\n"
        ));
    }
    for s in saved {
        out.push_str(&format!("  call void @p2w_error_drop(ptr {s})\n"));
    }
    if ret_type == "void" {
        out.push_str("  ret void\n}\n");
    } else {
        out.push_str(&format!("  ret {ret_type} {zero}\n}}\n"));
    }
}

/// The same for the functions generated beside the program's: the choice
/// between methods, and what the runtime calls to reach one. `defs` is their
/// text, one after another.
pub(crate) fn unwind_generated(defs: &str, program: &Program) -> String {
    let mut out = String::new();
    for def in defs.split_inclusive("\n}\n") {
        // The blank lines after the last one.
        if !def.contains("define ") {
            out.push_str(def);
            continue;
        }
        // The choice between methods is handed every argument; the others
        // only borrow theirs.
        let owned: Vec<String> = match def.split_once("@dyn_") {
            Some((_, rest)) => rest[rest.find('(').unwrap_or(0)..]
                .lines()
                .next()
                .unwrap_or("")
                .split(['(', ')', ','])
                .filter_map(|p| p.trim().strip_prefix("i32 "))
                .map(str::to_string)
                .collect(),
            None => Vec::new(),
        };
        let frame = Frame {
            owned,
            ..Frame::default()
        };
        out.push_str(&unwind(def, &frame, program));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(body: &str, variables: &[&str]) -> String {
        let vars: Vec<String> = variables.iter().map(|v| v.to_string()).collect();
        unwind(
            &format!("define i32 @u_f(i32 %a0) {{\nentry:\n{body}}}\n"),
            &Frame {
                variables: vars,
                ..Frame::default()
            },
            &Program::default(),
        )
    }

    /// `f(a) + g(b)`: when the second call fails, the first result is held.
    #[test]
    fn a_held_result_is_in_a_slot_when_the_next_call_can_fail() {
        let out = run(
            "  %t0 = call i32 @u_g(i32 %a0)\n  %t1 = call i32 @u_h(i32 %a0)\n  \
             %t2 = call i32 @p2w_add(i32 %t0, i32 %t1)\n  call void @p2w_release(i32 %t0)\n  \
             call void @p2w_release(i32 %t1)\n  ret i32 %t2\n",
            &[],
        );
        let at = |s: &str| out.find(s).unwrap_or_else(|| panic!("no {s:?} in\n{out}"));
        // Held from the moment g's result is known to be good...
        assert!(at("store i32 %t0, ptr %held0") < at("%t1 = call i32 @u_h"));
        // ...until it is released.
        assert!(
            at("%t2 = call i32 @p2w_add")
                < at("store i32 0, ptr %held0\n  call void @p2w_release(i32 %t0)")
        );
        // The exit releases all three places and returns 0.
        let exit = &out[at("err:")..];
        assert_eq!(exit.matches("call void @p2w_release").count(), 3, "{out}");
        assert!(exit.ends_with("  ret i32 0\n}\n"), "{out}");
    }

    /// A variable released just before a call that fails is emptied first.
    #[test]
    fn a_released_variable_is_emptied() {
        let out = run(
            "  %v_x = alloca i32\n  store i32 0, ptr %v_x\n  %t0 = load i32, ptr %v_x\n  \
             call void @p2w_release(i32 %t0)\n  %t1 = call i32 @p2w_iter_next(i32 %a0)\n  \
             store i32 %t1, ptr %v_x\n  ret i32 0\n",
            &["%v_x"],
        );
        let (empty, next) = (
            out.find("store i32 0, ptr %v_x\n  call void @p2w_release(i32 %t0)"),
            out.find("@p2w_iter_next"),
        );
        assert!(empty.is_some() && empty < next, "{out}");
    }

    /// An argument the callee takes over is not ours when it fails.
    #[test]
    fn an_argument_handed_over_is_let_go_before_the_call() {
        let out = run(
            "  %t0 = call i32 @p2w_str(ptr @s, i32 1)\n  \
             %t1 = call i32 @p2w_method1(i32 %a0, ptr @n, i32 6, i32 %t0)\n  ret i32 %t1\n",
            &[],
        );
        assert!(
            out.contains("store i32 0, ptr %held0\n  %t1 = call i32 @p2w_method1"),
            "{out}"
        );
    }

    /// A module variable is not the function's to release on the way out.
    #[test]
    fn the_exit_leaves_module_variables_alone() {
        let out = run(
            "  %v_g = getelementptr i8, ptr @g_g, i64 0\n  %t0 = call i32 @p2w_list_new()\n  \
             store i32 %t0, ptr %v_g\n  %t1 = call i32 @u_h(i32 %a0)\n  ret i32 %t1\n",
            &[],
        );
        let exit = &out[out.find("err:").expect("an exit")..];
        assert!(!exit.contains("%v_g"), "{out}");
    }

    /// Each branch releases the value, so each empties its place.
    #[test]
    fn both_branches_empty_what_they_release() {
        let out = run(
            "  %t0 = call i32 @u_g(i32 %a0)\n  br i1 %c, label %a, label %b\na:\n  \
             call void @p2w_release(i32 %t0)\n  br label %end\nb:\n  \
             call void @p2w_release(i32 %t0)\n  br label %end\nend:\n  ret i32 1\n",
            &[],
        );
        let emptied = "store i32 0, ptr %held0\n  call void @p2w_release(i32 %t0)";
        assert_eq!(out.matches(emptied).count(), 2, "{out}");
    }

    #[test]
    fn a_function_with_nothing_that_can_fail_is_unchanged() {
        let def =
            "define i32 @u_f() {\nentry:\n  %t0 = call i32 @p2w_int(i32 1)\n  ret i32 %t0\n}\n";
        assert_eq!(unwind(def, &Frame::default(), &Program::default()), def);
    }
}
