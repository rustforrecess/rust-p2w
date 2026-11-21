// Spike host: wasmtime 50 with component-model async. Implements
// p2w:spike/net as CONCURRENT host functions that really wait (a timer
// stands in for the network), then calls each component's exports.
use std::time::{Duration, Instant};
use wasmtime::component::{Component, Linker, StreamReader};
use wasmtime::{Config, Engine, Store};

#[tokio::main(flavor = "current_thread")]
async fn main() -> wasmtime::Result<()> {
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    let engine = Engine::new(&config)?;

    let mut linker: Linker<()> = Linker::new(&engine);
    let mut net = linker.instance("p2w:spike/net")?;
    net.func_wrap_concurrent("get", |_acc, (url,): (String,)| {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            let r: Result<String, u32> = Ok(format!("lunch=tacos (from {url})"));
            Ok((r,))
        })
    })?;
    net.func_wrap_concurrent("body", |acc, ()| {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let bytes = b"{\"lunch\": \"tacos\", \"bus\": \"late\", \"temp\": 4} -- a body longer than one 64-byte read".to_vec();
            let s = acc.with(|mut a| StreamReader::<u8>::new(&mut a, bytes))?;
            Ok((s,))
        })
    })?;

    let args: Vec<String> = std::env::args().skip(1).collect();
    for path in &args {
        let component = Component::from_file(&engine, path)?;
        for export in ["run", "run-async", "run-blocking"] {
            let file = std::path::Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy();
            if file.contains("comp_sync") && export == "run-async" {
                continue; // component A's run-async is a placeholder
            }
            let mut store = Store::new(&engine, ());
            let instance = linker.instantiate_async(&mut store, &component).await?;
            let f = instance.get_typed_func::<(), (String,)>(&mut store, export)?;
            let t = Instant::now();
            let r = f.call_async(&mut store, ()).await;
            match r {
                Ok((s,)) => println!("{path} {export}: OK in {:?}: {s}", t.elapsed()),
                Err(e) => println!("{path} {export}: ERROR: {e:?}"),
            }
        }
    }
    Ok(())
}
