use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::StreamExt;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, AppResult};
use crate::types::{UpdateApplyResponse, UpdateCheckDto};

const DEFAULT_REPO: &str = "zxzxovo/bebot";
const MAX_BINARY_BYTES: u64 = 200 * 1024 * 1024;
const MAX_NOTES_CHARS: usize = 2000;

static UPDATE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_HOOK: OnceLock<(CancellationToken, Arc<AtomicBool>)> = OnceLock::new();

pub fn register_shutdown_hook(shutdown: CancellationToken, restart_requested: Arc<AtomicBool>) {
    let _ = SHUTDOWN_HOOK.set((shutdown, restart_requested));
}

/// Remove a leftover `<exe>.old` left behind by a previous Windows self-update.
pub fn cleanup_old_binary() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(old) = old_binary_path(&exe) else {
        return;
    };
    if old.exists() {
        let _ = std::fs::remove_file(&old);
    }
}

/// Spawn the newly replaced executable when running outside systemd.
/// Under systemd (`INVOCATION_ID` is present), simply exiting lets systemd restart the service
/// cleanly under the same unit and cgroup.
pub fn finish_restart_if_requested(restart_requested: &AtomicBool) {
    if !restart_requested.load(Ordering::SeqCst) {
        return;
    }
    if std::env::var_os("INVOCATION_ID").is_some() {
        tracing::info!("exiting for systemd to start the updated BeBot binary");
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        tracing::warn!("could not determine current executable path for self-restart");
        return;
    };
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(std::env::args_os().skip(1));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
    }
    match cmd.spawn() {
        Ok(child) => {
            tracing::info!(pid = child.id(), exe = %exe.display(), "spawned updated BeBot process");
        }
        Err(err) => {
            tracing::error!(error = %err, exe = %exe.display(), "failed to spawn updated BeBot process");
        }
    }
}

fn update_repo() -> String {
    std::env::var("BEBOT_UPDATE_REPO")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.contains('/'))
        .unwrap_or_else(|| DEFAULT_REPO.to_string())
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn current_platform_asset() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("bebot-linux-amd64"),
        ("linux", "aarch64") => Some("bebot-linux-arm64"),
        ("macos", "aarch64") => Some("bebot-macos-arm64"),
        ("macos", "x86_64") => Some("bebot-macos-amd64"),
        ("windows", "x86_64") => Some("bebot-windows-amd64.exe"),
        _ => None,
    }
}

