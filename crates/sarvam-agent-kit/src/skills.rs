//! Skills: folders with a `SKILL.md` (YAML frontmatter `name`, `description`).
//! Found in `~/.sarvam/skills/*/` and in each enabled plugin's `skills/*/`.
//! The model sees a catalogue in the system prompt and loads one with the
//! `load_skill` tool (read-only, no approval needed).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use sarvam_sdk::{Tool, ToolError, ToolRegistry};
use serde::Serialize;
use serde_json::{json, Value};

const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_LISTED_FILES: usize = 200;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillInfo {
    /// Unique id: `name` for user skills, `plugin:name` for plugin skills.
    pub id: String,
    pub name: String,
    pub description: String,
    /// `user` or the plugin id (`plugin@marketplace`).
    pub source: String,
    pub dir: String,
    pub enabled: bool,
}

/// Parse `---` frontmatter. Supports `key: value`, quoted values and
/// folded/literal (`>` / `|`) blocks, which covers SKILL.md in practice.
pub fn parse_frontmatter(text: &str) -> (BTreeMap<String, String>, &str) {
    let t = text.trim_start_matches('\u{feff}');
    let mut map = BTreeMap::new();
    let Some(rest) = t.strip_prefix("---").filter(|r| r.starts_with('\n') || r.starts_with("\r\n")) else {
        return (map, t);
    };
    let Some(end) = rest.find("\n---") else { return (map, t) };
    let header = &rest[..end];
    let after = &rest[end + 4..];
    let body = after.split_once('\n').map(|(_, b)| b).unwrap_or("");

    let lines: Vec<&str> = header.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        i += 1;
        if line.starts_with([' ', '\t']) || line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim();
        let value = if v == ">" || v == "|" || v.starts_with(">-") || v.starts_with("|-") || v == ">+" || v == "|+" {
            let mut block = Vec::new();
            while i < lines.len() && (lines[i].starts_with([' ', '\t']) || lines[i].trim().is_empty()) {
                block.push(lines[i].trim());
                i += 1;
            }
            let sep = if v.starts_with('>') { " " } else { "\n" };
            block.join(sep).trim().to_string()
        } else {
            unquote(v)
        };
        map.insert(k.trim().to_string(), value);
    }
    (map, body)
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    if v.len() >= 2 && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\''))) {
        v[1..v.len() - 1].replace("\\\"", "\"").replace("''", "'")
    } else {
        v.to_string()
    }
}

/// Skill folders directly under `dir`.
fn children(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.join("SKILL.md").is_file()).collect();
    dirs.sort();
    dirs
}

fn scan(dirs: Vec<PathBuf>, source: &str, prefix: Option<&str>, disabled: &[String], out: &mut Vec<SkillInfo>) {
    for d in dirs {
        let Ok(text) = std::fs::read_to_string(d.join("SKILL.md")) else { continue };
        let (fm, _) = parse_frontmatter(&text);
        let folder = d.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        let name = fm.get("name").filter(|n| !n.is_empty()).cloned().unwrap_or(folder);
        let id = match prefix {
            Some(p) => format!("{p}:{name}"),
            None => name.clone(),
        };
        if out.iter().any(|s| s.id == id) {
            continue;
        }
        out.push(SkillInfo {
            enabled: !disabled.contains(&id),
            id,
            name,
            description: fm.get("description").cloned().unwrap_or_default(),
            source: source.to_string(),
            dir: d.display().to_string(),
        });
    }
}

/// User skills in `user_dir`, then each enabled plugin's skills (ids
/// prefixed with the plugin name, as Claude does).
/// Skill locations a plugin contributes.
pub struct PluginSkills {
    pub id: String,
    pub short: String,
    /// Folders whose subfolders are skills.
    pub containers: Vec<PathBuf>,
    /// Folders that are themselves a skill.
    pub singles: Vec<PathBuf>,
}

