# STUF — SSH tunnel forwarder

Un seul démon SSH qui gère **tous** les port-forwardings, sur **une seule**
connexion maître (ControlMaster). Les tunnels sont ajoutés/retirés à chaud
(`ssh -O forward` / `-O cancel`) sans couper la connexion.

## Compilation

```sh
cargo build --release
install -Dm755 target/release/stuf ~/.local/bin/stuf
```

## Usage

```sh
stuf daemon                 # démon headless (ou via systemd, ci-dessous)
stuf                        # TUI (client du démon)
stuf status                 # état du maître + tunnels (JSON)
stuf list                   # idem
stuf add -k r -p 18082 --target 127.0.0.1:8081   # tunnel distant: serveur:18082 → laptop:8081
stuf add -k l -p 8081 --target 127.0.0.1:8081    # tunnel local: laptop:8081 → serveur:8081
stuf remove <id>
```

Types : `r` (remote, `-R`), `l` (local, `-L`), `d` (dynamic/SOCKS, `-D`).

## Configuration

`~/.config/stuf/config.toml` :

```toml
host = "zzoro"          # alias ssh (~/.ssh/config)
ssh_options = []        # options ssh communes

[[tunnels]]
id = "t18f539844b080a6e"
kind = "remote"
remote_port = 18082
target = "127.0.0.1:8081"
enabled = true
```

Authentification par clé SSH existante (aucun mot de passe stocké).
`BatchMode=yes` : pas d'invite, échec propre si la clé ne marche pas.

## Service systemd (utilisateur)

```sh
install -Dm644 stuf.service ~/.config/systemd/user/stuf.service
systemctl --user daemon-reload
systemctl --user enable --now stuf.service
# survivre à la déconnexion (nécessite root une fois) :
sudo loginctl enable-linger $USER
```

## Fonctionnement interne

- **Maître** : `ssh -M -S ~/.config/stuf/master.sock -o ControlPersist=600 … -fN <host>`
- **Supervision** : vérifie le maître toutes les 10 s (`-O check` + `kill -0`),
  reconnecte avec backoff exponentiel (1 s → 60 s), puis **réapplique tous les
  tunnels activés** (propriété critique : `-O forward` n'agit que sur un maître vivant).
- **Un seul démon** : verrou flock sur `~/.config/stuf/daemon.lock`.
- **IPC** : socket Unix `~/.config/stuf/daemon.sock`, requêtes/réponses JSON
  (`status`, `add`, `remove`, `toggle`, `start`, `stop`).

## Notes

- Côté serveur, `GatewayPorts no` (défaut) : les tunnels `-R` sont bindés sur
  `127.0.0.1` du serveur. Pour exposer publiquement, il faut `GatewayPorts yes`
  dans le `sshd_config` du serveur.
- Validé sur OpenSSH 10.0p2 (Debian 13) ; le comportement peut différer
  sur d'autres versions.