//! 房间地址、直连链接、密码参数与邀请文案统一处理。

pub const DEFAULT_PORT: u16 = 30120;

/// 解析用户输入：支持 `IP:端口 [密码]`、仅端口 `30120`、`connect ...`、`/join ...`、
/// `sixm://join/host:port?pw=...` 或 `sixm://host:port/?pw=...`。
pub fn parse_room_target(input: &str) -> Result<(String, Option<String>), String> {
    let mut raw = input.trim();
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
    let addr_raw = it.next().ok_or("请填写 IP:端口，或直接填端口号")?;
    let addr_raw = addr_raw.trim_matches(|c| matches!(c, '"' | '\'' | '“' | '”'));
    let mut password = it
        .next()
        .map(|p| p.trim_matches(|c| matches!(c, '"' | '\'')).to_string())
        .filter(|p| !p.is_empty());

    let mut addr = addr_raw.trim().trim_end_matches('/').to_string();
    for scheme in ["sixm://join/", "sixm://", "http://", "https://"] {
        if addr.len() >= scheme.len() && addr[..scheme.len()].eq_ignore_ascii_case(scheme) {
            addr = addr[scheme.len()..].to_string();
            break;
        }
    }
    if let Some((before_q, query)) = addr.split_once('?') {
        if password.is_none() {
            for pair in query.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    if k.eq_ignore_ascii_case("pw") || k.eq_ignore_ascii_case("password") {
                        let decoded = percent_decode(v);
                        if !decoded.is_empty() {
                            password = Some(decoded);
                        }
                    }
                }
            }
        }
        addr = before_q.trim_end_matches('/').to_string();
    }
    let addr = addr.replace("%3A", ":").replace("%3a", ":");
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
    Ok((addr, password))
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

/// 生成带说明的快捷邀请文案（兼容客户端一键粘贴）。
pub fn build_invite_text(name: &str, addr: &str, password: Option<&str>, version: &str) -> String {
    let title = if name.trim().is_empty() { "SixM Pro 联机房间" } else { name.trim() };
    let pw = password.map(str::trim).filter(|s| !s.is_empty());
    let connect_cmd = match pw {
        Some(p) => format!("connect {addr} {p}"),
        None => format!("connect {addr}"),
    };
    format!(
        "【{title}】\n地址：{addr}\n密码：{}\n版本：{version}\n\n在 SixM Pro 客户端直接粘贴下方整行或地址即可加入：\n{connect_cmd}",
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
        assert!(parse_room_target("bad!host:30120").is_err());
        assert!(parse_room_target("1.2.3.4:0").is_err());
    }

    #[test]
    fn builds_clean_invite_and_link() {
        let link = build_room_link("1.2.3.4:9809", Some("a b"));
        assert_eq!(link, "sixm://1.2.3.4:9809/?pw=a%20b");
        let txt = build_invite_text("老哥黑车房", "1.2.3.4:9809", Some("666"), "v1.0.0");
        assert!(txt.contains("connect 1.2.3.4:9809 666"));
    }
}
