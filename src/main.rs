//! repo-mirror: keeps bare git mirrors of every GitHub repository of the configured owners
//! (default: fmzbl and fmzbl-studio) on the external drive, refreshing them forever.
//!
//! Usage:
//!   repo-mirror daemon    # loop forever, sync on start and every REPO_MIRROR_INTERVAL seconds (default: no args)
//!   repo-mirror once      # sync once and exit (non-zero if any repo failed)
//!   repo-mirror status    # print the last status file
//!
//! Configuration (environment):
//!   GITHUB_TOKEN / REPO_MIRROR_TOKEN_FILE   token used for the GitHub API (default: ~/.config/repo-mirror/token)
//!   REPO_MIRROR_ROOT                        mirror directory (default: /mnt/expansion/git-mirror)
//!   REPO_MIRROR_OWNERS                      comma separated logins (default: fmzbl,fmzbl-studio)
//!   REPO_MIRROR_INTERVAL                    seconds between syncs in daemon mode (default: 900)
//!   REPO_MIRROR_SSH_COMMAND                 override git's ssh command
//!   REPO_MIRROR_CURL                        curl binary (default: curl)
//!   REPO_MIRROR_GIT                         git binary (default: git)

use serde_json::{json, Value};
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const VERSION: &str = env!("CARGO_PKG_VERSION");

struct Config {
    root: PathBuf,
    token: String,
    owners: Vec<String>,
    interval: u64,
    ssh_command: String,
    curl: String,
    git: String,
}

#[derive(Clone)]
struct Repo {
    owner: String,
    name: String,
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("daemon");

    let cfg = match Config::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("repo-mirror: {e}");
            std::process::exit(2);
        }
    };

    match cmd {
        "daemon" => {
            println!("[{}] repo-mirror {} starting: root={} owners={} interval={}s",
                now_rfc3339(), VERSION, cfg.root.display(), cfg.owners.join(","), cfg.interval);
            loop {
                let started = Instant::now();
                let ok = sync_once(&cfg);
                let elapsed = started.elapsed();
                let wait = if ok {
                    Duration::from_secs(cfg.interval).saturating_sub(elapsed)
                } else {
                    Duration::from_secs(cfg.interval.min(60)).saturating_sub(elapsed)
                };
                println!("[{}] repo-mirror: sync {} in {:.1}s; next in {}s",
                    now_rfc3339(), if ok { "succeeded" } else { "had errors" },
                    elapsed.as_secs_f64(), wait.as_secs());
                thread::sleep(wait);
            }
        }
        "once" => {
            let ok = sync_once(&cfg);
            std::process::exit(if ok { 0 } else { 1 });
        }
        "status" => {
            let path = cfg.root.join("status.json");
            match fs::read_to_string(&path) {
                Ok(s) => println!("{s}"),
                Err(e) => {
                    eprintln!("repo-mirror: cannot read {}: {e}", path.display());
                    std::process::exit(1);
                }
            }
        }
        "-h" | "--help" | "help" => {
            println!("repo-mirror {VERSION}");
            println!("usage: repo-mirror [daemon|once|status]");
            println!("env: REPO_MIRROR_ROOT (default /mnt/expansion/git-mirror), REPO_MIRROR_OWNERS (default fmzbl,fmzbl-studio),");
            println!("     REPO_MIRROR_INTERVAL (default 900), REPO_MIRROR_TOKEN_FILE or GITHUB_TOKEN");
        }
        "-V" | "--version" => println!("repo-mirror {VERSION}"),
        other => {
            eprintln!("repo-mirror: unknown command '{other}' (try --help)");
            std::process::exit(2);
        }
    }
}

