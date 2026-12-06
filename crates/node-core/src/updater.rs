//! Unified in-app self-updater backed by the self-hosted Astmora Release Center (`astmora-releases`).
//!
//! Works across Windows (`MoraLink.exe` / NSIS installer), Linux (`astmora-node` / `linkctl`),
//! and macOS with:
//! - Background & on-demand update checks (`GET /api/v1/apps/moralink/latest`)
//! - Streaming download with real-time progress tracking
//! - Cryptographic SHA-256 digest verification (`ring::digest::SHA256`)
//! - Ed25519 manifest signature verification against pinned Release Center pubkey
//! - Safe atomic self-replacement & clean restart (Windows NSIS `/S` or `.exe` swap trampoline;
//!   Unix atomic `rename` + systemd/launchd/detached relaunch).

use astmora_control_proto::{
    RELEASES_APP_SLUG, app_version_code, app_version_name, default_releases_base_url,
    releases_platform_slug, releases_signing_pubkey,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{info, warn};

const UPDATE_CONFIG_FILE: &str = "update_config.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedUpdateConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    releases_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatestReleaseManifest {
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub app_name: String,
    #[serde(default)]
    pub channel: String,
    pub version_code: u32,
    pub version_name: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub has_update: bool,
    #[serde(default)]
    pub force_update: bool,
    #[serde(default)]
    pub min_required_code: u32,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub download_url: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub signature: String,
    #[serde(default)]
    pub signing_pubkey: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub published_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateStatusSnapshot {
    pub ok: bool,
    pub app_slug: String,
    pub platform: String,
    pub channel: String,
    pub current_version_code: u32,
    pub current_version_name: String,
    pub releases_base_url: String,
    pub supports_auto_apply: bool,
    /// `"idle" | "checking" | "up_to_date" | "available" | "downloading" | "verifying" | "installing" | "installer_launched" | "restarting" | "error"`
    pub state: String,
    pub progress: u8,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub last_checked_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<LatestReleaseManifest>,
}

struct UpdaterInner {
    state: String,
    progress: u8,
    downloaded_bytes: u64,
    total_bytes: u64,
    message: String,
    error: Option<String>,
    last_checked_at: i64,
    latest: Option<LatestReleaseManifest>,
    releases_base_url: String,
    channel: String,
}

/// Shared self-updater instance owned by `UnifiedDesktopState` / `LocalConsoleState` or CLI.
pub struct SelfUpdater {
    state_dir: PathBuf,
    platform: String,
    http: reqwest::Client,
    /// Direct `.no_proxy()` fallback client used when Windows/OS system proxy breaks Release Center access.
    http_direct: reqwest::Client,
    inner: Arc<RwLock<UpdaterInner>>,
    in_flight: Arc<AtomicBool>,
    is_desktop_app: AtomicBool,
    shutdown_tx: RwLock<Option<tokio::sync::watch::Sender<bool>>>,
}

#[cfg(target_os = "windows")]
struct InteractiveInstallerHandle {
    inner: Arc<RwLock<UpdaterInner>>,
    in_flight: Arc<AtomicBool>,
}

#[cfg(target_os = "windows")]
impl InteractiveInstallerHandle {
    fn finish_interactive_installer(
        &self,
        succeeded: bool,
        staged_path: &Path,
        version_name: &str,
    ) {
        self.in_flight.store(false, Ordering::SeqCst);
        let mut g = self.inner.write().unwrap();
        if g.state == "installer_launched" {
            if succeeded {
                let _ = std::fs::remove_file(staged_path);
                g.state = "up_to_date".to_string();
                g.message = format!(
                    "v{version_name} 安装向导已完成，如未自动重启请重新打开应用"
                );
            } else {
                g.state = "available".to_string();
                g.message = format!(
                    "v{version_name} 安装向导已关闭，可随时重新点击更新"
                );
            }
        }
    }
}

struct InFlightGuard {
    flag: Arc<AtomicBool>,
    keep_locked: bool,
}

impl InFlightGuard {
    fn new(flag: Arc<AtomicBool>) -> Self {
        Self {
            flag,
            keep_locked: false,
        }
    }

    fn keep_locked(&mut self) {
        self.keep_locked = true;
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if !self.keep_locked {
            self.flag.store(false, Ordering::SeqCst);
        }
    }
}

struct PartialFileGuard {
    path: PathBuf,
    disarmed: bool,
}

impl PartialFileGuard {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for PartialFileGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

enum ApplyOutcome {
    Restarting,
    #[allow(dead_code)]
    InstallerLaunched,
    AppliedNoRestart,
}

impl SelfUpdater {
    pub fn new(state_dir: PathBuf) -> Arc<Self> {
        let cfg = load_update_config(&state_dir);
        let base_url = match cfg.releases_base_url.as_deref() {
            Some(s) if !s.trim().is_empty() => normalize_base_url(s),
            _ => {
                let env_url = std::env::var("MORALINK_RELEASES_URL").unwrap_or_default();
                let fallback = if !env_url.trim().is_empty() {
                    env_url.as_str()
                } else {
                    default_releases_base_url()
                };
                normalize_base_url(fallback)
            }
        };
        let channel = cfg
            .channel
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "stable".to_string());
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .build()
            .expect("updater reqwest client");
        let http_direct = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .build()
            .expect("updater direct reqwest client");
        Arc::new(Self {
            state_dir,
            platform: releases_platform_slug().to_string(),
            http,
            http_direct,
            inner: Arc::new(RwLock::new(UpdaterInner {
                state: "idle".to_string(),
                progress: 0,
                downloaded_bytes: 0,
                total_bytes: 0,
                message: String::new(),
                error: None,
                last_checked_at: 0,
                latest: None,
                releases_base_url: base_url,
                channel,
            })),
            in_flight: Arc::new(AtomicBool::new(false)),
            is_desktop_app: AtomicBool::new(false),
            shutdown_tx: RwLock::new(None),
        })
    }

    pub fn set_desktop_app(&self, is_desktop: bool) {
        self.is_desktop_app.store(is_desktop, Ordering::Relaxed);
    }

    pub fn is_in_flight(&self) -> bool {
        self.in_flight.load(Ordering::SeqCst)
    }

    #[cfg(target_os = "windows")]
    fn clone_handle_for_watcher(&self) -> InteractiveInstallerHandle {
        InteractiveInstallerHandle {
            inner: self.inner.clone(),
            in_flight: self.in_flight.clone(),
        }
    }

    pub fn bind_shutdown_sender(&self, tx: tokio::sync::watch::Sender<bool>) {
        *self.shutdown_tx.write().unwrap() = Some(tx);
    }

    pub fn trigger_shutdown(&self) -> bool {
        if let Some(tx) = self.shutdown_tx.read().unwrap().as_ref() {
            let _ = tx.send(true);
            true
        } else {
            false
        }
    }

    pub fn snapshot(&self) -> UpdateStatusSnapshot {
        let g = self.inner.read().unwrap();
        UpdateStatusSnapshot {
            ok: true,
            app_slug: RELEASES_APP_SLUG.to_string(),
            platform: self.platform.clone(),
            channel: g.channel.clone(),
            current_version_code: app_version_code(),
            current_version_name: app_version_name().to_string(),
            releases_base_url: g.releases_base_url.clone(),
            supports_auto_apply: supports_native_auto_apply(),
            state: g.state.clone(),
            progress: g.progress,
            downloaded_bytes: g.downloaded_bytes,
            total_bytes: g.total_bytes,
            message: g.message.clone(),
            error: g.error.clone(),
            last_checked_at: g.last_checked_at,
            latest: g.latest.clone(),
        }
    }

    /// Returns the newly available version string (e.g. `"0.1.12"`) if a newer build was discovered.
    pub fn available_version_name(&self) -> Option<String> {
        let g = self.inner.read().unwrap();
        g.latest
            .as_ref()
            .filter(|m| m.has_update)
            .map(|m| m.version_name.clone())
    }

    pub fn set_releases_base_url(&self, raw: &str) -> String {
        let clean = normalize_base_url(raw);
        let channel = {
            let mut g = self.inner.write().unwrap();
            g.releases_base_url = clean.clone();
            g.channel.clone()
        };
        let _ = save_update_config(
            &self.state_dir,
            &PersistedUpdateConfig {
                releases_base_url: Some(clean.clone()),
                channel: Some(channel),
            },
        );
        clean
    }

    /// Spawns a quiet periodic background checker (10s after start, then every 6 hours).
    pub fn spawn_background_checker(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            loop {
                if !me.in_flight.load(Ordering::SeqCst) {
                    let _ = me.check_now(None, true).await;
                }
                tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
            }
        })
    }

    /// Checks Release Center for the latest artifact for this platform.
    /// If `base_url_override` is provided, it is persisted ONLY after a successful response.
    pub async fn check_now(
        &self,
        base_url_override: Option<&str>,
        silent: bool,
    ) -> Result<UpdateStatusSnapshot, String> {
        self.check_now_with_options(base_url_override, silent, true)
            .await
    }

    /// Checks Release Center without persisting any `base_url_override` into `update_config.json`.
    pub async fn check_now_ephemeral(
        &self,
        base_url_override: Option<&str>,
        silent: bool,
    ) -> Result<UpdateStatusSnapshot, String> {
        self.check_now_with_options(base_url_override, silent, false)
            .await
    }

    async fn get_with_direct_fallback(
        &self,
        url: &str,
        timeout: Option<Duration>,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let mut req = self.http.get(url);
        if let Some(t) = timeout {
            req = req.timeout(t);
        }
        match req.send().await {
            Ok(resp) => Ok(resp),
            Err(first_err) => {
                let mut direct_req = self.http_direct.get(url);
                if let Some(t) = timeout {
                    direct_req = direct_req.timeout(t);
                }
                match direct_req.send().await {
                    Ok(resp) => Ok(resp),
                    Err(_) => Err(first_err),
                }
            }
        }
    }

    pub async fn check_now_with_options(
        &self,
        base_url_override: Option<&str>,
        silent: bool,
        persist_override: bool,
    ) -> Result<UpdateStatusSnapshot, String> {
        let validated_override = match base_url_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(ov) => Some(validate_base_url(ov)?),
            None => None,
        };
        if self.in_flight.load(Ordering::SeqCst) {
            return Ok(self.snapshot());
        }
        let (stored_base_url, channel) = {
            let mut g = self.inner.write().unwrap();
            if !silent {
                g.state = "checking".to_string();
                g.error = None;
                g.message = "正在检查更新…".to_string();
            }
            (g.releases_base_url.clone(), g.channel.clone())
        };
        let base_url = validated_override.clone().unwrap_or(stored_base_url);
        if base_url.trim().is_empty() {
            let msg = "尚未配置更新中心地址（请通过 MORALINK_RELEASES_URL 或设置页配置）".to_string();
            let mut g = self.inner.write().unwrap();
            if !silent {
                g.state = "idle".to_string();
                g.error = None;
                g.message = msg.clone();
            } else if g.state == "checking" {
                g.state = "idle".to_string();
            }
            return Err(msg);
        }

        let current_code = app_version_code();
        let url = format!(
            "{base_url}/api/v1/apps/{RELEASES_APP_SLUG}/latest?platform={}&channel={channel}&current_code={current_code}",
            self.platform
        );

        let resp = match self
            .get_with_direct_fallback(&url, Some(Duration::from_secs(12)))
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("连接更新中心失败: {e}");
                let mut g = self.inner.write().unwrap();
                if !silent {
                    g.state = "error".to_string();
                    g.error = Some(msg.clone());
                    g.message = msg.clone();
                } else if g.state == "checking" {
                    g.state = "idle".to_string();
                }
                return Err(msg);
            }
        };

        let now = unix_now_secs();
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            if persist_override && let Some(ref ov) = validated_override {
                self.set_releases_base_url(ov);
            }
            let mut g = self.inner.write().unwrap();
            g.state = "up_to_date".to_string();
            g.latest = None;
            g.error = None;
            g.last_checked_at = now;
            g.message = "当前已是最新版本".to_string();
            return Ok(self.snapshot());
        }

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            let msg = format!("更新中心返回 HTTP {status}: {text}");
            let mut g = self.inner.write().unwrap();
            if !silent {
                g.state = "error".to_string();
                g.error = Some(msg.clone());
                g.message = msg.clone();
            } else if g.state == "checking" {
                g.state = "idle".to_string();
            }
            return Err(msg);
        }

        let mut manifest: LatestReleaseManifest = match resp.json().await {
            Ok(m) => m,
            Err(e) => {
                let msg = format!("解析更新清单失败: {e}");
                let mut g = self.inner.write().unwrap();
                if !silent {
                    g.state = "error".to_string();
                    g.error = Some(msg.clone());
                    g.message = msg.clone();
                } else if g.state == "checking" {
                    g.state = "idle".to_string();
                }
                return Err(msg);
            }
        };

        // Cryptographically verify the manifest signature, SHA-256 format, size, app slug,
        // platform, and channel BEFORE publishing `latest` or `state = "available"` so MITM
        // cannot spoof tray popups or Web UI update cards!
        if let Err(sig_err) = verify_manifest_signature_for(
            &manifest,
            releases_signing_pubkey(),
            Some(&self.platform),
            Some(&channel),
        ) {
            warn!(error = %sig_err, "rejected release manifest failing verification in check_now");
            let mut g = self.inner.write().unwrap();
            if !silent {
                g.state = "error".to_string();
                g.error = Some(sig_err.clone());
                g.message = sig_err.clone();
            } else if g.state == "checking" {
                g.state = "idle".to_string();
            }
            return Err(sig_err);
        }

        manifest.download_url = resolve_download_url(&base_url, &manifest.download_url);
        // Ensure local version comparison is authoritative even if server didn't set has_update.
        manifest.has_update = manifest.version_code > current_code;

        if persist_override && let Some(ref ov) = validated_override {
            self.set_releases_base_url(ov);
        }

        {
            let mut g = self.inner.write().unwrap();
            g.last_checked_at = now;
            g.error = None;
            if manifest.has_update {
                g.state = "available".to_string();
                g.message = format!(
                    "发现新版本 v{} (Build {})",
                    manifest.version_name, manifest.version_code
                );
            } else {
                g.state = "up_to_date".to_string();
                g.message = format!(
                    "当前已是最新版本 (v{} · Build {})",
                    app_version_name(),
                    current_code
                );
            }
            g.latest = Some(manifest);
        }

        Ok(self.snapshot())
    }

    /// Starts downloading, verifying, and applying the latest available update asynchronously.
    /// Returns immediately with the updated status snapshot (`state = "downloading"`); poll `snapshot()` for progress.
    pub fn start_apply_in_background(
        self: &Arc<Self>,
        force: bool,
    ) -> Result<UpdateStatusSnapshot, String> {
        if !supports_native_auto_apply() {
            return Err("当前平台暂不支持桌面内自动替换，请手动下载安装包".to_string());
        }
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(self.snapshot());
        }
        let guard = InFlightGuard::new(self.in_flight.clone());
        {
            let mut g = self.inner.write().unwrap();
            g.state = "downloading".to_string();
            g.progress = 0;
            g.downloaded_bytes = 0;
            g.error = None;
            g.message = "正在准备下载更新…".to_string();
        }
        let snap = self.snapshot();
        let me = self.clone();
        tokio::spawn(async move {
            let _ = me.run_apply_pipeline_guarded(force, guard).await;
        });
        Ok(snap)
    }

    /// Runs the full check -> download -> SHA-256 -> Ed25519 verify -> install/swap pipeline inline.
    /// Guarded by `in_flight` and always transitions `state = "error"` on failure.
    pub async fn run_apply_pipeline(&self, force: bool) -> Result<LatestReleaseManifest, String> {
        if !supports_native_auto_apply() {
            return Err("当前平台暂不支持桌面内自动替换，请手动下载安装包".to_string());
        }
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("已有更新任务正在进行中，请稍候".to_string());
        }
        let guard = InFlightGuard::new(self.in_flight.clone());
        {
            let mut g = self.inner.write().unwrap();
            g.state = "downloading".to_string();
            g.progress = 0;
            g.downloaded_bytes = 0;
            g.error = None;
            g.message = "正在准备下载更新…".to_string();
        }
        self.run_apply_pipeline_guarded(force, guard).await
    }

    async fn run_apply_pipeline_guarded(
        &self,
        force: bool,
        mut guard: InFlightGuard,
    ) -> Result<LatestReleaseManifest, String> {
        match self.run_apply_pipeline_inner(force).await {
            Ok((manifest, outcome)) => {
                match outcome {
                    ApplyOutcome::Restarting | ApplyOutcome::InstallerLaunched => {
                        // Keep `in_flight = true` while shutting down/restarting or while the
                        // interactive Windows installer watcher thread owns releasing it.
                        guard.keep_locked();
                    }
                    ApplyOutcome::AppliedNoRestart => {}
                }
                Ok(manifest)
            }
            Err(err) => {
                warn!("self-update failed: {err}");
                let mut g = self.inner.write().unwrap();
                g.state = "error".to_string();
                g.error = Some(err.clone());
                g.message = err.clone();
                Err(err)
            }
        }
    }

    async fn run_apply_pipeline_inner(
        &self,
        force: bool,
    ) -> Result<(LatestReleaseManifest, ApplyOutcome), String> {
        // Ensure we have an up-to-date manifest and capture the configured channel.
        let (existing, channel) = {
            let g = self.inner.read().unwrap();
            (g.latest.clone(), g.channel.clone())
        };
        let manifest = match existing {
            Some(m) if m.has_update || force => m,
            _ => {
                let snap = self.fetch_latest_manifest().await?;
                let Some(m) = snap else {
                    return Err("未找到适用于当前平台的发布包".to_string());
                };
                if !m.has_update && !force {
                    let mut g = self.inner.write().unwrap();
                    g.state = "up_to_date".to_string();
                    g.error = None;
                    g.message = "当前已是最新版本".to_string();
                    g.latest = Some(m.clone());
                    return Ok((m, ApplyOutcome::AppliedNoRestart));
                }
                m
            }
        };

        if manifest.download_url.trim().is_empty() {
            return Err("更新清单缺少下载地址".to_string());
        }
        validate_base_url(&manifest.download_url)?;

        // Verify Ed25519 manifest signature, SHA-256 format, size, app/platform/channel BEFORE downloading!
        verify_manifest_signature_for(
            &manifest,
            releases_signing_pubkey(),
            Some(&self.platform),
            Some(&channel),
        )?;

        let updates_dir = self.state_dir.join("updates");
        std::fs::create_dir_all(&updates_dir)
            .map_err(|e| format!("创建更新缓存目录失败: {e}"))?;

        let raw_filename = if !manifest.filename.trim().is_empty() {
            strip_url_query_and_fragment(manifest.filename.trim())
        } else {
            url_filename_without_query(&manifest.download_url)
        };
        let filename = sanitize_filename(raw_filename);
        let staged_path = updates_dir.join(format!("b{}-{filename}", manifest.version_code));
        let partial_path = updates_dir.join(format!("b{}-{filename}.part", manifest.version_code));

        {
            let mut g = self.inner.write().unwrap();
            g.state = "downloading".to_string();
            g.progress = 0;
            g.downloaded_bytes = 0;
            g.total_bytes = manifest.size_bytes;
            g.error = None;
            g.message = format!("正在下载 v{}…", manifest.version_name);
        }

        let mut resp = self
            .get_with_direct_fallback(&manifest.download_url, None)
            .await
            .map_err(|e| format!("下载更新包失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("下载更新包返回 HTTP {}", resp.status()));
        }

        if let Some(cl) = resp.content_length()
            && cl > manifest.size_bytes
        {
            return Err(format!(
                "下载响应大小超出清单声明（声明 {} 字节，响应 {} 字节），已中止",
                manifest.size_bytes, cl
            ));
        }

        let total = manifest.size_bytes;
        {
            let mut g = self.inner.write().unwrap();
            g.total_bytes = total;
        }

        let mut partial_guard = PartialFileGuard::new(partial_path.clone());
        let mut file = std::fs::File::create(&partial_path)
            .map_err(|e| format!("创建临时下载文件失败: {e}"))?;
        let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
        let mut downloaded: u64 = 0;
        let mut last_reported_pct: u8 = 0;
        let mut last_reported_at = Instant::now();

        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("读取下载数据流失败: {e}"))?
        {
            let next_downloaded = downloaded.saturating_add(chunk.len() as u64);
            if next_downloaded > manifest.size_bytes {
                return Err(format!(
                    "下载数据超出清单声明大小（声明 {} 字节，已接收 {} 字节），已中止",
                    manifest.size_bytes, next_downloaded
                ));
            }
            file.write_all(&chunk)
                .map_err(|e| format!("写入更新缓存失败: {e}"))?;
            hasher.update(&chunk);
            downloaded = next_downloaded;
            let pct = downloaded
                .saturating_mul(100)
                .checked_div(total)
                .unwrap_or(0)
                .min(100) as u8;
            let now_inst = Instant::now();
            if pct != last_reported_pct
                || now_inst.saturating_duration_since(last_reported_at) >= Duration::from_millis(150)
                || downloaded == total
            {
                last_reported_pct = pct;
                last_reported_at = now_inst;
                let mut g = self.inner.write().unwrap();
                g.downloaded_bytes = downloaded;
                g.progress = pct;
                g.message = format!(
                    "正在下载 v{} ({:.1} / {:.1} MB)…",
                    manifest.version_name,
                    downloaded as f64 / (1024.0 * 1024.0),
                    (total.max(downloaded) as f64) / (1024.0 * 1024.0)
                );
            }
        }
        file.flush().map_err(|e| format!("刷新更新文件失败: {e}"))?;
        drop(file);

        {
            let mut g = self.inner.write().unwrap();
            g.state = "verifying".to_string();
            g.downloaded_bytes = downloaded;
            g.progress = 100;
            g.message = "正在校验 SHA-256 与 Ed25519 签名…".to_string();
        }

        let digest = hasher.finish();
        let actual_sha256 = hex::encode(digest.as_ref());
        if !actual_sha256.eq_ignore_ascii_case(manifest.sha256.trim()) {
            return Err(format!(
                "更新包 SHA-256 校验失败（期望 {}，实际 {}）",
                manifest.sha256.trim(),
                actual_sha256
            ));
        }

        if downloaded != manifest.size_bytes {
            return Err(format!(
                "更新包大小不匹配（期望 {} 字节，实际 {} 字节）",
                manifest.size_bytes, downloaded
            ));
        }

        // Verify downloaded binary header matches the target platform executable format.
        validate_binary_magic(&partial_path, &self.platform)?;

        let _ = std::fs::remove_file(&staged_path);
        std::fs::rename(&partial_path, &staged_path)
            .map_err(|e| format!("准备更新文件失败: {e}"))?;
        partial_guard.disarm();

        {
            let mut g = self.inner.write().unwrap();
            g.state = "installing".to_string();
            g.message = format!("校验通过，正在安装 v{}…", manifest.version_name);
        }

        let current_exe = resolve_current_exe_path()?;
        let shutdown_tx = self.shutdown_tx.read().unwrap().clone();
        let is_desktop_app = self.is_desktop_app.load(Ordering::Relaxed);

        let outcome = apply_staged_artifact(
            self,
            &staged_path,
            &current_exe,
            &manifest,
            shutdown_tx,
            is_desktop_app,
        )?;

        {
            let mut g = self.inner.write().unwrap();
            match outcome {
                ApplyOutcome::InstallerLaunched => {
                    g.state = "installer_launched".to_string();
                    g.message = format!(
                        "已启动 v{} 安装向导，请在弹出的安装窗口中完成升级…",
                        manifest.version_name
                    );
                }
                ApplyOutcome::Restarting => {
                    g.state = "restarting".to_string();
                    g.message = format!("v{} 安装完成，正在重启应用…", manifest.version_name);
                }
                ApplyOutcome::AppliedNoRestart => {
                    g.state = "up_to_date".to_string();
                    g.message = format!("v{} 更新完成，重新运行生效", manifest.version_name);
                }
            }
        }
        info!(
            version = %manifest.version_name,
            build = manifest.version_code,
            exe = %current_exe.display(),
            "in-app self-update staged/applied"
        );
        Ok((manifest, outcome))
    }

    async fn fetch_latest_manifest(&self) -> Result<Option<LatestReleaseManifest>, String> {
        let (base_url, channel) = {
            let g = self.inner.read().unwrap();
            (g.releases_base_url.clone(), g.channel.clone())
        };
        if base_url.trim().is_empty() {
            return Err("尚未配置更新中心地址（请通过 MORALINK_RELEASES_URL 或设置页配置）".to_string());
        }
        let current_code = app_version_code();
        let url = format!(
            "{base_url}/api/v1/apps/{RELEASES_APP_SLUG}/latest?platform={}&channel={channel}&current_code={current_code}",
            self.platform
        );
        let resp = self
            .get_with_direct_fallback(&url, Some(Duration::from_secs(12)))
            .await
            .map_err(|e| format!("连接更新中心失败: {e}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(format!("更新中心返回 HTTP {}", resp.status()));
        }
        let mut m: LatestReleaseManifest = resp
            .json()
            .await
            .map_err(|e| format!("解析更新清单失败: {e}"))?;
        verify_manifest_signature_for(
            &m,
            releases_signing_pubkey(),
            Some(&self.platform),
            Some(&channel),
        )?;
        m.download_url = resolve_download_url(&base_url, &m.download_url);
        m.has_update = m.version_code > current_code;
        Ok(Some(m))
    }
}

