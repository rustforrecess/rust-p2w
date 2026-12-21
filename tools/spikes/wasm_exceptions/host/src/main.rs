//! Runs errors.wasm under wasmtime with `p2w run`'s settings (fuel on) plus
//! Wasm exceptions, once per garbage collector. See ../errors.wat.

use std::time::Instant;
use wasmtime::{Caller, Collector, Config, Engine, Linker, Module, Store};

/// Export, what it prints, and whether it must stop with an error.
const CASES: &[(&str, &[i32], bool)] = &[
    ("no_error", &[8], false),
    ("through_calls", &[42, 3], false),
    ("no_match_goes_outward", &[1], false),
    ("finally_then_outward", &[10, 3], false),
    ("uncaught", &[10, 5], true),
    ("trap_passes", &[], true),
    ("division_trap_passes", &[], true),
    ("deep_recursion_passes", &[], true),
    ("host_failure_passes", &[], true),
    ("out_of_fuel_passes", &[], true),
];

fn main() -> wasmtime::Result<()> {
    let path = std::env::args().nth(1).expect("errors.wasm");
    let mut bad = 0;
    for collector in [Collector::DeferredReferenceCounting, Collector::Null] {
        println!("collector: {collector:?}");
        let mut config = Config::new();
        config.wasm_gc(true);
        config.wasm_function_references(true);
        config.wasm_exceptions(true);
        config.consume_fuel(true);
        config.collector(collector);
        let engine = Engine::new(&config)?;
        let module = Module::from_file(&engine, &path)?;
        let mut linker: Linker<Vec<i32>> = Linker::new(&engine);
        linker.func_wrap("env", "print", |mut c: Caller<'_, Vec<i32>>, n: i32| {
            c.data_mut().push(n);
        })?;
        linker.func_wrap("env", "host_fails", || -> wasmtime::Result<()> {
            Err(wasmtime::Error::msg("the host failed"))
        })?;

        for (name, prints, stops) in CASES {
            let mut store = Store::new(&engine, Vec::new());
            store.set_fuel(50_000_000)?;
            let instance = linker.instantiate(&mut store, &module)?;
            let f = instance.get_typed_func::<(), ()>(&mut store, name)?;
            let result = f.call(&mut store, ());
            let ok = store.data() == prints && result.is_err() == *stops;
            bad += i32::from(!ok);
            let why = result.err().map_or(String::new(), |e| {
                format!(" ({})", e.root_cause().to_string().lines().next().unwrap_or(""))
            });
            println!("  {} {name}: {:?}{why}", if ok { "ok  " } else { "FAIL" }, store.data());
        }
        for (name, n) in [("time_plain", 10_000_000), ("time_try", 10_000_000), ("time_raise", 1_000_000)] {
            let mut store = Store::new(&engine, Vec::new());
            store.set_fuel(u64::MAX)?;
            let instance = linker.instantiate(&mut store, &module)?;
            let f = instance.get_typed_func::<i32, ()>(&mut store, name)?;
            f.call(&mut store, 1000)?;
            let before = store.get_fuel()?;
            let start = Instant::now();
            let result = f.call(&mut store, n);
            let each = start.elapsed().as_nanos() as f64 / f64::from(n);
            let fuel = (before - store.get_fuel()?) as f64 / f64::from(n);
            match result {
                Ok(()) => println!("  {name}: {each:.1} ns, {fuel:.1} fuel each"),
                Err(e) => println!("  {name}: stopped: {}", e.root_cause()),
            }
        }
    }
    std::process::exit(i32::from(bad > 0));
}
