//! 宿主探测、游戏本体定位、环境变量复刻、进程检测与无黑框游戏拉起。

use crate::isolate;
use serde_json::Value;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const GAME_EXE: &str = "game_scarlett_master.exe";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Host {
    Larp,
    Vodka,
}

impl Host {
    pub fn label(self) -> &'static str {
        match self {
            Host::Larp => "LarpCity",
            Host::Vodka => "VODKA",
        }
    }
    pub fn exe_rel(self) -> &'static str {
        match self {
            Host::Larp => "bin\\larp.exe",
            Host::Vodka => "vodka.exe",
        }
    }
    pub fn process(self) -> &'static str {
        match self {
            Host::Larp => "larp.exe",
            Host::Vodka => "vodka.exe",
        }
    }
}

pub fn detect_host(dir: &Path) -> Option<Host> {
    if dir.join("bin").join("larp.exe").is_file() {
        return Some(Host::Larp);
    }
    if dir.join("vodka.exe").is_file() {
        return Some(Host::Vodka);
    }
    None
}

pub fn host_of(label: &str) -> Option<Host> {
    match label {
        "LarpCity" => Some(Host::Larp),
        "VODKA" => Some(Host::Vodka),
        _ => None,
    }
}

#[derive(Clone)]
pub struct UiCfg {
    pub console: String,
    pub stream_budget: String,
    pub skip_intro: bool,
    pub display_mode: String,
    pub custom_cache_dir: String,
    pub extra_env: Vec<(String, String)>,
    pub hardware_profile: String,
    pub mfg_unlocker: bool,
    pub fg_launcher_override: bool,
}

impl Default for UiCfg {
    fn default() -> Self {
        Self {
            console: "series-x".into(),
            stream_budget: "default".into(),
            skip_intro: false,
            display_mode: "borderless".into(),
            custom_cache_dir: String::new(),
            extra_env: Vec::new(),
            hardware_profile: String::new(),
            mfg_unlocker: false,
            fg_launcher_override: false,
        }
    }
}

pub fn ui_config(root: &Path) -> UiCfg {
    for name in [
        "larpcity-ui-config.json",
        "rx6750gre-ui-config.json",
        "rtx4060-ui-config.json",
    ] {
        let Ok(text) = fs::read_to_string(root.join(name)) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        let s = |k: &str, d: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or(d).to_string();
        let b = |k: &str, d: bool| v.get(k).and_then(|x| x.as_bool()).unwrap_or(d);
        let mut extra_env = Vec::new();
        if let Some(obj) = v.get("extra_env").and_then(|x| x.as_object()) {
            for (k, val) in obj {
                if let Some(val) = val.as_str() {
                    extra_env.push((k.clone(), val.to_string()));
                }
            }
        }
        let console = match s("console", "series-x").as_str() {
            "series-s" => "series-s".to_string(),
            _ => "series-x".to_string(),
        };
        return UiCfg {
            console,
            stream_budget: s("stream_budget", "default"),
            skip_intro: b("skip_intro", false),
            display_mode: s("display_mode", "borderless"),
            custom_cache_dir: s("custom_cache_dir", ""),
            extra_env,
            hardware_profile: s("hardware_profile", ""),
            mfg_unlocker: b("mfg_unlocker", false),
            fg_launcher_override: b("fg_launcher_override", false),
        };
    }
    UiCfg::default()
}

pub fn cache_dir_of(root: &Path, cfg: &UiCfg) -> PathBuf {
    let custom = cfg.custom_cache_dir.trim();
    let p = PathBuf::from(custom);
    if !custom.is_empty() && p.is_dir() {
        p
    } else {
        root.join("cache")
    }
}

