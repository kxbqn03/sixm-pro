//! ChmlFrp v2 内网穿透集成模块：
//! - 登录态管理（本机 `auth.json` 持久化、OAuth2 一次性 `refresh_token` 自动轮换、浏览器 SSO 票提取）
//! - 面板 Token 绑定、UDP 隧道拉取与端口对齐、全节点加载与延迟测速
//! - 自动生成/转换 `frpc.ini`、一键安装官方 `frpc.exe` 0.51.2、粘贴 `frpc.ini` 兜底

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sixm_pro_core::updater;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Cursor, Read};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use zip::ZipArchive;

const CHML_API_BASE: &str = "https://cf-v2.uapis.cn";
const FRP_DOWNLOAD_URL: &str =
    "https://github.com/fatedier/frp/releases/download/v0.51.2/frp_0.51.2_windows_amd64.zip";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ChmlAuth {
    pub jwt: String,
    pub refresh: String,
    pub token: String,
    pub user: String,
    pub login_at: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ChmlTunnel {
    pub name: String,
    pub node: String,
    pub tunnel_type: String,
    pub local_ip: String,
    pub local_port: u16,
    pub remote_port: u16,
    pub ip: String,
    pub node_ip: String,
    pub dorp: String,
    pub addr: String,
    pub online: bool,
    pub state_label: String,
    pub ping_ms: Option<u32>,
    pub port_match: bool,
    pub is_local: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ChmlNode {
    pub name: String,
    pub area: String,
    pub group: String,
    pub udp: bool,
    pub host: String,
    pub ping_ms: Option<u32>,
}

#[derive(Clone, Serialize)]
pub struct ChmlState {
    pub logged_in: bool,
    pub user: String,
    pub login_at: String,
    pub status_text: String,
    pub status_kind: String,
    pub has_token: bool,
    pub launcher_running: bool,
    pub selected_tunnel: String,
    pub selected_node: String,
    pub port_mismatch_hint: String,
    pub tunnels: Vec<ChmlTunnel>,
    pub nodes: Vec<ChmlNode>,
    pub testing_nodes: bool,
    pub installing_frpc: bool,
}

impl Default for ChmlState {
    fn default() -> Self {
        Self {
            logged_in: false,
            user: String::new(),
            login_at: String::new(),
            status_text: "未读取登录 · 点「登录账号」或直接粘贴面板 Token".into(),
            status_kind: "idle".into(),
            has_token: false,
            launcher_running: false,
            selected_tunnel: String::new(),
            selected_node: String::new(),
            port_mismatch_hint: String::new(),
            tunnels: Vec::new(),
            nodes: Vec::new(),
            testing_nodes: false,
            installing_frpc: false,
        }
    }
}

pub fn auth_path(server_dir: &Path) -> PathBuf {
    if !server_dir.as_os_str().is_empty() && server_dir.is_dir() {
        return server_dir.join("auth.json");
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("sixm-pro-server").join("auth.json")
}

pub fn load_auth(server_dir: &Path) -> ChmlAuth {
    let p = auth_path(server_dir);
    if let Ok(text) = fs::read_to_string(&p) {
        if let Ok(a) = serde_json::from_str::<ChmlAuth>(&text) {
            return a;
        }
    }
    ChmlAuth::default()
}

pub fn save_auth(server_dir: &Path, auth: &ChmlAuth) {
    let p = auth_path(server_dir);
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(auth) {
        let tmp = p.with_extension(format!("tmp-{}", std::process::id()));
        if fs::write(&tmp, &text).is_ok() {
            if fs::rename(&tmp, &p).is_err() {
                let _ = fs::remove_file(&tmp);
                let _ = fs::write(&p, &text);
            }
        }
    }
}

pub fn drop_auth(server_dir: &Path) {
    let p = auth_path(server_dir);
    let _ = fs::remove_file(p);
}

fn val_str(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn url_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn build_url(path: &str, params: &[(&str, &str)]) -> String {
    let mut u = format!("{CHML_API_BASE}{path}");
    for (i, (k, v)) in params.iter().enumerate() {
        u.push(if i == 0 { '?' } else { '&' });
        u.push_str(&url_encode_component(k));
        u.push('=');
        u.push_str(&url_encode_component(v));
    }
    u
}

fn curl_exec(args: &[&str]) -> Result<String, String> {
    let out = Command::new("curl.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("无法调用 curl.exe：{e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if stdout.trim().is_empty() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "ChmlFrp 接口无返回".into()
        } else {
            format!("网络请求失败：{err}")
        });
    }
    Ok(stdout)
}

fn api_get_raw(path: &str, jwt: Option<&str>, params: &[(&str, &str)]) -> Result<String, String> {
    let url = build_url(path, params);
    let mut req = updater::http_agent()
        .get(&url)
        .header("Accept", "application/json");
    if let Some(j) = jwt.filter(|s| !s.is_empty()) {
        req = req.header("Authorization", &format!("Bearer {j}"));
    }
    match req.call() {
        Ok(resp) => {
            if let Ok(text) = resp.into_body().read_to_string() {
                if !text.trim().is_empty() {
                    return Ok(text);
                }
            }
        }
        Err(_) => {}
    }
    let mut args = vec!["-sS", "--max-time", "18", "-H", "Accept: application/json"];
    let auth_header;
    if let Some(j) = jwt.filter(|s| !s.is_empty()) {
        auth_header = format!("Authorization: Bearer {j}");
        args.push("-H");
        args.push(&auth_header);
    }
    args.push(&url);
    curl_exec(&args)
}

fn api_post_json(path: &str, body: &Value) -> Result<String, String> {
    let url = format!("{CHML_API_BASE}{path}");
    let json_text = serde_json::to_string(body).map_err(|e| e.to_string())?;
    match updater::http_agent()
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .send(json_text.as_bytes())
    {
        Ok(resp) => {
            if let Ok(text) = resp.into_body().read_to_string() {
                if !text.trim().is_empty() {
                    return Ok(text);
                }
            }
        }
        Err(_) => {}
    }
    let tmp = std::env::temp_dir().join(format!("sixm_chml_{}.json", std::process::id()));
    fs::write(&tmp, json_text.as_bytes()).map_err(|e| e.to_string())?;
    let data_arg = format!("@{}", tmp.display());
    let res = curl_exec(&[
        "-sS",
        "--max-time",
        "20",
        "-H",
        "Content-Type: application/json",
        "--data-binary",
        &data_arg,
        &url,
    ]);
    let _ = fs::remove_file(&tmp);
    res
}

fn parse_chml_json(raw: &str) -> Result<Value, String> {
    serde_json::from_str::<Value>(raw.trim()).map_err(|e| format!("ChmlFrp 返回格式异常：{e}"))
}

fn ensure_success(v: &Value) -> Result<(), String> {
    let state = val_str(v, "state");
    if state == "success" {
        return Ok(());
    }
    let msg = val_str(v, "msg");
    let message = val_str(v, "message");
    Err(if !msg.is_empty() {
        msg
    } else if !message.is_empty() {
        message
    } else {
        "ChmlFrp 接口返回失败".into()
    })
}

pub fn refresh_jwt(refresh_token: &str) -> Result<(String, Option<String>), String> {
    let body = serde_json::json!({ "refresh_token": refresh_token.trim() });
    let raw = api_post_json("/sso/refresh", &body)?;
    let v = parse_chml_json(&raw)?;
    if let Some(data) = v.get("data") {
        let access = val_str(data, "access_token");
        if !access.is_empty() {
            let next_rt = val_str(data, "refresh_token");
            return Ok((
                access,
                (!next_rt.is_empty()).then_some(next_rt),
            ));
        }
    }
    let msg = val_str(&v, "message");
    let msg2 = val_str(&v, "msg");
    Err(if !msg.is_empty() {
        msg
    } else if !msg2.is_empty() {
        msg2
    } else {
        "登录态续期失败".into()
    })
}

pub fn userinfo_jwt(jwt: &str) -> Result<String, String> {
    let raw = api_get_raw("/userinfo", Some(jwt), &[])?;
    let v = parse_chml_json(&raw)?;
    ensure_success(&v)?;
    Ok(v.get("data")
        .map(|d| val_str(d, "username"))
        .unwrap_or_default())
}

pub fn addr_from_fields(dorp: &str, ip: &str) -> String {
    let dorp = dorp.trim();
    let ip = ip.trim();
    if dorp.is_empty() {
        return String::new();
    }
    if dorp.contains(':') || dorp.contains('.') {
        return dorp.to_string();
    }
    if ip.is_empty() {
        return String::new();
    }
    format!("{ip}:{dorp}")
}

pub fn is_ipv4(host: &str) -> bool {
    let host = host.trim();
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| p.parse::<u8>().is_ok())
}

pub fn pick_preferred_addr(tunnels: &[ChmlTunnel], current_public: &str) -> Option<String> {
    let cur_host = current_public
        .rsplit_once(':')
        .map_or(current_public, |(h, _)| h)
        .trim();
    let weak = cur_host.is_empty() || is_ipv4(cur_host);
    if !weak {
        return None;
    }
    for t in tunnels {
        if t.addr.is_empty() {
            continue;
        }
        let host = t.addr.rsplit_once(':').map_or(t.addr.as_str(), |(h, _)| h).trim();
        if !host.is_empty() && !is_ipv4(host) {
            return Some(t.addr.clone());
        }
    }
    tunnels.first().map(|t| t.addr.clone()).filter(|s| !s.is_empty())
}

fn tunnels_from_array(arr: &[Value], bind_port: u16, is_local: bool) -> Vec<ChmlTunnel> {
    let mut out = Vec::new();
    for item in arr {
        let typ = val_str(item, "type").to_ascii_uppercase();
        if typ != "UDP" {
            continue;
        }
        let local_port = val_str(item, "nport").parse::<u16>().unwrap_or(0);
        let dorp = val_str(item, "dorp");
        let remote_port = dorp
            .rsplit_once(':')
            .map_or(dorp.as_str(), |(_, p)| p)
            .parse::<u16>()
            .unwrap_or(0);
        let ip = val_str(item, "ip");
        let addr = addr_from_fields(&dorp, &ip);
        let state = val_str(item, "state");
        let online = state.eq_ignore_ascii_case("online") || state.eq_ignore_ascii_case("local");
        let state_label = if is_local || state.eq_ignore_ascii_case("local") {
            "本机启动器".into()
        } else if online {
            "在线".into()
        } else {
            "离线".into()
        };
        out.push(ChmlTunnel {
            name: val_str(item, "name"),
            node: val_str(item, "node"),
            tunnel_type: typ,
            local_ip: {
                let l = val_str(item, "localip");
                if l.is_empty() { "127.0.0.1".into() } else { l }
            },
            local_port,
            remote_port,
            ip,
            node_ip: val_str(item, "node_ip"),
            dorp,
            addr,
            online,
            state_label,
            ping_ms: None,
            port_match: local_port > 0 && local_port == bind_port,
            is_local,
        });
    }
    out
}

pub fn fetch_tunnels_jwt(jwt: &str, bind_port: u16) -> Result<Vec<ChmlTunnel>, String> {
    let raw = api_get_raw("/tunnel", Some(jwt), &[])?;
    let v = parse_chml_json(&raw)?;
    ensure_success(&v)?;
    let arr = v.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(tunnels_from_array(&arr, bind_port, false))
}

pub fn fetch_tunnels_token(token: &str, bind_port: u16) -> Result<Vec<ChmlTunnel>, String> {
    let raw = api_get_raw("/tunnel", None, &[("token", token.trim())])?;
    let v = parse_chml_json(&raw)?;
    ensure_success(&v)?;
    let arr = v.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(tunnels_from_array(&arr, bind_port, false))
}

pub fn create_udp_tunnel(
    token: &str,
    name: &str,
    node: &str,
    local_port: u16,
    remote_port: u16,
) -> Result<(), String> {
    if token.trim().is_empty() {
        return Err("新建隧道需要面板 Token（请打开 ChmlFrp 面板个人信息页复制并绑定）".into());
    }
    if node.trim().is_empty() {
        return Err("请先选择或填写节点名称（可点「节点测速」挑选）".into());
    }
    let clean_name = if name.trim().is_empty() { "sixm-room" } else { name.trim() };
    let body = serde_json::json!({
        "token": token.trim(),
        "tunnelname": clean_name,
        "node": node.trim(),
        "localip": "127.0.0.1",
        "porttype": "udp",
        "localport": local_port,
        "remoteport": remote_port,
        "encryption": "false",
        "compression": "false",
    });
    let raw = api_post_json("/create_tunnel", &body)?;
    let v = parse_chml_json(&raw)?;
    ensure_success(&v)
}

pub fn fetch_tunnel_config(token: &str, node: &str, tunnel_name: &str) -> Result<String, String> {
    let raw = api_get_raw(
        "/tunnel_config",
        None,
        &[
            ("token", token.trim()),
            ("node", node.trim()),
            ("tunnel_names", tunnel_name.trim()),
        ],
    )?;
    let v = parse_chml_json(&raw)?;
    ensure_success(&v)?;
    let text = val_str(&v, "data");
    if text.trim().is_empty() {
        return Err("ChmlFrp 返回了空的 frpc 配置".into());
    }
    Ok(text)
}

pub fn extract_refresh_tokens_from_bytes(buf: &[u8]) -> Vec<String> {
    let s = String::from_utf8_lossy(buf);
    let key = "\"refreshToken\":\"";
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(idx) = s[pos..].find(key) {
        let start = pos + idx + key.len();
        if let Some(end_rel) = s[start..].find('"') {
            let candidate = &s[start..start + end_rel];
            if candidate.len() >= 20
                && candidate
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
                && !out.iter().any(|x| x == candidate)
            {
                out.push(candidate.to_string());
            }
            pos = start + end_rel + 1;
        } else {
            break;
        }
    }
    out.reverse();
    out
}

pub fn find_browser_refresh_tokens(server_dir: &Path) -> Vec<String> {
    let mut leveldb_dirs = Vec::new();
    if !server_dir.as_os_str().is_empty() {
        leveldb_dirs.push(
            server_dir
                .join("chml-login")
                .join("Default")
                .join("Local Storage")
                .join("leveldb"),
        );
    }
    for env_key in ["LOCALAPPDATA", "APPDATA"] {
        if let Some(base) = std::env::var_os(env_key).map(PathBuf::from) {
            for rel in [
                r"Google\Chrome\User Data",
                r"Microsoft\Edge\User Data",
                r"Doubao\User Data",
                r"DoubaoBrowser\User Data",
            ] {
                let root = base.join(rel);
                if !root.is_dir() {
                    continue;
                }
                leveldb_dirs.push(root.join("Local Storage").join("leveldb"));
                if let Ok(rd) = fs::read_dir(&root) {
                    for e in rd.flatten() {
                        if e.path().is_dir() {
                            leveldb_dirs.push(e.path().join("Local Storage").join("leveldb"));
                        }
                    }
                }
            }
        }
    }

    let mut out = Vec::new();
    for d in leveldb_dirs {
        if !d.is_dir() {
            continue;
        }
        let Ok(rd) = fs::read_dir(&d) else { continue };
        let mut files: Vec<(PathBuf, std::time::SystemTime)> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let ext = p.extension()?.to_string_lossy().to_ascii_lowercase();
                if ext != "ldb" && ext != "log" {
                    return None;
                }
                let modified = e.metadata().ok()?.modified().ok()?;
                Some((p, modified))
            })
            .collect();
        files.sort_by(|a, b| b.1.cmp(&a.1));
        for (file_path, _) in files.into_iter().take(12) {
            if let Ok(bytes) = fs::read(&file_path) {
                for rt in extract_refresh_tokens_from_bytes(&bytes) {
                    if !out.contains(&rt) {
                        out.push(rt);
                    }
                }
            }
        }
    }
    out
}

