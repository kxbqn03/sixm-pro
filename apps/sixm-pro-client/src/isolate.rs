//! 单机 / 联机存档彻底隔离（`data-online\`）+ 自由模式保障 + SixM 客户端数据/键位/进房写入。

use sixm_pro_core::save_seed;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn larp_mods_root() -> PathBuf {
    if let Some(p) = std::env::var_os("SIXM_PRO_MODS_ROOT") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("LARP_DATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("larp")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("mods-data")
}

pub fn sixm_data_dir() -> PathBuf {
    larp_mods_root().join("sixm")
}

pub fn control_file(root: &Path) -> PathBuf {
    root.join("logs").join("sixm-control.txt")
}

pub fn online_data_root(root: &Path) -> PathBuf {
    root.join("data-online")
}

/// 从 `<root>\data\` 探测 8 位十六进制 Title ID（含 `saves` 或 `settings.ini`），找不到则回退 `7952987A`。
pub fn detect_title_id(root: &Path) -> String {
    let data = root.join("data");
    if let Ok(rd) = fs::read_dir(&data) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() && (p.join("saves").is_dir() || p.join("settings.ini").is_file()) {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    if !name.eq_ignore_ascii_case("temp") && !name.eq_ignore_ascii_case("storage") {
                        return name.to_string();
                    }
                }
            }
        }
    }
    "7952987A".to_string()
}

pub fn singleplayer_save_dir(root: &Path) -> PathBuf {
    let tid = detect_title_id(root);
    root.join("data").join(tid).join("saves")
}

pub fn online_save_dir(root: &Path) -> PathBuf {
    let tid = detect_title_id(root);
    online_data_root(root).join(tid).join("saves")
}

fn copy_settings_files(sp_title: &Path, online_title: &Path, overwrite: bool) -> Result<usize, String> {
    let mut copied = 0usize;
    let pairs = [
        (sp_title.join("settings.ini"), online_title.join("settings.ini")),
        (sp_title.join("menu_style.ini"), online_title.join("menu_style.ini")),
        (
            sp_title.join("storage").join("settings").join("settings.xml"),
            online_title.join("storage").join("settings").join("settings.xml"),
        ),
    ];
    for (src, dst) in pairs {
        if !src.is_file() {
            continue;
        }
        if dst.is_file() && !overwrite {
            continue;
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建目录 {} 失败：{e}", parent.display()))?;
        }
        fs::copy(&src, &dst).map_err(|e| format!("同步 {} 失败：{e}", dst.display()))?;
        copied += 1;
    }
    Ok(copied)
}

/// 初始化独立联机目录 `<root>\data-online\<title_id>\`（绝不复制单机 `saves\`）。
pub fn prepare_online_data(root: &Path) -> Result<String, String> {
    let tid = detect_title_id(root);
    let sp_title = root.join("data").join(&tid);
    let on_title = online_data_root(root).join(&tid);
    fs::create_dir_all(on_title.join("saves"))
        .map_err(|e| format!("创建联机存档目录失败：{e}"))?;
    fs::create_dir_all(on_title.join("storage").join("settings"))
        .map_err(|e| format!("创建联机设置目录失败：{e}"))?;
    let n = copy_settings_files(&sp_title, &on_title, false)?;
    Ok(if n > 0 {
        format!("已准备独立联机目录 data-online\\{tid}，首次迁移 {n} 项画质配置（单机存档未动）")
    } else {
        format!("独立联机目录 data-online\\{tid} 已就绪（单机存档受保护）")
    })
}

/// 强制将单机画质与界面配置覆盖同步到 `data-online`，绝不动任何存档。
pub fn sync_graphics_to_online(root: &Path) -> Result<String, String> {
    let tid = detect_title_id(root);
    let sp_title = root.join("data").join(&tid);
    let on_title = online_data_root(root).join(&tid);
    fs::create_dir_all(on_title.join("saves")).map_err(|e| e.to_string())?;
    let n = copy_settings_files(&sp_title, &on_title, true)?;
    Ok(if n > 0 {
        format!("已把单机 {n} 项画质/设置同步到联机目录（单机与联机存档均未改动）")
    } else {
        "单机目录里还没有找到 settings.ini / menu_style.ini，无可同步项".into()
    })
}

