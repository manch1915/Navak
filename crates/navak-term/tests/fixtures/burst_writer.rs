//! Copies the benchmark file to the pseudoconsole in 25 KiB writes.

use std::fs::File;
use std::io::{self, Read as _, Write as _};

fn main() -> io::Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let mut file = File::open(path)?;
    let mut output = io::stdout().lock();
    let mut block = [0_u8; 25 * 1024];
    loop {
        let size = file.read(&mut block)?;
        if size == 0 {
            return output.flush();
        }
        output.write_all(&block[..size])?;
    }
}
