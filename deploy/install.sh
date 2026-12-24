#!/usr/bin/env bash
set -euo pipefail

# BeBot Linux 安装脚本（支持：本地二进制 / 源码编译 / GitHub Release 下载 + systemd 注册）
#
# 用法示例：
#   curl -fsSL https://raw.githubusercontent.com/zxzxovo/bebot/main/deploy/install.sh | sudo bash
#   sudo bash deploy/install.sh --version v0.1.2           # 从 GitHub Releases 下载指定版本
#   sudo bash deploy/install.sh --from-source              # 仓库目录内从源码构建并安装
#   sudo bash deploy/install.sh --binary ./be_bot          # 安装已构建好的二进制
#   sudo bash deploy/install.sh --uninstall                # 卸载服务与二进制（保留数据目录）

INSTALL_BIN="/var/lib/bebot/bin/bebot"
SYMLINK_BIN="/usr/local/bin/bebot"
SERVICE_FILE="/etc/systemd/system/bebot.service"
ENV_DIR="/etc/bebot"
ENV_FILE="${ENV_DIR}/bebot.env"
DATA_DIR="/var/lib/bebot"
SERVICE_USER="bebot"
DEFAULT_REPO="zxzxovo/bebot"

BINARY_PATH=""
FROM_SOURCE=0
UNINSTALL=0
REPO="${BEBOT_REPO:-}"
VERSION="${BEBOT_VERSION:-latest}"
HOST="${BEBOT_HOST:-0.0.0.0}"
PORT="${BEBOT_PORT:-3000}"

usage() {
  cat <<'EOF'
BeBot Linux 安装与 systemd 注册脚本

选项:
  --binary <path>     安装指定的已编译二进制文件
  --from-source       在当前仓库目录使用 bun + cargo 编译 release 二进制后安装
  --repo <owner/repo> 指定 GitHub 仓库（默认 zxzxovo/bebot，也可用环境变量 BEBOT_REPO）
  --version <tag>     指定 Release 版本（默认 latest，例如 v0.1.2）
  --host <addr>       首次初始化写入的监听地址（默认 0.0.0.0）
  --port <port>       首次初始化写入的监听端口（默认 3000）
  --uninstall         停止并移除 systemd 服务与二进制（保留 /var/lib/bebot 数据）
  -h, --help          显示帮助
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --binary)
      BINARY_PATH="${2:-}"
      shift 2
      ;;
    --from-source)
      FROM_SOURCE=1
      shift
      ;;
    --repo)
      REPO="${2:-}"
      shift 2
      ;;
    --version)
      VERSION="${2:-latest}"
      shift 2
      ;;
    --host)
      HOST="${2:-0.0.0.0}"
      shift 2
      ;;
    --port)
      PORT="${2:-3000}"
      shift 2
      ;;
    --uninstall)
      UNINSTALL=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "未知参数: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ "${EUID}" -ne 0 ]]; then
  echo "请使用 root 或 sudo 运行此脚本。" >&2
  exit 1
fi

if [[ "${UNINSTALL}" -eq 1 ]]; then
  if command -v systemctl >/dev/null 2>&1; then
    systemctl disable --now bebot 2>/dev/null || true
  fi
  rm -f "${SERVICE_FILE}" "${INSTALL_BIN}" "${SYMLINK_BIN}"
  if command -v systemctl >/dev/null 2>&1; then
    systemctl daemon-reload
  fi
  echo "已卸载 BeBot 服务与二进制 (${INSTALL_BIN})。"
  echo "数据目录 ${DATA_DIR} 与配置目录 ${ENV_DIR} 已保留，如需彻底清理请手动删除。"
  exit 0
fi

SCRIPT_DIR=""
REPO_ROOT=""
if [[ -n "${BASH_SOURCE[0]:-}" && -f "${BASH_SOURCE[0]}" ]]; then
  SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
  REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
fi
TMP_DIR="$(mktemp -d)"
cleanup() {
  rm -rf "${TMP_DIR}"
}
trap cleanup EXIT

detect_arch() {
  case "$(uname -m)" in
    x86_64|amd64) echo "amd64" ;;
    aarch64|arm64) echo "arm64" ;;
    *)
      echo "不支持的 CPU 架构: $(uname -m)" >&2
      exit 1
      ;;
  esac
}

download_release_binary() {
  local repo="$1"
  local arch asset url target
  arch="$(detect_arch)"
  asset="bebot-linux-${arch}"
  if [[ "${VERSION}" == "latest" ]]; then
    url="https://github.com/${repo}/releases/latest/download/${asset}"
  else
    url="https://github.com/${repo}/releases/download/${VERSION}/${asset}"
  fi
  target="${TMP_DIR}/${asset}"
  echo "==> 下载 ${url}" >&2
  curl -fsSL -o "${target}" "${url}"
  chmod +x "${target}"
  echo "${target}"
}

