//! `mcp.json` parsing (Claude Desktop's `mcpServers` format), command
//! resolution, and importing from Claude Desktop.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const EMPTY_CONFIG: &str = "{\n  \"mcpServers\": {}\n}\n";

/// One server entry. Unknown fields are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfig {
    /// Executable to launch (stdio transport). Missing for remote servers,
    /// which v1 does not support.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Tool names (as the server names them) that run without a prompt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_approve: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct McpConfig {
    #[serde(default, rename = "mcpServers")]
    pub mcp_servers: BTreeMap<String, ServerConfig>,
}

pub fn parse_config(text: &str) -> Result<McpConfig, String> {
    // Windows editors (Notepad) may save with a UTF-8 BOM.
    let text = text.trim_start_matches('\u{feff}');
    if text.trim().is_empty() {
        return Ok(McpConfig::default());
    }
    serde_json::from_str(text).map_err(|e| format!("invalid mcp.json: {e}"))
}

/// Create `{ "mcpServers": {} }` if the file does not exist.
pub fn ensure_config_file(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, EMPTY_CONFIG)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Editing mcp.json (raw JSON, so unknown fields survive)
// ---------------------------------------------------------------------------

fn edit(path: &Path, f: impl FnOnce(&mut serde_json::Map<String, Value>) -> Result<(), String>) -> Result<(), String> {
    ensure_config_file(path).map_err(|e| e.to_string())?;
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let text = text.trim_start_matches('\u{feff}');
    let mut root: Value = if text.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(text).map_err(|e| format!("invalid mcp.json: {e}"))?
    };
    let obj = root.as_object_mut().ok_or("mcp.json must be a JSON object")?;
    let servers = obj.entry("mcpServers").or_insert_with(|| serde_json::json!({}));
    let servers = servers.as_object_mut().ok_or("mcpServers in mcp.json is not an object")?;
    f(servers)?;
    let out = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())? + "\n";
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, out).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn server_mut<'a>(servers: &'a mut serde_json::Map<String, Value>, name: &str) -> Result<&'a mut serde_json::Map<String, Value>, String> {
    servers.get_mut(name).and_then(Value::as_object_mut).ok_or_else(|| format!("no server named '{name}' in mcp.json"))
}

pub fn add_server(path: &Path, name: &str, cfg: &ServerConfig) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 64 || name.contains(['/', '\\', ':']) {
        return Err("server name must be 1-64 characters without / \\ or :".into());
    }
    if cfg.command.as_deref().is_none_or(|c| c.trim().is_empty()) {
        return Err("command is required".into());
    }
    edit(path, |servers| {
        if servers.contains_key(name) {
            return Err(format!("a server named '{name}' already exists"));
        }
        servers.insert(name.to_string(), serde_json::to_value(cfg).map_err(|e| e.to_string())?);
        Ok(())
    })
}

pub fn remove_server(path: &Path, name: &str) -> Result<(), String> {
    edit(path, |servers| servers.remove(name).map(|_| ()).ok_or_else(|| format!("no server named '{name}' in mcp.json")))
}

pub fn set_disabled(path: &Path, name: &str, disabled: bool) -> Result<(), String> {
    edit(path, |servers| {
        let s = server_mut(servers, name)?;
        if disabled {
            s.insert("disabled".into(), Value::Bool(true));
        } else {
            s.remove("disabled");
        }
        Ok(())
    })
}

pub fn set_auto_approve(path: &Path, name: &str, tool: &str, allow: bool) -> Result<(), String> {
    edit(path, |servers| {
        let s = server_mut(servers, name)?;
        let list = s.entry("autoApprove").or_insert_with(|| serde_json::json!([]));
        let arr = list.as_array_mut().ok_or("autoApprove must be a list")?;
        arr.retain(|v| v.as_str() != Some(tool));
        if allow {
            arr.push(Value::String(tool.to_string()));
        }
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Command resolution
// ---------------------------------------------------------------------------

/// Find `command` on `path` the way a Windows shell would: try each
/// `PATHEXT` extension in each directory. Commands with a directory part or
/// an extension are checked as given. Returns the full path, so `npx`
/// resolves to `npx.cmd` (which `CreateProcess` would not find by itself).
pub fn resolve_windows(command: &str, path: &OsStr, pathext: &str, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let exts: Vec<String> = pathext
        .split(';')
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| e.starts_with('.'))
        .collect();
    let exts = if exts.is_empty() { vec![".com".into(), ".exe".into(), ".bat".into(), ".cmd".into()] } else { exts };
    let p = Path::new(command);
    let has_ext = p.extension().is_some();
    let candidates = |base: &Path| -> Vec<PathBuf> {
        let mut v = Vec::new();
        if has_ext {
            v.push(base.to_path_buf());
        }
        for e in &exts {
            let mut s = base.as_os_str().to_os_string();
            s.push(e);
            v.push(PathBuf::from(s));
        }
        v
    };
    if p.components().count() > 1 || p.is_absolute() {
        return candidates(p).into_iter().find(|c| exists(c));
    }
    for dir in std::env::split_paths(path) {
        if let Some(found) = candidates(&dir.join(command)).into_iter().find(|c| exists(c)) {
            return Some(found);
        }
    }
    None
}

/// Resolve a configured command to the program to spawn.
pub fn resolve_command(command: &str) -> Result<PathBuf, String> {
    if command.trim().is_empty() {
        return Err("command is empty".into());
    }
    if cfg!(windows) {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        resolve_windows(command, &path, &pathext, |p| p.is_file())
            .ok_or_else(|| format!("'{command}' was not found on PATH"))
    } else {
        Ok(PathBuf::from(command))
    }
}

// ---------------------------------------------------------------------------
// Import from Claude Desktop
// ---------------------------------------------------------------------------

/// Claude Desktop's config location for this OS.
pub fn claude_config_path() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("Claude").join("claude_desktop_config.json"))
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| {
            PathBuf::from(h).join("Library/Application Support/Claude/claude_desktop_config.json")
        })
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .map(|d| d.join("Claude").join("claude_desktop_config.json"))
    }
}

