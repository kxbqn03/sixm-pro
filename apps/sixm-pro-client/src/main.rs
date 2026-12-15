#![windows_subsystem = "windows"]
#![recursion_limit = "256"]

//! SixM Pro 客户端（独立联机启动与注入终端）
//!
//! - 不依赖任何单机启动器：自动识别 LarpCity / VODKA 并注入 `mods\sixm\sixm.dll`
//! - 单机与联机存档彻底隔离（`data-online\`），共享 6.4GB `cache\` 管线免重编
//! - 自动切换自由模式，支持双通道进房、LAN/VPN 自动发现、防火墙放行与 `kxbqn03/sixm-pro` 自动更新

mod isolate;
mod runner;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sixm_pro_core::easytier::{EasyTierManager, EtStatus, CLIENT_FORWARD_PORT};
use sixm_pro_core::lan_beacon::{self, DiscoveredLanRoom};
use sixm_pro_core::save_seed::{self, CLIENT_SEED_FORWARD_PORT, SEED_HTTP_PORT};
use sixm_pro_core::smart_proxy::{ProxyRouteConfig, ProxyStatus, SmartProxy, DEFAULT_PROXY_LISTEN};
use sixm_pro_core::{firewall, room, sysinfo, updater, window};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
struct FavoriteRoom {
    name: String,
    addr: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ping_ms: Option<u64>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct ClientConfig {
    root: String,
    host: String,
    custom_launcher: String,
    game: String,
    isolate_save: bool,
    player_name: String,
    player_id: String,
    sync_cloud_save: bool,
    custom_cache_dir: String,
    history: Vec<String>,
    favorites: Vec<FavoriteRoom>,
}

#[derive(Clone)]
struct ClientState {
    root: String,
    host: String,
    custom_launcher: String,
    launcher_source: String,
    game: String,
    room: String,
    locals: Vec<String>,
    lan_rooms: Vec<DiscoveredLanRoom>,
    history: Vec<String>,
    favorites: Vec<FavoriteRoom>,
    room_pings: HashMap<String, u64>,
    pinging: bool,
    core: bool,
    ver: String,
    builtin: String,
    running: bool,
    busy: bool,
    msg: String,
    log: Vec<String>,
    own_pid: Option<u32>,
    isolate_save: bool,
    cache_dir: String,
    online_save_dir: String,
    sp_save_dir: String,
    data_dir: String,
    cache_info: String,
    online_save_info: String,
    sp_save_info: String,
    scanning: bool,
    key_menu: String,
    key_console: String,
    remote_tag: String,
    remote_notes: String,
    remote_client_url: String,
    remote_self_url: String,
    cpu_brand: String,
    ram_total_mb: u64,
    et_status: EtStatus,
    et_installing: bool,
    proxy_status: ProxyStatus,
    sibling_hosts: Vec<runner::SiblingHost>,
    player_name: String,
    player_id: String,
    sync_cloud_save: bool,
    custom_cache_dir: String,
    online_seed_status: String,
    cloud_sync_busy: bool,
    closing_save_busy: bool,
}

struct ClientRuntime {
    et: Arc<EasyTierManager>,
    proxy: Mutex<Option<SmartProxy>>,
    last_seed_bases: Mutex<Vec<String>>,
}

impl ClientRuntime {
    fn new(et_dir: PathBuf) -> Self {
        let et = Arc::new(EasyTierManager::new(et_dir, false));
        Self {
            et,
            proxy: Mutex::new(None),
            last_seed_bases: Mutex::new(Vec::new()),
        }
    }

    fn set_seed_bases(&self, bases: Vec<String>) {
        if let Ok(mut g) = self.last_seed_bases.lock() {
            *g = bases;
        }
    }

    fn seed_bases(&self) -> Vec<String> {
        self.last_seed_bases.lock().map(|g| g.clone()).unwrap_or_default()
    }

    fn stop_proxy(&self) {
        if let Ok(mut g) = self.proxy.lock() {
            if let Some(mut p) = g.take() {
                p.stop();
            }
        }
    }

    fn stop_all(&self) {
        self.stop_proxy();
        self.et.stop();
    }
}

impl Default for ClientState {
    fn default() -> Self {
        Self {
            root: String::new(),
            host: String::new(),
            custom_launcher: String::new(),
            launcher_source: "跟随玩家游戏层配置".into(),
            game: String::new(),
            room: String::new(),
            locals: Vec::new(),
            lan_rooms: Vec::new(),
            history: Vec::new(),
            favorites: Vec::new(),
            room_pings: HashMap::new(),
            pinging: false,
            core: false,
            ver: String::new(),
            builtin: format!("v{APP_VERSION}"),
            running: false,
            busy: false,
            msg: String::new(),
            log: Vec::new(),
            own_pid: None,
            isolate_save: true,
            cache_dir: String::new(),
            online_save_dir: String::new(),
            sp_save_dir: String::new(),
            data_dir: String::new(),
            cache_info: "未扫描".into(),
            online_save_info: "未扫描".into(),
            sp_save_info: "未扫描".into(),
            scanning: false,
            key_menu: "HOME".into(),
            key_console: "F8".into(),
            remote_tag: String::new(),
            remote_notes: String::new(),
            remote_client_url: String::new(),
            remote_self_url: String::new(),
            cpu_brand: String::new(),
            ram_total_mb: 0,
            et_status: EtStatus::default(),
            et_installing: false,
            proxy_status: ProxyStatus::default(),
            sibling_hosts: Vec::new(),
            player_name: String::new(),
            player_id: String::new(),
            sync_cloud_save: true,
            custom_cache_dir: String::new(),
            online_seed_status: "联机存档检测中".into(),
            cloud_sync_busy: false,
            closing_save_busy: false,
        }
    }
}

impl ClientState {
    fn to_json(&self) -> Value {
        let self_upd = !self.remote_self_url.is_empty()
            && updater::is_newer_tag(&self.remote_tag, APP_VERSION);
        json!({
            "version": APP_VERSION,
            "root": self.root,
            "host": self.host,
            "customLauncher": self.custom_launcher,
            "launcherSource": self.launcher_source,
            "game": self.game,
            "room": self.room,
            "locals": self.locals,
            "lanRooms": self.lan_rooms,
            "history": self.history,
            "favorites": self.favorites,
            "roomPings": self.room_pings,
            "pinging": self.pinging,
            "core": self.core,
            "ver": self.ver,
            "builtin": self.builtin,
            "running": self.running,
            "busy": self.busy,
            "msg": self.msg,
            "log": self.log,
            "ownPid": self.own_pid,
            "isolateSave": self.isolate_save,
            "cacheDir": self.cache_dir,
            "onlineSaveDir": self.online_save_dir,
            "spSaveDir": self.sp_save_dir,
            "dataDir": self.data_dir,
            "cacheInfo": self.cache_info,
            "onlineSaveInfo": self.online_save_info,
            "spSaveInfo": self.sp_save_info,
            "scanning": self.scanning,
            "keyMenu": self.key_menu,
            "keyConsole": self.key_console,
            "remoteTag": self.remote_tag,
            "remoteNotes": self.remote_notes,
            "hasRemoteUpdate": !self.remote_client_url.is_empty(),
            "selfUpdateAvailable": self_upd,
            "cpuBrand": self.cpu_brand,
            "ramTotalMb": self.ram_total_mb,
            "etStatus": self.et_status,
            "etInstalling": self.et_installing,
            "proxyStatus": self.proxy_status,
            "siblingHosts": self.sibling_hosts,
            "playerName": self.player_name,
            "playerId": self.player_id,
            "syncCloudSave": self.sync_cloud_save,
            "customCacheDir": self.custom_cache_dir,
            "onlineSeedStatus": self.online_seed_status,
            "cloudSyncBusy": self.cloud_sync_busy,
            "closingSaveBusy": self.closing_save_busy,
        })
    }
}

fn config_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("sixm-pro-client").join("config.json")
}

fn load_config() -> ClientConfig {
    let Ok(text) = fs::read_to_string(config_path()) else {
        return ClientConfig {
            isolate_save: true,
            sync_cloud_save: true,
            ..ClientConfig::default()
        };
    };
    let mut cfg: ClientConfig = serde_json::from_str(&text).unwrap_or(ClientConfig {
        isolate_save: true,
        sync_cloud_save: true,
        ..ClientConfig::default()
    });
    // 若配置文件是早期的空默认值，默认开启隔离防止误串单机存档。
    if !text.contains("isolate_save") {
        cfg.isolate_save = true;
    }
    if !text.contains("sync_cloud_save") {
        cfg.sync_cloud_save = true;
    }
    cfg
}

fn save_config(st: &Arc<Mutex<ClientState>>) {
    let cfg = {
        let s = st.lock().unwrap();
        ClientConfig {
            root: s.root.clone(),
            host: s.host.clone(),
            custom_launcher: s.custom_launcher.clone(),
            game: s.game.clone(),
            isolate_save: s.isolate_save,
            player_name: s.player_name.clone(),
            player_id: s.player_id.clone(),
            sync_cloud_save: s.sync_cloud_save,
            custom_cache_dir: s.custom_cache_dir.clone(),
            history: s.history.clone(),
            favorites: s.favorites.clone(),
        }
    };
    let p = config_path();
    if let Some(dir) = p.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(&cfg) {
        let _ = fs::write(p, text);
    }
}

fn add_favorite_to(list: &mut Vec<FavoriteRoom>, name: &str, raw_addr: &str) -> Result<String, String> {
    let (addr, _) = room::parse_room_target(raw_addr)?;
    let label = name.trim();
    let final_name = if label.is_empty() {
        addr.clone()
    } else {
        label.chars().take(36).collect()
    };
    let old_ping = list
        .iter()
        .find(|f| f.addr.eq_ignore_ascii_case(&addr))
        .and_then(|f| f.ping_ms);
    list.retain(|f| !f.addr.eq_ignore_ascii_case(&addr));
    list.insert(
        0,
        FavoriteRoom {
            name: final_name,
            addr: addr.clone(),
            ping_ms: old_ping,
        },
    );
    list.truncate(24);
    Ok(addr)
}

