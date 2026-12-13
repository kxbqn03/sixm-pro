//! EasyTier v2.6.4 免驱 P2P 组网管理器（`--no-tun` 共享，Host/Join 端口隔离防冲突）。

use crate::room::EtSpec;
use crate::updater;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{Cursor, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zip::ZipArchive;

pub const EASYTIER_VERSION: &str = "v2.6.4";
const EASYTIER_ZIP_URL: &str =
    "https://github.com/EasyTier/EasyTier/releases/download/v2.6.4/easytier-windows-x86_64-v2.6.4.zip";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const DEFAULT_NODES: &[&str] = &[
    "tcp://ros.scpsl.com.cn:11010",
    "tcp://et.gbc.moe:11010",
    "tcp://easytier.weiai.org.cn:11010",
    "tcp://boi.de5.net:11010",
];

pub const HOST_VIRTUAL_IP: &str = "10.126.126.1";
pub const CLIENT_FORWARD_PORT: u16 = 30125;
pub const CLIENT_SEED_FORWARD_PORT: u16 = 30127;
const HOST_LISTEN_PORT: u16 = 11610;
const JOIN_LISTEN_PORT: u16 = 11611;
const HOST_RPC_PORTAL: &str = "127.0.0.1:15898";
const JOIN_RPC_PORTAL: &str = "127.0.0.1:15897";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct SavedEtCfg {
    host: Option<EtSpec>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct EtPeer {
    pub hostname: String,
    pub ipv4: String,
    pub cost: String,
    pub lat_ms: Option<u32>,
    pub loss: String,
    pub tunnel: String,
    pub is_p2p: bool,
    pub is_public_server: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct EtStatus {
    pub installed: bool,
    pub running: bool,
    pub mode: String,
    pub network_name: String,
    pub network_secret: String,
    pub game_port: u16,
    pub forward_addr: String,
    pub node_connected: bool,
    pub peers: Vec<EtPeer>,
    pub summary: String,
}

#[derive(Clone, Default)]
struct ActiveSession {
    mode: String,
    spec: EtSpec,
}

pub struct EasyTierManager {
    dir: PathBuf,
    is_host_role: bool,
    core_exe: PathBuf,
    cli_exe: PathBuf,
    cfg_path: PathBuf,
    pid_path: PathBuf,
    child: Mutex<Option<Child>>,
    session: Mutex<ActiveSession>,
}

impl EasyTierManager {
    pub fn new(dir: PathBuf, is_host_role: bool) -> Self {
        let core_exe = dir.join("easytier-core.exe");
        let cli_exe = dir.join("easytier-cli.exe");
        let cfg_path = dir.join("sixm-et.json");
        let pid_path = dir.join(if is_host_role { "et-host.pid" } else { "et-join.pid" });
        Self {
            dir,
            is_host_role,
            core_exe,
            cli_exe,
            cfg_path,
            pid_path,
            child: Mutex::new(None),
            session: Mutex::new(ActiveSession::default()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn is_installed(&self) -> bool {
        is_valid_pe(&self.core_exe) && is_valid_pe(&self.cli_exe)
    }

    pub fn is_running(&self) -> bool {
        let Ok(mut guard) = self.child.lock() else {
            return false;
        };
        match guard.as_mut().map(|c| c.try_wait()) {
            Some(Ok(None)) => true,
            Some(_) => {
                *guard = None;
                false
            }
            None => false,
        }
    }

    fn rpc_portal(&self) -> &'static str {
        if self.is_host_role { HOST_RPC_PORTAL } else { JOIN_RPC_PORTAL }
    }

    fn load_saved_host(&self) -> Option<EtSpec> {
        fs::read_to_string(&self.cfg_path)
            .ok()
            .and_then(|s| serde_json::from_str::<SavedEtCfg>(&s).ok())
            .and_then(|c| c.host)
    }

    fn save_host(&self, spec: &EtSpec) {
        let _ = fs::create_dir_all(&self.dir);
        let cfg = SavedEtCfg { host: Some(spec.clone()) };
        if let Ok(text) = serde_json::to_string_pretty(&cfg) {
            let _ = fs::write(&self.cfg_path, text);
        }
    }

    pub fn host_spec(&self, game_port: u16) -> EtSpec {
        let port = if game_port == 0 { 30120 } else { game_port };
        if let Some(mut s) = self.load_saved_host() {
            if s.port != port {
                s.port = port;
                self.save_host(&s);
            }
            return s;
        }
        let s = generate_network(port);
        self.save_host(&s);
        s
    }

    pub fn reset_host_spec(&self, game_port: u16) -> EtSpec {
        let port = if game_port == 0 { 30120 } else { game_port };
        let s = generate_network(port);
        self.save_host(&s);
        s
    }

    pub fn try_seed_from_sibling_dirs(&self, hints: &[PathBuf]) {
        if self.is_installed() {
            return;
        }
        for h in hints {
            let candidate_core = h.join("easytier-core.exe");
            let candidate_cli = h.join("easytier-cli.exe");
            let candidate_pkt = h.join("Packet.dll");
            if is_valid_pe(&candidate_core) && is_valid_pe(&candidate_cli) {
                let _ = fs::create_dir_all(&self.dir);
                let _ = fs::copy(&candidate_core, &self.core_exe);
                let _ = fs::copy(&candidate_cli, &self.cli_exe);
                if candidate_pkt.is_file() {
                    let _ = fs::copy(&candidate_pkt, self.dir.join("Packet.dll"));
                }
                if self.is_installed() {
                    return;
                }
            }
        }
    }

    pub fn ensure_installed(&self, sibling_hints: &[PathBuf]) -> Result<String, String> {
        self.try_seed_from_sibling_dirs(sibling_hints);
        if self.is_installed() {
            return Ok("EasyTier 组件已就绪".into());
        }
        fs::create_dir_all(&self.dir).map_err(|e| format!("创建 EasyTier 目录失败：{e}"))?;
        let bytes = updater::download_bytes_with_mirror(EASYTIER_ZIP_URL)?;
        if bytes.len() < 2 || bytes[0] != 0x50 || bytes[1] != 0x4B {
            return Err("下载的 EasyTier 压缩包无效".into());
        }
        let mut arch = ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("解压 EasyTier 失败：{e}"))?;
        let mut got = 0usize;
        for i in 0..arch.len() {
            let mut entry = arch.by_index(i).map_err(|e| e.to_string())?;
            if entry.is_dir() {
                continue;
            }
            let norm = entry.name().replace('\\', "/");
            let fname = norm.rsplit('/').next().unwrap_or("");
            if matches!(
                fname.to_ascii_lowercase().as_str(),
                "easytier-core.exe" | "easytier-cli.exe" | "packet.dll"
            ) {
                let mut buf = Vec::new();
                entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
                fs::write(self.dir.join(fname), &buf).map_err(|e| format!("写入 {fname} 失败：{e}"))?;
                got += 1;
            }
        }
        if !self.is_installed() {
            return Err(format!("EasyTier 解压后缺少核心可执行文件（匹配 {got} 项）"));
        }
        Ok(format!("已安装 EasyTier {EASYTIER_VERSION}（免驱 P2P）"))
    }

    pub fn start_host(&self, game_port: u16, sibling_hints: &[PathBuf]) -> Result<EtStatus, String> {
        self.ensure_installed(sibling_hints)?;
        let spec = self.host_spec(game_port);
        let mut args = build_base_args(
            &spec,
            HOST_VIRTUAL_IP,
            "sixm-pro-host",
            "SixM-Pro-Host",
            HOST_LISTEN_PORT,
            self.rpc_portal(),
        );
        for n in DEFAULT_NODES {
            args.push("-p".into());
            args.push((*n).to_string());
        }
        self.spawn(args)?;
        if let Ok(mut g) = self.session.lock() {
            *g = ActiveSession {
                mode: "host".into(),
                spec,
            };
        }
        Ok(self.status())
    }

    pub fn start_join(&self, spec: &EtSpec, sibling_hints: &[PathBuf]) -> Result<EtStatus, String> {
        if let Ok(s) = self.session.lock() {
            if s.mode == "join" && s.spec == *spec && self.is_running() {
                drop(s);
                return Ok(self.status());
            }
        }
        self.ensure_installed(sibling_hints)?;
        let vip = derive_join_ip(spec);
        let remote_port = if spec.port == 0 { 30120 } else { spec.port };
        let mut args = build_base_args(
            spec,
            &vip,
            "sixm-pro-join",
            "SixM-Pro-Client",
            JOIN_LISTEN_PORT,
            self.rpc_portal(),
        );
        args.push("--port-forward".into());
        args.push(format!("udp://127.0.0.1:{CLIENT_FORWARD_PORT}/{HOST_VIRTUAL_IP}:{remote_port}"));
        args.push("--port-forward".into());
        args.push(format!("tcp://127.0.0.1:{CLIENT_SEED_FORWARD_PORT}/{HOST_VIRTUAL_IP}:30122"));
        for n in DEFAULT_NODES {
            args.push("-p".into());
            args.push((*n).to_string());
        }
        self.spawn(args)?;
        if let Ok(mut g) = self.session.lock() {
            *g = ActiveSession {
                mode: "join".into(),
                spec: spec.clone(),
            };
        }
        Ok(self.status())
    }

    fn spawn(&self, args: Vec<String>) -> Result<(), String> {
        self.stop();
        let child = Command::new(&self.core_exe)
            .args(&args)
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("启动 EasyTier 失败：{e}"))?;
        let pid = child.id();
        let _ = fs::write(&self.pid_path, pid.to_string());
        if let Ok(mut g) = self.child.lock() {
            *g = Some(child);
        }
        std::thread::sleep(Duration::from_millis(500));
        if !self.is_running() {
            return Err("EasyTier 启动后立即退出（请检查端口或杀毒拦截）".into());
        }
        Ok(())
    }

    pub fn stop(&self) {
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut c) = guard.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        if let Ok(pid_txt) = fs::read_to_string(&self.pid_path) {
            if let Ok(pid) = pid_txt.trim().parse::<u32>() {
                let _ = Command::new("taskkill")
                    .args(["/F", "/PID", &pid.to_string()])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output();
            }
            let _ = fs::remove_file(&self.pid_path);
        }
        if let Ok(mut g) = self.session.lock() {
            *g = ActiveSession::default();
        }
    }

    pub fn running_host_spec(&self) -> Option<EtSpec> {
        if !self.is_running() {
            return None;
        }
        let g = self.session.lock().ok()?;
        (g.mode == "host" && !g.spec.name.is_empty()).then(|| g.spec.clone())
    }

    pub fn status(&self) -> EtStatus {
        let installed = self.is_installed();
        let running = self.is_running();
        let sess = self.session.lock().map(|g| g.clone()).unwrap_or_default();
        let saved = if self.is_host_role { self.load_saved_host() } else { None };
        let eff_spec = if running && !sess.spec.name.is_empty() {
            sess.spec.clone()
        } else {
            saved.unwrap_or_default()
        };
        let mut st = EtStatus {
            installed,
            running,
            mode: if running { sess.mode.clone() } else { String::new() },
            network_name: eff_spec.name.clone(),
            network_secret: eff_spec.secret.clone(),
            game_port: eff_spec.port,
            forward_addr: if running && sess.mode == "join" {
                format!("127.0.0.1:{CLIENT_FORWARD_PORT}")
            } else {
                String::new()
            },
            ..Default::default()
        };
        if !running {
            st.summary = if installed {
                "未启动（点击开启免驱 P2P 直连）".into()
            } else {
                "未安装（点击安装或开启时自动下载 ~20MB）".into()
            };
            return st;
        }
        let raw_peers = self.query_peers();
        st.node_connected = raw_peers.iter().any(|p| p.is_public_server);
        st.peers = raw_peers
            .into_iter()
            .filter(|p| !p.is_public_server && p.cost != "Local" && !p.ipv4.is_empty())
            .collect();
        st.summary = summarize_status(&st);
        st
    }

    fn query_peers(&self) -> Vec<EtPeer> {
        let Ok(out) = Command::new(&self.cli_exe)
            .args(["-p", self.rpc_portal(), "-o", "json", "peer"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return Vec::new();
        };
        parse_peer_json(&String::from_utf8_lossy(&out.stdout))
    }
}

impl Drop for EasyTierManager {
    fn drop(&mut self) {
        self.stop();
    }
}

fn build_base_args(
    spec: &EtSpec,
    vip: &str,
    instance: &str,
    hostname: &str,
    listen_port: u16,
    rpc_portal: &str,
) -> Vec<String> {
    vec![
        "--network-name".into(),
        spec.name.clone(),
        "--network-secret".into(),
        spec.secret.clone(),
        "-i".into(),
        vip.into(),
        "--no-tun".into(),
        "--bind-device".into(),
        "false".into(),
        "--latency-first".into(),
        "-l".into(),
        format!("tcp://0.0.0.0:{listen_port}"),
        "-l".into(),
        format!("udp://0.0.0.0:{listen_port}"),
        "--rpc-portal".into(),
        rpc_portal.into(),
        "-m".into(),
        instance.into(),
        "--hostname".into(),
        hostname.into(),
        "--console-log-level".into(),
        "error".into(),
    ]
}

fn summarize_status(st: &EtStatus) -> String {
    let fmt_peer = |p: &EtPeer| -> String {
        let lat = p.lat_ms.map(|m| format!("{m}ms")).unwrap_or_else(|| "--".into());
        format!("{} {}", if p.is_p2p { "P2P直连" } else { "节点中转" }, lat)
    };
    match st.mode.as_str() {
        "host" => {
            if st.peers.is_empty() {
                if st.node_connected {
                    "P2P 组网在线 · 等待好友加入".into()
                } else {
                    "正在连接国内 P2P 发现节点…".into()
                }
            } else {
                format!("已接入 {} 位好友 · {}", st.peers.len(), fmt_peer(&st.peers[0]))
            }
        }
        "join" => match st.peers.iter().find(|p| p.ipv4 == HOST_VIRTUAL_IP) {
            Some(h) => format!("已连上房主 · {}", fmt_peer(h)),
            None if st.node_connected => "已连发现节点 · 正在向房主 P2P 打洞…".into(),
            None => "正在连接国内 P2P 发现节点…".into(),
        },
        _ => String::new(),
    }
}

pub fn parse_peer_json(raw: &str) -> Vec<EtPeer> {
    let start = raw.find('[').unwrap_or(0);
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&raw[start..]) else {
        return Vec::new();
    };
    arr.iter()
        .map(|v| {
            let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let hostname = s("hostname");
            let cost = s("cost");
            let ipv4 = s("ipv4");
            let lat_ms = s("lat_ms")
                .parse::<f64>()
                .ok()
                .map(|f| f.round().max(1.0) as u32);
            EtPeer {
                is_public_server: ipv4.is_empty() && cost != "Local",
                is_p2p: cost.eq_ignore_ascii_case("p2p"),
                lat_ms,
                loss: s("loss_rate"),
                tunnel: s("tunnel_proto"),
                hostname,
                ipv4,
                cost,
            }
        })
        .collect()
}

pub fn derive_join_ip(spec: &EtSpec) -> String {
    let mut h = DefaultHasher::new();
    spec.name.hash(&mut h);
    spec.secret.hash(&mut h);
    std::process::id().hash(&mut h);
    let octet = 10 + (h.finish() % 231) as u8;
    format!("10.126.126.{octet}")
}

fn rand_alnum(len: usize, salt: u64) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
    let mut x = nanos ^ ((std::process::id() as u64) << 17) ^ salt.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::with_capacity(len);
    for i in 0..len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x = x.wrapping_add((i as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9));
        let idx = (x as usize) % CHARS.len();
        out.push(CHARS[idx] as char);
    }
    out
}