pub fn read_or_renew_login(
    server_dir: &Path,
    bind_port: u16,
    scan_browsers: bool,
) -> Result<(ChmlAuth, Vec<ChmlTunnel>), String> {
    let mut auth = load_auth(server_dir);

    if !auth.jwt.is_empty() {
        if let Ok(user) = userinfo_jwt(&auth.jwt) {
            if !user.is_empty() {
                auth.user = user;
            }
            if let Ok(tunnels) = fetch_tunnels_jwt(&auth.jwt, bind_port) {
                save_auth(server_dir, &auth);
                return Ok((auth, tunnels));
            }
        }
    }

    if !auth.refresh.is_empty() {
        match refresh_jwt(&auth.refresh) {
            Ok((jwt, next_rt)) => {
                auth.jwt = jwt;
                if let Some(rt) = next_rt {
                    auth.refresh = rt;
                }
                auth.login_at = sixm_pro_core::epoch_millis_stamp();
                save_auth(server_dir, &auth);
                if let Ok(user) = userinfo_jwt(&auth.jwt) {
                    if !user.is_empty() {
                        auth.user = user;
                        save_auth(server_dir, &auth);
                    }
                }
                let tunnels = fetch_tunnels_jwt(&auth.jwt, bind_port)?;
                return Ok((auth, tunnels));
            }
            Err(e) => {
                if e.to_ascii_lowercase().contains("invalid") {
                    auth.refresh.clear();
                    save_auth(server_dir, &auth);
                }
                if !scan_browsers && auth.token.is_empty() {
                    return Err(format!("登录票已过期：{e}"));
                }
            }
        }
    }

    if scan_browsers {
        let candidates = find_browser_refresh_tokens(server_dir);
        for rt in candidates {
            if let Ok((jwt, next_rt)) = refresh_jwt(&rt) {
                auth.jwt = jwt;
                auth.refresh = next_rt.unwrap_or(rt);
                auth.login_at = sixm_pro_core::epoch_millis_stamp();
                save_auth(server_dir, &auth);
                if let Ok(user) = userinfo_jwt(&auth.jwt) {
                    if !user.is_empty() {
                        auth.user = user;
                        save_auth(server_dir, &auth);
                    }
                }
                let tunnels = fetch_tunnels_jwt(&auth.jwt, bind_port)?;
                return Ok((auth, tunnels));
            }
        }
        return Err("浏览器里暂未找到 ChmlFrp 登录票，请点「登录账号」登录后再读取".into());
    }

    if !auth.token.is_empty() {
        let tunnels = fetch_tunnels_token(&auth.token, bind_port)?;
        return Ok((auth, tunnels));
    }

    Err("未登录 ChmlFrp".into())
}

