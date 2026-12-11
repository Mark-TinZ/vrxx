/* killswitch.rs
 *
 * Copyright 2026 Mark
 *
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 *
 * SPDX-License-Identifier: MPL-2.0
 */

//! # Системный Kill Switch на базе `nftables` (`inet vrxx_killswitch`)
//!
//! Модуль блокирует весь исходящий сетевой трафик вне туннеля `vrxx-tun`,
//! предотвращая утечки реального IP, DNS и IPv6 при падении ядра `sing-box`,
//! обрыве соединения, перезапуске демона или перезагрузке системы.

use crate::domain::singbox_config::SINGBOX_ROUTING_MARK;
use crate::protocol::{KillSwitchState, ReleaseReason};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::process::Stdio;
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Mutex;

pub const KILLSWITCH_TABLE: &str = "vrxx_killswitch";
pub const DEFAULT_STATE_DIR: &str = "/var/lib/vrxx";
pub const DEFAULT_NO_KILLSWITCH_PATH: &str = "/etc/vrxx/no-killswitch";
const ARMED_STATE_FILENAME: &str = "killswitch.armed";

/// Ошибки подсистемы Kill Switch.
#[derive(Debug, Error)]
pub enum KillSwitchError {
    #[error("KillSwitchUnavailable: nftables CLI is unavailable ({0})")]
    NftUnavailable(String),
    #[error("nftables execution failed: {0}")]
    NftExecutionFailed(String),
    #[error("Invalid TUN interface name '{0}'")]
    InvalidInterfaceName(String),
    #[error("Emergency kill switch override file is present")]
    EmergencyOverrideActive,
    #[error("Kill switch I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Политика фильтрации для таблицы `inet vrxx_killswitch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KillSwitchPolicy {
    pub tun_interface: String,
    pub routing_mark: u32,
    pub server_ips: Vec<IpAddr>,
    pub server_port: u16,
    pub bypass_lan: bool,
    pub allow_ipv6_tunnel: bool,
    pub persistent: bool,
}

