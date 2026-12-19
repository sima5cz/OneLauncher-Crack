//! In-app self-hosted Minecraft server.
//!
//! Manages one vanilla Java server under `data_dir()/servers/default`:
//! downloads the Mojang server jar, prepares Java through the launcher's Java
//! service, writes `server.properties` / `eula.txt` and owns the child process
//! (console stdin/stdout, graceful stop and a kill fallback).

use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex as StdMutex, MutexGuard};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, mpsc};

const MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const PUBLIC_IP_URL: &str = "https://api.ipify.org";
const SERVER_DIR: &str = "servers/default";
const DEFAULT_VERSION: &str = "26.4.1";
const MAX_LOG_LINES: usize = 400;
const MAX_LOG_LINE_CHARS: usize = 2000;
const STOP_TIMEOUT: Duration = Duration::from_secs(15);
const MANIFEST_TTL: Duration = Duration::from_secs(600);
const WINDOWS_NO_WINDOW: u32 = 0x0800_0000;

const MANAGED_PROPERTIES: &[&str] = &[
    "server-port",
    "server-ip",
    "online-mode",
    "motd",
    "max-players",
    "difficulty",
    "gamemode",
    "pvp",
    "white-list",
];

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    oneclient_net::install_crypto_provider();
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(120))
        .tls_backend_rustls()
        .no_hickory_dns()
        .user_agent(format!("OneClient {}", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});

static MANAGER: LazyLock<Mutex<Manager>> = LazyLock::new(|| Mutex::new(Manager::load()));
static START_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
static MANIFEST_CACHE: LazyLock<StdMutex<Option<(Instant, VersionManifest)>>> =
    LazyLock::new(|| StdMutex::new(None));

// ---------------------------------------------------------------------------
// Configuration and snapshots
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub version: String,
    pub port: u16,
    pub online_mode: bool,
    pub motd: String,
    pub max_players: u32,
    pub memory_mb: u32,
    pub difficulty: String,
    pub gamemode: String,
    pub pvp: bool,
    pub white_list: bool,
    pub eula: bool,
    /// Version of the jar currently installed on disk, maintained by the app.
    pub jar_version: Option<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            version: DEFAULT_VERSION.to_string(),
            port: 25565,
            online_mode: false,
            motd: "A OneClient server".to_string(),
            max_players: 20,
            memory_mb: 2048,
            difficulty: "normal".to_string(),
            gamemode: "survival".to_string(),
            pvp: true,
            white_list: false,
            eula: false,
            jar_version: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub version: String,
    pub downloaded: u64,
    pub total: u64,
    pub percent: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServerSnapshot {
    pub config: ServerConfig,
    pub running: bool,
    pub ready: bool,
    pub starting: bool,
    pub stopping: bool,
    pub players: Vec<String>,
    pub logs: Vec<String>,
    pub error: Option<String>,
    pub download: Option<DownloadProgress>,
    pub local_ip: Option<String>,
    pub public_ip: Option<String>,
    pub public_ip_error: Option<String>,
    pub java_major: Option<u32>,
    pub data_dir: String,
    pub jar_installed: bool,
    pub jar_matches_config: bool,
}

#[derive(Default)]
struct Shared {
    running: bool,
    ready: bool,
    starting: bool,
    stopping: bool,
    players: Vec<String>,
    logs: Vec<String>,
    error: Option<String>,
    download: Option<DownloadProgress>,
    local_ip: Option<String>,
    public_ip: Option<String>,
    public_ip_error: Option<String>,
    java_major: Option<u32>,
    command_tx: Option<mpsc::UnboundedSender<RunnerCommand>>,
    run_id: u64,
}

struct Manager {
    shared: Arc<StdMutex<Shared>>,
    config: ServerConfig,
    dir: PathBuf,
}

fn lock_sync<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

fn server_dir() -> PathBuf {
    let base = oneclient_common::paths::data_dir()
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| std::env::temp_dir().join("oneclient-data"));
    base.join(SERVER_DIR)
}