/// 清空联机存档（仅重置 `data-online\<tid>\saves`，绝对只读保护单机 `data\`）。
pub fn reset_online_save(root: &Path) -> Result<String, String> {
    let tid = detect_title_id(root);
    let saves = online_data_root(root).join(&tid).join("saves");
    if saves.exists() {
        fs::remove_dir_all(&saves).map_err(|e| format!("清空联机存档失败：{e}"))?;
    }
    fs::create_dir_all(&saves).map_err(|e| format!("重建联机存档目录失败：{e}"))?;
    let _ = fs::remove_file(online_data_root(root).join(&tid).join("seed-tag.txt"));
    Ok(format!("已清空联机独立存档 data-online\\{tid}\\saves（单机存档完好无损）"))
}

/// 将本地单机 `data\<tid>\saves` 只读克隆一份到 `data-online\<tid>\saves`（跳过剧情用）。
pub fn clone_sp_saves_to_online(root: &Path) -> Result<String, String> {
    let sp = singleplayer_save_dir(root);
    if !save_seed::saves_dir_has_files(&sp) {
        return Err("单机 saves 目录暂无可克隆的存档文件".into());
    }
    let (bytes, meta) = save_seed::pack_saves_dir_to_bytes(&sp)?;
    let dst = online_save_dir(root);
    let count = save_seed::extract_seed_zip_to_saves(&bytes, &dst)?;
    Ok(format!(
        "已从单机只读克隆 {count} 个存档文件到联机目录（#{} · 单机存档未动）",
        meta.tag
    ))
}

pub fn seed_online_from_zip(root: &Path, zip_bytes: &[u8]) -> Result<usize, String> {
    let dst = online_save_dir(root);
    save_seed::extract_seed_zip_to_saves(zip_bytes, &dst)
}

#[derive(Clone, Debug)]
pub struct LocalBackupResult {
    pub zip_path: PathBuf,
    pub file_count: usize,
    pub zip_bytes: u64,
    pub tag: String,
    pub pruned: usize,
}

/// 将当前激活存档目录（联机 `data-online` 或单机 `data`）原子打包为滚动 `.zip` 快照并保留最近 `max_keep` 份。
pub fn backup_save_dir_rolling(
    root: &Path,
    isolate_save: bool,
    max_keep: usize,
) -> Result<LocalBackupResult, String> {
    let src = if isolate_save {
        online_save_dir(root)
    } else {
        singleplayer_save_dir(root)
    };
    if !save_seed::saves_dir_has_files(&src) {
        return Err("当前存档目录暂无文件，已跳过本地快照".into());
    }
    let (bytes, meta) = save_seed::pack_saves_dir_to_bytes(&src)?;
    let backup_dir = root.join("save-backups");
    fs::create_dir_all(&backup_dir).map_err(|e| format!("建 save-backups 目录失败：{e}"))?;
    let prefix = if isolate_save { "online-save" } else { "sp-save" };
    let stamp = sixm_pro_core::epoch_millis_stamp().replace('.', "");
    let final_path = backup_dir.join(format!("{prefix}-{stamp}.zip"));
    let tmp_path = backup_dir.join(format!("{prefix}-{stamp}.zip.tmp"));
    fs::write(&tmp_path, &bytes).map_err(|e| format!("写本地快照失败：{e}"))?;
    if let Err(e) = fs::rename(&tmp_path, &final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("落盘本地快照失败：{e}"));
    }

    let keep = max_keep.max(1);
    let mut existing: Vec<PathBuf> = fs::read_dir(&backup_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&format!("{prefix}-")) && n.ends_with(".zip"))
        })
        .collect();
    existing.sort();
    let mut pruned = 0;
    if existing.len() > keep {
        let drop_n = existing.len() - keep;
        for old in existing.into_iter().take(drop_n) {
            if fs::remove_file(&old).is_ok() {
                pruned += 1;
            }
        }
    }

    Ok(LocalBackupResult {
        zip_path: final_path,
        file_count: meta.files,
        zip_bytes: meta.zip_bytes,
        tag: meta.tag,
        pruned,
    })
}