impl Default for KillSwitchPolicy {
    fn default() -> Self {
        Self {
            tun_interface: "vrxx-tun".to_string(),
            routing_mark: SINGBOX_ROUTING_MARK,
            server_ips: Vec::new(),
            server_port: 0,
            bypass_lan: false,
            allow_ipv6_tunnel: false,
            persistent: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct KillSwitchArmedState {
    policy: KillSwitchPolicy,
}

#[derive(Debug, Default)]
struct KillSwitchInner {
    engaged: bool,
    policy: Option<KillSwitchPolicy>,
    last_release_reason: Option<ReleaseReason>,
}

/// Управляет жизненным циклом таблицы `inet vrxx_killswitch` и персистентным флагом.
#[derive(Debug)]
pub struct KillSwitch {
    nft_bin: PathBuf,
    state_dir: PathBuf,
    no_killswitch_path: PathBuf,
    inner: Mutex<KillSwitchInner>,
}

impl Default for KillSwitch {
    fn default() -> Self {
        Self::from_env()
    }
}

impl KillSwitch {
    /// Создаёт экземпляр с путями из переменных окружения (или системными по умолчанию).
    pub fn from_env() -> Self {
        let nft_bin = std::env::var_os("VRXX_NFT_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("nft"));
        let state_dir = std::env::var_os("VRXX_STATE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_STATE_DIR));
        let no_killswitch_path = std::env::var_os("VRXX_NO_KILLSWITCH_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_NO_KILLSWITCH_PATH));

        Self::with_config(nft_bin, state_dir, no_killswitch_path)
    }

    /// Создаёт экземпляр с явными путями (удобно для изолированных тестов).
    pub fn with_config(nft_bin: PathBuf, state_dir: PathBuf, no_killswitch_path: PathBuf) -> Self {
        Self {
            nft_bin,
            state_dir,
            no_killswitch_path,
            inner: Mutex::new(KillSwitchInner::default()),
        }
    }

    fn armed_file_path(&self) -> PathBuf {
        self.state_dir.join(ARMED_STATE_FILENAME)
    }

    /// Проверяет доступность бинарника `nft` в системе.
    pub async fn probe_nft() -> Result<String, KillSwitchError> {
        let ks = Self::from_env();
        ks.probe_nft_bin().await
    }

    /// Проверяет доступность настроенного бинарника `nft`.
    pub async fn probe_nft_bin(&self) -> Result<String, KillSwitchError> {
        let output = Command::new(&self.nft_bin)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| KillSwitchError::NftUnavailable(e.to_string()))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(KillSwitchError::NftUnavailable(stderr));
        }

        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Включает или атомарно обновляет блокировку Kill Switch.
    pub async fn engage(&self, policy: KillSwitchPolicy) -> Result<(), KillSwitchError> {
        if self.no_killswitch_path.exists() {
            tracing::warn!(
                "Emergency override file {:?} exists; refusing to engage kill switch",
                self.no_killswitch_path
            );
            return Err(KillSwitchError::EmergencyOverrideActive);
        }

        let script = render_ruleset(&policy)?;
        self.apply_nft_script(&script).await?;

        if policy.persistent {
            tokio::fs::create_dir_all(&self.state_dir).await?;
            let armed = KillSwitchArmedState {
                policy: policy.clone(),
            };
            let json = serde_json::to_vec_pretty(&armed)
                .map_err(|e| KillSwitchError::NftExecutionFailed(e.to_string()))?;
            let tmp_path = self.state_dir.join("killswitch.armed.tmp");
            tokio::fs::write(&tmp_path, json).await?;
            tokio::fs::rename(&tmp_path, self.armed_file_path()).await?;
        } else {
            let _ = tokio::fs::remove_file(self.armed_file_path()).await;
        }

        let mut inner = self.inner.lock().await;
        inner.engaged = true;
        inner.policy = Some(policy);
        tracing::info!("Kill switch engaged (table inet {})", KILLSWITCH_TABLE);
        Ok(())
    }

    /// Атомарно обновляет список IP-адресов VPN-сервера, если Kill Switch активен.
    pub async fn update_server_endpoint(&self, ips: Vec<IpAddr>) -> Result<(), KillSwitchError> {
        let mut policy = {
            let inner = self.inner.lock().await;
            if !inner.engaged {
                return Ok(());
            }
            match &inner.policy {
                Some(p) => p.clone(),
                None => return Ok(()),
            }
        };

        policy.server_ips = ips;
        self.engage(policy).await
    }

    /// Идемпотентно снимает блокировку Kill Switch и удаляет персистентный флаг.
    pub async fn release(&self, reason: ReleaseReason) -> Result<(), KillSwitchError> {
        let output = Command::new(&self.nft_bin)
            .args(["delete", "table", "inet", KILLSWITCH_TABLE])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await;

        match output {
            Ok(out) if !out.status.success() => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                if !stderr.contains("No such file or directory")
                    && !stderr.contains("does not exist")
                {
                    tracing::warn!(
                        "nft delete table inet {} returned error: {}",
                        KILLSWITCH_TABLE,
                        stderr.trim()
                    );
                }
            }
            Err(e) => {
                tracing::warn!("Failed to execute nft during release: {}", e);
            }
            Ok(_) => {}
        }

        if let Err(e) = tokio::fs::remove_file(self.armed_file_path()).await {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("Failed to remove armed state file: {}", e);
            }
        }

        let mut inner = self.inner.lock().await;
        inner.engaged = false;
        inner.policy = None;
        inner.last_release_reason = Some(reason);
        tracing::info!("Kill switch released (reason: {:?})", reason);
        Ok(())
    }

    /// Возвращает текущее состояние Kill Switch (включая доступность `nft` и счётчик дропов).
    pub async fn state(&self) -> KillSwitchState {
        let nft_available = self.probe_nft_bin().await.is_ok();
        let (engaged, persistent, last_release_reason) = {
            let inner = self.inner.lock().await;
            (
                inner.engaged,
                inner.policy.as_ref().is_some_and(|p| p.persistent),
                inner.last_release_reason,
            )
        };

        let dropped_packets = if engaged && nft_available {
            self.read_dropped_counter().await.unwrap_or(0)
        } else {
            0
        };

        KillSwitchState {
            engaged,
            persistent,
            nft_available,
            dropped_packets,
            last_release_reason,
        }
    }

    /// Проверяет персистентный флаг при старте демона и восстанавливает (или снимает) блокировку.
    pub async fn reconcile_on_startup(&self) -> Result<(), KillSwitchError> {
        if self.no_killswitch_path.exists() {
            tracing::warn!(
                "Found emergency override {:?}; releasing kill switch on startup",
                self.no_killswitch_path
            );
            return self.release(ReleaseReason::EmergencyOverride).await;
        }

        let armed_path = self.armed_file_path();
        if !armed_path.exists() {
            return Ok(());
        }

        let content = tokio::fs::read(&armed_path).await?;
        let armed: KillSwitchArmedState = serde_json::from_slice(&content)
            .map_err(|e| KillSwitchError::NftExecutionFailed(e.to_string()))?;

        tracing::info!("Restoring persistent kill switch from {:?}", armed_path);
        self.engage(armed.policy).await
    }

    /// Аварийное снятие блокировки из CLI (`--release-killswitch`) без запущенного демона.
    pub async fn force_release_cli() -> Result<(), KillSwitchError> {
        let ks = Self::from_env();
        ks.release(ReleaseReason::EmergencyOverride).await
    }

    async fn apply_nft_script(&self, script: &str) -> Result<(), KillSwitchError> {
        let mut child = Command::new(&self.nft_bin)
            .args(["-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| KillSwitchError::NftUnavailable(e.to_string()))?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(script.as_bytes()).await?;
            stdin.shutdown().await?;
        }

        let output = child.wait_with_output().await?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(KillSwitchError::NftExecutionFailed(stderr));
        }

        Ok(())
    }

    async fn read_dropped_counter(&self) -> Option<u64> {
        let output = Command::new(&self.nft_bin)
            .args([
                "-j",
                "list",
                "counter",
                "inet",
                KILLSWITCH_TABLE,
                "dropped_packets",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
            .ok()?;

        if !output.status.success() {
            return None;
        }

        let json: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
        json.get("nftables")?
            .as_array()?
            .iter()
            .find_map(|item| item.get("counter")?.get("packets")?.as_u64())
    }
}

/// Валидирует имя сетевого интерфейса (защита от инъекций в nft-скрипт).
fn validate_interface_name(name: &str) -> Result<(), KillSwitchError> {
    if name.is_empty()
        || name.len() > 15
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(KillSwitchError::InvalidInterfaceName(name.to_string()));
    }
    Ok(())
}

/// Генерирует атомарный скрипт `nftables` для таблицы `inet vrxx_killswitch`.
pub fn render_ruleset(policy: &KillSwitchPolicy) -> Result<String, KillSwitchError> {
    validate_interface_name(&policy.tun_interface)?;

    let mut v4_ips: Vec<Ipv4Addr> = policy
        .server_ips
        .iter()
        .filter_map(|ip| match ip {
            IpAddr::V4(v4) => Some(*v4),
            IpAddr::V6(_) => None,
        })
        .collect();
    v4_ips.sort();
    v4_ips.dedup();

    let mut v6_ips: Vec<Ipv6Addr> = policy
        .server_ips
        .iter()
        .filter_map(|ip| match ip {
            IpAddr::V6(v6) => Some(*v6),
            IpAddr::V4(_) => None,
        })
        .collect();
    v6_ips.sort();
    v6_ips.dedup();

    let mut out = String::new();
    let _ = writeln!(out, "table inet {KILLSWITCH_TABLE} {{}}");
    let _ = writeln!(out, "flush table inet {KILLSWITCH_TABLE}");
    let _ = writeln!(out, "table inet {KILLSWITCH_TABLE} {{");
    let _ = writeln!(out, "    counter dropped_packets {{}}");

    if !v4_ips.is_empty() {
        let joined: Vec<String> = v4_ips.iter().map(ToString::to_string).collect();
        let _ = writeln!(out, "    set server_ips_v4 {{");
        let _ = writeln!(out, "        type ipv4_addr");
        let _ = writeln!(out, "        elements = {{ {} }}", joined.join(", "));
        let _ = writeln!(out, "    }}");
    }

    if policy.allow_ipv6_tunnel && !v6_ips.is_empty() {
        let joined: Vec<String> = v6_ips.iter().map(ToString::to_string).collect();
        let _ = writeln!(out, "    set server_ips_v6 {{");
        let _ = writeln!(out, "        type ipv6_addr");
        let _ = writeln!(out, "        elements = {{ {} }}", joined.join(", "));
        let _ = writeln!(out, "    }}");
    }

    let _ = writeln!(out, "    chain output {{");
    let _ = writeln!(
        out,
        "        type filter hook output priority -100; policy drop;"
    );
    let _ = writeln!(out, "        oifname \"lo\" accept");

    if !policy.allow_ipv6_tunnel {
        let _ = writeln!(
            out,
            "        meta nfproto ipv6 counter name dropped_packets drop"
        );
    }

    let _ = writeln!(out, "        oifname \"{}\" accept", policy.tun_interface);
    let _ = writeln!(
        out,
        "        meta mark 0x{:08x} accept",
        policy.routing_mark
    );
    let _ = writeln!(out, "        udp sport 68 udp dport 67 accept");

    if policy.bypass_lan {
        let _ = writeln!(
            out,
            "        ip daddr {{ 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16 }} accept"
        );
    }

    if !v4_ips.is_empty() && policy.server_port > 0 {
        let _ = writeln!(
            out,
            "        ip daddr @server_ips_v4 tcp dport {} accept",
            policy.server_port
        );
        let _ = writeln!(
            out,
            "        ip daddr @server_ips_v4 udp dport {} accept",
            policy.server_port
        );
    }

    if policy.allow_ipv6_tunnel && !v6_ips.is_empty() && policy.server_port > 0 {
        let _ = writeln!(
            out,
            "        ip6 daddr @server_ips_v6 tcp dport {} accept",
            policy.server_port
        );
        let _ = writeln!(
            out,
            "        ip6 daddr @server_ips_v6 udp dport {} accept",
            policy.server_port
        );
    }

    let _ = writeln!(out, "        counter name dropped_packets drop");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn test_render_ruleset_strict_ipv4_blocks_ipv6() {
        let policy = KillSwitchPolicy {
            server_ips: vec!["203.0.113.10".parse().unwrap()],
            server_port: 443,
            bypass_lan: false,
            allow_ipv6_tunnel: false,
            ..Default::default()
        };

        let rules = render_ruleset(&policy).unwrap();
        assert!(rules.contains("table inet vrxx_killswitch"));
        assert!(rules.contains("meta nfproto ipv6 counter name dropped_packets drop"));
        assert!(rules.contains("oifname \"vrxx-tun\" accept"));
        assert!(rules.contains("meta mark 0x00000255 accept"));
        assert!(rules.contains("ip daddr @server_ips_v4 tcp dport 443 accept"));
        assert!(!rules.contains("192.168.0.0/16"));
    }

    #[test]
    fn test_render_ruleset_bypass_lan_and_server_ips() {
        let policy = KillSwitchPolicy {
            server_ips: vec![
                "198.51.100.2".parse().unwrap(),
                "198.51.100.1".parse().unwrap(),
            ],
            server_port: 8443,
            bypass_lan: true,
            allow_ipv6_tunnel: false,
            ..Default::default()
        };

        let rules = render_ruleset(&policy).unwrap();
        assert!(rules.contains("elements = { 198.51.100.1, 198.51.100.2 }"));
        assert!(rules.contains("10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16"));
        assert!(rules.contains("ip daddr @server_ips_v4 udp dport 8443 accept"));
    }

    #[test]
    fn test_render_ruleset_ipv6_tunnel_enabled() {
        let policy = KillSwitchPolicy {
            server_ips: vec!["2001:db8::1".parse().unwrap()],
            server_port: 443,
            allow_ipv6_tunnel: true,
            ..Default::default()
        };

        let rules = render_ruleset(&policy).unwrap();
        assert!(!rules.contains("meta nfproto ipv6 counter name dropped_packets drop"));
        assert!(rules.contains("set server_ips_v6"));
        assert!(rules.contains("ip6 daddr @server_ips_v6 tcp dport 443 accept"));
    }

    #[test]
    fn test_render_ruleset_rejects_invalid_interface_name() {
        let policy = KillSwitchPolicy {
            tun_interface: "vrxx-tun; drop".to_string(),
            ..Default::default()
        };

        assert!(matches!(
            render_ruleset(&policy),
            Err(KillSwitchError::InvalidInterfaceName(_))
        ));
    }

    #[tokio::test]
    async fn test_armed_state_persistence_and_no_killswitch_override() {
        let temp = tempfile::tempdir().unwrap();
        let fake_nft = temp.path().join("fake-nft");
        std::fs::write(
            &fake_nft,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"nftables v1.0.9\"; exit 0; fi\nif [ \"$1\" = \"-f\" ]; then cat >/dev/null; fi\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_nft, std::fs::Permissions::from_mode(0o755)).unwrap();

        let state_dir = temp.path().join("state");
        let override_file = temp.path().join("no-killswitch");

        let ks =
            KillSwitch::with_config(fake_nft.clone(), state_dir.clone(), override_file.clone());
        let policy = KillSwitchPolicy {
            server_ips: vec!["198.51.100.5".parse().unwrap()],
            server_port: 443,
            persistent: true,
            ..Default::default()
        };

        ks.engage(policy).await.unwrap();
        assert!(state_dir.join("killswitch.armed").exists());
        assert!(ks.state().await.engaged);

        // При наличии emergency override файла reconcile_on_startup должен снять блокировку
        std::fs::write(&override_file, "1").unwrap();
        ks.reconcile_on_startup().await.unwrap();
        assert!(!state_dir.join("killswitch.armed").exists());
        assert!(!ks.state().await.engaged);
    }
}
