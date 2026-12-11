/* core.rs
 *
 * Copyright 2026 Mark
 *
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 *
 * SPDX-License-Identifier: MPL-2.0
 */

//! # Управление процессом ядра sing-box (Daemon Core Manager)
//!
//! Модуль отвечает за:
//! - Управление жизненным циклом дочернего процесса sing-box (запуск, мониторинг, корректное завершение SIGINT/SIGKILL)
//! - 4-уровневую валидацию конфигурации (Semantic Profile, Options, In-daemon Synthesis, Pre-flight sing-box check)
//! - Безопасную запись конфигурации с правами 0600 (/run/vrxx/config.json)
//! - Асинхронное чтение stdout/stderr потоков ядра и парсинг логов ([`parse_singbox_log`])
//! - Автоматическую маршрутизацию и разделение логов по категориям (Core vs Access)

use super::events::{DaemonEvent, EventManager, LogSource};
use super::killswitch::{KillSwitch, KillSwitchPolicy};
use super::supervisor::{self, ReconnectTracker};
pub use crate::protocol::StartProxyRequest;
use crate::protocol::{
    CoreType, DaemonStatus, KillSwitchState, LogLevel, ProtectionLevel, ProtectionStatus,
    ReleaseReason,
};

use nix::sys::signal::{self, Signal};
use nix::unistd::Pid;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{oneshot, Mutex};
use tokio::time::Duration;

/// Определяет путь к файлу конфигурации демона с учетом системных директорий и прав доступа.
pub fn resolve_daemon_config_path() -> PathBuf {
    if let Ok(override_path) = std::env::var("VRXX_CONFIG_PATH") {
        return PathBuf::from(override_path);
    }

    // Вспомогательная функция проверки доступности записи
    let can_write_dir = |dir: &Path| -> bool {
        if !dir.exists() && std::fs::create_dir_all(dir).is_err() {
            return false;
        }
        let test_file = dir.join(".write_test");
        if std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&test_file)
            .is_ok()
        {
            let _ = std::fs::remove_file(&test_file);
            true
        } else {
            false
        }
    };

    // 1. Приоритетный путь: /run/vrxx/config.json (стандарт systemd RuntimeDirectory)
    let run_dir = Path::new("/run/vrxx");
    if can_write_dir(run_dir) {
        return run_dir.join("config.json");
    }

    // 2. Пользовательский runtime directory (/run/user/<uid>/vrxx)
    if let Some(user_run) = dirs::runtime_dir() {
        let dir = user_run.join("vrxx");
        if can_write_dir(&dir) {
            return dir.join("config.json");
        }
    }

    // 3. Fallback: /tmp/vrxx
    let tmp_dir = Path::new("/tmp/vrxx");
    if can_write_dir(tmp_dir) {
        return tmp_dir.join("config.json");
    }

    // 4. Fallback: ~/.config/vrxx
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("vrxx")
        .join("config.json")
}

/// Парсит строку лога из stdout/stderr sing-box, извлекая источник, уровень и очищенное сообщение.
pub fn parse_singbox_log(raw_line: &str) -> (LogSource, LogLevel, String) {
    let clean = crate::logger::clean_ansi(raw_line).trim().to_string();
    if clean.is_empty() {
        return (LogSource::Core, LogLevel::Info, String::new());
    }

    static LOG_REGEX: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = LOG_REGEX.get_or_init(|| {
        regex::Regex::new(r"^(?:[+-]\d{4}\s+)?(?:\d{4}-\d{2}-\d{2}\s+\d{2}:\d{2}:\d{2}\s+)?(?:\[)?([A-Za-z]+)(?:\]|\[\d+\])?\s*")
            .unwrap_or_else(|_| regex::Regex::new("$^").unwrap_or_else(|_| unreachable!()))
    });

    let mut level = LogLevel::Info;
    if let Some(caps) = re.captures(&clean) {
        if let Some(matched_level) = caps.get(1) {
            let lvl_upper = matched_level.as_str().to_uppercase();
            level = match lvl_upper.as_str() {
                "FATAL" | "PANIC" | "ERROR" => LogLevel::Error,
                "WARN" | "WARNING" => LogLevel::Warning,
                "DEBUG" => LogLevel::Debug,
                "TRACE" => LogLevel::Trace,
                "INFO" => LogLevel::Info,
                _ => {
                    let upper = clean.to_uppercase();
                    if upper.contains("FATAL") || upper.contains("PANIC") || upper.contains("ERROR")
                    {
                        LogLevel::Error
                    } else if upper.contains("WARN") || upper.contains("WARNING") {
                        LogLevel::Warning
                    } else if upper.contains("DEBUG") || upper.contains("TRACE") {
                        LogLevel::Debug
                    } else {
                        LogLevel::Info
                    }
                }
            };
        }
    }

    let clean_lower = clean.to_lowercase();
    let is_access = clean_lower.contains("router: match")
        || clean_lower.contains("router: route")
        || clean_lower.contains("accepted ")
        || clean_lower.contains("proxying ")
        || clean_lower.contains("->")
        || clean_lower.contains("connected to ")
        || clean_lower.contains("inbound connection")
        || clean_lower.contains("outbound connection")
        || clean_lower.contains("tunnel:");

    let source = if is_access {
        LogSource::Access
    } else {
        LogSource::Core
    };

    (source, level, clean)
}

