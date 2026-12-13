# SixM Pro 系统架构与端口规范

## 端口矩阵
| 协议 / 端口 | 用途 | 进程 |
| --- | --- | --- |
| UDP `30120` (可改) | SixM QUIC 游戏数据包与语音主通道 | `sixm-server.exe` |
| TCP `127.0.0.1:30121` | 服务器控制面 JSON 行协议（仅本机回环） | `sixm-server.exe` <-> `SixM-Pro-Server.exe` |
| UDP `30126` | 局域网 / EasyTier / Radmin 自动发现广播 | `SixM-Pro-Server.exe` (ephemeral send) -> `SixM-Pro-Client.exe` (listen) |

## 单机与联机存档隔离机制
- `LARP_CACHE_DIR` -> `<root>\cache`（单机与联机共享，避免重编 6.4GB 着色器管线）
- `LARP_DATA_DIR` -> `<root>\data-online`（联机独立）或 `<root>\data`（关闭隔离时）
- 首次初始化 `data-online\<title_id>\` 时仅同步 `settings.ini`、`menu_style.ini`、`storage\settings\settings.xml`，绝不触碰或复制 `<root>\data\` 下的任何单机存档。