pub fn read_player_name() -> String {
    let p = sixm_data_dir().join("name.txt");
    fs::read_to_string(p)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub fn write_player_name(name: &str) -> Result<String, String> {
    let clean: String = name
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(24)
        .collect();
    if clean.is_empty() {
        return Err("联机昵称不能为空（请输入至少 1 个字符）".into());
    }
    let dir = sixm_data_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("建 {} 失败：{e}", dir.display()))?;
    fs::write(dir.join("name.txt"), &clean).map_err(|e| format!("写入 name.txt 失败：{e}"))?;
    Ok(clean)
}

pub fn read_or_derive_player_id(saved: &str) -> String {
    if let Some(k) = save_seed::sanitize_player_key(saved) {
        return k;
    }
    let id_file = sixm_data_dir().join("identity.key");
    if let Ok(bytes) = fs::read(&id_file) {
        if !bytes.is_empty() {
            let tag = save_seed::seed_tag(&bytes);
            return format!("p_{}", &tag[..10]);
        }
    }
    let stamp = sixm_pro_core::epoch_millis_stamp();
    let tag = save_seed::seed_tag(stamp.as_bytes());
    format!("p_{}", &tag[..10])
}

/// 若之前单机开启了 `larp_freemode/story.txt`，联机启动前临时备份移走，确保全员处于自由模式（zone 0）。
pub fn ensure_freemode_for_online() -> Option<String> {
    let fm_dir = larp_mods_root().join("larp_freemode");
    let story = fm_dir.join("story.txt");
    if !story.is_file() {
        return None;
    }
    let bak = fm_dir.join("story.txt.sp.bak");
    let _ = fs::remove_file(&bak);
    match fs::rename(&story, &bak) {
        Ok(_) => Some("检测到 story.txt 已自动切换为联机自由模式（备份为 story.txt.sp.bak，防剧情进度不一致）".into()),
        Err(_) => None,
    }
}

pub fn read_keys() -> (String, String) {
    let mut menu = "HOME".to_string();
    let mut console = "F8".to_string();
    let text = fs::read_to_string(sixm_data_dir().join("keys.txt")).unwrap_or_default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim().to_ascii_uppercase();
        if v.is_empty() {
            continue;
        }
        match k.trim() {
            "menu" => menu = if v == "END" { "HOME".to_string() } else { v },
            "console" => console = v,
            _ => {}
        }
    }
    (menu, console)
}

pub fn migrate_legacy_end_key_in(dir: &Path) -> Option<String> {
    let p = dir.join("keys.txt");
    let text = fs::read_to_string(&p).ok()?;
    let mut changed = false;
    let mut console = "F8".to_string();
    let mut ride = "H".to_string();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "menu" if val.eq_ignore_ascii_case("END") => changed = true,
            "console" if !val.is_empty() => console = val.to_ascii_uppercase(),
            "ride" if !val.is_empty() => ride = val.to_ascii_uppercase(),
            _ => {}
        }
    }
    if !changed {
        return None;
    }
    let _ = fs::write(&p, format!("menu=HOME\nconsole={console}\nride={ride}\n"));
    Some("已自动将旧版 menu=END 迁移至 HOME（释放 END 键给玩家雷达与实时延迟面板）".into())
}

pub fn migrate_legacy_end_key() -> Option<String> {
    migrate_legacy_end_key_in(&sixm_data_dir())
}

pub fn set_keys(menu: &str, console: &str) -> Result<(), String> {
    let dir = sixm_data_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("建 {} 失败：{e}", dir.display()))?;
    let p = dir.join("keys.txt");
    let old = fs::read_to_string(&p).unwrap_or_default();
    let ride = old
        .lines()
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == "ride")
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_else(|| "H".into());
    fs::write(&p, format!("menu={menu}\nconsole={console}\nride={ride}\n"))
        .map_err(|e| format!("写 keys.txt 失败：{e}"))?;
    Ok(())
}