pub fn build_launch_env(
    root: &Path,
    cfg: &UiCfg,
    game_dir: &Path,
    isolate_save: bool,
) -> Vec<(String, String)> {
    let bin = root.join("bin");
    let cache = cache_dir_of(root, cfg);
    let data_root = if isolate_save {
        isolate::online_data_root(root)
    } else {
        root.join("data")
    };
    let is_nv = cfg.hardware_profile.eq_ignore_ascii_case("nvidia_rtx4060");
    let display = match cfg.display_mode.as_str() {
        "fullscreen_1k" | "borderless" => "borderless",
        other => other,
    };

    let mut env = Vec::new();
    let mut put = |k: &str, v: String| env.push((k.to_string(), v));
    put("NO_COLOR", "1".into());
    put("LARP_GAME_DIR", game_dir.display().to_string());
    put("LARP_CACHE_DIR", cache.display().to_string());
    put("LARP_DATA_DIR", data_root.display().to_string());
    put("LARP_DLSS_PATH", bin.join("dlss").display().to_string());
    put("LARP_FSR_PATH", bin.join("fsr").display().to_string());
    if bin.join("dittosr").is_dir() {
        put("LARP_DITTOSR_PATH", bin.join("dittosr").display().to_string());
    }
    put("LARP_DS_TRIGGERS", "1".into());
    put("LARP_PROMPTS", "auto".into());
    put("LARP_TRAINER", "1".into());
    put("LARP_DISPLAY_MODE", display.to_string());
    if cfg.skip_intro {
        put("LARP_SKIP_INTRO", "1".into());
    }
    let controls = root.join("controls.ini");
    if controls.is_file() {
        put("LARP_CONTROLS_INI", controls.display().to_string());
    }
    if is_nv && cfg.fg_launcher_override && cfg.mfg_unlocker {
        put("LARP_MFG_UNLOCKER", "1".into());
    }
    for (k, v) in &cfg.extra_env {
        let k = k.trim();
        let v = v.trim();
        if !k.to_ascii_uppercase().starts_with("LARP_") || v.is_empty() {
            continue;
        }
        // 启用单机/联机独立存档时，保护 LARP_DATA_DIR 不被启动器额外环境变量篡改回 data\。
        if isolate_save && k.eq_ignore_ascii_case("LARP_DATA_DIR") {
            continue;
        }
        if let Some(slot) = env.iter_mut().find(|(kk, _)| kk == k) {
            slot.1 = v.to_string();
        } else {
            env.push((k.to_string(), v.to_string()));
        }
    }
    env
}

pub fn read_trim(p: &Path) -> String {
    fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default()
}

fn ini_game(root: &Path) -> Option<PathBuf> {
    for name in ["settings.ini", "vodka.ini", "launcher.ini"] {
        let Ok(text) = fs::read_to_string(root.join(name)) else { continue };
        for line in text.lines() {
            if !line.to_ascii_lowercase().contains("game") || !line.contains('=') {
                continue;
            }
            let Some((_, val)) = line.split_once('=') else { continue };
            let v = val.trim().trim_matches(|c| matches!(c, '"' | '\''));
            if v.is_empty() {
                continue;
            }
            let p = PathBuf::from(v);
            if p.join(GAME_EXE).is_file() {
                return Some(p.join(GAME_EXE));
            }
            if p.is_file() && p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(GAME_EXE)) {
                return Some(p);
            }
        }
    }
    None
}

pub fn find_game(root: &Path, saved: &str) -> Option<PathBuf> {
    if !saved.is_empty() {
        let p = PathBuf::from(saved);
        if p.is_file() {
            return Some(p);
        }
    }
    let mut cands = Vec::new();
    let recorded = read_trim(&root.join("game-dir.txt"));
    if !recorded.is_empty() {
        let p = PathBuf::from(&recorded);
        cands.push(p.clone());
        cands.push(p.join(GAME_EXE));
    }
    if let Some(p) = ini_game(root) {
        cands.push(p);
    }
    for up in 0..=2 {
        if let Some(b) = root.ancestors().nth(up) {
            cands.push(b.join(GAME_EXE));
            cands.push(b.join("Game").join(GAME_EXE));
            cands.push(b.join("game").join(GAME_EXE));
            if let Ok(rd) = fs::read_dir(b) {
                for entry in rd.flatten() {
                    let sub = entry.path();
                    if sub.is_dir() && sub.join(GAME_EXE).is_file() {
                        cands.push(sub.join(GAME_EXE));
                    }
                }
            }
        }
    }
    cands.into_iter().find(|p| p.is_file())
}

pub fn detect_root() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if detect_host(dir).is_some() {
                return Some(dir.to_path_buf());
            }
            if let Some(parent) = dir.parent() {
                if detect_host(parent).is_some() {
                    return Some(parent.to_path_buf());
                }
            }
        }
    }
    for c in [
        r"D:\BaiduNetdiskDownload\GTA6.CYBERLEEK\Larp",
        r"C:\GTA6.CYBERLEEK\Larp",
        r"D:\GTA6.CYBERLEEK\Larp",
        r"D:\BaiduNetdiskDownload\GTA6.CYBERLEEK\VODKA",
    ] {
        let p = PathBuf::from(c);
        if detect_host(&p).is_some() {
            return Some(p);
        }
    }
    None
}

