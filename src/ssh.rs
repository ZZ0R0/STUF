use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::process::Command;
use tokio::time::timeout;

use crate::config::{Config, Tunnel};

/// Vérifie qu'un PID est vivant (signal 0 = pas de kill, juste un test).
fn pid_alive(pid: i32) -> bool {
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Wrapper autour du binaire ssh système.
///
/// Le maître est un processus `-f` (arrière-plan). On vérifie sa vie avec
/// `-O check` sous un timeout court — si le socket de contrôle est périmé,
/// `-O check` échoue rapidement et on sait que le maître est mort.
pub struct Ssh {
    control_path: String,
    host: String,
    ssh_options: Vec<String>,
}

impl Ssh {
    pub fn new(cfg: &Config) -> Self {
        let control_path = Config::dir()
            .join("master.sock")
            .display()
            .to_string();
        Self {
            control_path,
            host: cfg.host.clone(),
            ssh_options: cfg.ssh_options.clone(),
        }
    }

    /// Établit la connexion maître (`-f` = arrière-plan après auth).
    ///
    /// Attend que le maître soit réellement prêt (socket bindé et vivant)
    /// avant de retourner, pour que les forwards suivants aboutissent.
    pub async fn start_master(&self) -> Result<()> {
        // Tue l'ancien maître et nettoie le socket (évite l'accumulation et
        // les sockets périmés qui bloquent le bind).
        self.stop_master().await.ok();
        let _ = std::fs::remove_file(&self.control_path);

        let mut cmd = Command::new("ssh");
        cmd.arg("-M")
            .arg("-S")
            .arg(&self.control_path)
            .arg("-o")
            .arg("ControlPersist=600")
            .arg("-o")
            .arg("ExitOnForwardFailure=yes")
            .arg("-o")
            .arg("ServerAliveInterval=15")
            .arg("-o")
            .arg("ServerAliveCountMax=3")
            .arg("-o")
            .arg("ConnectTimeout=10")
            .arg("-o")
            .arg("BatchMode=yes")
            .arg("-fN")
            .arg(&self.host);
        for opt in &self.ssh_options {
            cmd.arg("-o").arg(opt);
        }
        cmd.stdout(Stdio::null()).stderr(Stdio::piped());
        let out = cmd.output().await.context("exécution de ssh (master)")?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            bail!("échec de la connexion maître: {}", stderr.trim());
        }

        // Attend que le maître soit réellement prêt (le -fN fork, le socket
        // est bindé de façon asynchrone).
        for _ in 0..20 {
            if self.master_alive().await {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        bail!("le maître ne s'est pas établi en 5s");
    }

    /// Vérifie que le maître est vivant.
    ///
    /// `-O check` peut mentir quand le socket est périmé (le fichier existe
    /// encore sur disque mais plus personne n'écoute). On vérifie donc que le
    /// PID rapporté par `-O check` est réellement vivant.
    pub async fn master_alive(&self) -> bool {
        let fut = Command::new("ssh")
            .arg("-S")
            .arg(&self.control_path)
            .arg("-o")
            .arg("ConnectTimeout=2")
            .arg("-O")
            .arg("check")
            .arg(&self.host)
            .output();
        let out = match timeout(Duration::from_secs(3), fut).await {
            Ok(Ok(o)) if o.status.success() => o,
            _ => return false,
        };
        // "Master running (pid=NNN)" est écrit sur STDERR (vérifié sur
        // OpenSSH 10.0p2) — on vérifie que ce PID est vivant.
        let text = String::from_utf8_lossy(&out.stderr);
        let pid = text
            .split("pid=")
            .nth(1)
            .and_then(|s| s.split([')', '\n']).next())
            .and_then(|s| s.trim().parse::<i32>().ok());
        match pid {
            Some(pid) => pid_alive(pid),
            None => false,
        }
    }

    /// Termine le maître proprement.
    pub async fn stop_master(&self) -> Result<()> {
        let _ = Command::new("ssh")
            .arg("-S")
            .arg(&self.control_path)
            .arg("-O")
            .arg("exit")
            .arg(&self.host)
            .output()
            .await;
        let _ = std::fs::remove_file(&self.control_path);
        Ok(())
    }

    /// Ajoute un forwarding à chaud (-O forward).
    pub async fn add_forward(&self, t: &Tunnel) -> Result<()> {
        let spec = t.kind.ssh_spec(t);
        let mut cmd = Command::new("ssh");
        cmd.arg("-S")
            .arg(&self.control_path)
            .arg("-O")
            .arg("forward");
        for word in spec.split_whitespace() {
            cmd.arg(word);
        }
        cmd.arg(&self.host);
        cmd.stdout(Stdio::null()).stderr(Stdio::piped());
        let out = cmd.output().await.context("ssh -O forward")?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            bail!("échec du forward {}: {}", spec, stderr.trim());
        }
        Ok(())
    }

    /// Retire un forwarding à chaud (-O cancel).
    pub async fn cancel_forward(&self, t: &Tunnel) -> Result<()> {
        let spec = t.kind.ssh_spec(t);
        let mut cmd = Command::new("ssh");
        cmd.arg("-S")
            .arg(&self.control_path)
            .arg("-O")
            .arg("cancel");
        for word in spec.split_whitespace() {
            cmd.arg(word);
        }
        cmd.arg(&self.host);
        cmd.stdout(Stdio::null()).stderr(Stdio::piped());
        let out = cmd.output().await.context("ssh -O cancel")?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            bail!("échec du cancel {}: {}", spec, stderr.trim());
        }
        Ok(())
    }

    /// Ajoute tous les tunnels activés.
    pub async fn apply_all(&self, tunnels: &[Tunnel]) -> Vec<(String, Result<()>)> {
        let mut results = Vec::new();
        for t in tunnels.iter().filter(|t| t.enabled) {
            results.push((t.id.clone(), self.add_forward(t).await));
        }
        results
    }
}

#[cfg(test)]
mod tests {
    use crate::config::{Tunnel, TunnelKind};

    #[test]
    fn ssh_spec_remote() {
        let t = Tunnel {
            id: "x".into(),
            kind: TunnelKind::Remote,
            remote_port: 8081,
            local_port: 0,
            target: "127.0.0.1:8081".into(),
            enabled: true,
        };
        assert_eq!(t.kind.ssh_spec(&t), "-R 8081:127.0.0.1:8081");
    }
}