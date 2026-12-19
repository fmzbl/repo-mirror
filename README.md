# repo-mirror

Keeps bare git mirrors of every repository of the configured GitHub accounts (default: `fmzbl` and `fmzbl-studio`) on an external drive, and refreshes them forever.

## What it does

- Lists every repository visible to the token via the GitHub API (`/user/repos`, all affiliations, including private repos), filtered to the configured owners.
- Mirrors each repository with `git clone --mirror git@github.com:<owner>/<name>.git` into `$REPO_MIRROR_ROOT/<owner>/<name>.git` (default `/mnt/expansion/git-mirror`).
- On each cycle runs `git remote update --prune` in existing mirrors, picks up new repositories, and keeps old mirrors if a repository disappears.
- Writes `status.json` atomically in the mirror root with the result of the last run, and logs every step to stdout.

## Usage

```sh
repo-mirror once      # sync once
repo-mirror daemon    # loop forever (default with no arguments)
repo-mirror status    # print last status.json
```

## Configuration (environment)

| Variable | Default | Meaning |
| --- | --- | --- |
| `REPO_MIRROR_ROOT` | `/mnt/expansion/git-mirror` | where the bare mirrors live |
| `REPO_MIRROR_OWNERS` | `fmzbl,fmzbl-studio` | comma separated GitHub logins to mirror |
| `REPO_MIRROR_INTERVAL` | `900` | seconds between syncs in daemon mode |
| `GITHUB_TOKEN` / `REPO_MIRROR_TOKEN_FILE` | `~/.config/repo-mirror/token` | token for the GitHub API (repo + read:org) |
| `REPO_MIRROR_SSH_COMMAND` | `ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new -o ConnectTimeout=20` | ssh command for git |
| `REPO_MIRROR_GIT` / `REPO_MIRROR_CURL` | `git` / `curl` | binaries used |

Git access uses the server's SSH key (`~/.ssh/id_ed25519`) which is authorized on GitHub. The token is only used to list repositories (needed for private ones).

## Install on a server as a systemd user service

```sh
# token (chmod 600)
install -d -m 700 ~/.config/repo-mirror
printf '%s\n' "$TOKEN" > ~/.config/repo-mirror/token
chmod 600 ~/.config/repo-mirror/token

cargo build --release
install -Dm755 target/release/repo-mirror ~/.local/bin/repo-mirror

install -d ~/.config/systemd/user
cat > ~/.config/systemd/user/repo-mirror.service <<'EOF'
[Unit]
Description=Mirror every repository of fmzbl and fmzbl-studio to the external drive

[Service]
Type=simple
ExecStart=%h/.local/bin/repo-mirror daemon
Restart=always
RestartSec=30
Environment=REPO_MIRROR_ROOT=/mnt/expansion/git-mirror
Environment=REPO_MIRROR_OWNERS=fmzbl,fmzbl-studio
Environment=REPO_MIRROR_INTERVAL=900
StandardOutput=append:/mnt/expansion/git-mirror/repo-mirror.log
StandardError=append:/mnt/expansion/git-mirror/repo-mirror.log

[Install]
WantedBy=default.target
EOF

systemctl --user daemon-reload
systemctl --user enable --now repo-mirror.service
loginctl enable-linger "$USER"   # start user services at boot even without a login
```

Check it:

```sh
systemctl --user status repo-mirror.service
tail -f /mnt/expansion/git-mirror/repo-mirror.log
repo-mirror status | head
```
