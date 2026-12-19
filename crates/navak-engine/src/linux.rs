//! Foreground diagnostics service for Linux and macOS. Its socket carries no owner authority.
mod endpoint;
mod protocol;

use navak_core::paths::Paths;
use std::io;
use std::process::ExitCode;
use std::time::Instant;
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinSet;

#[derive(Debug)]
enum Error {
    AlreadyRunning,
    Io(io::Error),
}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub(super) fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [arg] if arg == "--version" => {
            println!("navak-engine {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        [arg] if arg == "--help" || arg == "-h" => {
            println!("usage: navak-engine [--foreground | --version]");
            return ExitCode::SUCCESS;
        }
        [] => {}
        [arg] if arg == "--foreground" => {}
        // The CLI has already disconnected the standard streams. Detach here,
        // before starting Tokio, so no Rust callback is needed between fork and exec.
        #[cfg(target_os = "linux")]
        [arg] if arg == "--detached" => {
            if let Err(error) = rustix::process::setsid() {
                eprintln!("navak-engine: could not detach from the terminal: {error}");
                return ExitCode::FAILURE;
            }
        }
        _ => {
            eprintln!("usage: navak-engine [--foreground | --version]");
            return ExitCode::from(2);
        }
    }
    let paths = match Paths::from_env() {
        Ok(paths) => paths,
        Err(e) => {
            eprintln!("navak-engine: {e}");
            return ExitCode::FAILURE;
        }
    };
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    match runtime
        .map_err(Error::Io)
        .and_then(|rt| rt.block_on(serve(paths)))
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(Error::AlreadyRunning) => {
            eprintln!("navak-engine: another engine owns the data directory or socket address");
            ExitCode::from(3)
        }
        Err(Error::Io(e)) => {
            eprintln!("navak-engine: {e}");
            ExitCode::FAILURE
        }
    }
}
async fn serve(paths: Paths) -> Result<(), Error> {
    let since = Instant::now();
    let uid = rustix::process::geteuid().as_raw();
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let endpoint = endpoint::Endpoint::bind(&paths, uid).await?;
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _=term.recv()=>break,
            _=interrupt.recv()=>break,
            Some(_)=connections.join_next(),if !connections.is_empty()=>{},
            connected=endpoint.listener.accept(), if connections.len()<8=>{
                let (stream,_)=connected?;
                if stream.peer_cred().is_ok_and(|peer|peer.uid()==uid){
                    connections.spawn(protocol::connection(stream,since,paths.data_dir().join("navak.db")));
                }
            }
        }
    }
    connections.shutdown().await;
    Ok(())
}
