//! 宿主探测、游戏本体定位、环境变量复刻、进程检测与无黑框游戏拉起。

use crate::isolate;
use serde::Serialize;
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SiblingHost {
    pub label: String,
    pub host: String,
    pub path: String,
}

/// 扫描同级目录与常见游戏层位置，返回全部可用宿主（如 Larp / LarpNeo / VODKA）以供一键切换。
pub fn scan_sibling_hosts(current_root: &Path) -> Vec<SiblingHost> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(parent) = current_root.parent() {
        if let Ok(rd) = fs::read_dir(parent) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                }
            }
        }
    }
    for fixed in [
        r"D:\BaiduNetdiskDownload\GTA6.CYBERLEEK\VODKA",
        r"D:\BaiduNetdiskDownload\GTA6.CYBERLEEK\Larp",
        r"D:\BaiduNetdiskDownload\GTA6.CYBERLEEK\LarpNeo",
    ] {
        let p = PathBuf::from(fixed);
        if !dirs.iter().any(|d| d == &p) {
            dirs.push(p);
        }
    }
    let mut out = Vec::new();
    let mut seen = Vec::new();
    for d in dirs {
        if let Some(h) = detect_host(&d) {
            let key = d.display().to_string().to_ascii_lowercase();
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            let name = d
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(h.label())
                .to_string();
            out.push(SiblingHost {
                label: format!("{name} ({})", h.label()),
                host: h.label().to_string(),
                path: d.display().to_string(),
            });
        }
    }
    out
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
    pub card_budget: String,
    pub skip_intro: bool,
    pub display_mode: String,
    pub custom_cache_dir: String,
    pub extra_env: Vec<(String, String)>,
    pub hardware_profile: String,
    pub mfg_unlocker: bool,
    pub fg_launcher_override: bool,
    pub source_label: String,
}

impl Default for UiCfg {
    fn default() -> Self {
        Self {
            console: "series-x".into(),
            stream_budget: "default".into(),
            card_budget: "default".into(),
            skip_intro: false,
            display_mode: "borderless".into(),
            custom_cache_dir: String::new(),
            extra_env: Vec::new(),
            hardware_profile: String::new(),
            mfg_unlocker: false,
            fg_launcher_override: false,
            source_label: String::new(),
        }
    }
}

fn json_positive_budget(v: &Value) -> Option<String> {
    if let Some(n) = v.as_u64() {
        return (n > 0).then(|| n.to_string());
    }
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) && t.parse::<u64>().ok().is_some_and(|n| n > 0) {
            return Some(t.to_string());
        }
    }
    None
}

fn push_extra_env_if_absent(extra_env: &mut Vec<(String, String)>, k: &str, v: &str) {
    let k = k.trim();
    let v = v.trim();
    if k.is_empty() || v.is_empty() {
        return;
    }
    if !extra_env.iter().any(|(ek, _)| ek.eq_ignore_ascii_case(k)) {
        extra_env.push((k.to_string(), v.to_string()));
    }
}

fn parse_options_ini(root: &Path, cfg: &mut UiCfg) -> bool {
    let Ok(text) = fs::read_to_string(root.join("options.ini")) else {
        return false;
    };
    let mut read_any = false;
    for line in text.lines() {
        let stripped = line.split([';', '#']).next().unwrap_or("").trim();
        if stripped.is_empty() {
            continue;
        }
        let Some((k, v)) = stripped.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().trim_matches(|c| matches!(c, '"' | '\'')).trim();
        match key.as_str() {
            "stream_budget" => {
                if !val.is_empty()
                    && !val.eq_ignore_ascii_case("default")
                    && val.chars().all(|c| c.is_ascii_digit())
                    && cfg.stream_budget.eq_ignore_ascii_case("default")
                {
                    cfg.stream_budget = val.to_string();
                }
                read_any = true;
            }
            "card_budget" => {
                if !val.is_empty()
                    && !val.eq_ignore_ascii_case("default")
                    && val.chars().all(|c| c.is_ascii_digit())
                    && cfg.card_budget.eq_ignore_ascii_case("default")
                {
                    cfg.card_budget = val.to_string();
                }
                read_any = true;
            }
            "fsr_fg_version" => {
                if !val.is_empty() && !val.eq_ignore_ascii_case("default") {
                    push_extra_env_if_absent(&mut cfg.extra_env, "LARP_FSR_FG_VERSION", val);
                }
                read_any = true;
            }
            "frame_rate" => {
                read_any = true;
            }
            _ => {}
        }
    }
    read_any
}