fn remove_favorite_from(list: &mut Vec<FavoriteRoom>, addr: &str) {
    let target = addr.trim();
    list.retain(|f| !f.addr.eq_ignore_ascii_case(target));
}

fn extract_ping_host(raw: &str) -> Option<String> {
    let (addr, _) = room::parse_room_target(raw).ok()?;
    let host = if addr.starts_with('[') {
        addr.trim_start_matches('[').split(']').next()?.to_owned()
    } else if let Some((h, _)) = addr.rsplit_once(':') {
        h.to_owned()
    } else {
        addr
    };
    let h = host.trim().to_string();
    (!h.is_empty()).then_some(h)
}

fn parse_ping_output_ms(out: &str) -> Option<u64> {
    for line in out.lines() {
        let low = line.to_ascii_lowercase();
        if low.contains("ttl=") {
            if let Some(pos) = low.find("<1ms") {
                let _ = pos;
                return Some(1);
            }
            for pat in ["time=", "time<", "时间=", "时间<"] {
                if let Some(idx) = low.find(pat) {
                    let rest = &line[idx + pat.len()..];
                    let digits: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if let Ok(ms) = digits.parse::<u64>() {
                        return Some(ms.max(1));
                    }
                }
            }
        }
    }
    None
}

fn measure_host_ms(host: &str) -> Option<u64> {
    if host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost") {
        return Some(1);
    }
    let out = Command::new("ping")
        .args(["-n", "1", "-w", "800", host])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push('\n');
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    parse_ping_output_ms(&text)
}

fn append_log(st: &Arc<Mutex<ClientState>>, line: impl Into<String>) {
    let text = line.into();
    let p = config_path().with_file_name("client.log");
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&p) {
        use std::io::Write;
        let _ = writeln!(f, "[{}] {text}", sixm_pro_core::epoch_millis_stamp());
    }
    if let Ok(mut s) = st.lock() {
        s.log.push(text);
        if s.log.len() > 240 {
            let excess = s.log.len() - 240;
            s.log.drain(0..excess);
        }
    }
}

fn core_dll(root: &Path) -> PathBuf {
    root.join("mods").join("sixm").join("sixm.dll")
}

fn host_dll(root: &Path) -> PathBuf {
    root.join("mods").join("sixm_host.dll")
}

fn version_file(root: &Path) -> PathBuf {
    root.join("mods").join("sixm-version.txt")
}

fn freemode_dll(root: &Path) -> PathBuf {
    root.join("mods").join("sixm").join("larp_freemode.dll")
}

fn write_client_files(root: &Path, dll: &[u8], tag: &str) -> Result<(), String> {
    fs::create_dir_all(root.join("mods").join("sixm"))
        .map_err(|e| format!("创建 mods\\sixm 目录失败：{e}"))?;
    if let Some(bytes) = EMBEDDED_HOST {
        fs::write(host_dll(root), bytes)
            .map_err(|e| format!("写入 sixm_host.dll 失败（请先退出游戏再试）：{e}"))?;
    }
    if let Some(bytes) = EMBEDDED_FREEMODE {
        if !freemode_dll(root).is_file() {
            let _ = fs::write(freemode_dll(root), bytes);
        }
    }
    fs::write(core_dll(root), dll).map_err(|e| format!("写入 sixm.dll 失败：{e}"))?;
    fs::write(version_file(root), format!("{tag}\r\n"))
        .map_err(|e| format!("写入版本文件失败：{e}"))?;
    Ok(())
}

fn install_embedded(root: &Path) -> Result<String, String> {
    let Some(dll) = EMBEDDED_CORE else {
        return Err("当前精简发行版未内嵌 DLL，请联网点击同步组件".into());
    };
    let tag = format!("v{APP_VERSION}");
    write_client_files(root, dll, &tag)?;
    Ok(format!("已注入内置二开联机核心 {tag}（{} + 自由模式插件）", sixm_pro_core::human_size(dll.len() as u64)))
}

fn compute_online_seed_status(root: &Path, isolate_save: bool) -> String {
    if !isolate_save {
        return "已关闭隔离 · 共用 data\\ 存档".into();
    }
    let tid = isolate::detect_title_id(root);
    let saves = isolate::online_save_dir(root);
    if !save_seed::saves_dir_has_files(&saves) {
        return "联机档为空（启动时自动领取开局基准档）".into();
    }
    let seed_tag_p = isolate::online_data_root(root).join(&tid).join("seed-tag.txt");
    let tag = fs::read_to_string(&seed_tag_p)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    match tag {
        Some(t) => format!("已就绪（#{} · 退出自动云备个人档）", &t[..t.len().min(8)]),
        None => "已有个人联机档（启动与换装安全保留）".into(),
    }
}

fn refresh(st: &Arc<Mutex<ClientState>>, lan_cache: &Arc<Mutex<Vec<DiscoveredLanRoom>>>) {
    let (root_s, saved_game, isolate_save, custom_cache) = {
        let s = st.lock().unwrap();
        (s.root.clone(), s.game.clone(), s.isolate_save, s.custom_cache_dir.clone())
    };
    let lan_rooms = lan_cache.lock().map(|v| v.clone()).unwrap_or_default();
    if root_s.is_empty() {
        if let Ok(mut s) = st.lock() {
            s.lan_rooms = lan_rooms;
        }
        return;
    }
    let root = PathBuf::from(&root_s);
    let host = runner::detect_host(&root);
    let core = core_dll(&root).is_file();
    let tag = runner::read_trim(&version_file(&root));
    let ver = if tag.is_empty() {
        if core { "已安装（未知版本）".into() } else { "未安装".into() }
    } else {
        tag
    };
    let game = runner::find_game(&root, &saved_game)
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let running = host.map(runner::is_host_running).unwrap_or(false);
    let cfg = runner::ui_config(&root);
    let cache_dir = runner::cache_dir_with_override(&root, &cfg, &custom_cache)
        .display()
        .to_string();
    let online_save_dir = isolate::online_save_dir(&root).display().to_string();
    let sp_save_dir = isolate::singleplayer_save_dir(&root).display().to_string();
    let data_dir = if isolate_save {
        isolate::online_data_root(&root)
    } else {
        root.join("data")
    }
    .display()
    .to_string();
    let online_seed_status = compute_online_seed_status(&root, isolate_save);

    let siblings = runner::scan_sibling_hosts(&root);
    let launcher_source = {
        let custom = st.lock().unwrap().custom_launcher.clone();
        let custom_p = PathBuf::from(&custom);
        if !custom.trim().is_empty() && custom_p.is_file() {
            let fname = custom_p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("自定义启动器");
            format!("外部启动器 · {fname}")
        } else if !cfg.source_label.is_empty() {
            format!("跟随配置 · {}", cfg.source_label)
        } else {
            "跟随玩家游戏层配置".into()
        }
    };

    if let Ok(mut s) = st.lock() {
        s.host = host.map(runner::Host::label).unwrap_or("").to_string();
        s.core = core;
        s.ver = ver;
        s.game = game;
        s.running = running;
        s.launcher_source = launcher_source;
        s.sibling_hosts = siblings;
        s.lan_rooms = lan_rooms;
        s.online_seed_status = online_seed_status;
        if s.cache_dir != cache_dir
            || s.online_save_dir != online_save_dir
            || s.sp_save_dir != sp_save_dir
            || s.data_dir != data_dir
        {
            s.cache_dir = cache_dir;
            s.online_save_dir = online_save_dir;
            s.sp_save_dir = sp_save_dir;
            s.data_dir = data_dir;
            s.cache_info = "未扫描".into();
            s.online_save_info = "未扫描".into();
            s.sp_save_info = "未扫描".into();
        }
        if let Some(pid) = s.own_pid {
            if !runner::pid_alive(pid) {
                s.own_pid = None;
            }
        }
        let (menu, console) = isolate::read_keys();
        s.key_menu = menu;
        s.key_console = console;
    }
}

fn set_root(st: &Arc<Mutex<ClientState>>, lan_cache: &Arc<Mutex<Vec<DiscoveredLanRoom>>>, root: PathBuf) {
    let host = runner::detect_host(&root);
    let msg = match host {
        Some(h) => format!("已识别宿主：{}（{}）", h.label(), root.display()),
        None => format!("{} 里没有 bin\\larp.exe 或 vodka.exe", root.display()),
    };
    {
        let mut s = st.lock().unwrap();
        s.root = root.display().to_string();
        s.host = host.map(runner::Host::label).unwrap_or("").to_string();
        s.msg = msg;
    }
    append_log(st, format!("选择目录 {}", root.display()));
    refresh(st, lan_cache);
    save_config(st);
    ensure_embedded_client(st, lan_cache);
}

fn ensure_embedded_client(st: &Arc<Mutex<ClientState>>, lan_cache: &Arc<Mutex<Vec<DiscoveredLanRoom>>>) {
    let (root_s, ver_s) = {
        let s = st.lock().unwrap();
        (s.root.clone(), s.ver.clone())
    };
    if root_s.is_empty() {
        return;
    }
    let root = PathBuf::from(&root_s);
    if runner::detect_host(&root).is_none() || runner::any_host_running().is_some() {
        return;
    }
    let builtin_tag = format!("v{APP_VERSION}");
    let need_write = !core_dll(&root).is_file()
        || !host_dll(&root).is_file()
        || (EMBEDDED_FREEMODE.is_some() && !freemode_dll(&root).is_file())
        || updater::is_newer_tag(&builtin_tag, &ver_s);
    if need_write {
        if let Ok(m) = install_embedded(&root) {
            append_log(st, m);
            refresh(st, lan_cache);
        }
    }
}

