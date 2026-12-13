#![windows_subsystem = "windows"]

//! SixM Pro 独立服务器控制台（专为 i7-9750H + 16GB 笔记本 / 独立主机优化）
//!
//! - 一键守护 `sixm-server.exe`，自动注入 `SIXM_UDP_BUF_MB=16`、`SIXM_THREADS` 与 `ABOVE_NORMAL` 进程优先级
//! - TCP `127.0.0.1:30121` 控制面实时管理：在线人数、踢人/封禁/解封、热改人数上限与房间密码、世界时间/天气/车流/全服警察同步
//! - UDP `30126` 局域网/虚拟局域网信标自动广播、ChmlFrp (`frpc.exe`) 旁挂托管、一键复制邀请文案
//! - 一键导出绿色免安装开服包、GitHub `kxbqn03/sixm-pro` 自动检查与核心更新

mod bundle;
mod ctl;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sixm_pro_core::lan_beacon::{self, LanBeaconPacket};
use sixm_pro_core::{firewall, room, sysinfo, updater, window};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct ServerUiConfig {
    server_dir: String,
    room_name: String,
    public_addr: String,
    auto_restart: bool,
    auto_beacon: bool,
}

#[derive(Clone, Default, Serialize)]
struct PlayerRow {
    id: u32,
    name: String,
    key: String,
    ping_ms: Option<u64>,
}

#[derive(Clone, Default, Serialize)]
struct BanRow {
    key: String,
    name: String,
    reason: String,
}

#[derive(Clone)]
struct ServerState {
    server_dir: String,
    has_server_exe: bool,
    has_frpc: bool,
    running: bool,
    frpc_running: bool,
    want_running: bool,
    auto_restart: bool,
    auto_beacon: bool,
    room_name: String,
    bind: String,
    port: u16,
    control_addr: String,
    public_addr: String,
    lan_addr: String,
    room_link: String,
    invite_text: String,
    max_players: u32,
    players_count: usize,
    objects_count: usize,
    bans_count: usize,
    locked: bool,
    police_on: bool,
    ambient_on: bool,
    world_time: String,
    world_weather: String,
    fingerprint: String,
    players: Vec<PlayerRow>,
    bans: Vec<BanRow>,
    hw: Option<sysinfo::HardwareSnapshot>,
    remote_tag: String,
    remote_notes: String,
    busy: bool,
    msg: String,
    log: Vec<String>,
}

impl Default for ServerState {
    fn default() -> Self {
        Self {
            server_dir: String::new(),
            has_server_exe: false,
            has_frpc: false,
            running: false,
            frpc_running: false,
            want_running: false,
            auto_restart: true,
            auto_beacon: true,
            room_name: "SixM Pro 极速专服".into(),
            bind: "0.0.0.0:30120".into(),
            port: 30120,
            control_addr: "127.0.0.1:30121".into(),
            public_addr: String::new(),
            lan_addr: "127.0.0.1:30120".into(),
            room_link: String::new(),
            invite_text: String::new(),
            max_players: 32,
            players_count: 0,
            objects_count: 0,
            bans_count: 0,
            locked: false,
            police_on: false,
            ambient_on: true,
            world_time: "12:00".into(),
            world_weather: String::new(),
            fingerprint: String::new(),
            players: Vec::new(),
            bans: Vec::new(),
            hw: None,
            remote_tag: String::new(),
            remote_notes: String::new(),
            busy: false,
            msg: "准备就绪".into(),
            log: Vec::new(),
        }
    }
}

impl ServerState {
    fn to_json(&self) -> Value {
        json!({
            "version": APP_VERSION,
            "serverDir": self.server_dir,
            "hasServerExe": self.has_server_exe,
            "hasFrpc": self.has_frpc,
            "running": self.running,
            "frpcRunning": self.frpc_running,
            "autoRestart": self.auto_restart,
            "autoBeacon": self.auto_beacon,
            "roomName": self.room_name,
            "bind": self.bind,
            "port": self.port,
            "controlAddr": self.control_addr,
            "publicAddr": self.public_addr,
            "lanAddr": self.lan_addr,
            "roomLink": self.room_link,
            "inviteText": self.invite_text,
            "maxPlayers": self.max_players,
            "playersCount": self.players_count,
            "objectsCount": self.objects_count,
            "bansCount": self.bans_count,
            "locked": self.locked,
            "policeOn": self.police_on,
            "ambientOn": self.ambient_on,
            "worldTime": self.world_time,
            "worldWeather": self.world_weather,
            "fingerprint": self.fingerprint,
            "players": self.players,
            "bans": self.bans,
            "hw": self.hw,
            "remoteTag": self.remote_tag,
            "remoteNotes": self.remote_notes,
            "busy": self.busy,
            "msg": self.msg,
            "log": self.log,
        })
    }
}