fn parse_user_env(root: &Path, cfg: &mut UiCfg) -> bool {
    let Ok(text) = fs::read_to_string(root.join("user.env")) else {
        return false;
    };
    let mut merged_any = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches(|c| matches!(c, '"' | '\'')).trim();
        if key.to_ascii_uppercase().starts_with("LARP_") && !val.is_empty() {
            push_extra_env_if_absent(&mut cfg.extra_env, key, val);
            merged_any = true;
        }
    }
    merged_any
}

pub fn is_script_launcher(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
}

fn parse_vodka_launcher_config(root: &Path, cfg: &mut UiCfg) -> bool {
    let Ok(text) = fs::read_to_string(root.join("launcher-config.json")) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    if let Some(launch) = v.get("launch") {
        if let Some(c) = launch.get("console").and_then(Value::as_str) {
            cfg.console = if c.eq_ignore_ascii_case("series-s") {
                "series-s".into()
            } else {
                "series-x".into()
            };
        }
        if let Some(skip) = launch.get("skipIntro").and_then(Value::as_bool) {
            cfg.skip_intro = skip;
        }
        if let Some(sb) = launch.get("streamBudget").and_then(json_positive_budget) {
            cfg.stream_budget = sb;
        }
        if let Some(cb) = launch.get("cardBudget").and_then(json_positive_budget) {
            cfg.card_budget = cb;
        }
        if let Some(mb) = launch.get("keptMipsMb").and_then(Value::as_u64) {
            push_extra_env_if_absent(&mut cfg.extra_env, "LARP_KEPT_MIPS_MB", &mb.to_string());
        }
        if let Some(res) = launch.get("resolution").and_then(Value::as_str) {
            let r = res.trim();
            if !r.is_empty() && !r.eq_ignore_ascii_case("default") {
                push_extra_env_if_absent(&mut cfg.extra_env, "LARP_RESOLUTION", r);
            }
        }
        if let Some(mb) = launch.get("mipBias") {
            if let Some(s) = mb.as_str() {
                let s = s.trim();
                if !s.is_empty() && !s.eq_ignore_ascii_case("default") {
                    push_extra_env_if_absent(&mut cfg.extra_env, "LARP_MIP_BIAS", s);
                }
            } else if let Some(n) = mb.as_f64() {
                push_extra_env_if_absent(&mut cfg.extra_env, "LARP_MIP_BIAS", &format!("{n}"));
            }
        }
        if let Some(rt) = launch.get("rt").and_then(Value::as_str) {
            let r = rt.trim();
            if !r.is_empty() && !r.eq_ignore_ascii_case("default") {
                push_extra_env_if_absent(&mut cfg.extra_env, "LARP_RT", r);
            }
        }
        if let Some(workers) = launch.get("subrenderWorkers").and_then(Value::as_u64) {
            if workers > 0 {
                push_extra_env_if_absent(
                    &mut cfg.extra_env,
                    "LARP_SUBRENDER_WORKERS",
                    &workers.to_string(),
                );
            }
        }
        if let Some(ac) = launch.get("asyncCompute").and_then(Value::as_bool) {
            push_extra_env_if_absent(
                &mut cfg.extra_env,
                "LARP_ASYNC_COMPUTE",
                if ac { "1" } else { "0" },
            );
        }
        if let Some(tear) = launch.get("allowTearing").and_then(Value::as_bool) {
            push_extra_env_if_absent(
                &mut cfg.extra_env,
                "LARP_NO_TEARING",
                if tear { "0" } else { "1" },
            );
        }
        if let Some(vs) = launch.get("vsync").and_then(Value::as_bool) {
            push_extra_env_if_absent(&mut cfg.extra_env, "LARP_VSYNC", if vs { "1" } else { "0" });
        }
    }
    if cfg.custom_cache_dir.trim().is_empty() {
        if let Some(cd) = v
            .get("paths")
            .and_then(|p| p.get("cacheDir"))
            .and_then(Value::as_str)
        {
            if !cd.trim().is_empty() && Path::new(cd.trim()).is_dir() {
                cfg.custom_cache_dir = cd.trim().to_string();
            }
        }
    }
    true
}

pub fn ui_config(root: &Path) -> UiCfg {
    let mut cfg = UiCfg::default();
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
        cfg = UiCfg {
            console,
            stream_budget: s("stream_budget", "default"),
            card_budget: s("card_budget", "default"),
            skip_intro: b("skip_intro", false),
            display_mode: s("display_mode", "borderless"),
            custom_cache_dir: s("custom_cache_dir", ""),
            extra_env,
            hardware_profile: s("hardware_profile", ""),
            mfg_unlocker: b("mfg_unlocker", false),
            fg_launcher_override: b("fg_launcher_override", false),
            source_label: name.to_string(),
        };
        break;
    }

    let has_vodka_cfg = parse_vodka_launcher_config(root, &mut cfg);
    if cfg.source_label.is_empty() && has_vodka_cfg {
        cfg.source_label = "launcher-config.json".to_string();
    }

    let has_options = parse_options_ini(root, &mut cfg);
    if cfg.source_label.is_empty() && has_options {
        cfg.source_label = "options.ini".to_string();
    }

    let has_user_env = parse_user_env(root, &mut cfg);
    if has_user_env {
        if cfg.source_label.is_empty() {
            cfg.source_label = "user.env".to_string();
        } else if cfg.source_label == "options.ini" {
            cfg.source_label = "options.ini + user.env".to_string();
        }
    }

    cfg
}