fn check_updates(st: &Arc<Mutex<ClientState>>, lan_cache: &Arc<Mutex<Vec<DiscoveredLanRoom>>>, apply_client_dll: bool) {
    let (root_s, running, busy) = {
        let s = st.lock().unwrap();
        (s.root.clone(), runner::any_host_running(), s.busy)
    };
    if busy {
        return;
    }
    if apply_client_dll {
        if root_s.is_empty() || runner::detect_host(Path::new(&root_s)).is_none() {
            if let Ok(mut s) = st.lock() {
                s.msg = "请先选择包含 bin\\larp.exe 或 vodka.exe 的目录".into();
            }
            return;
        }
        if let Some(h) = running {
            if let Ok(mut s) = st.lock() {
                s.msg = format!("{} 正在运行，请先退出游戏再同步组件", h.process());
            }
            return;
        }
    }
    if let Ok(mut s) = st.lock() {
        s.busy = true;
        s.msg = "正在向 GitHub (kxbqn03/sixm-pro) 检查更新…".into();
    }
    let st2 = Arc::clone(st);
    let lan2 = Arc::clone(lan_cache);
    std::thread::spawn(move || {
        match updater::fetch_latest_release() {
            Ok(rel) => {
                let client_asset = rel
                    .assets
                    .iter()
                    .find(|a| {
                        let low = a.name.to_ascii_lowercase();
                        low.contains("sixm-cn-client") && low.ends_with(".zip")
                    })
                    .cloned();
                let self_asset = rel
                    .assets
                    .iter()
                    .find(|a| {
                        let low = a.name.to_ascii_lowercase();
                        low.contains("sixm-pro-client") && low.ends_with(".exe")
                    })
                    .cloned();
                let mut msg = format!("远端最新版本：{}", rel.tag);
                if apply_client_dll {
                    if let Some(asset) = &client_asset {
                        match updater::download_bytes_with_mirror(&asset.url)
                            .and_then(|zip| updater::extract_file_from_zip(&zip, "sixm.dll"))
                            .and_then(|dll| write_client_files(Path::new(&root_s), &dll, &rel.tag).map(|_| dll.len()))
                        {
                            Ok(len) => {
                                msg = format!("已在线同步组件 {}（sixm.dll {}）", rel.tag, sixm_pro_core::human_size(len as u64));
                                append_log(&st2, msg.clone());
                            }
                            Err(e) => {
                                msg = format!("远端下载失败（{e}），尝试恢复内置版本");
                                append_log(&st2, msg.clone());
                                if let Ok(local) = install_embedded(Path::new(&root_s)) {
                                    msg = local;
                                }
                            }
                        }
                    } else if let Ok(local) = install_embedded(Path::new(&root_s)) {
                        msg = local;
                    }
                }
                if let Ok(mut s) = st2.lock() {
                    s.remote_tag = rel.tag;
                    s.remote_notes = rel.notes;
                    s.remote_client_url = client_asset.map(|a| a.url).unwrap_or_default();
                    s.remote_self_url = self_asset.map(|a| a.url).unwrap_or_default();
                    s.msg = msg;
                    s.busy = false;
                }
            }
            Err(e) => {
                let mut msg = format!("检查更新失败：{e}");
                if apply_client_dll {
                    if let Ok(local) = install_embedded(Path::new(&root_s)) {
                        msg = format!("{local}（远端暂不可达，已恢复内置版本）");
                    }
                }
                append_log(&st2, msg.clone());
                if let Ok(mut s) = st2.lock() {
                    s.msg = msg;
                    s.busy = false;
                }
            }
        }
        refresh(&st2, &lan2);
    });
}

fn start_self_update(st: &Arc<Mutex<ClientState>>, lan_cache: &Arc<Mutex<Vec<DiscoveredLanRoom>>>) {
    let (root_s, busy, running) = {
        let s = st.lock().unwrap();
        (s.root.clone(), s.busy, runner::any_host_running())
    };
    if busy {
        return;
    }
    if let Some(h) = running {
        st.lock().unwrap().msg = format!("{} 正在运行，请先退出游戏再自动更新客户端", h.process());
        return;
    }
    let Ok(exe_path) = std::env::current_exe() else {
        st.lock().unwrap().msg = "无法定位当前客户端 EXE 路径".into();
        return;
    };
    {
        let mut s = st.lock().unwrap();
        s.busy = true;
        s.msg = "正在拉取最新版本并校验客户端安装包…".into();
    }
    let st2 = Arc::clone(st);
    let lan2 = Arc::clone(lan_cache);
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
        let self_asset = rel.assets.iter().find(|a| {
            let low = a.name.to_ascii_lowercase();
            low.contains("sixm-pro-client") && low.ends_with(".exe")
        });
        let Some(exe_asset) = self_asset else {
            let msg = format!("远端 {} 未找到客户端 EXE 安装包", rel.tag);
            if let Ok(mut s) = st2.lock() {
                s.msg = msg;
                s.busy = false;
            }
            return;
        };

        if !root_s.is_empty() && runner::detect_host(Path::new(&root_s)).is_some() {
            if let Some(dll_asset) = rel.assets.iter().find(|a| {
                let low = a.name.to_ascii_lowercase();
                low.contains("sixm-cn-client") && low.ends_with(".zip")
            }) {
                match updater::download_bytes_with_mirror(&dll_asset.url)
                    .and_then(|z| updater::extract_file_from_zip(&z, "sixm.dll"))
                    .and_then(|dll| write_client_files(Path::new(&root_s), &dll, &rel.tag))
                {
                    Ok(()) => append_log(&st2, format!("自更新同步组件 {} 完成", rel.tag)),
                    Err(e) => append_log(&st2, format!("自更新同步组件跳过：{e}")),
                }
            }
        }

        append_log(&st2, format!("开始下载 {}…", exe_asset.name));
        match updater::stage_self_update(&exe_asset.url, &exe_path)
            .and_then(|staged| updater::spawn_replace_and_restart(&exe_path, &staged))
        {
            Ok(()) => {
                let msg = format!("已下载 {}，正在重启切换到最新版…", rel.tag);
                append_log(&st2, msg.clone());
                if let Ok(mut s) = st2.lock() {
                    s.msg = msg;
                }
                refresh(&st2, &lan2);
                std::thread::sleep(std::time::Duration::from_millis(350));
                std::process::exit(0);
            }
            Err(e) => {
                let msg = format!("自动更新失败：{e}");
                append_log(&st2, msg.clone());
                if let Ok(mut s) = st2.lock() {
                    s.msg = msg;
                    s.busy = false;
                }
            }
        }
    });
}

fn client_et_hints(root: &Path) -> Vec<PathBuf> {
    let mut hints = Vec::new();
    if !root.as_os_str().is_empty() {
        hints.push(root.join("easytier"));
    }
    hints.push(PathBuf::from(r"D:\BaiduNetdiskDownload\GTA6.CYBERLEEK\Larp\easytier"));
    hints
}

fn extract_host_only(addr: &str) -> Option<String> {
    let clean = addr.trim();
    if clean.starts_with('[') {
        clean.trim_start_matches('[').split(']').next().map(str::to_string)
    } else if let Some((h, _)) = clean.rsplit_once(':') {
        (!h.is_empty()).then(|| h.to_string())
    } else {
        (!clean.is_empty()).then(|| clean.to_string())
    }
}

fn seed_bases_for_spec(spec: &room::RoomSpec) -> Vec<String> {
    let mut bases = Vec::new();
    let mut push_unique = |u: String| {
        if !u.is_empty() && !bases.contains(&u) {
            bases.push(u);
        }
    };
    if let Some(ref lan) = spec.lan {
        if let Some(h) = extract_host_only(lan) {
            push_unique(format!("http://{h}:{SEED_HTTP_PORT}"));
        }
    }
    if spec.et.is_some() {
        push_unique(format!("http://127.0.0.1:{CLIENT_SEED_FORWARD_PORT}"));
    }
    if let Some(ref primary) = spec.primary {
        let low = primary.to_ascii_lowercase();
        if !low.contains(".frp.") && !low.contains(".ply.gg") {
            if let Some(h) = extract_host_only(primary) {
                push_unique(format!("http://{h}:{SEED_HTTP_PORT}"));
            }
        }
    }
    if let Some(ref su) = spec.seed_url {
        push_unique(su.trim_end_matches('/').to_string());
    }
    bases
}

fn prepare_multipath_target(
    raw: &str,
    pw_override: Option<&str>,
    rt: &Arc<ClientRuntime>,
    st: &Arc<Mutex<ClientState>>,
    listen_bind: &str,
) -> Result<(String, Option<String>, String), String> {
    let spec = room::parse_room_spec(raw)?;
    let bases = seed_bases_for_spec(&spec);
    rt.set_seed_bases(bases);

    let pw = pw_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(spec.password.clone());

    if !spec.is_multipath() {
        rt.stop_proxy();
        if let Ok(mut s) = st.lock() {
            s.proxy_status = ProxyStatus::default();
        }
        let target = spec
            .primary
            .or(spec.lan)
            .ok_or_else(|| "未解析出房间地址".to_string())?;
        return Ok((target.clone(), pw, format!("直连 {target}")));
    }

    let root_s = st.lock().unwrap().root.clone();
    let hints = client_et_hints(Path::new(&root_s));
    let mut routes: Vec<ProxyRouteConfig> = Vec::new();

    if let Some(ref lan) = spec.lan {
        routes.push(ProxyRouteConfig {
            kind: "lan".into(),
            label: "局域网直连".into(),
            target: lan.clone(),
        });
    }

    if let Some(ref et_spec) = spec.et {
        {
            let mut s = st.lock().unwrap();
            s.et_installing = true;
            s.msg = "正在拉起 EasyTier 免驱 P2P 组网（低延迟直连）…".into();
        }
        match rt.et.start_join(et_spec, &hints) {
            Ok(et_st) => {
                if let Ok(mut s) = st.lock() {
                    s.et_status = et_st;
                    s.et_installing = false;
                }
                routes.push(ProxyRouteConfig {
                    kind: "p2p".into(),
                    label: "EasyTier P2P".into(),
                    target: format!("127.0.0.1:{CLIENT_FORWARD_PORT}"),
                });
            }
            Err(e) => {
                if let Ok(mut s) = st.lock() {
                    s.et_installing = false;
                }
                append_log(st, format!("[P2P] 拉起失败，保留其余路线：{e}"));
                if routes.is_empty() && spec.primary.is_none() {
                    return Err(format!("EasyTier P2P 启动失败：{e}"));
                }
            }
        }
    }

    if let Some(ref primary) = spec.primary {
        routes.push(ProxyRouteConfig {
            kind: "frp".into(),
            label: "公网 / 穿透".into(),
            target: primary.clone(),
        });
    }

    if routes.is_empty() {
        return Err("没有可用的联机路线".into());
    }

    // 停掉上一代代理再启动新版路线
    rt.stop_proxy();
    let proxy = SmartProxy::start(listen_bind, routes, Duration::from_secs(3), 900)?;
    let listen = proxy.listen_addr();
    let status = proxy.status();
    let note = if let Some(ms) = status.active_rtt_ms {
        format!("智能多路就绪（首选 {} · {}ms）", status.active_label, ms)
    } else {
        format!("智能多路就绪（首选 {}）", status.active_label)
    };
    {
        let mut g = rt.proxy.lock().unwrap();
        *g = Some(proxy);
    }
    if let Ok(mut s) = st.lock() {
        s.proxy_status = status;
    }
    append_log(st, format!("[多路引擎] {note}，本地入口 {listen}"));
    Ok((listen, pw, note))
}

