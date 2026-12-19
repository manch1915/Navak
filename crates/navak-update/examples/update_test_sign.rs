//! Test keys and signatures for the installer's smoke test; never a release key.
//!
//! - `update_test_sign keygen <dir>` writes `<dir>\test.key` (secret) and `<dir>\test.pub`
//!   (the `minisign.pub` base64 line), and prints the public line.
//! - `update_test_sign sign <key file> <file>` writes `<file>.minisig`.
//!
//! Built only with the `testing` feature:
//! `cargo run -p navak-update --features testing --example update_test_sign -- keygen <dir>`.

use std::path::PathBuf;
use std::process::ExitCode;

use navak_update::testing::TestKey;

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("update_test_sign: {message}");
            ExitCode::from(2)
        }
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    match args.as_slice() {
        [command, dir] if command == "keygen" => {
            let dir = PathBuf::from(dir);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let key = TestKey::generate().map_err(|e| e.to_string())?;
            std::fs::write(dir.join("test.key"), key.to_bytes()).map_err(|e| e.to_string())?;
            let public = key.public_base64();
            std::fs::write(dir.join("test.pub"), &public).map_err(|e| e.to_string())?;
            println!("{public}");
            Ok(())
        }
        [command, key, file] if command == "sign" => {
            let bytes = std::fs::read(key).map_err(|e| e.to_string())?;
            let key = TestKey::from_bytes(&bytes).map_err(|e| e.to_string())?;
            let data = std::fs::read(file).map_err(|e| e.to_string())?;
            std::fs::write(format!("{file}.minisig"), key.sign(&data))
                .map_err(|e| e.to_string())?;
            Ok(())
        }
        _ => Err("usage: keygen <dir> | sign <key file> <file>".to_owned()),
    }
}