impl Manager {
    fn load() -> Self {
        let dir = server_dir();
        let _ = std::fs::create_dir_all(&dir);
        let mut config = std::fs::read(dir.join("server.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<ServerConfig>(&bytes).ok())
            .unwrap_or_default();

        let eula_text = std::fs::read_to_string(dir.join("eula.txt")).unwrap_or_default();
        if eula_text
            .lines()
            .any(|line| line.trim().eq_ignore_ascii_case("eula=true"))
        {
            config.eula = true;
        }

        let local_ip = detect_local_ip();
        Self {
            shared: Arc::new(StdMutex::new(Shared {
                local_ip,
                ..Default::default()
            })),
            config,
            dir,
        }
    }

    fn save_config(&self) {
        let _ = std::fs::create_dir_all(&self.dir);
        if let Ok(bytes) = serde_json::to_vec_pretty(&self.config) {
            let _ = std::fs::write(self.dir.join("server.json"), bytes);
        }
    }
}

fn snapshot_of(manager: &Manager) -> ServerSnapshot {
    let shared = lock_sync(&manager.shared);
    let jar = manager.dir.join("server.jar");
    let jar_installed = jar.is_file();
    let jar_matches_config = jar_installed
        && manager.config.jar_version.as_deref() == Some(manager.config.version.as_str());
    ServerSnapshot {
        config: manager.config.clone(),
        running: shared.running,
        ready: shared.ready,
        starting: shared.starting,
        stopping: shared.stopping,
        players: shared.players.clone(),
        logs: shared.logs.clone(),
        error: shared.error.clone(),
        download: shared.download.clone(),
        local_ip: shared.local_ip.clone(),
        public_ip: shared.public_ip.clone(),
        public_ip_error: shared.public_ip_error.clone(),
        java_major: shared.java_major,
        data_dir: manager.dir.display().to_string(),
        jar_installed,
        jar_matches_config,
    }
}

/// Current state of the server, safe to call from the UI every frame.
pub async fn snapshot() -> ServerSnapshot {
    let manager = MANAGER.lock().await;
    snapshot_of(&manager)
}

fn normalize_config(mut config: ServerConfig) -> Result<ServerConfig, String> {
    config.version = config.version.trim().to_string();
    if config.version.is_empty() {
        return Err("Choose a Minecraft version first.".to_string());
    }
    if config.port == 0 {
        return Err("The port must be between 1 and 65535.".to_string());
    }
    if config.memory_mb < 512 {
        return Err("Give the server at least 512 MB of memory.".to_string());
    }
    config.memory_mb = config.memory_mb.min(65_536);
    config.max_players = config.max_players.clamp(1, 1000);
    config.motd = clean_property(&config.motd)
        .chars()
        .take(120)
        .collect::<String>();
    config.difficulty = config.difficulty.trim().to_ascii_lowercase();
    if !matches!(
        config.difficulty.as_str(),
        "peaceful" | "easy" | "normal" | "hard"
    ) {
        config.difficulty = "normal".to_string();
    }
    config.gamemode = config.gamemode.trim().to_ascii_lowercase();
    if !matches!(
        config.gamemode.as_str(),
        "survival" | "creative" | "adventure" | "spectator"
    ) {
        config.gamemode = "survival".to_string();
    }
    Ok(config)
}

fn clean_property(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch == '\n' || ch == '\r' || ch == '\0' { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .to_string()
}

fn bool_property(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

/// Update settings and immediately persist `server.properties` and `eula.txt`.
pub async fn update_config(config: ServerConfig) -> Result<ServerSnapshot, String> {
    let config = normalize_config(config)?;
    let mut manager = MANAGER.lock().await;
    let jar_version = manager.config.jar_version.clone();
    manager.config = ServerConfig {
        jar_version,
        ..config
    };
    write_server_files(&manager.dir, &manager.config)?;
    manager.save_config();
    Ok(snapshot_of(&manager))
}

fn write_server_files(dir: &Path, config: &ServerConfig) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|err| format!("Could not create the server folder: {err}"))?;

    let properties_path = dir.join("server.properties");
    let existing = std::fs::read_to_string(&properties_path).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') || trimmed.starts_with('!') {
            lines.push(line.to_string());
            continue;
        }
        let key = trimmed.split_once('=').map_or(trimmed, |(key, _)| key.trim());
        if !MANAGED_PROPERTIES.contains(&key) {
            lines.push(line.to_string());
        }
    }

    let managed: [(&str, String); 9] = [
        ("server-port", config.port.to_string()),
        ("server-ip", String::new()),
        ("online-mode", bool_property(config.online_mode).to_string()),
        ("motd", clean_property(&config.motd)),
        ("max-players", config.max_players.to_string()),
        ("difficulty", config.difficulty.clone()),
        ("gamemode", config.gamemode.clone()),
        ("pvp", bool_property(config.pvp).to_string()),
        ("white-list", bool_property(config.white_list).to_string()),
    ];
    for (key, value) in managed {
        lines.push(format!("{key}={value}"));
    }
    std::fs::write(&properties_path, format!("{}\n", lines.join("\n")))
        .map_err(|err| format!("Could not write server.properties: {err}"))?;

