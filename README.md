# BeBot

跨聊天平台（Web 内置对话 / Telegram / QQ OneBot 11）的陪伴型智能伙伴——有性格、有记忆、能自然调用工具，以**单二进制 + 单 SQLite 文件**部署，内嵌简洁的控制面板。

## 核心特点

- **三层记忆体系**：人物档案（支持跨平台身份合并）、群梗库、话题线索；热路径低延迟检索，冷路径后台异步提炼，且支持在面板中查看、编辑与删除。
- **自然工具与主动提醒**：联网搜索、生图、定时提醒（带会话隔离），由模型按语境自主触发。
- **多模型与多协议**：支持 OpenAI（Responses / Chat Completions）、Anthropic、Gemini 协议，可按角色分别绑定主聊天、记忆提炼与生图模型并配置回退策略。
- **群聊克制策略**：支持按群/渠道配置参与模式、黑白名单、免打扰、冷却与轻量语义插话门控。
- **轻量单文件架构**：Rust 后端内嵌 React 控制面板，单管理员密码鉴权，支持在线导出 `.db` 备份 / `.bebot` 完整迁移包（含媒体）及重启自动恢复。

## 昨日群聊漫画与历史回溯

在「灵魂与能力」中编辑定时任务，选择触达会话，设为每天 `00:01`，将「聊天上下文」改为「昨日全天 · 智能总结」。例如：

> 选出昨天最有意思的一次互动，画成四格漫画，保留铺垫和反转，最后配一句猫猫的吐槽。不要画出账号或联系方式。

- 旧任务默认「不预载」，需手动切换。正式任务按**计划触发时间**计算服务端本地昨日 `[昨日 00:00, 今日 00:00)`，延迟运行不改变日期。手动「立即试跑」按当前时间计算，**会真实投递**。仅覆盖 BeBot 当时收到并保存的消息，按入库时间筛选，不补拉平台历史。
- 默认只读取目标会话。管理员可将目标设为 Web，再明确勾选最多 10 个来源群；只汇总所选群，不包含 Web 自身。普通聊天不能通过工具指定其他会话。需开启「聊天记录回溯」及来源会话的工具权限；绘图另需启用生图并配置模型。
- `search_chat_history` 可按时间、关键词和发言人分页查原文；`summarize_chat_history` 可按目的回顾一个时段。两者不改动记忆提炼进度。预载任务先准备摘要，再由主聊天模型组织回复，后续只允许调用生图。选中历史会交给配置的模型处理；消息下展开「聊天总结覆盖范围」可查看条数、分段、未解析图片数和时间范围。
- 大段历史按模型预算切分、分层归并，超窗时缩小分块。成功的纯文本分块可在内存复用 15 分钟，最多 64 份。单次总结上限 2 万条、16 MiB 文本、64 次分段及归并尝试。超限、权限不足或摘要失败会报错，不发送残缺日报；确实没有记录时不生成图片。

## 部署方式

### 方式一：Docker Compose（推荐）

```bash
git clone https://github.com/zxzxovo/bebot.git
cd bebot
docker compose up -d --build
```

默认监听 `3000` 端口，数据库与媒体持久化在 `./data`。首次访问 `http://<服务器IP>:3000` 设置管理员密码即可使用。

> 如需对接宿主机上的 NapCat / OneBot 11，可取消 `docker-compose.yml` 中的 `extra_hosts` 注释，在面板中使用 `host.docker.internal`。

### 方式二：Linux 一键安装脚本 + systemd

脚本会自动创建 `bebot` 系统用户、初始化 `/etc/bebot/bebot.env`、持久化目录 `/var/lib/bebot` 并注册开机自启的 `systemd` 服务：

```bash
# 1) 一键从 GitHub Releases 下载最新 Linux 二进制并注册服务
curl -fsSL https://raw.githubusercontent.com/zxzxovo/bebot/main/deploy/install.sh | sudo bash

# 2) 或指定版本下载安装
curl -fsSL https://raw.githubusercontent.com/zxzxovo/bebot/main/deploy/install.sh | sudo bash -s -- --version v0.1.5

# 3) 或在源码目录编译并安装（需本机已安装 bun 与 rust/cargo）
sudo bash deploy/install.sh --from-source

# 4) 或安装已编译好的本地二进制
sudo bash deploy/install.sh --binary ./be_bot
```

常用运维命令：

```bash
systemctl status bebot
journalctl -u bebot -f
sudo bash deploy/install.sh --uninstall   # 卸载服务与二进制（保留 /var/lib/bebot 数据）
```

### 方式三：单二进制直接运行

在 [GitHub Releases](https://github.com/zxzxovo/bebot/releases) 下载对应平台（Linux amd64/arm64、macOS arm64/amd64、Windows amd64）的预编译二进制，或本地构建后直接运行（推送 `v*` 标签会自动触发 [release.yml](.github/workflows/release.yml) 构建发布）：

```bash
BEBOT_HOST=0.0.0.0 BEBOT_PORT=3000 BEBOT_DB_PATH=./data/bebot.db ./be_bot
```

## 环境变量与维护

参见 [.env.example](.env.example)：

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `BEBOT_HOST` | `127.0.0.1` | 监听地址（容器或外网访问设为 `0.0.0.0`，建议前置 Nginx / Caddy 反代并启用 HTTPS） |
| `BEBOT_PORT` | `3000` | 监听端口 |
| `BEBOT_DB_PATH` | `data/bebot.db` | SQLite 数据库路径；同目录自动存放 `media/` 与 `logs/` |
| `BEBOT_ADMIN_PASSWORD` | 空 | 可选，仅首次启动数据库为空时预置管理员密码 |
| `RUST_LOG` | `info,be_bot=debug` | 日志级别 |

**忘记管理员密码**：直接在服务器上执行（重置后所有旧会话失效）：

```bash
# systemd 部署
sudo -u bebot BEBOT_DB_PATH=/var/lib/bebot/bebot.db /usr/local/bin/bebot reset-admin-password '<新密码>'

# Docker 部署
docker compose exec bebot bebot reset-admin-password '<新密码>'
```

**备份与跨服务器迁移**：登录面板进入「系统 → 备份与迁移」，可下载单库备份（`.db`）或含媒体的完整迁移包（`.bebot`）；在新服务器上传校验并确认后，重启服务即可完成冷启动恢复。

## 本地开发

依赖：Rust（Edition 2024）、[Bun](https://bun.sh/)。

```bash
# Windows
.\run-debug.ps1

# Linux / macOS
./run-debug.sh
```

脚本会检测变更，自动构建 `web/dist` 并编译启动 Rust 服务（默认 `http://127.0.0.1:3000`）。

常用验证命令：

```bash
# 前端检查与构建
cd web && bun install && bun run lint && bun run build && bun test

# 后端测试（同时验证 ts-rs 类型导出）
cargo test
```

## 开源协议

基于 [MIT License](LICENSE) 开源。