fn spawn_bridge_listener(rt: Arc<ClientRuntime>, st: Arc<Mutex<ClientState>>) {
    std::thread::spawn(move || {
        let Ok(listener) = TcpListener::bind("127.0.0.1:30128") else {
            append_log(&st, "[桥接] 127.0.0.1:30128 端口已被占用，游戏内 INSERT 桥接未启用");
            return;
        };
        for stream in listener.incoming().flatten() {
            let rt2 = Arc::clone(&rt);
            let st2 = Arc::clone(&st);
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                    return;
                }
                let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                let raw = req.get("raw").and_then(Value::as_str).unwrap_or("");
                let pw_in = req.get("password").and_then(Value::as_str);
                let resp = match prepare_multipath_target(raw, pw_in, &rt2, &st2, DEFAULT_PROXY_LISTEN) {
                    Ok((addr, pw, note)) => json!({
                        "ok": true,
                        "addr": addr,
                        "password": pw.unwrap_or_default(),
                        "note": note,
                    }),
                    Err(e) => json!({
                        "ok": false,
                        "error": e,
                    }),
                };
                let mut writer = stream;
                let _ = writeln!(writer, "{resp}");
                let _ = writer.flush();
            });
        }
    });
}

fn do_join(st: &Arc<Mutex<ClientState>>, rt: &Arc<ClientRuntime>) -> bool {
    let (root_s, raw_room, running, own_pid) = {
        let s = st.lock().unwrap();
        (
            s.root.clone(),
            s.room.clone(),
            s.running || runner::any_host_running().is_some(),
            s.own_pid,
        )
    };
    let root = PathBuf::from(&root_s);
    if root_s.is_empty() {
        if let Ok(mut s) = st.lock() {
            s.msg = "请先选择游戏目录".into();
        }
        return false;
    }
    if room::parse_room_spec(&raw_room).is_err() {
        if let Err(e) = room::parse_room_spec(&raw_room) {
            if let Ok(mut s) = st.lock() {
                s.msg = e;
            }
            return false;
        }
    }
    if !running {
        if let Ok(mut s) = st.lock() {
            s.msg = "游戏未运行：请直接点「一键启动并进房」".into();
        }
        return false;
    }
    let (addr, password, route_note) = match prepare_multipath_target(&raw_room, None, rt, st, DEFAULT_PROXY_LISTEN) {
        Ok(v) => v,
        Err(e) => {
            if let Ok(mut s) = st.lock() {
                s.msg = e;
            }
            return false;
        }
    };
    if own_pid.is_none() && password.is_some() {
        let msg = "这一局不是由本助手拉起的，带密码进房需要控制通道，请点「一键启动并进房」重开一局".to_string();
        append_log(st, msg.clone());
        if let Ok(mut s) = st.lock() {
            s.msg = msg;
        }
        return false;
    }
    if password.is_none() {
        if let Err(e) = isolate::write_pending_join(&addr) {
            if let Ok(mut s) = st.lock() {
                s.msg = e;
            }
            return false;
        }
    }
    if let Err(e) = isolate::append_control(&root, &addr, password.as_deref()) {
        if password.is_some() {
            if let Ok(mut s) = st.lock() {
                s.msg = e;
            }
            return false;
        }
    }
    let trimmed_raw = raw_room.trim().to_string();
    let entry = if trimmed_raw.to_ascii_lowercase().starts_with("sixm://") {
        trimmed_raw
    } else {
        match password {
            Some(ref pw) => format!("{addr} {pw}"),
            None => addr.clone(),
        }
    };
    {
        let mut s = st.lock().unwrap();
        s.history.retain(|h| h != &entry);
        s.history.insert(0, entry);
        s.history.truncate(8);
        s.msg = format!("{route_note} → 已下发 connect {addr}（游戏淡入后自动连入）");
    }
    save_config(st);
    append_log(st, format!("发送进房指令 connect {addr}（{route_note}）"));
    true
}

fn sync_online_save_before_launch(st: &Arc<Mutex<ClientState>>, rt: &Arc<ClientRuntime>) {
    let (root_s, isolate_save, sync_cloud, player_id, raw_room) = {
        let s = st.lock().unwrap();
        (
            s.root.clone(),
            s.isolate_save,
            s.sync_cloud_save,
            s.player_id.clone(),
            s.room.clone(),
        )
    };
    if !isolate_save || root_s.is_empty() {
        return;
    }
    let root = PathBuf::from(&root_s);
    let online_saves = isolate::online_save_dir(&root);
    let local_has = save_seed::saves_dir_has_files(&online_saves);
    let local_mtime = save_seed::newest_save_mtime_secs(&online_saves);

    let mut bases = rt.seed_bases();
    if bases.is_empty() && !raw_room.trim().is_empty() {
        if let Ok(spec) = room::parse_room_spec(&raw_room) {
            bases = seed_bases_for_spec(&spec);
            if !bases.is_empty() {
                rt.set_seed_bases(bases.clone());
            }
        }
    }

    if sync_cloud && !bases.is_empty() && !player_id.is_empty() {
        match save_seed::pull_save_from_candidates(&bases, &player_id) {
            Ok(pulled) => {
                if pulled.kind == "player-cloud" {
                    if !local_has || pulled.updated_secs > local_mtime.saturating_add(5) {
                        if let Ok(n) = isolate::seed_online_from_zip(&root, &pulled.bytes) {
                            let msg = format!(
                                "已从 {} 恢复个人云存档（#{} · {n} 个文件，衣服与进度完整保留）",
                                pulled.source_base,
                                &pulled.tag[..pulled.tag.len().min(8)]
                            );
                            append_log(st, msg.clone());
                            if let Ok(mut s) = st.lock() {
                                s.msg = msg;
                            }
                        }
                    } else {
                        append_log(st, "本地个人联机存档已是最新，保留当前换装与进度");
                    }
                } else if pulled.kind == "room-seed" && !local_has {
                    if let Ok(n) = isolate::seed_online_from_zip(&root, &pulled.bytes) {
                        let msg = format!(
                            "首次入房：已从 {} 领取房间开局基准档（#{} · {n} 个文件，免过剧情）",
                            pulled.source_base,
                            &pulled.tag[..pulled.tag.len().min(8)]
                        );
                        append_log(st, msg.clone());
                        if let Ok(mut s) = st.lock() {
                            s.msg = msg;
                        }
                    }
                }
            }
            Err(e) => {
                append_log(st, format!("[云存档] 暂未直连到专服基准源（{e}），将用本地/内置档兜底"));
            }
        }
    }

    // 最终兜底：只要联机档依然为空，优先铺入客户端内置免序章档案，绝不让玩家重过序章。
    if !save_seed::saves_dir_has_files(&online_saves) {
        if let Some(bytes) = EMBEDDED_STARTER_SAVE {
            if let Ok(n) = isolate::seed_online_from_zip(&root, bytes) {
                let msg = format!("已自动铺入内置免序章开局档（{n} 个文件 · 单机存档未动）");
                append_log(st, msg.clone());
                if let Ok(mut s) = st.lock() {
                    s.msg = msg;
                }
            }
        } else if let Ok(msg) = isolate::clone_sp_saves_to_online(&root) {
            append_log(st, msg);
        }
    }
}

fn push_cloud_save_async(st: &Arc<Mutex<ClientState>>, rt: &Arc<ClientRuntime>, quiet: bool) {
    let (root_s, isolate_save, sync_cloud, player_id, player_name, raw_room, busy) = {
        let mut s = st.lock().unwrap();
        if s.cloud_sync_busy {
            return;
        }
        s.cloud_sync_busy = true;
        (
            s.root.clone(),
            s.isolate_save,
            s.sync_cloud_save,
            s.player_id.clone(),
            s.player_name.clone(),
            s.room.clone(),
            false,
        )
    };
    let _ = busy;
    let st2 = Arc::clone(st);
    let rt2 = Arc::clone(rt);
    std::thread::spawn(move || {
        let done_msg = if !isolate_save || root_s.is_empty() || !sync_cloud {
            "云同步未开启或未选中游戏目录".into()
        } else {
            let root = PathBuf::from(&root_s);
            let online_saves = isolate::online_save_dir(&root);
            let mut bases = rt2.seed_bases();
            if bases.is_empty() && !raw_room.trim().is_empty() {
                if let Ok(spec) = room::parse_room_spec(&raw_room) {
                    bases = seed_bases_for_spec(&spec);
                }
            }
            if bases.is_empty() {
                "当前未连接含 LAN / P2P 的专服，仅保留本地联机个人存档".into()
            } else if !save_seed::saves_dir_has_files(&online_saves) {
                "本地联机存档目录为空，无需上传".into()
            } else {
                match save_seed::pack_saves_dir_to_bytes(&online_saves) {
                    Ok((bytes, meta)) => {
                        match save_seed::push_player_save_to_candidates(
                            &bases,
                            &player_id,
                            &player_name,
                            &bytes,
                        ) {
                            Ok(dst) => format!(
                                "个人联机云档已备份至 {}（#{} · {}）",
                                dst,
                                &meta.tag[..meta.tag.len().min(8)],
                                sixm_pro_core::human_size(meta.zip_bytes)
                            ),
                            Err(e) => e,
                        }
                    }
                    Err(e) => e,
                }
            }
        };
        append_log(&st2, format!("[云存档] {done_msg}"));
        if let Ok(mut s) = st2.lock() {
            s.cloud_sync_busy = false;
            if !quiet || done_msg.contains("已备份") {
                s.msg = done_msg;
            }
        }
    });
}