pub fn cache_dir_with_override(root: &Path, cfg: &UiCfg, override_dir: &str) -> PathBuf {
    let ov = override_dir.trim();
    if !ov.is_empty() && Path::new(ov).is_dir() {
        return PathBuf::from(ov);
    }
    cache_dir_of(root, cfg)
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

#[cfg(test)]
pub fn build_launch_env(
    root: &Path,
    cfg: &UiCfg,
    game_dir: &Path,
    isolate_save: bool,
) -> Vec<(String, String)> {
    build_launch_env_with_cache(root, cfg, game_dir, isolate_save, "")
}

pub fn build_launch_env_with_cache(
    root: &Path,
    cfg: &UiCfg,
    game_dir: &Path,
    isolate_save: bool,
    custom_cache_dir: &str,
) -> Vec<(String, String)> {
    let bin = root.join("bin");
    let cache = cache_dir_with_override(root, cfg, custom_cache_dir);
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
    let dlss_dir = if root.join("dlss").is_dir() {
        root.join("dlss")
    } else {
        bin.join("dlss")
    };
    let fsr_dir = if root.join("fsr").is_dir() {
        root.join("fsr")
    } else {
        bin.join("fsr")
    };
    put("LARP_DLSS_PATH", dlss_dir.display().to_string());
    put("LARP_FSR_PATH", fsr_dir.display().to_string());
    if root.join("xess").is_dir() {
        put("LARP_XESS_PATH", root.join("xess").display().to_string());
    } else if bin.join("xess").is_dir() {
        put("LARP_XESS_PATH", bin.join("xess").display().to_string());
    }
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
        r"D:\BaiduNetdiskDownload\GTA6.CYBERLEEK\VODKA",
        r"C:\GTA6.CYBERLEEK\VODKA",
        r"D:\GTA6.CYBERLEEK\VODKA",
        r"D:\BaiduNetdiskDownload\GTA6.CYBERLEEK\Larp",
        r"C:\GTA6.CYBERLEEK\Larp",
        r"D:\GTA6.CYBERLEEK\Larp",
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

pub fn parse_host_pids_from_csv(csv: &str) -> Vec<(Host, u32)> {
    let mut out = Vec::new();
    for line in csv.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cols: Vec<&str> = trimmed.split("\",\"").collect();
        if cols.len() < 2 {
            continue;
        }
        let proc_name = cols[0].trim_matches('"').to_ascii_lowercase();
        let pid_str = cols[1].trim_matches('"').trim();
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid == 0 {
            continue;
        }
        let host = if proc_name == Host::Vodka.process() {
            Some(Host::Vodka)
        } else if proc_name == Host::Larp.process() {
            Some(Host::Larp)
        } else {
            None
        };
        if let Some(h) = host {
            if !out.iter().any(|(_, existing)| *existing == pid) {
                out.push((h, pid));
            }
        }
    }
    out
}

pub fn running_host_pids() -> Vec<(Host, u32)> {
    invalidate_proc_cache();
    parse_host_pids_from_csv(&proc_list())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CloseGameResult {
    pub found: usize,
    pub closed_gracefully: usize,
    pub force_killed: usize,
}

/// 先发送 `taskkill /PID`（等价 `WM_CLOSE`，不带 `/F`）让宿主与游戏存档工作线程把最新进度落盘退出；超时未退的进程再用 `/F /T` 兜底清理。
pub fn graceful_close_hosts(own_pid: Option<u32>, wait_timeout: Duration) -> CloseGameResult {
    let mut pids: Vec<u32> = running_host_pids().into_iter().map(|(_, p)| p).collect();
    if let Some(pid) = own_pid {
        if pid != 0 && !pids.contains(&pid) && pid_alive(pid) {
            pids.push(pid);
        }
    }
    if pids.is_empty() {
        return CloseGameResult::default();
    }

    for &pid in &pids {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }

    let deadline = Instant::now() + wait_timeout;
    loop {
        if pids.iter().all(|&p| !pid_alive(p)) || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    let mut closed_gracefully = 0;
    let mut force_killed = 0;
    let mut survivors = Vec::new();
    for &pid in &pids {
        if pid_alive(pid) {
            survivors.push(pid);
        } else {
            closed_gracefully += 1;
        }
    }

    for pid in survivors {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F", "/T"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let force_deadline = Instant::now() + Duration::from_secs(2);
        while pid_alive(pid) && Instant::now() < force_deadline {
            std::thread::sleep(Duration::from_millis(150));
        }
        force_killed += 1;
    }

    invalidate_proc_cache();
    CloseGameResult {
        found: pids.len(),
        closed_gracefully,
        force_killed,
    }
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

    #[test]
    fn ui_config_reads_options_ini_and_user_env_without_breaking_online_isolation() {
        let root = std::env::temp_dir().join("sixm_pro_runner_opts_env_test");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(
            root.join("options.ini"),
            "; comment\nframe_rate = 60\nstream_budget = 2500\nfsr_fg_version = 3.1\n",
        )
        .unwrap();
        fs::write(
            root.join("user.env"),
            "# user overrides\nLARP_ALIAS_SHARE=0\nLARP_DATA_DIR=\"C:\\SneakyData\"\n",
        )
        .unwrap();

        let cfg = ui_config(&root);
        assert_eq!(cfg.source_label, "options.ini + user.env");
        assert_eq!(cfg.stream_budget, "2500");
        assert!(cfg.extra_env.iter().any(|(k, v)| k == "LARP_FSR_FG_VERSION" && v == "3.1"));
        assert!(cfg.extra_env.iter().any(|(k, v)| k == "LARP_ALIAS_SHARE" && v == "0"));

        let env_iso = build_launch_env(&root, &cfg, &root, true);
        let data_val = env_iso
            .iter()
            .find(|(k, _)| k == "LARP_DATA_DIR")
            .map(|(_, v)| v.as_str())
            .unwrap();
        assert_eq!(data_val, root.join("data-online").to_string_lossy());
        assert!(is_script_launcher(Path::new("C:\\Game\\series-x.cmd")));
        assert!(!is_script_launcher(Path::new("C:\\Game\\LarpCity-Launcher.exe")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn launcher_config_and_custom_cache_override_work() {
        let root = std::env::temp_dir().join("sixm_pro_runner_vodka_cache_test");
        let _ = fs::remove_dir_all(&root);
        let shared = root.join("shared_cache");
        fs::create_dir_all(&shared).unwrap();
        fs::create_dir_all(root.join("fsr")).unwrap();
        fs::create_dir_all(root.join("xess")).unwrap();
        fs::write(
            root.join("launcher-config.json"),
            r#"{"launch":{"console":"series-s","skipIntro":true,"streamBudget":2400,"cardBudget":7200,"keptMipsMb":0,"rt":"hardware","subrenderWorkers":6,"allowTearing":false,"resolution":"1920x1080","mipBias":"auto","asyncCompute":true}}"#,
        )
        .unwrap();
        let cfg = ui_config(&root);
        assert_eq!(cfg.console, "series-s");
        assert!(cfg.skip_intro);
        assert_eq!(cfg.stream_budget, "2400");
        assert_eq!(cfg.card_budget, "7200");
        assert_eq!(cfg.source_label, "launcher-config.json");
        let env = build_launch_env_with_cache(&root, &cfg, &root, true, &shared.display().to_string());
        let find = |key: &str| env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        assert_eq!(find("LARP_CACHE_DIR"), Some(shared.display().to_string().as_str()));
        assert_eq!(find("LARP_FSR_PATH"), Some(root.join("fsr").display().to_string().as_str()));
        assert_eq!(find("LARP_XESS_PATH"), Some(root.join("xess").display().to_string().as_str()));
        assert_eq!(find("LARP_MIP_BIAS"), Some("auto"));
        assert_eq!(find("LARP_RESOLUTION"), Some("1920x1080"));
        assert_eq!(find("LARP_ASYNC_COMPUTE"), Some("1"));
        assert_eq!(find("LARP_KEPT_MIPS_MB"), Some("0"));
        assert_eq!(find("LARP_RT"), Some("hardware"));
        assert_eq!(find("LARP_SUBRENDER_WORKERS"), Some("6"));
        assert_eq!(find("LARP_NO_TEARING"), Some("1"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_host_pids_from_csv_extracts_vodka_and_larp() {
        let csv = "\"svchost.exe\",\"1024\",\"Services\",\"0\",\"12,000 K\"\n\
                   \"vodka.exe\",\"24680\",\"Console\",\"1\",\"4,200,000 K\"\n\
                   \"larp.exe\",\"13579\",\"Console\",\"1\",\"3,100,000 K\"\n\
                   \"vodka.exe\",\"24680\",\"Console\",\"1\",\"4,200,000 K\"\n";
        let pids = parse_host_pids_from_csv(csv);
        assert_eq!(pids, vec![(Host::Vodka, 24680), (Host::Larp, 13579)]);
    }
}
