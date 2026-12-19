//! An HTTP counter bound to an OS-assigned loopback port for this run only.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, ensure};
use serde_json::{Value, json};

#[derive(Default)]
struct Observed {
    connections: usize,
    paths: BTreeSet<String>,
    failure: Option<String>,
}

pub struct Counter {
    pub origin: String,
    observed: Arc<Mutex<Observed>>,
    drain: Sender<SyncSender<()>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

// Both cases use ordinary browser APIs. The control calls back only after
// fetch succeeds and Chromium decodes the image served by this counter.
const REQUESTS: &str = r#"
    const fetchResult = fetch(base + '/fetch', {cache:'no-store'}).then(r => r.ok, () => false);
    const imageResult = new Promise(resolve => {
        const image = new Image();
        image.onload = () => resolve(true);
        image.onerror = () => resolve(false);
        image.src = base + '/image';
        document.body.append(image);
    });
    const [fetched, imaged] = await Promise.all([fetchResult, imageResult]);"#;

fn serve(mut socket: TcpStream, watched: &Mutex<Observed>) -> std::io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_millis(750)))?;
    socket.set_write_timeout(Some(Duration::from_millis(750)))?;
    let mut input = BufReader::new((&socket).take(16384));
    let mut line = String::new();
    input.read_line(&mut line)?;
    let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
    if path.is_empty() {
        return Ok(());
    }
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
    }
    drop(input);
    if let Ok(mut counters) = watched.lock() {
        counters.paths.insert(path.clone());
    }
    let (mime, body) = match path.as_str() {
        "/control" => (
            "text/html",
            format!(
                r#"<!doctype html><body><script>(async () => {{
            const base = '/control'; {REQUESTS}
            if (fetched && imaged) await fetch('/control/ready');
        }})()</script></body>"#
            ),
        ),
        "/control/image" | "/protected/image" => (
            "image/svg+xml",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>"#.to_owned(),
        ),
        _ => ("text/plain", "ok".to_owned()),
    };
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
        body.len()
    )
}

impl Counter {
    pub fn start() -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let origin = format!("http://{}", listener.local_addr()?);
        listener.set_nonblocking(true)?;
        let observed = Arc::new(Mutex::new(Observed::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (log, done) = (observed.clone(), stop.clone());
        let (drain, requests) = mpsc::channel::<SyncSender<()>>();
        let thread = std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((socket, _)) => {
                        if let Ok(mut counters) = log.lock() {
                            counters.connections += 1;
                        }
                        // A Chromium preconnection may close before sending an HTTP request.
                        let _ = serve(socket, &log);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        // A snapshot after helper shutdown includes all queued connections.
                        while let Ok(ack) = requests.try_recv() {
                            let _ = ack.send(());
                        }
                        std::thread::sleep(Duration::from_millis(8));
                    }
                    Err(e) => {
                        if let Ok(mut counters) = log.lock() {
                            counters.failure = Some(e.to_string());
                        }
                        break;
                    }
                }
            }
        });
        Ok(Self {
            origin,
            observed,
            drain,
            stop,
            thread: Some(thread),
        })
    }

    pub fn wait_for_control(&self, timeout: Duration) -> Result<()> {
        let start = Instant::now();
        loop {
            {
                let observed = self
                    .observed
                    .lock()
                    .map_err(|_| anyhow!("counter unavailable"))?;
                ensure!(
                    observed.failure.is_none(),
                    "counter failed: {:?}",
                    observed.failure
                );
                if [
                    "/control",
                    "/control/fetch",
                    "/control/image",
                    "/control/ready",
                ]
                .iter()
                .all(|p| observed.paths.contains(*p))
                {
                    return Ok(());
                }
                ensure!(
                    start.elapsed() < timeout,
                    "WebView2 positive control timed out: {:?}",
                    observed.paths
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn measurement(&self) -> Result<Value> {
        let (ack, drained) = mpsc::sync_channel(1);
        self.drain
            .send(ack)
            .map_err(|_| anyhow!("counter stopped"))?;
        drained.recv_timeout(Duration::from_secs(5))?;
        let observed = self
            .observed
            .lock()
            .map_err(|_| anyhow!("counter unavailable"))?;
        ensure!(
            observed.failure.is_none(),
            "counter failed: {:?}",
            observed.failure
        );
        Ok(json!({"connections":observed.connections,"requests":observed.paths}))
    }

    pub fn isolation_fixture(&self) -> String {
        format!(
            r#"<link rel=stylesheet href="/missing.css"></head><body><script>
        window.addEventListener('load', async () => {{
            // Let the owner observe the committed document before requesting another navigation.
            await new Promise(resolve => setTimeout(resolve, 250));
            const base='{}/protected'; {REQUESTS}
            document.title = (fetched ? 'fetch-loaded' : 'fetch-blocked') + ' ' +
                             (imaged ? 'image-loaded' : 'image-blocked');
            window.open(base + '/popup', '_blank');
            location.assign(base + '/navigation');
        }});</script></body>"#,
            self.origin
        )
    }
}

impl Drop for Counter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}