pub fn launcher_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("net.chmlfrp.launcher"))
        .filter(|p| p.is_dir())
}

fn rx_capture(text: &str, key: &str, quoted: bool) -> String {
    for line in text.lines() {
        let l = line.trim();
        if let Some((k, v)) = l.split_once('=') {
            if k.trim().eq_ignore_ascii_case(key) {
                let v = v.trim();
                if quoted {
                    return v.trim_matches('"').trim_matches('\'').to_string();
                }
                return v
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_matches('"')
                    .to_string();
            }
        }
    }
    String::new()
}

pub fn convert_launcher_toml_to_ini(toml_text: &str) -> Result<(String, usize), String> {
    let addr = rx_capture(toml_text, "serverAddr", true);
    let port = rx_capture(toml_text, "serverPort", false);
    let user = rx_capture(toml_text, "user", true);
    let tk = rx_capture(toml_text, "token", true);
    if addr.is_empty() || port.is_empty() {
        return Err("启动器配置缺少 serverAddr 或 serverPort".into());
    }

    let mut sb = String::new();
    sb.push_str("[common]\r\n");
    sb.push_str(&format!("server_addr = {addr}\r\n"));
    sb.push_str(&format!("server_port = {port}\r\n"));
    if !user.is_empty() {
        sb.push_str(&format!("user = {user}\r\n"));
    }
    sb.push_str(&format!(
        "token = {}\r\n",
        if tk.is_empty() { "ChmlFrpToken" } else { &tk }
    ));
    sb.push_str("tls_enable = false\r\n");
    sb.push_str("tcp_mux = true\r\n");
    sb.push_str("pool_count = 5\r\n");

    let mut count = 0usize;
    let blocks: Vec<&str> = toml_text.split("[[proxies]]").skip(1).collect();
    for block in blocks {
        let body = block.split('[').next().unwrap_or(block);
        let name = rx_capture(body, "name", true);
        let ptype = rx_capture(body, "type", true);
        let lip = rx_capture(body, "localIP", true);
        let lp = rx_capture(body, "localPort", false);
        let rp = rx_capture(body, "remotePort", false);
        if name.is_empty() || lp.is_empty() {
            continue;
        }
        sb.push_str("\r\n[");
        sb.push_str(&name);
        sb.push_str("]\r\n");
        sb.push_str(&format!(
            "type = {}\r\n",
            if ptype.is_empty() { "udp" } else { &ptype }
        ));
        sb.push_str(&format!(
            "local_ip = {}\r\n",
            if lip.is_empty() { "127.0.0.1" } else { &lip }
        ));
        sb.push_str(&format!("local_port = {lp}\r\n"));
        if !rp.is_empty() {
            sb.push_str(&format!("remote_port = {rp}\r\n"));
        }
        count += 1;
    }
    if count == 0 {
        return Err("启动器配置里没有有效的代理段".into());
    }
    Ok((sb, count))
}

