#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

REBUILD=0
NO_OPEN=0
BUILD_ONLY=0
CLI_PORT=""
CLI_HOST=""

usage() {
  cat <<'EOF'
Usage: ./run-debug.sh [options]

Options:
  -r, --rebuild       Force rebuild frontend and backend
  -p, --port <port>   Override BEBOT_PORT (default: env or 3000)
  -H, --host <host>   Override BEBOT_HOST (default: env or 127.0.0.1)
  -n, --no-open       Do not automatically open the browser
  -b, --build-only    Only check/build without launching the server
  -h, --help          Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -r|--rebuild)
      REBUILD=1
      shift
      ;;
    -p|--port)
      [[ $# -ge 2 ]] || { echo "[BeBot] --port 需要一个端口号" >&2; exit 1; }
      CLI_PORT="$2"
      shift 2
      ;;
    -H|--host)
      [[ $# -ge 2 ]] || { echo "[BeBot] --host 需要一个地址" >&2; exit 1; }
      CLI_HOST="$2"
      shift 2
      ;;
    -n|--no-open)
      NO_OPEN=1
      shift
      ;;
    -b|--build-only)
      BUILD_ONLY=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "[BeBot] 未知参数: $1" >&2
      usage
      exit 1
      ;;
  esac
done

log() {
  printf '[BeBot] %s\n' "$*"
}

die() {
  printf '[BeBot] 错误: %s\n' "$*" >&2
  exit 1
}

require_cmd() {
  command -v "$1" >/dev/null 2>&1 || die "未找到命令 '$1'，请先安装并加入 PATH。"
}

# Load .env without overriding already-set environment variables
load_dotenv() {
  local env_file="$ROOT_DIR/.env"
  [[ -f "$env_file" ]] || return 0
  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line%$'\r'}"
    [[ -z "$line" || "$line" =~ ^[[:space:]]*# ]] && continue
    if [[ "$line" =~ ^[[:space:]]*(export[[:space:]]+)?([A-Za-z_][A-Za-z0-9_]*)=(.*)$ ]]; then
      local key="${BASH_REMATCH[2]}"
      local val="${BASH_REMATCH[3]}"
      if [[ -z "${!key+x}" ]]; then
        if [[ "$val" =~ ^\"(.*)\"$ ]]; then
          val="${BASH_REMATCH[1]}"
        elif [[ "$val" =~ ^\'(.*)\'$ ]]; then
          val="${BASH_REMATCH[1]}"
        fi
        export "$key=$val"
      fi
    fi
  done < "$env_file"
}

hash_stdin() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 | awk '{print $1}'
  else
    cksum | awk '{print $1 "-" $2}'
  fi
}

# Detect stat format once to avoid per-file forks (especially fast on Git Bash / MSYS2)
STAT_MODE=""
if stat -c '%n %s %Y' "$0" >/dev/null 2>&1; then
  STAT_MODE="gnu"
else
  STAT_MODE="bsd"
fi

compute_fingerprint() {
  local files=()
  local p
  for p in "$@"; do
    if [[ -d "$p" ]]; then
      while IFS= read -r f; do
        files+=("${f#./}")
      done < <(find "$p" -type f 2>/dev/null)
    elif [[ -f "$p" ]]; then
      files+=("${p#./}")
    fi
  done

  if [[ ${#files[@]} -eq 0 ]]; then
    echo "empty"
    return
  fi

  local sorted_files=()
  while IFS= read -r f; do
    sorted_files+=("$f")
  done < <(printf '%s\n' "${files[@]}" | LC_ALL=C sort)

  if [[ "$STAT_MODE" == "gnu" ]]; then
    printf '%s\0' "${sorted_files[@]}" | xargs -0 stat -c '%n %s %Y' | hash_stdin
  else
    printf '%s\0' "${sorted_files[@]}" | xargs -0 stat -f '%N %z %m' | hash_stdin
  fi
}

any_newer_than() {
  local target="$1"
  shift
  local p
  for p in "$@"; do
    if [[ -d "$p" ]]; then
      if [[ -n "$(find "$p" -type f -newer "$target" -print 2>/dev/null | head -n 1)" ]]; then
        return 0
      fi
    elif [[ -f "$p" && "$p" -nt "$target" ]]; then
      return 0
    fi
  done
  return 1
}

is_windows_bash() {
  case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) return 0 ;;
    *) return 1 ;;
  esac
}

stop_existing_instance() {
  local bin_path="$1"
  if is_windows_bash; then
    local win_bin
    win_bin="$(cygpath -w "$bin_path" 2>/dev/null || printf '%s' "$bin_path")"
    powershell.exe -NoLogo -NoProfile -Command "
      \$target = [System.IO.Path]::GetFullPath('$win_bin')
      Get-CimInstance Win32_Process -Filter \"Name='be_bot.exe'\" -ErrorAction SilentlyContinue |
        Where-Object { \$_.ExecutablePath -and ([System.IO.Path]::GetFullPath(\$_.ExecutablePath) -ieq \$target) } |
        ForEach-Object {
          Write-Host ('[BeBot] 停止旧的 debug 进程 (PID ' + \$_.ProcessId + ')...')
          Stop-Process -Id \$_.ProcessId -Force -ErrorAction SilentlyContinue
        }
    " 2>/dev/null || true
  else
    local pids
    pids="$(pgrep -f "^${bin_path}(\$|[[:space:]])" 2>/dev/null || true)"
    if [[ -n "$pids" ]]; then
      log "停止旧的 debug 进程 (PID: $(echo "$pids" | tr '\n' ' '))..."
      # shellcheck disable=SC2086
      kill $pids 2>/dev/null || true
      sleep 0.4
    fi
  fi
}

open_browser() {
  local url="$1"
  if is_windows_bash; then
    cmd.exe /c start "" "$url" >/dev/null 2>&1 || true
  elif [[ -n "${WSL_DISTRO_NAME:-}" ]] && command -v cmd.exe >/dev/null 2>&1; then
    cmd.exe /c start "" "$url" >/dev/null 2>&1 || true
  elif [[ "$(uname -s)" == "Darwin" ]]; then
    open "$url" >/dev/null 2>&1 || true
  elif command -v xdg-open >/dev/null 2>&1; then
    xdg-open "$url" >/dev/null 2>&1 || true
  fi
}

wait_and_open_browser() {
  local url="$1"
  local probe_url="${url%/}/api/auth/me"
  local i
  for ((i = 0; i < 60; i++)); do
    if command -v curl >/dev/null 2>&1; then
      if curl -fsS --max-time 1 "$probe_url" >/dev/null 2>&1; then
        open_browser "$url"
        return 0
      fi
    else
      sleep 1
      open_browser "$url"
      return 0
    fi
    sleep 0.25
  done
}

load_dotenv
require_cmd bun
require_cmd cargo

HOST="${CLI_HOST:-${BEBOT_HOST:-127.0.0.1}}"
PORT="${CLI_PORT:-${BEBOT_PORT:-3000}}"
export BEBOT_HOST="$HOST"
export BEBOT_PORT="$PORT"

if is_windows_bash; then
  BIN_PATH="$ROOT_DIR/target/debug/be_bot.exe"
else
  BIN_PATH="$ROOT_DIR/target/debug/be_bot"
fi

STAMP_DIR="$ROOT_DIR/target"
mkdir -p "$STAMP_DIR"
WEB_DEPS_STAMP="$STAMP_DIR/.bebot-web-deps.stamp"
WEB_BUILD_STAMP="$STAMP_DIR/.bebot-web-build.stamp"
RUST_BUILD_STAMP="$STAMP_DIR/.bebot-rust-build.stamp"

# 1) Frontend dependencies
WEB_DEPS_INPUTS=("web/package.json" "web/bun.lock" "web/bun.lockb")
WEB_DEPS_FP="$(compute_fingerprint "${WEB_DEPS_INPUTS[@]}")"
NEED_INSTALL=0
if [[ ! -d "$ROOT_DIR/web/node_modules" ]]; then
  NEED_INSTALL=1
elif [[ -f "$WEB_DEPS_STAMP" ]]; then
  [[ "$(cat "$WEB_DEPS_STAMP")" != "$WEB_DEPS_FP" ]] && NEED_INSTALL=1
else
  if any_newer_than "$ROOT_DIR/web/node_modules" "${WEB_DEPS_INPUTS[@]}"; then
    NEED_INSTALL=1
  else
    printf '%s' "$WEB_DEPS_FP" > "$WEB_DEPS_STAMP"
  fi
fi

if [[ "$NEED_INSTALL" -eq 1 ]]; then
  log "前端依赖有变化，正在运行 bun install..."
  (cd "$ROOT_DIR/web" && bun install)
  printf '%s' "$WEB_DEPS_FP" > "$WEB_DEPS_STAMP"
fi

# 2) Frontend build
WEB_SRC_INPUTS=(
  "web/src"
  "web/public"
  "web/index.html"
  "web/package.json"
  "web/vite.config.ts"
  "web/tsconfig.json"
  "web/tsconfig.app.json"
  "web/tsconfig.node.json"
  "web/components.json"
)
WEB_SRC_FP="$(compute_fingerprint "${WEB_SRC_INPUTS[@]}")"
WEB_INDEX="$ROOT_DIR/web/dist/index.html"
NEED_WEB_BUILD=0
if [[ "$REBUILD" -eq 1 || ! -f "$WEB_INDEX" ]]; then
  NEED_WEB_BUILD=1
elif [[ -f "$WEB_BUILD_STAMP" ]]; then
  [[ "$(cat "$WEB_BUILD_STAMP")" != "$WEB_SRC_FP" ]] && NEED_WEB_BUILD=1
else
  if any_newer_than "$WEB_INDEX" "${WEB_SRC_INPUTS[@]}"; then
    NEED_WEB_BUILD=1
  else
    printf '%s' "$WEB_SRC_FP" > "$WEB_BUILD_STAMP"
  fi
fi

if [[ "$NEED_WEB_BUILD" -eq 1 ]]; then
  log "前端源码有变化，正在构建 web/dist..."
  (cd "$ROOT_DIR/web" && bun run build)
  printf '%s' "$WEB_SRC_FP" > "$WEB_BUILD_STAMP"
else
  log "前端无变化，跳过构建。"
fi

# 3) Backend debug build (include web/dist so rust-embed picks up fresh frontend builds)
RUST_INPUTS=(
  "src"
  "web/dist"
  "Cargo.toml"
  "Cargo.lock"
  ".cargo/config.toml"
  "build.rs"
)
RUST_FP="$(compute_fingerprint "${RUST_INPUTS[@]}")"
NEED_RUST_BUILD=0
if [[ "$REBUILD" -eq 1 || "$NEED_WEB_BUILD" -eq 1 || ! -f "$BIN_PATH" ]]; then
  NEED_RUST_BUILD=1
elif [[ -f "$RUST_BUILD_STAMP" ]]; then
  [[ "$(cat "$RUST_BUILD_STAMP")" != "$RUST_FP" ]] && NEED_RUST_BUILD=1
else
  if any_newer_than "$BIN_PATH" "${RUST_INPUTS[@]}"; then
    NEED_RUST_BUILD=1
  else
    printf '%s' "$RUST_FP" > "$RUST_BUILD_STAMP"
  fi
fi

if [[ "$NEED_RUST_BUILD" -eq 1 ]]; then
  stop_existing_instance "$BIN_PATH"
  log "Rust 源码有变化，正在编译 debug 版本..."
  cargo build
  printf '%s' "$RUST_FP" > "$RUST_BUILD_STAMP"
else
  log "Rust 无变化，跳过编译。"
fi

if [[ "$BUILD_ONLY" -eq 1 ]]; then
  log "构建检查完成 (build-only): $BIN_PATH"
  exit 0
fi

# 4) Run debug binary
stop_existing_instance "$BIN_PATH"

DISPLAY_HOST="$HOST"
if [[ "$DISPLAY_HOST" == "0.0.0.0" || "$DISPLAY_HOST" == "::" ]]; then
  DISPLAY_HOST="127.0.0.1"
fi
APP_URL="http://${DISPLAY_HOST}:${PORT}"

log "启动 BeBot (debug): ${APP_URL}  (按 Ctrl+C 停止)"

BROWSER_PID=""
cleanup() {
  if [[ -n "$BROWSER_PID" ]]; then
    kill "$BROWSER_PID" 2>/dev/null || true
  fi
}
trap cleanup EXIT

if [[ "$NO_OPEN" -eq 0 ]]; then
  wait_and_open_browser "$APP_URL" &
  BROWSER_PID=$!
fi

"$BIN_PATH"