/// Copy servers from `theirs.mcpServers` into `ours.mcpServers`, keeping
/// existing names untouched. Works on raw JSON so unknown fields survive.
/// Returns the imported names.
pub fn merge_servers(ours: &mut Value, theirs: &Value) -> Result<Vec<String>, String> {
    let Some(src) = theirs.get("mcpServers").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };
    if !ours.is_object() {
        *ours = serde_json::json!({});
    }
    let root = ours.as_object_mut().unwrap();
    let dst = root.entry("mcpServers").or_insert_with(|| serde_json::json!({}));
    let dst = dst.as_object_mut().ok_or("mcpServers in mcp.json is not an object")?;
    let mut imported = Vec::new();
    for (name, cfg) in src {
        if !dst.contains_key(name) {
            dst.insert(name.clone(), cfg.clone());
            imported.push(name.clone());
        }
    }
    Ok(imported)
}

/// Import from `claude_path` into `our_path`. Returns imported names.
pub fn import_claude(our_path: &Path, claude_path: &Path) -> Result<Vec<String>, String> {
    let theirs_text = std::fs::read_to_string(claude_path)
        .map_err(|e| format!("could not read {}: {e}", claude_path.display()))?;
    let theirs: Value = serde_json::from_str(theirs_text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("invalid Claude config: {e}"))?;
    ensure_config_file(our_path).map_err(|e| e.to_string())?;
    let ours_text = std::fs::read_to_string(our_path).map_err(|e| e.to_string())?;
    let ours_text = ours_text.trim_start_matches('\u{feff}');
    let mut ours: Value = if ours_text.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(ours_text).map_err(|e| format!("invalid mcp.json: {e}"))?
    };
    let imported = merge_servers(&mut ours, &theirs)?;
    if !imported.is_empty() {
        let text = serde_json::to_string_pretty(&ours).map_err(|e| e.to_string())? + "\n";
        std::fs::write(our_path, text).map_err(|e| e.to_string())?;
    }
    Ok(imported)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[cfg(windows)]
    use std::collections::HashSet;

    #[test]
    fn parses_valid_config_with_optional_fields() {
        let c = parse_config(
            r#"{
              "mcpServers": {
                "fs": {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "C:/tmp"],
                       "env": {"DEBUG": "1"}, "autoApprove": ["read_file"], "unknownField": 1},
                "min": {"command": "mcp-echo"},
                "off": {"command": "x", "disabled": true},
                "remote": {"url": "https://example.com/mcp"}
              },
              "globalShortcut": "Ctrl+Space"
            }"#,
        )
        .unwrap();
        assert_eq!(c.mcp_servers.len(), 4);
        let fs = &c.mcp_servers["fs"];
        assert_eq!(fs.command.as_deref(), Some("npx"));
        assert_eq!(fs.args.len(), 3);
        assert_eq!(fs.env["DEBUG"], "1");
        assert_eq!(fs.auto_approve, vec!["read_file"]);
        assert!(!fs.disabled);
        let min = &c.mcp_servers["min"];
        assert!(min.args.is_empty() && min.env.is_empty() && min.auto_approve.is_empty());
        assert!(c.mcp_servers["off"].disabled);
        assert_eq!(c.mcp_servers["remote"].command, None);
    }

    #[test]
    fn empty_and_invalid_configs() {
        assert_eq!(parse_config("").unwrap(), McpConfig::default());
        assert_eq!(parse_config("{}").unwrap(), McpConfig::default());
        assert!(parse_config("{ not json").unwrap_err().contains("invalid mcp.json"));
        assert_eq!(parse_config("\u{feff}{\"mcpServers\": {\"a\": {\"command\": \"x\"}}}").unwrap().mcp_servers.len(), 1);
        assert!(parse_config(r#"{"mcpServers": {"x": {"args": "not-a-list"}}}"#).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_resolution_prefers_pathext_order() {
        let files: HashSet<PathBuf> = [
            r"C:\node\npx.cmd",
            r"C:\node\node.exe",
            r"C:\tools\uvx.exe",
            r"C:\tools\run.bat",
            r"D:\abs\server.cmd",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let exists = |p: &Path| files.contains(p);
        let path = std::env::join_paths([r"C:\missing", r"C:\node", r"C:\tools"]).unwrap();
        let ext = ".COM;.EXE;.BAT;.CMD";
        assert_eq!(resolve_windows("npx", &path, ext, exists), Some(PathBuf::from(r"C:\node\npx.cmd")));
        assert_eq!(resolve_windows("uvx", &path, ext, exists), Some(PathBuf::from(r"C:\tools\uvx.exe")));
        assert_eq!(resolve_windows("node.exe", &path, ext, exists), Some(PathBuf::from(r"C:\node\node.exe")));
        assert_eq!(resolve_windows("run", &path, ext, exists), Some(PathBuf::from(r"C:\tools\run.bat")));
        assert_eq!(resolve_windows(r"D:\abs\server", &path, ext, exists), Some(PathBuf::from(r"D:\abs\server.cmd")));
        assert_eq!(resolve_windows("nope", &path, ext, exists), None);
        // Empty PATHEXT falls back to the standard list.
        assert_eq!(resolve_windows("npx", &path, "", exists), Some(PathBuf::from(r"C:\node\npx.cmd")));
    }

    #[test]
    fn import_merges_without_overwriting() {
        let mut ours = json!({"mcpServers": {"fs": {"command": "mine"}}, "keep": true});
        let theirs = json!({"mcpServers": {
            "fs": {"command": "theirs"},
            "github": {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"], "env": {"TOKEN": "x"}}
        }});
        let imported = merge_servers(&mut ours, &theirs).unwrap();
        assert_eq!(imported, vec!["github"]);
        assert_eq!(ours["mcpServers"]["fs"]["command"], "mine");
        assert_eq!(ours["mcpServers"]["github"]["env"]["TOKEN"], "x");
        assert_eq!(ours["keep"], true);
        // Nothing to import.
        assert!(merge_servers(&mut ours, &json!({})).unwrap().is_empty());
        // Missing mcpServers on our side is created.
        let mut empty = json!({});
        assert_eq!(merge_servers(&mut empty, &theirs).unwrap().len(), 2);
    }

    #[test]
    fn import_from_files() {
        let dir = tempfile::tempdir().unwrap();
        let ours = dir.path().join("cfg").join("mcp.json");
        let claude = dir.path().join("claude_desktop_config.json");
        std::fs::write(&claude, r#"{"mcpServers": {"a": {"command": "x"}}}"#).unwrap();
        assert_eq!(import_claude(&ours, &claude).unwrap(), vec!["a"]);
        assert_eq!(parse_config(&std::fs::read_to_string(&ours).unwrap()).unwrap().mcp_servers.len(), 1);
        assert!(import_claude(&ours, &claude).unwrap().is_empty(), "second import is a no-op");
        assert!(import_claude(&ours, &dir.path().join("missing.json")).is_err());
    }

    #[test]
    fn edits_keep_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("mcp.json");
        std::fs::write(&p, r#"{"mcpServers": {"a": {"command": "x", "custom": 1}}, "other": true}"#).unwrap();
        let cfg = ServerConfig { command: Some("npx".into()), args: vec!["-y".into()], ..Default::default() };
        add_server(&p, "b", &cfg).unwrap();
        assert!(add_server(&p, "b", &cfg).is_err());
        assert!(add_server(&p, "bad/name", &cfg).is_err());
        set_auto_approve(&p, "a", "read", true).unwrap();
        set_auto_approve(&p, "a", "read", true).unwrap();
        set_disabled(&p, "a", true).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["other"], true);
        assert_eq!(v["mcpServers"]["a"]["custom"], 1);
        assert_eq!(v["mcpServers"]["a"]["autoApprove"], json!(["read"]));
        assert_eq!(v["mcpServers"]["a"]["disabled"], true);
        assert_eq!(v["mcpServers"]["b"]["command"], "npx");
        set_auto_approve(&p, "a", "read", false).unwrap();
        set_disabled(&p, "a", false).unwrap();
        remove_server(&p, "b").unwrap();
        let c = parse_config(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(c.mcp_servers.len(), 1);
        assert!(c.mcp_servers["a"].auto_approve.is_empty() && !c.mcp_servers["a"].disabled);
        assert!(remove_server(&p, "zzz").is_err());
    }

    #[test]
    fn ensure_creates_empty_config() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x").join("mcp.json");
        ensure_config_file(&p).unwrap();
        assert_eq!(parse_config(&std::fs::read_to_string(&p).unwrap()).unwrap(), McpConfig::default());
    }
}
