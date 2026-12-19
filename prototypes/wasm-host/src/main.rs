#![forbid(unsafe_code)]

use std::io::{self, Write};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

// (module (memory (export "memory") 1) (func (export "probe") (result i32) i32.const 42))
const GUEST: &[u8] = b"\0asm\x01\0\0\0\x01\x05\x01\x60\0\x01\x7f\x03\x02\x01\0\x05\x03\x01\0\x01\x07\x12\x02\x06memory\x02\0\x05probe\0\0\x0a\x06\x01\x04\0\x41\x2a\x0b";

fn checkpoint(name: &str) -> Result<()> {
    println!("{name}");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    if line.trim_end() != "continue" {
        return Err("measurement controller disconnected".into());
    }
    Ok(())
}

#[cfg(feature = "runtime")]
mod host {
    use super::{Result, checkpoint};
    use std::hint::black_box;
    use wasmtime::{Engine, Instance, Module, Store, StoreLimitsBuilder};

    fn sample(engine: &Engine, module: &Module) -> Result<()> {
        const PAGE: usize = 65_536;
        let limits = StoreLimitsBuilder::new()
            .instances(1)
            .memories(1)
            .memory_size(PAGE)
            .build();
        let mut store = Store::new(engine, limits);
        store.limiter(|limits| limits);
        checkpoint("before")?;
        let instance = Instance::new(&mut store, module, &[])?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or("missing guest memory")?;
        let probe = instance.get_typed_func::<(), i32>(&mut store, "probe")?;
        if probe.call(&mut store, ())? != 42 || memory.data_size(&store) != PAGE {
            return Err("unexpected guest result or memory size".into());
        }
        memory.data_mut(&mut store).fill(1);
        black_box(memory.data(&store));
        checkpoint("resident")?;
        // Check the host limiter after measuring the live instance so that
        // error formatting and the failed allocation do not enter the sample.
        if memory.grow(&mut store, 1).is_ok() || memory.data_size(&store) != PAGE {
            return Err("guest memory exceeded its one-page budget".into());
        }
        Ok(())
    }

    pub(super) fn run(measure: bool) -> Result<()> {
        let engine = Engine::default();
        // Retain the same AOT loader and instantiation code in both size probes.
        // Only the official CLI invokes the AOT loader on its own artifact.
        let loader: unsafe fn(&Engine, &'static [u8]) -> wasmtime::Result<Module> =
            Module::deserialize;
        black_box(loader);
        black_box(sample as fn(&Engine, &Module) -> Result<()>);
        #[cfg(feature = "compiler")]
        if measure {
            let module = Module::from_binary(&engine, super::GUEST)?;
            return sample(&engine, &module);
        }
        black_box(engine);
        if measure {
            return Err("memory sampling requires the compiler variant".into());
        }
        Ok(())
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let command = args.next();
    if args.next().is_some() {
        return Err("unexpected extra argument".into());
    }
    match command.as_deref() {
        Some("fixture") => {
            for byte in GUEST {
                print!("{byte:02x}");
            }
            println!();
            Ok(())
        }
        #[cfg(feature = "runtime")]
        Some("size") => host::run(false),
        #[cfg(feature = "runtime")]
        Some("memory") => host::run(true),
        #[cfg(not(feature = "runtime"))]
        Some("size") => Ok(()),
        // Keep the controller and its I/O in the baseline executable as well.
        Some("control") => {
            checkpoint("before")?;
            checkpoint("resident")
        }
        _ => Err("expected fixture, size, control or memory".into()),
    }
}
