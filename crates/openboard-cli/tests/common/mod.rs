//! What the test files that run a board in their own process share.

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