fn close_and_save_async(
    st: &Arc<Mutex<ClientState>>,
    lan_cache: &Arc<Mutex<Vec<DiscoveredLanRoom>>>,
    rt: &Arc<ClientRuntime>,
) {
    let (root_s, own_pid, isolate_save, sync_cloud, player_id, player_name, raw_room) = {
        let mut s = st.lock().unwrap();
        if s.closing_save_busy {
            return;
        }
        s.closing_save_busy = true;
        s.msg = "正在安全通知游戏保存并退出（等待存档落盘）…".into();
        (
            s.root.clone(),
            s.own_pid,
            s.isolate_save,
            s.sync_cloud_save,
            s.player_id.clone(),
            s.player_name.clone(),
            s.room.clone(),
        )
    };
    append_log(st, "[关闭并存档] 开始安全退出游戏并打包存档…");

    let st2 = Arc::clone(st);
    let lan2 = Arc::clone(lan_cache);
    let rt2 = Arc::clone(rt);
    std::thread::spawn(move || {
        let closed = runner::graceful_close_hosts(own_pid, Duration::from_secs(10));
        if closed.found > 0 {
            std::thread::sleep(Duration::from_millis(500));
            if let Ok(mut s) = st2.lock() {
                s.own_pid = None;
                s.running = false;
            }
            for h in [runner::Host::Larp, runner::Host::Vodka] {
                runner::note_host_running(h, false);
            }
        }

        let close_note = if closed.found == 0 {
            "游戏未运行，直接存档".to_string()
        } else if closed.force_killed == 0 {
            format!("已安全通知 {} 个进程落盘退出", closed.closed_gracefully)
        } else {
            format!(
                "已退出 {} 个进程（优雅 {} / 超时强退 {}）",
                closed.found, closed.closed_gracefully, closed.force_killed
            )
        };

        let root = PathBuf::from(&root_s);
        let local_note = if root_s.is_empty() || !root.is_dir() {
            "未选中游戏目录，跳过本地快照".to_string()
        } else {
            if let Ok(mut s) = st2.lock() {
                s.msg = "正在生成本地安全存档快照…".into();
            }
            match isolate::backup_save_dir_rolling(&root, isolate_save, 10) {
                Ok(b) => {
                    let fname = b
                        .zip_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("backup.zip");
                    format!(
                        "本地快照 {fname}（{} 文件 · {}）",
                        b.file_count,
                        sixm_pro_core::human_size(b.zip_bytes)
                    )
                }
                Err(e) => e,
            }
        };

        let mut cloud_note = String::new();
        if isolate_save && sync_cloud && !root_s.is_empty() && !player_id.is_empty() {
            let mut bases = rt2.seed_bases();
            if bases.is_empty() && !raw_room.trim().is_empty() {
                if let Ok(spec) = room::parse_room_spec(&raw_room) {
                    bases = seed_bases_for_spec(&spec);
                }
            }
            let online_saves = isolate::online_save_dir(&root);
            if !bases.is_empty() && save_seed::saves_dir_has_files(&online_saves) {
                if let Ok(mut s) = st2.lock() {
                    s.msg = "正在同步个人云存档至联机专服…".into();
                }
                cloud_note = match save_seed::pack_saves_dir_to_bytes(&online_saves).and_then(
                    |(bytes, meta)| {
                        save_seed::push_player_save_to_candidates(
                            &bases,
                            &player_id,
                            &player_name,
                            &bytes,
                        )
                        .map(|dst| {
                            format!(
                                "云档已同步 {dst}（#{}）",
                                &meta.tag[..meta.tag.len().min(8)]
                            )
                        })
                    },
                ) {
                    Ok(ok) => ok,
                    Err(e) => format!("云档跳过（{e}）"),
                };
            }
        }

        let summary = if cloud_note.is_empty() {
            format!("{close_note}；{local_note}")
        } else {
            format!("{close_note}；{local_note}；{cloud_note}")
        };
        append_log(&st2, format!("[关闭并存档] {summary}"));
        if let Ok(mut s) = st2.lock() {
            s.closing_save_busy = false;
            s.msg = summary;
        }
        refresh(&st2, &lan2);
        scan_paths(&st2);
    });
}

fn launch_game(st: &Arc<Mutex<ClientState>>, lan_cache: &Arc<Mutex<Vec<DiscoveredLanRoom>>>, rt: &Arc<ClientRuntime>) {
    let (root_s, host_s, game_s, isolate_save, custom_launcher, custom_cache) = {
        let s = st.lock().unwrap();
        (
            s.root.clone(),
            s.host.clone(),
            s.game.clone(),
            s.isolate_save,
            s.custom_launcher.clone(),
            s.custom_cache_dir.clone(),
        )
    };
    let root = PathBuf::from(&root_s);
    if !root_s.is_empty() && runner::detect_host(&root).is_some() {
        if !core_dll(&root).is_file()
            || !host_dll(&root).is_file()
            || (EMBEDDED_FREEMODE.is_some() && !freemode_dll(&root).is_file())
        {
            if let Err(e) = install_embedded(&root) {
                if let Ok(mut s) = st.lock() {
                    s.msg = e;
                }
                return;
            }
        }
        if isolate_save {
            match isolate::prepare_online_data(&root) {
                Ok(m) => append_log(st, m),
                Err(e) => {
                    if let Ok(mut s) = st.lock() {
                        s.msg = e;
                    }
                    return;
                }
            }
            sync_online_save_before_launch(st, rt);
            if let Some(note) = isolate::ensure_freemode_for_online() {
                append_log(st, note);
            }
        }
    }

    let custom_path = PathBuf::from(custom_launcher.trim());
    if !custom_launcher.trim().is_empty() {
        if !custom_path.is_file() {
            if let Ok(mut s) = st.lock() {
                s.msg = format!("指定的游戏启动器不存在：{}", custom_path.display());
            }
            return;
        }
        if let Some(h) = runner::any_host_running() {
            if let Ok(mut s) = st.lock() {
                s.msg = format!("{} 已在运行中", h.process());
            }
            return;
        }
        let work_dir = custom_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root.clone());
        let mut cmd = if runner::is_script_launcher(&custom_path) {
            let mut c = Command::new("cmd.exe");
            c.args(["/C", &custom_path.to_string_lossy()]);
            c
        } else {
            Command::new(&custom_path)
        };
        if !work_dir.as_os_str().is_empty() && work_dir.is_dir() {
            cmd.current_dir(&work_dir);
        }
        if !root_s.is_empty() && root.is_dir() {
            let cfg_c = runner::ui_config(&root);
            let cache_p = runner::cache_dir_with_override(&root, &cfg_c, &custom_cache);
            let control = isolate::control_file(&root);
            let logs = root.join("logs");
            let _ = fs::create_dir_all(&logs);
            let _ = fs::write(&control, "");
            let _ = fs::create_dir_all(&cache_p);
            cmd.env("LARP_CONTROL", &control);
            cmd.env("LARP_CACHE_DIR", &cache_p);
            if isolate_save {
                cmd.env("LARP_DATA_DIR", isolate::online_data_root(&root));
            }
        }
        let fname = custom_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("游戏启动器")
            .to_string();
        match cmd.spawn() {
            Ok(child) => {
                append_log(
                    st,
                    format!("已启动玩家配置的游戏启动器：{fname} (pid {})", child.id()),
                );
                if let Ok(mut s) = st.lock() {
                    s.own_pid = Some(child.id());
                    s.msg = format!("已拉起游戏启动器 {fname}（PID {}）", child.id());
                }
                scan_paths(st);
            }
            Err(e) => {
                let msg = format!("拉起游戏启动器失败：{e}");
                append_log(st, msg.clone());
                if let Ok(mut s) = st.lock() {
                    s.msg = msg;
                }
            }
        }
        refresh(st, lan_cache);
        return;
    }

    let Some(host) = runner::host_of(&host_s) else {
        if let Ok(mut s) = st.lock() {
            s.msg = "未识别宿主目录，请选择包含 bin\\larp.exe 或 vodka.exe 的目录".into();
        }
        return;
    };
    let game = PathBuf::from(&game_s);
    if game_s.is_empty() || !game.is_file() {
        if let Ok(mut s) = st.lock() {
            s.msg = "未找到 game_scarlett_master.exe，请手动指定游戏本体路径".into();
        }
        return;
    }
    if let Some(h) = runner::any_host_running() {
        if let Ok(mut s) = st.lock() {
            s.msg = format!("{} 已在运行中", h.process());
        }
        return;
    }

    let cfg = runner::ui_config(&root);
    let exe = root.join(host.exe_rel());
    let game_dir = game.parent().map(Path::to_path_buf).unwrap_or_else(|| root.clone());
    let mut cmd = std::process::Command::new(&exe);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("LARP_") {
            cmd.env_remove(k);
        }
    }
    let control = isolate::control_file(&root);
    let logs = root.join("logs");
    let _ = fs::create_dir_all(&logs);
    let _ = fs::write(&control, "");
    let cache_p = runner::cache_dir_with_override(&root, &cfg, &custom_cache);
    let _ = fs::create_dir_all(&cache_p);

    for (k, v) in runner::build_launch_env_with_cache(&root, &cfg, &game_dir, isolate_save, &custom_cache) {
        cmd.env(k, v);
    }
    cmd.env("LARP_CONTROL", &control);

    let play_log = logs.join("play.log");
    if let Ok(f) = fs::File::create(&play_log) {
        if let Ok(f2) = f.try_clone() {
            cmd.stdout(std::process::Stdio::from(f));
            cmd.stderr(std::process::Stdio::from(f2));
        }
    }

    cmd.current_dir(&root)
        .arg("run")
        .arg(&game)
        .arg("--execute")
        .args(["--console", &cfg.console]);
    if cfg.stream_budget != "default" && cfg.stream_budget.chars().all(|c| c.is_ascii_digit()) {
        cmd.args(["--stream-budget", &cfg.stream_budget]);
    }
    if cfg.card_budget != "default" && cfg.card_budget.chars().all(|c| c.is_ascii_digit()) {
        cmd.args(["--card-budget", &cfg.card_budget]);
    }
    cmd.arg("--");
    if cfg.skip_intro {
        cmd.arg("-skipToIIS");
    }

    let src_note = if cfg.source_label.is_empty() {
        "游戏层默认".to_string()
    } else {
        cfg.source_label.clone()
    };
    let budget_note = format!(
        "stream={}, card={}",
        cfg.stream_budget, cfg.card_budget
    );
    match cmd.spawn() {
        Ok(child) => {
            append_log(
                st,
                format!(
                    "已按玩家启动器配置启动 {}（配置源={}, 显存预算=[{}], 独立存档={}）pid {}",
                    host.label(),
                    src_note,
                    budget_note,
                    if isolate_save { "开启" } else { "关闭" },
                    child.id()
                ),
            );
            if let Ok(mut s) = st.lock() {
                s.own_pid = Some(child.id());
                s.msg = format!("游戏已启动（PID {} · 单机存档已隔离保护）", child.id());
            }
            runner::note_host_running(host, true);
            scan_paths(st);
        }
        Err(e) => {
            let msg = format!("启动失败：{e}");
            append_log(st, msg.clone());
            if let Ok(mut s) = st.lock() {
                s.msg = msg;
            }
        }
    }
    refresh(st, lan_cache);
}