pub fn generate_network(game_port: u16) -> EtSpec {
    EtSpec {
        name: format!("sixm{}", rand_alnum(6, 1)),
        secret: rand_alnum(10, 2),
        port: if game_port == 0 { 30120 } else { game_port },
    }
}

fn is_valid_pe(p: &Path) -> bool {
    let Ok(md) = fs::metadata(p) else { return false };
    if md.len() < 100_000 {
        return false;
    }
    fs::read(p)
        .map(|b| b.starts_with(b"MZ"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_easytier_peer_json_and_distinguishes_p2p() {
        let sample = r#"[
            {"hostname":"PublicServer_ros","ipv4":"","cost":"p2p","lat_ms":"24.2","loss_rate":"0.0%","tunnel_proto":"tcp"},
            {"hostname":"SixM-Pro-Host","ipv4":"10.126.126.1","cost":"p2p","lat_ms":"18.6","loss_rate":"0.0%","tunnel_proto":"udp"},
            {"hostname":"RelayPeer","ipv4":"10.126.126.20","cost":"relay","lat_ms":"88.1","loss_rate":"1.0%","tunnel_proto":"tcp"}
        ]"#;
        let peers = parse_peer_json(sample);
        assert_eq!(peers.len(), 3);
        assert!(peers[0].is_public_server);
        assert!(!peers[1].is_public_server && peers[1].is_p2p);
        assert_eq!(peers[1].lat_ms, Some(19));
        assert!(!peers[2].is_p2p);
    }

    #[test]
    fn generates_valid_network_and_client_ip_range() {
        let spec = generate_network(9809);
        assert!(spec.name.starts_with("sixm") && spec.name.len() == 10);
        assert_eq!(spec.secret.len(), 10);
        assert_eq!(spec.port, 9809);
        let vip = derive_join_ip(&spec);
        let last: u8 = vip.rsplit('.').next().unwrap().parse().unwrap();
        assert!((10..=240).contains(&last));
    }
}
