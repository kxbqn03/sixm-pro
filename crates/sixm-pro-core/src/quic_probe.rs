//! UDP QUIC 真连通握手探针：发送 1200B QUIC GREASE Initial 包并测量真实回包 RTT。

use serde::Serialize;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, Serialize)]
pub struct QuicProbeResult {
    pub ok: bool,
    pub avg_ms: Option<u32>,
    pub min_ms: Option<u32>,
    pub max_ms: Option<u32>,
    pub replies: u8,
    pub attempts: u8,
    pub resolved_ip: String,
    pub is_fake_ip: bool,
    pub detail: String,
}

/// 构造 1200 字节 QUIC Initial 包（版本号 0x0A0A0A0A），用于触发服务端 Version Negotiation 回包。
pub fn build_grease_initial_packet() -> [u8; 1200] {
    let mut pkt = [0u8; 1200];
    pkt[0] = 0xC0;
    pkt[1] = 0x0A;
    pkt[2] = 0x0A;
    pkt[3] = 0x0A;
    pkt[4] = 0x0A;
    pkt[5] = 8;
    for i in 0..8 {
        pkt[6 + i] = 0x11 + i as u8;
    }
    pkt[14] = 8;
    for i in 0..8 {
        pkt[15 + i] = 0x21 + i as u8;
    }
    pkt
}

pub fn is_clash_fake_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 198 && (o[1] == 18 || o[1] == 19)
        }
        IpAddr::V6(_) => false,
    }
}

pub fn resolve_socket_addr(addr: &str) -> Result<(SocketAddr, bool), String> {
    let addrs: Vec<SocketAddr> = addr
        .trim()
        .to_socket_addrs()
        .map_err(|e| format!("解析 {addr} 失败：{e}"))?
        .collect();
    if let Some(sa) = addrs.iter().find(|s| s.is_ipv4()).copied() {
        return Ok((sa, is_clash_fake_ip(sa.ip())));
    }
    if let Some(sa) = addrs.into_iter().next() {
        return Ok((sa, is_clash_fake_ip(sa.ip())));
    }
    Err(format!("未能解析出 {addr} 的有效 IP"))
}

pub fn probe_quic_udp(addr: &str, attempts: u8, timeout_ms: u64) -> QuicProbeResult {
    let attempts = attempts.clamp(1, 5);
    let (sa, is_fake_ip) = match resolve_socket_addr(addr) {
        Ok(v) => v,
        Err(e) => {
            return QuicProbeResult {
                attempts,
                detail: e,
                ..Default::default()
            };
        }
    };
    let resolved_ip = sa.ip().to_string();
    if is_fake_ip {
        return QuicProbeResult {
            ok: false,
            attempts,
            resolved_ip: resolved_ip.clone(),
            is_fake_ip: true,
            detail: format!("被本机代理 Fake-IP ({resolved_ip}) 劫持，请将域名加 DIRECT 或关闭 TUN"),
            ..Default::default()
        };
    }

    let bind_addr = if sa.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let Ok(sock) = UdpSocket::bind(bind_addr) else {
        return QuicProbeResult {
            attempts,
            resolved_ip,
            detail: "本地 UDP Socket 绑定失败".into(),
            ..Default::default()
        };
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(timeout_ms.max(200))));
    let _ = sock.set_write_timeout(Some(Duration::from_millis(timeout_ms.max(200))));
    let pkt = build_grease_initial_packet();
    let mut buf = [0u8; 2048];
    let mut rtts: Vec<u32> = Vec::new();

    for i in 0..attempts {
        let start = Instant::now();
        if sock.send_to(&pkt, sa).is_ok() {
            if let Ok((n, _)) = sock.recv_from(&mut buf) {
                if n > 0 {
                    rtts.push(start.elapsed().as_millis().max(1) as u32);
                }
            }
        }
        if i + 1 < attempts {
            std::thread::sleep(Duration::from_millis(60));
        }
    }

    if rtts.is_empty() {
        return QuicProbeResult {
            ok: false,
            attempts,
            resolved_ip: resolved_ip.clone(),
            detail: format!("向 {resolved_ip}:{} 发包 {attempts} 次均超时（请检查专服、frpc 或端口对齐）", sa.port()),
            ..Default::default()
        };
    }

    let replies = rtts.len() as u8;
    let sum: u32 = rtts.iter().sum();
    let avg = (sum / rtts.len() as u32).max(1);
    let min = *rtts.iter().min().unwrap_or(&avg);
    let max = *rtts.iter().max().unwrap_or(&avg);
    QuicProbeResult {
        ok: true,
        avg_ms: Some(avg),
        min_ms: Some(min),
        max_ms: Some(max),
        replies,
        attempts,
        resolved_ip,
        is_fake_ip: false,
        detail: format!("QUIC 握手正常 · {replies}/{attempts} 回包 · 均 {avg}ms (最小 {min} / 最大 {max})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grease_packet_and_loopback_probe_work() {
        let pkt = build_grease_initial_packet();
        assert_eq!(pkt.len(), 1200);
        assert_eq!(pkt[0], 0xC0);
        assert_eq!(&pkt[1..5], &[0x0A, 0x0A, 0x0A, 0x0A]);

        assert!(is_clash_fake_ip("198.18.0.29".parse().unwrap()));
        assert!(!is_clash_fake_ip("82.157.204.254".parse().unwrap()));

        let srv = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = srv.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 2048];
            for _ in 0..2 {
                if let Ok((_, peer)) = srv.recv_from(&mut buf) {
                    let _ = srv.send_to(&[0xE5, 0, 0, 0, 0], peer);
                }
            }
        });
        let res = probe_quic_udp(&addr.to_string(), 2, 800);
        handle.join().unwrap();
        assert!(res.ok);
        assert_eq!(res.replies, 2);
        assert!(res.avg_ms.is_some());
    }
}