fn scan_paths(st: &Arc<Mutex<ClientState>>) {
    if let Ok(mut s) = st.lock() {
        if s.root.is_empty() {
            return;
        }
        s.scanning = true;
        s.cache_info = "扫描中…".into();
        s.online_save_info = "扫描中…".into();
        s.sp_save_info = "扫描中…".into();
    }
    let st2 = Arc::clone(st);
    std::thread::spawn(move || {
        let (cache, on_save, sp_save) = {
            let s = st2.lock().unwrap();
            (
                PathBuf::from(s.cache_dir.clone()),
                PathBuf::from(s.online_save_dir.clone()),
                PathBuf::from(s.sp_save_dir.clone()),
            )
        };
        let (cf, cb, ct) = sixm_pro_core::dir_stats(&cache);
        let (of, ob, ot) = sixm_pro_core::dir_stats(&on_save);
        let (sf, sb, st_time) = sixm_pro_core::dir_stats(&sp_save);
        let fmt = |files: u64, bytes: u64, time: Option<std::time::SystemTime>, empty_txt: &str| -> String {
            if files == 0 {
                empty_txt.to_string()
            } else {
                format!(
                    "{} · {files} 文件 · {}",
                    sixm_pro_core::human_size(bytes),
                    sixm_pro_core::format_time_cn(time)
                )
            }
        };
        let cache_info = fmt(cf, cb, ct, "空（将从 0 编译管线）");
        let online_save_info = fmt(of, ob, ot, "尚无联机本地存档（首次进入后生成）");
        let sp_save_info = fmt(sf, sb, st_time, "未检测到单机存档");
        if let Ok(mut s) = st2.lock() {
            s.cache_info = cache_info;
            s.online_save_info = online_save_info;
            s.sp_save_info = sp_save_info;
            s.scanning = false;
        }
    });
}

