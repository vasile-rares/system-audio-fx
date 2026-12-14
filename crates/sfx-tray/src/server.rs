//! The pipe server: `tokio` on a thread of its own, one task per connection (D-48).
//!
//! `async fn` is C#'s `async Task` (compiled into a state machine) but lazy: nothing runs until
//! something polls it. `tokio` is that something: here a single-threaded runtime, so every
//! connection task shares one thread and the blocking work (`Service::handle`) goes to a pool.

use std::io;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread::JoinHandle;

use sfx_ipc::protocol::{Hello, MAX_LINE_BYTES, Request, Response, code};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::oneshot;

use crate::security::PipeSecurity;
use crate::service::Service;

/// The running server. Dropping it (or `stop`) closes the pipe and waits for the thread.
#[derive(Debug)]
pub struct ServerHandle {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl ServerHandle {
    /// Starts listening on `pipe`. Fails when another server already has it (the tray runs
    /// once) or when the pipe cannot be created.
    pub fn spawn(pipe: &str, service: Service) -> io::Result<Self> {
        let security = PipeSecurity::for_current_user()?;
        let (stop_tx, stop_rx) = oneshot::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let pipe = pipe.to_string();
        let thread = std::thread::Builder::new()
            .name("sfx-pipe".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                runtime.block_on(run(&pipe, &security, Arc::new(service), stop_rx, ready_tx));
            })?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop: Some(stop_tx),
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(io::Error::other(
                    "the pipe thread ended before it was ready",
                ))
            }
        }
    }

    pub fn stop(self) {
        drop(self);
    }

    /// Blocks until the server ends (it ends only when `stop` is called from elsewhere).
    pub fn wait(mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn instance(pipe: &str, security: &PipeSecurity, first: bool) -> io::Result<NamedPipeServer> {
    let mut options = ServerOptions::new();
    // The first instance claims the name: a second tray fails here instead of sharing it.
    options
        .first_pipe_instance(first)
        .reject_remote_clients(true);
    // SAFETY: `as_raw` points at a SECURITY_ATTRIBUTES that lives as long as `security`, which
    // outlives this call; Windows copies the descriptor while creating the pipe.
    unsafe { options.create_with_security_attributes_raw(pipe, security.as_raw()) }
}

async fn run(
    pipe: &str,
    security: &PipeSecurity,
    service: Arc<Service>,
    mut stop: oneshot::Receiver<()>,
    ready: mpsc::Sender<io::Result<()>>,
) {
    let mut listening = match instance(pipe, security, true) {
        Ok(listening) => {
            let _ = ready.send(Ok(()));
            listening
        }
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    loop {
        tokio::select! {
            _ = &mut stop => break,
            connected = listening.connect() => {
                if connected.is_err() {
                    // A client that vanished while connecting: wait for the next one.
                    match instance(pipe, security, false) {
                        Ok(next) => listening = next,
                        Err(_) => break,
                    }
                    continue;
                }
                // The connected instance goes to its own task; a fresh one keeps listening.
                let next = match instance(pipe, security, false) {
                    Ok(next) => next,
                    Err(_) => break,
                };
                let connection = std::mem::replace(&mut listening, next);
                tokio::spawn(serve(connection, Arc::clone(&service)));
            }
        }
    }
}

async fn serve(pipe: NamedPipeServer, service: Arc<Service>) {
    let (read, mut write) = tokio::io::split(pipe);
    let mut reader = BufReader::new(read);
    if send(&mut write, &Hello::new()).await.is_err() {
        return;
    }
    loop {
        let mut line = Vec::new();
        // `take` bounds the read: a peer that never sends a newline cannot make us buffer
        // without limit.
        let read = (&mut reader)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
            .await;
        match read {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line.len() > MAX_LINE_BYTES {
            let too_long = Response::failure(None, code::BAD_REQUEST, "the line is too long");
            let _ = send(&mut write, &too_long).await;
            return;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let response = match serde_json::from_slice::<Request>(&line) {
            Ok(request) => {
                let service = Arc::clone(&service);
                let id = request.id;
                tokio::task::spawn_blocking(move || service.handle(&request))
                    .await
                    .unwrap_or_else(|_| {
                        Response::failure(Some(id), code::INTERNAL, "the command failed")
                    })
            }
            Err(e) => {
                let id = serde_json::from_slice::<serde_json::Value>(&line)
                    .ok()
                    .and_then(|v| v.get("id")?.as_u64());
                Response::failure(id, code::BAD_REQUEST, &e.to_string())
            }
        };
        if send(&mut write, &response).await.is_err() {
            return;
        }
    }
}

async fn send(
    write: &mut (impl AsyncWriteExt + Unpin),
    message: &impl serde::Serialize,
) -> io::Result<()> {
    let mut line = serde_json::to_vec(message).map_err(io::Error::other)?;
    line.push(b'\n');
    write.write_all(&line).await?;
    write.flush().await
}