/// Хранилище последних зафиксированных счетчиков трафика сессии.
#[derive(Debug, Default)]
struct TelemetryState {
    down_total: u64,
    up_total: u64,
}

/// Основной менеджер жизненного цикла прокси-процесса.
#[derive(Clone)]
pub struct ProxyManager {
    child_pid: Arc<Mutex<Option<u32>>>,
    status: Arc<Mutex<DaemonStatus>>,
    event_manager: Arc<EventManager>,
    stop_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    kill_switch: Arc<KillSwitch>,
    telemetry_handle: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    telemetry_state: Arc<Mutex<TelemetryState>>,
    last_request: Arc<Mutex<Option<StartProxyRequest>>>,
    health_handle: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    reconnect_handle: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    reconnect_tracker: Arc<Mutex<ReconnectTracker>>,
    protection_status: Arc<Mutex<ProtectionStatus>>,
}

impl ProxyManager {
    /// Создает новый экземпляр ProxyManager.
    pub fn new(event_manager: Arc<EventManager>) -> Self {
        Self::new_with_killswitch(event_manager, Arc::new(KillSwitch::from_env()))
    }

    /// Создает новый экземпляр ProxyManager с явно заданным контроллером Kill Switch.
    pub fn new_with_killswitch(
        event_manager: Arc<EventManager>,
        kill_switch: Arc<KillSwitch>,
    ) -> Self {
        Self {
            child_pid: Arc::new(Mutex::new(None)),
            status: Arc::new(Mutex::new(DaemonStatus::Disconnected)),
            event_manager,
            stop_tx: Arc::new(Mutex::new(None)),
            kill_switch,
            telemetry_handle: Arc::new(Mutex::new(None)),
            telemetry_state: Arc::new(Mutex::new(TelemetryState::default())),
            last_request: Arc::new(Mutex::new(None)),
            health_handle: Arc::new(Mutex::new(None)),
            reconnect_handle: Arc::new(Mutex::new(None)),
            reconnect_tracker: Arc::new(Mutex::new(ReconnectTracker::default())),
            protection_status: Arc::new(Mutex::new(ProtectionStatus::default())),
        }
    }

    /// Возвращает ссылку на менеджер Kill Switch.
    pub fn kill_switch(&self) -> &Arc<KillSwitch> {
        &self.kill_switch
    }

    /// Возвращает текущее состояние системного Kill Switch.
    pub async fn get_killswitch_state(&self) -> KillSwitchState {
        self.kill_switch.state().await
    }

    /// Возвращает результат самопроверки защиты туннеля.
    pub async fn get_protection_status(&self) -> ProtectionStatus {
        self.protection_status.lock().await.clone()
    }