pub fn supports_native_auto_apply() -> bool {
    cfg!(any(
        target_os = "windows",
        all(target_os = "linux", not(target_env = "ohos")),
        target_os = "macos"
    ))
}

pub fn validate_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(default_releases_base_url().trim_end_matches('/').to_string());
    }
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .ok_or_else(|| {
            format!("无效的更新中心地址（仅允许 http:// 或 https:// 协议）: {trimmed}")
        })?;
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains(char::is_whitespace) {
        return Err(format!("无效的更新中心地址（缺少有效主机名）: {trimmed}"));
    }
    Ok(trimmed.to_string())
}

pub fn normalize_base_url(raw: &str) -> String {
    validate_base_url(raw)
        .unwrap_or_else(|_| default_releases_base_url().trim_end_matches('/').to_string())
}

pub fn resolve_download_url(base_url: &str, raw_download_url: &str) -> String {
    let dl = raw_download_url.trim();
    if dl.starts_with("http://") || dl.starts_with("https://") {
        dl.to_string()
    } else if dl.starts_with('/') {
        format!("{}{dl}", base_url.trim_end_matches('/'))
    } else if dl.is_empty() {
        String::new()
    } else {
        format!("{}/{dl}", base_url.trim_end_matches('/'))
    }
}

fn strip_url_query_and_fragment(s: &str) -> &str {
    let no_query = s.split('?').next().unwrap_or(s);
    no_query.split('#').next().unwrap_or(no_query)
}

