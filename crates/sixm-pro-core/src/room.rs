//! 房间地址、统一多路链接、密码参数与邀请文案处理。

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 30120;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EtSpec {
    pub name: String,
    pub secret: String,
    pub port: u16,
}

impl EtSpec {
    pub fn encode(&self) -> String {
        let port = if self.port == 0 { DEFAULT_PORT } else { self.port };
        format!("{}:{}:{}", self.name.trim(), self.secret.trim(), port)
    }

    pub fn parse_triple(raw: &str) -> Option<Self> {
        let parts: Vec<&str> = raw.trim().split(':').collect();
        if parts.len() < 2 {
            return None;
        }
        let name = parts[0].trim();
        let secret = parts[1].trim();
        let port = parts
            .get(2)
            .and_then(|p| p.trim().parse::<u16>().ok())
            .filter(|&p| p > 0)
            .unwrap_or(DEFAULT_PORT);
        if name.len() < 4 || secret.len() < 4 {
            return None;
        }
        if !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || !secret
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return None;
        }
        Some(Self {
            name: name.to_string(),
            secret: secret.to_string(),
            port,
        })
    }

    pub fn parse_lcet1(raw: &str) -> Option<Self> {
        let rest = raw.trim().strip_prefix("LCET1-")?;
        let parts: Vec<&str> = rest.split('-').collect();
        if parts.len() < 2 {
            return None;
        }
        let port = if parts.len() >= 3 {
            parts[2]
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .unwrap_or(DEFAULT_PORT)
        } else {
            DEFAULT_PORT
        };
        let name = parts[0].trim();
        let secret = parts[1].trim();
        if name.len() < 4 || secret.len() < 4 {
            return None;
        }
        Some(Self {
            name: name.to_string(),
            secret: secret.to_string(),
            port,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomSpec {
    pub primary: Option<String>,
    pub lan: Option<String>,
    pub et: Option<EtSpec>,
    pub password: Option<String>,
    pub seed: Option<String>,
    pub seed_url: Option<String>,
}

impl RoomSpec {
    pub fn is_multipath(&self) -> bool {
        self.et.is_some() || (self.primary.is_some() && self.lan.is_some())
    }
}

fn normalize_host_port(addr_in: &str) -> Result<String, String> {
    let addr = addr_in.replace("%3A", ":").replace("%3a", ":");
    let addr = if !addr.is_empty() && addr.chars().all(|c| c.is_ascii_digit()) {
        format!("127.0.0.1:{addr}")
    } else if addr.starts_with('[') {
        if let Some((_, p)) = addr.rsplit_once("]:") {
            if p.parse::<u16>().is_ok_and(|n| n > 0) {
                addr
            } else {
                return Err(format!("`{addr}` 端口无效"));
            }
        } else {
            format!("{addr}:{DEFAULT_PORT}")
        }
    } else if let Some((_, p)) = addr.rsplit_once(':') {
        if p.parse::<u16>().is_ok_and(|n| n > 0) {
            addr
        } else {
            return Err(format!("`{addr}` 里的端口无效"));
        }
    } else {
        format!("{addr}:{DEFAULT_PORT}")
    };

    let valid = addr.len() <= 260
        && addr
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c))
        && addr
            .rsplit_once(':')
            .is_some_and(|(h, p)| !h.is_empty() && p.parse::<u16>().is_ok_and(|n| n > 0));
    if !valid {
        return Err(format!("`{addr}` 不是有效的 host:port"));
    }
    Ok(addr)
}

fn strip_prefix_tokens(input: &str) -> (&str, Option<String>) {
    let mut raw = input
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .trim_matches(|c| matches!(c, '`' | '"' | '\''))
        .trim();
    for prefix in [
        "mod sixm connect ",
        "MOD SIXM CONNECT ",
        "/connect ",
        "connect ",
        "/join ",
        "join ",
    ] {
        if raw.len() >= prefix.len() && raw[..prefix.len()].eq_ignore_ascii_case(prefix) {
            raw = raw[prefix.len()..].trim();
            break;
        }
    }
    let mut it = raw.split_whitespace();
    let first = it
        .next()
        .unwrap_or("")
        .trim_matches(|c| matches!(c, '"' | '\'' | '“' | '”' | '`'));
    let pw = it
        .next()
        .map(|p| p.trim_matches(|c| matches!(c, '"' | '\'')).to_string())
        .filter(|p| !p.is_empty());
    (first, pw)
}

/// 完整解析统一 `sixm://` 多路链接、纯 P2P 口令及传统直连地址。
pub fn parse_room_spec(input: &str) -> Result<RoomSpec, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("请填写房间地址、sixm:// 链接或纯端口号".into());
    }
    if let Some(et) = EtSpec::parse_lcet1(trimmed) {
        return Ok(RoomSpec {
            primary: None,
            lan: None,
            et: Some(et),
            password: None,
            seed: None,
            seed_url: None,
        });
    }

    let (addr_raw, mut password) = strip_prefix_tokens(trimmed);
    if addr_raw.is_empty() {
        return Err("请填写 IP:端口，或直接填端口号".into());
    }
    if let Some(et) = EtSpec::parse_lcet1(addr_raw) {
        return Ok(RoomSpec {
            primary: None,
            lan: None,
            et: Some(et),
            password,
            seed: None,
            seed_url: None,
        });
    }

    let low = addr_raw.to_ascii_lowercase();
    let is_p2p_only = low.starts_with("sixm://p2p/");
    let mut body = addr_raw.trim().trim_end_matches('/');
    for scheme in ["sixm://join/", "sixm://p2p/", "sixm://", "http://", "https://"] {
        if body.len() >= scheme.len() && body[..scheme.len()].eq_ignore_ascii_case(scheme) {
            body = &body[scheme.len()..];
            break;
        }
    }

    let (before_q, query) = match body.split_once('?') {
        Some((a, q)) => (a.trim_end_matches('/'), Some(q)),
        None => (body.trim_end_matches('/'), None),
    };

    let mut lan: Option<String> = None;
    let mut et: Option<EtSpec> = None;
    let mut seed: Option<String> = None;
    let mut seed_url: Option<String> = None;
    if let Some(q) = query {
        for pair in q.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            let decoded = percent_decode(v);
            if decoded.is_empty() {
                continue;
            }
            if k.eq_ignore_ascii_case("pw") || k.eq_ignore_ascii_case("password") {
                if password.is_none() {
                    password = Some(decoded);
                }
            } else if k.eq_ignore_ascii_case("lan") {
                if let Ok(n) = normalize_host_port(&decoded) {
                    lan = Some(n);
                }
            } else if k.eq_ignore_ascii_case("et") {
                if et.is_none() {
                    et = EtSpec::parse_triple(&decoded);
                }
            } else if k.eq_ignore_ascii_case("seed") {
                seed = Some(decoded);
            } else if k.eq_ignore_ascii_case("seed_url") {
                if decoded.starts_with("http://") || decoded.starts_with("https://") {
                    seed_url = Some(decoded);
                }
            }
        }
    }

    if is_p2p_only {
        let parsed_et = et
            .or_else(|| EtSpec::parse_triple(&percent_decode(before_q)))
            .ok_or_else(|| "P2P 链接格式无效（期望 sixm://p2p/网络名:密钥:端口）".to_string())?;
        return Ok(RoomSpec {
            primary: None,
            lan,
            et: Some(parsed_et),
            password,
            seed,
            seed_url,
        });
    }

    let primary = normalize_host_port(before_q)?;
    Ok(RoomSpec {
        primary: Some(primary),
        lan,
        et,
        password,
        seed,
        seed_url,
    })
}

