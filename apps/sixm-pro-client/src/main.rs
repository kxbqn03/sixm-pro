#![windows_subsystem = "windows"]

//! SixM Pro 客户端（独立联机启动与注入终端）
//!
//! - 不依赖任何单机启动器：自动识别 LarpCity / VODKA 并注入 `mods\sixm\sixm.dll`
//! - 单机与联机存档彻底隔离（`data-online\`），共享 6.4GB `cache\` 管线免重编
//! - 自动切换自由模式，支持双通道进房、LAN/VPN 自动发现、防火墙放行与 `kxbqn03/sixm-pro` 自动更新

mod isolate;
mod runner;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sixm_pro_core::lan_beacon::{self, DiscoveredLanRoom};
use sixm_pro_core::{firewall, room, sysinfo, updater, window};
use std::collections::HashMap;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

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
            ..ClientConfig::default()
        };
    };
    let mut cfg: ClientConfig = serde_json::from_str(&text).unwrap_or(ClientConfig {
        isolate_save: true,
        ..ClientConfig::default()
    });
    // 若配置文件是早期的空默认值，默认开启隔离防止误串单机存档。
    if !text.contains("isolate_save") {
        cfg.isolate_save = true;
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

fn write_client_files(root: &Path, dll: &[u8], tag: &str) -> Result<(), String> {
    fs::create_dir_all(root.join("mods").join("sixm"))
        .map_err(|e| format!("创建 mods\\sixm 目录失败：{e}"))?;
    if !host_dll(root).is_file() {
        if let Some(bytes) = EMBEDDED_HOST {
            fs::write(host_dll(root), bytes)
                .map_err(|e| format!("写入 sixm_host.dll 失败：{e}"))?;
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
    Ok(format!("已注入内置二开联机核心 {tag}（{}）", sixm_pro_core::human_size(dll.len() as u64)))
}

fn refresh(st: &Arc<Mutex<ClientState>>, lan_cache: &Arc<Mutex<Vec<DiscoveredLanRoom>>>) {
    let (root_s, saved_game, isolate_save) = {
        let s = st.lock().unwrap();
        (s.root.clone(), s.game.clone(), s.isolate_save)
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
    let cache_dir = runner::cache_dir_of(&root, &cfg).display().to_string();
    let online_save_dir = isolate::online_save_dir(&root).display().to_string();
    let sp_save_dir = isolate::singleplayer_save_dir(&root).display().to_string();
    let data_dir = if isolate_save {
        isolate::online_data_root(&root)
    } else {
        root.join("data")
    }
    .display()
    .to_string();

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
        s.lan_rooms = lan_rooms;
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

fn do_join(st: &Arc<Mutex<ClientState>>) -> bool {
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
    let (addr, password) = match room::parse_room_target(&raw_room) {
        Ok(v) => v,
        Err(e) => {
            if let Ok(mut s) = st.lock() {
                s.msg = e;
            }
            return false;
        }
    };
    if !running {
        if let Ok(mut s) = st.lock() {
            s.msg = "游戏未运行：请直接点「启动并加入」".into();
        }
        return false;
    }
    if own_pid.is_none() && password.is_some() {
        let msg = "这一局不是由本助手拉起的，带密码进房需要控制通道，请点「启动并加入」重开一局".to_string();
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
    let entry = match password {
        Some(ref pw) => format!("{addr} {pw}"),
        None => addr.clone(),
    };
    {
        let mut s = st.lock().unwrap();
        s.history.retain(|h| h != &entry);
        s.history.insert(0, entry);
        s.history.truncate(8);
        s.msg = format!("已发送进房指令 connect {addr}（游戏画面淡入后自动连入）");
    }
    save_config(st);
    append_log(st, format!("发送进房指令 connect {addr}"));
    true
}

fn launch_game(st: &Arc<Mutex<ClientState>>, lan_cache: &Arc<Mutex<Vec<DiscoveredLanRoom>>>) {
    let (root_s, host_s, game_s, isolate_save, custom_launcher) = {
        let s = st.lock().unwrap();
        (
            s.root.clone(),
            s.host.clone(),
            s.game.clone(),
            s.isolate_save,
            s.custom_launcher.clone(),
        )
    };
    let root = PathBuf::from(&root_s);
    if !root_s.is_empty() && runner::detect_host(&root).is_some() {
        if !core_dll(&root).is_file() || !host_dll(&root).is_file() {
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
            let control = isolate::control_file(&root);
            let logs = root.join("logs");
            let _ = fs::create_dir_all(&logs);
            let _ = fs::write(&control, "");
            let _ = fs::create_dir_all(root.join("cache"));
            cmd.env("LARP_CONTROL", &control);
            cmd.env("LARP_CACHE_DIR", root.join("cache"));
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
    let _ = fs::create_dir_all(root.join("cache"));

    for (k, v) in runner::build_launch_env(&root, &cfg, &game_dir, isolate_save) {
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
    cmd.arg("--");
    if cfg.skip_intro {
        cmd.arg("-skipToIIS");
    }

    let src_note = if cfg.source_label.is_empty() {
        "游戏层默认".to_string()
    } else {
        cfg.source_label.clone()
    };
    match cmd.spawn() {
        Ok(child) => {
            append_log(
                st,
                format!(
                    "已按玩家启动器配置启动 {}（配置源={}, 独立存档={}）pid {}",
                    host.label(),
                    src_note,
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
        "install" => check_updates(st, lan_cache, true),
        "checkUpdate" => check_updates(st, lan_cache, false),
        "selfUpdate" => start_self_update(st, lan_cache),
        "launch" => launch_game(st, lan_cache),
        "join" => {
            do_join(st);
        }
        "launchJoin" => {
            let raw_room = st.lock().unwrap().room.clone();
            if let Ok((addr, None)) = room::parse_room_target(&raw_room) {
                let _ = isolate::write_pending_join(&addr);
            }
            launch_game(st, lan_cache);
            let st2 = Arc::clone(st);
            std::thread::spawn(move || {
                for _ in 0..160 {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    runner::invalidate_proc_cache();
                    if runner::any_host_running().is_some() {
                        std::thread::sleep(std::time::Duration::from_secs(5));
                        do_join(&st2);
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

    let st_cmd = Arc::clone(&st);
    let lan_cmd = Arc::clone(&lan_cache);
    let st_pull = Arc::clone(&st);
    let lan_pull = Arc::clone(&lan_cache);

    window::run_frameless_app(
        window::WindowSpec {
            title: "SixM Pro 客户端",
            html: include_str!("../assets/ui.html"),
            width: 1080.0,
            height: 760.0,
            min_width: 900.0,
            min_height: 640.0,
        },
        move |cmd, val| handle_cmd(cmd, val, &st_cmd, &lan_cmd),
        move || {
            refresh(&st_pull, &lan_pull);
            st_pull.lock().unwrap().to_json().to_string()
        },
        move || {},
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

        let st = Arc::new(Mutex::new(ClientState {
            root: dir.display().to_string(),
            room: "gz.3.frp.one:35917".into(),
            running: true,
            own_pid: None,
            ..ClientState::default()
        }));
        assert!(do_join(&st));
        let pending = fs::read_to_string(mods_root.join("sixm").join("pending-join.txt")).unwrap();
        assert!(pending.contains("connect gz.3.frp.one:35917"));

        let st_pw = Arc::new(Mutex::new(ClientState {
            root: dir.display().to_string(),
            room: "1.2.3.4:9809 secret".into(),
            running: true,
            own_pid: None,
            ..ClientState::default()
        }));
        assert!(!do_join(&st_pw));

        std::env::remove_var("SIXM_PRO_MODS_ROOT");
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