pub fn discover(user_dir: &Path, plugins: &[PluginSkills], disabled: &[String]) -> Vec<SkillInfo> {
    let mut out = Vec::new();
    scan(children(user_dir), "user", None, disabled, &mut out);
    for p in plugins {
        let mut dirs: Vec<PathBuf> = p.containers.iter().flat_map(|c| children(c)).collect();
        dirs.extend(p.singles.iter().cloned());
        scan(dirs, &p.id, Some(&p.short), disabled, &mut out);
    }
    out
}

fn list_files(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.path());
        for e in entries {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(rel) = p.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
                if out.len() >= MAX_LISTED_FILES {
                    return out;
                }
            }
        }
    }
    out.sort();
    out
}

/// Read `rel` inside `root`, refusing anything that escapes it.
pub fn read_inside(root: &Path, rel: &str) -> Result<String, ToolError> {
    let root = root.canonicalize().map_err(|e| ToolError::execution(e.to_string()))?;
    let path = root.join(rel.trim_start_matches(['/', '\\']));
    let path = path.canonicalize().map_err(|_| ToolError::InvalidArguments(format!("no file '{rel}' in this skill")))?;
    if !path.starts_with(&root) || !path.is_file() {
        return Err(ToolError::InvalidArguments(format!("'{rel}' is not a file inside the skill")));
    }
    let len = path.metadata().map(|m| m.len()).unwrap_or(0);
    if len > MAX_FILE_BYTES {
        return Err(ToolError::execution(format!("file is {len} bytes; the limit is {MAX_FILE_BYTES}")));
    }
    let bytes = std::fs::read(&path).map_err(|e| ToolError::execution(e.to_string()))?;
    String::from_utf8(bytes).map_err(|_| ToolError::execution("file is not UTF-8 text"))
}

struct Catalog(Vec<SkillInfo>);

impl Catalog {
    fn find(&self, name: &str) -> Result<&SkillInfo, ToolError> {
        self.0
            .iter()
            .find(|s| s.id == name || s.name == name)
            .ok_or_else(|| ToolError::InvalidArguments(format!("no enabled skill named '{name}'")))
    }
}

fn arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| ToolError::InvalidArguments(format!("'{key}' is required")))
}

struct LoadSkill(Arc<Catalog>);
struct ReadSkillFile(Arc<Catalog>);

#[async_trait]
impl Tool for LoadSkill {
    fn name(&self) -> &str {
        "load_skill"
    }
    fn description(&self) -> &str {
        "Load the full instructions of one of your skills by name, plus the list of files it contains."
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {"name": {"type": "string", "description": "Skill name from the catalogue"}}, "required": ["name"]})
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let skill = self.0.find(arg(&args, "name")?)?.clone();
        tokio::task::spawn_blocking(move || {
            let dir = PathBuf::from(&skill.dir);
            let text = read_inside(&dir, "SKILL.md")?;
            let (_, body) = parse_frontmatter(&text);
            let files: Vec<String> = list_files(&dir).into_iter().filter(|f| f != "SKILL.md").collect();
            let mut out = format!("# Skill: {}\n\n{}", skill.id, body.trim());
            if !files.is_empty() {
                out.push_str("\n\n## Files in this skill (read with read_skill_file)\n");
                out.push_str(&files.iter().map(|f| format!("- {f}")).collect::<Vec<_>>().join("\n"));
            }
            Ok(out)
        })
        .await
        .map_err(|e| ToolError::execution(e.to_string()))?
    }
}

#[async_trait]
impl Tool for ReadSkillFile {
    fn name(&self) -> &str {
        "read_skill_file"
    }
    fn description(&self) -> &str {
        "Read a text file that belongs to one of your skills (for example reference/guide.md)."
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {
            "name": {"type": "string", "description": "Skill name"},
            "path": {"type": "string", "description": "Path relative to the skill folder"}
        }, "required": ["name", "path"]})
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let dir = PathBuf::from(&self.0.find(arg(&args, "name")?)?.dir);
        let rel = arg(&args, "path")?.to_string();
        tokio::task::spawn_blocking(move || read_inside(&dir, &rel))
            .await
            .map_err(|e| ToolError::execution(e.to_string()))?
    }
}

