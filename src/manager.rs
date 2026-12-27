use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::Mutex;

use crate::config::{Config, Tunnel};
use crate::ssh::Ssh;

/// État d'un tunnel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelState {
    Down,
    #[allow(dead_code)]
    Connecting,
    Up,
    Error(String),
}

impl TunnelState {
    pub fn label(&self) -> &'static str {
        match self {
            TunnelState::Down => "down",
            TunnelState::Connecting => "connecting",
            TunnelState::Up => "up",
            TunnelState::Error(_) => "error",
        }
    }
}

/// État d'un tunnel pour l'IPC.
#[derive(Debug, Clone)]
pub struct TunnelStatus {
    pub id: String,
    pub kind: String,
    pub ports: String,
    pub state: TunnelState,
}

/// État global pour l'IPC.
#[derive(Debug, Clone)]
pub struct Status {
    pub master_up: bool,
    pub host: String,
    pub tunnels: Vec<TunnelStatus>,
}

/// Le gestionnaire de connexion.
pub struct Manager {
    cfg: Arc<Mutex<Config>>,
    ssh: Ssh,
    states: Arc<Mutex<HashMap<String, TunnelState>>>,
    /// Le maître est-il vivant ? Mis à jour par la supervision.
    master_up: Arc<Mutex<bool>>,
}

impl Manager {
    pub fn new(cfg: Config) -> Self {
        let ssh = Ssh::new(&cfg);
        Self {
            cfg: Arc::new(Mutex::new(cfg)),
            ssh,
            states: Arc::new(Mutex::new(HashMap::new())),
            master_up: Arc::new(Mutex::new(false)),
        }
    }

    /// Démarre le maître et applique tous les tunnels activés.
    pub async fn start(&self) -> Result<()> {
        self.log("démarrage du maître…");
        self.ssh.start_master().await?;
        *self.master_up.lock().await = true;
        self.log("maître connecté");
        self.apply_all().await;
        Ok(())
    }

    /// Arrête proprement.
    pub async fn stop(&self) -> Result<()> {
        self.ssh.stop_master().await?;
        self.log("maître arrêté");
        Ok(())
    }

    /// Réapplique tous les tunnels activés.
    pub async fn apply_all(&self) {
        let cfg = self.cfg.lock().await;
        let results = self.ssh.apply_all(&cfg.tunnels).await;
        let mut states = self.states.lock().await;
        for (id, res) in results {
            let state = match res {
                Ok(()) => TunnelState::Up,
                Err(e) => TunnelState::Error(e.to_string()),
            };
            states.insert(id, state);
        }
    }

    /// Ajoute un tunnel: persiste et applique.
    pub async fn add_tunnel(&self, t: Tunnel) -> Result<()> {
        {
            let mut cfg = self.cfg.lock().await;
            cfg.tunnels.push(t.clone());
            cfg.save()?;
        }
        if *self.master_up.lock().await {
            match self.ssh.add_forward(&t).await {
                Ok(()) => {
                    self.states.lock().await.insert(t.id.clone(), TunnelState::Up);
                    self.log(format!("tunnel {} ajouté", t.id));
                }
                Err(e) => {
                    self.states
                        .lock()
                        .await
                        .insert(t.id.clone(), TunnelState::Error(e.to_string()));
                    self.log(format!("tunnel {} : erreur {}", t.id, e));
                }
            }
        }
        Ok(())
    }

    /// Supprime un tunnel.
    pub async fn remove_tunnel(&self, id: &str) -> Result<()> {
        let mut cfg = self.cfg.lock().await;
        if let Some(pos) = cfg.tunnels.iter().position(|t| t.id == id) {
            let t = cfg.tunnels.remove(pos);
            cfg.save()?;
            if *self.master_up.lock().await {
                let _ = self.ssh.cancel_forward(&t).await;
            }
            self.states.lock().await.remove(id);
            self.log(format!("tunnel {} supprimé", id));
        }
        Ok(())
    }

    /// Active/désactive un tunnel.
    pub async fn toggle_tunnel(&self, id: &str) -> Result<()> {
        let mut cfg = self.cfg.lock().await;
        if let Some(t) = cfg.tunnels.iter_mut().find(|t| t.id == id) {
            t.enabled = !t.enabled;
            cfg.save()?;
        }
        drop(cfg);
        if *self.master_up.lock().await {
            self.apply_all().await;
        }
        Ok(())
    }

    /// Supervision: vérifie le maître périodiquement, reconnecte si besoin.
    pub async fn supervise(self: Arc<Self>) {
        let mut interval = tokio::time::interval(Duration::from_secs(10));
        loop {
            interval.tick().await;
            if self.ssh.master_alive().await {
                *self.master_up.lock().await = true;
                continue;
            }
            *self.master_up.lock().await = false;
            self.log("maître perdu, reconnexion…");
            {
                let mut states = self.states.lock().await;
                for st in states.values_mut() {
                    *st = TunnelState::Down;
                }
            }
            let mut delay = 1u64;
            loop {
                tokio::time::sleep(Duration::from_secs(delay)).await;
                match self.ssh.start_master().await {
                    Ok(()) => {
                        *self.master_up.lock().await = true;
                        self.log("maître reconnecté");
                        self.apply_all().await;
                        break;
                    }
                    Err(e) => {
                        self.log(format!("reconnexion échouée: {}", e));
                        delay = (delay * 2).min(60);
                    }
                }
            }
        }
    }

    /// État courant pour l'IPC.
    pub async fn status(&self) -> Status {
        let cfg = self.cfg.lock().await;
        let states = self.states.lock().await;
        let master_up = *self.master_up.lock().await;
        Status {
            master_up,
            host: cfg.host.clone(),
            tunnels: cfg
                .tunnels
                .iter()
                .map(|t| TunnelStatus {
                    id: t.id.clone(),
                    kind: t.kind.label().to_string(),
                    ports: format!("{}:{} -> {}", t.remote_port, t.local_port, t.target),
                    state: states.get(&t.id).cloned().unwrap_or(TunnelState::Down),
                })
                .collect(),
        }
    }

    fn log(&self, msg: impl Into<String>) {
        tracing::info!("{}", msg.into());
    }
}