impl Config {
    fn from_env() -> Result<Config, String> {
        let home = env::var("HOME").unwrap_or_else(|_| "/home/facu".into());
        let root = env::var("REPO_MIRROR_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/mnt/expansion/git-mirror"));
        let token_file = env::var("REPO_MIRROR_TOKEN_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(&home).join(".config/repo-mirror/token"));
        let token = match env::var("GITHUB_TOKEN") {
            Ok(t) if !t.trim().is_empty() => t.trim().to_string(),
            _ => fs::read_to_string(&token_file)
                .map_err(|e| format!("cannot read token file {}: {e}", token_file.display()))?
                .trim()
                .to_string(),
        };
        if token.is_empty() {
            return Err(format!("empty GitHub token in {}", token_file.display()));
        }
        let owners_raw = env::var("REPO_MIRROR_OWNERS").unwrap_or_else(|_| "fmzbl,fmzbl-studio".into());
        let owners: Vec<String> = owners_raw
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if owners.is_empty() {
            return Err("REPO_MIRROR_OWNERS is empty".into());
        }
        let interval = env::var("REPO_MIRROR_INTERVAL")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(900);
        let ssh_command = env::var("REPO_MIRROR_SSH_COMMAND")
            .unwrap_or_else(|_| "ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new -o ConnectTimeout=20".into());
        let curl = env::var("REPO_MIRROR_CURL").unwrap_or_else(|_| "curl".into());
        let git = env::var("REPO_MIRROR_GIT").unwrap_or_else(|_| "git".into());
        Ok(Config { root, token, owners, interval, ssh_command, curl, git })
    }
}

fn sync_once(cfg: &Config) -> bool {
    let started = Instant::now();
    let started_rfc = now_rfc3339();
    println!("[{started_rfc}] repo-mirror: listing repositories for owners {}", cfg.owners.join(", "));

    if let Err(e) = fs::create_dir_all(&cfg.root) {
        eprintln!("[{started_rfc}] repo-mirror: ERROR cannot create root {}: {e}", cfg.root.display());
        return false;
    }

    let repos = match list_repos(cfg) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[{started_rfc}] repo-mirror: ERROR listing repositories: {e}");
            write_status(cfg, &started_rfc, started.elapsed().as_millis() as u64, &[], Some(&e), 0);
            return false;
        }
    };
    println!("[{started_rfc}] repo-mirror: found {} repositories", repos.len());

    let mut results: Vec<Value> = Vec::with_capacity(repos.len());
    let mut ok_count = 0usize;
    let mut failed_count = 0usize;

    for (i, repo) in repos.iter().enumerate() {
        let prefix = format!("[{}/{}] {}/{}", i + 1, repos.len(), repo.owner, repo.name);
        match mirror_repo(cfg, repo) {
            Ok(action) => {
                ok_count += 1;
                println!("[{prefix}] {action} ok");
                results.push(json!({
                    "owner": repo.owner,
                    "name": repo.name,
                    "path": cfg.root.join(&repo.owner).join(format!("{}.git", repo.name)).display().to_string(),
                    "ok": true,
                    "action": action,
                    "synced_at": now_rfc3339(),
                    "error": null
                }));
            }
            Err(e) => {
                failed_count += 1;
                let short = shorten(&e, 600);
                eprintln!("[{prefix}] FAILED: {short}");
                results.push(json!({
                    "owner": repo.owner,
                    "name": repo.name,
                    "path": cfg.root.join(&repo.owner).join(format!("{}.git", repo.name)).display().to_string(),
                    "ok": false,
                    "action": "failed",
                    "synced_at": now_rfc3339(),
                    "error": short
                }));
            }
        }
    }

    let errors = if failed_count > 0 {
        Some(format!("{failed_count} repositories failed"))
    } else {
        None
    };
    write_status(
        cfg,
        &started_rfc,
        started.elapsed().as_millis() as u64,
        &results,
        errors.as_deref(),
        failed_count,
    );
    println!("[{}] repo-mirror: {} ok, {} failed", now_rfc3339(), ok_count, failed_count);
    failed_count == 0
}

fn write_status(
    cfg: &Config,
    started_rfc: &str,
    duration_ms: u64,
    repos: &[Value],
    error: Option<&str>,
    failed: usize,
) {
    let status = json!({
        "program": "repo-mirror",
        "version": VERSION,
        "root": cfg.root.display().to_string(),
        "owners": cfg.owners,
        "last_run": started_rfc,
        "last_run_unix": unix_now(),
        "duration_ms": duration_ms,
        "total": repos.len(),
        "ok": repos.iter().filter(|r| r["ok"] == Value::Bool(true)).count(),
        "failed": failed,
        "error": error,
        "repos": repos
    });
    let path = cfg.root.join("status.json");
    let tmp = cfg.root.join(format!(".status.json.tmp.{}", std::process::id()));
    let data = serde_json::to_string_pretty(&status).unwrap_or_else(|_| "{}".into());
    if let Err(e) = fs::write(&tmp, data).and_then(|_| fs::rename(&tmp, &path)) {
        eprintln!("[{}] repo-mirror: WARNING cannot write {}: {e}", now_rfc3339(), path.display());
        let _ = fs::remove_file(&tmp);
    }
}