/// 解析用户输入：支持 `IP:端口 [密码]`、仅端口 `30120`、`connect ...`、`/join ...`、
/// `sixm://join/host:port?pw=...`。
pub fn parse_room_target(input: &str) -> Result<(String, Option<String>), String> {
    let spec = parse_room_spec(input)?;
    if let Some(addr) = spec.primary.or(spec.lan) {
        return Ok((addr, spec.password));
    }
    if let Some(et) = spec.et {
        return Ok((format!("127.0.0.1:{}", et.port), spec.password));
    }
    Err("未能解析出有效连接地址".into())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 生成 `sixm://` 房间直连链接。
pub fn build_room_link(addr: &str, password: Option<&str>) -> String {
    let pw = password.map(str::trim).filter(|s| !s.is_empty());
    match pw {
        Some(p) => format!("sixm://{}/?pw={}", addr.trim(), percent_encode(p)),
        None => format!("sixm://{}", addr.trim()),
    }
}

/// 生成统一多路专属链接（将公网穿透地址、局域网地址与 EasyTier P2P 打包为一条 `sixm://` 链接）。
pub fn build_unified_room_link(
    public_addr: Option<&str>,
    lan_addr: Option<&str>,
    et: Option<&EtSpec>,
    password: Option<&str>,
) -> String {
    build_unified_room_link_with_seed(public_addr, lan_addr, et, password, None, None)
}

pub fn build_unified_room_link_with_seed(
    public_addr: Option<&str>,
    lan_addr: Option<&str>,
    et: Option<&EtSpec>,
    password: Option<&str>,
    seed: Option<&str>,
    seed_url: Option<&str>,
) -> String {
    let pub_clean = public_addr.map(str::trim).filter(|s| !s.is_empty());
    let lan_clean = lan_addr.map(str::trim).filter(|s| !s.is_empty());
    let pw_clean = password.map(str::trim).filter(|s| !s.is_empty());
    let seed_clean = seed.map(str::trim).filter(|s| !s.is_empty());
    let seed_url_clean = seed_url
        .map(str::trim)
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"));

    let mut params: Vec<String> = Vec::new();
    let base = if let Some(pub_a) = pub_clean {
        if let Some(lan_a) = lan_clean {
            if lan_a != pub_a {
                params.push(format!("lan={}", percent_encode(lan_a)));
            }
        }
        if let Some(et_s) = et {
            params.push(format!("et={}", percent_encode(&et_s.encode())));
        }
        format!("sixm://join/{pub_a}")
    } else if let Some(et_s) = et {
        if let Some(lan_a) = lan_clean {
            params.push(format!("lan={}", percent_encode(lan_a)));
        }
        format!("sixm://p2p/{}", et_s.encode())
    } else {
        let lan_a = lan_clean.unwrap_or("127.0.0.1:30120");
        format!("sixm://join/{lan_a}")
    };

    if let Some(pw) = pw_clean {
        params.push(format!("pw={}", percent_encode(pw)));
    }
    if let Some(sd) = seed_clean {
        params.push(format!("seed={}", percent_encode(sd)));
    }
    if let Some(su) = seed_url_clean {
        params.push(format!("seed_url={}", percent_encode(su)));
    }
    if params.is_empty() {
        base
    } else {
        format!("{base}?{}", params.join("&"))
    }
}

/// 生成带说明的快捷邀请文案（优先使用统一多路专属链接，兼容客户端与游戏内 INSERT 直连）。
pub fn build_invite_text(name: &str, addr: &str, password: Option<&str>, version: &str) -> String {
    build_unified_invite_text(name, addr, None, None, password, version)
}

pub fn build_unified_invite_text(
    name: &str,
    primary_addr: &str,
    lan_addr: Option<&str>,
    et: Option<&EtSpec>,
    password: Option<&str>,
    version: &str,
) -> String {
    build_unified_invite_text_with_seed(name, primary_addr, lan_addr, et, password, None, None, version)
}

#[allow(clippy::too_many_arguments)]
pub fn build_unified_invite_text_with_seed(
    name: &str,
    primary_addr: &str,
    lan_addr: Option<&str>,
    et: Option<&EtSpec>,
    password: Option<&str>,
    seed: Option<&str>,
    seed_url: Option<&str>,
    version: &str,
) -> String {
    let title = if name.trim().is_empty() { "SixM Pro 联机房间" } else { name.trim() };
    let pw = password.map(str::trim).filter(|s| !s.is_empty());
    let pub_opt = (!primary_addr.trim().is_empty()).then_some(primary_addr.trim());
    let unified = build_unified_room_link_with_seed(pub_opt, lan_addr, et, pw, seed, seed_url);
    let route_desc = match (pub_opt.is_some(), et.is_some(), lan_addr.is_some()) {
        (true, true, _) => "支持 P2P 直连 / 穿透 / 内网自动择优无感热切",
        (false, true, _) => "EasyTier P2P 直连（低延迟免中转）",
        _ => "直连 / 局域网兼容",
    };
    format!(
        "【{title}】\n地址：{primary_addr}\n模式：{route_desc}\n密码：{}\n版本：{version}\n\n复制到 SixM Pro 客户端或游戏内按 INSERT 直接粘贴：\n{unified}",
        pw.unwrap_or("无密码")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_various_room_inputs_and_passwords() {
        assert_eq!(parse_room_target("30120").unwrap(), ("127.0.0.1:30120".into(), None));
        assert_eq!(
            parse_room_target("connect gz.3.frp.one:35917 secret123").unwrap(),
            ("gz.3.frp.one:35917".into(), Some("secret123".into()))
        );
        assert_eq!(
            parse_room_target("sixm://1.2.3.4:9809/?pw=hello%20world").unwrap(),
            ("1.2.3.4:9809".into(), Some("hello world".into()))
        );
        assert_eq!(
            parse_room_target("sixm://join/bj.2.frp.one%3A35917?fp=abcd").unwrap(),
            ("bj.2.frp.one:35917".into(), None)
        );
    }

    #[test]
    fn builds_and_parses_unified_multipath_and_p2p_links() {
        let et = EtSpec {
            name: "sixma1b2c3".into(),
            secret: "k9x2p4m8z1".into(),
            port: 9809,
        };
        let link = build_unified_room_link(
            Some("bj.2.frp.one:35917"),
            Some("192.168.10.105:9809"),
            Some(&et),
            Some("vip888"),
        );
        assert!(link.starts_with("sixm://join/bj.2.frp.one:35917?"));
        let spec = parse_room_spec(&link).unwrap();
        assert!(spec.is_multipath());
        assert_eq!(spec.primary.as_deref(), Some("bj.2.frp.one:35917"));
        assert_eq!(spec.lan.as_deref(), Some("192.168.10.105:9809"));
        assert_eq!(spec.et.as_ref(), Some(&et));
        assert_eq!(spec.password.as_deref(), Some("vip888"));

        let p2p_only = build_unified_room_link(None, Some("192.168.10.105:9809"), Some(&et), None);
        assert!(p2p_only.starts_with("sixm://p2p/sixma1b2c3:k9x2p4m8z1:9809"));
        let p2p_spec = parse_room_spec(&p2p_only).unwrap();
        assert_eq!(p2p_spec.primary, None);
        assert_eq!(p2p_spec.lan.as_deref(), Some("192.168.10.105:9809"));
        assert_eq!(p2p_spec.et.as_ref(), Some(&et));
        assert!(parse_room_target("bad!host:30120").is_err());
        assert!(parse_room_target("1.2.3.4:0").is_err());
    }

    #[test]
    fn builds_clean_invite_and_link() {
        let link = build_room_link("1.2.3.4:9809", Some("a b"));
        assert_eq!(link, "sixm://1.2.3.4:9809/?pw=a%20b");
        let txt = build_invite_text("老哥黑车房", "1.2.3.4:9809", Some("666"), "v1.4.0");
        assert!(txt.contains("sixm://join/1.2.3.4:9809?pw=666"));
    }

    #[test]
    fn seed_and_seed_url_roundtrip() {
        let link = build_unified_room_link_with_seed(
            Some("bj.2.frp.one:35917"),
            Some("192.168.10.105:30120"),
            None,
            None,
            Some("a1b2c3d4e5f6"),
            Some("http://bj.2.frp.one:30122"),
        );
        let parsed = parse_room_spec(&link).unwrap();
        assert_eq!(parsed.seed.as_deref(), Some("a1b2c3d4e5f6"));
        assert_eq!(parsed.seed_url.as_deref(), Some("http://bj.2.frp.one:30122"));
    }
}