pub fn read_launcher_tunnels(bind_port: u16) -> Result<(Vec<ChmlTunnel>, Option<String>), String> {
    let dir = launcher_dir().ok_or_else(|| "未检测到本机 ChmlFrp 启动器配置目录".to_owned())?;
    let rd = fs::read_dir(&dir).map_err(|e| format!("读取启动器目录失败：{e}"))?;
    let mut toml_files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("g_") && n.ends_with(".toml"))
        })
        .collect();
    if toml_files.is_empty() {
        return Err("ChmlFrpLauncher 中尚未启动过任何隧道（找不到 g_*.toml）".into());
    }
    toml_files.sort();
    let txt = fs::read_to_string(&toml_files[0]).map_err(|e| e.to_string())?;
    let server = rx_capture(&txt, "serverAddr", true);
    let mut out = Vec::new();
    for block in txt.split("[[proxies]]").skip(1) {
        let body = block.split('[').next().unwrap_or(block);
        let name = rx_capture(body, "name", true);
        let typ = rx_capture(body, "type", true).to_ascii_uppercase();
        if !typ.is_empty() && typ != "UDP" {
            continue;
        }
        let lp = rx_capture(body, "localPort", false).parse::<u16>().unwrap_or(0);
        let rp_str = rx_capture(body, "remotePort", false);
        let rp = rp_str.parse::<u16>().unwrap_or(0);
        if name.is_empty() {
            continue;
        }
        let addr = addr_from_fields(&rp_str, &server);
        out.push(ChmlTunnel {
            name,
            node: server.clone(),
            tunnel_type: if typ.is_empty() { "UDP".into() } else { typ },
            local_ip: {
                let l = rx_capture(body, "localIP", true);
                if l.is_empty() { "127.0.0.1".into() } else { l }
            },
            local_port: lp,
            remote_port: rp,
            ip: server.clone(),
            node_ip: server.clone(),
            dorp: rp_str,
            addr,
            online: true,
            state_label: "本机启动器".into(),
            ping_ms: None,
            port_match: lp > 0 && lp == bind_port,
            is_local: true,
        });
    }
    let ini = convert_launcher_toml_to_ini(&txt).ok().map(|(s, _)| s);
    Ok((out, ini))
}

