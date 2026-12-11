/* supervisor.rs
 *
 * Copyright 2026 Mark
 *
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 *
 * SPDX-License-Identifier: MPL-2.0
 */

//! # Супервизор устойчивости соединения (Reconnect, Health-Check, Power Events)
//!
//! Модуль реализует:
//! - Экспоненциальный backoff с jitter для автопереподключения (`1 → 2 → 4 → 8 → 16 → 30 с`)
//! - Трекер попыток [`ReconnectTracker`] со сбросом счётчика после стабильной работы (≥ 60 с)
//! - Сквозной health-check через локальный SOCKS-туннель [`check_tunnel_health`]
//! - Подписку на системный сигнал пробуждения `org.freedesktop.login1.Manager.PrepareForSleep`

use futures_util::stream::StreamExt;
use std::future::Future;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_BACKOFF_SECS: u64 = 30;
const STABLE_CONNECTION_RESET_SECS: u64 = 60;

/// Вычисляет задержку (в секундах) для попытки `attempt` (1-based) с заданной долей jitter.
///
/// Базовая последовательность: 1 → 2 → 4 → 8 → 16 → 30 (макс).
/// `jitter_fraction` ожидается в диапазоне `[-0.20, 0.20]`.
pub fn calculate_backoff_secs(attempt: u32, jitter_fraction: f64) -> u64 {
    let exp = attempt.saturating_sub(1).min(5);
    let base = 1u64.checked_shl(exp).unwrap_or(MAX_BACKOFF_SECS);
    let capped = base.min(MAX_BACKOFF_SECS) as f64;
    let clamped_jitter = jitter_fraction.clamp(-0.20, 0.20);
    let adjusted = (capped * (1.0 + clamped_jitter)).round();
    (adjusted as u64).max(1)
}

/// Возвращает задержку backoff с псевдослучайным jitter ±20%.
pub fn next_backoff_secs(attempt: u32) -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    // Отображаем [0..999] в [-0.20 .. +0.20]
    let unit = ((nanos % 1000) as f64) / 999.0;
    let jitter = (unit * 2.0 - 1.0) * 0.20;
    calculate_backoff_secs(attempt, jitter)
}

/// Трекер попыток автопереподключения и времени стабильной работы.
#[derive(Debug, Clone)]
pub struct ReconnectTracker {
    attempt: u32,
    max_attempts: u32,
    connected_since: Option<Instant>,
    stable_reset_secs: u64,
}

impl Default for ReconnectTracker {
    fn default() -> Self {
        Self::new(10)
    }
}

impl ReconnectTracker {
    pub fn new(max_attempts: u32) -> Self {
        Self {
            attempt: 0,
            max_attempts,
            connected_since: None,
            stable_reset_secs: STABLE_CONNECTION_RESET_SECS,
        }
    }

    /// Фиксирует момент успешного подключения.
    pub fn on_connected(&mut self) {
        self.connected_since = Some(Instant::now());
    }

    /// Полностью сбрасывает счётчик попыток.
    pub fn reset(&mut self) {
        self.attempt = 0;
        self.connected_since = None;
    }

    /// Запрашивает следующую попытку: возвращает `Some((attempt, delay_secs))` или `None`,
    /// если лимит `max_attempts` исчерпан.
    pub fn next_attempt(&mut self) -> Option<(u32, u64)> {
        if let Some(since) = self.connected_since.take() {
            if since.elapsed() >= Duration::from_secs(self.stable_reset_secs) {
                self.attempt = 0;
            }
        }

        if self.attempt >= self.max_attempts {
            return None;
        }

        self.attempt += 1;
        let delay = next_backoff_secs(self.attempt);
        Some((self.attempt, delay))
    }

    pub fn current_attempt(&self) -> u32 {
        self.attempt
    }
}