fn handle_cmd(
    cmd: &str,
    value: &str,
    st: &Arc<Mutex<ClientState>>,
    lan_cache: &Arc<Mutex<Vec<DiscoveredLanRoom>>>,
    rt: &Arc<ClientRuntime>,
) {
    match cmd {
        "pick" => {
            let st2 = Arc::clone(st);
            let lan2 = Arc::clone(lan_cache);
            std::thread::spawn(move || {
                let picked = rfd::FileDialog::new()
                    .set_title("选择游戏层目录（含 bin\\larp.exe 或 vodka.exe）")
                    .pick_folder();
                if let Some(dir) = picked {
                    set_root(&st2, &lan2, dir);
                }
            });
        }
        "pickGame" => {
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                let picked = rfd::FileDialog::new()
                    .set_title("选择游戏本体 game_scarlett_master.exe")
                    .add_filter("游戏本体", &["exe"])
                    .pick_file();
                if let Some(p) = picked {
                    if let Ok(mut s) = st2.lock() {
                        s.game = p.display().to_string();
                        s.msg = format!("已指定游戏本体：{}", s.game);
                    }
                    save_config(&st2);
                }
            });
        }
        "pickLauncher" => {
            let st2 = Arc::clone(st);
            let lan2 = Arc::clone(lan_cache);
            std::thread::spawn(move || {
                let picked = rfd::FileDialog::new()
                    .set_title("选择玩家自己的游戏启动器 (.exe / .cmd / .bat)")
                    .add_filter("游戏启动器", &["exe", "cmd", "bat"])
                    .pick_file();
                if let Some(p) = picked {
                    let path_s = p.display().to_string();
                    {
                        let mut s = st2.lock().unwrap();
                        s.custom_launcher = path_s.clone();
                        s.msg = format!("已指定游戏启动器：{path_s}");
                    }
                    append_log(&st2, format!("设置外部游戏启动器：{path_s}"));
                    refresh(&st2, &lan2);
                    save_config(&st2);
                }
            });
        }
        "clearLauncher" => {
            {
                let mut s = st.lock().unwrap();
                s.custom_launcher.clear();
                s.msg = "已恢复自动跟随玩家游戏层启动配置".into();
            }
            append_log(st, "已恢复自动跟随玩家游戏层启动配置");
            refresh(st, lan_cache);
            save_config(st);
        }
        "detect" => match runner::detect_root() {
            Some(p) => set_root(st, lan_cache, p),
            None => {
                if let Ok(mut s) = st.lock() {
                    s.msg = "未自动发现目录，请手动选择".into();
                }
            }
        },
        "switchRoot" => {
            let p = PathBuf::from(value.trim());
            if runner::detect_host(&p).is_some() {
                set_root(st, lan_cache, p);
                scan_paths(st);
            } else {
                st.lock().unwrap().msg = format!("{} 不是有效的宿主目录", value.trim());
            }
        }
        "etInstall" => {
            if st.lock().unwrap().et_installing {
                return;
            }
            let st2 = Arc::clone(st);
            let rt2 = Arc::clone(rt);
            std::thread::spawn(move || {
                let hints = client_et_hints(Path::new(&st2.lock().unwrap().root));
                {
                    let mut s = st2.lock().unwrap();
                    s.et_installing = true;
                    s.msg = "正在准备 EasyTier 免驱 P2P 组件…".into();
                }
                match rt2.et.ensure_installed(&hints) {
                    Ok(ok) => {
                        append_log(&st2, format!("[P2P] {ok}"));
                        let mut s = st2.lock().unwrap();
                        s.et_status = rt2.et.status();
                        s.et_installing = false;
                        s.msg = ok;
                    }
                    Err(e) => {
                        append_log(&st2, format!("[P2P] 准备失败：{e}"));
                        let mut s = st2.lock().unwrap();
                        s.et_installing = false;
                        s.msg = e;
                    }
                }
            });
        }
        "stopProxy" => {
            rt.stop_all();
            let mut s = st.lock().unwrap();
            s.proxy_status = ProxyStatus::default();
            s.et_status = rt.et.status();
            s.msg = "已断开多路代理与 P2P 组网".into();
        }
        "install" => check_updates(st, lan_cache, true),
        "checkUpdate" => check_updates(st, lan_cache, false),
        "selfUpdate" => start_self_update(st, lan_cache),
        "launch" => {
            let st2 = Arc::clone(st);
            let lan2 = Arc::clone(lan_cache);
            let rt2 = Arc::clone(rt);
            std::thread::spawn(move || launch_game(&st2, &lan2, &rt2));
        }
        "join" => {
            let st2 = Arc::clone(st);
            let rt2 = Arc::clone(rt);
            std::thread::spawn(move || {
                let _ = do_join(&st2, &rt2);
            });
        }
        "launchJoin" => {
            let st2 = Arc::clone(st);
            let lan2 = Arc::clone(lan_cache);
            let rt2 = Arc::clone(rt);
            std::thread::spawn(move || {
                let raw_room = st2.lock().unwrap().room.clone();
                if let Ok((ref addr, None, _)) =
                    prepare_multipath_target(&raw_room, None, &rt2, &st2, DEFAULT_PROXY_LISTEN)
                {
                    let _ = isolate::write_pending_join(addr);
                }
                launch_game(&st2, &lan2, &rt2);
                for _ in 0..160 {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    runner::invalidate_proc_cache();
                    if runner::any_host_running().is_some() {
                        std::thread::sleep(std::time::Duration::from_secs(5));
                        do_join(&st2, &rt2);
                        return;
                    }
                }
                append_log(&st2, "等待宿主启动超时，请进入游戏后手动点「加入房间」");
            });
        }
        "roomSet" => {
            if let Ok(mut s) = st.lock() {
                s.room = value.to_string();
            }
        }
        "scan" => {
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                let found = runner::scan_local_server_addrs();
                if let Ok(mut s) = st2.lock() {
                    if !found.is_empty() && s.room.trim().is_empty() {
                        s.room = found[0].clone();
                    }
                    s.msg = if found.is_empty() && s.lan_rooms.is_empty() {
                        "暂未发现本机或局域网房间，请直接粘贴公网地址 / 房间口令".into()
                    } else {
                        format!(
                            "探测完成：本机 {} 个 · 局域网/虚拟网 {} 个",
                            found.len(),
                            s.lan_rooms.len()
                        )
                    };
                    s.locals = found;
                }
            });
        }
        "scanPaths" => scan_paths(st),
        "toggleIsolate" => {
            let next = {
                let mut s = st.lock().unwrap();
                s.isolate_save = !s.isolate_save;
                s.msg = if s.isolate_save {
                    "已开启单机/联机独立存档（data-online\\），单机存档零风险".into()
                } else {
                    "已关闭独立存档：联机将共用 data\\ 目录".into()
                };
                s.isolate_save
            };
            save_config(st);
            append_log(st, format!("单机/联机存档独立开关：{}", if next { "开启" } else { "关闭" }));
            refresh(st, lan_cache);
            scan_paths(st);
        }
        "syncGraphics" => {
            let root = PathBuf::from(&st.lock().unwrap().root);
            let msg = isolate::sync_graphics_to_online(&root).unwrap_or_else(|e| e);
            append_log(st, msg.clone());
            if let Ok(mut s) = st.lock() {
                s.msg = msg;
            }
            scan_paths(st);
        }
        "resetOnlineSave" => {
            if let Some(h) = runner::any_host_running() {
                if let Ok(mut s) = st.lock() {
                    s.msg = format!("请先关闭 {} 再重置联机存档", h.process());
                }
                return;
            }
            let root = PathBuf::from(&st.lock().unwrap().root);
            let msg = isolate::reset_online_save(&root).unwrap_or_else(|e| e);
            append_log(st, msg.clone());
            if let Ok(mut s) = st.lock() {
                s.msg = msg;
            }
            refresh(st, lan_cache);
            scan_paths(st);
        }
        "setPlayerName" => match isolate::write_player_name(value) {
            Ok(clean) => {
                {
                    let mut s = st.lock().unwrap();
                    s.player_name = clean.clone();
                    s.msg = format!("已保存联机昵称：{clean}（进入游戏房间内即显示该昵称）");
                }
                append_log(st, format!("更新联机昵称：{clean}"));
                save_config(st);
            }
            Err(e) => {
                st.lock().unwrap().msg = e;
            }
        },
        "setPlayerId" => match save_seed::sanitize_player_key(value) {
            Some(clean) => {
                {
                    let mut s = st.lock().unwrap();
                    s.player_id = clean.clone();
                    s.msg = format!("已保存玩家云档 ID：{clean}（换电脑填同 ID 即可拉回衣服与进度）");
                }
                save_config(st);
            }
            None => {
                st.lock().unwrap().msg = "玩家云档 ID 需为 6~64 位英文字母、数字、下划线或中划线".into();
            }
        },
        "toggleCloudSave" => {
            let next = {
                let mut s = st.lock().unwrap();
                s.sync_cloud_save = !s.sync_cloud_save;
                s.msg = if s.sync_cloud_save {
                    "已开启个人云存档同步（首次入房领开局档，退出自动保存个人衣服/资金进度）".into()
                } else {
                    "已暂停云同步，仅使用本机 data-online 个人存档".into()
                };
                s.sync_cloud_save
            };
            save_config(st);
            append_log(st, format!("个人云存档开关：{}", if next { "开启" } else { "关闭" }));
        }
        "cloneSpSave" => {
            if let Some(h) = runner::any_host_running() {
                st.lock().unwrap().msg = format!("请先退出 {} 再导入联机存档", h.process());
                return;
            }
            let root = PathBuf::from(&st.lock().unwrap().root);
            let msg = isolate::clone_sp_saves_to_online(&root).unwrap_or_else(|e| e);
            append_log(st, msg.clone());
            st.lock().unwrap().msg = msg;
            refresh(st, lan_cache);
            scan_paths(st);
        }
        "importOnlineSave" => {
            if let Some(h) = runner::any_host_running() {
                st.lock().unwrap().msg = format!("请先退出 {} 再导入联机存档", h.process());
                return;
            }
            let st2 = Arc::clone(st);
            let lan2 = Arc::clone(lan_cache);
            std::thread::spawn(move || {
                let root_s = st2.lock().unwrap().root.clone();
                if root_s.is_empty() {
                    st2.lock().unwrap().msg = "请先选择游戏目录".into();
                    return;
                }
                if let Some(zip_p) = rfd::FileDialog::new()
                    .set_title("选择免序章存档压缩包 (.zip)")
                    .add_filter("ZIP 压缩包", &["zip"])
                    .pick_file()
                {
                    let msg = match fs::read(&zip_p)
                        .map_err(|e| format!("读取失败：{e}"))
                        .and_then(|b| isolate::seed_online_from_zip(Path::new(&root_s), &b))
                    {
                        Ok(n) => format!("已导入 {n} 个存档文件到联机目录（单机存档未动）"),
                        Err(e) => e,
                    };
                    append_log(&st2, msg.clone());
                    st2.lock().unwrap().msg = msg;
                    refresh(&st2, &lan2);
                    scan_paths(&st2);
                }
            });
        }
        "pushCloudSaveNow" => push_cloud_save_async(st, rt, false),
        "closeAndSave" => close_and_save_async(st, lan_cache, rt),
        "resetToRoomSeed" => {
            if let Some(h) = runner::any_host_running() {
                st.lock().unwrap().msg = format!("请先退出 {} 再重置回开局存档", h.process());
                return;
            }
            let st2 = Arc::clone(st);
            let lan2 = Arc::clone(lan_cache);
            let rt2 = Arc::clone(rt);
            std::thread::spawn(move || {
                let (root_s, raw_room) = {
                    let s = st2.lock().unwrap();
                    (s.root.clone(), s.room.clone())
                };
                if root_s.is_empty() {
                    st2.lock().unwrap().msg = "请先选择游戏目录".into();
                    return;
                }
                let root = Path::new(&root_s);
                let _ = isolate::prepare_online_data(root);
                let mut bases = rt2.seed_bases();
                if bases.is_empty() && !raw_room.trim().is_empty() {
                    if let Ok(spec) = room::parse_room_spec(&raw_room) {
                        bases = seed_bases_for_spec(&spec);
                    }
                }
                let mut msg = None;
                if let Ok(pulled) = save_seed::download_room_seed_from_candidates(&bases) {
                    if let Ok(n) = isolate::seed_online_from_zip(root, &pulled.bytes) {
                        msg = Some(format!(
                            "已从 {} 重新领取房间开局基准档（{n} 个文件）",
                            pulled.source_base
                        ));
                    }
                }
                if msg.is_none() {
                    if let Some(bytes) = EMBEDDED_STARTER_SAVE {
                        if let Ok(n) = isolate::seed_online_from_zip(root, bytes) {
                            msg = Some(format!("已重置回内置免序章开局档（{n} 个文件）"));
                        }
                    }
                }
                let final_msg = msg.unwrap_or_else(|| "重置失败：未连接到专服且无内置存档".into());
                append_log(&st2, final_msg.clone());
                st2.lock().unwrap().msg = final_msg;
                refresh(&st2, &lan2);
                scan_paths(&st2);
            });
        }
        "pickCacheDir" => {
            let st2 = Arc::clone(st);
            let lan2 = Arc::clone(lan_cache);
            std::thread::spawn(move || {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_title("选择要共享或独立的管线缓存目录（如 Larp\\cache）")
                    .pick_folder()
                {
                    let path_s = dir.display().to_string();
                    {
                        let mut s = st2.lock().unwrap();
                        s.custom_cache_dir = path_s.clone();
                        s.msg = format!("已指定管线缓存目录：{path_s}");
                    }
                    append_log(&st2, format!("切换管线缓存目录：{path_s}"));
                    save_config(&st2);
                    refresh(&st2, &lan2);
                    scan_paths(&st2);
                }
            });
        }
        "resetCacheDir" => {
            {
                let mut s = st.lock().unwrap();
                s.custom_cache_dir.clear();
                s.msg = "已恢复当前游戏层独立 cache\\ 目录".into();
            }
            save_config(st);
            refresh(st, lan_cache);
            scan_paths(st);
        }
        "keysEnd" => match isolate::set_keys("HOME", "F8") {
            Ok(_) => {
                if let Ok(mut s) = st.lock() {
                    s.key_menu = "HOME".into();
                    s.key_console = "F8".into();
                    s.msg = "游戏内键位已设为 HOME(房间中心) / F8(控制台)，重开游戏生效".into();
                }
            }
            Err(e) => append_log(st, e),
        },
        "keysInsert" => match isolate::set_keys("F7", "F8") {
            Ok(_) => {
                if let Ok(mut s) = st.lock() {
                    s.key_menu = "F7".into();
                    s.key_console = "F8".into();
                    s.msg = "游戏内键位已设为 F7(房间中心) / F8(控制台)，重开游戏生效".into();
                }
            }
            Err(e) => append_log(st, e),
        },
        "firewall" => {
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                let res = firewall::allow_udp_ports(
                    "SixM Pro Client UDP",
                    &[30120, 30126, 9809],
                );
                let msg = match res {
                    Ok(ok) => ok,
                    Err(err) => err,
                };
                append_log(&st2, msg.clone());
                if let Ok(mut s) = st2.lock() {
                    s.msg = msg;
                }
            });
        }
        "openPath" => {
            let p = PathBuf::from(value);
            if p.is_dir() {
                let _ = std::process::Command::new("explorer.exe").arg(&p).spawn();
            }
        }
        "openMods" => {
            let p = PathBuf::from(&st.lock().unwrap().root).join("mods");
            if p.is_dir() {
                let _ = std::process::Command::new("explorer.exe").arg(&p).spawn();
            }
        }
        "openLog" => {
            let p = PathBuf::from(&st.lock().unwrap().root).join("logs");
            if p.is_dir() {
                let _ = std::process::Command::new("explorer.exe").arg(&p).spawn();
            }
        }
        "refresh" => refresh(st, lan_cache),
        "addFavorite" => {
            let v: Value = serde_json::from_str(value).unwrap_or(Value::Null);
            let name = v.get("name").and_then(Value::as_str).unwrap_or("");
            let addr_in = v.get("addr").and_then(Value::as_str).unwrap_or("");
            let res = {
                let mut s = st.lock().unwrap();
                let target_raw = if addr_in.trim().is_empty() {
                    s.room.clone()
                } else {
                    addr_in.to_string()
                };
                match add_favorite_to(&mut s.favorites, name, &target_raw) {
                    Ok(saved) => {
                        s.msg = format!("已收藏房间 {saved}");
                        Ok(saved)
                    }
                    Err(e) => {
                        s.msg = e.clone();
                        Err(e)
                    }
                }
            };
            if res.is_ok() {
                save_config(st);
            }
        }
        "removeFavorite" => {
            {
                let mut s = st.lock().unwrap();
                remove_favorite_from(&mut s.favorites, value);
                s.msg = format!("已移除收藏 {value}");
            }
            save_config(st);
        }
        "pingRooms" => {
            let targets: Vec<String> = {
                let mut s = st.lock().unwrap();
                if s.pinging {
                    return;
                }
                s.pinging = true;
                s.msg = "正在并发探测收藏与发现房间延迟…".into();
                let mut set = Vec::new();
                for f in &s.favorites {
                    if !set.contains(&f.addr) {
                        set.push(f.addr.clone());
                    }
                }
                for r in &s.lan_rooms {
                    if !set.contains(&r.addr) {
                        set.push(r.addr.clone());
                    }
                }
                for h in &s.history {
                    if let Ok((clean, _)) = room::parse_room_target(h) {
                        if !set.contains(&clean) {
                            set.push(clean);
                        }
                    }
                }
                if let Ok((clean, _)) = room::parse_room_target(&s.room) {
                    if !set.contains(&clean) {
                        set.push(clean);
                    }
                }
                set
            };
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                let mut results: HashMap<String, u64> = HashMap::new();
                let mut handles = Vec::new();
                for addr in targets {
                    handles.push(std::thread::spawn(move || {
                        let ms = extract_ping_host(&addr).and_then(|h| measure_host_ms(&h));
                        (addr, ms)
                    }));
                }
                for h in handles {
                    if let Ok((addr, Some(ms))) = h.join() {
                        results.insert(addr, ms);
                    }
                }
                let count = results.len();
                if let Ok(mut s) = st2.lock() {
                    for (k, v) in results {
                        s.room_pings.insert(k, v);
                    }
                    {
                        let ClientState { favorites, room_pings, .. } = &mut *s;
                        for fav in favorites.iter_mut() {
                            if let Some(&ms) = room_pings.get(&fav.addr) {
                                fav.ping_ms = Some(ms);
                            }
                        }
                    }
                    s.pinging = false;
                    s.msg = if count > 0 {
                        format!("测速完成：已更新 {count} 个房间节点延迟")
                    } else {
                        "测速完成：暂无响应 ICMP 的外网节点".into()
                    };
                }
            });
        }
        _ => {}
    }
}