pub fn ensure_frpc_ini(
    server_dir: &Path,
    auth: &ChmlAuth,
    selected: Option<&ChmlTunnel>,
) -> Result<(), String> {
    let ini_path = server_dir.join("frpc.ini");
    if !auth.token.is_empty() {
        if let Some(t) = selected {
            if !t.is_local && !t.node.is_empty() && !t.name.is_empty() {
                if let Ok(cfg) = fetch_tunnel_config(&auth.token, &t.node, &t.name) {
                    fs::write(&ini_path, cfg.as_bytes()).map_err(|e| e.to_string())?;
                    return Ok(());
                }
            }
        }
    }
    if ini_path.is_file() {
        return Ok(());
    }
    if let Ok((_, Some(ini))) = read_launcher_tunnels(30120) {
        fs::write(&ini_path, ini.as_bytes()).map_err(|e| e.to_string())?;
        return Ok(());
    }
    Err("缺少 frpc.ini：请先粘贴面板 Token、或在 ChmlFrpLauncher 启动一次隧道、或直接粘贴 frpc.ini".into())
}

#[derive(Debug, PartialEq, Eq)]
pub struct PastedIniResult {
    pub addr: String,
    pub local_port: u16,
    pub tunnel_type: String,
    pub wrote_ini: bool,
    pub port_mismatch: bool,
}