    /// Снимает блокировку Kill Switch с указанием причины.
    pub async fn release_killswitch(&self, reason: ReleaseReason) -> anyhow::Result<()> {
        self.kill_switch
            .release(reason)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// Корректно останавливает задачу опроса телеметрии Clash API и рассылает событие нулевой скорости.
    async fn stop_telemetry(&self) {
        if let Some(handle) = self.telemetry_handle.lock().await.take() {
            handle.abort();
        }
        let (down_total, up_total) = {
            let state = self.telemetry_state.lock().await;
            (state.down_total, state.up_total)
        };
        self.event_manager.broadcast(DaemonEvent::Traffic {
            down_speed: 0,
            up_speed: 0,
            down_total,
            up_total,
        });
    }

    /// Возвращает текущий строго типизированный статус ядра.
    pub async fn get_status(&self) -> DaemonStatus {
        let status = self.status.lock().await;
        *status
    }

    /// Проверяет, запущен ли процесс ядра в данный момент.
    pub async fn is_running(&self) -> bool {
        let pid = self.child_pid.lock().await;
        pid.is_some()
    }

    /// Останавливает фоновую задачу health-check.
    async fn stop_health_check(&self) {
        if let Some(handle) = self.health_handle.lock().await.take() {
            handle.abort();
        }
    }

    /// Останавливает фоновую задачу автопереподключения.
    async fn stop_reconnect_loop(&self) {
        if let Some(handle) = self.reconnect_handle.lock().await.take() {
            handle.abort();
        }
    }

    /// Повторяет запуск последнего сохранённого профиля (например, из состояния `Blocked`).
    pub async fn retry_proxy(&self) -> anyhow::Result<()> {
        let req = {
            let guard = self.last_request.lock().await;
            guard.clone()
        }
        .ok_or_else(|| anyhow::anyhow!("No previous proxy configuration to retry"))?;

        self.stop_reconnect_loop().await;
        self.stop_health_check().await;
        {
            let mut tracker = self.reconnect_tracker.lock().await;
            *tracker = ReconnectTracker::new(req.options.max_reconnect_attempts);
        }

        let preserve_ks = self.kill_switch.state().await.engaged;
        if self.is_running().await {
            self.stop_core_only().await;
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        self.launch_core(req, preserve_ks).await
    }

    /// Реакция на пробуждение системы (`PrepareForSleep(false)`): немедленный health-check.
    pub async fn handle_system_resume(&self) {
        if self.get_status().await != DaemonStatus::Connected {
            return;
        }
        let req = {
            let guard = self.last_request.lock().await;
            guard.clone()
        };
        let Some(req) = req else {
            return;
        };
        if !req.options.auto_reconnect {
            return;
        }
        let healthy = supervisor::check_tunnel_health(
            req.options.socks_port,
            &req.options.health_check_urls,
            Duration::from_secs(5),
        )
        .await;
        if !healthy {
            tracing::warn!("Tunnel health check failed after system resume; initiating reconnect");
            self.trigger_reconnect("system_resume").await;
        }
    }

    /// Запускает цикл автопереподключения с backoff, если он ещё не активен.
    pub async fn trigger_reconnect(&self, reason: &str) {
        let mut handle_guard = self.reconnect_handle.lock().await;
        if let Some(existing) = handle_guard.as_ref() {
            if !existing.is_finished() {
                tracing::debug!("Reconnect loop already active, skipping trigger ({reason})");
                return;
            }
        }

        tracing::info!("Scheduling auto-reconnect loop (reason: {reason})");
        let pm = self.clone();
        let handle = tokio::spawn(async move {
            pm.run_reconnect_loop().await;
        });
        *handle_guard = Some(handle);
    }

    fn run_reconnect_loop(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            loop {
                let req = {
                    let guard = self.last_request.lock().await;
                    guard.clone()
                };
                let Some(req) = req else {
                    break;
                };

                let next = {
                    let mut tracker = self.reconnect_tracker.lock().await;
                    tracker.next_attempt()
                };

                let Some((attempt, delay_secs)) = next else {
                    tracing::error!("Auto-reconnect attempts exhausted");
                    let ks_engaged = self.kill_switch.state().await.engaged;
                    let final_status = if ks_engaged {
                        DaemonStatus::Blocked
                    } else {
                        DaemonStatus::Error
                    };
                    {
                        let mut status = self.status.lock().await;
                        *status = final_status;
                        self.event_manager
                            .broadcast(DaemonEvent::StatusChanged(final_status));
                    }
                    break;
                };

                {
                    let mut status = self.status.lock().await;
                    if *status == DaemonStatus::Disconnecting
                        || *status == DaemonStatus::Disconnected
                    {
                        break;
                    }
                    let st = DaemonStatus::Reconnecting {
                        attempt,
                        next_retry_in: delay_secs,
                    };
                    *status = st;
                    self.event_manager.broadcast(DaemonEvent::StatusChanged(st));
                }

                tracing::info!("Auto-reconnect attempt {} in {}s...", attempt, delay_secs);
                tokio::time::sleep(Duration::from_secs(delay_secs)).await;

                {
                    let status = self.status.lock().await;
                    if *status == DaemonStatus::Disconnecting
                        || *status == DaemonStatus::Disconnected
                    {
                        break;
                    }
                }

                if self.is_running().await {
                    self.stop_core_only().await;
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }

                match self.launch_core(req, true).await {
                    Ok(()) => {
                        tracing::info!("Auto-reconnect succeeded on attempt {}", attempt);
                        break;
                    }
                    Err(e) => {
                        tracing::warn!("Auto-reconnect attempt {} failed: {}", attempt, e);
                    }
                }
            }

            let mut handle_guard = self.reconnect_handle.lock().await;
            *handle_guard = None;
        })
    }