fn list_repos(cfg: &Config) -> Result<Vec<Repo>, String> {
    let mut out: Vec<Repo> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut page = 1usize;
    loop {
        let url = format!(
            "https://api.github.com/user/repos?per_page=100&page={page}&affiliation=owner,organization_member&visibility=all&sort=full_name"
        );
        let body = curl_get(cfg, &url)?;
        let arr: Vec<Value> = serde_json::from_str(&body)
            .map_err(|e| format!("invalid JSON from GitHub page {page}: {e}"))?;
        if arr.is_empty() {
            break;
        }
        for item in arr {
            if item["disabled"].as_bool() == Some(true) {
                continue;
            }
            let owner = item["owner"]["login"].as_str().unwrap_or("").to_ascii_lowercase();
            let name = item["name"].as_str().unwrap_or("").to_string();
            if name.is_empty() || !cfg.owners.contains(&owner) {
                continue;
            }
            let key = format!("{owner}/{name}");
            if seen.insert(key) {
                out.push(Repo { owner, name });
            }
        }
        if page >= 100 {
            break;
        }
        page += 1;
    }
    out.sort_by(|a, b| (&a.owner, &a.name).cmp(&(&b.owner, &b.name)));
    Ok(out)
}

fn curl_get(cfg: &Config, url: &str) -> Result<String, String> {
    // The token is passed through curl's config on stdin, never argv, so it does not
    // show up in the process list or in `systemctl status`.
    let mut child = Command::new(&cfg.curl)
        .args([
            "-fsS",
            "--max-time",
            "60",
            "-K",
            "-",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "X-GitHub-Api-Version: 2022-11-28",
            "-H",
            "User-Agent: repo-mirror",
            url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", cfg.curl))?;
    if let Some(mut stdin) = child.stdin.take() {
        writeln!(stdin, "header = \"Authorization: Bearer {}\"", cfg.token)
            .map_err(|e| format!("cannot write curl config: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("cannot wait for {}: {e}", cfg.curl))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("GitHub API request failed ({}): {}", output.status, shorten(err.trim(), 400)));
    }
    String::from_utf8(output.stdout).map_err(|e| format!("API response is not UTF-8: {e}"))
}

fn mirror_repo(cfg: &Config, repo: &Repo) -> Result<&'static str, String> {
    let owner_dir = cfg.root.join(&repo.owner);
    fs::create_dir_all(&owner_dir)
        .map_err(|e| format!("cannot create {}: {e}", owner_dir.display()))?;
    let dest = owner_dir.join(format!("{}.git", repo.name));
    let ssh_url = format!("git@github.com:{}/{}.git", repo.owner, repo.name);

    if dest.join("HEAD").exists() && dest.join("objects").exists() {
        let _ = run_git(cfg, Some(&dest), &["remote", "set-url", "origin", &ssh_url]);
        run_git(cfg, Some(&dest), &["remote", "update", "--prune"])?;
        Ok("updated")
    } else {
        if dest.exists() {
            // Incomplete/failed previous clone: rebuild it.
            fs::remove_dir_all(&dest)
                .map_err(|e| format!("cannot remove incomplete mirror {}: {e}", dest.display()))?;
        }
        let dest_str = dest.to_string_lossy().to_string();
        run_git(cfg, None, &["clone", "--mirror", &ssh_url, &dest_str])?;
        Ok("cloned")
    }
}

fn run_git(cfg: &Config, dir: Option<&Path>, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new(&cfg.git);
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    cmd.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", &cfg.ssh_command)
        .env("LC_ALL", "C");
    let output = cmd
        .output()
        .map_err(|e| format!("cannot run {}: {e}", cfg.git))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(format!(
            "git {} failed ({}): {} {}",
            args.first().copied().unwrap_or(""),
            output.status,
            shorten(stderr.trim(), 400),
            shorten(stdout.trim(), 200)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max).collect();
        t.push('…');
        t
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// UTC RFC3339 timestamp without external crates.
fn now_rfc3339() -> String {
    let secs = unix_now() as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}
