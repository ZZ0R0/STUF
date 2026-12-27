mod config;
mod ipc;
mod manager;
mod ssh;
mod tui;

use std::sync::Arc;

use anyhow::Result;
use clap::{Parser, Subcommand};

use config::Config;
use manager::Manager;

#[derive(Parser)]
#[command(name = "stuf", about = "SSH tunnel forwarder — un démon, tous les ports")]
struct Cli {
    /// TUI (par défaut si aucune sous-commande).
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Démarre le démon de forwarding (headless).
    Daemon,
    /// Affiche l'état courant (maître + tunnels).
    Status,
    /// Ajoute un tunnel.
    Add {
        /// Type: r (remote), l (local), d (dynamic).
        #[arg(short = 'k', long, default_value = "r")]
        kind: String,
        /// Port côté serveur (pour -k r).
        #[arg(short = 'p', long)]
        port: u16,
        /// Destination host:port (pour -k l ou r).
        #[arg(long)]
        target: String,
    },
    /// Supprime un tunnel par id.
    Remove { id: String },
    /// Liste les tunnels configurés.
    List,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let cli = Cli::parse();
    match cli.command {
        None => tui::run().await,
        Some(Command::Daemon) => run_daemon().await,
        Some(Command::Status) => run_status().await,
        Some(Command::Add { kind, port, target }) => run_add(&kind, port, &target).await,
        Some(Command::Remove { id }) => run_remove(&id).await,
        Some(Command::List) => run_list().await,
    }
}

async fn run_daemon() -> Result<()> {
    let cfg = Config::load()?;
    let _lock = config::FileLock::acquire(&Config::lock_path())?;
    let mgr = Arc::new(Manager::new(cfg));
    // Démarre le maître AVANT la supervision (sinon supervise() et start()
    // se batent pour le même maître au boot).
    match mgr.start().await {
        Ok(()) => {}
        Err(e) => {
            // Échec au boot (réseau coupé, clé refusée…) : la supervision
            // prend le relais et retentera avec backoff.
            tracing::warn!("démarrage initial impossible: {}", e);
        }
    }
    // Supervision en arrière-plan.
    let m = mgr.clone();
    tokio::spawn(async move { m.supervise().await });
    tracing::info!("démon prêt, écoute sur {}", Config::socket_path().display());
    ipc::serve(mgr, &Config::socket_path()).await
}

async fn run_status() -> Result<()> {
    let req = ipc::Request::Status;
    let resp = ipc::request(&Config::socket_path(), &req).await?;
    println!("{}", serde_json::to_string_pretty(&resp)?);
    Ok(())
}

async fn run_add(kind: &str, port: u16, target: &str) -> Result<()> {
    let k = match kind {
        "r" | "remote" => config::TunnelKind::Remote,
        "l" | "local" => config::TunnelKind::Local,
        "d" | "dynamic" => config::TunnelKind::Dynamic,
        _ => anyhow::bail!("type invalide: {} (r/l/d)", kind),
    };
    let t = config::Tunnel {
        id: format!("t{}", rand_id()),
        kind: k,
        remote_port: if k == config::TunnelKind::Remote { port } else { 0 },
        local_port: if k == config::TunnelKind::Remote { 0 } else { port },
        target: target.to_string(),
        enabled: true,
    };
    let req = ipc::Request::Add { tunnel: t };
    let resp = ipc::request(&Config::socket_path(), &req).await?;
    println!("{}", serde_json::to_string_pretty(&resp)?);
    Ok(())
}

async fn run_remove(id: &str) -> Result<()> {
    let req = ipc::Request::Remove { id: id.to_string() };
    let resp = ipc::request(&Config::socket_path(), &req).await?;
    println!("{}", serde_json::to_string_pretty(&resp)?);
    Ok(())
}

async fn run_list() -> Result<()> {
    let req = ipc::Request::Status;
    let resp = ipc::request(&Config::socket_path(), &req).await?;
    println!("{}", serde_json::to_string_pretty(&resp)?);
    Ok(())
}

fn rand_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{:x}", n)
}