fn url_filename_without_query(url: &str) -> &str {
    let cleaned = strip_url_query_and_fragment(url.trim());
    cleaned.rsplit('/').next().unwrap_or("moralink-update.bin")
}

/// Builds the exact canonical signing payload defined by `astmora-releases`:
/// `astmora-release-v1\n{app}\n{channel}\n{version_code}\n{version_name}\n{platform}\n{sha256}\n{size_bytes}`
pub fn build_release_signing_payload(manifest: &LatestReleaseManifest) -> String {
    let app = if manifest.app.trim().is_empty() {
        RELEASES_APP_SLUG
    } else {
        manifest.app.trim()
    };
    let channel = if manifest.channel.trim().is_empty() {
        "stable"
    } else {
        manifest.channel.trim()
    };
    format!(
        "astmora-release-v1\n{app}\n{channel}\n{}\n{}\n{}\n{}\n{}",
        manifest.version_code,
        manifest.version_name.trim(),
        manifest.platform.trim(),
        manifest.sha256.trim().to_ascii_lowercase(),
        manifest.size_bytes,
    )
}

/// Cryptographically verifies the manifest's Ed25519 signature against the pinned pubkey,
/// rejecting empty signatures, invalid/missing SHA-256 digests, zero size, or wrong app slug.
pub fn verify_manifest_signature(
    manifest: &LatestReleaseManifest,
    pinned_pubkey_b64: &str,
) -> Result<(), String> {
    verify_manifest_signature_for(manifest, pinned_pubkey_b64, None, None)
}