/// Register the skill tools when any enabled skill exists. Returns the
/// (name, description) catalogue for the system prompt.
pub fn register(reg: &mut ToolRegistry, skills: &[SkillInfo]) -> Vec<(String, String)> {
    let enabled: Vec<SkillInfo> = skills.iter().filter(|s| s.enabled).cloned().collect();
    if enabled.is_empty() {
        return Vec::new();
    }
    let catalog = Arc::new(Catalog(enabled));
    reg.register(Arc::new(LoadSkill(catalog.clone())));
    reg.register(Arc::new(ReadSkillFile(catalog.clone())));
    catalog.0.iter().map(|s| (s.id.clone(), s.description.clone())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn frontmatter_variants() {
        let (m, body) = parse_frontmatter("---\nname: pdf\ndescription: \"Work with PDFs: fill, merge\"\nlicense: MIT\n---\n# Body\ntext");
        assert_eq!(m["name"], "pdf");
        assert_eq!(m["description"], "Work with PDFs: fill, merge");
        assert_eq!(body, "# Body\ntext");
        let (m, _) = parse_frontmatter("\u{feff}---\r\nname: x\r\ndescription: >\r\n  line one\r\n  line two\r\n---\r\nbody");
        assert_eq!(m["name"], "x");
        assert_eq!(m["description"], "line one line two");
        let (m, body) = parse_frontmatter("no frontmatter");
        assert!(m.is_empty());
        assert_eq!(body, "no frontmatter");
    }

    #[tokio::test]
    async fn discovers_and_loads_skills_safely() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("skills");
        write(&user.join("notes/SKILL.md"), "---\nname: notes\ndescription: Take notes\n---\nUse bullet points.");
        write(&user.join("notes/reference/style.md"), "Short lines.");
        write(&user.join("not-a-skill/README.md"), "x");
        let plugin = dir.path().join("plug");
        write(&plugin.join("skills/pdf/SKILL.md"), "---\nname: pdf\ndescription: PDFs\n---\nPDF body");
        write(&dir.path().join("secret.txt"), "secret");

        let plug = PluginSkills {
            id: "docs@market".into(),
            short: "docs".into(),
            containers: vec![plugin.join("skills")],
            singles: vec![],
        };
        let skills = discover(&user, &[plug], &["docs:pdf".into()]);
        let ids: Vec<_> = skills.iter().map(|s| (s.id.as_str(), s.enabled, s.source.as_str())).collect();
        assert_eq!(ids, vec![("notes", true, "user"), ("docs:pdf", false, "docs@market")]);

        let mut reg = ToolRegistry::new();
        let catalog = register(&mut reg, &skills);
        assert_eq!(catalog, vec![("notes".to_string(), "Take notes".to_string())]);
        let load = reg.get("load_skill").unwrap();
        let text = load.execute(json!({"name": "notes"})).await.unwrap();
        assert!(text.contains("Use bullet points.") && text.contains("- reference/style.md"), "{text}");
        assert!(!text.contains("description: Take notes"));
        assert!(load.execute(json!({"name": "docs:pdf"})).await.is_err(), "disabled skill is not loadable");

        let read = reg.get("read_skill_file").unwrap();
        assert_eq!(read.execute(json!({"name": "notes", "path": "reference/style.md"})).await.unwrap(), "Short lines.");
        assert!(read.execute(json!({"name": "notes", "path": "../../secret.txt"})).await.is_err());
        assert!(read.execute(json!({"name": "notes", "path": "missing.md"})).await.is_err());

        let mut empty = ToolRegistry::new();
        assert!(register(&mut empty, &[]).is_empty());
        assert!(empty.is_empty());
    }
}