/// Проверяет сквозную связность через локальный SOCKS5-inbound запущенного ядра.
///
/// Все запросы идут строго через `socks5h://127.0.0.1:<socks_port>`, не раскрывая реальный IP.
pub async fn check_tunnel_health(socks_port: u16, urls: &[String], timeout: Duration) -> bool {
    if urls.is_empty() {
        return true;
    }

    let proxy_url = format!("socks5h://127.0.0.1:{socks_port}");
    let proxy = match reqwest::Proxy::all(&proxy_url) {
        Ok(p) => p,
        Err(e) => {
            tracing::debug!("Health-check proxy creation error: {e}");
            return false;
        }
    };

    let client = match reqwest::Client::builder()
        .proxy(proxy)
        .timeout(timeout)
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::debug!("Health-check client build error: {e}");
            return false;
        }
    };

    for url in urls {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            continue;
        }
        match client.head(trimmed).send().await {
            Ok(resp) if resp.status().is_success() || resp.status().as_u16() == 204 => {
                return true;
            }
            Ok(resp) if resp.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED => {
                if let Ok(get_resp) = client.get(trimmed).send().await {
                    if get_resp.status().is_success() || get_resp.status().as_u16() == 204 {
                        return true;
                    }
                }
            }
            Ok(resp) => {
                tracing::debug!(
                    "Health-check URL {} returned status {}",
                    trimmed,
                    resp.status()
                );
            }
            Err(e) => {
                tracing::debug!("Health-check URL {} failed: {}", trimmed, e);
            }
        }
    }

    false
}

#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Login1Manager {
    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;
}

/// Запускает фоновый слушатель D-Bus сигнала `PrepareForSleep` в системном демоне.
///
/// При пробуждении (`start == false`) вызывает `on_resume()`.
pub fn spawn_sleep_monitor<F, Fut>(on_resume: F) -> tokio::task::JoinHandle<()>
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        let conn = match zbus::Connection::system().await {
            Ok(c) => c,
            Err(e) => {
                tracing::debug!(
                    "System D-Bus unavailable for PrepareForSleep monitor (container/headless?): {e}"
                );
                return;
            }
        };

        let proxy = match Login1ManagerProxy::new(&conn).await {
            Ok(p) => p,
            Err(e) => {
                tracing::debug!("Failed to create logind proxy for sleep monitor: {e}");
                return;
            }
        };

        let mut stream = match proxy.receive_prepare_for_sleep().await {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!("Failed to subscribe to PrepareForSleep signal: {e}");
                return;
            }
        };

        tracing::info!("Daemon D-Bus PrepareForSleep monitor active");
        while let Some(signal) = stream.next().await {
            if let Ok(args) = signal.args() {
                if !args.start {
                    tracing::info!("System resumed from sleep; triggering tunnel health check");
                    on_resume().await;
                } else {
                    tracing::debug!("System entering sleep state (PrepareForSleep=true)");
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_backoff_sequence_and_cap() {
        assert_eq!(calculate_backoff_secs(1, 0.0), 1);
        assert_eq!(calculate_backoff_secs(2, 0.0), 2);
        assert_eq!(calculate_backoff_secs(3, 0.0), 4);
        assert_eq!(calculate_backoff_secs(4, 0.0), 8);
        assert_eq!(calculate_backoff_secs(5, 0.0), 16);
        assert_eq!(calculate_backoff_secs(6, 0.0), 30);
        assert_eq!(calculate_backoff_secs(10, 0.0), 30);
    }

    #[test]
    fn test_backoff_jitter_bounds() {
        for attempt in 1..=10 {
            let low = calculate_backoff_secs(attempt, -0.20);
            let high = calculate_backoff_secs(attempt, 0.20);
            assert!(low >= 1);
            assert!(high <= 36);
            assert!(low <= high);
        }
    }

    #[test]
    fn test_reconnect_tracker_exhaustion_and_stable_reset() {
        let mut tracker = ReconnectTracker::new(2);
        assert_eq!(tracker.next_attempt().map(|(a, _)| a), Some(1));
        assert_eq!(tracker.next_attempt().map(|(a, _)| a), Some(2));
        assert_eq!(tracker.next_attempt(), None);

        // Эмуляция стабильного соединения (stable_reset_secs = 0 для теста)
        tracker.stable_reset_secs = 0;
        tracker.on_connected();
        assert_eq!(tracker.next_attempt().map(|(a, _)| a), Some(1));
    }
}