pub fn write_pending_join(addr: &str) -> Result<PathBuf, String> {
    let dir = sixm_data_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("建 {} 失败：{e}", dir.display()))?;
    let p = dir.join("pending-join.txt");
    fs::write(&p, format!("connect {addr}\n")).map_err(|e| format!("写 pending-join 失败：{e}"))?;
    Ok(p)
}

pub fn append_control(root: &Path, addr: &str, password: Option<&str>) -> Result<(), String> {
    let path = control_file(root);
    if let Some(d) = path.parent() {
        fs::create_dir_all(d).map_err(|e| format!("建 logs 目录失败：{e}"))?;
    }
    let id = format!("sixm{}", sixm_pro_core::epoch_millis_stamp().replace('.', ""));
    let line = match password {
        Some(pw) => format!("{id} mod sixm connect {addr} {pw}\n"),
        None => format!("{id} mod sixm connect {addr}\n"),
    };
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("写控制文件失败：{e}"))?;
    f.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    f.flush().ok();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn online_isolation_copies_settings_without_touching_singleplayer_saves() {
        let root = std::env::temp_dir().join("sixm_pro_iso_test");
        let _ = fs::remove_dir_all(&root);
        let sp_saves = root.join("data").join("7952987A").join("saves").join("slot0");
        fs::create_dir_all(&sp_saves).unwrap();
        fs::write(sp_saves.join("save.dat"), b"singleplayer-progress").unwrap();
        fs::write(root.join("data").join("7952987A").join("settings.ini"), b"preset=high\n").unwrap();

        let msg = prepare_online_data(&root).unwrap();
        assert!(msg.contains("7952987A"), "{msg}");
        assert!(root.join("data-online").join("7952987A").join("settings.ini").is_file());
        assert!(
            !root
                .join("data-online")
                .join("7952987A")
                .join("saves")
                .join("slot0")
                .exists(),
            "联机目录绝不能混入单机存档"
        );

        let on_save = root.join("data-online").join("7952987A").join("saves").join("online.dat");
        fs::write(&on_save, b"online").unwrap();
        reset_online_save(&root).unwrap();
        assert!(!on_save.exists());
        assert!(sp_saves.join("save.dat").is_file(), "单机存档必须完好无损");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_keys_end_migrates_to_home_preserving_others() {
        let dir = std::env::temp_dir().join("sixm_pro_migrate_keys_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("keys.txt"), "menu=END\nconsole=F8\nride=K\n").unwrap();

        let note = migrate_legacy_end_key_in(&dir);
        assert!(note.is_some());
        let saved = fs::read_to_string(dir.join("keys.txt")).unwrap();
        assert_eq!(saved, "menu=HOME\nconsole=F8\nride=K\n");
        assert!(migrate_legacy_end_key_in(&dir).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_save_dir_rolling_creates_and_prunes_archives() {
        let root = std::env::temp_dir().join("sixm_pro_rolling_backup_test");
        let _ = fs::remove_dir_all(&root);
        let saves = root.join("data-online").join("7952987A").join("saves");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("slot1.dat"), b"online-clothes-and-cash").unwrap();

        let b1 = backup_save_dir_rolling(&root, true, 2).unwrap();
        assert!(b1.zip_path.is_file());
        assert_eq!(b1.file_count, 1);
        std::thread::sleep(std::time::Duration::from_millis(12));
        let b2 = backup_save_dir_rolling(&root, true, 2).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(12));
        let b3 = backup_save_dir_rolling(&root, true, 2).unwrap();
        assert!(b3.pruned >= 1);
        assert!(b2.zip_path.is_file() || b3.zip_path.is_file());

        let count = fs::read_dir(root.join("save-backups"))
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("zip"))
            .count();
        assert_eq!(count, 2);
        let _ = fs::remove_dir_all(&root);
    }
}