fn main() {
    updater::cleanup_old_self_update();
    let lan_cache: Arc<Mutex<Vec<DiscoveredLanRoom>>> = Arc::new(Mutex::new(Vec::new()));
    lan_beacon::spawn_client_listener(Arc::clone(&lan_cache));

    let cfg = load_config();
    let cpu_brand = sysinfo::read_cpu_brand();
    let (_, ram_total_mb, _) = sysinfo::read_memory_mb();

    let mut initial = ClientState::default();
    initial.custom_launcher = cfg.custom_launcher;
    initial.game = cfg.game;
    initial.isolate_save = cfg.isolate_save;
    initial.sync_cloud_save = cfg.sync_cloud_save;
    initial.custom_cache_dir = cfg.custom_cache_dir;
    initial.player_id = isolate::read_or_derive_player_id(&cfg.player_id);
    let disk_name = isolate::read_player_name();
    initial.player_name = if !disk_name.is_empty() {
        disk_name
    } else {
        cfg.player_name
    };
    initial.history = cfg.history;
    initial.favorites = cfg.favorites;
    initial.cpu_brand = cpu_brand;
    initial.ram_total_mb = ram_total_mb;

    let st = Arc::new(Mutex::new(initial));
    if let Some(migrated) = isolate::migrate_legacy_end_key() {
        append_log(&st, migrated);
    }
    let restored = PathBuf::from(&cfg.root);
    if !cfg.root.is_empty() && runner::detect_host(&restored).is_some() {
        set_root(&st, &lan_cache, restored);
    } else if let Some(found) = runner::detect_root() {
        set_root(&st, &lan_cache, found);
    }
    scan_paths(&st);
    check_updates(&st, &lan_cache, false);

    let et_dir = config_path().with_file_name("easytier");
    let rt = Arc::new(ClientRuntime::new(et_dir));
    rt.et.try_seed_from_sibling_dirs(&client_et_hints(Path::new(&cfg.root)));
    {
        let mut s = st.lock().unwrap();
        s.et_status = rt.et.status();
    }
    spawn_bridge_listener(Arc::clone(&rt), Arc::clone(&st));
    {
        let st_et = Arc::clone(&st);
        let rt_et = Arc::clone(&rt);
        std::thread::spawn(move || {
            let mut was_own_running = false;
            loop {
                std::thread::sleep(Duration::from_secs(3));
                let ps = rt_et
                    .proxy
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(SmartProxy::status))
                    .unwrap_or_default();
                let es = if rt_et.et.is_running() {
                    Some(rt_et.et.status())
                } else {
                    None
                };
                let (own_alive_now, should_local_backup, should_cloud_backup, root_s, isolate_save) = {
                    let mut s = st_et.lock().unwrap();
                    s.proxy_status = ps;
                    if let Some(e) = es {
                        s.et_status = e;
                    }
                    let alive = s.own_pid.is_some_and(runner::pid_alive) || runner::any_host_running().is_some();
                    let exited = was_own_running && !alive && !s.closing_save_busy;
                    (
                        alive,
                        exited,
                        exited && s.isolate_save && s.sync_cloud_save,
                        s.root.clone(),
                        s.isolate_save,
                    )
                };
                was_own_running = own_alive_now;
                if should_local_backup && !root_s.is_empty() {
                    let root_p = PathBuf::from(&root_s);
                    if root_p.is_dir() {
                        if let Ok(b) = isolate::backup_save_dir_rolling(&root_p, isolate_save, 10) {
                            let fname = b
                                .zip_path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("backup.zip");
                            append_log(&st_et, format!("[自动存档] 游戏退出已保留本地快照：{fname}"));
                        }
                    }
                }
                if should_cloud_backup && !rt_et.seed_bases().is_empty() {
                    push_cloud_save_async(&st_et, &rt_et, true);
                }
            }
        });
    }

    let st_cmd = Arc::clone(&st);
    let lan_cmd = Arc::clone(&lan_cache);
    let rt_cmd = Arc::clone(&rt);
    let st_pull = Arc::clone(&st);
    let lan_pull = Arc::clone(&lan_cache);
    let rt_pull = Arc::clone(&rt);
    let rt_close = Arc::clone(&rt);

    window::run_frameless_app(
        window::WindowSpec {
            title: "SixM Pro 客户端",
            html: include_str!("../assets/ui.html"),
            width: 1080.0,
            height: 760.0,
            min_width: 900.0,
            min_height: 640.0,
        },
        move |cmd, val| handle_cmd(cmd, val, &st_cmd, &lan_cmd, &rt_cmd),
        move || {
            refresh(&st_pull, &lan_pull);
            if let Ok(mut s) = st_pull.lock() {
                if let Ok(g) = rt_pull.proxy.lock() {
                    if let Some(p) = g.as_ref() {
                        s.proxy_status = p.status();
                    }
                }
            }
            st_pull.lock().unwrap().to_json().to_string()
        },
        move || {
            rt_close.stop_all();
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_writes_pending_without_password_even_when_launched_externally() {
        let dir = std::env::temp_dir().join("sixm_pro_client_join_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mods_root = dir.join("mods-data");
        std::env::set_var("SIXM_PRO_MODS_ROOT", &mods_root);

        let rt = Arc::new(ClientRuntime::new(dir.join("easytier")));
        let st = Arc::new(Mutex::new(ClientState {
            root: dir.display().to_string(),
            room: "gz.3.frp.one:35917".into(),
            running: true,
            own_pid: None,
            ..ClientState::default()
        }));
        assert!(do_join(&st, &rt));
        let pending = fs::read_to_string(mods_root.join("sixm").join("pending-join.txt")).unwrap();
        assert!(pending.contains("connect gz.3.frp.one:35917"));

        let st_pw = Arc::new(Mutex::new(ClientState {
            root: dir.display().to_string(),
            room: "1.2.3.4:9809 secret".into(),
            running: true,
            own_pid: None,
            ..ClientState::default()
        }));
        assert!(!do_join(&st_pw, &rt));

        std::env::remove_var("SIXM_PRO_MODS_ROOT");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_multipath_handles_single_and_dual_routes() {
        let dir = std::env::temp_dir().join("sixm_pro_client_multipath_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rt = Arc::new(ClientRuntime::new(dir.join("easytier")));
        let st = Arc::new(Mutex::new(ClientState {
            root: dir.display().to_string(),
            ..ClientState::default()
        }));

        // 单地址不启代理，原样返回
        let (a1, p1, _) =
            prepare_multipath_target("bj.2.frp.one:35917 pass1", None, &rt, &st, "127.0.0.1:0").unwrap();
        assert_eq!(a1, "bj.2.frp.one:35917");
        assert_eq!(p1.as_deref(), Some("pass1"));

        // 双路地址启动 SmartProxy 并返回本地入口
        let (a2, p2, _) = prepare_multipath_target(
            "sixm://join/127.0.0.1:39001?lan=127.0.0.1:39002&pw=vip",
            None,
            &rt,
            &st,
            "127.0.0.1:0",
        )
        .unwrap();
        assert!(a2.starts_with("127.0.0.1:"));
        assert_ne!(a2, "127.0.0.1:39001");
        assert_eq!(p2.as_deref(), Some("vip"));
        rt.stop_all();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn favorites_add_dedup_remove_and_host_parse() {
        let mut favs = Vec::new();
        assert_eq!(
            add_favorite_to(&mut favs, "北京私服", "connect bj.2.frp.one:35917 pass1").unwrap(),
            "bj.2.frp.one:35917"
        );
        assert_eq!(favs.len(), 1);
        assert_eq!(favs[0].name, "北京私服");
        assert_eq!(
            add_favorite_to(&mut favs, "新名字", "bj.2.frp.one:35917").unwrap(),
            "bj.2.frp.one:35917"
        );
        assert_eq!(favs.len(), 1);
        assert_eq!(favs[0].name, "新名字");
        remove_favorite_from(&mut favs, "bj.2.frp.one:35917");
        assert!(favs.is_empty());

        assert_eq!(extract_ping_host("gz.3.frp.one:35917").as_deref(), Some("gz.3.frp.one"));
        assert_eq!(extract_ping_host("connect 192.168.1.15:30120 pw").as_deref(), Some("192.168.1.15"));
        assert_eq!(parse_ping_output_ms("Reply from 1.2.3.4: bytes=32 time=27ms TTL=54"), Some(27));
        assert_eq!(parse_ping_output_ms("来自 1.2.3.4 的回复: 字节=32 时间=18ms TTL=54"), Some(18));
    }
}