    let eula = if config.eula {
        "eula=true\n"
    } else {
        "eula=false\n"
    };
    std::fs::write(dir.join("eula.txt"), eula)
        .map_err(|err| format!("Could not write eula.txt: {err}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Mojang version metadata
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
struct LatestVersions {
    #[serde(default)]
    release: String,
}

#[derive(Debug, Clone, Deserialize)]
struct ManifestEntry {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    url: String,
}

#[derive(Debug, Clone, Deserialize)]
struct VersionManifest {
    #[serde(default)]
    latest: LatestVersions,
    #[serde(default)]
    versions: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, Deserialize)]
struct JavaVersionInfo {
    #[serde(rename = "majorVersion")]
    major_version: u32,
}

#[derive(Debug, Clone, Deserialize)]
struct ServerDownload {
    sha1: String,
    #[serde(default)]
    size: u64,
    url: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct VersionDownloads {
    #[serde(default)]
    server: Option<ServerDownload>,
}

#[derive(Debug, Clone, Deserialize)]
struct VersionJson {
    #[serde(rename = "javaVersion", default)]
    java_version: Option<JavaVersionInfo>,
    #[serde(default)]
    downloads: VersionDownloads,
}

async fn fetch_json<T: serde::de::DeserializeOwned>(url: &str) -> Result<T, String> {
    let response = HTTP
        .get(url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|err| format!("Request failed: {err}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("Request failed (HTTP {status})"));
    }
    response
        .json::<T>()
        .await
        .map_err(|err| format!("Invalid response: {err}"))
}

async fn manifest(force: bool) -> Result<VersionManifest, String> {
    if !force
        && let Some((at, cached)) = lock_sync(&MANIFEST_CACHE).clone()
        && at.elapsed() < MANIFEST_TTL
    {
        return Ok(cached);
    }
    let fresh: VersionManifest = fetch_json(MANIFEST_URL).await?;
    *lock_sync(&MANIFEST_CACHE) = Some((Instant::now(), fresh.clone()));
    Ok(fresh)
}

fn is_release(entry: &ManifestEntry) -> bool {
    entry.kind == "release"
}

/// Release ids from the Mojang manifest, newest first. The latest release is
/// moved to the front if Mojang's list ever disagrees.
pub async fn available_versions() -> Result<Vec<String>, String> {
    let manifest = manifest(false).await?;
    let mut versions: Vec<String> = manifest
        .versions
        .iter()
        .filter(|entry| is_release(entry))
        .map(|entry| entry.id.clone())
        .collect();
    if !manifest.latest.release.is_empty() {
        if let Some(index) = versions.iter().position(|id| id == &manifest.latest.release) {
            let latest = versions.remove(index);
            versions.insert(0, latest);
        } else {
            versions.insert(0, manifest.latest.release.clone());
        }
    }
    Ok(versions)
}

fn fallback_java_major(version: &str) -> u32 {
    let trimmed = version.trim();
    if let Some(rest) = trimmed.strip_prefix("1.") {
        let mut parts = rest.split('.').filter_map(|part| part.parse::<u32>().ok());
        let minor = parts.next().unwrap_or(0);
        let patch = parts.next().unwrap_or(0);
        return match minor {
            0..=16 => 8,
            17 => 16,
            18 => 17,
            20 if patch >= 5 => 21,
            20 => 17,
            21..=24 => 21,
            _ => 21,
        };
    }
    let major = trimmed
        .split('.')
        .next()
        .and_then(|part| part.parse::<u32>().ok())
        .unwrap_or(0);
    // The 2026 versioning scheme (26.x and later) targets Java 25.
    if major >= 26 { 25 } else { 21 }
}

/// The version to actually install. A configured id that Mojang does not list
/// (the built-in default can be ahead of, or behind, Mojang's real releases)
/// falls back to the latest release instead of failing the whole start.
fn pick_version(requested: &str, manifest: &VersionManifest) -> Option<String> {
    let requested = requested.trim();
    if manifest.versions.iter().any(|entry| entry.id == requested) {
        return Some(requested.to_string());
    }
    let latest = manifest.latest.release.as_str();
    if !latest.is_empty() && manifest.versions.iter().any(|entry| entry.id == latest) {
        return Some(latest.to_string());
    }
    manifest
        .versions
        .iter()
        .find(|entry| is_release(entry))
        .map(|entry| entry.id.clone())
}

/// Returns the version that was resolved (it can differ from `requested`),
/// its server download and the Java major version it needs.
async fn resolve_version(requested: &str) -> Result<(String, ServerDownload, u32), String> {
    let manifest = manifest(false).await?;
    let version = pick_version(requested, &manifest)
        .ok_or_else(|| "Mojang's version list has no release to download.".to_string())?;
    let entry = manifest
        .versions
        .iter()
        .find(|entry| entry.id == version)
        .ok_or_else(|| format!("Minecraft version {version} was not found in the Mojang manifest."))?;
    let detail: VersionJson = fetch_json(&entry.url).await?;
    let download = detail
        .downloads
        .server
        .ok_or_else(|| format!("Minecraft {version} does not provide a server download."))?;
    let java_major = detail
        .java_version
        .map(|java| java.major_version)
        .unwrap_or_else(|| fallback_java_major(&version));
    Ok((version, download, java_major))
}

// ---------------------------------------------------------------------------
// Jar download and verification
// ---------------------------------------------------------------------------

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

async fn sha1_file(path: &Path) -> Result<String, String> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|err| format!("Could not read server.jar: {err}"))?;
    let mut hasher = Sha1::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .map_err(|err| format!("Could not read server.jar: {err}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    Ok(hex(&digest))
}

fn set_download(shared: &Arc<StdMutex<Shared>>, progress: Option<DownloadProgress>) {
    lock_sync(shared).download = progress;
}

async fn ensure_jar(
    download: &ServerDownload,
    version: &str,
    dir: &Path,
    shared: &Arc<StdMutex<Shared>>,
) -> Result<(), String> {
    let jar = dir.join("server.jar");
    if jar.is_file()
        && let Ok(existing) = sha1_file(&jar).await
        && existing.eq_ignore_ascii_case(&download.sha1)
    {
        return Ok(());
    }

    std::fs::create_dir_all(dir).map_err(|err| format!("Could not create the server folder: {err}"))?;
    let tmp = dir.join("server.jar.download");
    let _ = std::fs::remove_file(&tmp);

    let total = if download.size > 0 { download.size } else { 0 };
    set_download(
        shared,
        Some(DownloadProgress {
            version: version.to_string(),
            downloaded: 0,
            total,
            percent: 0.0,
        }),
    );

    let result = download_jar(download, version, &tmp, total, shared).await;
    match result {
        Ok(()) => {
            let jar = dir.join("server.jar");
            let _ = std::fs::remove_file(&jar);
            if let Err(err) = tokio::fs::rename(&tmp, &jar).await {
                let _ = tokio::fs::remove_file(&tmp);
                set_download(shared, None);
                return Err(format!("Could not install server.jar: {err}"));
            }
            set_download(shared, None);
            Ok(())
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            set_download(shared, None);
            Err(err)
        }
    }
}

async fn download_jar(
    download: &ServerDownload,
    version: &str,
    destination: &Path,
    total: u64,
    shared: &Arc<StdMutex<Shared>>,
) -> Result<(), String> {
    let response = HTTP
        .get(&download.url)
        .timeout(Duration::from_secs(600))
        .send()
        .await
        .map_err(|err| format!("Could not download the server jar: {err}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("Could not download the server jar (HTTP {status})."));
    }
    let content_length = response.content_length().unwrap_or(0);
    let total = if total > 0 { total } else { content_length };

    let mut file = tokio::fs::File::create(destination)
        .await
        .map_err(|err| format!("Could not write server.jar: {err}"))?;
    let mut hasher = Sha1::new();
    let mut downloaded: u64 = 0;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| format!("Server jar download failed: {err}"))?;
        file.write_all(&chunk)
            .await
            .map_err(|err| format!("Could not write server.jar: {err}"))?;
        hasher.update(&chunk);
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        let percent = if total > 0 {
            (downloaded as f32 / total as f32 * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        set_download(
            shared,
            Some(DownloadProgress {
                version: version.to_string(),
                downloaded,
                total,
                percent,
            }),
        );
    }
    file.flush()
        .await
        .map_err(|err| format!("Could not write server.jar: {err}"))?;
    drop(file);

    let digest = hasher.finalize();
    let actual = hex(&digest);
    if !actual.eq_ignore_ascii_case(&download.sha1) {
        return Err(format!(
            "The downloaded server jar failed verification (expected {}, got {}).",
            download.sha1, actual
        ));
    }
    if download.size > 0 && downloaded != download.size {
        return Err(format!(
            "The downloaded server jar was incomplete ({} of {} bytes).",
            downloaded, download.size
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Starting, stopping and the console
// ---------------------------------------------------------------------------

enum RunnerCommand {
    Stdin(String),
    Stop,
    Kill,
}

struct Prepared {
    java_path: String,
    /// The version that was really installed; see `pick_version`.
    version: String,
}

async fn prepare_start(
    config: &ServerConfig,
    dir: &Path,
    shared: &Arc<StdMutex<Shared>>,
) -> Result<Prepared, String> {
    if !config.eula {
        return Err("Accept the Minecraft EULA before starting the server.".to_string());
    }
    let (version, download, java_major) = resolve_version(&config.version).await?;
    {
        lock_sync(shared).java_major = Some(java_major);
    }
    ensure_jar(&download, &version, dir, shared).await?;
    {
        let mut manager = MANAGER.lock().await;
        if manager.config.version == config.version {
            manager.config.version = version.clone();
            manager.config.jar_version = Some(version.clone());
            manager.save_config();
        }
    }
    write_server_files(dir, config)?;

    let launcher = crate::launcher::state().map_err(|err| format!("Launcher is not ready: {err}"))?;
    let runtime = launcher
        .java
        .prepare(java_major, true, true, true, None)
        .await
        .map_err(|err| format!("Could not prepare Java {java_major}: {err}"))?;
    Ok(Prepared {
        java_path: runtime.absolute_path,
        version,
    })
}

/// Download/prepare everything if needed and start the server process.
pub async fn start() -> Result<(), String> {
    let _start_guard = START_LOCK.lock().await;
    let (raw_config, dir, shared) = {
        let manager = MANAGER.lock().await;
        let mut state = lock_sync(&manager.shared);
        if state.running || state.starting {
            return Err("The server is already running or starting.".to_string());
        }
        state.starting = true;
        state.error = None;
        state.ready = false;
        state.stopping = false;
        state.players.clear();
        state.java_major = None;
        (manager.config.clone(), manager.dir.clone(), Arc::clone(&manager.shared))
    };

    let result = async {
        let mut config = normalize_config(raw_config)?;
        let prepared = prepare_start(&config, &dir, &shared).await?;
        config.version = prepared.version.clone();
        launch_process(prepared, &config, &dir, Arc::clone(&shared)).await
    }
    .await;

    if let Err(err) = result {
        let mut state = lock_sync(&shared);
        state.starting = false;
        state.running = false;
        state.stopping = false;
        state.error = Some(err.clone());
        return Err(err);
    }
    Ok(())
}

async fn launch_process(
    prepared: Prepared,
    config: &ServerConfig,
    dir: &Path,
    shared: Arc<StdMutex<Shared>>,
) -> Result<(), String> {
    let mut command = Command::new(&prepared.java_path);
    command
        .arg(format!("-Xms{}M", config.memory_mb))
        .arg(format!("-Xmx{}M", config.memory_mb))
        .arg("-jar")
        .arg("server.jar")
        .arg("nogui")
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(WINDOWS_NO_WINDOW);

    let mut child = command
        .spawn()
        .map_err(|err| format!("Could not start Java ({}): {err}", prepared.java_path))?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (tx, rx) = mpsc::unbounded_channel();

    let run_id = {
        let mut state = lock_sync(&shared);
        state.run_id = state.run_id.wrapping_add(1);
        state.starting = false;
        state.running = true;
        state.ready = false;
        state.stopping = false;
        state.players.clear();
        state.error = None;
        state.logs.clear();
        state.logs.push(format!(
            "[OneClient] Starting Minecraft {} on port {}",
            config.version, config.port
        ));
        state.command_tx = Some(tx);
        state.run_id
    };

    tokio::spawn(run_server(child, stdin, stdout, stderr, rx, shared, run_id));
    Ok(())
}

pub async fn stop() -> Result<(), String> {
    let sender = {
        let manager = MANAGER.lock().await;
        let state = lock_sync(&manager.shared);
        state.command_tx.clone()
    };
    let Some(sender) = sender else {
        return Err("The server is not running.".to_string());
    };
    sender
        .send(RunnerCommand::Stop)
        .map_err(|_| "The server is not running.".to_string())
}

pub async fn kill() -> Result<(), String> {
    let sender = {
        let manager = MANAGER.lock().await;
        let state = lock_sync(&manager.shared);
        state.command_tx.clone()
    };
    let Some(sender) = sender else {
        return Err("The server is not running.".to_string());
    };
    sender
        .send(RunnerCommand::Kill)
        .map_err(|_| "The server is not running.".to_string())
}

pub async fn send_command(line: String) -> Result<(), String> {
    let line = line.trim_end_matches(['\r', '\n']).to_string();
    if line.trim().is_empty() {
        return Ok(());
    }
    let sender = {
        let manager = MANAGER.lock().await;
        let state = lock_sync(&manager.shared);
        state.command_tx.clone()
    };
    let Some(sender) = sender else {
        return Err("The server is not running.".to_string());
    };
    sender
        .send(RunnerCommand::Stdin(line))
        .map_err(|_| "The server is not running.".to_string())
}

/// Refresh local and public IP addresses shown in the sharing panel.
pub async fn refresh_network() -> Result<(), String> {
    let local = detect_local_ip();
    let shared = {
        let manager = MANAGER.lock().await;
        Arc::clone(&manager.shared)
    };
    let public: Result<String, String> = async {
        let response = HTTP
            .get(PUBLIC_IP_URL)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .and_then(|response| response.error_for_status())
            .map_err(|err| err.to_string())?;
        let text = response.text().await.map_err(|err| err.to_string())?;
        let text = text.trim().to_string();
        if text.is_empty() {
            Err("The IP service returned an empty response.".to_string())
        } else {
            Ok(text)
        }
    }
    .await;
    let mut state = lock_sync(&shared);
    state.local_ip = local;
    match public {
        Ok(public_ip) => {
            state.public_ip = Some(public_ip);
            state.public_ip_error = None;
            Ok(())
        }
        Err(err) => {
            state.public_ip = None;
            state.public_ip_error = Some(err.clone());
            Err(err)
        }
    }
}

fn detect_local_ip() -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    let address = socket.local_addr().ok()?;
    let ip = address.ip();
    if ip.is_unspecified() || ip.is_loopback() {
        None
    } else {
        Some(ip.to_string())
    }
}

// ---------------------------------------------------------------------------
// Server process runner and log parsing
// ---------------------------------------------------------------------------

struct LogParser {
    awaiting_players: bool,
}

impl Default for LogParser {
    fn default() -> Self {
        Self {
            awaiting_players: false,
        }
    }
}

fn strip_ansi(line: &str) -> String {
    if !line.contains('\u{1b}') {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn log_message(line: &str) -> &str {
    if let Some(index) = line.rfind("]: ") {
        &line[index + 3..]
    } else {
        line
    }
}

fn looks_like_player_list(text: &str) -> bool {
    text.split(',').all(|name| {
        let name = name.trim();
        !name.is_empty()
            && name.len() <= 16
            && name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    })
}

fn parse_player_names(text: &str) -> Vec<String> {
    let trimmed = text.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("no players online") {
        return Vec::new();
    }
    let mut players = Vec::new();
    for name in trimmed.split(',') {
        let name = name.trim();
        if !name.is_empty() && !players.iter().any(|known| known == name) {
            players.push(name.to_string());
        }
    }
    players
}

fn handle_log_line(shared: &Arc<StdMutex<Shared>>, parser: &mut LogParser, raw_line: &str) {
    let cleaned = strip_ansi(raw_line);
    let clipped: String = cleaned.chars().take(MAX_LOG_LINE_CHARS).collect();
    let message = log_message(&clipped).to_string();

    let mut state = lock_sync(shared);
    state.logs.push(clipped);
    if state.logs.len() > MAX_LOG_LINES {
        let cut = state.logs.len() - MAX_LOG_LINES;
        state.logs.drain(..cut);
    }

    if message.starts_with("Done (") {
        state.ready = true;
        parser.awaiting_players = false;
        return;
    }

    if let Some(name) = message.strip_suffix(" joined the game") {
        let name = name.trim();
        if !name.is_empty() && !state.players.iter().any(|known| known == name) {
            state.players.push(name.to_string());
            parser.awaiting_players = false;
        }
        return;
    }

    if let Some(name) = message.strip_suffix(" left the game") {
        let name = name.trim();
        state.players.retain(|known| known != name);
        parser.awaiting_players = false;
        return;
    }

    if let Some(index) = message.find("players online:") {
        let rest = message[index + "players online:".len()..].trim();
        if rest.is_empty() {
            state.players.clear();
            parser.awaiting_players = true;
        } else {
            state.players = parse_player_names(rest);
            parser.awaiting_players = false;
        }
        return;
    }

    if parser.awaiting_players {
        parser.awaiting_players = false;
        let rest = message.trim();
        if looks_like_player_list(rest) {
            state.players = parse_player_names(rest);
        }
    }
}

async fn run_server(
    mut child: Child,
    mut stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    mut commands: mpsc::UnboundedReceiver<RunnerCommand>,
    shared: Arc<StdMutex<Shared>>,
    run_id: u64,
) {
    let mut stdout_lines = BufReader::new(stdout.expect("piped stdout")).lines();
    let mut stderr_lines = BufReader::new(stderr.expect("piped stderr")).lines();
    let mut parser = LogParser::default();

    let mut stdout_done = false;
    let mut stderr_done = false;
    let mut exited = false;
    let mut rx_open = true;
    let mut stopping = false;
    let mut killed = false;
    let mut stop_deadline: Option<tokio::time::Instant> = None;
    let mut exit_status: Option<String> = None;
    let mut exit_success = true;

    loop {
        if exited && stdout_done && stderr_done {
            break;
        }
        let wake = stop_deadline.unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(86_400));
        tokio::select! {
            line = stdout_lines.next_line(), if !stdout_done => {
                match line {
                    Ok(Some(line)) => handle_log_line(&shared, &mut parser, &line),
                    Ok(None) => stdout_done = true,
                    Err(_) => stdout_done = true,
                }
            }
            line = stderr_lines.next_line(), if !stderr_done => {
                match line {
                    Ok(Some(line)) => handle_log_line(&shared, &mut parser, &line),
                    Ok(None) => stderr_done = true,
                    Err(_) => stderr_done = true,
                }
            }
            command = commands.recv(), if rx_open => {
                match command {
                    Some(RunnerCommand::Stdin(line)) => {
                        if let Some(stdin) = stdin.as_mut() {
                            let _ = stdin.write_all(line.as_bytes()).await;
                            let _ = stdin.write_all(b"\n").await;
                            let _ = stdin.flush().await;
                        }
                    }
                    Some(RunnerCommand::Stop) => {
                        if !exited && !killed {
                            stopping = true;
                            {
                                let mut state = lock_sync(&shared);
                                if state.run_id == run_id {
                                    state.stopping = true;
                                }
                            }
                            if let Some(stdin) = stdin.as_mut() {
                                let _ = stdin.write_all(b"stop\n").await;
                                let _ = stdin.flush().await;
                            }
                            stop_deadline.get_or_insert_with(|| {
                                tokio::time::Instant::now() + STOP_TIMEOUT
                            });
                        }
                    }
                    Some(RunnerCommand::Kill) => {
                        if !exited {
                            stopping = true;
                            killed = true;
                            let _ = child.start_kill();
                        }
                    }
                    None => rx_open = false,
                }
            }
            status = child.wait(), if !exited => {
                exited = true;
                match status {
                    Ok(status) => {
                        exit_success = status.success();
                        exit_status = Some(status.to_string());
                    }
                    Err(err) => {
                        exit_success = false;
                        exit_status = Some(format!("wait failed: {err}"));
                    }
                }
            }
            _ = tokio::time::sleep_until(wake), if stop_deadline.is_some() && !exited => {
                stopping = true;
                killed = true;
                stop_deadline = None;
                handle_log_line(&shared, &mut parser, "[OneClient] Server did not stop within 15 seconds; killing it.");
                let _ = child.start_kill();
            }
        }
    }

    let mut state = lock_sync(&shared);
    if state.run_id != run_id {
        return;
    }
    if let Some(status) = &exit_status {
        state.logs.push(format!("[OneClient] Server process exited ({status})."));
    }
    state.running = false;
    state.ready = false;
    state.starting = false;
    state.stopping = false;
    state.players.clear();
    state.command_tx = None;
    if !stopping && !exit_success {
        state.error = Some(
            exit_status
                .as_deref()
                .map(|status| format!("The server exited unexpectedly ({status})."))
                .unwrap_or_else(|| "The server exited unexpectedly.".to_string()),
        );
    }
    if state.logs.len() > MAX_LOG_LINES {
        let cut = state.logs.len() - MAX_LOG_LINES;
        state.logs.drain(..cut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_version_falls_back_to_latest_release() {
        let entry = |id: &str, kind: &str| ManifestEntry {
            id: id.to_string(),
            kind: kind.to_string(),
            url: String::new(),
        };
        let manifest = VersionManifest {
            latest: LatestVersions {
                release: "26.4".to_string(),
            },
            versions: vec![
                entry("26.5-snapshot-1", "snapshot"),
                entry("26.4", "release"),
                entry("1.21.1", "release"),
            ],
        };
        assert_eq!(pick_version("1.21.1", &manifest).as_deref(), Some("1.21.1"));
        assert_eq!(pick_version(" 1.21.1 ", &manifest).as_deref(), Some("1.21.1"));
        assert_eq!(pick_version("26.4.1", &manifest).as_deref(), Some("26.4"));
        assert_eq!(pick_version("", &manifest).as_deref(), Some("26.4"));

        let no_latest = VersionManifest {
            latest: LatestVersions::default(),
            versions: manifest.versions.clone(),
        };
        assert_eq!(pick_version("nope", &no_latest).as_deref(), Some("26.4"));
        let empty = VersionManifest {
            latest: LatestVersions::default(),
            versions: Vec::new(),
        };
        assert_eq!(pick_version("26.4", &empty), None);
    }

    #[test]
    fn fallback_java_matches_mojang_requirements() {
        assert_eq!(fallback_java_major("1.16.5"), 8);
        assert_eq!(fallback_java_major("1.17.1"), 16);
        assert_eq!(fallback_java_major("1.18.2"), 17);
        assert_eq!(fallback_java_major("1.20.4"), 17);
        assert_eq!(fallback_java_major("1.20.6"), 21);
        assert_eq!(fallback_java_major("1.21.11"), 21);
        assert_eq!(fallback_java_major("26.4.1"), 25);
    }

    #[test]
    fn log_parser_tracks_players_ready_state_and_list_output() {
        let shared = Arc::new(StdMutex::new(Shared::default()));
        let mut parser = LogParser::default();
        handle_log_line(&shared, &mut parser, "[12:00:00] [Server thread/INFO]: Done (3.210s)! For help, type \"help\"");
        handle_log_line(&shared, &mut parser, "[12:00:05] [Server thread/INFO]: Steve joined the game");
        handle_log_line(&shared, &mut parser, "[12:00:09] [Server thread/INFO]: Alex joined the game");
        handle_log_line(&shared, &mut parser, "[12:00:12] [Server thread/INFO]: There are 2 of a max of 20 players online: Steve, Alex");

        let state = lock_sync(&shared);
        assert!(state.ready);
        assert_eq!(state.players, vec!["Steve".to_string(), "Alex".to_string()]);
        drop(state);

        handle_log_line(&shared, &mut parser, "[12:00:20] [Server thread/INFO]: Steve left the game");
        assert_eq!(lock_sync(&shared).players, vec!["Alex".to_string()]);

        handle_log_line(&shared, &mut parser, "[12:00:25] [Server thread/INFO]: There are 0 of a max of 20 players online:");
        assert!(parser.awaiting_players);
        handle_log_line(&shared, &mut parser, "[12:00:25] [Server thread/INFO]: ");
        assert!(lock_sync(&shared).players.is_empty());

        handle_log_line(&shared, &mut parser, "[12:00:30] [Server thread/INFO]: There are 2 of a max of 20 players online:");
        handle_log_line(&shared, &mut parser, "[12:00:30] [Server thread/INFO]: Steve, Alex");
        assert_eq!(
            lock_sync(&shared).players,
            vec!["Steve".to_string(), "Alex".to_string()]
        );
    }

    #[test]
    fn properties_merge_preserves_custom_keys_and_updates_managed_ones() {
        let dir = std::env::temp_dir().join(format!(
            "oneclient-server-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("server.properties"),
            "# header\nlevel-name=myworld\nserver-port=1234\nonline-mode=true\n",
        )
        .unwrap();

        let config = ServerConfig {
            port: 25570,
            online_mode: false,
            motd: "Hello\nWorld".to_string(),
            eula: true,
            ..ServerConfig::default()
        };
        write_server_files(&dir, &config).unwrap();
        let text = std::fs::read_to_string(dir.join("server.properties")).unwrap();
        assert!(text.contains("# header"));
        assert!(text.contains("level-name=myworld"));
        assert!(text.contains("server-port=25570"));
        assert!(!text.contains("server-port=1234"));
        assert!(text.contains("online-mode=false"));
        assert!(!text.contains("online-mode=true"));
        assert!(text.contains("motd=Hello World"));
        assert_eq!(std::fs::read_to_string(dir.join("eula.txt")).unwrap(), "eula=true\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
