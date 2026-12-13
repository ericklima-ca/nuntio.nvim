//! Deterministic local gRPC test server for Nuntio integration tests and `examples/grpc.http`.
//!
//! Binds to `127.0.0.1:0` by default (or a chosen `--port` / `--addr`) and prints a single
//! machine-readable readiness line to `stdout`:
//!
//! ```text
//! GRPC_TEST_SERVER_PORT=<port>
//! ```
//!
//! All human-readable logs are written to `stderr`. Shuts down cleanly on SIGINT/SIGTERM
//! (and optionally when stdin closes if `--exit-on-stdin-eof` is passed).

#[path = "../tests/common/grpc_server.rs"]
mod grpc_server;

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use grpc_server::{ReflectionMode, TestServerConfig, start_test_server};

fn print_usage() {
    eprintln!(
        "Usage: grpc_test_server [--port PORT] [--addr HOST:PORT] [--reflection both|v1|v1alpha|none] [--auth-token TOKEN] [--tls-ca-out PATH] [--exit-on-stdin-eof]"
    );
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let mut config = TestServerConfig::default();
    let mut tls_ca_out: Option<PathBuf> = None;
    let mut exit_on_stdin_eof = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => {
                let raw = args.next().unwrap_or_else(|| {
                    eprintln!("missing value for --port");
                    std::process::exit(2);
                });
                let port: u16 = raw.parse().unwrap_or_else(|_| {
                    eprintln!("invalid port: {raw}");
                    std::process::exit(2);
                });
                config.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
            }
            "--addr" => {
                let raw = args.next().unwrap_or_else(|| {
                    eprintln!("missing value for --addr");
                    std::process::exit(2);
                });
                config.bind_addr = raw.parse().unwrap_or_else(|_| {
                    eprintln!("invalid socket address: {raw}");
                    std::process::exit(2);
                });
            }
            "--reflection" => {
                let raw = args.next().unwrap_or_else(|| {
                    eprintln!("missing value for --reflection");
                    std::process::exit(2);
                });
                config.reflection = match raw.as_str() {
                    "both" => ReflectionMode::V1AndV1Alpha,
                    "v1" => ReflectionMode::V1Only,
                    "v1alpha" => ReflectionMode::V1AlphaOnly,
                    "none" => ReflectionMode::Disabled,
                    other => {
                        eprintln!("invalid --reflection mode: {other}");
                        std::process::exit(2);
                    }
                };
            }
            "--auth-token" => {
                let tok = args.next().unwrap_or_else(|| {
                    eprintln!("missing value for --auth-token");
                    std::process::exit(2);
                });
                config.auth_token = Some(tok);
            }
            "--tls-ca-out" => {
                let path = args.next().unwrap_or_else(|| {
                    eprintln!("missing value for --tls-ca-out");
                    std::process::exit(2);
                });
                config.use_tls = true;
                tls_ca_out = Some(PathBuf::from(path));
            }
            "--exit-on-stdin-eof" => {
                exit_on_stdin_eof = true;
            }
            "--help" | "-h" => {
                print_usage();
                return;
            }
            other => {
                eprintln!("unknown argument: {other}");
                print_usage();
                std::process::exit(2);
            }
        }
    }

    let running = match start_test_server(config).await {
        Ok(srv) => srv,
        Err(err) => {
            eprintln!("failed to start grpc_test_server: {err}");
            std::process::exit(1);
        }
    };

    if let (Some(ca_out), Some(ca_pem)) = (tls_ca_out, running.ca_cert_pem.as_ref())
        && let Err(err) = std::fs::write(&ca_out, ca_pem)
    {
        eprintln!(
            "failed to write TLS CA certificate to {}: {err}",
            ca_out.display()
        );
        std::process::exit(1);
    }

    let addr = running.addr;
    // Machine-readable readiness line on stdout (flushed immediately)
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "GRPC_TEST_SERVER_PORT={}", addr.port());
    let _ = stdout.flush();
    drop(stdout);

    eprintln!("nuntio grpc_test_server listening on {addr}");

    let (stdin_tx, stdin_rx) = tokio::sync::oneshot::channel::<()>();
    if exit_on_stdin_eof {
        std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            let mut stdin = io::stdin().lock();
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            let _ = stdin_tx.send(());
        });
    }

    #[cfg(unix)]
    let shutdown_signal = async {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
            _ = async {
                if exit_on_stdin_eof {
                    let _ = stdin_rx.await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    };

    #[cfg(not(unix))]
    let shutdown_signal = async {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if exit_on_stdin_eof {
                    let _ = stdin_rx.await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    };

    shutdown_signal.await;
    eprintln!("nuntio grpc_test_server shutting down");
    running.shutdown().await;
}