pub fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) else {
            return false;
        };
        let alive = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        let _ = CloseHandle(h);
        alive
    }
}

static PROC_CACHE: OnceLock<Mutex<(Instant, String)>> = OnceLock::new();

pub fn invalidate_proc_cache() {
    let cache = PROC_CACHE.get_or_init(|| Mutex::new((Instant::now(), String::new())));
    if let Ok(mut g) = cache.lock() {
        *g = (Instant::now() - Duration::from_secs(60), String::new());
    }
}

pub fn proc_list() -> String {
    let cache = PROC_CACHE.get_or_init(|| Mutex::new((Instant::now(), String::new())));
    if let Ok(g) = cache.lock() {
        if !g.1.is_empty() && g.0.elapsed() < Duration::from_secs(4) {
            return g.1.clone();
        }
    }
    let text = Command::new("tasklist")
        .args(["/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase())
        .unwrap_or_default();
    if let Ok(mut g) = cache.lock() {
        *g = (Instant::now(), text.clone());
    }
    text
}

pub fn is_host_running(host: Host) -> bool {
    proc_list().contains(&format!("\"{}\"", host.process()))
}

pub fn any_host_running() -> Option<Host> {
    [Host::Larp, Host::Vodka]
        .into_iter()
        .find(|h| is_host_running(*h))
}

pub fn note_host_running(host: Host, running: bool) {
    let cache = PROC_CACHE.get_or_init(|| Mutex::new((Instant::now(), String::new())));
    if let Ok(mut g) = cache.lock() {
        let token = format!("\"{}\",", host.process());
        if running {
            if !g.1.contains(&token) {
                g.1.push_str(&token);
            }
        } else {
            g.1 = g.1.replace(&token, "");
        }
        g.0 = Instant::now();
    }
}

pub fn scan_local_server_addrs() -> Vec<String> {
    let tl = Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq sixm-server.exe", "/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let Ok(o) = tl else { return Vec::new() };
    let mut pids = Vec::new();
    for line in String::from_utf8_lossy(&o.stdout).lines() {
        let cols: Vec<&str> = line.split("\",\"").collect();
        if cols.len() > 1 {
            let pid = cols[1].trim_matches('"').to_string();
            if !pid.is_empty() && pid.chars().all(|c| c.is_ascii_digit()) {
                pids.push(pid);
            }
        }
    }
    if pids.is_empty() {
        return Vec::new();
    }
    let Ok(ns) = Command::new("netstat")
        .args(["-ano", "-p", "UDP"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return Vec::new();
    };
    let lan = sixm_pro_core::lan_beacon::primary_lan_ipv4().map(|ip| ip.to_string());
    let mut found = Vec::new();
    for line in String::from_utf8_lossy(&ns.stdout).lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        let pid_col = cols.last().copied().unwrap_or("");
        if !pids.iter().any(|p| p == pid_col) {
            continue;
        }
        let Some((_, port)) = cols[1].rsplit_once(':') else { continue };
        if port == "30121" || !port.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        for host in ["127.0.0.1", lan.as_deref().unwrap_or("")] {
            if host.is_empty() {
                continue;
            }
            let addr = format!("{host}:{port}");
            if !found.contains(&addr) {
                found.push(addr);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_uses_isolated_online_data_dir_and_shared_cache() {
        let root = std::env::temp_dir().join("sixm_pro_runner_test");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        let cfg = UiCfg {
            extra_env: vec![
                ("LARP_DATA_DIR".into(), "C:\\BadOverride".into()),
                ("LARP_ALIAS_SHARE".into(), "0".into()),
            ],
            ..UiCfg::default()
        };
        let env_iso = build_launch_env(&root, &cfg, &root, true);
        fn get_env<'a>(env: &'a [(String, String)], k: &str) -> Option<&'a str> {
            env.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.as_str())
        }
        assert_eq!(get_env(&env_iso, "LARP_CACHE_DIR").unwrap(), root.join("cache").to_string_lossy());
        assert_eq!(get_env(&env_iso, "LARP_DATA_DIR").unwrap(), root.join("data-online").to_string_lossy());
        assert_eq!(get_env(&env_iso, "LARP_ALIAS_SHARE").unwrap(), "0");

        let env_sp = build_launch_env(&root, &cfg, &root, false);
        assert_eq!(get_env(&env_sp, "LARP_DATA_DIR").unwrap(), "C:\\BadOverride");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pid_alive_checks_self() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(999_999));
    }
}
