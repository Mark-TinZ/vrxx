/* network.rs
 *
 * Copyright 2026 Mark
 *
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 *
 * SPDX-License-Identifier: MPL-2.0
 */

//! # Процедуры самовосстановления сети (Network & Self-Healing)
//!
//! Модуль отвечает за процедуры самовосстановления (Self-Healing) при старте демона:
//! - Удаление зависших сиротских интерфейсов `vrxx-tun`
//! - Очистку устаревших правил `ip rule table 100` и `table 2022` (sing-box 1.13+)
//! - Сброс системных настроек GNOME proxy в `none` при аварийном завершении

use anyhow::Result;

/// Функция самовосстановления сети (Self-Healing).
/// Выполняется при старте демона `vrxx-daemon`:
/// 1. Удаление подвисших/сиротских интерфейсов `vrxx-tun`.
/// 2. Очистка подвисших правил таблицы маршрутизации (`ip rule del table 100` и `2022`).
/// 3. Сброс `org.gnome.system.proxy mode` на `"none"`, если прокси не подключен.
pub async fn self_heal() -> Result<()> {
    tracing::info!("Running network self-healing procedures...");

    // 1. Проверка наличия и удаление сиротских интерфейсов vrxx-tun
    let status_del_tun = tokio::process::Command::new("ip")
        .args(["link", "del", "vrxx-tun"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;

    match status_del_tun {
        Ok(st) if st.success() => {
            tracing::info!("Self-Healing: Removed orphaned vrxx-tun interface.");
        }
        _ => {
            tracing::debug!("Self-Healing: No orphaned vrxx-tun interfaces found.");
        }
    }

    // 2. Очистка зависших правил таблиц маршрутизации (100 — наследие, 2022 — sing-box 1.13+)
    let mut cleaned_rules = 0;
    for table in ["100", "2022"] {
        loop {
            let status = tokio::process::Command::new("ip")
                .args(["rule", "del", "table", table])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await;

            match status {
                Ok(st) if st.success() => {
                    cleaned_rules += 1;
                }
                _ => break,
            }
        }
    }
    if cleaned_rules > 0 {
        tracing::info!(
            "Self-Healing: Removed {} stale routing table (100/2022) rules.",
            cleaned_rules
        );
    } else {
        tracing::debug!("Self-Healing: No stale routing table (100/2022) rules found.");
    }

    // 3. Проверка org.gnome.system.proxy mode. Если демон не подключен, сброс режима на "none".
    reset_gnome_proxy_if_disconnected().await;

    Ok(())
}

/// Сбрасывает режим системного прокси GNOME в 'none', если отсутствует активное соединение.
pub async fn reset_gnome_proxy_if_disconnected() {
    // Проверяем доступность сессионной шины D-Bus
    if std::env::var("DBUS_SESSION_BUS_ADDRESS").is_err() {
        tracing::debug!("Self-Healing: DBUS_SESSION_BUS_ADDRESS is not set, skipping GNOME proxy reset in headless context");
        return;
    }

    let output = tokio::process::Command::new("gsettings")
        .args(["get", "org.gnome.system.proxy", "mode"])
        .output()
        .await;

    if let Ok(out) = output {
        let mode_str = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !mode_str.contains("'none'") && !mode_str.is_empty() {
            tracing::warn!(
                "Self-Healing: GNOME proxy mode was set to {}, resetting to 'none'",
                mode_str
            );
            let set_res = tokio::process::Command::new("gsettings")
                .args(["set", "org.gnome.system.proxy", "mode", "none"])
                .status()
                .await;
            if let Err(e) = set_res {
                tracing::error!("Self-Healing: Failed to reset GNOME proxy mode: {}", e);
            }
        }
    }
}
