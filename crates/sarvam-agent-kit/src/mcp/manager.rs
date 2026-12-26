//! Local MCP host: reads `mcp.json`, spawns stdio servers with `rmcp`, and
//! tracks their status and tools.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use rmcp::model::Tool as McpToolDef;
use rmcp::service::RunningService;
use rmcp::transport::child_process::TokioChildProcess;
use rmcp::{Peer, RoleClient, ServiceExt};
use serde::Serialize;
use serde_json::Value;
use tokio::io::AsyncBufReadExt;

use super::config::{self, ServerConfig};

/// How long a server gets to start and list its tools (npx may download).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(90);
const STDERR_LINES: usize = 20;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolMeta {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

impl From<&McpToolDef> for ToolMeta {
    fn from(t: &McpToolDef) -> Self {
        ToolMeta {
            name: t.name.to_string(),
            description: t.description.as_deref().unwrap_or_default().to_string(),
            input_schema: Value::Object((*t.input_schema).clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ServerStatus {
    Starting,
    Connected { tools: Vec<ToolMeta> },
    Failed { error: String },
    Disabled,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfo {
    pub name: String,
    pub command: String,
    pub status: ServerStatus,
    pub auto_approve: Vec<String>,
    /// `None` for servers from `mcp.json`, else the plugin id.
    pub plugin: Option<String>,
}

/// A server contributed by a plugin.
#[derive(Debug, Clone)]
pub struct ExtraServer {
    pub key: String,
    pub plugin_id: String,
    pub config: ServerConfig,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpStatus {
    pub config_path: String,
    pub config_error: Option<String>,
    pub servers: Vec<ServerInfo>,
}

/// A connected server's tool, ready to wrap as an agent tool.
#[derive(Clone)]
pub struct ConnectedTool {
    pub server: String,
    pub tool: ToolMeta,
    pub auto_approve: bool,
    pub peer: Peer<RoleClient>,
}

struct Entry {
    config: ServerConfig,
    status: ServerStatus,
    peer: Option<Peer<RoleClient>>,
    plugin: Option<String>,
}

pub type Service = RunningService<RoleClient, ()>;

#[derive(Default)]
struct Inner {
    generation: u64,
    config_error: Option<String>,
    entries: BTreeMap<String, Entry>,
}

pub struct McpManager {
    config_path: PathBuf,
    inner: RwLock<Inner>,
    services: Mutex<Vec<Service>>,
    extra: RwLock<Vec<ExtraServer>>,
    reload_lock: tokio::sync::Mutex<()>,
}

impl McpManager {
    pub fn new(config_path: PathBuf) -> Self {
        McpManager {
            config_path,
            inner: RwLock::new(Inner::default()),
            services: Mutex::new(Vec::new()),
            extra: RwLock::new(Vec::new()),
            reload_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Change a running server's auto-approve list without restarting it.
    pub fn patch_auto_approve(&self, server: &str, tool: &str, allow: bool) {
        let mut inner = self.inner.write().unwrap_or_else(|p| p.into_inner());
        if let Some(e) = inner.entries.get_mut(server) {
            e.config.auto_approve.retain(|t| t != tool);
            if allow {
                e.config.auto_approve.push(tool.to_string());
            }
        }
    }

    /// Plugin servers for the next reload (set `disabled` for those the user
    /// has not turned on).
    pub fn set_extra_servers(&self, servers: Vec<ExtraServer>) {
        *self.extra.write().unwrap_or_else(|p| p.into_inner()) = servers;
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn status(&self) -> McpStatus {
        let inner = self.inner.read().unwrap_or_else(|p| p.into_inner());
        McpStatus {
            config_path: self.config_path.display().to_string(),
            config_error: inner.config_error.clone(),
            servers: inner
                .entries
                .iter()
                .map(|(name, e)| ServerInfo {
                    name: name.clone(),
                    command: describe_command(&e.config),
                    status: e.status.clone(),
                    auto_approve: e.config.auto_approve.clone(),
                    plugin: e.plugin.clone(),
                })
                .collect(),
        }
    }

    /// Every tool of every connected server.
    pub fn connected_tools(&self) -> Vec<ConnectedTool> {
        let inner = self.inner.read().unwrap_or_else(|p| p.into_inner());
        let mut out = Vec::new();
        for (server, e) in &inner.entries {
            if let (ServerStatus::Connected { tools }, Some(peer)) = (&e.status, &e.peer) {
                for t in tools {
                    out.push(ConnectedTool {
                        server: server.clone(),
                        tool: t.clone(),
                        auto_approve: e.config.auto_approve.iter().any(|a| a == &t.name),
                        peer: peer.clone(),
                    });
                }
            }
        }
        out
    }

    /// Stop everything, re-read `mcp.json` and connect to every enabled
    /// server concurrently. Returns when all servers connected or failed.
    pub async fn reload(&self) -> McpStatus {
        let _g = self.reload_lock.lock().await;
        self.shutdown().await;
        let extra = self.extra.read().unwrap_or_else(|p| p.into_inner()).clone();
        let parsed = config::ensure_config_file(&self.config_path)
            .map_err(|e| format!("could not create {}: {e}", self.config_path.display()))
            .and_then(|_| std::fs::read_to_string(&self.config_path).map_err(|e| e.to_string()))
            .and_then(|text| config::parse_config(&text));

        let (generation, to_start) = {
            let mut inner = self.inner.write().unwrap_or_else(|p| p.into_inner());
            inner.generation += 1;
            inner.entries.clear();
            inner.config_error = None;
            let mut to_start = Vec::new();
            match parsed {
                Ok(cfg) => {
                    for (name, sc) in cfg.mcp_servers {
                        let status = if sc.disabled { ServerStatus::Disabled } else { ServerStatus::Starting };
                        if !sc.disabled {
                            to_start.push((name.clone(), sc.clone()));
                        }
                        inner.entries.insert(name, Entry { config: sc, status, peer: None, plugin: None });
                    }
                }
                Err(e) => inner.config_error = Some(e),
            }
            for x in extra {
                if inner.entries.contains_key(&x.key) {
                    continue;
                }
                let status = if x.config.disabled { ServerStatus::Disabled } else { ServerStatus::Starting };
                if !x.config.disabled {
                    to_start.push((x.key.clone(), x.config.clone()));
                }
                inner.entries.insert(x.key, Entry { config: x.config, status, peer: None, plugin: Some(x.plugin_id) });
            }
            (inner.generation, to_start)
        };

        let results = futures::future::join_all(to_start.into_iter().map(|(name, sc)| async move {
            let r = match tokio::time::timeout(CONNECT_TIMEOUT, connect(&sc)).await {
                Ok(r) => r,
                Err(_) => Err(format!("timed out after {}s while starting", CONNECT_TIMEOUT.as_secs())),
            };
            (name, r)
        }))
        .await;

        let mut keep = Vec::new();
        {
            let mut inner = self.inner.write().unwrap_or_else(|p| p.into_inner());
            let current = inner.generation == generation;
            for (name, r) in results {
                match r {
                    Ok((service, tools)) if current => {
                        if let Some(e) = inner.entries.get_mut(&name) {
                            e.peer = Some(service.peer().clone());
                            e.status = ServerStatus::Connected { tools };
                        }
                        keep.push(service);
                    }
                    // A newer reload started meanwhile: drop (and kill) this one.
                    Ok((service, _)) => drop(service),
                    Err(error) => {
                        if let (true, Some(e)) = (current, inner.entries.get_mut(&name)) {
                            e.status = ServerStatus::Failed { error };
                        }
                    }
                }
            }
        }
        self.services.lock().unwrap_or_else(|p| p.into_inner()).extend(keep);
        self.status()
    }

    /// Close every client connection; child processes are killed.
    pub async fn shutdown(&self) {
        let services: Vec<Service> = std::mem::take(&mut *self.services.lock().unwrap_or_else(|p| p.into_inner()));
        {
            let mut inner = self.inner.write().unwrap_or_else(|p| p.into_inner());
            for e in inner.entries.values_mut() {
                e.peer = None;
            }
        }
        futures::future::join_all(services.into_iter().map(|s| async move {
            let _ = tokio::time::timeout(Duration::from_secs(5), s.cancel()).await;
        }))
        .await;
    }

}

fn describe_command(c: &ServerConfig) -> String {
    match &c.command {
        Some(cmd) => std::iter::once(cmd.as_str()).chain(c.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" "),
        None => "(no command)".into(),
    }
}

/// Spawn one server and list its tools.
pub async fn connect(sc: &ServerConfig) -> Result<(Service, Vec<ToolMeta>), String> {
    let command = sc.command.as_deref().ok_or("only stdio servers (with a \"command\") are supported")?;
    let program = config::resolve_command(command)?;

    let mut cmd = tokio::process::Command::new(&program);
    cmd.args(&sc.args).envs(&sc.env).kill_on_drop(true);
    let mut wrapped = process_wrap::tokio::CommandWrap::from(cmd);
    wrapped.wrap(process_wrap::tokio::KillOnDrop);
    #[cfg(windows)]
    wrapped.wrap(process_wrap::tokio::CreationFlags(CREATE_NO_WINDOW));

    let (transport, stderr) = TokioChildProcess::builder(wrapped)
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to start '{}': {e}", program.display()))?;

    // Drain stderr so the child never blocks on a full pipe; keep the tail
    // for error messages.
    let tail = Arc::new(Mutex::new(VecDeque::new()));
    if let Some(stderr) = stderr {
        let tail = tail.clone();
        tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut t = tail.lock().unwrap_or_else(|p| p.into_inner());
                if t.len() == STDERR_LINES {
                    t.pop_front();
                }
                t.push_back(line);
            }
        });
    }
    let with_stderr = |msg: String| {
        let t = tail.lock().unwrap_or_else(|p| p.into_inner());
        if t.is_empty() {
            msg
        } else {
            format!("{msg}\n{}", t.iter().cloned().collect::<Vec<_>>().join("\n"))
        }
    };

    let service = ().serve(transport).await.map_err(|e| with_stderr(format!("MCP handshake failed: {e}")))?;
    let tools = service.list_all_tools().await.map_err(|e| with_stderr(format!("tools/list failed: {e}")))?;
    Ok((service, tools.iter().map(ToolMeta::from).collect()))
}

/// Connect to a remote server over streamable HTTP and list its tools.
/// `bearer` is sent as `Authorization: Bearer <token>`; `headers` go with
/// every request.
pub async fn connect_url(url: &str, bearer: Option<&str>, headers: &[(String, String)]) -> Result<(Service, Vec<ToolMeta>), String> {
    use rmcp::transport::streamable_http_client::{StreamableHttpClientTransport, StreamableHttpClientTransportConfig};
    let mut cfg = StreamableHttpClientTransportConfig::with_uri(url.to_string());
    if let Some(b) = bearer {
        cfg = cfg.auth_header(b.to_string());
    }
    if !headers.is_empty() {
        let mut map = std::collections::HashMap::new();
        for (k, v) in headers {
            let name = http::HeaderName::from_bytes(k.as_bytes()).map_err(|_| format!("'{k}' is not a valid header name"))?;
            let mut value = http::HeaderValue::from_str(v).map_err(|_| format!("the value of header '{k}' has characters a header can't hold"))?;
            value.set_sensitive(true);
            map.insert(name, value);
        }
        cfg = cfg.custom_headers(map);
    }
    let transport = StreamableHttpClientTransport::from_config(cfg);
    let service = tokio::time::timeout(CONNECT_TIMEOUT, ().serve(transport))
        .await
        .map_err(|_| "timed out while connecting".to_string())?
        .map_err(|e| format!("MCP handshake failed: {e}"))?;
    let tools = service.list_all_tools().await.map_err(|e| format!("tools/list failed: {e}"))?;
    Ok((service, tools.iter().map(ToolMeta::from).collect()))
}

/// On macOS/Linux, GUI apps do not inherit the login shell's PATH (nvm,
/// Homebrew), so `npx`/`uvx` are not found. Ask the user's shell for it.
/// (Same approach as the `fix-path-env` crate, which is not on crates.io.)
pub fn fix_path_env() {
    #[cfg(not(windows))]
    {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let out = std::process::Command::new(shell)
            .args(["-ilc", "printf '__PATH__%s__END__' \"$PATH\""])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        if let Ok(out) = out {
            let s = String::from_utf8_lossy(&out.stdout);
            if let Some(path) = s.split("__PATH__").nth(1).and_then(|r| r.split("__END__").next()) {
                if !path.is_empty() {
                    std::env::set_var("PATH", path);
                }
            }
        }
    }
}

/// Build (if needed) and locate the `mcp-echo` test server.
#[doc(hidden)]
pub fn mcp_echo_path() -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let status = std::process::Command::new(cargo)
            .args(["build", "-q", "-p", "mcp-echo"])
            .current_dir(&root)
            .status()
            .expect("run cargo build -p mcp-echo");
        assert!(status.success(), "building mcp-echo failed");
        let exe = if cfg!(windows) { "mcp-echo.exe" } else { "mcp-echo" };
        let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("target"));
        let p = target.join("debug").join(exe);
        assert!(p.exists(), "{} missing", p.display());
        p.canonicalize().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_config(dir: &Path, json: Value) -> PathBuf {
        let p = dir.join("mcp.json");
        std::fs::write(&p, serde_json::to_string_pretty(&json).unwrap()).unwrap();
        p
    }

    #[tokio::test]
    async fn connects_to_mcp_echo_and_lists_two_tools() {
        let exe = mcp_echo_path();
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(
            dir.path(),
            serde_json::json!({"mcpServers": {
                "mcp-echo": {"command": exe.to_string_lossy(), "autoApprove": ["add"]},
                "broken": {"command": "definitely-not-a-real-binary-xyz"},
                "off": {"command": "whatever", "disabled": true},
                "remote": {"url": "https://example.com/mcp"}
            }}),
        );
        let m = McpManager::new(path);
        let status = m.reload().await;
        assert_eq!(status.config_error, None);
        let by_name: BTreeMap<_, _> = status.servers.iter().map(|s| (s.name.as_str(), &s.status)).collect();
        match by_name["mcp-echo"] {
            ServerStatus::Connected { tools } => {
                let mut names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
                names.sort();
                assert_eq!(names, vec!["add", "echo"]);
                let echo = tools.iter().find(|t| t.name == "echo").unwrap();
                assert!(echo.input_schema["properties"]["text"].is_object());
            }
            other => panic!("mcp-echo not connected: {other:?}"),
        }
        assert!(matches!(by_name["broken"], ServerStatus::Failed { error } if error.contains("not found") || error.contains("failed to start")));
        assert_eq!(by_name["off"], &ServerStatus::Disabled);
        assert!(matches!(by_name["remote"], ServerStatus::Failed { error } if error.contains("stdio")));

        let tools = m.connected_tools();
        assert_eq!(tools.len(), 2);
        assert!(tools.iter().find(|t| t.tool.name == "add").unwrap().auto_approve);
        assert!(!tools.iter().find(|t| t.tool.name == "echo").unwrap().auto_approve);

        m.shutdown().await;
        assert!(m.connected_tools().is_empty());
    }

    #[tokio::test]
    async fn invalid_config_is_reported_and_missing_file_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("mcp.json");
        std::fs::write(&p, "{ nope").unwrap();
        let m = McpManager::new(p.clone());
        let s = m.reload().await;
        assert!(s.config_error.unwrap().contains("invalid mcp.json"));
        assert!(s.servers.is_empty());

        let p2 = dir.path().join("new").join("mcp.json");
        let m2 = McpManager::new(p2.clone());
        let s2 = m2.reload().await;
        assert_eq!(s2.config_error, None);
        assert!(p2.exists());
    }
}
