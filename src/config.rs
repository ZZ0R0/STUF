use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Type de tunnel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TunnelKind {
    /// Forward distant : port côté serveur -> laptop.
    Remote,
    /// Forward local : laptop -> port côté serveur.
    Local,
    /// Forward dynamique (SOCKS).
    Dynamic,
}

impl TunnelKind {
    pub fn label(&self) -> &'static str {
        match self {
            TunnelKind::Remote => "R",
            TunnelKind::Local => "L",
            TunnelKind::Dynamic => "D",
        }
    }

    /// Représentation ssh du tunnel (arguments après -O forward).
    pub fn ssh_spec(&self, t: &Tunnel) -> String {
        match self {
            TunnelKind::Remote => format!("-R {}:{}", t.remote_port, t.target),
            TunnelKind::Local => format!("-L 127.0.0.1:{}:{}", t.local_port, t.target),
            TunnelKind::Dynamic => format!("-D {}", t.local_port),
        }
    }
}

/// Un tunnel configuré.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tunnel {
    pub id: String,
    pub kind: TunnelKind,
    #[serde(default)]
    pub remote_port: u16,
    #[serde(default)]
    pub local_port: u16,
    /// Destination au format host:port (pour Remote/Local) ; ignored pour Dynamic.
    #[serde(default)]
    pub target: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

/// Configuration persistée.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    /// Alias ssh ou hôte cible (ex: "zzoro").
    #[serde(default = "default_host")]
    pub host: String,
    /// Options ssh communes (ex: ["BatchMode=yes"]).
    #[serde(default)]
    pub ssh_options: Vec<String>,
    #[serde(default)]
    pub tunnels: Vec<Tunnel>,
}

fn default_host() -> String {
    "zzoro".to_string()
}

impl Config {
    /// Répertoire de configuration ~/.config/stuf/
    pub fn dir() -> PathBuf {
        dirs::config_dir()
            .expect("répertoire de configuration introuvable")
            .join("stuf")
    }

    pub fn path() -> PathBuf {
        Self::dir().join("config.toml")
    }

    pub fn socket_path() -> PathBuf {
        Self::dir().join("daemon.sock")
    }

    pub fn lock_path() -> PathBuf {
        Self::dir().join("daemon.lock")
    }

    pub fn load() -> Result<Self> {
        let path = Self::path();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("lecture de {}", path.display()))?;
        let cfg: Config = toml::from_str(&raw)
            .with_context(|| format!("parsing TOML de {}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn save(&self) -> Result<()> {
        let dir = Self::dir();
        fs::create_dir_all(&dir)
            .with_context(|| format!("création de {}", dir.display()))?;
        let raw = toml::to_string_pretty(self)?;
        let path = Self::path();
        fs::write(&path, raw)
            .with_context(|| format!("écriture de {}", path.display()))?;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        for t in &self.tunnels {
            match t.kind {
                TunnelKind::Remote => {
                    if t.remote_port == 0 {
                        bail!("tunnel {} : remote_port requis", t.id);
                    }
                    if t.target.is_empty() {
                        bail!("tunnel {} : target requis", t.id);
                    }
                }
                TunnelKind::Local => {
                    if t.local_port == 0 {
                        bail!("tunnel {} : local_port requis", t.id);
                    }
                    if t.target.is_empty() {
                        bail!("tunnel {} : target requis", t.id);
                    }
                }
                TunnelKind::Dynamic => {
                    if t.local_port == 0 {
                        bail!("tunnel {} : local_port requis", t.id);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Verrou de fichier (flock) pour empêcher deux daemons.
pub struct FileLock {
    #[allow(dead_code)]
    file: fs::File,
}

impl FileLock {
    /// Prend le verrou sur `path`. Échoue si un autre processus le détient.
    pub fn acquire(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("ouverture de {}", path.display()))?;
        // flock(fd, LOCK_EX | LOCK_NB) — valeurs Linux: LOCK_EX=2, LOCK_NB=4
        let rc = unsafe { libc_flock(file.as_raw_fd(), 2, 4) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                bail!("un autre démon stuf tourne déjà (verrou {})", path.display());
            }
            return Err(err).with_context(|| format!("flock sur {}", path.display()));
        }
        Ok(Self { file })
    }
}

#[cfg(unix)]
unsafe fn libc_flock(fd: i32, op: i32, flags: i32) -> i32 {
    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    // op = LOCK_EX (2), flags = LOCK_NB (4) sur Linux
    unsafe { flock(fd, op | flags) }
}

#[cfg(not(unix))]
unsafe fn libc_flock(_fd: i32, _op: i32, _flags: i32) -> i32 {
    0
}