    /// Останавливает только дочерний процесс ядра и телеметрию, не трогая Kill Switch.
    async fn stop_core_only(&self) {
        self.stop_health_check().await;
        self.stop_telemetry().await;
        let pid_opt = {
            let guard = self.child_pid.lock().await;
            *guard
        };
        if let Some(pid) = pid_opt {
            #[cfg(unix)]
            {
                let _ = signal::kill(Pid::from_raw(pid as i32), Signal::SIGINT);
            }
            let start = tokio::time::Instant::now();
            let mut exited = false;
            while start.elapsed() < Duration::from_secs(2) {
                #[cfg(unix)]
                {
                    if signal::kill(Pid::from_raw(pid as i32), None).is_err() {
                        exited = true;
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if !exited {
                #[cfg(unix)]
                {
                    let _ = signal::kill(Pid::from_raw(pid as i32), Signal::SIGKILL);
                }
            }
            if let Some(stop_tx) = self.stop_tx.lock().await.take() {
                let _ = stop_tx.send(());
            }
            let mut pid_guard = self.child_pid.lock().await;
            *pid_guard = None;
        }
    }

    /// Запускает процесс ядра с выполнением 4-уровневого конвейера валидации.
    pub async fn start_proxy(&self, request: StartProxyRequest) -> anyhow::Result<()> {
        self.stop_reconnect_loop().await;
        self.stop_health_check().await;
        {
            let mut guard = self.last_request.lock().await;
            *guard = Some(request.clone());
        }
        {
            let mut tracker = self.reconnect_tracker.lock().await;
            *tracker = ReconnectTracker::new(request.options.max_reconnect_attempts);
        }

        if self.is_running().await {
            tracing::warn!(
                "Proxy is already running. Stopping previous process before starting..."
            );
            self.stop_proxy().await?;
            tokio::time::sleep(Duration::from_millis(150)).await;
        }

        self.launch_core(request, false).await
    }

    async fn launch_core(
        &self,
        request: StartProxyRequest,
        preserve_killswitch: bool,
    ) -> anyhow::Result<()> {
        let StartProxyRequest {
            core_type,
            profile,
            options,
        } = request;

        if core_type != CoreType::SingBox {
            anyhow::bail!("Unsupported proxy core type: {:?}", core_type);
        }

        {
            let mut status = self.status.lock().await;
            *status = DaemonStatus::Connecting;
            self.event_manager
                .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Connecting));
        }

        // =========================================================================
        // TIER 1: SEMANTIC PROFILE VALIDATION
        // =========================================================================
        if let Err(e) = profile.validate() {
            let err_msg = format!("Tier 1 profile validation failed: {e}");
            tracing::warn!("{err_msg}");
            {
                let mut status = self.status.lock().await;
                *status = DaemonStatus::Error;
                self.event_manager
                    .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
            }
            anyhow::bail!("{err_msg}");
        }

        // =========================================================================
        // TIER 2: CONFIGURATION OPTIONS VALIDATION
        // =========================================================================
        if let Err(e) = options.validate() {
            let err_msg = format!("Tier 2 configuration options validation failed: {e}");
            tracing::warn!("{err_msg}");
            {
                let mut status = self.status.lock().await;
                *status = DaemonStatus::Error;
                self.event_manager
                    .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
            }
            anyhow::bail!("{err_msg}");
        }

        let bin_path = match super::updater::find_singbox_binary() {
            Some(path) => path,
            None => {
                let err_msg = "sing-box executable not found in system".to_string();
                tracing::error!("{}", err_msg);
                {
                    let mut status = self.status.lock().await;
                    *status = DaemonStatus::Error;
                    self.event_manager
                        .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
                }
                anyhow::bail!("{err_msg}");
            }
        };

        // =========================================================================
        // TIER 3: INTERNAL CONFIG SYNTHESIS & SECURE STAGING WRITE (0600)
        // =========================================================================
        let config_json = crate::domain::singbox_config::build_singbox_config(&profile, &options);
        let config_path = resolve_daemon_config_path();

        if let Some(parent) = config_path.parent() {
            if let Err(e) = tokio::fs::create_dir_all(parent).await {
                let err_msg = format!("Failed to create config directory {:?}: {e}", parent);
                tracing::error!("{err_msg}");
                {
                    let mut status = self.status.lock().await;
                    *status = DaemonStatus::Error;
                    self.event_manager
                        .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
                }
                anyhow::bail!("{err_msg}");
            }
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut opts = std::fs::OpenOptions::new();
            opts.create(true).write(true).truncate(true).mode(0o600);
            let mut file = match opts.open(&config_path) {
                Ok(f) => f,
                Err(e) => {
                    let err_msg = format!(
                        "Failed to open config file {:?} for staging write: {e}",
                        config_path
                    );
                    tracing::error!("{err_msg}");
                    {
                        let mut status = self.status.lock().await;
                        *status = DaemonStatus::Error;
                        self.event_manager
                            .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
                    }
                    anyhow::bail!("{err_msg}");
                }
            };
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&config_path, std::fs::Permissions::from_mode(0o600));
            use std::io::Write;
            if let Err(e) = file
                .write_all(config_json.as_bytes())
                .and_then(|_| file.sync_all())
            {
                let err_msg = format!("Failed to write config content to {:?}: {e}", config_path);
                tracing::error!("{err_msg}");
                let _ = tokio::fs::remove_file(&config_path).await;
                {
                    let mut status = self.status.lock().await;
                    *status = DaemonStatus::Error;
                    self.event_manager
                        .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
                }
                anyhow::bail!("{err_msg}");
            }
        }
        #[cfg(not(unix))]
        {
            if let Err(e) = tokio::fs::write(&config_path, config_json.as_bytes()).await {
                let err_msg = format!("Failed to write config to {:?}: {e}", config_path);
                {
                    let mut status = self.status.lock().await;
                    *status = DaemonStatus::Error;
                    self.event_manager
                        .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
                }
                anyhow::bail!("{err_msg}");
            }
        }

        // =========================================================================
        // TIER 4: NATIVE PRE-FLIGHT VALIDATION (sing-box check -c <file>)
        // =========================================================================
        tracing::debug!(
            "Executing Tier 4 pre-flight check: {:?} check -c {:?}",
            bin_path,
            config_path
        );
        let check_output = tokio::process::Command::new(&bin_path)
            .arg("check")
            .arg("-c")
            .arg(&config_path)
            .env("ENABLE_DEPRECATED_LEGACY_DNS_FAKEIP_OPTIONS", "true")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await;

        match check_output {
            Ok(output) if !output.status.success() => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stdout = String::from_utf8_lossy(&output.stdout);
                let diag = if !stderr.trim().is_empty() {
                    stderr.trim().to_string()
                } else {
                    stdout.trim().to_string()
                };
                tracing::error!("Tier 4 pre-flight check failed:\n{}", diag);
                let _ = tokio::fs::remove_file(&config_path).await;
                {
                    let mut status = self.status.lock().await;
                    *status = DaemonStatus::Error;
                    self.event_manager
                        .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
                }
                anyhow::bail!("Pre-flight check failed (Tier 4): {}", diag);
            }
            Err(e) => {
                let err_msg = format!("Failed to execute pre-flight check command: {e}");
                tracing::error!("{err_msg}");
                let _ = tokio::fs::remove_file(&config_path).await;
                {
                    let mut status = self.status.lock().await;
                    *status = DaemonStatus::Error;
                    self.event_manager
                        .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
                }
                anyhow::bail!("{err_msg}");
            }
            Ok(_) => {
                tracing::info!(
                    "Tier 4 pre-flight validation succeeded for {:?}",
                    config_path
                );
            }
        }

