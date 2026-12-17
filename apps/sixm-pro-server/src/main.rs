#![windows_subsystem = "windows"]
#![recursion_limit = "256"]

//! SixM Pro 独立服务器控制台（专为 i7-9750H + 16GB 笔记本 / 独立主机优化）
//!
//! - 一键守护 `sixm-server.exe`，自动注入 `SIXM_UDP_BUF_MB=16`、`SIXM_THREADS` 与 `ABOVE_NORMAL` 进程优先级
//! - TCP `127.0.0.1:30121` 控制面实时管理：在线人数、踢人/封禁/解封、热改人数上限与房间密码、世界时间/天气/车流/全服警察同步
//! - UDP `30126` 局域网/虚拟局域网信标自动广播、ChmlFrp (`frpc.exe`) 旁挂托管、一键复制邀请文案
//! - 一键导出绿色免安装开服包、GitHub `kxbqn03/sixm-pro` 自动检查与核心更新

mod bundle;
mod chml;
mod ctl;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sixm_pro_core::easytier::{EasyTierManager, EtStatus};
use sixm_pro_core::lan_beacon::{self, LanBeaconPacket};
use sixm_pro_core::quic_probe::{self, QuicProbeResult};
use sixm_pro_core::room::EtSpec;
use sixm_pro_core::save_seed::{self, PlayerSaveEntry, SeedHttpServer, SEED_FILENAME, SEED_HTTP_PORT};
use sixm_pro_core::{firewall, room, sysinfo, updater, window};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

fn normalize_weather_name(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "extrasunny" | "sunny" => "sunny".into(),
        "clear" => "clear".into(),
        "clouds" => "clouds".into(),
        "overcast" => "overcast".into(),
        "foggy" | "smog" | "fog" => "fog".into(),
        "clearing" | "drizzle" => "drizzle".into(),
        "rain" => "rain".into(),
        "thunderstorm" | "thunder" => "thunder".into(),
        "hurricane" => "hurricane".into(),
        other => other.to_string(),
    }
}

fn normalize_weather_pool(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in items {
        let name = normalize_weather_name(&raw);
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    }
    if out.is_empty() {
        default_weather_pool()
    } else {
        out
    }
}

fn default_weather_pool() -> Vec<String> {
    vec![
        "sunny".into(),
        "clear".into(),
        "clouds".into(),
        "overcast".into(),
        "fog".into(),
        "drizzle".into(),
        "rain".into(),
        "thunder".into(),
    ]
}

fn default_minute_ms() -> u32 {
    2000
}

fn default_weather_mode() -> String {
    "random".into()
}

fn default_weather_interval_mins() -> u64 {
    8
}

fn default_weather_transition_secs() -> u64 {
    60
}

#[repr(C)]
struct WinSystemTime {
    w_year: u16,
    w_month: u16,
    w_day_of_week: u16,
    w_day: u16,
    w_hour: u16,
    w_minute: u16,
    w_second: u16,
    w_milliseconds: u16,
}

extern "system" {
    fn GetLocalTime(st: *mut WinSystemTime);
}

fn local_hhmm() -> String {
    let mut st = WinSystemTime {
        w_year: 0,
        w_month: 0,
        w_day_of_week: 0,
        w_day: 0,
        w_hour: 0,
        w_minute: 0,
        w_second: 0,
        w_milliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    format!("{:02}:{:02}", st.w_hour % 24, st.w_minute % 60)
}

fn default_auto_save_mins() -> u64 {
    15
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct ServerUiConfig {
    server_dir: String,
    room_name: String,
    public_addr: String,
    auto_restart: bool,
    auto_beacon: bool,
    auto_et: bool,
    selected_tunnel: String,
    chml_node: String,
    #[serde(default = "default_minute_ms")]
    world_minute_ms: u32,
    #[serde(default = "default_weather_mode")]
    weather_mode: String,
    world_weather: String,
    #[serde(default = "default_weather_interval_mins")]
    weather_interval_mins: u64,
    #[serde(default = "default_weather_transition_secs")]
    weather_transition_secs: u64,
    #[serde(default = "default_weather_pool")]
    weather_pool: Vec<String>,
    welcome_msg: String,
    announce_msg: String,
    announce_interval_mins: u64,
    #[serde(default = "default_auto_save_mins")]
    auto_save_mins: u64,
    seed_public_url: String,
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
    has_frpc_exe: bool,
    running: bool,
    frpc_running: bool,
    want_running: bool,
    want_frpc: bool,
    auto_restart: bool,
    auto_beacon: bool,
    auto_et: bool,
    room_name: String,
    room_password: String,
    bind: String,
    port: u16,
    control_addr: String,
    public_addr: String,
    lan_addr: String,
    room_link: String,
    unified_link: String,
    connect_cmd: String,
    invite_text: String,
    auto_copy_seq: u64,
    max_players: u32,
    players_count: usize,
    objects_count: usize,
    bans_count: usize,
    locked: bool,
    police_on: bool,
    ambient_on: bool,
    world_time: String,
    world_second: u8,
    world_minute_ms: u32,
    world_weather: String,
    weather_name: String,
    weather_mode: String,
    weather_interval_mins: u64,
    weather_transition_secs: u64,
    weather_next_secs: u64,
    weather_pool: Vec<String>,
    welcome_msg: String,
    announce_msg: String,
    announce_interval_mins: u64,
    auto_save_mins: u64,
    snapshots_count: usize,
    control_ok: bool,
    fingerprint: String,
    players: Vec<PlayerRow>,
    bans: Vec<BanRow>,
    hw: Option<sysinfo::HardwareSnapshot>,
    chml: chml::ChmlState,
    et: EtStatus,
    et_installing: bool,
    lan_probe: Option<QuicProbeResult>,
    public_probe: Option<QuicProbeResult>,
    probing_quic: bool,
    remote_tag: String,
    remote_notes: String,
    remote_self_url: String,
    seed_public_url: String,
    seed_tag: String,
    seed_files: usize,
    seed_size: u64,
    seed_http_ok: bool,
    player_saves: Vec<PlayerSaveEntry>,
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
            has_frpc_exe: false,
            running: false,
            frpc_running: false,
            want_running: false,
            want_frpc: false,
            auto_restart: true,
            auto_beacon: true,
            auto_et: false,
            room_name: "SixM Pro 极速专服".into(),
            room_password: String::new(),
            bind: "0.0.0.0:30120".into(),
            port: 30120,
            control_addr: "127.0.0.1:30121".into(),
            public_addr: String::new(),
            lan_addr: "127.0.0.1:30120".into(),
            room_link: String::new(),
            unified_link: String::new(),
            connect_cmd: "connect 127.0.0.1:30120".into(),
            invite_text: String::new(),
            auto_copy_seq: 0,
            max_players: 32,
            players_count: 0,
            objects_count: 0,
            bans_count: 0,
            locked: false,
            police_on: false,
            ambient_on: true,
            world_time: "12:00".into(),
            world_second: 0,
            world_minute_ms: 2000,
            world_weather: String::new(),
            weather_name: String::new(),
            weather_mode: "random".into(),
            weather_interval_mins: 8,
            weather_transition_secs: 60,
            weather_next_secs: 0,
            weather_pool: default_weather_pool(),
            welcome_msg: String::new(),
            announce_msg: String::new(),
            announce_interval_mins: 0,
            auto_save_mins: 15,
            snapshots_count: 0,
            control_ok: false,
            fingerprint: String::new(),
            players: Vec::new(),
            bans: Vec::new(),
            hw: None,
            chml: chml::ChmlState::default(),
            et: EtStatus::default(),
            et_installing: false,
            lan_probe: None,
            public_probe: None,
            probing_quic: false,
            remote_tag: String::new(),
            remote_notes: String::new(),
            remote_self_url: String::new(),
            seed_public_url: String::new(),
            seed_tag: String::new(),
            seed_files: 0,
            seed_size: 0,
            seed_http_ok: false,
            player_saves: Vec::new(),
            busy: false,
            msg: "准备就绪".into(),
            log: Vec::new(),
        }
    }
}