fn is_running_in_docker() -> bool {
    std::env::var("BEBOT_IN_DOCKER").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        || Path::new("/.dockerenv").exists()
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".bebot-update-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn check_auto_update_eligibility(has_matching_asset: bool) -> (bool, Option<String>) {
    if !has_matching_asset {
        return (
            false,
            Some("该版本尚未提供当前平台预编译文件，请前往 Release 页面查看。".to_string()),
        );
    }
    if is_running_in_docker() {
        return (
            false,
            Some(
                "检测到 Docker 容器环境，请拉取或重建镜像后重启容器更新（docker compose up -d --build）。"
                    .to_string(),
            ),
        );
    }
    let Ok(exe) = std::env::current_exe() else {
        return (
            false,
            Some("无法定位当前程序路径，请手动下载替换。".to_string()),
        );
    };
    let Some(parent) = exe.parent() else {
        return (
            false,
            Some("无法定位当前程序目录，请手动下载替换。".to_string()),
        );
    };
    if !is_dir_writable(parent) {
        return (
            false,
            Some(
                "当前程序目录无写入权限，请通过安装脚本（deploy/install.sh）或管理员权限更新。"
                    .to_string(),
            ),
        );
    }
    (true, None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Semver {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: Option<String>,
}

fn parse_semver(raw: &str) -> Option<Semver> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let (core, prerelease) = match without_build.split_once('-') {
        Some((c, pre)) => (c, Some(pre.to_string())),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(Semver {
        major,
        minor,
        patch,
        prerelease,
    })
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let (Some(cur), Some(lat)) = (parse_semver(current), parse_semver(latest)) else {
        return false;
    };
    let cur_tuple = (cur.major, cur.minor, cur.patch);
    let lat_tuple = (lat.major, lat.minor, lat.patch);
    if lat_tuple != cur_tuple {
        return lat_tuple > cur_tuple;
    }
    // Same numeric triple: stable beats prerelease.
    cur.prerelease.is_some() && lat.prerelease.is_none()
}

fn normalize_version_display(raw: &str) -> String {
    raw.trim().trim_start_matches(['v', 'V']).to_string()
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    published_at: Option<String>,
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

fn is_allowed_github_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    matches!(
        parsed.host_str(),
        Some(
            "github.com"
                | "api.github.com"
                | "objects.githubusercontent.com"
                | "release-assets.githubusercontent.com"
                | "github-releases.githubusercontent.com"
        )
    )
}

async fn fetch_latest_release(client: &reqwest::Client) -> AppResult<GithubRelease> {
    let repo = update_repo();
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let resp = client
        .get(&url)
        .header(
            reqwest::header::USER_AGENT,
            format!("BeBot/{}", current_version()),
        )
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .map_err(|e| AppError::Upstream(format!("连接 GitHub 检查更新失败: {e}")))?;

    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(AppError::NotFound("GitHub 仓库尚未发布正式 Release".to_string()));
    }
    if resp.status() == reqwest::StatusCode::FORBIDDEN
        || resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        return Err(AppError::Upstream(
            "GitHub API 触发频率限制，请稍后再试".to_string(),
        ));
    }
    if !resp.status().is_success() {
        return Err(AppError::Upstream(format!(
            "GitHub API 返回异常状态: {}",
            resp.status()
        )));
    }
    resp.json::<GithubRelease>()
        .await
        .map_err(|e| AppError::Upstream(format!("解析 GitHub Release 信息失败: {e}")))
}

fn truncate_notes(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= MAX_NOTES_CHARS {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(MAX_NOTES_CHARS).collect();
    out.push('…');
    out
}

pub async fn check_for_update(client: &reqwest::Client) -> AppResult<UpdateCheckDto> {
    let release = fetch_latest_release(client).await?;
    let current = current_version().to_string();
    let latest = normalize_version_display(&release.tag_name);
    let has_update = is_newer_version(&current, &latest);
    let expected_asset = current_platform_asset();
    let matched_asset = expected_asset.and_then(|name| {
        release
            .assets
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.name.clone())
    });
    let (can_auto_update, auto_update_reason) =
        check_auto_update_eligibility(matched_asset.is_some());

    Ok(UpdateCheckDto {
        current_version: current,
        latest_version: latest,
        has_update,
        release_url: release.html_url,
        published_at: release.published_at,
        notes: truncate_notes(release.body.as_deref().unwrap_or_default()),
        asset_name: matched_asset,
        can_auto_update,
        auto_update_reason,
    })
}

fn parse_sha256_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        let base = Path::new(name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(name);
        if base == asset_name
            && hash.len() == 64
            && hash.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn has_valid_executable_magic(header: &[u8]) -> bool {
    #[cfg(target_os = "linux")]
    {
        header.starts_with(b"\x7fELF")
    }
    #[cfg(target_os = "macos")]
    {
        header.len() >= 4
            && matches!(
                &header[..4],
                b"\xcf\xfa\xed\xfe"
                    | b"\xfe\xed\xfa\xcf"
                    | b"\xca\xfe\xba\xbe"
                    | b"\xbe\xba\xfe\xca"
            )
    }
    #[cfg(target_os = "windows")]
    {
        header.starts_with(b"MZ")
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        !header.is_empty()
    }
}

fn old_binary_path(exe: &Path) -> Option<PathBuf> {
    let name = exe.file_name()?.to_string_lossy();
    Some(exe.with_file_name(format!("{name}.old")))
}

fn replace_executable(temp_path: &Path, exe_path: &Path) -> AppResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(temp_path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| AppError::Internal(format!("设置新程序执行权限失败: {e}")))?;
        std::fs::rename(temp_path, exe_path)
            .map_err(|e| AppError::Internal(format!("替换程序文件失败: {e}")))?;
        Ok(())
    }

    #[cfg(windows)]
    {
        let old_path = old_binary_path(exe_path)
            .ok_or_else(|| AppError::Internal("无法计算旧程序备份路径".to_string()))?;
        if old_path.exists() {
            let _ = std::fs::remove_file(&old_path);
        }
        std::fs::rename(exe_path, &old_path)
            .map_err(|e| AppError::Internal(format!("移开当前程序文件失败: {e}")))?;
        if let Err(err) = std::fs::rename(temp_path, exe_path) {
            let _ = std::fs::rename(&old_path, exe_path);
            return Err(AppError::Internal(format!("写入新程序文件失败: {err}")));
        }
        Ok(())
    }
}