        // =========================================================================
        // 4.5. ПРЕДВАРИТЕЛЬНОЕ ВКЛЮЧЕНИЕ KILL SWITCH (FAIL-CLOSED)
        // =========================================================================
        let mut kill_switch_engaged_here = false;
        if options.tun_mode && options.kill_switch {
            let server_ips = resolve_host_ips(&profile.host, profile.port).await;
            let already_engaged = preserve_killswitch && self.kill_switch.state().await.engaged;

            if already_engaged {
                if !server_ips.is_empty() {
                    if let Err(e) = self.kill_switch.update_server_endpoint(server_ips).await {
                        tracing::warn!("Failed to refresh kill switch server IPs: {e}");
                    }
                }
            } else {
                if let Err(e) = self.kill_switch.probe_nft_bin().await {
                    let err_msg = format!("KillSwitchUnavailable: {e}");
                    tracing::error!("{err_msg}");
                    {
                        let mut status = self.status.lock().await;
                        *status = DaemonStatus::Error;
                        self.event_manager
                            .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
                    }
                    anyhow::bail!("{err_msg}");
                }

                let policy = KillSwitchPolicy {
                    tun_interface: "vrxx-tun".to_string(),
                    routing_mark: crate::domain::singbox_config::SINGBOX_ROUTING_MARK,
                    server_ips,
                    server_port: profile.port,
                    bypass_lan: options.bypass_lan,
                    allow_ipv6_tunnel: !options.disable_ipv6,
                    persistent: options.kill_switch_persistent,
                };

                if let Err(e) = self.kill_switch.engage(policy).await {
                    let err_msg = format!("Failed to engage kill switch: {e}");
                    tracing::error!("{err_msg}");
                    {
                        let mut status = self.status.lock().await;
                        *status = DaemonStatus::Error;
                        self.event_manager
                            .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
                    }
                    anyhow::bail!("{err_msg}");
                }
                kill_switch_engaged_here = true;
            }
        }

        // =========================================================================
        // 5. SUPERVISED PROCESS EXECUTION
        // =========================================================================
        if options.tun_mode {
            let _ = tokio::process::Command::new("ip")
                .args(["link", "del", "vrxx-tun"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
            tracing::debug!("TUN interface cleaned prior to sing-box launch");
        }

        tracing::info!(
            "Starting {:?} core at path: {:?} with config {:?}",
            core_type,
            bin_path,
            config_path
        );

        let mut child = match Command::new(&bin_path)
            .arg("run")
            .arg("-c")
            .arg(&config_path)
            .env("ENABLE_DEPRECATED_LEGACY_DNS_FAKEIP_OPTIONS", "true")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                if kill_switch_engaged_here {
                    let _ = self
                        .kill_switch
                        .release(ReleaseReason::StartupCleanup)
                        .await;
                }
                let mut status = self.status.lock().await;
                *status = DaemonStatus::Error;
                self.event_manager
                    .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
                return Err(e.into());
            }
        };

        let child_pid = child
            .id()
            .ok_or_else(|| anyhow::anyhow!("Failed to obtain child process PID"))?;
        tracing::info!("Core {:?} started with PID: {}", core_type, child_pid);

        {
            let mut pid_guard = self.child_pid.lock().await;
            *pid_guard = Some(child_pid);
        }