impl ServerState {
    fn to_json(&self) -> Value {
        let self_upd = !self.remote_self_url.is_empty()
            && updater::is_newer_tag(&self.remote_tag, APP_VERSION);
        json!({
            "version": APP_VERSION,
            "serverDir": self.server_dir,
            "hasServerExe": self.has_server_exe,
            "hasFrpc": self.has_frpc,
            "hasFrpcExe": self.has_frpc_exe,
            "running": self.running,
            "frpcRunning": self.frpc_running,
            "autoRestart": self.auto_restart,
            "autoBeacon": self.auto_beacon,
            "autoEt": self.auto_et,
            "roomName": self.room_name,
            "bind": self.bind,
            "port": self.port,
            "controlAddr": self.control_addr,
            "publicAddr": self.public_addr,
            "lanAddr": self.lan_addr,
            "roomLink": self.room_link,
            "unifiedLink": self.unified_link,
            "connectCmd": self.connect_cmd,
            "inviteText": self.invite_text,
            "autoCopySeq": self.auto_copy_seq,
            "maxPlayers": self.max_players,
            "playersCount": self.players_count,
            "objectsCount": self.objects_count,
            "bansCount": self.bans_count,
            "locked": self.locked,
            "policeOn": self.police_on,
            "ambientOn": self.ambient_on,
            "worldTime": self.world_time,
            "worldSecond": self.world_second,
            "worldMinuteMs": self.world_minute_ms,
            "worldWeather": self.world_weather,
            "weatherName": self.weather_name,
            "weatherMode": self.weather_mode,
            "weatherIntervalMins": self.weather_interval_mins,
            "weatherTransitionSecs": self.weather_transition_secs,
            "weatherNextSecs": self.weather_next_secs,
            "weatherPool": self.weather_pool,
            "welcomeMsg": self.welcome_msg,
            "announceMsg": self.announce_msg,
            "announceIntervalMins": self.announce_interval_mins,
            "autoSaveMins": self.auto_save_mins,
            "snapshotsCount": self.snapshots_count,
            "controlOk": self.control_ok,
            "fingerprint": self.fingerprint,
            "players": self.players,
            "bans": self.bans,
            "hw": self.hw,
            "chml": self.chml,
            "et": self.et,
            "etInstalling": self.et_installing,
            "lanProbe": self.lan_probe,
            "publicProbe": self.public_probe,
            "probingQuic": self.probing_quic,
            "remoteTag": self.remote_tag,
            "remoteNotes": self.remote_notes,
            "selfUpdateAvailable": self_upd,
            "seedPublicUrl": self.seed_public_url,
            "seedTag": self.seed_tag,
            "seedFiles": self.seed_files,
            "seedSize": self.seed_size,
            "seedHttpOk": self.seed_http_ok,
            "playerSaves": self.player_saves,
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
    last_frpc_restart: Option<Instant>,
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
    if !text.contains("world_minute_ms") {
        c.world_minute_ms = 2000;
    }
    if !text.contains("weather_mode") || c.weather_mode.trim().is_empty() {
        c.weather_mode = "random".into();
    }
    if c.weather_interval_mins == 0 {
        c.weather_interval_mins = 8;
    }
    if c.weather_transition_secs == 0 {
        c.weather_transition_secs = 60;
    } else {
        c.weather_transition_secs = c.weather_transition_secs.clamp(5, 300);
    }
    if c.weather_pool.is_empty() {
        c.weather_pool = default_weather_pool();
    } else {
        c.weather_pool = normalize_weather_pool(c.weather_pool);
    }
    if !c.world_weather.trim().is_empty() && !c.world_weather.eq_ignore_ascii_case("random") {
        c.world_weather = normalize_weather_name(&c.world_weather);
    }
    if !text.contains("auto_save_mins") {
        c.auto_save_mins = 15;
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
            auto_et: s.auto_et,
            selected_tunnel: s.chml.selected_tunnel.clone(),
            chml_node: s.chml.selected_node.clone(),
            world_minute_ms: s.world_minute_ms,
            weather_mode: s.weather_mode.clone(),
            world_weather: s.weather_name.clone(),
            weather_interval_mins: s.weather_interval_mins,
            weather_transition_secs: s.weather_transition_secs,
            weather_pool: s.weather_pool.clone(),
            welcome_msg: s.welcome_msg.clone(),
            announce_msg: s.announce_msg.clone(),
            announce_interval_mins: s.announce_interval_mins,
            auto_save_mins: s.auto_save_mins,
            seed_public_url: s.seed_public_url.clone(),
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

fn count_world_snapshots(dir: &Path) -> usize {
    let snap_dir = dir.join("world-snapshots");
    let Ok(rd) = fs::read_dir(snap_dir) else {
        return 0;
    };
    rd.flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("world-") && n.ends_with(".json"))
        })
        .count()
}

fn persist_automation_to_toml(dir: &Path, s: &ServerState) {
    let toml_path = dir.join("server.toml");
    if !toml_path.is_file() {
        return;
    }
    let mut doc = ctl::TomlDoc::load(&toml_path);
    doc.set_top_raw("welcome_msg", &json!(s.welcome_msg).to_string());
    doc.set_top_raw("announce_msg", &json!(s.announce_msg).to_string());
    doc.set_top_raw(
        "announce_interval_mins",
        &s.announce_interval_mins.min(240).to_string(),
    );
    doc.set_top_raw("auto_save_mins", &s.auto_save_mins.min(240).to_string());
    let _ = doc.save(&toml_path);
}

fn persist_world_to_toml(dir: &Path, s: &ServerState) {
    let toml_path = dir.join("server.toml");
    if !toml_path.is_file() {
        return;
    }
    let mut doc = ctl::TomlDoc::load(&toml_path);
    doc.set_top_raw("time", &json!(s.world_time).to_string());
    doc.set_top_raw("minute_ms", &s.world_minute_ms.to_string());
    doc.set_top_raw("ambient", if s.ambient_on { "true" } else { "false" });
    doc.set_top_raw("weather_mode", &json!(s.weather_mode).to_string());
    doc.set_top_raw(
        "weather_interval_mins",
        &s.weather_interval_mins.clamp(1, 120).to_string(),
    );
    doc.set_top_raw(
        "weather_transition_secs",
        &s.weather_transition_secs.clamp(5, 300).to_string(),
    );
    let pool_json = serde_json::to_string(&s.weather_pool).unwrap_or_else(|_| "[]".into());
    doc.set_top_raw("weather_pool", &pool_json);
    match s.weather_mode.as_str() {
        "native" => doc.set_top_raw("weather", "\"\""),
        "random" => doc.set_top_raw("weather", "\"random\""),
        "fixed" => {
            let w = if s.weather_name.trim().is_empty() {
                "clear"
            } else {
                s.weather_name.trim()
            };
            doc.set_top_raw("weather", &json!(w).to_string());
        }
        _ => {}
    }
    let _ = doc.save(&toml_path);
}

fn ensure_server_toml(dir: &Path, st: &Arc<Mutex<ServerState>>) -> Result<(), String> {
    let exe = dir.join("sixm-server.exe");
    if !exe.is_file() {
        return Err(format!("找不到 {}", exe.display()));
    }
    let toml_path = dir.join("server.toml");
    let res_dir = dir.join("resources");
    let core_res = ["waypoint", "world", "weapon", "race", "playerlist", "moderation"];
    let missing_res = core_res.iter().any(|name| !res_dir.join(name).is_dir());
    if !toml_path.is_file() || missing_res {
        append_log(
            st,
            if !toml_path.is_file() {
                "首次初始化服务端：运行 sixm-server.exe init…"
            } else {
                "检测到缺失核心资源（waypoint/world 等），自动运行 sixm-server.exe init 补全…"
            },
        );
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
    doc.save(&toml_path)?;
    if let Ok(s) = st.lock() {
        if doc.get_top_str("weather_mode").is_none() {
            persist_world_to_toml(dir, &s);
        }
        if doc.get_top_str("auto_save_mins").is_none() {
            persist_automation_to_toml(dir, &s);
        }
    }
    Ok(())
}

fn ensure_default_seed(dir: &Path) {
    if dir.as_os_str().is_empty() || !dir.is_dir() {
        return;
    }
    let dst = dir.join(SEED_FILENAME);
    if dst.is_file() {
        return;
    }
    if let Some(bytes) = EMBEDDED_STARTER_SAVE {
        let _ = save_seed::write_zip_bytes_if_valid(&dst, bytes);
    }
}

fn refresh_seed_fields_in_state(s: &mut ServerState, dir: &Path) {
    if let Some(m) = save_seed::inspect_seed_zip(&dir.join(SEED_FILENAME)) {
        s.seed_tag = m.tag;
        s.seed_files = m.files;
        s.seed_size = m.zip_bytes;
    } else {
        s.seed_tag.clear();
        s.seed_files = 0;
        s.seed_size = 0;
    }
    s.player_saves = save_seed::list_player_saves(dir);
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
    let toml_time = doc.get_top_str("time");
    let toml_min_ms = doc.get_top_str("minute_ms").and_then(|v| v.parse::<u32>().ok());
    let toml_ambient = doc.get_top_str("ambient").and_then(|v| match v.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    });
    let toml_wmode = doc.get_top_str("weather_mode");
    let toml_w = doc.get_top_str("weather");
    let toml_wint = doc
        .get_top_str("weather_interval_mins")
        .and_then(|v| v.parse::<u64>().ok());
    let toml_wtrans = doc
        .get_top_str("weather_transition_secs")
        .and_then(|v| v.parse::<u64>().ok());
    let toml_wpool = doc.get_top_str_list("weather_pool");
    let toml_welcome = doc.get_top_str("welcome_msg");
    let toml_announce = doc.get_top_str("announce_msg");
    let toml_ann_mins = doc
        .get_top_str("announce_interval_mins")
        .and_then(|v| v.parse::<u64>().ok());
    let toml_save_mins = doc
        .get_top_str("auto_save_mins")
        .and_then(|v| v.parse::<u64>().ok());
    let toml_pw = doc.get_top_str("password").unwrap_or_default();
    let lan_ip = lan_beacon::primary_lan_ipv4()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".into());
    let lan_addr = format!("{lan_ip}:{port}");

    let mut s = st.lock().unwrap();
    s.has_server_exe = dir.join("sixm-server.exe").is_file();
    s.has_frpc_exe = dir.join("frpc.exe").is_file();
    s.has_frpc = s.has_frpc_exe && dir.join("frpc.ini").is_file();
    s.chml.has_token = !chml::load_auth(&dir).token.is_empty();
    s.bind = bind;
    s.port = port;
    s.control_addr = control;
    if !s.running {
        s.room_password = toml_pw;
        s.max_players = max_p;
        if let Some(t) = toml_time {
            if !t.is_empty() {
                s.world_time = t;
            }
        }
        if let Some(ms) = toml_min_ms {
            s.world_minute_ms = ms;
        }
        if let Some(a) = toml_ambient {
            s.ambient_on = a;
        }
        if let Some(m) = toml_wmode {
            if !m.is_empty() {
                s.weather_mode = m;
            }
        } else if let Some(ref w) = toml_w {
            if w.eq_ignore_ascii_case("random") {
                s.weather_mode = "random".into();
            } else if !w.is_empty() {
                s.weather_mode = "fixed".into();
                s.weather_name = normalize_weather_name(w);
            }
        }
        if let Some(w) = toml_w {
            if !w.is_empty() && !w.eq_ignore_ascii_case("random") {
                s.weather_name = normalize_weather_name(&w);
            }
        }
        if let Some(mins) = toml_wint {
            s.weather_interval_mins = mins.clamp(1, 120);
        }
        if let Some(secs) = toml_wtrans {
            s.weather_transition_secs = secs.clamp(5, 300);
        }
        if let Some(pool) = toml_wpool {
            if !pool.is_empty() {
                s.weather_pool = normalize_weather_pool(pool);
            }
        }
        if let Some(w) = toml_welcome {
            s.welcome_msg = w;
        }
        if let Some(a) = toml_announce {
            s.announce_msg = a;
        }
        if let Some(m) = toml_ann_mins {
            s.announce_interval_mins = m.min(240);
        }
        if let Some(m) = toml_save_mins {
            s.auto_save_mins = m.min(240);
        }
    }
    s.snapshots_count = count_world_snapshots(&dir);
    s.lan_addr = lan_addr;
    ensure_default_seed(&dir);
    refresh_seed_fields_in_state(&mut s, &dir);
    for t in &mut s.chml.tunnels {
        t.port_match = t.local_port > 0 && t.local_port == port;
    }
    update_port_mismatch_hint(&mut s, &dir);
    refresh_invite_fields(&mut s);
}

fn update_port_mismatch_hint(s: &mut ServerState, dir: &Path) {
    if let Some(t) = s
        .chml
        .tunnels
        .iter()
        .find(|t| t.name == s.chml.selected_tunnel)
    {
        if t.local_port > 0 && t.local_port != s.port {
            s.chml.port_mismatch_hint = format!(
                "选中隧道本地端口 {} 与服务器 UDP 端口 {} 不一致（可点「对齐端口」）",
                t.local_port, s.port
            );
            return;
        }
    }
    if let Some(lp) = chml::frpc_ini_local_port(dir) {
        if lp > 0 && lp != s.port {
            s.chml.port_mismatch_hint = format!(
                "frpc.ini 本地端口 {} 与服务器 UDP 端口 {} 不一致",
                lp, s.port
            );
            return;
        }
    }
    s.chml.port_mismatch_hint.clear();
}

fn refresh_invite_fields(s: &mut ServerState) {
    let pub_opt = (!s.public_addr.trim().is_empty()).then_some(s.public_addr.trim());
    let lan_opt = (!s.lan_addr.trim().is_empty()).then_some(s.lan_addr.trim());
    let et_spec = if s.et.running && !s.et.network_name.is_empty() && !s.et.network_secret.is_empty() {
        Some(EtSpec {
            name: s.et.network_name.clone(),
            secret: s.et.network_secret.clone(),
            port: if s.et.game_port > 0 { s.et.game_port } else { s.port },
        })
    } else {
        None
    };
    let pw_opt = (!s.room_password.trim().is_empty()).then_some(s.room_password.trim());
    let seed_opt = (!s.seed_tag.trim().is_empty()).then_some(s.seed_tag.trim());
    let seed_url_opt = (!s.seed_public_url.trim().is_empty()).then_some(s.seed_public_url.trim());
    let target = pub_opt.unwrap_or_else(|| lan_opt.unwrap_or("127.0.0.1:30120"));

    s.unified_link = room::build_unified_room_link_with_seed(
        pub_opt,
        lan_opt,
        et_spec.as_ref(),
        pw_opt,
        seed_opt,
        seed_url_opt,
    );
    s.room_link = s.unified_link.clone();
    s.connect_cmd = match pw_opt {
        Some(pw) => format!("connect {target} {pw}"),
        None => format!("connect {target}"),
    };
    s.invite_text = room::build_unified_invite_text_with_seed(
        &s.room_name,
        target,
        lan_opt,
        et_spec.as_ref(),
        pw_opt,
        seed_opt,
        seed_url_opt,
        &format!("v{APP_VERSION}"),
    );
}

fn server_et_hints() -> Vec<PathBuf> {
    vec![
        PathBuf::from(r"D:\BaiduNetdiskDownload\GTA6.CYBERLEEK\Larp\easytier"),
        PathBuf::from(r"C:\SixM-Server\easytier"),
    ]
}

fn run_quic_self_check(st: &Arc<Mutex<ServerState>>) {
    let (lan_addr, pub_addr) = {
        let mut s = st.lock().unwrap();
        if s.probing_quic {
            return;
        }
        s.probing_quic = true;
        s.msg = "正在发送 1200B QUIC 真握手探针检测内/外网连通性…".into();
        (s.lan_addr.clone(), s.public_addr.clone())
    };
    let st2 = Arc::clone(st);
    std::thread::spawn(move || {
        let lan_res = quic_probe::probe_quic_udp(&lan_addr, 2, 1000);
        let pub_res = if !pub_addr.trim().is_empty() {
            Some(quic_probe::probe_quic_udp(&pub_addr, 3, 1200))
        } else {
            None
        };
        let summary = if let Some(ref pr) = pub_res {
            if pr.ok {
                format!("外网 QUIC 通畅（{}）· 内网 {}", pr.detail, lan_res.detail)
            } else {
                format!("外网探针异常：{}", pr.detail)
            }
        } else if lan_res.ok {
            format!("内网 QUIC 通畅（{}）· 暂无公网地址", lan_res.detail)
        } else {
            format!("内网 QUIC 未响应：{}", lan_res.detail)
        };
        append_log(&st2, format!("[QUIC自检] {summary}"));
        if let Ok(mut s) = st2.lock() {
            s.lan_probe = Some(lan_res);
            s.public_probe = pub_res;
            s.probing_quic = false;
            s.msg = summary;
        }
    });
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

fn select_tunnel_in_state(s: &mut ServerState, tunnel_name: &str, dir: &Path) -> Option<chml::ChmlTunnel> {
    let idx = s
        .chml
        .tunnels
        .iter()
        .position(|t| t.name == tunnel_name)
        .or_else(|| s.chml.tunnels.iter().position(|t| t.port_match))
        .or_else(|| (!s.chml.tunnels.is_empty()).then_some(0))?;
    let t = s.chml.tunnels[idx].clone();
    s.chml.selected_tunnel = t.name.clone();
    if !t.node.is_empty() {
        s.chml.selected_node = t.node.clone();
    }
    if !t.addr.is_empty() {
        // 已有域名地址、端口没变时不被节点裸 IPv4 覆盖
        let cur_is_dom = !s.public_addr.is_empty()
            && !chml::is_ipv4(
                s.public_addr
                    .rsplit_once(':')
                    .map_or(s.public_addr.as_str(), |(h, _)| h),
            );
        let new_is_ipv4 = chml::is_ipv4(
            t.addr
                .rsplit_once(':')
                .map_or(t.addr.as_str(), |(h, _)| h),
        );
        let same_port = s
            .public_addr
            .rsplit_once(':')
            .zip(t.addr.rsplit_once(':'))
            .is_some_and(|((_, p1), (_, p2))| p1 == p2);
        if !(cur_is_dom && new_is_ipv4 && same_port) {
            s.public_addr = t.addr.clone();
        }
    }
    update_port_mismatch_hint(s, dir);
    refresh_invite_fields(s);
    Some(t)
}

fn spawn_probe_tunnels(st: &Arc<Mutex<ServerState>>) {
    let snapshot = st.lock().unwrap().chml.tunnels.clone();
    if snapshot.is_empty() {
        return;
    }
    let st2 = Arc::clone(st);
    std::thread::spawn(move || {
        let mut probed = snapshot;
        chml::probe_tunnels_latency(&mut probed);
        let mut s = st2.lock().unwrap();
        for nt in probed {
            if let Some(cur) = s.chml.tunnels.iter_mut().find(|x| x.name == nt.name) {
                cur.ping_ms = nt.ping_ms;
            }
        }
    });
}

fn apply_chml_tunnels(
    st: &Arc<Mutex<ServerState>>,
    auth_opt: Option<&chml::ChmlAuth>,
    tunnels: Vec<chml::ChmlTunnel>,
    status_text: String,
    status_kind: &str,
) {
    let dir_s = st.lock().unwrap().server_dir.clone();
    let dir = PathBuf::from(&dir_s);
    {
        let mut s = st.lock().unwrap();
        s.chml.tunnels = tunnels;
        s.chml.status_text = status_text;
        s.chml.status_kind = status_kind.to_string();
        if let Some(a) = auth_opt {
            s.chml.logged_in = !a.jwt.is_empty() || !a.token.is_empty();
            if !a.user.is_empty() {
                s.chml.user = a.user.clone();
            }
            if !a.login_at.is_empty() {
                s.chml.login_at = a.login_at.clone();
            }
            s.chml.has_token = !a.token.is_empty();
        }
        let wanted = s.chml.selected_tunnel.clone();
        if let Some(t) = select_tunnel_in_state(&mut s, &wanted, &dir) {
            let _ = t;
        } else if let Some(pref) = chml::pick_preferred_addr(&s.chml.tunnels, &s.public_addr) {
            s.public_addr = pref;
            refresh_invite_fields(&mut s);
        }
    }
    save_ui_cfg(st);
    spawn_probe_tunnels(st);
}

fn start_frpc(st: &Arc<Mutex<ServerState>>, handles: &Arc<Mutex<RuntimeHandles>>) -> Result<(), String> {
    let (dir, selected) = {
        let mut s = st.lock().unwrap();
        s.want_frpc = true;
        let t = s
            .chml
            .tunnels
            .iter()
            .find(|x| x.name == s.chml.selected_tunnel)
            .cloned()
            .or_else(|| s.chml.tunnels.first().cloned());
        (PathBuf::from(&s.server_dir), t)
    };
    let exe = dir.join("frpc.exe");
    let ini = dir.join("frpc.ini");
    if !exe.is_file() {
        let msg = "同目录未找到 frpc.exe（可点「安装 / 修复 frpc」自动安装）".to_string();
        if let Ok(mut s) = st.lock() {
            s.msg = msg.clone();
        }
        return Err(msg);
    }
    if !ini.is_file() {
        let auth = chml::load_auth(&dir);
        if let Err(e) = chml::ensure_frpc_ini(&dir, &auth, selected.as_ref()) {
            if let Ok(mut s) = st.lock() {
                s.msg = e.clone();
            }
            return Err(e);
        }
    }
    sync_toml_into_state(st);
    if chml::is_chml_launcher_running() {
        append_log(st, "[FRP] 提示：检测到 ChmlFrpLauncher 正在运行；如报隧道已存在请关闭启动器里的隧道或直接复用它");
    }
    let mut h = handles.lock().unwrap();
    if let Some(c) = h.frpc_child.as_mut() {
        if c.try_wait().ok().flatten().is_none() {
            return Ok(());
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
            append_log(st, "[FRP] 已启动 frpc（-c frpc.ini）");
            Ok(())
        }
        Err(e) => {
            let msg = format!("frpc 启动失败：{e}");
            if let Ok(mut s) = st.lock() {
                s.msg = msg.clone();
            }
            Err(msg)
        }
    }
}

fn one_click_host(
    st: &Arc<Mutex<ServerState>>,
    handles: &Arc<Mutex<RuntimeHandles>>,
    et_mgr: &Arc<EasyTierManager>,
) {
    append_log(st, "一键开房：正在启动专服核心、穿透与 P2P 联动…");
    let already = st.lock().unwrap().running;
    if !already {
        if let Err(e) = start_server_proc(st, handles) {
            append_log(st, e.clone());
            st.lock().unwrap().msg = e;
            return;
        }
    }
    let st2 = Arc::clone(st);
    let h2 = Arc::clone(handles);
    let et2 = Arc::clone(et_mgr);
    std::thread::spawn(move || {
        let dir = PathBuf::from(&st2.lock().unwrap().server_dir);
        let ctl_addr = st2.lock().unwrap().control_addr.clone();
        for _ in 0..24 {
            std::thread::sleep(Duration::from_millis(250));
            let tok = ctl::read_control_token(&dir);
            if !tok.is_empty() && ctl::call(&ctl_addr, &tok, json!({"cmd": "status"})).is_ok() {
                break;
            }
        }
        let launcher_up = chml::is_chml_launcher_running();
        let port = st2.lock().unwrap().port;
        if launcher_up {
            append_log(&st2, "检测到 ChmlFrpLauncher 在运行：直接使用其隧道映射（不重复启动 frpc）");
            if st2.lock().unwrap().chml.tunnels.is_empty() {
                if let Ok((ts, _)) = chml::read_launcher_tunnels(port) {
                    apply_chml_tunnels(
                        &st2,
                        None,
                        ts.clone(),
                        format!("已读取本机启动器 · UDP 隧道 {} 条", ts.len()),
                        "ok",
                    );
                }
            }
        } else {
            let empty_tunnels = st2.lock().unwrap().chml.tunnels.is_empty();
            if empty_tunnels {
                if let Ok((ts, ini_opt)) = chml::read_launcher_tunnels(port) {
                    if let Some(ini) = ini_opt {
                        if !dir.join("frpc.ini").is_file() {
                            let _ = fs::write(dir.join("frpc.ini"), ini.as_bytes());
                        }
                    }
                    apply_chml_tunnels(
                        &st2,
                        None,
                        ts.clone(),
                        format!("已从启动器导入 · UDP 隧道 {} 条", ts.len()),
                        "ok",
                    );
                }
            }
            let selected = {
                let s = st2.lock().unwrap();
                s.chml
                    .tunnels
                    .iter()
                    .find(|x| x.name == s.chml.selected_tunnel)
                    .cloned()
                    .or_else(|| s.chml.tunnels.first().cloned())
            };
            let auth = chml::load_auth(&dir);
            let _ = chml::ensure_frpc_ini(&dir, &auth, selected.as_ref());
            if let Err(e) = start_frpc(&st2, &h2) {
                append_log(&st2, format!("一键开房提示：{e}"));
            }
        }

        // 若 EasyTier 已就绪或用户开启了 P2P 自启，同时拉起 EasyTier 组网以提供多路 P2P 直连
        let should_et = st2.lock().unwrap().auto_et || et2.is_installed();
        if should_et && !et2.is_running() {
            match et2.start_host(port, &server_et_hints()) {
                Ok(et_st) => {
                    append_log(&st2, format!("[P2P] EasyTier 已就绪（网络 {}）", et_st.network_name));
                    if let Ok(mut s) = st2.lock() {
                        s.et = et_st;
                    }
                }
                Err(e) => append_log(&st2, format!("[P2P] 联动未开启：{e}")),
            }
        }

        let mut s = st2.lock().unwrap();
        s.chml.launcher_running = launcher_up;
        refresh_invite_fields(&mut s);
        if !s.public_addr.is_empty() || s.et.running {
            s.auto_copy_seq = s.auto_copy_seq.saturating_add(1);
            let addr_show = if !s.public_addr.is_empty() {
                s.public_addr.clone()
            } else {
                s.lan_addr.clone()
            };
            s.msg = format!("一键开房完成：{addr_show}（统一专属链接已复制，1.8s 后自动测 QUIC 连通）");
            drop(s);
            append_log(&st2, format!("房间已开好 → {addr_show}（已触发复制专属链接）"));
            std::thread::sleep(Duration::from_millis(1800));
            run_quic_self_check(&st2);
        } else {
            s.msg = format!("专服已上线（内网 {}；如需外网请在穿透页选隧道或开启 EasyTier P2P）", s.lan_addr);
        }
    });
}

fn stop_frpc(st: &Arc<Mutex<ServerState>>, handles: &Arc<Mutex<RuntimeHandles>>) {
    if let Ok(mut s) = st.lock() {
        s.want_frpc = false;
    }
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

fn spawn_background_loops(
    st: Arc<Mutex<ServerState>>,
    handles: Arc<Mutex<RuntimeHandles>>,
    et_mgr: Arc<EasyTierManager>,
) {
    // 1) 硬件采样与控制通道同步线程（1.2s）
    let st1 = Arc::clone(&st);
    let h1 = Arc::clone(&handles);
    let et1 = Arc::clone(&et_mgr);
    std::thread::spawn(move || {
        let brand = sysinfo::read_cpu_brand();
        let mut prev_cpu = sysinfo::sample_cpu_times();
        std::thread::sleep(Duration::from_millis(250));
        let mut loop_tick: u32 = 0;
        loop {
            loop_tick = loop_tick.wrapping_add(1);
            let (snap, next_cpu) = sysinfo::collect_snapshot(&brand, prev_cpu);
            prev_cpu = next_cpu;

            // 探测子进程存活与崩服自动重启
            let (dir_s, ctl_addr, want_run, auto_rst, want_frpc_flag) = {
                let s = st1.lock().unwrap();
                (
                    s.server_dir.clone(),
                    s.control_addr.clone(),
                    s.want_running,
                    s.auto_restart,
                    s.want_frpc,
                )
            };
            let launcher_up = if loop_tick % 5 == 1 {
                Some(chml::is_chml_launcher_running())
            } else {
                None
            };
            let et_snap = if loop_tick % 3 == 1 {
                Some(et1.status())
            } else {
                None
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
                if let Some(up) = launcher_up {
                    s.chml.launcher_running = up;
                }
                if let Some(et_st) = et_snap {
                    let changed = s.et.running != et_st.running
                        || s.et.network_name != et_st.network_name
                        || s.et.game_port != et_st.game_port;
                    s.et = et_st;
                    if changed {
                        refresh_invite_fields(&mut s);
                    }
                }
                if !dir_s.is_empty() {
                    let dp = Path::new(&dir_s);
                    s.has_frpc_exe = dp.join("frpc.exe").is_file();
                    s.has_frpc = s.has_frpc_exe && dp.join("frpc.ini").is_file();
                    if loop_tick % 5 == 1 {
                        refresh_seed_fields_in_state(&mut s, dp);
                    }
                }
                if let Some(ref st_val) = status_res {
                    s.control_ok = true;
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
                        let hh = w.get("hour").and_then(Value::as_u64).unwrap_or(12);
                        let mm = w.get("minute").and_then(Value::as_u64).unwrap_or(0);
                        let ss = w.get("second").and_then(Value::as_u64).unwrap_or(0);
                        s.world_time = w
                            .get("time")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("{hh:02}:{mm:02}"));
                        s.world_second = (ss % 60) as u8;
                        s.world_minute_ms = w
                            .get("ms_per_minute")
                            .and_then(Value::as_u64)
                            .unwrap_or(2000) as u32;
                        s.world_weather = w
                            .get("weather")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        s.weather_name = w
                            .get("weather_name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        s.weather_mode = w
                            .get("weather_mode")
                            .and_then(Value::as_str)
                            .unwrap_or("native")
                            .to_string();
                        s.weather_interval_mins = w
                            .get("weather_interval_mins")
                            .and_then(Value::as_u64)
                            .unwrap_or(8);
                        if let Some(secs) = w.get("weather_transition_secs").and_then(Value::as_u64) {
                            s.weather_transition_secs = secs.clamp(5, 300);
                        }
                        s.weather_next_secs = w
                            .get("weather_next_secs")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        if let Some(arr) = w.get("weather_pool").and_then(Value::as_array) {
                            let pool: Vec<String> = arr
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect();
                            if !pool.is_empty() {
                                s.weather_pool = pool;
                            }
                        }
                        s.ambient_on = w.get("ambient").and_then(Value::as_bool).unwrap_or(true);
                    }
                    if let Some(au) = st_val.get("automation") {
                        s.welcome_msg = au
                            .get("welcome_msg")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        s.announce_msg = au
                            .get("announce_msg")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        s.announce_interval_mins = au
                            .get("announce_interval_mins")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        s.auto_save_mins = au
                            .get("auto_save_mins")
                            .and_then(Value::as_u64)
                            .unwrap_or(15);
                        s.snapshots_count = au
                            .get("snapshots_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as usize;
                    }
                } else if !online {
                    s.control_ok = false;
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

            let can_frpc_restart = want_frpc_flag && !frpc_alive && !launcher_up.unwrap_or(false) && {
                let s = st1.lock().unwrap();
                s.has_frpc
            };
            if can_frpc_restart {
                let allow = {
                    let mut h = h1.lock().unwrap();
                    let ok = h.last_frpc_restart.is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
                    if ok {
                        h.last_frpc_restart = Some(Instant::now());
                    }
                    ok
                };
                if allow {
                    append_log(&st1, "[FRP] 守护：frpc 意外断开，正在自动重连…");
                    let _ = start_frpc(&st1, &h1);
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
                let self_url = rel
                    .assets
                    .iter()
                    .find(|a| {
                        let low = a.name.to_ascii_lowercase();
                        low.contains("sixm-pro-server") && low.ends_with(".exe")
                    })
                    .map(|a| a.url.clone())
                    .unwrap_or_default();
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
                                &["server.toml", "sixm-server.key", "sixm-server.cert", "admins.txt", "bans.json", "auth.json", "frpc.ini"],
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
                    s.remote_self_url = self_url;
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

fn start_self_update(st: &Arc<Mutex<ServerState>>, handles: &Arc<Mutex<RuntimeHandles>>) {
    let (busy, running, dir_s) = {
        let s = st.lock().unwrap();
        (s.busy, s.running, s.server_dir.clone())
    };
    if busy {
        return;
    }
    if running {
        st.lock().unwrap().msg = "请先停止专服后再自动更新控制台与核心".into();
        return;
    }
    let Ok(exe_path) = std::env::current_exe() else {
        st.lock().unwrap().msg = "无法定位当前控制台 EXE 路径".into();
        return;
    };
    {
        let mut s = st.lock().unwrap();
        s.busy = true;
        s.msg = "正在拉取最新版本并升级专服核心与控制台…".into();
    }
    let st2 = Arc::clone(st);
    let h2 = Arc::clone(handles);
    std::thread::spawn(move || {
        let rel = match updater::fetch_latest_release() {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("自动更新检查失败：{e}");
                append_log(&st2, msg.clone());
                if let Ok(mut s) = st2.lock() {
                    s.msg = msg;
                    s.busy = false;
                }
                return;
            }
        };
        if !updater::is_newer_tag(&rel.tag, APP_VERSION) {
            let msg = format!("当前已是最新版本 v{APP_VERSION}");
            if let Ok(mut s) = st2.lock() {
                s.remote_tag = rel.tag;
                s.msg = msg;
                s.busy = false;
            }
            return;
        }
        let srv_core = rel.assets.iter().find(|a| {
            let low = a.name.to_ascii_lowercase();
            low.contains("sixm-cn-server") && low.ends_with(".zip")
        });
        if let Some(asset) = srv_core {
            let dir = PathBuf::from(&dir_s);
            if dir.is_dir() {
                match updater::download_bytes_with_mirror(&asset.url).and_then(|bytes| {
                    updater::extract_zip_preserving(
                        &bytes,
                        &dir,
                        &["server.toml", "sixm-server.key", "sixm-server.cert", "admins.txt", "bans.json", "auth.json", "frpc.ini"],
                    )
                }) {
                    Ok(n) => append_log(&st2, format!("自更新专服核心：更新 {n} 个文件（配置/密钥保留）")),
                    Err(e) => append_log(&st2, format!("自更新专服核心跳过：{e}")),
                }
            }
        }
        let self_asset = rel.assets.iter().find(|a| {
            let low = a.name.to_ascii_lowercase();
            low.contains("sixm-pro-server") && low.ends_with(".exe")
        });
        let Some(exe_asset) = self_asset else {
            let msg = format!("远端 {} 未找到控制台 EXE 安装包", rel.tag);
            if let Ok(mut s) = st2.lock() {
                s.msg = msg;
                s.busy = false;
            }
            return;
        };
        append_log(&st2, format!("开始下载 {}…", exe_asset.name));
        match updater::stage_self_update(&exe_asset.url, &exe_path) {
            Ok(staged) => {
                if let Ok(mut h) = h2.lock() {
                    stop_child(&mut h.frpc_child, false);
                }
                match updater::spawn_replace_and_restart(&exe_path, &staged) {
                    Ok(()) => {
                        let msg = format!("已升级至 {}，正在重启控制台…", rel.tag);
                        append_log(&st2, msg.clone());
                        if let Ok(mut s) = st2.lock() {
                            s.msg = msg;
                        }
                        std::thread::sleep(Duration::from_millis(350));
                        std::process::exit(0);
                    }
                    Err(e) => {
                        let msg = format!("拉起重启替换失败：{e}");
                        append_log(&st2, msg.clone());
                        if let Ok(mut s) = st2.lock() {
                            s.msg = msg;
                            s.busy = false;
                        }
                    }
                }
            }
            Err(e) => {
                let msg = format!("控制台自动更新失败：{e}");
                append_log(&st2, msg.clone());
                if let Ok(mut s) = st2.lock() {
                    s.msg = msg;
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
    et_mgr: &Arc<EasyTierManager>,
    seed_srv: &Option<Arc<SeedHttpServer>>,
) {
    match cmd {
        "pickServerDir" => {
            let st2 = Arc::clone(st);
            let ss2 = seed_srv.clone();
            std::thread::spawn(move || {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_title("选择包含 sixm-server.exe 的目录")
                    .pick_folder()
                {
                    if let Some(ref srv) = ss2 {
                        srv.set_server_dir(dir.clone());
                    }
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
        "oneClickHost" => one_click_host(st, handles, et_mgr),
        "probeQuic" => run_quic_self_check(st),
        "etInstall" => {
            if st.lock().unwrap().et_installing {
                return;
            }
            let st2 = Arc::clone(st);
            let et2 = Arc::clone(et_mgr);
            std::thread::spawn(move || {
                {
                    let mut s = st2.lock().unwrap();
                    s.et_installing = true;
                    s.msg = "正在下载 EasyTier 免驱 P2P 组件（国内镜像加速）…".into();
                }
                match et2.ensure_installed(&server_et_hints()) {
                    Ok(ok) => {
                        append_log(&st2, format!("[P2P] {ok}"));
                        let mut s = st2.lock().unwrap();
                        s.et = et2.status();
                        s.et_installing = false;
                        s.msg = ok;
                    }
                    Err(e) => {
                        append_log(&st2, format!("[P2P] 安装失败：{e}"));
                        let mut s = st2.lock().unwrap();
                        s.et_installing = false;
                        s.msg = format!("安装 EasyTier 失败：{e}");
                    }
                }
            });
        }
        "etToggle" => {
            if et_mgr.is_running() {
                et_mgr.stop();
                {
                    let mut s = st.lock().unwrap();
                    s.auto_et = false;
                    s.et = et_mgr.status();
                    refresh_invite_fields(&mut s);
                    s.msg = "EasyTier P2P 组网已停止".into();
                }
                save_ui_cfg(st);
                append_log(st, "[P2P] EasyTier P2P 组网已停止");
            } else {
                let st2 = Arc::clone(st);
                let et2 = Arc::clone(et_mgr);
                std::thread::spawn(move || {
                    let port = {
                        let mut s = st2.lock().unwrap();
                        s.et_installing = true;
                        s.auto_et = true;
                        s.msg = "正在启动 EasyTier 免驱 P2P 组网…".into();
                        s.port
                    };
                    save_ui_cfg(&st2);
                    match et2.start_host(port, &server_et_hints()) {
                        Ok(et_st) => {
                            let msg = format!("EasyTier P2P 已开启（网络 {} · 等待好友加入）", et_st.network_name);
                            append_log(&st2, format!("[P2P] {msg}"));
                            let mut s = st2.lock().unwrap();
                            s.et = et_st;
                            s.et_installing = false;
                            refresh_invite_fields(&mut s);
                            s.msg = msg;
                        }
                        Err(e) => {
                            append_log(&st2, format!("[P2P] 启动失败：{e}"));
                            let mut s = st2.lock().unwrap();
                            s.et_installing = false;
                            s.msg = e;
                        }
                    }
                });
            }
        }
        "etResetKey" => {
            let was_running = et_mgr.is_running();
            let port = st.lock().unwrap().port;
            if was_running {
                et_mgr.stop();
            }
            let spec = et_mgr.reset_host_spec(port);
            if was_running {
                let _ = et_mgr.start_host(port, &server_et_hints());
            }
            {
                let mut s = st.lock().unwrap();
                s.et = et_mgr.status();
                refresh_invite_fields(&mut s);
                s.msg = format!("已重置 P2P 组网口令 → {}", spec.name);
            }
            append_log(st, format!("[P2P] 已生成全新 EasyTier 组网口令：{}", spec.name));
        }
        "toggleFrpc" => {
            if st.lock().unwrap().frpc_running {
                stop_frpc(st, handles);
            } else {
                let st2 = Arc::clone(st);
                let h2 = Arc::clone(handles);
                std::thread::spawn(move || {
                    let _ = start_frpc(&st2, &h2);
                });
            }
        }
        "chmlReadLogin" => {
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                let (dir, port) = {
                    let mut s = st2.lock().unwrap();
                    s.chml.status_text = "正在读取浏览器或本机登录状态…".into();
                    s.chml.status_kind = "idle".into();
                    (PathBuf::from(&s.server_dir), s.port)
                };
                match chml::read_or_renew_login(&dir, port, true) {
                    Ok((auth, ts)) => {
                        let cnt = ts.len();
                        let who = if auth.user.is_empty() { "已登录".to_string() } else { auth.user.clone() };
                        apply_chml_tunnels(
                            &st2,
                            Some(&auth),
                            ts,
                            format!("{who} · UDP 隧道 {cnt} 条"),
                            "ok",
                        );
                        append_log(&st2, format!("ChmlFrp 账号已连通（{who}），读到 {cnt} 条 UDP 隧道"));
                        st2.lock().unwrap().msg = format!("ChmlFrp 登录成功（{who}），已载入 {cnt} 条 UDP 隧道");
                    }
                    Err(e) => {
                        let mut s = st2.lock().unwrap();
                        s.chml.status_text = e.clone();
                        s.chml.status_kind = "bad".into();
                        s.msg = e.clone();
                        drop(s);
                        append_log(&st2, format!("读取 ChmlFrp 登录失败：{e}"));
                    }
                }
            });
        }
        "chmlOpenLogin" => {
            let dir = PathBuf::from(&st.lock().unwrap().server_dir);
            match chml::open_login_browser(&dir) {
                Ok(m) => {
                    append_log(st, m.clone());
                    st.lock().unwrap().msg = m;
                }
                Err(e) => st.lock().unwrap().msg = e,
            }
        }
        "chmlOpenPanel" => {
            chml::open_panel_page();
            st.lock().unwrap().msg = "已打开 ChmlFrp 面板个人信息页（可复制面板 Token 粘贴回来）".into();
        }
        "chmlBindToken" => {
            let tk = value.trim().to_string();
            if tk.is_empty() {
                st.lock().unwrap().msg = "请先粘贴 ChmlFrp 面板 Token（面板 → 个人信息 → Token）".into();
                return;
            }
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                let (dir, port) = {
                    let mut s = st2.lock().unwrap();
                    s.chml.status_text = "正在校验面板 Token…".into();
                    s.chml.status_kind = "idle".into();
                    (PathBuf::from(&s.server_dir), s.port)
                };
                match chml::fetch_tunnels_token(&tk, port) {
                    Ok(ts) => {
                        let mut auth = chml::load_auth(&dir);
                        auth.token = tk;
                        if auth.login_at.is_empty() {
                            auth.login_at = sixm_pro_core::epoch_millis_stamp();
                        }
                        chml::save_auth(&dir, &auth);
                        let cnt = ts.len();
                        apply_chml_tunnels(
                            &st2,
                            Some(&auth),
                            ts,
                            format!("Token 已绑定 · UDP 隧道 {cnt} 条"),
                            "ok",
                        );
                        append_log(&st2, format!("ChmlFrp Token 绑定成功，读到 {cnt} 条 UDP 隧道"));
                        st2.lock().unwrap().msg = format!("面板 Token 绑定成功，读到 {cnt} 条 UDP 隧道");
                    }
                    Err(e) => {
                        let mut s = st2.lock().unwrap();
                        s.chml.status_text = format!("Token 绑定失败：{e}");
                        s.chml.status_kind = "bad".into();
                        s.msg = format!("Token 绑定失败：{e}");
                    }
                }
            });
        }
        "chmlLogout" => {
            let dir = PathBuf::from(&st.lock().unwrap().server_dir);
            chml::drop_auth(&dir);
            {
                let mut s = st.lock().unwrap();
                s.chml.logged_in = false;
                s.chml.has_token = false;
                s.chml.user.clear();
                s.chml.login_at.clear();
                s.chml.tunnels.clear();
                s.chml.status_text = "已退出登录并清除本机 auth.json".into();
                s.chml.status_kind = "idle".into();
                s.msg = "已退出 ChmlFrp 登录状态".into();
            }
            append_log(st, "已清除本机 ChmlFrp auth.json 登录状态");
        }
        "chmlRefreshTunnels" => {
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                let (dir, port) = {
                    let s = st2.lock().unwrap();
                    (PathBuf::from(&s.server_dir), s.port)
                };
                match chml::read_or_renew_login(&dir, port, false) {
                    Ok((auth, ts)) => {
                        let cnt = ts.len();
                        let label = if !auth.user.is_empty() {
                            format!("{} · UDP 隧道 {cnt} 条", auth.user)
                        } else {
                            format!("已连接 · UDP 隧道 {cnt} 条")
                        };
                        apply_chml_tunnels(&st2, Some(&auth), ts, label, "ok");
                        st2.lock().unwrap().msg = format!("已刷新 {cnt} 条 UDP 隧道并重测延迟");
                    }
                    Err(err_api) => match chml::read_launcher_tunnels(port) {
                        Ok((ts, _)) => {
                            let cnt = ts.len();
                            apply_chml_tunnels(
                                &st2,
                                None,
                                ts,
                                format!("本机启动器 · UDP 隧道 {cnt} 条"),
                                "ok",
                            );
                            st2.lock().unwrap().msg = format!("已从本机启动器刷新 {cnt} 条隧道");
                        }
                        Err(_) => {
                            let mut s = st2.lock().unwrap();
                            s.chml.status_text = err_api.clone();
                            s.chml.status_kind = "warn".into();
                            s.msg = err_api;
                        }
                    },
                }
            });
        }
        "chmlUseTunnel" => {
            let name = value.trim().to_string();
            let dir = PathBuf::from(&st.lock().unwrap().server_dir);
            let picked = {
                let mut s = st.lock().unwrap();
                let t = select_tunnel_in_state(&mut s, &name, &dir);
                if let Some(ref tu) = t {
                    s.msg = if tu.port_match {
                        format!("已选用隧道「{}」→ {}", tu.name, tu.addr)
                    } else {
                        format!("已选用「{}」→ {}（注意：本地端口 {} ≠ 服务器 {}，可点对齐端口）", tu.name, tu.addr, tu.local_port, s.port)
                    };
                }
                t
            };
            save_ui_cfg(st);
            if let Some(tu) = picked {
                append_log(st, format!("切换使用隧道「{}」→ {}", tu.name, tu.addr));
                let st2 = Arc::clone(st);
                std::thread::spawn(move || {
                    let auth = chml::load_auth(&dir);
                    if !auth.token.is_empty() && !tu.is_local {
                        if let Err(e) = chml::ensure_frpc_ini(&dir, &auth, Some(&tu)) {
                            append_log(&st2, format!("更新 frpc.ini 提示：{e}"));
                        } else {
                            sync_toml_into_state(&st2);
                        }
                    }
                });
            }
        }
        "chmlCreateTunnel" => {
            let v: Value = serde_json::from_str(value).unwrap_or(Value::Null);
            let name = v.get("name").and_then(Value::as_str).unwrap_or("sixm-room").trim().to_string();
            let node = v.get("node").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let rp = v.get("remotePort").and_then(Value::as_u64).unwrap_or(0) as u16;
            if rp == 0 {
                st.lock().unwrap().msg = "外网端口请填写 10000–65535 之间的数字".into();
                return;
            }
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                let (dir, port) = {
                    let s = st2.lock().unwrap();
                    (PathBuf::from(&s.server_dir), s.port)
                };
                let auth = chml::load_auth(&dir);
                match chml::create_udp_tunnel(&auth.token, &name, &node, port, rp) {
                    Ok(()) => {
                        append_log(&st2, format!("已新建 UDP 隧道：{name}（节点 {node}，本机 {port} → 外网 {rp}）"));
                        if let Ok(ts) = chml::fetch_tunnels_token(&auth.token, port) {
                            {
                                let mut s = st2.lock().unwrap();
                                s.chml.selected_tunnel = name.clone();
                                s.chml.selected_node = node;
                            }
                            apply_chml_tunnels(&st2, Some(&auth), ts, format!("已新建隧道「{name}」"), "ok");
                            st2.lock().unwrap().msg = format!("UDP 隧道「{name}」创建成功并已自动应用");
                        }
                    }
                    Err(e) => {
                        append_log(&st2, format!("新建隧道失败：{e}"));
                        st2.lock().unwrap().msg = format!("新建隧道失败：{e}");
                    }
                }
            });
        }
        "chmlPingNodes" => {
            if st.lock().unwrap().chml.testing_nodes {
                return;
            }
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                let (dir, tunnels) = {
                    let mut s = st2.lock().unwrap();
                    s.chml.testing_nodes = true;
                    s.msg = "正在拉取 ChmlFrp 全节点表并并发测速…".into();
                    (PathBuf::from(&s.server_dir), s.chml.tunnels.clone())
                };
                let auth = chml::load_auth(&dir);
                match chml::fetch_nodes_and_ping(&auth, &tunnels) {
                    Ok(nodes) => {
                        let cnt = nodes.len();
                        let tested = nodes.iter().filter(|n| n.ping_ms.is_some()).count();
                        let mut s = st2.lock().unwrap();
                        s.chml.nodes = nodes;
                        s.chml.testing_nodes = false;
                        s.msg = format!("节点表加载 {cnt} 个（其中 {tested} 个完成实测延迟）");
                        drop(s);
                        append_log(&st2, format!("ChmlFrp 节点测速完成：{cnt} 个节点，{tested} 个有延迟数据"));
                    }
                    Err(e) => {
                        let mut s = st2.lock().unwrap();
                        s.chml.testing_nodes = false;
                        s.msg = format!("节点测速失败：{e}");
                    }
                }
            });
        }
        "chmlInstallFrpc" => {
            if st.lock().unwrap().chml.installing_frpc {
                return;
            }
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                let dir = {
                    let mut s = st2.lock().unwrap();
                    s.chml.installing_frpc = true;
                    s.msg = "正在下载官方 frpc 0.51.2（通过国内镜像加速）…".into();
                    PathBuf::from(&s.server_dir)
                };
                append_log(&st2, "开始安装官方 frp 0.51.2 frpc.exe…");
                match chml::install_frpc_exe(&dir) {
                    Ok(ok) => {
                        sync_toml_into_state(&st2);
                        let mut s = st2.lock().unwrap();
                        s.chml.installing_frpc = false;
                        s.msg = ok.clone();
                        drop(s);
                        append_log(&st2, ok);
                    }
                    Err(e) => {
                        let mut s = st2.lock().unwrap();
                        s.chml.installing_frpc = false;
                        s.msg = format!("安装 frpc 失败：{e}");
                        drop(s);
                        append_log(&st2, format!("安装 frpc 失败：{e}"));
                    }
                }
            });
        }
        "chmlAlignPort" => {
            let (dir, target_port, was_running, tunnel_name) = {
                let s = st.lock().unwrap();
                let lp = s
                    .chml
                    .tunnels
                    .iter()
                    .find(|t| t.name == s.chml.selected_tunnel)
                    .or_else(|| s.chml.tunnels.first())
                    .map(|t| t.local_port)
                    .filter(|&p| p > 0)
                    .or_else(|| chml::frpc_ini_local_port(Path::new(&s.server_dir)))
                    .unwrap_or(0);
                (PathBuf::from(&s.server_dir), lp, s.running, s.chml.selected_tunnel.clone())
            };
            if target_port == 0 {
                st.lock().unwrap().msg = "当前没有可对齐的隧道本地端口".into();
                return;
            }
            let toml_path = dir.join("server.toml");
            if toml_path.is_file() {
                let mut doc = ctl::TomlDoc::load(&toml_path);
                doc.set_top_raw("bind", &format!("\"0.0.0.0:{target_port}\""));
                let _ = doc.save(&toml_path);
            }
            sync_toml_into_state(st);
            {
                let mut s = st.lock().unwrap();
                let _ = select_tunnel_in_state(&mut s, &tunnel_name, &dir);
            }
            save_ui_cfg(st);
            if was_running {
                stop_server_proc(st, handles);
                std::thread::sleep(Duration::from_millis(350));
                let _ = start_server_proc(st, handles);
            }
            let msg = format!("已将服务器 UDP 端口对齐到隧道本地端口 {target_port}");
            append_log(st, msg.clone());
            st.lock().unwrap().msg = msg;
        }
        "chmlImportLauncher" => {
            let (dir, port) = {
                let s = st.lock().unwrap();
                (PathBuf::from(&s.server_dir), s.port)
            };
            match chml::read_launcher_tunnels(port) {
                Ok((ts, ini_opt)) => {
                    if let Some(ini) = ini_opt {
                        let _ = fs::write(dir.join("frpc.ini"), ini.as_bytes());
                    }
                    sync_toml_into_state(st);
                    let cnt = ts.len();
                    apply_chml_tunnels(
                        st,
                        None,
                        ts,
                        format!("已导入启动器配置 · {cnt} 条隧道"),
                        "ok",
                    );
                    append_log(st, format!("已从 ChmlFrpLauncher 导入 {cnt} 条隧道并生成 frpc.ini"));
                    st.lock().unwrap().msg = format!("已从 ChmlFrpLauncher 导入 {cnt} 条隧道");
                }
                Err(e) => st.lock().unwrap().msg = e,
            }
        }
        "chmlPasteIni" => {
            let (dir, port) = {
                let s = st.lock().unwrap();
                (PathBuf::from(&s.server_dir), s.port)
            };
            match chml::apply_pasted_ini(&dir, value, port) {
                Ok(res) => {
                    {
                        let mut s = st.lock().unwrap();
                        s.public_addr = res.addr.clone();
                        refresh_invite_fields(&mut s);
                        s.msg = if res.port_mismatch {
                            format!("已解析地址 {}（注意：本地端口 {} 与服务器 {} 不一致）", res.addr, res.local_port, port)
                        } else if res.wrote_ini {
                            format!("已写入 frpc.ini 并更新公网地址 → {}", res.addr)
                        } else {
                            format!("已更新公网地址 → {}", res.addr)
                        };
                    }
                    sync_toml_into_state(st);
                    save_ui_cfg(st);
                    append_log(st, format!("解析穿透配置成功 → 公网 {}", res.addr));
                }
                Err(e) => st.lock().unwrap().msg = e,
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
                    s.room_password = pw.to_string();
                    s.locked = !pw.is_empty();
                    refresh_invite_fields(&mut s);
                    s.msg = if pw.is_empty() { "已取消房间密码（公开可进）".into() } else { "已实时设置房间密码".into() };
                }
                Err(e) => {
                    let mut s = st.lock().unwrap();
                    s.room_password = pw.to_string();
                    refresh_invite_fields(&mut s);
                    s.msg = format!("已写入配置（{e}）");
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
            let (dir_s, is_running) = {
                let mut s = st.lock().unwrap();
                if let Some(t) = v.get("time").and_then(Value::as_str).filter(|t| !t.trim().is_empty()) {
                    let t = t.trim().to_string();
                    s.world_time = t.clone();
                    req["time"] = json!(t);
                }
                if let Some(ms) = v.get("minute_ms").and_then(Value::as_u64) {
                    s.world_minute_ms = ms as u32;
                    req["minute_ms"] = json!(ms);
                }
                if let Some(a) = v.get("ambient").and_then(Value::as_bool) {
                    s.ambient_on = a;
                    req["ambient"] = json!(a);
                }
                if let Some(m) = v.get("weather_mode").and_then(Value::as_str).filter(|m| !m.trim().is_empty()) {
                    let m = m.trim().to_string();
                    s.weather_mode = m.clone();
                    req["weather_mode"] = json!(m);
                }
                if let Some(w) = v.get("weather").and_then(Value::as_str) {
                    let trimmed = w.trim();
                    let w = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("random") {
                        trimmed.to_string()
                    } else {
                        normalize_weather_name(trimmed)
                    };
                    if s.weather_mode == "fixed" {
                        s.weather_name = if w.is_empty() { "clear".into() } else { w.clone() };
                    }
                    req["weather"] = json!(w);
                }
                if let Some(mins) = v.get("weather_interval_mins").and_then(Value::as_u64) {
                    let clamped = mins.clamp(1, 120);
                    s.weather_interval_mins = clamped;
                    req["weather_interval_mins"] = json!(clamped);
                }
                if let Some(secs) = v.get("weather_transition_secs").and_then(Value::as_u64) {
                    let clamped = secs.clamp(5, 300);
                    s.weather_transition_secs = clamped;
                    req["weather_transition_secs"] = json!(clamped);
                }
                if let Some(arr) = v.get("weather_pool").and_then(Value::as_array) {
                    let pool = normalize_weather_pool(
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(|x| x.trim().to_string())
                            .filter(|x| !x.is_empty()),
                    );
                    if !pool.is_empty() {
                        s.weather_pool = pool.clone();
                        req["weather_pool"] = json!(pool);
                    }
                }
                let want_instant = s.weather_mode == "native"
                    || v.get("instant").and_then(Value::as_bool) == Some(true);
                req["instant"] = json!(want_instant);
                persist_world_to_toml(Path::new(&s.server_dir), &s);
                (s.server_dir.clone(), s.running)
            };
            save_ui_cfg(st);
            let _ = dir_s;
            if is_running {
                match run_ctl(st, req) {
                    Ok(res) => {
                        let mut s = st.lock().unwrap();
                        if let Some(name) = res.get("weather_name").and_then(Value::as_str) {
                            s.weather_name = name.to_string();
                        }
                        s.msg = "世界与天气设置已广播全房并持久化".into();
                    }
                    Err(e) => st.lock().unwrap().msg = e,
                }
            } else {
                st.lock().unwrap().msg = "已保存世界与天气设置到 server.toml（启动专服即生效）".into();
            }
        }
        "rollWeather" => {
            match run_ctl(st, json!({"cmd": "world", "weather_mode": "random", "weather_roll": true, "instant": false})) {
                Ok(res) => {
                    let name = res.get("weather_name").and_then(Value::as_str).unwrap_or("");
                    let mut s = st.lock().unwrap();
                    s.weather_mode = "random".into();
                    s.weather_name = name.to_string();
                    s.msg = format!("已开始平滑随机切换全房天气：{name}");
                }
                Err(e) => st.lock().unwrap().msg = e,
            }
        }
        "preset_dynamic_world" => {
            let is_running = {
                let mut s = st.lock().unwrap();
                s.weather_mode = "random".into();
                s.weather_interval_mins = 8;
                s.weather_transition_secs = 60;
                s.world_minute_ms = 2000;
                if s.weather_pool.is_empty() {
                    s.weather_pool = default_weather_pool();
                }
                persist_world_to_toml(Path::new(&s.server_dir), &s);
                s.running
            };
            save_ui_cfg(st);
            if is_running {
                let req = json!({
                    "cmd": "world",
                    "minute_ms": 2000,
                    "weather_mode": "random",
                    "weather": "random",
                    "weather_interval_mins": 8,
                    "weather_transition_secs": 60,
                    "weather_roll": true,
                    "instant": false,
                });
                match run_ctl(st, req) {
                    Ok(res) => {
                        let name = res.get("weather_name").and_then(Value::as_str).unwrap_or("");
                        let mut s = st.lock().unwrap();
                        s.weather_name = name.to_string();
                        s.msg = format!("已开启动态昼夜 (2000ms/分) + 自然变天（当前：{name}）");
                    }
                    Err(e) => st.lock().unwrap().msg = e,
                }
            } else {
                st.lock().unwrap().msg = "已预设动态昼夜 + 每 8 分钟自然变天（启动专服立即生效）".into();
            }
        }
        "sync_real_time" => {
            let now_t = local_hhmm();
            let is_running = {
                let mut s = st.lock().unwrap();
                s.world_time = now_t.clone();
                s.world_second = 0;
                s.world_minute_ms = 60_000;
                s.weather_mode = "random".into();
                persist_world_to_toml(Path::new(&s.server_dir), &s);
                s.running
            };
            save_ui_cfg(st);
            if is_running {
                let req = json!({
                    "cmd": "world",
                    "time": now_t,
                    "minute_ms": 60_000,
                    "weather_mode": "random",
                    "sync_real_time": true,
                });
                match run_ctl(st, req) {
                    Ok(_) => st.lock().unwrap().msg = format!("已同步现实本地时间 {now_t}（1:1 实时流动 + 动态天气）"),
                    Err(e) => st.lock().unwrap().msg = e,
                }
            } else {
                st.lock().unwrap().msg = format!("已写入现实时间 {now_t} 与 1:1 流速（启动专服立即生效）");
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
            Ok(res) => {
                let mut s = st.lock().unwrap();
                if let Some(cnt) = res.get("snapshots_count").and_then(Value::as_u64) {
                    s.snapshots_count = cnt as usize;
                }
                s.msg = "已保存当前世界与玩家状态到 world-state.json（含滚动快照）".into();
            }
            Err(e) => st.lock().unwrap().msg = e,
        },
        "setAutomation" => {
            let v: Value = serde_json::from_str(value).unwrap_or(Value::Null);
            let (is_running, req) = {
                let mut s = st.lock().unwrap();
                if let Some(w) = v.get("welcome_msg").and_then(Value::as_str) {
                    s.welcome_msg = w.trim().to_string();
                }
                if let Some(a) = v.get("announce_msg").and_then(Value::as_str) {
                    s.announce_msg = a.trim().to_string();
                }
                if let Some(m) = v.get("announce_interval_mins").and_then(Value::as_u64) {
                    s.announce_interval_mins = m.min(240);
                }
                if let Some(m) = v.get("auto_save_mins").and_then(Value::as_u64) {
                    s.auto_save_mins = m.min(240);
                }
                persist_automation_to_toml(Path::new(&s.server_dir), &s);
                let req = json!({
                    "cmd": "automation",
                    "welcome_msg": s.welcome_msg,
                    "announce_msg": s.announce_msg,
                    "announce_interval_mins": s.announce_interval_mins,
                    "auto_save_mins": s.auto_save_mins,
                });
                (s.running, req)
            };
            save_ui_cfg(st);
            if is_running {
                match run_ctl(st, req) {
                    Ok(_) => st.lock().unwrap().msg = "自动化规则（欢迎语/定时公告/自动快照）已热生效并持久化".into(),
                    Err(e) => st.lock().unwrap().msg = e,
                }
            } else {
                st.lock().unwrap().msg = "自动化规则已写入 server.toml（开服即生效）".into();
            }
        }
        "gatherPlayer" => match run_ctl(st, json!({"cmd": "gather", "who": value})) {
            Ok(res) => {
                let target = res.get("target").and_then(Value::as_str).unwrap_or(value);
                let moved = res.get("moved").and_then(Value::as_u64).unwrap_or(0);
                st.lock().unwrap().msg = format!("已发起全员安全传送集结至 {target}（共通知 {moved} 人）");
            }
            Err(e) => st.lock().unwrap().msg = e,
        },
        "clearLogs" => {
            let mut s = st.lock().unwrap();
            s.log.clear();
            s.msg = "已清空日志视图（磁盘日志文件保留）".into();
        }
        "openLogFile" => {
            let log_p = config_path().with_file_name("server-console.log");
            if log_p.is_file() {
                let _ = Command::new("explorer.exe")
                    .arg(format!("/select,{}", log_p.display()))
                    .spawn();
            } else if let Some(dir) = log_p.parent() {
                let _ = fs::create_dir_all(dir);
                let _ = Command::new("explorer.exe").arg(dir).spawn();
            }
        }
        "firewall" => {
            let st2 = Arc::clone(st);
            let port = st.lock().unwrap().port;
            std::thread::spawn(move || {
                let msg = match firewall::allow_udp_ports("SixM Pro Server UDP", &[port, 30126]) {
                    Ok(ok_udp) => match firewall::allow_tcp_ports("SixM Pro Server Save TCP", &[SEED_HTTP_PORT]) {
                        Ok(_) => format!("{ok_udp} + TCP {SEED_HTTP_PORT}（基准/云存档通道）"),
                        Err(e) => format!("{ok_udp}（TCP {SEED_HTTP_PORT} 提示：{e}）"),
                    },
                    Err(e) => e,
                };
                append_log(&st2, msg.clone());
                st2.lock().unwrap().msg = msg;
            });
        }
        "importSeedFolder" => {
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                let dir_s = st2.lock().unwrap().server_dir.clone();
                if dir_s.is_empty() {
                    st2.lock().unwrap().msg = "请先选择专服目录".into();
                    return;
                }
                if let Some(src) = rfd::FileDialog::new()
                    .set_title("选择已过完序章的存档目录（data / 7952987A / saves 均可）")
                    .pick_folder()
                {
                    let dst = Path::new(&dir_s).join(SEED_FILENAME);
                    let msg = match save_seed::pack_saves_dir_to_zip(&src, &dst) {
                        Ok(m) => format!(
                            "已生成房间开局基准存档（#{} · {} 个文件 · {}）",
                            m.tag,
                            m.files,
                            sixm_pro_core::human_size(m.zip_bytes)
                        ),
                        Err(e) => e,
                    };
                    {
                        let mut s = st2.lock().unwrap();
                        refresh_seed_fields_in_state(&mut s, Path::new(&dir_s));
                        refresh_invite_fields(&mut s);
                        s.msg = msg.clone();
                    }
                    append_log(&st2, msg);
                }
            });
        }
        "importSeedZip" => {
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                let dir_s = st2.lock().unwrap().server_dir.clone();
                if dir_s.is_empty() {
                    st2.lock().unwrap().msg = "请先选择专服目录".into();
                    return;
                }
                if let Some(src_zip) = rfd::FileDialog::new()
                    .set_title("选择导出的开局存档压缩包 (.zip)")
                    .add_filter("ZIP 压缩包", &["zip"])
                    .pick_file()
                {
                    let dst = Path::new(&dir_s).join(SEED_FILENAME);
                    let msg = match save_seed::import_seed_zip(&src_zip, &dst) {
                        Ok(m) => format!(
                            "已导入房间基准存档包（#{} · {} 个文件 · {}）",
                            m.tag,
                            m.files,
                            sixm_pro_core::human_size(m.zip_bytes)
                        ),
                        Err(e) => e,
                    };
                    {
                        let mut s = st2.lock().unwrap();
                        refresh_seed_fields_in_state(&mut s, Path::new(&dir_s));
                        refresh_invite_fields(&mut s);
                        s.msg = msg.clone();
                    }
                    append_log(&st2, msg);
                }
            });
        }
        "resetSeedDefault" => {
            let dir_s = st.lock().unwrap().server_dir.clone();
            if dir_s.is_empty() {
                st.lock().unwrap().msg = "请先选择专服目录".into();
                return;
            }
            let msg = match EMBEDDED_STARTER_SAVE {
                Some(bytes) => {
                    let dst = Path::new(&dir_s).join(SEED_FILENAME);
                    match save_seed::write_zip_bytes_if_valid(&dst, bytes) {
                        Ok(m) => format!("已恢复内置免序章基准存档（#{} · {} 个文件）", m.tag, m.files),
                        Err(e) => e,
                    }
                }
                None => "当前专服未内置默认存档，请使用「导入存档目录」".into(),
            };
            {
                let mut s = st.lock().unwrap();
                refresh_seed_fields_in_state(&mut s, Path::new(&dir_s));
                refresh_invite_fields(&mut s);
                s.msg = msg.clone();
            }
            append_log(st, msg);
        }
        "clearSeed" => {
            let dir_s = st.lock().unwrap().server_dir.clone();
            if !dir_s.is_empty() {
                let _ = fs::remove_file(Path::new(&dir_s).join(SEED_FILENAME));
                let mut s = st.lock().unwrap();
                refresh_seed_fields_in_state(&mut s, Path::new(&dir_s));
                refresh_invite_fields(&mut s);
                s.msg = "已清空房间基准存档（仅保留玩家各自云档）".into();
                append_log(st, s.msg.clone());
            }
        }
        "setSeedUrl" => {
            let clean = value.trim().to_string();
            {
                let mut s = st.lock().unwrap();
                s.seed_public_url = clean.clone();
                refresh_invite_fields(&mut s);
                s.msg = if clean.is_empty() {
                    "已清空外网存档直连 URL（仅走 LAN / EasyTier P2P 同步）".into()
                } else {
                    format!("已更新外网存档下载入口：{clean}")
                };
            }
            save_ui_cfg(st);
        }
        "deletePlayerSave" => {
            let dir_s = st.lock().unwrap().server_dir.clone();
            if !dir_s.is_empty() {
                let msg = match save_seed::delete_player_save(Path::new(&dir_s), value.trim()) {
                    Ok(()) => format!("已清除玩家 {value} 的云存档（该玩家下次进房将重新领取开局基准档）"),
                    Err(e) => e,
                };
                {
                    let mut s = st.lock().unwrap();
                    refresh_seed_fields_in_state(&mut s, Path::new(&dir_s));
                    s.msg = msg.clone();
                }
                append_log(st, msg);
            }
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
        "selfUpdate" => start_self_update(st, handles),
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
    updater::cleanup_old_self_update();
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
    initial.auto_et = cfg.auto_et;
    initial.chml.selected_tunnel = cfg.selected_tunnel;
    initial.chml.selected_node = cfg.chml_node;
    initial.world_minute_ms = cfg.world_minute_ms;
    initial.weather_mode = cfg.weather_mode;
    initial.weather_name = cfg.world_weather;
    initial.weather_interval_mins = cfg.weather_interval_mins;
    initial.weather_transition_secs = cfg.weather_transition_secs;
    initial.weather_pool = cfg.weather_pool;
    initial.welcome_msg = cfg.welcome_msg;
    initial.announce_msg = cfg.announce_msg;
    initial.announce_interval_mins = cfg.announce_interval_mins;
    initial.auto_save_mins = cfg.auto_save_mins;
    initial.seed_public_url = cfg.seed_public_url;

    let brand = sysinfo::read_cpu_brand();
    let (hw, _) = sysinfo::collect_snapshot(&brand, sysinfo::sample_cpu_times());
    initial.hw = Some(hw);

    ensure_default_seed(&dir);
    let seed_srv = match SeedHttpServer::start(&format!("0.0.0.0:{SEED_HTTP_PORT}"), dir.clone()) {
        Ok(srv) => {
            initial.seed_http_ok = true;
            Some(Arc::new(srv))
        }
        Err(e) => {
            initial.seed_http_ok = false;
            initial.log.push(format!("[基准存档] {e}"));
            None
        }
    };

    let et_dir = if !dir.as_os_str().is_empty() {
        dir.join("easytier")
    } else {
        config_path().with_file_name("easytier")
    };
    let et_mgr = Arc::new(EasyTierManager::new(et_dir, true));
    et_mgr.try_seed_from_sibling_dirs(&server_et_hints());
    initial.et = et_mgr.status();

    let st = Arc::new(Mutex::new(initial));
    let handles = Arc::new(Mutex::new(RuntimeHandles {
        server_child: None,
        frpc_child: None,
        last_restart: None,
        last_frpc_restart: None,
    }));

    sync_toml_into_state(&st);
    {
        let st_chml = Arc::clone(&st);
        std::thread::spawn(move || {
            let (dir, port) = {
                let s = st_chml.lock().unwrap();
                (PathBuf::from(&s.server_dir), s.port)
            };
            let auth = chml::load_auth(&dir);
            if !auth.jwt.is_empty() || !auth.refresh.is_empty() || !auth.token.is_empty() {
                match chml::read_or_renew_login(&dir, port, false) {
                    Ok((a, ts)) => {
                        let cnt = ts.len();
                        let label = if !a.user.is_empty() {
                            format!("已恢复登录 ({}) · UDP 隧道 {cnt} 条", a.user)
                        } else {
                            format!("已绑定 Token · UDP 隧道 {cnt} 条")
                        };
                        apply_chml_tunnels(&st_chml, Some(&a), ts, label, "ok");
                    }
                    Err(e) => {
                        let mut s = st_chml.lock().unwrap();
                        s.chml.status_text = format!("登录票需续期或重读：{e}");
                        s.chml.status_kind = "warn".into();
                    }
                }
            }
        });
    }
    spawn_background_loops(Arc::clone(&st), Arc::clone(&handles), Arc::clone(&et_mgr));
    check_updates(&st, false);

    let st_cmd = Arc::clone(&st);
    let h_cmd = Arc::clone(&handles);
    let et_cmd = Arc::clone(&et_mgr);
    let ss_cmd = seed_srv.clone();
    let st_pull = Arc::clone(&st);
    let st_close = Arc::clone(&st);
    let h_close = Arc::clone(&handles);
    let et_close = Arc::clone(&et_mgr);
    let ss_close = seed_srv.clone();

    window::run_frameless_app(
        window::WindowSpec {
            title: "SixM Pro 服务器控制台 · i7-9750H 专服中转版",
            html: include_str!("../assets/ui.html"),
            width: 1120.0,
            height: 780.0,
            min_width: 940.0,
            min_height: 660.0,
        },
        move |cmd, val| handle_cmd(cmd, val, &st_cmd, &h_cmd, &et_cmd, &ss_cmd),
        move || st_pull.lock().unwrap().to_json().to_string(),
        move || {
            let _ = &st_close;
            let _ = &ss_close;
            et_close.stop();
            let mut h = h_close.lock().unwrap();
            stop_child(&mut h.server_child, true);
            stop_child(&mut h.frpc_child, false);
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weather_names_normalize_to_gta6_canonical() {
        assert_eq!(normalize_weather_name("extrasunny"), "sunny");
        assert_eq!(normalize_weather_name("foggy"), "fog");
        assert_eq!(normalize_weather_name("smog"), "fog");
        assert_eq!(normalize_weather_name("clearing"), "drizzle");
        assert_eq!(normalize_weather_name("thunderstorm"), "thunder");
        assert_eq!(normalize_weather_name("hurricane"), "hurricane");
        let pool = normalize_weather_pool(vec![
            "extrasunny".into(),
            "sunny".into(),
            "foggy".into(),
            "smog".into(),
            "clearing".into(),
        ]);
        assert_eq!(pool, vec!["sunny", "fog", "drizzle"]);
    }
}