pub fn parse_pasted_frpc_ini(raw: &str, bind_port: u16) -> Result<PastedIniResult, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请粘贴面板 frpc.ini 内容，或直接粘贴「域名:端口」".into());
    }
    let mut server_addr = String::new();
    let mut remote_port = String::new();
    let mut local_port_s = String::new();
    let mut t_type = String::new();
    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') || l.starts_with(';') || l.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim().trim_matches('"').trim_matches('\'').to_string();
            match k.as_str() {
                "server_addr" => server_addr = v,
                "remote_port" => remote_port = v,
                "local_port" => local_port_s = v,
                "type" => t_type = v,
                _ => {}
            }
        }
    }
    if server_addr.is_empty() {
        let first = trimmed.lines().next().unwrap_or("").trim();
        if first.contains(':') && !first.contains('=') {
            let clean = first
                .trim_start_matches("connect ")
                .trim_start_matches("sixm://join/")
                .split('?')
                .next()
                .unwrap_or(first)
                .trim()
                .to_string();
            return Ok(PastedIniResult {
                addr: clean,
                local_port: bind_port,
                tunnel_type: "udp".into(),
                wrote_ini: false,
                port_mismatch: false,
            });
        }
        return Err("未解析到 server_addr 或 域名:端口".into());
    }
    if remote_port.parse::<u16>().is_err() {
        return Err("配置中缺少有效的 remote_port".into());
    }
    let local_port = local_port_s.parse::<u16>().unwrap_or(0);
    let t_low = if t_type.is_empty() { "udp".into() } else { t_type.to_ascii_lowercase() };
    let port_mismatch = t_low != "udp" || (local_port > 0 && local_port != bind_port);
    Ok(PastedIniResult {
        addr: format!("{server_addr}:{remote_port}"),
        local_port,
        tunnel_type: t_low,
        wrote_ini: true,
        port_mismatch,
    })
}

pub fn apply_pasted_ini(server_dir: &Path, raw: &str, bind_port: u16) -> Result<PastedIniResult, String> {
    let res = parse_pasted_frpc_ini(raw, bind_port)?;
    if res.wrote_ini && !server_dir.as_os_str().is_empty() {
        let normalized = raw.replace("\r\n", "\n").replace('\n', "\r\n");
        fs::write(server_dir.join("frpc.ini"), normalized.as_bytes())
            .map_err(|e| format!("写入 frpc.ini 失败：{e}"))?;
    }
    Ok(res)
}

pub fn frpc_ini_local_port(server_dir: &Path) -> Option<u16> {
    let text = fs::read_to_string(server_dir.join("frpc.ini")).ok()?;
    for line in text.lines() {
        let l = line.trim();
        if let Some((k, v)) = l.split_once('=') {
            if k.trim().eq_ignore_ascii_case("local_port") {
                if let Ok(p) = v.trim().parse::<u16>() {
                    return Some(p);
                }
            }
        }
    }
    None
}

pub fn install_frpc_exe(server_dir: &Path) -> Result<String, String> {
    let dest = server_dir.join("frpc.exe");
    if dest.is_file() {
        let kb = fs::metadata(&dest).map(|m| m.len() / 1024).unwrap_or(0);
        return Ok(format!("当前目录已存在 frpc.exe（{kb} KB），无需重复安装"));
    }
    let bytes = updater::download_bytes_with_mirror(FRP_DOWNLOAD_URL)?;
    if bytes.len() < 2 || bytes[0] != 0x50 || bytes[1] != 0x4B {
        return Err("下载的官方 frp 包不是有效 ZIP 压缩文件".into());
    }
    let mut arch = ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("解压 frp 失败：{e}"))?;
    for i in 0..arch.len() {
        let mut entry = arch.by_index(i).map_err(|e| e.to_string())?;
        let name = entry.name().replace('\\', "/");
        if name.ends_with("/frpc.exe") || name.eq_ignore_ascii_case("frpc.exe") {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
            fs::write(&dest, &buf).map_err(|e| format!("保存 frpc.exe 失败：{e}"))?;
            return Ok(format!(
                "已安装官方 frpc 0.51.2（{} KB）",
                buf.len() / 1024
            ));
        }
    }
    Err("下载包内未找到 frpc.exe".into())
}