/// Cryptographically verifies the manifest's Ed25519 signature against the pinned pubkey,
/// and validates required integrity & target binding fields (`app`, `platform`, `channel`,
/// `sha256`, `size_bytes`, and non-empty `signature`).
pub fn verify_manifest_signature_for(
    manifest: &LatestReleaseManifest,
    pinned_pubkey_b64: &str,
    expected_platform: Option<&str>,
    expected_channel: Option<&str>,
) -> Result<(), String> {
    let app = manifest.app.trim();
    if app != RELEASES_APP_SLUG {
        return Err(format!(
            "更新清单应用标识不匹配（期望 {RELEASES_APP_SLUG}，实际 {app}），已拒绝"
        ));
    }

    let platform = manifest.platform.trim();
    if platform.is_empty() {
        return Err("更新清单缺少目标平台字段，已拒绝".to_string());
    }
    if let Some(exp_plat) = expected_platform.map(str::trim).filter(|s| !s.is_empty())
        && platform != exp_plat
    {
        return Err(format!(
            "更新清单目标平台不匹配（期望 {exp_plat}，实际 {platform}），已拒绝"
        ));
    }

    let channel = manifest.channel.trim();
    if channel.is_empty() {
        return Err("更新清单缺少发布通道字段，已拒绝".to_string());
    }
    if let Some(exp_chan) = expected_channel.map(str::trim).filter(|s| !s.is_empty())
        && channel != exp_chan
    {
        return Err(format!(
            "更新清单发布通道不匹配（期望 {exp_chan}，实际 {channel}），已拒绝"
        ));
    }

    let sha = manifest.sha256.trim();
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("更新清单缺少有效的 64 位十六进制 SHA-256 摘要，已拒绝".to_string());
    }

    if manifest.size_bytes == 0 {
        return Err("更新清单文件大小无效 (size_bytes == 0)，已拒绝".to_string());
    }

    let sig_b64 = manifest.signature.trim();
    if sig_b64.is_empty() {
        return Err("更新清单缺少 Ed25519 数字签名，已拒绝安装".to_string());
    }
    let pinned_pk = pinned_pubkey_b64.trim();
    if pinned_pk.is_empty() {
        return Err("未配置受信任的发布签名公钥（构建时请设置 MORALINK_RELEASES_PUBKEY），已拒绝安装".to_string());
    }
    if !manifest.signing_pubkey.trim().is_empty()
        && manifest.signing_pubkey.trim() != pinned_pk
    {
        return Err("更新中心签名公钥与内置受信任公钥不一致，已拒绝安装".to_string());
    }
    let pk_bytes = B64
        .decode(pinned_pk)
        .map_err(|e| format!("内置签名公钥解码失败: {e}"))?;
    let pk_arr: [u8; 32] = pk_bytes
        .try_into()
        .map_err(|_| "内置签名公钥长度无效".to_string())?;
    let verifying_key =
        VerifyingKey::from_bytes(&pk_arr).map_err(|e| format!("签名公钥格式无效: {e}"))?;

    let sig_bytes = B64
        .decode(sig_b64)
        .map_err(|e| format!("更新包签名 Base64 无效: {e}"))?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "更新包签名长度无效".to_string())?;
    let sig = Signature::from_bytes(&sig_arr);

    let payload = build_release_signing_payload(manifest);
    verifying_key
        .verify(payload.as_bytes(), &sig)
        .map_err(|_| "更新包 Ed25519 数字签名校验失败，已中止安装".to_string())
}

pub fn validate_binary_magic(path: &Path, platform: &str) -> Result<(), String> {
    let mut f =
        std::fs::File::open(path).map_err(|e| format!("读取已下载更新包头失败: {e}"))?;
    let mut hdr = [0u8; 4];
    let n = f
        .read(&mut hdr)
        .map_err(|e| format!("读取已下载更新包魔数失败: {e}"))?;
    if n < 2 {
        return Err("更新包内容过短，不是有效的可执行文件".to_string());
    }
    if platform.starts_with("windows-") {
        if &hdr[..2] != b"MZ" {
            return Err("更新包不是有效的 Windows PE 可执行文件 (缺少 MZ 文件头)".to_string());
        }
    } else if platform.starts_with("linux-") {
        if n < 4 || &hdr[..4] != b"\x7fELF" {
            return Err("更新包不是有效的 Linux ELF 可执行文件".to_string());
        }
    } else if platform.starts_with("macos-") {
        if n < 4 {
            return Err("更新包不是有效的 macOS Mach-O 可执行文件".to_string());
        }
        let valid_macho = matches!(
            hdr,
            [0xcf, 0xfa, 0xed, 0xfe]
                | [0xfe, 0xed, 0xfa, 0xcf]
                | [0xce, 0xfa, 0xed, 0xfe]
                | [0xfe, 0xed, 0xfa, 0xce]
                | [0xca, 0xfe, 0xba, 0xbe]
                | [0xbe, 0xba, 0xfe, 0xca]
        );
        if !valid_macho {
            return Err("更新包不是有效的 macOS Mach-O 可执行文件".to_string());
        }
    }
    Ok(())
}

/// Strips Windows Win32 verbatim extended-length prefixes (`\\?\` / `\\?\UNC\`) returned by
/// `std::fs::canonicalize()` on Windows. NSIS `/D=` and PowerShell `Start-Process` (`ShellExecuteExW`)
/// reject `\\?\` paths, so updater paths must always be normalized to standard Win32 paths.
pub fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc) = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\unc\"))
    {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(stripped);
    }
    path.to_path_buf()
}

fn resolve_current_exe_path() -> Result<PathBuf, String> {
    let raw = std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {e}"))?;
    let resolved = strip_windows_verbatim_prefix(&std::fs::canonicalize(&raw).unwrap_or(raw));
    #[cfg(target_os = "linux")]
    {
        let s = resolved.to_string_lossy();
        if let Some(stripped) = s.strip_suffix(" (deleted)") {
            let candidate = PathBuf::from(stripped);
            if candidate.parent().is_some_and(|p| p.exists()) {
                return Ok(candidate);
            }
            return Err(format!(
                "当前可执行文件已被移除且所在目录不可用: {}",
                resolved.display()
            ));
        }
    }
    Ok(resolved)
}