struct RuntimeHandles {
    server_child: Option<Child>,
    frpc_child: Option<Child>,
    last_restart: Option<Instant>,
}

fn config_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("sixm-pro-server").join("config.json")
}

fn load_ui_cfg() -> ServerUiConfig {
    let Ok(text) = fs::read_to_string(config_path()) else {
        return ServerUiConfig {
            auto_restart: true,
            auto_beacon: true,
            ..Default::default()
        };
    };
    let mut c: ServerUiConfig = serde_json::from_str(&text).unwrap_or_default();
    if !text.contains("auto_restart") {
        c.auto_restart = true;
    }
    if !text.contains("auto_beacon") {
        c.auto_beacon = true;
    }
    c
}

fn save_ui_cfg(st: &Arc<Mutex<ServerState>>) {
    let cfg = {
        let s = st.lock().unwrap();
        ServerUiConfig {
            server_dir: s.server_dir.clone(),
            room_name: s.room_name.clone(),
            public_addr: s.public_addr.clone(),
            auto_restart: s.auto_restart,
            auto_beacon: s.auto_beacon,
        }
    };
    let p = config_path();
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    if let Ok(text) = serde_json::to_string_pretty(&cfg) {
        let _ = fs::write(p, text);
    }
}

fn append_log(st: &Arc<Mutex<ServerState>>, line: impl Into<String>) {
    let text = line.into();
    let p = config_path().with_file_name("server-console.log");
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "[{}] {text}", sixm_pro_core::epoch_millis_stamp());
    }
    if let Ok(mut s) = st.lock() {
        s.log.push(text);
        if s.log.len() > 300 {
            let excess = s.log.len() - 300;
            s.log.drain(0..excess);
        }
    }
}

fn detect_server_dir() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("sixm-server.exe").is_file() {
                return Some(dir.to_path_buf());
            }
            if dir.join("sixm-server").join("sixm-server.exe").is_file() {
                return Some(dir.join("sixm-server"));
            }
            if let Some(parent) = dir.parent() {
                if parent.join("sixm-server.exe").is_file() {
                    return Some(parent.to_path_buf());
                }
                if parent.join("sixm-server").join("sixm-server.exe").is_file() {
                    return Some(parent.join("sixm-server"));
                }
            }
        }
    }
    for cand in [
        r"D:\BaiduNetdiskDownload\GTA6.CYBERLEEK\Larp\sixm-server",
        r"C:\SixM-Server",
        r"D:\SixM-Server",
    ] {
        let p = PathBuf::from(cand);
        if p.join("sixm-server.exe").is_file() {
            return Some(p);
        }
    }
    None
}

fn ensure_server_toml(dir: &Path, st: &Arc<Mutex<ServerState>>) -> Result<(), String> {
    let exe = dir.join("sixm-server.exe");
    if !exe.is_file() {
        return Err(format!("找不到 {}", exe.display()));
    }
    let toml_path = dir.join("server.toml");
    if !toml_path.is_file() {
        append_log(st, "首次初始化服务端：运行 sixm-server.exe init…");
        let out = Command::new(&exe)
            .arg("init")
            .current_dir(dir)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("初始化失败：{e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).to_string());
        }
    }
    let mut doc = ctl::TomlDoc::load(&toml_path);
    if doc.get_top_str("control").is_none() {
        doc.set_top_raw("control", "\"127.0.0.1:30121\"");
    }
    if doc.get_top_str("bind").is_none() {
        doc.set_top_raw("bind", "\"0.0.0.0:30120\"");
    }
    if doc.get_top_str("max_players").is_none() {
        doc.set_top_raw("max_players", "32");
    }
    doc.save(&toml_path)
}

