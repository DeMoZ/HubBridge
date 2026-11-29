//! Helpers shared by the end-to-end tests.

#![allow(dead_code)]

use std::net::SocketAddr;

use hubbridge_proto::{HelloResult, PROTO_VERSION, ServerHello};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

/// A fake agent whose one connection answers a valid `ServerHello` and then closes, as a
/// phone does for a wrong key, and also when its bridge restarts or Wi-Fi blinks at that
/// moment. Returns its address.
pub async fn closes_after_hello(agent_id: &str) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let agent_id = agent_id.to_string();
    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        hello_then_close(stream, agent_id).await;
    });
    addr
}

/// [`closes_after_hello`] for every connection: a phone that does not accept the key.
pub async fn always_closes_after_hello(agent_id: &str) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let agent_id = agent_id.to_string();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            hello_then_close(stream, agent_id.clone()).await;
        }
    });
    addr
}

async fn hello_then_close(stream: TcpStream, agent_id: String) {
    let (mut r, mut w) = stream.into_split();
    hubbridge_link::server_read_hello(&mut r, &mut w, &agent_id, "Fake Phone")
        .await
        .unwrap();
    let hello = hubbridge_proto::encode(&ServerHello {
        version: PROTO_VERSION,
        agent_id,
        agent_name: "Fake Phone".into(),
        result: HelloResult::Proceed { spake_msg: None },
    })
    .unwrap();
    w.write_all(&(hello.len() as u16).to_be_bytes()).await.unwrap();
    w.write_all(&hello).await.unwrap();
    // Close the write side and read what the host still sends: a socket dropped with
    // unread data would reset the connection instead of closing it.
    w.shutdown().await.unwrap();
    let _ = r.read_to_end(&mut Vec::new()).await;
}

/// A TCP proxy between the host and the agent for one connection. `pause()` stops reading
/// from the host's socket (so the host's socket buffers fill up) while the agent → host
/// direction keeps flowing; `resume()` starts reading again.
pub struct PausableProxy {
    addr: SocketAddr,
    paused: watch::Sender<bool>,
}

impl PausableProxy {
    /// Listen on `127.0.0.1:0` and forward the first connection to `agent`.
    pub async fn start(agent: SocketAddr) -> PausableProxy {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (paused, paused_rx) = watch::channel(false);
        tokio::spawn(async move {
            let Ok((host, _)) = listener.accept().await else { return };
            let Ok(agent) = TcpStream::connect(agent).await else {
                return;
            };
            host.set_nodelay(true).ok();
            agent.set_nodelay(true).ok();
            let (mut host_r, mut host_w) = host.into_split();
            let (mut agent_r, mut agent_w) = agent.into_split();
            // host -> agent, honouring the pause between reads
            let mut gate = paused_rx;
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16 * 1024];
                loop {
                    if gate.wait_for(|p| !*p).await.is_err() {
                        break;
                    }
                    match host_r.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if agent_w.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = agent_w.shutdown().await;
            });
            // agent -> host
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16 * 1024];
                loop {
                    match agent_r.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if host_w.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = host_w.shutdown().await;
            });
        });
        PausableProxy { addr, paused }
    }

    /// Address the host connects to.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stop reading from the host's socket.
    pub fn pause(&self) {
        self.paused.send_replace(true);
    }

    pub fn resume(&self) {
        self.paused.send_replace(false);
    }
}