fn sanitize_filename(name: &str) -> String {
    let base = strip_url_query_and_fragment(name);
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "moralink-update.bin".to_string()
    } else {
        clean
    }
}

fn compute_relaunch_args(orig_args: Vec<String>, is_desktop_app: bool) -> Vec<String> {
    if is_desktop_app {
        if orig_args.is_empty() {
            return vec!["app".to_string(), "--no-open".to_string()];
        }
        let has_no_open = orig_args.iter().any(|a| a == "--no-open");
        let has_app_subcmd = orig_args.iter().any(|a| a == "app");
        let has_double_dash = orig_args.iter().any(|a| a == "--");
        if has_app_subcmd && !has_no_open && !has_double_dash {
            let mut out = orig_args;
            out.push("--no-open".to_string());
            return out;
        }
    }
    orig_args
}

#[cfg(any(target_os = "windows", test))]
fn ps_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(any(target_os = "windows", test))]
fn encode_powershell_utf16le_base64(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    B64.encode(&bytes)
}

#[cfg(any(target_os = "windows", test))]
fn build_windows_update_ps_script(
    staged_path: &Path,
    current_exe: &Path,
    exe_dir: &Path,
    old_pid: u32,
    is_nsis_installer: bool,
    relaunch: bool,
    relaunch_args: &[String],
) -> String {
    let clean_staged = strip_windows_verbatim_prefix(staged_path);
    let clean_exe = strip_windows_verbatim_prefix(current_exe);
    let clean_dir_pb = strip_windows_verbatim_prefix(exe_dir);
    let clean_dir_str = clean_dir_pb.to_string_lossy();
    let clean_dir_trimmed = if clean_dir_str.len() > 3 {
        clean_dir_str.trim_end_matches(['\\', '/'])
    } else {
        clean_dir_str.as_ref()
    };

    let staged_q = ps_single_quote(&clean_staged.to_string_lossy());
    let exe_q = ps_single_quote(&clean_exe.to_string_lossy());
    let inst_dir_q = ps_single_quote(clean_dir_trimmed);
    // Build a native PowerShell string array literal directly instead of piping
    // `ConvertFrom-Json` (Windows PowerShell 5.1 does NOT unroll JSON arrays in pipelines,
    // which caused `["app","--no-open"]` to collapse into a single quoted arg `"app --no-open"`!).
    let ps_args_items = relaunch_args
        .iter()
        .map(|a| ps_single_quote(a))
        .collect::<Vec<_>>()
        .join(", ");

    let launch_block = if relaunch {
        format!(
            "$launchArgs = @({ps_args_items})\n\
             $quotedArgs = @()\n\
             foreach ($argItem in $launchArgs) {{\n\
                 $s = [string]$argItem\n\
                 if ($s -match '[\\s\"]') {{ $quotedArgs += ('\"' + ($s -replace '(\\\\*)\\\"', '$1$1\\\"' -replace '(\\\\+)$', '$1$1') + '\"') }} else {{ $quotedArgs += $s }}\n\
             }}\n\
             if ($quotedArgs.Count -gt 0) {{\n\
                 Log-Update \"Launching $launchExe with args: $($quotedArgs -join ' ')\"\n\
                 Start-Process -FilePath $launchExe -WorkingDirectory $instDir -ArgumentList $quotedArgs\n\
             }} else {{\n\
                 Log-Update \"Launching $launchExe\"\n\
                 Start-Process -FilePath $launchExe -WorkingDirectory $instDir\n\
             }}\n"
        )
    } else {
        String::new()
    };

    let common_helpers = format!(
        "$ErrorActionPreference = 'Continue'\n\
         $logFile = Join-Path (Split-Path -Parent {staged_q}) 'last-update.log'\n\
         function Log-Update([string]$m) {{\n\
             try {{ Add-Content -LiteralPath $logFile -Value \"[$(Get-Date -Format o)] $m\" -Encoding UTF8 }} catch {{}}\n\
         }}\n\
         Log-Update \"Updater started (old_pid={old_pid}, nsis={is_nsis_installer})\"\n\
         try {{ Wait-Process -Id {old_pid} -Timeout 15 -ErrorAction SilentlyContinue }} catch {{}}\n\
         if (Get-Process -Id {old_pid} -ErrorAction SilentlyContinue) {{\n\
             Log-Update \"Old process {old_pid} still alive after 15s; forcing stop\"\n\
             try {{ Stop-Process -Id {old_pid} -Force -ErrorAction SilentlyContinue }} catch {{}}\n\
             Start-Sleep -Milliseconds 600\n\
         }}\n\
         $procNames = @('MoraLink', 'moralink-console', 'moralink-node', 'linkctl', 'astmora-node')\n\
         $still = @(Get-Process -Name $procNames -ErrorAction SilentlyContinue | Where-Object {{ $_.Id -ne $PID }})\n\
         if ($still.Count -gt 0) {{\n\
             Log-Update \"Stopping $($still.Count) remaining MoraLink companion process(es)\"\n\
             foreach ($p in $still) {{\n\
                 try {{ Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }} catch {{}}\n\
             }}\n\
             foreach ($im in @('MoraLink.exe','moralink-console.exe','moralink-node.exe','linkctl.exe','astmora-node.exe')) {{\n\
                 try {{ & taskkill.exe /F /IM $im 2>$null | Out-Null }} catch {{}}\n\
             }}\n\
             for ($w = 0; $w -lt 20; $w++) {{\n\
                 $rem = @(Get-Process -Name $procNames -ErrorAction SilentlyContinue | Where-Object {{ $_.Id -ne $PID }})\n\
                 if ($rem.Count -eq 0) {{ break }}\n\
                 Start-Sleep -Milliseconds 200\n\
             }}\n\
         }}\n"
    );

    if is_nsis_installer {
        format!(
            "{common_helpers}\
             $installer = {staged_q}\n\
             $exe = {exe_q}\n\
             $instDir = {inst_dir_q}\n\
             $exitCode = -1\n\
             try {{\n\
                 Log-Update \"Running NSIS silent upgrade: $installer /S /D=$instDir\"\n\
                 $proc = Start-Process -FilePath $installer -ArgumentList \"/S /D=$instDir\" -Wait -PassThru\n\
                 $exitCode = if ($null -eq $proc) {{ 0 }} else {{ $proc.ExitCode }}\n\
                 Log-Update \"NSIS finished with exit code $exitCode\"\n\
             }} catch {{\n\
                 Log-Update \"NSIS launch error: $($_.Exception.Message)\"\n\
             }}\n\
             $launchExe = Join-Path $instDir 'MoraLink.exe'\n\
             if (-not (Test-Path -LiteralPath $launchExe)) {{ $launchExe = $exe }}\n\
             try {{\n\
                 {launch_block}\
             }} catch {{\n\
                 Log-Update \"Relaunch error: $($_.Exception.Message)\"\n\
             }}\n\
             if ($exitCode -eq 0) {{\n\
                 Remove-Item -LiteralPath $installer -Force -ErrorAction SilentlyContinue\n\
             }}\n"
        )
    } else {
        format!(
            "{common_helpers}\
             $staged = {staged_q}\n\
             $exe = {exe_q}\n\
             $instDir = {inst_dir_q}\n\
             $moved = $false\n\
             for ($i = 0; $i -lt 20; $i++) {{\n\
                 try {{\n\
                     Move-Item -LiteralPath $staged -Destination $exe -Force -ErrorAction Stop\n\
                     $moved = $true\n\
                     break\n\
                 }} catch {{\n\
                     Start-Sleep -Milliseconds 500\n\
                 }}\n\
             }}\n\
             Log-Update \"Direct binary swap moved=$moved\"\n\
             $launchExe = $exe\n\
             try {{\n\
                 {launch_block}\
             }} catch {{\n\
                 Log-Update \"Relaunch error: $($_.Exception.Message)\"\n\
             }}\n"
        )
    }
}

fn apply_staged_artifact(
    updater: &SelfUpdater,
    staged_path: &Path,
    current_exe: &Path,
    manifest: &LatestReleaseManifest,
    shutdown_tx: Option<tokio::sync::watch::Sender<bool>>,
    is_desktop_app: bool,
) -> Result<ApplyOutcome, String> {
    #[cfg(target_os = "windows")]
    {
        apply_windows_update(
            updater,
            staged_path,
            current_exe,
            manifest,
            shutdown_tx,
            is_desktop_app,
        )
    }
    #[cfg(all(unix, not(target_env = "ohos")))]
    {
        let _ = (updater, manifest);
        let will_restart = shutdown_tx.is_some();
        apply_unix_update(staged_path, current_exe, shutdown_tx, is_desktop_app)?;
        Ok(if will_restart {
            ApplyOutcome::Restarting
        } else {
            ApplyOutcome::AppliedNoRestart
        })
    }
    #[cfg(not(any(target_os = "windows", all(unix, not(target_env = "ohos")))))]
    {
        let _ = (
            updater,
            staged_path,
            current_exe,
            manifest,
            shutdown_tx,
            is_desktop_app,
        );
        Err("当前平台暂不支持二进制自动替换".to_string())
    }
}