fn sync_toml_into_state(st: &Arc<Mutex<ServerState>>) {
    let dir_s = st.lock().unwrap().server_dir.clone();
    if dir_s.is_empty() {
        return;
    }
    let dir = PathBuf::from(&dir_s);
    let doc = ctl::TomlDoc::load(&dir.join("server.toml"));
    let bind = doc.get_top_str("bind").unwrap_or_else(|| "0.0.0.0:30120".into());
    let port = ctl::parse_bind_port(&bind);
    let control = doc
        .get_top_str("control")
        .unwrap_or_else(|| "127.0.0.1:30121".into());
    let max_p = doc
        .get_top_str("max_players")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(32);
    let lan_ip = lan_beacon::primary_lan_ipv4()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".into());
    let lan_addr = format!("{lan_ip}:{port}");

    let mut s = st.lock().unwrap();
    s.has_server_exe = dir.join("sixm-server.exe").is_file();
    s.has_frpc = dir.join("frpc.exe").is_file() && dir.join("frpc.ini").is_file();
    s.bind = bind;
    s.port = port;
    s.control_addr = control;
    if !s.running {
        s.max_players = max_p;
    }
    s.lan_addr = lan_addr;
    refresh_invite_fields(&mut s);
}

fn refresh_invite_fields(s: &mut ServerState) {
    let target = if !s.public_addr.trim().is_empty() {
        s.public_addr.trim().to_string()
    } else {
        s.lan_addr.clone()
    };
    s.room_link = room::build_room_link(&target, None);
    s.invite_text = room::build_invite_text(&s.room_name, &target, None, &format!("v{APP_VERSION}"));
}

fn spawn_pipe_reader<R: std::io::Read + Send + 'static>(
    reader: R,
    st: Arc<Mutex<ServerState>>,
    prefix: &'static str,
) {
    std::thread::spawn(move || {
        let buf = BufReader::new(reader);
        for line in buf.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                append_log(&st, format!("{prefix}{trimmed}"));
            }
        }
    });
}

fn start_server_proc(
    st: &Arc<Mutex<ServerState>>,
    handles: &Arc<Mutex<RuntimeHandles>>,
) -> Result<(), String> {
    let (dir_s, hw_opt) = {
        let mut s = st.lock().unwrap();
        s.want_running = true;
        (s.server_dir.clone(), s.hw.clone())
    };
    let dir = PathBuf::from(&dir_s);
    ensure_server_toml(&dir, st)?;
    sync_toml_into_state(st);

    let (control_addr, exe_path) = {
        let s = st.lock().unwrap();
        (s.control_addr.clone(), dir.join("sixm-server.exe"))
    };

    // 若之前已经有残留的 sixm-server 控制通道可用，直接接管而不重复开启第二个进程。
    let tok = ctl::read_control_token(&dir);
    if !tok.is_empty() && ctl::call(&control_addr, &tok, json!({"cmd": "status"})).is_ok() {
        append_log(st, "检测到已有 sixm-server 实例在运行，已自动接管控制通道");
        if let Ok(mut s) = st.lock() {
            s.running = true;
            s.msg = "已接管现有专服实例".into();
        }
        return Ok(());
    }

    let (threads, udp_mb) = hw_opt
        .as_ref()
        .map(|h| (h.recommended_threads, h.recommended_udp_buf_mb))
        .unwrap_or((8, 16));

    let mut cmd = Command::new(&exe_path);
    cmd.current_dir(&dir)
        .env("SIXM_THREADS", threads.to_string())
        .env("SIXM_UDP_BUF_MB", udp_mb.to_string())
        .creation_flags(CREATE_NO_WINDOW | ABOVE_NORMAL_PRIORITY_CLASS)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| format!("启动 sixm-server 失败：{e}"))?;
    if let Some(out) = child.stdout.take() {
        spawn_pipe_reader(out, Arc::clone(st), "");
    }
    if let Some(err) = child.stderr.take() {
        spawn_pipe_reader(err, Arc::clone(st), "[ERR] ");
    }

    {
        let mut h = handles.lock().unwrap();
        h.server_child = Some(child);
    }
    append_log(
        st,
        format!("已启动 sixm-server（{threads} 线程 Tokio · {udp_mb} MiB UDP 缓冲 · 高优先级调度）"),
    );
    if let Ok(mut s) = st.lock() {
        s.running = true;
        s.msg = format!("专服已上线（{threads} 线程 / {udp_mb} MiB UDP 优化）");
    }
    Ok(())
}