resolve_binary() {
  if [[ -n "${BINARY_PATH}" ]]; then
    if [[ ! -f "${BINARY_PATH}" ]]; then
      echo "找不到二进制文件: ${BINARY_PATH}" >&2
      exit 1
    fi
    echo "${BINARY_PATH}"
    return
  fi

  if [[ "${FROM_SOURCE}" -eq 0 && -n "${REPO}" ]]; then
    download_release_binary "${REPO}"
    return
  fi

  if [[ "${FROM_SOURCE}" -eq 1 || ( -n "${REPO_ROOT}" && -f "${REPO_ROOT}/Cargo.toml" && -f "${REPO_ROOT}/web/package.json" && "${VERSION}" == "latest" ) ]]; then
    if [[ -z "${REPO_ROOT}" || ! -f "${REPO_ROOT}/Cargo.toml" || ! -f "${REPO_ROOT}/web/package.json" ]]; then
      echo "未在仓库源码目录内，无法执行 --from-source。" >&2
      exit 1
    fi
    if ! command -v bun >/dev/null 2>&1; then
      echo "缺少 bun，无法构建前端。请先安装 bun 或使用 --binary / --version 从 Release 安装。" >&2
      exit 1
    fi
    if ! command -v cargo >/dev/null 2>&1; then
      echo "缺少 cargo，无法构建后端。请先安装 Rust 工具链或使用 --binary / --version 从 Release 安装。" >&2
      exit 1
    fi
    echo "==> 构建前端 (web/dist)" >&2
    (cd "${REPO_ROOT}/web" && bun install --frozen-lockfile && bun run build)
    echo "==> 构建后端 release 二进制" >&2
    (cd "${REPO_ROOT}" && cargo build --release --locked)
    echo "${REPO_ROOT}/target/release/be_bot"
    return
  fi

  download_release_binary "${DEFAULT_REPO}"
}

SRC_BIN="$(resolve_binary)"

echo "==> 创建系统用户与目录"
if ! id -u "${SERVICE_USER}" >/dev/null 2>&1; then
  useradd --system --home-dir "${DATA_DIR}" --shell /usr/sbin/nologin "${SERVICE_USER}"
fi
mkdir -p "${DATA_DIR}/bin" "${ENV_DIR}"
chown -R "${SERVICE_USER}:${SERVICE_USER}" "${DATA_DIR}"
chmod 750 "${DATA_DIR}"

if [[ ! -f "${ENV_FILE}" ]]; then
  cat >"${ENV_FILE}" <<EOF
BEBOT_HOST=${HOST}
BEBOT_PORT=${PORT}
BEBOT_DB_PATH=${DATA_DIR}/bebot.db
RUST_LOG=info,be_bot=info
# 仅首次启动数据库为空时生效：
# BEBOT_ADMIN_PASSWORD=
EOF
  chmod 600 "${ENV_FILE}"
  echo "==> 已生成环境配置 ${ENV_FILE}"
else
  echo "==> 保留已有环境配置 ${ENV_FILE}"
fi

echo "==> 安装二进制到 ${INSTALL_BIN}"
if command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet bebot 2>/dev/null; then
  systemctl stop bebot
fi
install -o "${SERVICE_USER}" -g "${SERVICE_USER}" -m 755 "${SRC_BIN}" "${INSTALL_BIN}"
ln -sf "${INSTALL_BIN}" "${SYMLINK_BIN}"

echo "==> 安装 systemd 服务 (${SERVICE_FILE})"
if [[ -f "${SCRIPT_DIR}/bebot.service" ]]; then
  install -m 644 "${SCRIPT_DIR}/bebot.service" "${SERVICE_FILE}"
else
  cat >"${SERVICE_FILE}" <<'EOF'
[Unit]
Description=BeBot Companion Bot Service
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=bebot
Group=bebot
WorkingDirectory=/var/lib/bebot
EnvironmentFile=-/etc/bebot/bebot.env
ExecStart=/var/lib/bebot/bin/bebot
Restart=always
RestartSec=3
TimeoutStopSec=15

NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/var/lib/bebot

[Install]
WantedBy=multi-user.target
EOF
  chmod 644 "${SERVICE_FILE}"
fi

if command -v systemctl >/dev/null 2>&1; then
  systemctl daemon-reload
  systemctl enable --now bebot
  echo
  echo "BeBot 已安装并启动。"
  echo "  控制面板: http://<服务器IP>:${PORT}"
  echo "  配置文件: ${ENV_FILE}"
  echo "  数据目录: ${DATA_DIR}"
  echo "  查看状态: systemctl status bebot"
  echo "  实时日志: journalctl -u bebot -f"
  echo "  重置密码: sudo -u ${SERVICE_USER} BEBOT_DB_PATH=${DATA_DIR}/bebot.db ${INSTALL_BIN} reset-admin-password '<新密码>'"
else
  echo "未检测到 systemd，已安装二进制到 ${INSTALL_BIN}。请手动启动服务。"
fi