pub fn probe_host_ms(host: &str) -> Option<u32> {
    let clean = host.trim();
    if clean.is_empty() {
        return None;
    }
    // 1) 优先用系统 ping 获取 ICMP 真实 RTT（不挑节点开放端口）
    if let Ok(out) = Command::new("ping")
        .args(["-n", "1", "-w", "900", clean])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        for token in stdout.split_whitespace() {
            let lower = token.to_ascii_lowercase();
            if let Some(rest) = lower
                .strip_prefix("time=")
                .or_else(|| lower.strip_prefix("时间="))
                .or_else(|| lower.strip_prefix("time<"))
                .or_else(|| lower.strip_prefix("时间<"))
            {
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(ms) = digits.parse::<u32>() {
                    return Some(ms.max(1));
                }
            }
        }
    }
    // 2) 回退快速 TCP 探测常见 frp 控制端口
    for port in [7000u16, 7200, 80, 443] {
        let addr_s = format!("{clean}:{port}");
        if let Ok(addrs) = addr_s.to_socket_addrs() {
            for sa in addrs.take(1) {
                let start = Instant::now();
                if TcpStream::connect_timeout(&sa, Duration::from_millis(850)).is_ok() {
                    return Some(start.elapsed().as_millis().max(1) as u32);
                }
            }
        }
    }
    None
}

pub fn probe_tunnels_latency(tunnels: &mut [ChmlTunnel]) {
    let handles: Vec<_> = tunnels
        .iter()
        .map(|t| {
            let host = if !t.node_ip.trim().is_empty() {
                t.node_ip.trim().to_string()
            } else if !t.ip.trim().is_empty() {
                t.ip.trim().to_string()
            } else {
                t.addr.rsplit_once(':').map_or(t.addr.as_str(), |(h, _)| h).trim().to_string()
            };
            std::thread::spawn(move || probe_host_ms(&host))
        })
        .collect();
    for (t, h) in tunnels.iter_mut().zip(handles) {
        if let Ok(ms) = h.join() {
            t.ping_ms = ms;
        }
    }
}