fn stop_child(child_opt: &mut Option<Child>, graceful_stop: bool) {
    let Some(mut child) = child_opt.take() else {
        return;
    };
    if graceful_stop {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(b"stop\n");
            let _ = stdin.flush();
        }
        for _ in 0..12 {
            if child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(120));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn stop_server_proc(st: &Arc<Mutex<ServerState>>, handles: &Arc<Mutex<RuntimeHandles>>) {
    if let Ok(mut s) = st.lock() {
        s.want_running = false;
    }
    let mut h = handles.lock().unwrap();
    stop_child(&mut h.server_child, true);
    if let Ok(mut s) = st.lock() {
        s.running = false;
        s.players_count = 0;
        s.players.clear();
        s.msg = "专服已安全停止".into();
    }
    append_log(st, "专服已安全停止");
}

fn start_frpc(st: &Arc<Mutex<ServerState>>, handles: &Arc<Mutex<RuntimeHandles>>) {
    let dir = PathBuf::from(&st.lock().unwrap().server_dir);
    let exe = dir.join("frpc.exe");
    let ini = dir.join("frpc.ini");
    if !exe.is_file() || !ini.is_file() {
        if let Ok(mut s) = st.lock() {
            s.msg = "同目录未找到 frpc.exe 与 frpc.ini".into();
        }
        return;
    }
    let mut h = handles.lock().unwrap();
    if let Some(c) = h.frpc_child.as_mut() {
        if c.try_wait().ok().flatten().is_none() {
            return;
        }
    }
    match Command::new(&exe)
        .args(["-c", "frpc.ini"])
        .current_dir(&dir)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(mut c) => {
            if let Some(out) = c.stdout.take() {
                spawn_pipe_reader(out, Arc::clone(st), "[FRP] ");
            }
            if let Some(err) = c.stderr.take() {
                spawn_pipe_reader(err, Arc::clone(st), "[FRP] ");
            }
            h.frpc_child = Some(c);
            if let Ok(mut s) = st.lock() {
                s.frpc_running = true;
                s.msg = "frpc 内网穿透已启动".into();
            }
        }
        Err(e) => {
            if let Ok(mut s) = st.lock() {
                s.msg = format!("frpc 启动失败：{e}");
            }
        }
    }
}

fn stop_frpc(st: &Arc<Mutex<ServerState>>, handles: &Arc<Mutex<RuntimeHandles>>) {
    let mut h = handles.lock().unwrap();
    stop_child(&mut h.frpc_child, false);
    if let Ok(mut s) = st.lock() {
        s.frpc_running = false;
        s.msg = "frpc 穿透已停止".into();
    }
}

fn run_ctl(st: &Arc<Mutex<ServerState>>, payload: Value) -> Result<Value, String> {
    let (dir_s, ctl_addr) = {
        let s = st.lock().unwrap();
        (s.server_dir.clone(), s.control_addr.clone())
    };
    let tok = ctl::read_control_token(Path::new(&dir_s));
    if tok.is_empty() {
        return Err("尚未生成 control.token（请先启动一次服务器）".into());
    }
    ctl::call(&ctl_addr, &tok, payload)
}