struct UpdateGuard;
impl Drop for UpdateGuard {
    fn drop(&mut self) {
        UPDATE_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

pub async fn apply_latest_update(client: &reqwest::Client) -> AppResult<UpdateApplyResponse> {
    if UPDATE_IN_PROGRESS
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(AppError::Conflict("正在执行更新，请稍候".to_string()));
    }
    let _guard = UpdateGuard;

    let release = fetch_latest_release(client).await?;
    let current = current_version();
    let latest = normalize_version_display(&release.tag_name);
    if !is_newer_version(current, &latest) {
        return Err(AppError::Conflict(format!("当前已是最新版本 v{current}")));
    }

    let expected_name = current_platform_asset()
        .ok_or_else(|| AppError::BadRequest("当前平台暂不支持自动更新".to_string()))?;
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == expected_name)
        .ok_or_else(|| {
            AppError::NotFound(format!("新版本 v{latest} 尚未包含当前平台文件 {expected_name}"))
        })?;

    let (can_auto, reason) = check_auto_update_eligibility(true);
    if !can_auto {
        return Err(AppError::BadRequest(
            reason.unwrap_or_else(|| "当前运行环境不支持自动更新".to_string()),
        ));
    }
    if !is_allowed_github_url(&asset.browser_download_url) {
        return Err(AppError::BadRequest("下载地址不在受信任的 GitHub 域名中".to_string()));
    }

