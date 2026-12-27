use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::config::Tunnel;
use crate::manager::Manager;

/// Une requête IPC.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase")]
pub enum Request {
    Status,
    Add { tunnel: Tunnel },
    Remove { id: String },
    Toggle { id: String },
    Start,
    Stop,
    Logs { since: u64 },
}

/// Une réponse IPC.
#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    pub fn ok(data: Value) -> Self {
        Self { ok: true, data: Some(data), error: None }
    }
    pub fn err(msg: impl Into<String>) -> Self {
        Self { ok: false, data: None, error: Some(msg.into()) }
    }
}

/// Serveur IPC: écoute sur le socket Unix et dispatche vers le Manager.
pub async fn serve(mgr: Arc<Manager>, sock_path: &Path) -> Result<()> {
    if let Some(parent) = sock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Supprime l'ancien socket s'il existe.
    let _ = std::fs::remove_file(sock_path);
    let listener = UnixListener::bind(sock_path)
        .with_context(|| format!("bind du socket {}", sock_path.display()))?;

    loop {
        let (stream, _) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                // Si le socket est supprimé, on relit; sinon on loggue.
                tracing::warn!("accept échoué: {}", e);
                continue;
            }
        };
        let mgr = mgr.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_client(mgr, stream).await {
                tracing::error!("client: {}", e);
            }
        });
    }
}

async fn handle_client(mgr: Arc<Manager>, stream: UnixStream) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let req: Request = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(e) => {
            let resp = Response::err(format!("requête invalide: {}", e));
            writer.write_all(serde_json::to_string(&resp)?.as_bytes()).await?;
            writer.write_all(b"\n").await?;
            return Ok(());
        }
    };
    let resp = match req {
        Request::Status => match mgr.status().await {
            s => Response::ok(json!({
                "master_up": s.master_up,
                "host": s.host,
                "tunnels": s.tunnels.iter().map(|t| json!({
                    "id": t.id, "kind": t.kind, "ports": t.ports,
                    "state": t.state.label()
                })).collect::<Vec<_>>(),
            })),
        },
        Request::Add { tunnel } => match mgr.add_tunnel(tunnel).await {
            Ok(()) => Response::ok(json!({"added": true})),
            Err(e) => Response::err(e.to_string()),
        },
        Request::Remove { id } => match mgr.remove_tunnel(&id).await {
            Ok(()) => Response::ok(json!({"removed": id})),
            Err(e) => Response::err(e.to_string()),
        },
        Request::Toggle { id } => match mgr.toggle_tunnel(&id).await {
            Ok(()) => Response::ok(json!({"toggled": id})),
            Err(e) => Response::err(e.to_string()),
        },
        Request::Start => match mgr.start().await {
            Ok(()) => Response::ok(json!({"started": true})),
            Err(e) => Response::err(e.to_string()),
        },
        Request::Stop => match mgr.stop().await {
            Ok(()) => Response::ok(json!({"stopped": true})),
            Err(e) => Response::err(e.to_string()),
        },
        Request::Logs { since: _ } => Response::ok(json!({"logs": []})),
    };
    writer.write_all(serde_json::to_string(&resp)?.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    Ok(())
}

/// Client IPC: envoie une requête et retourne la réponse.
pub async fn request(sock_path: &Path, req: &Request) -> Result<Response> {
    let mut stream = UnixStream::connect(sock_path)
        .await
        .with_context(|| format!("connexion à {} (le daemon tourne-t-il ?)", sock_path.display()))?;
    let line = serde_json::to_string(req)?;
    stream.write_all(line.as_bytes()).await?;
    stream.write_all(b"\n").await?;
    stream.shutdown().await.ok();
    let mut buf = String::new();
    BufReader::new(&mut stream).read_line(&mut buf).await?;
    let resp: Response = serde_json::from_str(buf.trim())
        .context("réponse IPC invalide")?;
    Ok(resp)
}