fn spawn_background_loops(st: Arc<Mutex<ServerState>>, handles: Arc<Mutex<RuntimeHandles>>) {
    // 1) 硬件采样与控制通道同步线程（1.2s）
    let st1 = Arc::clone(&st);
    let h1 = Arc::clone(&handles);
    std::thread::spawn(move || {
        let brand = sysinfo::read_cpu_brand();
        let mut prev_cpu = sysinfo::sample_cpu_times();
        std::thread::sleep(Duration::from_millis(250));
        loop {
            let (snap, next_cpu) = sysinfo::collect_snapshot(&brand, prev_cpu);
            prev_cpu = next_cpu;

            // 探测子进程存活与崩服自动重启
            let (dir_s, ctl_addr, want_run, auto_rst) = {
                let s = st1.lock().unwrap();
                (s.server_dir.clone(), s.control_addr.clone(), s.want_running, s.auto_restart)
            };

            let mut child_alive = false;
            let mut frpc_alive = false;
            {
                let mut h = h1.lock().unwrap();
                if let Some(c) = h.server_child.as_mut() {
                    if c.try_wait().ok().flatten().is_none() {
                        child_alive = true;
                    } else {
                        h.server_child = None;
                    }
                }
                if let Some(f) = h.frpc_child.as_mut() {
                    if f.try_wait().ok().flatten().is_none() {
                        frpc_alive = true;
                    } else {
                        h.frpc_child = None;
                    }
                }
            }

            let tok = if dir_s.is_empty() {
                String::new()
            } else {
                ctl::read_control_token(Path::new(&dir_s))
            };
            let status_res = if !tok.is_empty() {
                ctl::call(&ctl_addr, &tok, json!({"cmd": "status"})).ok()
            } else {
                None
            };
            let online = status_res.is_some() || child_alive;

            let players_res = if status_res.is_some() {
                ctl::call(&ctl_addr, &tok, json!({"cmd": "players"})).ok()
            } else {
                None
            };
            let bans_res = if status_res.is_some() {
                ctl::call(&ctl_addr, &tok, json!({"cmd": "bans"})).ok()
            } else {
                None
            };

            {
                let mut s = st1.lock().unwrap();
                s.hw = Some(snap);
                s.running = online;
                s.frpc_running = frpc_alive;
                if let Some(ref st_val) = status_res {
                    s.players_count = st_val.get("players").and_then(Value::as_u64).unwrap_or(0) as usize;
                    s.max_players = st_val.get("max_players").and_then(Value::as_u64).unwrap_or(32) as u32;
                    s.objects_count = st_val.get("objects").and_then(Value::as_u64).unwrap_or(0) as usize;
                    s.bans_count = st_val.get("bans").and_then(Value::as_u64).unwrap_or(0) as usize;
                    s.locked = st_val.get("locked").and_then(Value::as_bool).unwrap_or(false);
                    s.police_on = st_val.get("police").and_then(Value::as_bool).unwrap_or(false);
                    s.fingerprint = st_val
                        .get("fingerprint")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if let Some(w) = st_val.get("world") {
                        s.world_time = w.get("time").and_then(Value::as_str).unwrap_or("12:00").to_string();
                        s.world_weather = w.get("weather").and_then(Value::as_str).unwrap_or("").to_string();
                        s.ambient_on = w.get("ambient").and_then(Value::as_bool).unwrap_or(true);
                    }
                } else if !online {
                    s.players_count = 0;
                    s.players.clear();
                }

                if let Some(Value::Array(arr)) = players_res {
                    s.players = arr
                        .iter()
                        .filter_map(|p| {
                            Some(PlayerRow {
                                id: p.get("id")?.as_u64()? as u32,
                                name: p.get("name")?.as_str()?.to_string(),
                                key: p.get("key").and_then(Value::as_str).unwrap_or("").to_string(),
                                ping_ms: p.get("ping_ms").and_then(Value::as_u64),
                            })
                        })
                        .collect();
                }
                if let Some(Value::Array(arr)) = bans_res {
                    s.bans = arr
                        .iter()
                        .filter_map(|b| {
                            Some(BanRow {
                                key: b.get("key")?.as_str()?.to_string(),
                                name: b.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                                reason: b.get("reason").and_then(Value::as_str).unwrap_or("").to_string(),
                            })
                        })
                        .collect();
                }
            }

            if want_run && auto_rst && !online {
                let can_retry = {
                    let mut h = h1.lock().unwrap();
                    let ok = h.last_restart.is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
                    if ok {
                        h.last_restart = Some(Instant::now());
                    }
                    ok
                };
                if can_retry {
                    append_log(&st1, "守护检测：专服异常退出，正在自动拉起…");
                    let _ = start_server_proc(&st1, &h1);
                }
            }

            std::thread::sleep(Duration::from_millis(1200));
        }
    });

    // 2) LAN / 虚拟局域网信标广播线程（2.5s）
    let st2 = Arc::clone(&st);
    std::thread::spawn(move || loop {
        let pkt = {
            let s = st2.lock().unwrap();
            if s.running && s.auto_beacon {
                Some(LanBeaconPacket::new(
                    &s.room_name,
                    s.port,
                    s.players_count,
                    s.max_players as usize,
                    s.locked,
                    s.police_on,
                    format!("v{APP_VERSION}"),
                ))
            } else {
                None
            }
        };
        if let Some(p) = pkt {
            let _ = lan_beacon::broadcast_once(&p);
        }
        std::thread::sleep(Duration::from_millis(2500));
    });
}