#[cfg(target_os = "windows")]
fn allow_windows_foreground_for_child() {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn AllowSetForegroundWindow(dw_process_id: u32) -> i32;
    }
    const ASFW_ANY: u32 = 0xFFFF_FFFF;
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Polls briefly for a newly spawned interactive installer window belonging to `child_pid`
/// and promotes it cleanly to the foreground (overcoming Windows background tray focus lock).
#[cfg(target_os = "windows")]
fn promote_windows_child_window_to_foreground(child_pid: u32) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn AllowSetForegroundWindow(dw_process_id: u32) -> i32;
        fn EnumWindows(
            lp_enum_func: unsafe extern "system" fn(*mut std::ffi::c_void, isize) -> i32,
            lparam: isize,
        ) -> i32;
        fn GetWindowThreadProcessId(hwnd: *mut std::ffi::c_void, pid: *mut u32) -> u32;
        fn IsWindowVisible(hwnd: *mut std::ffi::c_void) -> i32;
        fn GetWindow(hwnd: *mut std::ffi::c_void, cmd: u32) -> *mut std::ffi::c_void;
        fn GetForegroundWindow() -> *mut std::ffi::c_void;
        fn AttachThreadInput(id_attach: u32, id_attach_to: u32, f_attach: i32) -> i32;
        fn IsIconic(hwnd: *mut std::ffi::c_void) -> i32;
        fn ShowWindow(hwnd: *mut std::ffi::c_void, n_cmd_show: i32) -> i32;
        fn SetWindowPos(
            hwnd: *mut std::ffi::c_void,
            hwnd_insert_after: *mut std::ffi::c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        fn BringWindowToTop(hwnd: *mut std::ffi::c_void) -> i32;
        fn SetForegroundWindow(hwnd: *mut std::ffi::c_void) -> i32;
        fn SetActiveWindow(hwnd: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    #[repr(C)]
    struct SearchCtx {
        target_pid: u32,
        found_hwnd: *mut std::ffi::c_void,
    }

    unsafe extern "system" fn enum_proc(hwnd: *mut std::ffi::c_void, lparam: isize) -> i32 {
        let ctx = unsafe { &mut *(lparam as *mut SearchCtx) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == ctx.target_pid
            && unsafe { IsWindowVisible(hwnd) } != 0
            && unsafe { GetWindow(hwnd, 4 /* GW_OWNER */) }.is_null()
        {
            ctx.found_hwnd = hwnd;
            return 0;
        }
        1
    }

    const ASFW_ANY: u32 = 0xFFFF_FFFF;
    const SW_SHOWNORMAL: i32 = 1;
    const SW_RESTORE: i32 = 9;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_SHOWWINDOW: u32 = 0x0040;
    let hwnd_topmost = (-1isize) as *mut std::ffi::c_void;
    let hwnd_notopmost = (-2isize) as *mut std::ffi::c_void;

    let mut target_hwnd: *mut std::ffi::c_void = std::ptr::null_mut();
    for _ in 0..160 {
        let mut ctx = SearchCtx {
            target_pid: child_pid,
            found_hwnd: std::ptr::null_mut(),
        };
        unsafe {
            let _ = EnumWindows(enum_proc, (&mut ctx as *mut SearchCtx) as isize);
        }
        if !ctx.found_hwnd.is_null() {
            target_hwnd = ctx.found_hwnd;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    if target_hwnd.is_null() {
        return;
    }

    for _ in 0..4 {
        unsafe {
            if GetForegroundWindow() == target_hwnd {
                break;
            }
            let _ = AllowSetForegroundWindow(child_pid);
            let _ = AllowSetForegroundWindow(ASFW_ANY);

            let fg_hwnd = GetForegroundWindow();
            let fg_tid = if !fg_hwnd.is_null() {
                GetWindowThreadProcessId(fg_hwnd, std::ptr::null_mut())
            } else {
                0
            };
            let target_tid = GetWindowThreadProcessId(target_hwnd, std::ptr::null_mut());
            let cur_tid = GetCurrentThreadId();

            let attached_fg = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
            let attached_target = target_tid != 0
                && target_tid != cur_tid
                && target_tid != fg_tid
                && AttachThreadInput(cur_tid, target_tid, 1) != 0;

            let show_cmd = if IsIconic(target_hwnd) != 0 {
                SW_RESTORE
            } else {
                SW_SHOWNORMAL
            };
            let _ = ShowWindow(target_hwnd, show_cmd);
            let _ = SetWindowPos(
                target_hwnd,
                hwnd_topmost,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = SetWindowPos(
                target_hwnd,
                hwnd_notopmost,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = BringWindowToTop(target_hwnd);
            let _ = SetForegroundWindow(target_hwnd);
            let _ = SetActiveWindow(target_hwnd);

            if attached_target {
                let _ = AttachThreadInput(cur_tid, target_tid, 0);
            }
            if attached_fg {
                let _ = AttachThreadInput(cur_tid, fg_tid, 0);
            }
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}

#[cfg(target_os = "windows")]
fn append_windows_update_log(staged_path: &Path, msg: &str) {
    if let Some(dir) = staged_path.parent() {
        let log_path = dir.join("last-update.log");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
        {
            let ts = unix_now_secs();
            let _ = writeln!(f, "[unix:{ts}] {msg}");
        }
    }
}

#[cfg(target_os = "windows")]
fn apply_windows_update(
    updater: &SelfUpdater,
    staged_path: &Path,
    current_exe: &Path,
    manifest: &LatestReleaseManifest,
    shutdown_tx: Option<tokio::sync::watch::Sender<bool>>,
    is_desktop_app: bool,
) -> Result<ApplyOutcome, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| "无法确定当前程序目录".to_string())?;
    let raw_name = if !manifest.filename.trim().is_empty() {
        strip_url_query_and_fragment(manifest.filename.trim())
    } else {
        url_filename_without_query(&manifest.download_url)
    };
    let fname_lower = raw_name.to_ascii_lowercase();
    let is_nsis_installer = fname_lower.contains("setup") && fname_lower.ends_with(".exe");

    // In Windows Desktop GUI mode, launch the verified NSIS installer visibly in the foreground
    // instead of hiding a silent `/S` upgrade behind PowerShell. NSIS's own `StopRunningMoraLinkInstall`
    // gracefully shuts down the running MoraLink instance once the user clicks Install, and if the
    // user cancels the wizard our watcher thread restores `state = "available"` without killing the app.
    if is_nsis_installer && is_desktop_app {
        let clean_staged = strip_windows_verbatim_prefix(staged_path);
        let clean_dir_pb = strip_windows_verbatim_prefix(exe_dir);
        let clean_dir_str = clean_dir_pb.to_string_lossy();
        let clean_dir_trimmed = if clean_dir_str.len() > 3 {
            clean_dir_str.trim_end_matches(['\\', '/'])
        } else {
            clean_dir_str.as_ref()
        };

        allow_windows_foreground_for_child();
        append_windows_update_log(
            &clean_staged,
            &format!(
                "Launching interactive NSIS installer: {} /D={}",
                clean_staged.display(),
                clean_dir_trimmed
            ),
        );
        let mut child = std::process::Command::new(&clean_staged)
            .raw_arg(format!("/D={clean_dir_trimmed}"))
            .creation_flags(CREATE_NEW_PROCESS_GROUP)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("启动 Windows 安装向导失败: {e}"))?;

        let child_pid = child.id();
        std::thread::spawn(move || {
            promote_windows_child_window_to_foreground(child_pid);
        });

        let updater_ref = updater.clone_handle_for_watcher();
        let staged_for_wait = clean_staged.clone();
        let version_name = manifest.version_name.clone();
        std::thread::spawn(move || {
            let status = child.wait();
            let code_desc = match &status {
                Ok(s) => format!("{:?}", s.code()),
                Err(e) => format!("wait_err({e})"),
            };
            append_windows_update_log(
                &staged_for_wait,
                &format!("Interactive NSIS installer exited (status={code_desc})"),
            );
            // If we reach here, the old MoraLink process is still alive (e.g. user cancelled
            // the installer or closed it without shutting down MoraLink). Release `in_flight`
            // and update the UI state cleanly so the user can retry anytime.
            updater_ref.finish_interactive_installer(
                status.as_ref().is_ok_and(|s| s.success()),
                &staged_for_wait,
                &version_name,
            );
        });
        return Ok(ApplyOutcome::InstallerLaunched);
    }

    let orig_args: Vec<String> = std::env::args().skip(1).collect();
    let relaunch_args = compute_relaunch_args(orig_args, is_desktop_app);
    let ps_script = build_windows_update_ps_script(
        staged_path,
        current_exe,
        exe_dir,
        std::process::id(),
        is_nsis_installer,
        shutdown_tx.is_some(),
        &relaunch_args,
    );
    let encoded = encode_powershell_utf16le_base64(&ps_script);

    std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-EncodedCommand",
            &encoded,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("启动 Windows 更新器失败: {e}"))?;

    let will_restart = shutdown_tx.is_some();
    if let Some(tx) = shutdown_tx {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            let _ = tx.send(true);
        });
    }
    Ok(if will_restart {
        ApplyOutcome::Restarting
    } else {
        ApplyOutcome::AppliedNoRestart
    })
}

#[cfg(all(unix, not(target_env = "ohos")))]
fn apply_unix_update(
    staged_path: &Path,
    current_exe: &Path,
    shutdown_tx: Option<tokio::sync::watch::Sender<bool>>,
    is_desktop_app: bool,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;

    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| "无法确定当前程序所在目录".to_string())?;
    let exe_name = current_exe
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("astmora-node");
    let same_fs_tmp = exe_dir.join(format!(".{exe_name}.update.{}", std::process::id()));

    std::fs::copy(staged_path, &same_fs_tmp).map_err(|e| {
        format!(
            "写入目标目录 {} 失败（可能需要写权限或使用 sudo）: {e}",
            exe_dir.display()
        )
    })?;
    let mut perms = std::fs::metadata(&same_fs_tmp)
        .map_err(|e| format!("读取更新文件权限失败: {e}"))?
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&same_fs_tmp, perms)
        .map_err(|e| format!("设置可执行权限失败: {e}"))?;

    if let Err(e) = std::fs::rename(&same_fs_tmp, current_exe) {
        let _ = std::fs::remove_file(&same_fs_tmp);
        return Err(format!("原子替换程序失败 ({}): {e}", current_exe.display()));
    }
    let _ = std::fs::remove_file(staged_path);

    let systemd_managed = !is_desktop_app && std::env::var_os("INVOCATION_ID").is_some();
    let launchd_managed = !is_desktop_app
        && std::env::var("XPC_SERVICE_NAME").ok().is_some_and(|v| {
            let t = v.trim();
            !t.is_empty() && t != "0" && t != "ai.astmora.moralink"
        });
    let managed_by_service = systemd_managed || launchd_managed;

    if let Some(tx) = shutdown_tx {
        let exe_to_relaunch = current_exe.to_path_buf();
        let orig_args: Vec<String> = std::env::args().skip(1).collect();
        let relaunch_args = compute_relaunch_args(orig_args, is_desktop_app);
        let old_pid = std::process::id();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            if !managed_by_service {
                // Spawn a detached helper that polls `kill -0 <old_pid>` up to 15s (every 0.2s)
                // until this process releases its single-instance lock & port, then execs the upgraded binary.
                let mut cmd = std::process::Command::new("sh");
                cmd.arg("-c")
                    .arg(
                        "pid=\"$1\"; shift; i=0; \
                         while [ \"$i\" -lt 75 ] && kill -0 \"$pid\" 2>/dev/null; do \
                           sleep 0.2 2>/dev/null || sleep 1; \
                           i=$((i+1)); \
                         done; \
                         exec \"$@\"",
                    )
                    .arg("--")
                    .arg(old_pid.to_string())
                    .arg(&exe_to_relaunch)
                    .args(&relaunch_args)
                    .process_group(0)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                let _ = cmd.spawn();
            }
            let _ = tx.send(true);
        });
    }
    Ok(())
}

