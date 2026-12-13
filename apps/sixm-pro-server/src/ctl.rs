//! sixm-server TCP 控制通道（127.0.0.1:30121 JSON 行协议）与 server.toml 顶层键值维护。

use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static REQ_ID: AtomicU64 = AtomicU64::new(1);

pub fn call(addr: &str, token: &str, mut payload: Value) -> Result<Value, String> {
    let parsed: SocketAddr = addr
        .trim()
        .parse()
        .map_err(|_| format!("控制地址无效：{addr}"))?;
    let id = REQ_ID.fetch_add(1, Ordering::Relaxed);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("token".into(), json!(token));
        obj.insert("id".into(), json!(id));
    }
    let stream = TcpStream::connect_timeout(&parsed, Duration::from_millis(800))
        .map_err(|e| format!("无法连接控制通道 {addr}：{e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let mut writer = stream.try_clone().map_err(|e| e.to_string())?;
    let line = format!("{payload}\n");
    writer.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    writer.flush().ok();

    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    reader
        .read_line(&mut reply)
        .map_err(|e| format!("读取控制回执失败：{e}"))?;
    let v: Value =
        serde_json::from_str(&reply).map_err(|e| format!("解析控制回执失败：{e}"))?;
    if v.get("ok").and_then(Value::as_bool) != Some(true) {
        let err = v
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("控制命令被拒绝");
        return Err(err.to_string());
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

/// 简单可靠的 `server.toml` 顶层读写器，保证 `control`/`bind`/`max_players`/`password`
/// 永远位于第一个 `[section]` 之前。
pub struct TomlDoc {
    pub lines: Vec<String>,
}

impl TomlDoc {
    pub fn load(path: &Path) -> Self {
        let text = fs::read_to_string(path).unwrap_or_default();
        let lines = text.lines().map(|l| l.trim_end_matches('\r').to_string()).collect();
        Self { lines }
    }

    pub fn get_top_str(&self, key: &str) -> Option<String> {
        self.get_top_raw(key)
            .map(|val| val.trim_matches(|c| matches!(c, '"' | '\'')).to_string())
    }

    pub fn get_top_raw(&self, key: &str) -> Option<String> {
        for line in &self.lines {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                break;
            }
            if trimmed.starts_with('#') || trimmed.is_empty() {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim() == key {
                    let val = v.split('#').next().unwrap_or("").trim();
                    return Some(val.to_string());
                }
            }
        }
        None
    }

    pub fn get_top_str_list(&self, key: &str) -> Option<Vec<String>> {
        let raw = self.get_top_raw(key)?;
        serde_json::from_str::<Vec<String>>(&raw).ok()
    }

    pub fn set_top_raw(&mut self, key: &str, raw_value: &str) {
        let new_line = format!("{key} = {raw_value}");
        let mut first_section = self.lines.len();
        for (idx, line) in self.lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                first_section = idx;
                break;
            }
            if let Some((k, _)) = trimmed.trim_start_matches('#').trim().split_once('=') {
                if k.trim() == key && !trimmed.starts_with('#') {
                    self.lines[idx] = new_line;
                    return;
                }
            }
        }
        self.lines.insert(first_section, new_line);
    }

    pub fn remove_top(&mut self, key: &str) {
        let mut out = Vec::with_capacity(self.lines.len());
        let mut in_top = true;
        for line in self.lines.drain(..) {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                in_top = false;
            }
            if in_top && !trimmed.starts_with('#') {
                if let Some((k, _)) = trimmed.split_once('=') {
                    if k.trim() == key {
                        continue;
                    }
                }
            }
            out.push(line);
        }
        self.lines = out;
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let body = if self.lines.is_empty() {
            String::new()
        } else {
            format!("{}\r\n", self.lines.join("\r\n"))
        };
        fs::write(path, body).map_err(|e| format!("写入 {} 失败：{e}", path.display()))
    }
}

pub fn read_control_token(server_dir: &Path) -> String {
    fs::read_to_string(server_dir.join("control.token"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub fn parse_bind_port(bind: &str) -> u16 {
    bind.trim()
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(30120)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_doc_places_control_before_first_table() {
        let p = std::env::temp_dir().join("sixm_pro_toml_test.toml");
        fs::write(&p, "bind = \"0.0.0.0:30120\"\n\n[list]\nenabled = false\n").unwrap();
        let mut doc = TomlDoc::load(&p);
        doc.set_top_raw("control", "\"127.0.0.1:30121\"");
        doc.set_top_raw("max_players", "16");
        doc.save(&p).unwrap();

        let saved = fs::read_to_string(&p).unwrap();
        let ctrl_pos = saved.find("control = \"127.0.0.1:30121\"").unwrap();
        let list_pos = saved.find("[list]").unwrap();
        assert!(ctrl_pos < list_pos, "control 必须在 [list] 之前");
        let doc2 = TomlDoc::load(&p);
        assert_eq!(doc2.get_top_str("control").as_deref(), Some("127.0.0.1:30121"));
        assert_eq!(doc2.get_top_str("max_players").as_deref(), Some("16"));
        let _ = fs::remove_file(&p);
    }
}