    // Optional SHA256SUMS.txt verification (always enforced when present in release).
    let expected_sha256 = if let Some(sums_asset) =
        release.assets.iter().find(|a| a.name == "SHA256SUMS.txt")
    {
        if !is_allowed_github_url(&sums_asset.browser_download_url) {
            return Err(AppError::BadRequest("校验文件地址不受信任".to_string()));
        }
        let sums_resp = client
            .get(&sums_asset.browser_download_url)
            .header(
                reqwest::header::USER_AGENT,
                format!("BeBot/{}", current_version()),
            )
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| AppError::Upstream(format!("下载校验文件失败: {e}")))?;
        if !sums_resp.status().is_success() {
            return Err(AppError::Upstream(format!(
                "下载校验文件失败 ({})",
                sums_resp.status()
            )));
        }
        let sums_text = sums_resp
            .text()
            .await
            .map_err(|e| AppError::Upstream(format!("读取校验文件失败: {e}")))?;
        parse_sha256_for_asset(&sums_text, &asset.name)
    } else {
        None
    };

    let exe_path = std::env::current_exe()
        .map_err(|e| AppError::Internal(format!("获取当前程序路径失败: {e}")))?;
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| AppError::Internal("获取当前程序目录失败".to_string()))?;
    let temp_path = exe_dir.join(format!(".bebot-update-{}.new", std::process::id()));

    let download_result: AppResult<()> = async {
        let resp = client
            .get(&asset.browser_download_url)
            .header(
                reqwest::header::USER_AGENT,
                format!("BeBot/{}", current_version()),
            )
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .map_err(|e| AppError::Upstream(format!("下载新版本失败: {e}")))?;

        if !resp.status().is_success() {
            return Err(AppError::Upstream(format!(
                "下载新版本失败 ({})",
                resp.status()
            )));
        }

        let mut file = tokio::fs::File::create(&temp_path)
            .await
            .map_err(|e| AppError::Internal(format!("创建临时更新文件失败: {e}")))?;
        let mut stream = resp.bytes_stream();
        let mut hasher = Sha256::new();
        let mut total: u64 = 0;
        let mut header_buf = Vec::with_capacity(8);

        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| AppError::Upstream(format!("下载中断: {e}")))?;
            total = total.saturating_add(bytes.len() as u64);
            if total > MAX_BINARY_BYTES {
                return Err(AppError::BadRequest("下载文件超过 200 MiB 上限".to_string()));
            }
            if header_buf.len() < 8 {
                let take = (8 - header_buf.len()).min(bytes.len());
                header_buf.extend_from_slice(&bytes[..take]);
            }
            hasher.update(&bytes);
            file.write_all(&bytes)
                .await
                .map_err(|e| AppError::Internal(format!("写入更新文件失败: {e}")))?;
        }
        file.flush()
            .await
            .map_err(|e| AppError::Internal(format!("刷盘更新文件失败: {e}")))?;
        drop(file);

        if total == 0 || !has_valid_executable_magic(&header_buf) {
            return Err(AppError::BadRequest(
                "下载的文件不是有效的可执行程序，已取消更新".to_string(),
            ));
        }

        if let Some(expected) = expected_sha256 {
            let actual: String = hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if actual != expected {
                return Err(AppError::BadRequest(
                    "新版本文件 SHA-256 校验不匹配，已取消更新".to_string(),
                ));
            }
        }
        Ok(())
    }
    .await;

    if let Err(err) = download_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(err);
    }

    if let Err(err) = replace_executable(&temp_path, &exe_path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(err);
    }

    tracing::info!(from = %current, to = %latest, "BeBot binary replaced, scheduling restart");

    let restarted = if let Some((shutdown, restart_flag)) = SHUTDOWN_HOOK.get() {
        restart_flag.store(true, Ordering::SeqCst);
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(600)).await;
            shutdown.cancel();
        });
        true
    } else {
        false
    };

    Ok(UpdateApplyResponse {
        updated_to: latest.clone(),
        restarted,
        message: if restarted {
            format!("已更新至 v{latest}，服务正在自动重启…")
        } else {
            format!("已更新至 v{latest}，请手动重启 BeBot 生效。")
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix_and_prerelease() {
        assert!(is_newer_version("0.1.1", "v0.1.2"));
        assert!(is_newer_version("0.1.2", "0.2.0"));
        assert!(is_newer_version("0.1.2-rc.1", "v0.1.2"));
        assert!(!is_newer_version("0.1.2", "v0.1.2"));
        assert!(!is_newer_version("0.1.2", "v0.1.1"));
        assert!(!is_newer_version("0.1.2", "v0.1.2-rc.1"));
        assert!(!is_newer_version("0.1.2", "not-a-version"));
    }

    #[test]
    fn parses_sha256sums_lines_for_matching_asset() {
        let hash = "a".repeat(64);
        let text = format!(
            "{hash}  bebot-linux-amd64\n{}  bebot-windows-amd64.exe\n",
            "b".repeat(64)
        );
        assert_eq!(
            parse_sha256_for_asset(&text, "bebot-linux-amd64"),
            Some(hash)
        );
        assert_eq!(
            parse_sha256_for_asset(&text, "bebot-windows-amd64.exe"),
            Some("b".repeat(64))
        );
        assert_eq!(parse_sha256_for_asset(&text, "bebot-macos-arm64"), None);
    }

    #[test]
    fn allows_only_trusted_https_github_hosts() {
        assert!(is_allowed_github_url(
            "https://github.com/zxzxovo/bebot/releases/download/v0.1.2/bebot-linux-amd64"
        ));
        assert!(is_allowed_github_url(
            "https://objects.githubusercontent.com/some/asset"
        ));
        assert!(!is_allowed_github_url("http://github.com/zxzxovo/bebot"));
        assert!(!is_allowed_github_url("https://evil.example.com/bebot"));
    }
}
