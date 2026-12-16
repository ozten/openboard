//! What the test files that run a board share.

// Each test file compiles this module for itself and uses part of it.
#![allow(dead_code)]

use std::net::TcpStream;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use openboard_server::{Config, ServeError, Server};

/// Binds a board, waiting a moment for the data directory's lock. The tests
/// run in one process that also launches the CLI, and a child holds every
/// open file of its parent until it becomes the new program. So a lock can
/// outlive the board that took it by a few milliseconds.
pub async fn bind(config: Config) -> Result<Server, ServeError> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match openboard_server::bind(config.clone()).await {
            Err(ServeError::DataDirInUse(_)) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            result => return result,
        }
    }
}

/// A port on loopback that nothing listens on, for a board that is stopped
/// and started again at one address. Asking the system for a free port is
/// not enough: it may give the same port to any other socket while the board
/// is not holding it. These are below the range Linux and macOS take such
/// ports from, so nothing is given one by chance.
pub fn free_port() -> u16 {
    const FIRST: u16 = 20_000;
    const COUNT: u16 = 12_000;
    static NEXT: AtomicU16 = AtomicU16::new(0);
    // Test files may run at the same time, so each process starts elsewhere.
    let start = (std::process::id() % u32::from(COUNT)) as u16;
    for _ in 0..COUNT {
        let offset = (start + NEXT.fetch_add(1, Ordering::Relaxed) % COUNT) % COUNT;
        let port = FIRST + offset;
        if TcpStream::connect(("127.0.0.1", port)).is_err() {
            return port;
        }
    }
    panic!("no free port from {FIRST} on");
}