fn check_updates(st: &Arc<Mutex<ServerState>>, apply_server_zip: bool) {
    if st.lock().unwrap().busy {
        return;
    }
    if apply_server_zip && st.lock().unwrap().running {
        if let Ok(mut s) = st.lock() {
            s.msg = "请先停止服务器再在线覆盖服务端核心".into();
        }
        return;
    }
    st.lock().unwrap().busy = true;
    let st2 = Arc::clone(st);
    std::thread::spawn(move || {
        match updater::fetch_latest_release() {
            Ok(rel) => {
                let mut msg = format!("远端最新版本：{}", rel.tag);
                if apply_server_zip {
                    if let Some(asset) = rel.assets.iter().find(|a| {
                        let low = a.name.to_ascii_lowercase();
                        low.contains("sixm-cn-server") && low.ends_with(".zip")
                    }) {
                        let dir = PathBuf::from(&st2.lock().unwrap().server_dir);
                        match updater::download_bytes_with_mirror(&asset.url).and_then(|bytes| {
                            updater::extract_zip_preserving(
                                &bytes,
                                &dir,
                                &["server.toml", "sixm-server.key", "sixm-server.cert", "admins.txt", "bans.json"],
                            )
                        }) {
                            Ok(n) => {
                                msg = format!("已同步服务端核心 {}（更新 {n} 个文件，配置与密钥已保留）", rel.tag);
                                append_log(&st2, msg.clone());
                            }
                            Err(e) => {
                                msg = format!("服务端更新失败：{e}");
                                append_log(&st2, msg.clone());
                            }
                        }
                    } else {
                        msg = format!("远端 {} 未附带 sixm-cn-server-*.zip", rel.tag);
                    }
                }
                if let Ok(mut s) = st2.lock() {
                    s.remote_tag = rel.tag;
                    s.remote_notes = rel.notes;
                    s.msg = msg;
                    s.busy = false;
                }
            }
            Err(e) => {
                if let Ok(mut s) = st2.lock() {
                    s.msg = format!("检查更新失败：{e}");
                    s.busy = false;
                }
            }
        }
    });
}