        {
            let mut status = self.status.lock().await;
            *status = DaemonStatus::Connected;
            self.event_manager
                .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Connected));
        }

        {
            let mut tracker = self.reconnect_tracker.lock().await;
            tracker.on_connected();
        }

        // Фоновая самопроверка egress-локации строго через туннель (без хранения реального IP)
        if options.protection_check {
            {
                let ks_engaged = self.kill_switch.state().await.engaged;
                let mut prot = self.protection_status.lock().await;
                *prot = ProtectionStatus {
                    level: ProtectionLevel::Checking,
                    egress_country: None,
                    egress_city: None,
                    kill_switch_engaged: ks_engaged,
                    tun_mode: options.tun_mode,
                };
            }
            let prot_arc = self.protection_status.clone();
            let ks_arc = self.kill_switch.clone();
            let socks_port = options.socks_port;
            let tun_mode = options.tun_mode;
            tokio::spawn(async move {
                let info = crate::services::geoip::resolve_egress_location(socks_port).await;
                let ks_engaged = ks_arc.state().await.engaged;
                let mut prot = prot_arc.lock().await;
                if let Some(loc) = info {
                    prot.level = if tun_mode {
                        ProtectionLevel::Protected
                    } else {
                        ProtectionLevel::Warning
                    };
                    prot.egress_country = if loc.country_code.is_empty() {
                        None
                    } else {
                        Some(loc.country_code)
                    };
                    prot.egress_city = if loc.city.is_empty() {
                        None
                    } else {
                        Some(loc.city)
                    };
                    prot.kill_switch_engaged = ks_engaged;
                    prot.tun_mode = tun_mode;
                } else {
                    prot.level = ProtectionLevel::Unverified;
                    prot.kill_switch_engaged = ks_engaged;
                    prot.tun_mode = tun_mode;
                }
            });
        }

        self.stop_health_check().await;
        if options.auto_reconnect && options.health_check_interval_secs > 0 {
            let interval_secs = options.health_check_interval_secs as u64;
            let socks_port = options.socks_port;
            let urls = options.health_check_urls.clone();
            let pm_health = self.clone();
            let health_task = tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
                interval.tick().await;
                let mut consecutive_failures = 0u32;
                loop {
                    interval.tick().await;
                    if pm_health.get_status().await != DaemonStatus::Connected {
                        break;
                    }
                    let ok =
                        supervisor::check_tunnel_health(socks_port, &urls, Duration::from_secs(5))
                            .await;
                    if ok {
                        consecutive_failures = 0;
                    } else {
                        consecutive_failures += 1;
                        tracing::warn!("Tunnel health check failed ({}/2)", consecutive_failures);
                        if consecutive_failures >= 2 {
                            pm_health.trigger_reconnect("health_check_failed").await;
                            break;
                        }
                    }
                }
            });
            *self.health_handle.lock().await = Some(health_task);
        }

        // =========================================================================
        // ЗАПУСК ФОНОВОЙ ТЕЛЕМЕТРИИ CLASH API (127.0.0.1:9090)
        // =========================================================================
        self.stop_telemetry().await;
        {
            let mut state = self.telemetry_state.lock().await;
            *state = TelemetryState::default();
        }

        let telemetry_event_mgr = self.event_manager.clone();
        let telemetry_state_arc = self.telemetry_state.clone();
        let clash_api_base = std::env::var("VRXX_CLASH_API_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:9090".to_string());
        let connections_url = format!("{clash_api_base}/connections");

        let telemetry_task = tokio::spawn(async move {
            let client = match reqwest::Client::builder()
                .timeout(Duration::from_millis(800))
                .connect_timeout(Duration::from_millis(500))
                .no_proxy()
                .build()
            {
                Ok(c) => c,
                Err(e) => {
                    tracing::error!("Failed to create HTTP client for Clash API telemetry: {e}");
                    return;
                }
            };

            let mut interval = tokio::time::interval(Duration::from_millis(1000));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            let mut last_tick = tokio::time::Instant::now();
            let mut prev_down: u64 = 0;
            let mut prev_up: u64 = 0;
            let mut initialized = false;

            loop {
                interval.tick().await;

                match client.get(&connections_url).send().await {
                    Ok(resp) => {
                        if resp.status().is_success() {
                            match resp.json::<serde_json::Value>().await {
                                Ok(json) => {
                                    let down_total = json
                                        .get("downloadTotal")
                                        .or_else(|| json.get("download_total"))
                                        .and_then(|v| v.as_u64())
                                        .unwrap_or(0);
                                    let up_total = json
                                        .get("uploadTotal")
                                        .or_else(|| json.get("upload_total"))
                                        .and_then(|v| v.as_u64())
                                        .unwrap_or(0);

                                    let now = tokio::time::Instant::now();
                                    let dt = now.duration_since(last_tick).as_secs_f64();

                                    let (down_speed, up_speed) = if initialized && dt > 0.0 {
                                        let ds = ((down_total.saturating_sub(prev_down)) as f64
                                            / dt)
                                            .round()
                                            as u64;
                                        let us = ((up_total.saturating_sub(prev_up)) as f64 / dt)
                                            .round()
                                            as u64;
                                        (ds, us)
                                    } else {
                                        (0, 0)
                                    };

                                    prev_down = down_total;
                                    prev_up = up_total;
                                    last_tick = now;
                                    initialized = true;

                                    {
                                        let mut state = telemetry_state_arc.lock().await;
                                        state.down_total = down_total;
                                        state.up_total = up_total;
                                    }

                                    telemetry_event_mgr.broadcast(DaemonEvent::Traffic {
                                        down_speed,
                                        up_speed,
                                        down_total,
                                        up_total,
                                    });
                                }
                                Err(e) => {
                                    tracing::trace!(
                                        "Failed to parse Clash API telemetry JSON: {e}"
                                    );
                                }
                            }
                        } else {
                            tracing::trace!(
                                "Clash API telemetry returned status: {}",
                                resp.status()
                            );
                        }
                    }
                    Err(e) => {
                        if e.is_connect() || e.is_timeout() {
                            tracing::trace!("Clash API telemetry not yet reachable: {e}");
                        } else {
                            tracing::debug!("Error polling Clash API telemetry: {e}");
                        }
                    }
                }
            }
        });

        {
            let mut handle_guard = self.telemetry_handle.lock().await;
            *handle_guard = Some(telemetry_task);
        }

        let log_dir = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("vrxx")
            .join("logs");
        let _ = tokio::fs::create_dir_all(&log_dir).await;
        let log_file_path = log_dir.join("core.log");

        let log_file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_file_path)
            .await
            .ok();
        let log_file_arc = Arc::new(Mutex::new(log_file));

        if let Some(stdout) = child.stdout.take() {
            let event_manager = self.event_manager.clone();
            let log_file_ref = log_file_arc.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let (source, level, clean) = parse_singbox_log(&line);
                    if !clean.is_empty() {
                        event_manager.broadcast(DaemonEvent::Log {
                            source,
                            level,
                            message: clean.clone(),
                        });
                        let mut file_guard = log_file_ref.lock().await;
                        if let Some(file) = file_guard.as_mut() {
                            let _ = file.write_all(format!("{clean}\n").as_bytes()).await;
                        }
                    }
                }
            });
        }

        if let Some(stderr) = child.stderr.take() {
            let event_manager = self.event_manager.clone();
            let log_file_ref = log_file_arc.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let (source, level, clean) = parse_singbox_log(&line);
                    if !clean.is_empty() {
                        event_manager.broadcast(DaemonEvent::Log {
                            source,
                            level,
                            message: clean.clone(),
                        });
                        let mut file_guard = log_file_ref.lock().await;
                        if let Some(file) = file_guard.as_mut() {
                            let _ = file.write_all(format!("{clean}\n").as_bytes()).await;
                        }
                    }
                }
            });
        }

        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        {
            let mut guard = self.stop_tx.lock().await;
            *guard = Some(stop_tx);
        }

        let status_arc = self.status.clone();
        let event_manager = self.event_manager.clone();
        let stop_tx_arc = self.stop_tx.clone();
        let child_pid_arc = self.child_pid.clone();
        let kill_switch_arc = self.kill_switch.clone();
        let telemetry_handle_arc = self.telemetry_handle.clone();
        let telemetry_state_arc = self.telemetry_state.clone();
        let auto_reconnect = options.auto_reconnect;
        let pm_for_exit = self.clone();

        tokio::spawn(async move {
            let mut trigger_reconnect_on_exit = false;
            tokio::select! {
                res = child.wait() => {
                    {
                        let mut guard = stop_tx_arc.lock().await;
                        *guard = None;
                    }
                    match res {
                        Ok(exit_status) => {
                            let mut status = status_arc.lock().await;
                            if *status != DaemonStatus::Disconnecting && *status != DaemonStatus::Disconnected {
                                tracing::warn!(
                                    "Core (PID {}) exited unexpectedly with status: {}",
                                    child_pid,
                                    exit_status
                                );
                                if kill_switch_arc.state().await.engaged {
                                    tracing::warn!(
                                        "Kill switch remains ENGAGED after unexpected core exit to prevent leaks"
                                    );
                                }
                                if auto_reconnect {
                                    trigger_reconnect_on_exit = true;
                                } else {
                                    *status = DaemonStatus::Error;
                                    event_manager
                                        .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
                                }
                            } else {
                                tracing::debug!("Core (PID {}) exited with status: {}", child_pid, exit_status);
                            }
                        }
                        Err(e) => {
                            tracing::error!("Error waiting for core process (PID {}): {}", child_pid, e);
                            let mut status = status_arc.lock().await;
                            if auto_reconnect && *status != DaemonStatus::Disconnecting && *status != DaemonStatus::Disconnected {
                                trigger_reconnect_on_exit = true;
                            } else {
                                *status = DaemonStatus::Error;
                                event_manager
                                    .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Error));
                            }
                        }
                    }
                }
                _ = stop_rx => {
                    tracing::debug!("Received stop signal for core (PID {})", child_pid);
                }
            }

            {
                let mut pid_guard = child_pid_arc.lock().await;
                *pid_guard = None;
            }

            // Остановка телеметрии при завершении процесса ядра
            if let Some(handle) = telemetry_handle_arc.lock().await.take() {
                handle.abort();
            }
            let (down_total, up_total) = {
                let state = telemetry_state_arc.lock().await;
                (state.down_total, state.up_total)
            };
            event_manager.broadcast(DaemonEvent::Traffic {
                down_speed: 0,
                up_speed: 0,
                down_total,
                up_total,
            });

            let _ = tokio::process::Command::new("ip")
                .args(["link", "del", "vrxx-tun"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await;

            tracing::debug!("Background task for core PID {} finished", child_pid);

            if trigger_reconnect_on_exit {
                pm_for_exit.trigger_reconnect("core_exited").await;
            }
        });

        Ok(())
    }

    /// Выполняет корректную остановку процесса ядра sing-box и снимает Kill Switch.
    pub async fn stop_proxy(&self) -> anyhow::Result<()> {
        self.stop_proxy_with_reason(ReleaseReason::UserRequested)
            .await
    }

    /// Выполняет корректную остановку процесса ядра и снимает Kill Switch с указанной причиной.
    pub async fn stop_proxy_with_reason(&self, reason: ReleaseReason) -> anyhow::Result<()> {
        self.stop_reconnect_loop().await;
        self.stop_health_check().await;

        let pid_opt = {
            let guard = self.child_pid.lock().await;
            *guard
        };

        let pid = match pid_opt {
            Some(p) => p,
            None => {
                tracing::debug!("Proxy process is already stopped");
                self.stop_telemetry().await;
                if let Err(e) = self.kill_switch.release(reason).await {
                    tracing::warn!("Failed to release kill switch on stop_proxy: {}", e);
                }
                let mut status = self.status.lock().await;
                *status = DaemonStatus::Disconnected;
                self.event_manager
                    .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Disconnected));
                return Ok(());
            }
        };

        {
            let mut status = self.status.lock().await;
            *status = DaemonStatus::Disconnecting;
            self.event_manager
                .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Disconnecting));
        }

        // Немедленная остановка телеметрии и рассылка нулевой скорости
        self.stop_telemetry().await;

        tracing::info!("Sending SIGINT signal to core process (PID {})...", pid);

        #[cfg(unix)]
        {
            let _ = signal::kill(Pid::from_raw(pid as i32), Signal::SIGINT);
        }

        let start = tokio::time::Instant::now();
        let mut exited = false;

        while start.elapsed() < Duration::from_secs(3) {
            #[cfg(unix)]
            {
                if signal::kill(Pid::from_raw(pid as i32), None).is_err() {
                    exited = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        if !exited {
            tracing::warn!(
                "Core process (PID {}) did not exit on SIGINT. Forcing SIGKILL...",
                pid
            );
            #[cfg(unix)]
            {
                let _ = signal::kill(Pid::from_raw(pid as i32), Signal::SIGKILL);
            }
        }

        if let Some(stop_tx) = self.stop_tx.lock().await.take() {
            let _ = stop_tx.send(());
        }

        {
            let mut pid_guard = self.child_pid.lock().await;
            *pid_guard = None;
        }

        let _ = tokio::process::Command::new("ip")
            .args(["link", "del", "vrxx-tun"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await;

        let config_path = resolve_daemon_config_path();
        let _ = tokio::fs::remove_file(&config_path).await;

        if let Err(e) = self.kill_switch.release(reason).await {
            tracing::warn!("Failed to release kill switch after core stop: {}", e);
        }

        {
            let mut prot = self.protection_status.lock().await;
            *prot = ProtectionStatus::default();
        }

        {
            let mut status = self.status.lock().await;
            *status = DaemonStatus::Disconnected;
            self.event_manager
                .broadcast(DaemonEvent::StatusChanged(DaemonStatus::Disconnected));
        }

        tracing::info!("Proxy stopped successfully");
        Ok(())
    }
}

/// Предварительно резолвит хост прокси-сервера в IP-адреса для правил Kill Switch.
async fn resolve_host_ips(host: &str, port: u16) -> Vec<std::net::IpAddr> {
    if host.is_empty() {
        return Vec::new();
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return vec![ip];
    }
    let effective_port = if port == 0 { 443 } else { port };
    match tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::lookup_host((host, effective_port)),
    )
    .await
    {
        Ok(Ok(addrs)) => {
            let mut ips: Vec<std::net::IpAddr> = addrs.map(|a| a.ip()).collect();
            ips.sort();
            ips.dedup();
            ips
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn test_parse_singbox_log_formats() {
        let (source, level, msg) = parse_singbox_log(
            "+0600 2026-08-15 21:48:00 INFO network: updated default interface wlan0, index 2",
        );
        assert_eq!(level, LogLevel::Info);
        assert_eq!(source, LogSource::Core);
        assert_eq!(
            msg,
            "+0600 2026-08-15 21:48:00 INFO network: updated default interface wlan0, index 2"
        );

        let (source, level, _) = parse_singbox_log(
            "+0600 2026-08-15 21:48:08 DEBUG [2869722053 0ms] dns: lookup domain fra-8dd974.wb-cdn-global.com",
        );
        assert_eq!(level, LogLevel::Debug);
        assert_eq!(source, LogSource::Core);

        let (source, level, _) = parse_singbox_log(
            "+0600 2026-08-15 21:48:08 INFO [2869722053 0ms] inbound/socks[socks-in]: inbound connection from 127.0.0.1:54220",
        );
        assert_eq!(level, LogLevel::Info);
        assert_eq!(source, LogSource::Access);

        // Слово "error" в информационном сообщении НЕ должно вызывать уровень ERROR
        let (_, level_info, _) = parse_singbox_log(
            "+0600 2026-08-15 21:48:00 INFO network: recovered from previous error safely",
        );
        assert_eq!(level_info, LogLevel::Info);
    }

    #[test]
    fn test_parse_singbox_log_access_classification() {
        let (source, _, _) =
            parse_singbox_log("2026-08-15 12:00:00 INFO [TCP] 127.0.0.1:54321 -> 1.1.1.1:443");
        assert_eq!(source, LogSource::Access);

        let (source, _, _) =
            parse_singbox_log("inbound/tun[tun-in] accepted tcp:192.168.1.5:12345");
        assert_eq!(source, LogSource::Access);

        let (source, _, _) =
            parse_singbox_log("router: match[0] rule[1] inbound=socks-in -> proxy");
        assert_eq!(source, LogSource::Access);
    }
}