pub fn fetch_nodes_and_ping(
    auth: &ChmlAuth,
    tunnels: &[ChmlTunnel],
) -> Result<Vec<ChmlNode>, String> {
    let raw = api_get_raw("/node", None, &[])?;
    let v = parse_chml_json(&raw)?;
    let arr = v
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "ChmlFrp 节点表为空".to_owned())?;

    let mut ip_by_node: HashMap<String, String> = HashMap::new();
    for t in tunnels {
        let host = if !t.node_ip.trim().is_empty() {
            t.node_ip.trim()
        } else if !t.ip.trim().is_empty() {
            t.ip.trim()
        } else {
            ""
        };
        if !t.node.is_empty() && !host.is_empty() {
            ip_by_node
                .entry(t.node.clone())
                .or_insert_with(|| host.to_string());
        }
    }

    let mut nodes = Vec::new();
    let mut seen = HashSet::new();
    if let Some(dir) = launcher_dir() {
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                if let Some(name) = e.file_name().to_str() {
                    if name.starts_with("g_") && name.ends_with(".toml") {
                        if let Ok(txt) = fs::read_to_string(e.path()) {
                            let h = rx_capture(&txt, "serverAddr", true);
                            if !h.is_empty() && seen.insert(h.clone()) {
                                nodes.push(ChmlNode {
                                    name: format!("本机启动器节点 ({h})"),
                                    area: "已缓存在本机配置".into(),
                                    group: "local".into(),
                                    udp: true,
                                    host: h,
                                    ping_ms: None,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    for item in arr {
        let name = val_str(item, "name");
        if name.is_empty() || !seen.insert(name.clone()) {
            continue;
        }
        let udp_raw = val_str(item, "udp");
        let udp = udp_raw.eq_ignore_ascii_case("true") || udp_raw == "1";
        let host = ip_by_node.get(&name).cloned().unwrap_or_else(|| {
            if !auth.jwt.is_empty() {
                api_get_raw("/nodeinfo", Some(&auth.jwt), &[("node", &name)])
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| {
                        v.get("data").map(|d| {
                            let ip = val_str(d, "ip");
                            if ip.is_empty() { val_str(d, "host") } else { ip }
                        })
                    })
                    .unwrap_or_default()
            } else {
                String::new()
            }
        });
        nodes.push(ChmlNode {
            name,
            area: val_str(item, "area"),
            group: val_str(item, "nodegroup"),
            udp,
            host,
            ping_ms: None,
        });
    }

    // 仅对有地址的节点并发测速（控制并发 <= 16）
    let mut testable: Vec<(usize, String)> = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| !n.host.is_empty())
        .map(|(i, n)| (i, n.host.clone()))
        .collect();
    for chunk in testable.chunks_mut(16) {
        let handles: Vec<_> = chunk
            .iter()
            .map(|(idx, host)| {
                let idx = *idx;
                let h = host.clone();
                std::thread::spawn(move || (idx, probe_host_ms(&h)))
            })
            .collect();
        for h in handles {
            if let Ok((idx, ms)) = h.join() {
                nodes[idx].ping_ms = ms;
            }
        }
    }

    nodes.sort_by(|a, b| {
        a.udp
            .cmp(&b.udp)
            .reverse()
            .then_with(|| {
                a.ping_ms
                    .unwrap_or(u32::MAX)
                    .cmp(&b.ping_ms.unwrap_or(u32::MAX))
            })
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(nodes)
}

pub fn is_chml_launcher_running() -> bool {
    Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq ChmlFrpLauncher.exe", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()
        .is_some_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .to_ascii_lowercase()
                .contains("chmlfrplauncher")
        })
}

fn find_browser_exe() -> Option<PathBuf> {
    let mut cands = Vec::new();
    for env_k in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(b) = std::env::var_os(env_k).map(PathBuf::from) {
            cands.push(b.join(r"Google\Chrome\Application\chrome.exe"));
            cands.push(b.join(r"Microsoft\Edge\Application\msedge.exe"));
        }
    }
    cands.into_iter().find(|p| p.is_file())
}

pub fn open_login_browser(server_dir: &Path) -> Result<String, String> {
    if !server_dir.as_os_str().is_empty() {
        if let Some(browser) = find_browser_exe() {
            let prof = server_dir.join("chml-login");
            let _ = fs::create_dir_all(&prof);
            if Command::new(&browser)
                .arg(format!("--user-data-dir={}", prof.display()))
                .arg("--no-first-run")
                .arg("--no-default-browser-check")
                .arg("https://panel.chmlfrp.net/sign")
                .spawn()
                .is_ok()
            {
                return Ok("已用专用窗口打开 ChmlFrp 登录页，登录成功后回来点「读取登录状态」".into());
            }
        }
    }
    let _ = Command::new("cmd")
        .args(["/C", "start", "", "https://panel.chmlfrp.net/sign"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    Ok("已用系统浏览器打开 ChmlFrp 登录页，完成后回控制台点「读取登录状态」".into())
}

pub fn open_panel_page() {
    let _ = Command::new("cmd")
        .args(["/C", "start", "", "https://panel.chmlfrp.net/user/profile"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_addr_resolves_domain_and_ip_port() {
        assert_eq!(addr_from_fields("bj.2.frp.one:35917", "1.2.3.4"), "bj.2.frp.one:35917");
        assert_eq!(addr_from_fields("35917", "103.1.2.3"), "103.1.2.3:35917");
        assert_eq!(addr_from_fields("", "103.1.2.3"), "");
    }

    #[test]
    fn extracts_refresh_tokens_from_leveldb_bytes() {
        let blob = b"garbage\x00{\"accessToken\":\"abc\",\"refreshToken\":\"rt_1234567890abcdefghij\"}tail{\"refreshToken\":\"rt_newest_token_999999999\"}";
        let tokens = extract_refresh_tokens_from_bytes(blob);
        assert_eq!(
            tokens,
            vec![
                "rt_newest_token_999999999".to_string(),
                "rt_1234567890abcdefghij".to_string()
            ]
        );
    }

    #[test]
    fn converts_launcher_toml_to_valid_frpc_ini() {
        let sample = r#"
serverAddr = "gz.3.frp.one"
serverPort = 7000
user = "testuser"

[auth]
token = "ChmlFrpToken"

[[proxies]]
name = "sixm-udp"
type = "udp"
localIP = "127.0.0.1"
localPort = 30120
remotePort = 35917
"#;
        let (ini, cnt) = convert_launcher_toml_to_ini(sample).unwrap();
        assert_eq!(cnt, 1);
        assert!(ini.contains("server_addr = gz.3.frp.one"));
        assert!(ini.contains("server_port = 7000"));
        assert!(ini.contains("[sixm-udp]"));
        assert!(ini.contains("type = udp"));
        assert!(ini.contains("local_port = 30120"));
        assert!(ini.contains("remote_port = 35917"));
    }

    #[test]
    fn parses_full_frpc_ini_and_bare_host_port() {
        let full = "[common]\nserver_addr = bj.2.frp.one\n[room]\ntype = udp\nlocal_port = 30120\nremote_port = 35917\n";
        let parsed = parse_pasted_frpc_ini(full, 30120).unwrap();
        assert_eq!(parsed.addr, "bj.2.frp.one:35917");
        assert!(parsed.wrote_ini);
        assert!(!parsed.port_mismatch);

        let bare = parse_pasted_frpc_ini("connect gz.3.frp.one:35917", 30120).unwrap();
        assert_eq!(bare.addr, "gz.3.frp.one:35917");
        assert!(!bare.wrote_ini);
    }
}