fn handle_cmd(
    cmd: &str,
    value: &str,
    st: &Arc<Mutex<ServerState>>,
    handles: &Arc<Mutex<RuntimeHandles>>,
) {
    match cmd {
        "pickServerDir" => {
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_title("选择包含 sixm-server.exe 的目录")
                    .pick_folder()
                {
                    if let Ok(mut s) = st2.lock() {
                        s.server_dir = dir.display().to_string();
                    }
                    sync_toml_into_state(&st2);
                    save_ui_cfg(&st2);
                }
            });
        }
        "toggleServer" => {
            let running = st.lock().unwrap().running;
            if running {
                stop_server_proc(st, handles);
            } else if let Err(e) = start_server_proc(st, handles) {
                append_log(st, e.clone());
                if let Ok(mut s) = st.lock() {
                    s.msg = e;
                }
            }
        }
        "toggleFrpc" => {
            if st.lock().unwrap().frpc_running {
                stop_frpc(st, handles);
            } else {
                start_frpc(st, handles);
            }
        }
        "toggleAutoRestart" => {
            let next = {
                let mut s = st.lock().unwrap();
                s.auto_restart = !s.auto_restart;
                s.auto_restart
            };
            save_ui_cfg(st);
            if let Ok(mut s) = st.lock() {
                s.msg = format!("崩溃自动重启已{}", if next { "开启" } else { "关闭" });
            }
        }
        "toggleBeacon" => {
            let next = {
                let mut s = st.lock().unwrap();
                s.auto_beacon = !s.auto_beacon;
                s.auto_beacon
            };
            save_ui_cfg(st);
            if let Ok(mut s) = st.lock() {
                s.msg = format!("局域网自动发现广播已{}", if next { "开启" } else { "关闭" });
            }
        }
        "setMeta" => {
            let v: Value = serde_json::from_str(value).unwrap_or(Value::Null);
            let name = v.get("roomName").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let pub_addr = v.get("publicAddr").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let port = v.get("port").and_then(Value::as_u64).unwrap_or(30120).clamp(1, 65535) as u16;
            let dir_s = {
                let mut s = st.lock().unwrap();
                if !name.is_empty() {
                    s.room_name = name;
                }
                s.public_addr = pub_addr;
                s.port = port;
                s.bind = format!("0.0.0.0:{port}");
                refresh_invite_fields(&mut s);
                s.msg = format!("已保存房间设置（端口 {port}；修改端口需重启专服生效）");
                s.server_dir.clone()
            };
            let toml_path = Path::new(&dir_s).join("server.toml");
            if toml_path.is_file() {
                let mut doc = ctl::TomlDoc::load(&toml_path);
                doc.set_top_raw("bind", &format!("\"0.0.0.0:{port}\""));
                let _ = doc.save(&toml_path);
            }
            save_ui_cfg(st);
        }
        "setMaxPlayers" => {
            if let Ok(n) = value.trim().parse::<u32>() {
                let n = n.clamp(1, 128);
                let dir_s = st.lock().unwrap().server_dir.clone();
                let toml_path = Path::new(&dir_s).join("server.toml");
                if toml_path.is_file() {
                    let mut doc = ctl::TomlDoc::load(&toml_path);
                    doc.set_top_raw("max_players", &n.to_string());
                    let _ = doc.save(&toml_path);
                }
                match run_ctl(st, json!({"cmd": "maxplayers", "n": n})) {
                    Ok(_) => {
                        let mut s = st.lock().unwrap();
                        s.max_players = n;
                        s.msg = format!("已热调整最大人数上限为 {n}");
                    }
                    Err(e) => {
                        let mut s = st.lock().unwrap();
                        s.max_players = n;
                        s.msg = format!("已写入 server.toml（{e}）");
                    }
                }
            }
        }
        "setPassword" => {
            let pw = value.trim();
            let dir_s = st.lock().unwrap().server_dir.clone();
            let toml_path = Path::new(&dir_s).join("server.toml");
            if toml_path.is_file() {
                let mut doc = ctl::TomlDoc::load(&toml_path);
                if pw.is_empty() {
                    doc.remove_top("password");
                } else {
                    doc.set_top_raw("password", &format!("\"{pw}\""));
                }
                let _ = doc.save(&toml_path);
            }
            let payload = if pw.is_empty() {
                json!({"cmd": "password", "password": ""})
            } else {
                json!({"cmd": "password", "password": pw})
            };
            match run_ctl(st, payload) {
                Ok(_) => {
                    let mut s = st.lock().unwrap();
                    s.locked = !pw.is_empty();
                    s.msg = if pw.is_empty() { "已取消房间密码（公开可进）".into() } else { "已实时设置房间密码".into() };
                }
                Err(e) => {
                    st.lock().unwrap().msg = format!("已写入配置（{e}）");
                }
            }
        }
        "kick" => {
            if let Err(e) = run_ctl(st, json!({"cmd": "kick", "who": value, "reason": "管理员移出房间"})) {
                st.lock().unwrap().msg = e;
            } else {
                st.lock().unwrap().msg = format!("已踢出 {value}");
            }
        }
        "ban" => {
            if let Err(e) = run_ctl(st, json!({"cmd": "ban", "who": value, "reason": "管理员封禁"})) {
                st.lock().unwrap().msg = e;
            } else {
                st.lock().unwrap().msg = format!("已封禁 {value}");
            }
        }
        "unban" => {
            if let Err(e) = run_ctl(st, json!({"cmd": "unban", "who": value})) {
                st.lock().unwrap().msg = e;
            } else {
                st.lock().unwrap().msg = format!("已解封 {value}");
            }
        }
        "setWorld" => {
            let v: Value = serde_json::from_str(value).unwrap_or(Value::Null);
            let mut req = json!({"cmd": "world"});
            if let Some(t) = v.get("time").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                req["time"] = json!(t.trim());
            }
            if let Some(w) = v.get("weather").and_then(Value::as_str) {
                req["weather"] = json!(w.trim());
            }
            if let Some(a) = v.get("ambient").and_then(Value::as_bool) {
                req["ambient"] = json!(a);
            }
            match run_ctl(st, req) {
                Ok(_) => st.lock().unwrap().msg = "世界状态已即时广播给全房玩家".into(),
                Err(e) => st.lock().unwrap().msg = e,
            }
        }
        "togglePolice" => {
            let next = !st.lock().unwrap().police_on;
            match run_ctl(st, json!({"cmd": "police", "on": next})) {
                Ok(_) => {
                    let mut s = st.lock().unwrap();
                    s.police_on = next;
                    s.msg = if next { "已全服开启警察通缉同步".into() } else { "已全服关闭警察通缉".into() };
                }
                Err(e) => st.lock().unwrap().msg = e,
            }
        }
        "say" => {
            if !value.trim().is_empty() {
                match run_ctl(st, json!({"cmd": "say", "text": value.trim()})) {
                    Ok(_) => st.lock().unwrap().msg = format!("已发送全服公告：{}", value.trim()),
                    Err(e) => st.lock().unwrap().msg = e,
                }
            }
        }
        "saveWorld" => match run_ctl(st, json!({"cmd": "save"})) {
            Ok(_) => st.lock().unwrap().msg = "已保存当前世界与玩家状态到 world-state.json".into(),
            Err(e) => st.lock().unwrap().msg = e,
        },
        "firewall" => {
            let st2 = Arc::clone(st);
            let port = st.lock().unwrap().port;
            std::thread::spawn(move || {
                let msg = match firewall::allow_udp_ports("SixM Pro Server UDP", &[port, 30126]) {
                    Ok(ok) => ok,
                    Err(e) => e,
                };
                append_log(&st2, msg.clone());
                st2.lock().unwrap().msg = msg;
            });
        }
        "exportBundle" => {
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                let dir_s = st2.lock().unwrap().server_dir.clone();
                let picked = rfd::FileDialog::new()
                    .set_title("导出笔记本独立开服绿色包 (.zip)")
                    .set_file_name(&format!("SixM-Pro-Laptop-Server-Pack-v{APP_VERSION}.zip"))
                    .add_filter("ZIP 压缩包", &["zip"])
                    .save_file();
                if let Some(out_zip) = picked {
                    let exe = std::env::current_exe().unwrap_or_default();
                    let msg = match bundle::export_laptop_pack(Path::new(&dir_s), &exe, &out_zip) {
                        Ok((sz, cnt)) => format!(
                            "导出成功：{}（{} · {cnt} 项），拷到 i7-9750H 笔记本解压双击即可开服",
                            out_zip.display(),
                            sixm_pro_core::human_size(sz)
                        ),
                        Err(e) => e,
                    };
                    append_log(&st2, msg.clone());
                    st2.lock().unwrap().msg = msg;
                }
            });
        }
        "updateServer" => check_updates(st, true),
        "checkUpdate" => check_updates(st, false),
        "openDir" => {
            let dir_s = st.lock().unwrap().server_dir.clone();
            let p = PathBuf::from(dir_s);
            if p.is_dir() {
                let _ = Command::new("explorer.exe").arg(&p).spawn();
            }
        }
        "copied" => {
            st.lock().unwrap().msg = if value.is_empty() {
                "已复制到剪贴板".into()
            } else {
                format!("已复制：{value}")
            };
        }
        _ => {}
    }
}