fn load_update_config(state_dir: &Path) -> PersistedUpdateConfig {
    let p = state_dir.join(UPDATE_CONFIG_FILE);
    std::fs::read(&p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_update_config(state_dir: &Path, cfg: &PersistedUpdateConfig) -> Result<(), String> {
    let _ = std::fs::create_dir_all(state_dir);
    let p = state_dir.join(UPDATE_CONFIG_FILE);
    let data = serde_json::to_vec_pretty(cfg).map_err(|e| e.to_string())?;
    std::fs::write(&p, data).map_err(|e| e.to_string())
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn signed_manifest(
        sk: &SigningKey,
        platform: &str,
        channel: &str,
    ) -> LatestReleaseManifest {
        let pk_b64 = B64.encode(sk.verifying_key().to_bytes());
        let mut manifest = LatestReleaseManifest {
            app: "moralink".into(),
            app_name: "MoraLink".into(),
            channel: channel.into(),
            version_code: 15,
            version_name: "0.1.12".into(),
            platform: platform.into(),
            has_update: true,
            force_update: false,
            min_required_code: 0,
            notes: "test".into(),
            download_url: "/dl/moralink/stable/15/linux-x64/moralink".into(),
            filename: "moralink".into(),
            sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            signature: String::new(),
            signing_pubkey: pk_b64,
            size_bytes: 123456,
            published_at: 1_796_000_000,
        };
        let payload = build_release_signing_payload(&manifest);
        let sig = sk.sign(payload.as_bytes());
        manifest.signature = B64.encode(sig.to_bytes());
        manifest
    }

    #[test]
    fn canonical_signing_payload_and_ed25519_verification_roundtrip() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pk_b64 = B64.encode(sk.verifying_key().to_bytes());

        let manifest = signed_manifest(&sk, "linux-x64", "stable");
        let payload = build_release_signing_payload(&manifest);
        assert_eq!(
            payload,
            "astmora-release-v1\nmoralink\nstable\n15\n0.1.12\nlinux-x64\naaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n123456"
        );

        verify_manifest_signature(&manifest, &pk_b64).expect("valid signature must verify");
        verify_manifest_signature_for(&manifest, &pk_b64, Some("linux-x64"), Some("stable"))
            .expect("valid signature with platform/channel must verify");

        // Tampered sha256 must fail signature verification!
        let mut tampered = manifest.clone();
        tampered.sha256 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into();
        assert!(verify_manifest_signature_for(&tampered, &pk_b64, Some("linux-x64"), Some("stable")).is_err());

        // Mismatched server pubkey must be rejected!
        let wrong_pk = B64.encode(SigningKey::from_bytes(&[9u8; 32]).verifying_key().to_bytes());
        assert!(verify_manifest_signature_for(&manifest, &wrong_pk, Some("linux-x64"), Some("stable")).is_err());
    }

    #[test]
    fn verify_manifest_rejects_empty_signature_bad_sha256_zero_size_and_replay() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pk_b64 = B64.encode(sk.verifying_key().to_bytes());
        let valid = signed_manifest(&sk, "linux-x64", "stable");

        // Empty signature must NEVER pass!
        let mut empty_sig = valid.clone();
        empty_sig.signature.clear();
        assert!(verify_manifest_signature(&empty_sig, &pk_b64).is_err());
        assert!(verify_manifest_signature_for(&empty_sig, &pk_b64, Some("linux-x64"), Some("stable")).is_err());

        // Empty sha256 (even if validly signed) must be rejected!
        let mut empty_sha = valid.clone();
        empty_sha.sha256.clear();
        let sig = sk.sign(build_release_signing_payload(&empty_sha).as_bytes());
        empty_sha.signature = B64.encode(sig.to_bytes());
        assert!(verify_manifest_signature(&empty_sha, &pk_b64).is_err());

        // Non-64-hex sha256 (even if validly signed) must be rejected!
        let mut bad_sha = valid.clone();
        bad_sha.sha256 = "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz".into();
        let sig = sk.sign(build_release_signing_payload(&bad_sha).as_bytes());
        bad_sha.signature = B64.encode(sig.to_bytes());
        assert!(verify_manifest_signature(&bad_sha, &pk_b64).is_err());

        // size_bytes == 0 (even if validly signed) must be rejected!
        let mut zero_size = valid.clone();
        zero_size.size_bytes = 0;
        let sig = sk.sign(build_release_signing_payload(&zero_size).as_bytes());
        zero_size.signature = B64.encode(sig.to_bytes());
        assert!(verify_manifest_signature(&zero_size, &pk_b64).is_err());

        // Cross-platform replay: validly signed windows-x64 manifest must fail on linux-x64!
        let win_manifest = signed_manifest(&sk, "windows-x64", "stable");
        assert!(verify_manifest_signature_for(&win_manifest, &pk_b64, Some("linux-x64"), Some("stable")).is_err());

        // Wrong-channel replay: validly signed beta manifest must fail on stable!
        let beta_manifest = signed_manifest(&sk, "linux-x64", "beta");
        assert!(verify_manifest_signature_for(&beta_manifest, &pk_b64, Some("linux-x64"), Some("stable")).is_err());

        // Wrong app slug replay must fail!
        let mut wrong_app = valid.clone();
        wrong_app.app = "other-app".into();
        let sig = sk.sign(build_release_signing_payload(&wrong_app).as_bytes());
        wrong_app.signature = B64.encode(sig.to_bytes());
        assert!(verify_manifest_signature(&wrong_app, &pk_b64).is_err());
    }

    #[test]
    fn base_url_validation_and_query_stripping() {
        assert_eq!(
            validate_base_url("https://releases.example.com/").unwrap(),
            "https://releases.example.com"
        );
        assert!(validate_base_url("ftp://evil.example").is_err());
        assert!(validate_base_url("javascript:alert(1)").is_err());
        assert!(validate_base_url("http://").is_err());
        assert_eq!(
            url_filename_without_query("https://cdn.example/MoraLink-Setup.exe?sig=abc&exp=123"),
            "MoraLink-Setup.exe"
        );
    }

    #[test]
    fn binary_magic_validation_matches_target_platforms() {
        let dir = std::env::temp_dir().join(format!("moralink-magic-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);

        let elf_path = dir.join("elf.bin");
        std::fs::write(&elf_path, b"\x7fELF\x02\x01\x01\x00").unwrap();
        assert!(validate_binary_magic(&elf_path, "linux-x64").is_ok());
        assert!(validate_binary_magic(&elf_path, "windows-x64").is_err());
        assert!(validate_binary_magic(&elf_path, "macos-arm64").is_err());

        let pe_path = dir.join("pe.exe");
        std::fs::write(&pe_path, b"MZ\x90\x00").unwrap();
        assert!(validate_binary_magic(&pe_path, "windows-x64").is_ok());
        assert!(validate_binary_magic(&pe_path, "linux-x64").is_err());

        let macho_path = dir.join("macho.bin");
        std::fs::write(&macho_path, [0xcf, 0xfa, 0xed, 0xfe]).unwrap();
        assert!(validate_binary_magic(&macho_path, "macos-arm64").is_ok());
        assert!(validate_binary_magic(&macho_path, "linux-x64").is_err());

        let html_path = dir.join("err.html");
        std::fs::write(&html_path, b"<html>502 Bad Gateway</html>").unwrap();
        assert!(validate_binary_magic(&html_path, "linux-x64").is_err());
        assert!(validate_binary_magic(&html_path, "windows-x64").is_err());
        assert!(validate_binary_magic(&html_path, "macos-arm64").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_powershell_trampoline_and_relaunch_args() {
        assert_eq!(
            compute_relaunch_args(vec![], true),
            vec!["app".to_string(), "--no-open".to_string()]
        );
        assert_eq!(
            compute_relaunch_args(vec!["app".to_string(), "--tun".to_string()], true),
            vec![
                "app".to_string(),
                "--tun".to_string(),
                "--no-open".to_string()
            ]
        );
        assert_eq!(
            compute_relaunch_args(vec!["run".to_string(), "--tun".to_string()], false),
            vec!["run".to_string(), "--tun".to_string()]
        );

        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\C:\Users\Might\AppData\Local\moralink\MoraLink.exe")),
            PathBuf::from(r"C:\Users\Might\AppData\Local\moralink\MoraLink.exe")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\fileserver\share\MoraLink.exe")),
            PathBuf::from(r"\\fileserver\share\MoraLink.exe")
        );

        let nsis_ps = build_windows_update_ps_script(
            Path::new(r"\\?\C:\Users\O'Brien\AppData\Local\moralink\updates\b18-MoraLink-setup.exe"),
            Path::new(r"\\?\C:\Users\O'Brien\AppData\Local\moralink\MoraLink.exe"),
            Path::new(r"\\?\C:\Users\O'Brien\AppData\Local\moralink\"),
            4242,
            true,
            true,
            &["app".to_string(), "--no-open".to_string()],
        );
        assert!(
            !nsis_ps.contains(r"\\?\"),
            "Windows update PS script must never contain verbatim \\\\?\\ paths: {nsis_ps}"
        );
        assert!(nsis_ps.contains("Wait-Process -Id 4242 -Timeout 15 -ErrorAction SilentlyContinue"));
        assert!(nsis_ps.contains("Stop-Process -Id 4242 -Force -ErrorAction SilentlyContinue"));
        assert!(nsis_ps.contains("Start-Process -FilePath $installer -ArgumentList \"/S /D=$instDir\" -Wait -PassThru"));
        assert!(nsis_ps.contains("Join-Path $instDir 'MoraLink.exe'"));
        assert!(nsis_ps.contains("O''Brien"));
        assert!(nsis_ps.contains("last-update.log"));
        assert!(
            !nsis_ps.contains("ConvertFrom-Json"),
            "Windows PS 5.1 does not unroll ConvertFrom-Json arrays in pipelines"
        );
        assert!(nsis_ps.contains("$launchArgs = @('app', '--no-open')"));
        let enc = encode_powershell_utf16le_base64(&nsis_ps);
        let decoded = B64.decode(&enc).unwrap();
        let units: Vec<u16> = decoded
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(String::from_utf16(&units).unwrap(), nsis_ps);

        let raw_ps = build_windows_update_ps_script(
            Path::new(r"\\?\C:\moralink\updates\b18-MoraLink.exe"),
            Path::new(r"\\?\C:\moralink\MoraLink.exe"),
            Path::new(r"\\?\C:\moralink"),
            999,
            false,
            true,
            &["app".to_string(), "--no-open".to_string()],
        );
        assert!(!raw_ps.contains(r"\\?\"));
        assert!(raw_ps.contains("for ($i = 0; $i -lt 20; $i++)"));
        assert!(raw_ps.contains("Start-Sleep -Milliseconds 500"));
        assert!(raw_ps.contains("Direct binary swap moved=$moved"));
    }

    #[test]
    fn resolve_download_url_handles_relative_and_absolute() {
        assert_eq!(
            resolve_download_url("https://releases.example.com/", "/dl/a/b.exe"),
            "https://releases.example.com/dl/a/b.exe"
        );
        assert_eq!(
            resolve_download_url("https://releases.example.com", "https://cdn.example/b.exe"),
            "https://cdn.example/b.exe"
        );
    }

    #[tokio::test]
    async fn check_now_rejects_unsigned_manifest_and_does_not_persist_failed_override() {
        use axum::{Json, Router, routing::get};

        let tmp = std::env::temp_dir().join(format!(
            "moralink-updater-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        let unsigned_manifest = serde_json::json!({
            "app": "moralink",
            "app_name": "MoraLink",
            "channel": "stable",
            "version_code": 999,
            "version_name": "9.9.9",
            "platform": releases_platform_slug(),
            "has_update": true,
            "download_url": "/dl/moralink",
            "filename": "moralink",
            "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "signature": "",
            "size_bytes": 1024
        });
        let app = Router::new().route(
            "/api/v1/apps/moralink/latest",
            get(move || {
                let body = unsigned_manifest.clone();
                async move { Json(body) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let updater = SelfUpdater::new(tmp.clone());
        let orig_url = updater.snapshot().releases_base_url;
        let fake_url = format!("http://{addr}");

        // Unsigned manifest MUST be rejected in check_now BEFORE storing `latest` or persisting URL!
        let err = updater
            .check_now(Some(&fake_url), false)
            .await
            .expect_err("unsigned manifest must be rejected");
        assert!(err.contains("签名"), "unexpected error: {err}");
        let snap = updater.snapshot();
        assert_eq!(snap.state, "error");
        assert!(snap.latest.is_none(), "spoofed manifest must not be stored");
        assert_eq!(snap.releases_base_url, orig_url);
        assert!(
            !tmp.join(UPDATE_CONFIG_FILE).exists(),
            "failed check must not persist base_url_override"
        );

        // Invalid scheme must be rejected before any network call.
        assert!(
            updater
                .check_now(Some("ftp://evil.example"), false)
                .await
                .is_err()
        );
        assert!(!tmp.join(UPDATE_CONFIG_FILE).exists());

        // `start_apply_in_background` must synchronously transition to `downloading` before returning.
        updater.set_releases_base_url(&fake_url);
        let immediate = updater.start_apply_in_background(true).unwrap();
        assert_eq!(immediate.state, "downloading");
        assert_eq!(immediate.progress, 0);
        assert_eq!(immediate.downloaded_bytes, 0);
        assert!(immediate.error.is_none());

        // Background task fails signature verification -> transitions to `error` & clears `in_flight`.
        for _ in 0..40 {
            if !updater.is_in_flight() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!updater.is_in_flight());
        let after = updater.snapshot();
        assert_eq!(after.state, "error");
        assert!(after.error.is_some());

        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