fn main() {
    let cfg = load_ui_cfg();
    let dir = {
        let p = PathBuf::from(&cfg.server_dir);
        if !cfg.server_dir.is_empty() && p.join("sixm-server.exe").is_file() {
            p
        } else {
            detect_server_dir().unwrap_or_default()
        }
    };

    let mut initial = ServerState::default();
    if !dir.as_os_str().is_empty() {
        initial.server_dir = dir.display().to_string();
    }
    if !cfg.room_name.is_empty() {
        initial.room_name = cfg.room_name;
    }
    initial.public_addr = cfg.public_addr;
    initial.auto_restart = cfg.auto_restart;
    initial.auto_beacon = cfg.auto_beacon;

    let brand = sysinfo::read_cpu_brand();
    let (hw, _) = sysinfo::collect_snapshot(&brand, sysinfo::sample_cpu_times());
    initial.hw = Some(hw);

    let st = Arc::new(Mutex::new(initial));
    let handles = Arc::new(Mutex::new(RuntimeHandles {
        server_child: None,
        frpc_child: None,
        last_restart: None,
    }));

    sync_toml_into_state(&st);
    spawn_background_loops(Arc::clone(&st), Arc::clone(&handles));
    check_updates(&st, false);

    let st_cmd = Arc::clone(&st);
    let h_cmd = Arc::clone(&handles);
    let st_pull = Arc::clone(&st);
    let st_close = Arc::clone(&st);
    let h_close = Arc::clone(&handles);

    window::run_frameless_app(
        window::WindowSpec {
            title: "SixM Pro 服务器控制台 · i7-9750H 专服中转版",
            html: include_str!("../assets/ui.html"),
            width: 1120.0,
            height: 780.0,
            min_width: 940.0,
            min_height: 660.0,
        },
        move |cmd, val| handle_cmd(cmd, val, &st_cmd, &h_cmd),
        move || st_pull.lock().unwrap().to_json().to_string(),
        move || {
            let _ = &st_close;
            let mut h = h_close.lock().unwrap();
            stop_child(&mut h.server_child, true);
            stop_child(&mut h.frpc_child, false);
        },
    );
}
