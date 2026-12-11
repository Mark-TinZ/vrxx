/* singbox_config.rs
 *
 * Copyright 2026 Mark
 *
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 *
 * SPDX-License-Identifier: MPL-2.0
 */

//! # Генератор конфигураций сетевого ядра sing-box (Sing-Box 1.13.18+ Config Builder)
//!
//! Модуль отвечает за:
//! - Формирование валидного JSON-документа конфигурации `sing-box` современной спецификации (1.13.18+)
//! - Использование актуального формата DNS (`type: "https"`, `type: "local"`, `type: "fakeip"`)
//! - Безопасную маршрутизацию доменов через `route.default_domain_resolver = "local-dns"`
//! - Перехват DNS-запросов через `action: "hijack-dns"` в `route.rules`
//! - Генерацию изолированных микро-конфигураций (L7 Probe) для проверки работоспособности ключей

use crate::domain::key_parser::ParsedKey;
use crate::protocol::{BlockStunMode, DaemonConfigOptions, DomainStrategy, Ipv6Mode, RoutingMode};
use crate::settings::AppSettings;
use serde_json::json;
use std::str::FromStr;

/// Описание SRS rule-sets для страны в режиме умной маршрутизации.
#[derive(Debug, Clone, Copy)]
pub struct CountrySrsSpec {
    pub code: &'static str,
    pub geosite_tag: &'static str,
    pub geosite_file: &'static str,
    pub geosite_url: &'static str,
    pub geoip_tag: &'static str,
    pub geoip_file: &'static str,
    pub geoip_url: &'static str,
}

/// Поддерживаемые страны для быстрой SRS-маршрутизации.
pub const SUPPORTED_COUNTRIES: &[CountrySrsSpec] = &[
    CountrySrsSpec {
        code: "ru",
        geosite_tag: "geosite-ru",
        geosite_file: "geosite-ru.srs",
        geosite_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geosite/category-ru.srs",
        geoip_tag: "geoip-ru",
        geoip_file: "geoip-ru.srs",
        geoip_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geoip/ru.srs",
    },
    CountrySrsSpec {
        code: "cn",
        geosite_tag: "geosite-cn",
        geosite_file: "geosite-cn.srs",
        geosite_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geosite/cn.srs",
        geoip_tag: "geoip-cn",
        geoip_file: "geoip-cn.srs",
        geoip_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geoip/cn.srs",
    },
    CountrySrsSpec {
        code: "ir",
        geosite_tag: "geosite-ir",
        geosite_file: "geosite-ir.srs",
        geosite_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geosite/category-ir.srs",
        geoip_tag: "geoip-ir",
        geoip_file: "geoip-ir.srs",
        geoip_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geoip/ir.srs",
    },
    CountrySrsSpec {
        code: "by",
        geosite_tag: "geosite-by",
        geosite_file: "geosite-by.srs",
        geosite_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geosite/category-by.srs",
        geoip_tag: "geoip-by",
        geoip_file: "geoip-by.srs",
        geoip_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geoip/by.srs",
    },
    CountrySrsSpec {
        code: "kz",
        geosite_tag: "geosite-kz",
        geosite_file: "geosite-kz.srs",
        geosite_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geosite/category-kz.srs",
        geoip_tag: "geoip-kz",
        geoip_file: "geoip-kz.srs",
        geoip_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geoip/kz.srs",
    },
    CountrySrsSpec {
        code: "tr",
        geosite_tag: "geosite-tr",
        geosite_file: "geosite-tr.srs",
        geosite_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geosite/category-tr.srs",
        geoip_tag: "geoip-tr",
        geoip_file: "geoip-tr.srs",
        geoip_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geoip/tr.srs",
    },
    CountrySrsSpec {
        code: "ua",
        geosite_tag: "geosite-ua",
        geosite_file: "geosite-ua.srs",
        geosite_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geosite/category-ua.srs",
        geoip_tag: "geoip-ua",
        geoip_file: "geoip-ua.srs",
        geoip_url: "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geoip/ua.srs",
    },
];

/// Возвращает SRS-спецификацию для ISO-3166 кода страны (регистронезависимо).
pub fn lookup_country_srs(code: &str) -> Option<&'static CountrySrsSpec> {
    let norm = code.trim().to_ascii_lowercase();
    SUPPORTED_COUNTRIES.iter().find(|c| c.code == norm)
}

/// Стандартные порты STUN/TURN, используемые браузерами для WebRTC ICE.
pub const STUN_TURN_PORTS: &[u16] = &[
    3478, 5349, 19302, 19303, 19304, 19305, 19306, 19307, 19308, 19309,
];

/// Метка маршрутизации (`fwmark`) для исходящего трафика самого ядра sing-box.
/// Используется таблицей `inet vrxx_killswitch` в nftables для пропуска трафика ядра к серверу.
pub const SINGBOX_ROUTING_MARK: u32 = 0x255;

/// Домены системной проверки связности ОС (NetworkManager, GNOME, KDE, Firefox, Apple, Microsoft).
/// Исключаются из FakeIP и направляются через `local-dns` + `direct`, чтобы проверка связности
/// через `SO_BINDTODEVICE` на физическом интерфейсе (например, `wlan0`) не упиралась в `198.18.0.0/15`.
pub const CONNECTIVITY_CHECK_DOMAINS: &[&str] = &[
    "ping.archlinux.org",
    "nmcheck.gnome.org",
    "connectivity-check.ubuntu.com",
    "networkcheck.kde.org",
    "fedoraproject.org",
    "connectivitycheck.gstatic.com",
    "detectportal.firefox.com",
    "captive.apple.com",
    "www.msftconnecttest.com",
    "www.msftncsi.com",
];

/// Извлекает и формирует исходящий узел (Outbound) и endpoints (для WireGuard) для заданного ключа.
pub fn build_proxy_outbound_and_endpoints(
    parsed_key: &ParsedKey,
    enable_mux: bool,
    mux_concurrency: i32,
    enable_fragment: bool,
) -> (serde_json::Value, Vec<serde_json::Value>) {
    let qp = &parsed_key.query_params;
    let proto_lower = parsed_key.protocol.to_lowercase();
    let security = qp.get("security").map(|s| s.as_str()).unwrap_or("none");
    let net = qp
        .get("type")
        .or_else(|| qp.get("net"))
        .map(|s| s.as_str())
        .unwrap_or("tcp");

    let mut endpoints = vec![];

    let mut proxy_outbound = match proto_lower.as_str() {
        "vless" => {
            let mut outbound = json!({
                "type": "vless",
                "tag": "proxy",
                "server": parsed_key.host,
                "server_port": parsed_key.port,
                "uuid": parsed_key.uuid,
            });
            let flow = qp.get("flow").map(|s| s.as_str()).unwrap_or("");
            if !flow.is_empty() {
                outbound["flow"] = json!(flow);
            }
            outbound
        }
        "vmess" => json!({
            "type": "vmess",
            "tag": "proxy",
            "server": parsed_key.host,
            "server_port": parsed_key.port,
            "uuid": parsed_key.uuid,
            "alter_id": 0,
            "security": "auto",
            "packet_encoding": "xudp"
        }),
        "trojan" => json!({
            "type": "trojan",
            "tag": "proxy",
            "server": parsed_key.host,
            "server_port": parsed_key.port,
            "password": parsed_key.uuid,
        }),
        "shadowsocks" | "ss" => {
            let method = qp
                .get("method")
                .cloned()
                .unwrap_or_else(|| "2022-blake3-aes-128-gcm".to_string());
            let mut outbound = json!({
                "type": "shadowsocks",
                "tag": "proxy",
                "server": parsed_key.host,
                "server_port": parsed_key.port,
                "method": method,
                "password": parsed_key.uuid,
            });
            if let Some(plugin) = qp.get("plugin") {
                let (p_name, p_opts) = if let Some((n, o)) = plugin.split_once(';') {
                    (n, o)
                } else {
                    (plugin.as_str(), "")
                };
                outbound["plugin"] = json!(p_name);
                if !p_opts.is_empty() {
                    outbound["plugin_opts"] = json!(p_opts);
                }
                outbound["udp_over_tcp"] = json!(true);
            }
            outbound
        }
        "hysteria2" | "hy2" => {
            let mut outbound = json!({
                "type": "hysteria2",
                "tag": "proxy",
                "server": parsed_key.host,
                "server_port": parsed_key.port,
                "password": parsed_key.uuid,
            });
            if let Some(up) = qp
                .get("up")
                .or_else(|| qp.get("up_mbps"))
                .and_then(|v| v.parse::<u32>().ok())
            {
                outbound["up_mbps"] = json!(up);
            }
            if let Some(down) = qp
                .get("down")
                .or_else(|| qp.get("down_mbps"))
                .and_then(|v| v.parse::<u32>().ok())
            {
                outbound["down_mbps"] = json!(down);
            }
            if let Some(obfs_type) = qp.get("obfs") {
                outbound["obfs"] = json!({
                    "type": obfs_type,
                    "password": qp.get("obfs-password").unwrap_or(&"".to_string())
                });
            }
            outbound
        }
        "tuic" => {
            let (user_id, pass) = if let Some((u, p)) = parsed_key.uuid.split_once(':') {
                (u.to_string(), p.to_string())
            } else {
                (
                    parsed_key.uuid.clone(),
                    qp.get("password").cloned().unwrap_or_default(),
                )
            };
            json!({
                "type": "tuic",
                "tag": "proxy",
                "server": parsed_key.host,
                "server_port": parsed_key.port,
                "uuid": user_id,
                "password": pass,
                "congestion_control": qp.get("congestion_control").or_else(|| qp.get("cc")).map(|s| s.as_str()).unwrap_or("bbr"),
                "udp_relay_mode": qp.get("udp_relay_mode").map(|s| s.as_str()).unwrap_or("native"),
            })
        }
        "wireguard" | "wg" => {
            let local_ip = qp
                .get("ip")
                .cloned()
                .unwrap_or_else(|| "10.0.0.2/32".to_string());
            let peer_pub = qp.get("public_key").cloned().unwrap_or_default();
            let mut peer = json!({
                "address": parsed_key.host,
                "port": parsed_key.port,
                "public_key": peer_pub,
                "allowed_ips": ["0.0.0.0/0", "::/0"]
            });
            if let Some(psk) = qp
                .get("psk")
                .or_else(|| qp.get("pre_shared_key"))
                .or_else(|| qp.get("preshared_key"))
            {
                if !psk.is_empty() {
                    peer["pre_shared_key"] = json!(psk);
                }
            }
            if let Some(reserved_str) = qp.get("reserved") {
                let bytes: Vec<u8> = reserved_str
                    .split(&[',', ' '][..])
                    .filter_map(|s| s.trim().parse::<u8>().ok())
                    .collect();
                if !bytes.is_empty() {
                    peer["reserved"] = json!(bytes);
                }
            }
            let keepalive = qp
                .get("keepalive")
                .or_else(|| qp.get("persistent_keepalive"))
                .or_else(|| qp.get("persistent_keepalive_interval"))
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(25);
            peer["persistent_keepalive_interval"] = json!(keepalive);

            let mtu = qp
                .get("mtu")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(1280);

            endpoints.push(json!({
                "type": "wireguard",
                "tag": "proxy",
                "address": [local_ip],
                "private_key": parsed_key.uuid,
                "mtu": mtu,
                "peers": [peer]
            }));
            json!({
                "type": "direct",
                "tag": "proxy-dummy"
            })
        }
        "socks" | "socks5" => {
            let mut outbound = json!({
                "type": "socks",
                "tag": "proxy",
                "server": parsed_key.host,
                "server_port": parsed_key.port,
                "version": "5",
                "network": "tcp",
                "udp_over_tcp": false
            });
            if let Some(user) = qp.get("user").or_else(|| qp.get("username")) {
                if !user.is_empty() {
                    outbound["username"] = json!(user);
                }
            }
            if !parsed_key.uuid.is_empty() {
                outbound["password"] = json!(parsed_key.uuid);
            }
            outbound
        }
        "http" | "https" => {
            let mut outbound = json!({
                "type": "http",
                "tag": "proxy",
                "server": parsed_key.host,
                "server_port": parsed_key.port,
            });
            if let Some(user) = qp.get("user").or_else(|| qp.get("username")) {
                if !user.is_empty() {
                    outbound["username"] = json!(user);
                }
            }
            if !parsed_key.uuid.is_empty() {
                outbound["password"] = json!(parsed_key.uuid);
            }
            if proto_lower == "https"
                || qp
                    .get("tls")
                    .map(|v| v == "1" || v == "true")
                    .unwrap_or(false)
            {
                outbound["tls"] = json!({
                    "enabled": true,
                    "server_name": qp.get("sni").unwrap_or(&parsed_key.host)
                });
            }
            outbound
        }
        _ => json!({
            "type": "direct",
            "tag": "proxy"
        }),
    };

    // Настройка TLS и Reality
    let is_tls_proto = proto_lower == "hysteria2" || proto_lower == "hy2" || proto_lower == "tuic";
    if security == "tls" || security == "reality" || is_tls_proto {
        let mut tls = json!({
            "enabled": true,
            "server_name": qp.get("sni").or_else(|| qp.get("peer")).unwrap_or(&parsed_key.host),
            "insecure": qp.get("allowInsecure").map(|v| v == "1" || v == "true").unwrap_or(false),
        });

        // uTLS Fingerprint: если задан в ключе (fp=...), используем его; если нет — форсируем "chrome"
        let fp = qp
            .get("fp")
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("chrome");
        tls["utls"] = json!({
            "enabled": true,
            "fingerprint": fp
        });

        if enable_fragment {
            tls["fragment"] = json!(true);
            tls["record_fragment"] = json!(false);
            tls["fragment_fallback_delay"] = json!("500ms");
        }

        if let Some(alpn_raw) = qp.get("alpn") {
            let alpn_list: Vec<&str> = alpn_raw
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if !alpn_list.is_empty() {
                tls["alpn"] = json!(alpn_list);
            }
        }

        if security == "reality" {
            let mut reality = json!({
                "enabled": true,
                "public_key": qp.get("pbk").unwrap_or(&"".to_string()),
            });
            if let Some(sid) = qp.get("sid") {
                reality["short_id"] = json!(sid);
            }
            tls["reality"] = reality;
        }

        proxy_outbound["tls"] = tls;
    }

    // Настройка протоколов транспорта (WebSocket, gRPC, HTTPUpgrade)
    match net {
        "ws" => {
            let mut ws = json!({
                "type": "ws",
                "path": qp.get("path").unwrap_or(&"/".to_string()),
            });
            if let Some(host) = qp.get("host") {
                ws["headers"] = json!({ "Host": host });
            }
            proxy_outbound["transport"] = ws;
        }
        "grpc" => {
            proxy_outbound["transport"] = json!({
                "type": "grpc",
                "service_name": qp.get("serviceName").unwrap_or(&"".to_string()),
            });
        }
        "httpupgrade" => {
            let mut hu = json!({
                "type": "httpupgrade",
                "path": qp.get("path").unwrap_or(&"/".to_string()),
            });
            if let Some(host) = qp.get("host") {
                hu["host"] = json!(host);
            }
            proxy_outbound["transport"] = hu;
        }
        "http" | "h2" => {
            let mut http = json!({
                "type": "http",
            });
            if let Some(path) = qp.get("path").filter(|p| !p.is_empty()) {
                http["path"] = json!(path);
            }
            if let Some(host_raw) = qp.get("host").filter(|h| !h.is_empty()) {
                let hosts: Vec<&str> = host_raw
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                if !hosts.is_empty() {
                    http["host"] = json!(hosts);
                }
            }
            proxy_outbound["transport"] = http;
        }
        _ => {}
    }

    // Мультиплексирование (Mux) только для совместимых протоколов
    let is_mux_supported = matches!(
        proto_lower.as_str(),
        "vless" | "vmess" | "trojan" | "shadowsocks" | "ss"
    );
    if enable_mux && is_mux_supported {
        proxy_outbound["multiplex"] = json!({
            "enabled": true,
            "protocol": "h2mux",
            "max_connections": mux_concurrency,
            "min_streams": 4,
            "padding": true
        });
    }

    (proxy_outbound, endpoints)
}

/// Источник опций конфигурации для поддержки как прямого заимствования, так и конвертации из AppSettings.
pub enum ConfigOptionsSource<'a> {
    Borrowed(&'a DaemonConfigOptions),
    Owned(DaemonConfigOptions),
}

impl<'a> std::ops::Deref for ConfigOptionsSource<'a> {
    type Target = DaemonConfigOptions;
    fn deref(&self) -> &DaemonConfigOptions {
        match self {
            Self::Borrowed(r) => r,
            Self::Owned(ref o) => o,
        }
    }
}

/// Трейт-адаптор для бесшовной передачи либо &DaemonConfigOptions, либо &AppSettings.
pub trait IntoConfigOptions<'a> {
    fn into_config_options(self) -> ConfigOptionsSource<'a>;
}

impl<'a> IntoConfigOptions<'a> for &'a DaemonConfigOptions {
    fn into_config_options(self) -> ConfigOptionsSource<'a> {
        ConfigOptionsSource::Borrowed(self)
    }
}

impl<'a> IntoConfigOptions<'a> for DaemonConfigOptions {
    fn into_config_options(self) -> ConfigOptionsSource<'a> {
        ConfigOptionsSource::Owned(self)
    }
}

impl<'a> IntoConfigOptions<'a> for &'a AppSettings {
    fn into_config_options(self) -> ConfigOptionsSource<'a> {
        ConfigOptionsSource::Owned(DaemonConfigOptions::from(self))
    }
}

/// Генерирует полную JSON-конфигурацию для sing-box 1.13.18+ на основе ключа и настроек приложения/демона.
pub fn build_singbox_config<'a, O: IntoConfigOptions<'a>>(
    parsed_key: &ParsedKey,
    options: O,
) -> String {
    let settings = options.into_config_options();
    let socks_port = settings.socks_port;
    let http_port = if settings.http_port == settings.socks_port {
        settings.http_port + 1
    } else {
        settings.http_port
    };

    // =========================================================================
    // 1. ВХОДЯЩИЕ ПОДКЛЮЧЕНИЯ (INBOUNDS)
    // =========================================================================
    let mut inbounds = vec![
        json!({
            "type": "socks",
            "tag": "socks-in",
            "listen": if settings.allow_lan { "0.0.0.0" } else { "127.0.0.1" },
            "listen_port": socks_port,
        }),
        json!({
            "type": "http",
            "tag": "http-in",
            "listen": if settings.allow_lan { "0.0.0.0" } else { "127.0.0.1" },
            "listen_port": http_port
        }),
    ];

    if settings.tun_mode {
        inbounds.push(json!({
            "type": "tun",
            "tag": "tun-in",
            "interface_name": "vrxx-tun",
            "auto_route": true,
            "strict_route": true,
            "stack": "gvisor",
            "address": ["172.19.0.1/30", "fdfe:dcba:9876::1/126"]
        }));
    }

    // =========================================================================
    // 2. ИСХОДЯЩИЕ ПОДКЛЮЧЕНИЯ И ЭНДПОИНТЫ (OUTBOUNDS & ENDPOINTS)
    // =========================================================================
    let proto_lower = parsed_key.protocol.to_lowercase();
    let (proxy_outbound, endpoints) = build_proxy_outbound_and_endpoints(
        parsed_key,
        settings.enable_mux,
        settings.mux_concurrency,
        settings.enable_fragment,
    );

    let mut outbounds = vec![
        proxy_outbound,
        json!({ "type": "direct", "tag": "direct" }),
        json!({ "type": "block", "tag": "block" }),
    ];

    if proto_lower == "wireguard" || proto_lower == "wg" {
        outbounds.retain(|o| o.get("tag").and_then(|t| t.as_str()) != Some("proxy-dummy"));
    }

    // =========================================================================
    // 3. ПРАВИЛА МАРШРУТИЗАЦИИ (ROUTING RULES)
    // =========================================================================
    let mut rules = vec![];
    let mut rule_sets = vec![];

    // Блокировка QUIC (UDP 443) для принудительного использования стабильного TCP/TLS
    if settings.block_quic {
        rules.push(json!({
            "action": "reject",
            "network": "udp",
            "port": [443]
        }));
    }

    // Перехват DNS через action: hijack-dns
    rules.push(json!({
        "action": "hijack-dns",
        "port": [53]
    }));

    // Сниффинг протоколов и доменов через action: sniff (sing-box 1.13.18+)
    if settings.enable_sniffing {
        rules.push(json!({
            "action": "sniff"
        }));
    }

    // Ранняя блокировка IPv6 на уровне маршрутизации (до bypass_lan и geo-правил)
    let block_ipv6 = settings.disable_ipv6 || settings.ipv6_mode == Ipv6Mode::Block;
    if block_ipv6 {
        rules.push(json!({
            "ip_version": 6,
            "action": "reject"
        }));
    }

    // Защита от WebRTC/STUN утечек: блокируем STUN/TURN при явном On или когда outbound без UDP
    let should_block_stun = match settings.block_stun {
        BlockStunMode::On => true,
        BlockStunMode::Off => false,
        BlockStunMode::Auto => !parsed_key.supports_udp(),
    };
    if should_block_stun {
        rules.push(json!({
            "port": STUN_TURN_PORTS,
            "action": "reject"
        }));
    }

    let geodata_dir = dirs::data_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
        .join("vrxx")
        .join("geodata");

    let mut add_rule_set = |tag: &str, url: &str, file_name: &str| {
        let local_path = geodata_dir.join(file_name);
        if local_path.exists() {
            rule_sets.push(json!({
                "tag": tag,
                "type": "local",
                "format": "binary",
                "path": local_path.to_string_lossy()
            }));
        } else {
            rule_sets.push(json!({
                "tag": tag,
                "type": "remote",
                "format": "binary",
                "url": url,
                "download_detour": "direct"
            }));
        }
    };

    // Блокировка рекламы
    if settings.block_ads {
        add_rule_set(
            "geosite-ads",
            "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geosite/category-ads-all.srs",
            "geosite-ads.srs",
        );
        rules.push(json!({
            "rule_set": ["geosite-ads"],
            "outbound": "block"
        }));
    }

    // Приоритетная защита Google и критических глобальных сервисов (исключение утечек через GGC)
    // Должно выполняться СТРОГО ДО региональных правил РФ
    add_rule_set(
        "geosite-google",
        "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geosite/google.srs",
        "geosite-google.srs",
    );
    rules.push(json!({
        "rule_set": ["geosite-google"],
        "outbound": "proxy"
    }));

    // Дополнительный fallback по доменным суффиксам Google / YouTube / Telegram
    rules.push(json!({
        "domain_suffix": [
            "google.com",
            "google.ru",
            "gstatic.com",
            "googleapis.com",
            "googlevideo.com",
            "googleusercontent.com",
            "googleadservices.com",
            "googletagmanager.com",
            "youtube.com",
            "ytimg.com",
            "ggpht.com",
            "gvt1.com",
            "1e100.net",
            "t.me",
            "telegram.org"
        ],
        "outbound": "proxy"
    }));

    let is_full_protection = settings.routing_mode == RoutingMode::Full;
    let mut direct_geosite_tags: Vec<String> = Vec::new();
    let mut direct_geoip_tags: Vec<String> = Vec::new();

    // Региональные правила маршрутизации (RU, CN, IR и др. выбранные страны через SRS)
    if !is_full_protection && settings.enable_routing {
        let mut country_specs_for_sites: Vec<&'static CountrySrsSpec> = Vec::new();
        let mut country_specs_for_ips: Vec<&'static CountrySrsSpec> = Vec::new();

        for code in &settings.direct_countries {
            if let Some(spec) = lookup_country_srs(code) {
                if !country_specs_for_sites.iter().any(|s| s.code == spec.code) {
                    country_specs_for_sites.push(spec);
                }
                if !country_specs_for_ips.iter().any(|s| s.code == spec.code) {
                    country_specs_for_ips.push(spec);
                }
            }
        }

        let mut add_legacy_site = |flag: bool, code: &str| {
            if flag {
                if let Some(spec) = lookup_country_srs(code) {
                    if !country_specs_for_sites.iter().any(|s| s.code == spec.code) {
                        country_specs_for_sites.push(spec);
                    }
                }
            }
        };
        add_legacy_site(settings.route_ru_sites, "ru");
        add_legacy_site(settings.route_cn_sites, "cn");
        add_legacy_site(settings.route_ir_sites, "ir");

        let mut add_legacy_ip = |flag: bool, code: &str| {
            if flag {
                if let Some(spec) = lookup_country_srs(code) {
                    if !country_specs_for_ips.iter().any(|s| s.code == spec.code) {
                        country_specs_for_ips.push(spec);
                    }
                }
            }
        };
        add_legacy_ip(settings.route_ru_ips, "ru");
        add_legacy_ip(settings.route_cn_ips, "cn");
        add_legacy_ip(settings.route_ir_ips, "ir");

        for spec in country_specs_for_sites {
            add_rule_set(spec.geosite_tag, spec.geosite_url, spec.geosite_file);
            direct_geosite_tags.push(spec.geosite_tag.to_string());
        }
        for spec in country_specs_for_ips {
            add_rule_set(spec.geoip_tag, spec.geoip_url, spec.geoip_file);
            direct_geoip_tags.push(spec.geoip_tag.to_string());
        }

        // Один батч-правило для всех доменных SRS прямых стран
        if !direct_geosite_tags.is_empty() {
            rules.push(json!({
                "rule_set": direct_geosite_tags,
                "outbound": "direct"
            }));
        }

        // Один батч-правило для всех IP SRS прямых стран
        if !direct_geoip_tags.is_empty() {
            rules.push(json!({
                "rule_set": direct_geoip_tags,
                "outbound": "direct"
            }));
        }

        // Antifilter (через proxy)
        if settings.route_antifilter {
            add_rule_set(
                "geosite-antifilter",
                "https://github.com/savely-krasovsky/antizapret-sing-box/releases/latest/download/antizapret.srs",
                "geosite-antifilter.srs",
            );
            rules.push(json!({
                "rule_set": ["geosite-antifilter"],
                "outbound": "proxy"
            }));
        }
    }

    // Пользовательские правила маршрутизации
    for rule in &settings.routing_rules {
        match rule.type_.as_str() {
            "domain" | "Domain" | "domain_suffix" | "DomainSuffix" => {
                rules.push(json!({
                    "domain_suffix": [rule.value],
                    "outbound": rule.action
                }));
            }
            "domain_keyword" | "DomainKeyword" => {
                rules.push(json!({
                    "domain_keyword": [rule.value],
                    "outbound": rule.action
                }));
            }
            "ip_cidr" | "IP" => {
                rules.push(json!({
                    "ip_cidr": [rule.value],
                    "outbound": rule.action
                }));
            }
            "geoip" | "GeoIP" => {
                let tag = format!("geoip-{}", rule.value.to_lowercase());
                let file_name = format!("{tag}.srs");
                add_rule_set(&tag, &rule.value, &file_name);
                rules.push(json!({
                    "rule_set": [tag],
                    "outbound": rule.action
                }));
            }
            "geosite" | "GeoSite" => {
                let tag = format!("geosite-{}", rule.value.to_lowercase());
                let file_name = format!("{tag}.srs");
                add_rule_set(&tag, &rule.value, &file_name);
                rules.push(json!({
                    "rule_set": [tag],
                    "outbound": rule.action
                }));
            }
            "ruleset" | "RuleSet" => {
                let tag = if rule.name.is_empty() {
                    "custom-ruleset".to_string()
                } else {
                    format!(
                        "ruleset-{}",
                        rule.name
                            .to_lowercase()
                            .replace(|c: char| !c.is_alphanumeric(), "-")
                    )
                };
                let file_name = format!("{tag}.srs");
                add_rule_set(&tag, &rule.value, &file_name);
                rules.push(json!({
                    "rule_set": [tag],
                    "outbound": rule.action
                }));
            }
            _ => {}
        }
    }

    // Локальная сеть (в режиме Full отключаем bypass_lan для исключения утечек в публичных сетях)
    if !is_full_protection && settings.bypass_lan {
        add_rule_set(
            "geoip-private",
            "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geoip/private.srs",
            "geoip-private.srs",
        );
        rules.push(json!({
            "rule_set": ["geoip-private"],
            "outbound": "direct"
        }));
    }

    // Исключение доменов системной проверки связности ОС (NetworkManager и др.) из проксирования,
    // чтобы сокеты с SO_BINDTODEVICE (например, на wlan0) корректно проверяли доступ в сеть.
    rules.push(json!({
        "domain": CONNECTIVITY_CHECK_DOMAINS,
        "outbound": "direct"
    }));

    // Обход самого адреса прокси-сервера (direct)
    if !parsed_key.host.is_empty() {
        if std::net::IpAddr::from_str(&parsed_key.host).is_ok() {
            rules.push(json!({
                "ip_cidr": [format!("{}/32", parsed_key.host)],
                "outbound": "direct"
            }));
        } else {
            rules.push(json!({
                "domain": [parsed_key.host],
                "outbound": "direct"
            }));
        }
    }

    let default_outbound = if settings.routing_mode == RoutingMode::Proxy {
        "direct"
    } else {
        "proxy"
    };

    let mut route_obj = json!({
        "rules": rules,
        "rule_set": rule_sets,
        "default_domain_resolver": "local-dns",
        "final": default_outbound,
        "auto_detect_interface": true
    });
    if settings.tun_mode && settings.kill_switch {
        route_obj["default_mark"] = json!(SINGBOX_ROUTING_MARK);
    }

    // =========================================================================
    // 4. КОНФИГУРАЦИЯ DNS (DNS SUB-CONFIG)
    // =========================================================================
    let mut dns_rules = vec![];

    if block_ipv6 {
        dns_rules.push(json!({
            "query_type": ["AAAA"],
            "action": "reject"
        }));
    }

    // Прямой резолвинг хоста прокси через local-dns
    if !parsed_key.host.is_empty() && std::net::IpAddr::from_str(&parsed_key.host).is_err() {
        dns_rules.push(json!({
            "domain": [parsed_key.host],
            "server": "local-dns"
        }));
    }

    // Домены проверки связности ОС всегда резолвятся реальным IP через local-dns до правил FakeIP
    dns_rules.push(json!({
        "domain": CONNECTIVITY_CHECK_DOMAINS,
        "server": "local-dns"
    }));

    // Принудительный резолвинг Google через remote-dns (или fake-dns)
    dns_rules.push(json!({
        "rule_set": ["geosite-google"],
        "server": if settings.enable_fake_dns { "fake-dns" } else { "remote-dns" }
    }));
    dns_rules.push(json!({
        "domain_suffix": [
            "google.com",
            "google.ru",
            "gstatic.com",
            "googleapis.com",
            "googlevideo.com",
            "youtube.com",
            "1e100.net"
        ],
        "server": if settings.enable_fake_dns { "fake-dns" } else { "remote-dns" }
    }));

    let mut dns_servers = vec![
        json!({
            "tag": "remote-dns",
            "type": "https",
            "server": "1.1.1.1",
            "detour": "proxy"
        }),
        json!({
            "tag": "local-dns",
            "type": "local"
        }),
    ];

    let direct_doh_ip = if is_full_protection
        || direct_geosite_tags.is_empty()
        || settings.routing_mode == RoutingMode::Compat
    {
        None
    } else {
        settings.direct_dns.doh_server_ip()
    };

    let direct_dns_tag = if let Some(ip) = direct_doh_ip {
        // В sing-box 1.13+ для прямого DoH поле detour не указывается (иначе ошибка "detour to an empty direct outbound makes no sense")
        dns_servers.push(json!({
            "tag": "direct-dns",
            "type": "https",
            "server": ip
        }));
        "direct-dns"
    } else {
        "local-dns"
    };

    // Прямые домены выбранных стран резолвим через шифрованный DoH (direct-dns) в Smart/Bypass,
    // или через local-dns в Compat; в режиме Full — всё через remote-dns/fake-dns.
    if !is_full_protection && !direct_geosite_tags.is_empty() {
        dns_rules.push(json!({
            "rule_set": direct_geosite_tags,
            "server": direct_dns_tag
        }));
    }

    if settings.enable_fake_dns {
        dns_servers.push(json!({
            "tag": "fake-dns",
            "type": "fakeip",
            "inet4_range": "198.18.0.0/15",
            "inet6_range": "fc00::/18"
        }));
        dns_rules.push(json!({
            "inbound": ["tun-in", "socks-in", "http-in"],
            "server": "fake-dns"
        }));
    }

    let mut dns_obj = json!({
        "servers": dns_servers,
        "rules": dns_rules,
        "final": "remote-dns"
    });

    let strategy_lower = settings.domain_strategy.singbox_strategy();

    if !strategy_lower.is_empty() {
        dns_obj["strategy"] = json!(strategy_lower);
    }

    // =========================================================================
    // 5. ИТОГОВАЯ СБОРКА КОРНЕВОГО JSON ДОКУМЕНТА
    // =========================================================================
    let mut root = json!({
        "log": {
            "level": settings.log_level.singbox_level(),
            "timestamp": true
        },
        "inbounds": inbounds,
        "outbounds": outbounds,
        "route": route_obj,
        "dns": dns_obj,
        "experimental": {
            "clash_api": {
                "external_controller": "127.0.0.1:9090",
                "secret": ""
            }
        }
    });

    if !endpoints.is_empty() {
        root["endpoints"] = json!(endpoints);
    }

    serde_json::to_string_pretty(&root).unwrap_or_else(|_| "{}".to_string())
}

/// Параметры генерации конфигурации для изолированной L7-проверки (Sandbox Probe).
#[derive(Debug, Clone)]
pub struct ProbeConfigOptions {
    pub disable_ipv6: bool,
    pub enable_fragment: bool,
    pub domain_strategy: DomainStrategy,
}

impl Default for ProbeConfigOptions {
    fn default() -> Self {
        Self {
            disable_ipv6: true,
            enable_fragment: false,
            domain_strategy: DomainStrategy::AsIs,
        }
    }
}

/// Генерирует ультра-легковесный JSON-конфиг для изолированной L7 проверки (Sandbox Probe) отдельного ключа.
pub fn build_singbox_probe_config(parsed_key: &ParsedKey, probe_port: u16) -> String {
    build_singbox_probe_config_with_options(parsed_key, probe_port, &ProbeConfigOptions::default())
}

/// Генерирует JSON-конфиг для изолированной L7 проверки с учётом пользовательских сетевых опций.
pub fn build_singbox_probe_config_with_options(
    parsed_key: &ParsedKey,
    probe_port: u16,
    opts: &ProbeConfigOptions,
) -> String {
    let proto_lower = parsed_key.protocol.to_lowercase();
    let (proxy_outbound, endpoints) =
        build_proxy_outbound_and_endpoints(parsed_key, false, 8, opts.enable_fragment);

    let mut outbounds = vec![
        proxy_outbound,
        json!({ "type": "direct", "tag": "direct" }),
        json!({ "type": "block", "tag": "block" }),
    ];

    if proto_lower == "wireguard" || proto_lower == "wg" {
        outbounds.retain(|o| o.get("tag").and_then(|t| t.as_str()) != Some("proxy-dummy"));
    }

    let mut dns_rules = vec![];
    if !parsed_key.host.is_empty() && std::net::IpAddr::from_str(&parsed_key.host).is_err() {
        dns_rules.push(json!({
            "domain": [parsed_key.host],
            "server": "local-dns"
        }));
    }
    if opts.disable_ipv6 {
        dns_rules.push(json!({
            "query_type": ["AAAA"],
            "action": "reject"
        }));
    }

    let mut route_rules = vec![json!({
        "action": "hijack-dns",
        "port": [53]
    })];

    if opts.disable_ipv6 {
        route_rules.push(json!({
            "ip_version": 6,
            "action": "reject"
        }));
    }

    if !parsed_key.host.is_empty() {
        if std::net::IpAddr::from_str(&parsed_key.host).is_ok() {
            route_rules.push(json!({
                "ip_cidr": [format!("{}/32", parsed_key.host)],
                "outbound": "direct"
            }));
        } else {
            route_rules.push(json!({
                "domain": [parsed_key.host],
                "outbound": "direct"
            }));
        }
    }

    let mut dns_obj = json!({
        "servers": [
            {
                "tag": "remote-dns",
                "type": "https",
                "server": "1.1.1.1",
                "detour": "proxy"
            },
            {
                "tag": "local-dns",
                "type": "local"
            }
        ],
        "rules": dns_rules,
        "final": "remote-dns"
    });
    let strategy_lower = opts.domain_strategy.singbox_strategy();
    if !strategy_lower.is_empty() {
        dns_obj["strategy"] = json!(strategy_lower);
    }

    let mut root = json!({
        "log": {
            "level": "warn",
            "timestamp": false
        },
        "inbounds": [
            {
                "type": "socks",
                "tag": "socks-probe",
                "listen": "127.0.0.1",
                "listen_port": probe_port
            }
        ],
        "outbounds": outbounds,
        "route": {
            "rules": route_rules,
            "default_domain_resolver": "local-dns",
            "final": "proxy",
            "auto_detect_interface": true
        },
        "dns": dns_obj
    });

    if !endpoints.is_empty() {
        root["endpoints"] = json!(endpoints);
    }

    serde_json::to_string_pretty(&root).unwrap_or_else(|_| "{}".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::key_parser::parse_vpn_key;

    #[test]
    fn test_build_config_vless_modern() {
        let key = parse_vpn_key("vless://my-uuid@1.1.1.1:443?security=reality&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=abcd&sni=google.com&flow=xtls-rprx-vision#TestVLESS")
            .expect("Валидный ключ");
        let settings = AppSettings::new();

        let json_str = build_singbox_config(&key, &settings);
        let val: serde_json::Value =
            serde_json::from_str(&json_str).expect("Должен быть валидный JSON");

        // Проверка DNS
        let dns_servers = val["dns"]["servers"].as_array().expect("Массив серверов");
        let local_dns = dns_servers
            .iter()
            .find(|s| s["tag"] == "local-dns")
            .unwrap();
        assert_eq!(local_dns["type"], "local");
        assert!(local_dns.get("detour").is_none());

        let remote_dns = dns_servers
            .iter()
            .find(|s| s["tag"] == "remote-dns")
            .unwrap();
        assert_eq!(remote_dns["type"], "https");
        assert_eq!(remote_dns["server"], "1.1.1.1");
        assert_eq!(remote_dns["detour"], "proxy");

        // Проверка Route
        assert_eq!(val["route"]["default_domain_resolver"], "local-dns");
    }

    #[test]
    fn test_build_config_wireguard_endpoints() {
        let key =
            parse_vpn_key("wg://privkey@1.1.1.1:51820?public_key=pubkey&ip=10.0.0.2/32#TestWG")
                .expect("Валидный ключ");
        let settings = AppSettings::new();

        let json_str = build_singbox_config(&key, &settings);
        let val: serde_json::Value = serde_json::from_str(&json_str).expect("Валидный JSON");

        assert!(val.get("endpoints").is_some());
        let endpoints = val["endpoints"].as_array().unwrap();
        assert_eq!(endpoints[0]["type"], "wireguard");
        assert_eq!(endpoints[0]["tag"], "proxy");
    }

    #[test]
    fn test_build_config_fakedns() {
        let key = parse_vpn_key("vless://my-uuid@1.1.1.1:443#TestFakeDns").expect("Валидный ключ");
        let mut settings = AppSettings::new();
        settings.enable_fake_dns = true;

        let json_str = build_singbox_config(&key, &settings);
        let val: serde_json::Value = serde_json::from_str(&json_str).unwrap();

        assert!(val["dns"].get("fakeip").is_none());

        let servers = val["dns"]["servers"].as_array().unwrap();
        let fake_server = servers.iter().find(|s| s["tag"] == "fake-dns").unwrap();
        assert_eq!(fake_server["type"], "fakeip");
        assert_eq!(fake_server["inet4_range"], "198.18.0.0/15");
    }

    #[test]
    fn test_build_config_sniffing_modern() {
        let key = parse_vpn_key("vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@1.1.1.1:443?security=reality&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=abcd&sni=google.com&flow=xtls-rprx-vision#VLESS").unwrap();
        let mut settings = AppSettings::new();
        settings.enable_sniffing = true;

        let config_json = build_singbox_config(&key, &settings);
        let val: serde_json::Value = serde_json::from_str(&config_json).unwrap();

        // Проверяем, что route.sniff объект отсутствует
        assert!(val["route"].get("sniff").is_none());

        // Проверяем, что в route.rules есть правило action: sniff
        let rules = val["route"]["rules"].as_array().unwrap();
        assert!(rules
            .iter()
            .any(|r| r.get("action").and_then(|a| a.as_str()) == Some("sniff")));
    }

    #[test]
    fn test_build_config_quic_blocked() {
        let key = parse_vpn_key("vless://my-uuid@1.1.1.1:443#TestQuic").expect("Валидный ключ");
        let mut settings = AppSettings::new();
        settings.block_quic = true;

        let json_str = build_singbox_config(&key, &settings);
        let val: serde_json::Value = serde_json::from_str(&json_str).unwrap();

        let rules = val["route"]["rules"].as_array().unwrap();
        let quic_rule = rules.iter().find(|r| {
            r.get("network").and_then(|n| n.as_str()) == Some("udp")
                && r.get("port")
                    .and_then(|p| p.as_array())
                    .map(|arr| arr.iter().any(|v| v.as_i64() == Some(443)))
                    .unwrap_or(false)
        });
        assert!(
            quic_rule.is_some(),
            "Правило блокировки QUIC должно присутствовать в route.rules"
        );
    }

    #[test]
    fn test_build_config_utls_fallback_chrome() {
        // Ключ без Reality и без явного &fp=... должен получить fp="chrome" по умолчанию
        let key = parse_vpn_key("trojan://mypassword@1.1.1.1:443?security=tls#TestTrojanTls")
            .expect("Валидный ключ");
        let settings = AppSettings::new();

        let json_str = build_singbox_config(&key, &settings);
        let val: serde_json::Value = serde_json::from_str(&json_str).unwrap();

        let outbounds = val["outbounds"].as_array().unwrap();
        let proxy_out = outbounds.iter().find(|o| o["tag"] == "proxy").unwrap();
        assert_eq!(proxy_out["tls"]["utls"]["enabled"], true);
        assert_eq!(proxy_out["tls"]["utls"]["fingerprint"], "chrome");

        // Ключ с явным fp=firefox должен сохранить свой fingerprint
        let key_ff =
            parse_vpn_key("vless://my-uuid@1.1.1.1:443?security=tls&fp=firefox#TestFirefox")
                .unwrap();
        let json_str_ff = build_singbox_config(&key_ff, &settings);
        let val_ff: serde_json::Value = serde_json::from_str(&json_str_ff).unwrap();
        let out_ff = val_ff["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["tag"] == "proxy")
            .unwrap()
            .clone();
        assert_eq!(out_ff["tls"]["utls"]["fingerprint"], "firefox");
    }

    #[test]
    fn test_build_config_google_priority_rules() {
        let key = parse_vpn_key("vless://my-uuid@1.1.1.1:443#TestGoogle").expect("Валидный ключ");
        let mut settings = AppSettings::new();
        settings.enable_routing = true;
        settings.route_ru = true;
        settings.route_ru_ips = true;

        let json_str = build_singbox_config(&key, &settings);
        let val: serde_json::Value = serde_json::from_str(&json_str).unwrap();

        let rules = val["route"]["rules"].as_array().unwrap();
        // Находим индекс правила google и индекс правила geoip-ru
        let google_idx = rules
            .iter()
            .position(|r| {
                r.get("rule_set")
                    .and_then(|rs| rs.as_array())
                    .map(|arr| arr.iter().any(|v| v == "geosite-google"))
                    .unwrap_or(false)
            })
            .expect("Правило geosite-google должно быть");

        let ru_idx = rules
            .iter()
            .position(|r| {
                r.get("rule_set")
                    .and_then(|rs| rs.as_array())
                    .map(|arr| arr.iter().any(|v| v == "geoip-ru"))
                    .unwrap_or(false)
            })
            .expect("Правило geoip-ru должно быть");

        assert!(
            google_idx < ru_idx,
            "Правило Google должно быть СТРОГО ДО правила GeoIP RU"
        );
    }

    #[test]
    fn test_build_probe_config() {
        let key =
            parse_vpn_key("trojan://pass@ams-447a0d.wb-cdn-global.com:443#TestTrojan").unwrap();
        let probe_json = build_singbox_probe_config(&key, 12345);
        let val: serde_json::Value = serde_json::from_str(&probe_json).unwrap();

        assert_eq!(val["inbounds"][0]["listen_port"], 12345);
        assert_eq!(val["inbounds"][0]["tag"], "socks-probe");
        assert_eq!(val["route"]["default_domain_resolver"], "local-dns");
        assert_eq!(val["dns"]["servers"][1]["tag"], "local-dns");
        assert!(val["dns"]["servers"][1].get("detour").is_none());

        // DNS правило для обхода домена
        let rules = val["dns"]["rules"].as_array().unwrap();
        assert!(rules
            .iter()
            .any(|r| r["domain"][0] == "ams-447a0d.wb-cdn-global.com"));
    }

    #[test]
    fn test_build_singbox_config_all_protocols() {
        let protocols = vec![
            "vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@1.1.1.1:443?security=reality&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=abcd&sni=google.com&flow=xtls-rprx-vision#VLESS",
            "vmess://eyJ2IjoiMiIsInBzIjoiVk1lc3MiLCJhZGQiOiIxLjEuMS4xIiwicG9ydCI6NDQzLCJpZCI6ImEwYTBhMGEwLWEwYTAtYTBhMC1hMGEwLWEwYTBhMGEwYTBhMCIsIm5ldCI6IndzIn0=",
            "trojan://pass@1.1.1.1:443#Trojan",
            "ss://Y2hhY2hhMjAtaWV0Zi1wb2x5MTMwNTpwYXNzd29yZA@1.1.1.1:8388#SS",
            "ss://Y2hhY2hhMjAtaWV0Zi1wb2x5MTMwNTpwYXNzd29yZA@1.1.1.1:8388?plugin=obfs-local%3Bobfs%3Dhttp%3Bobfs-host%3Dexample.com#SSPlugin",
            "hy2://pass@1.1.1.1:8443?up=100&down=500&obfs=salamander&obfs-password=123#HY2",
            "tuic://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0:pass@1.1.1.1:8443?congestion_control=bbr#TUIC",
            "wg://AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=@1.1.1.1:51820?public_key=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=&ip=10.0.0.2/32&psk=BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=&reserved=1,2,3&mtu=1280#WG",
            "socks5://user:pass@1.1.1.1:1080#SOCKS",
            "http://user:pass@1.1.1.1:8080#HTTP",
            "https://user:pass@1.1.1.1:8443#HTTPS",
        ];

        let settings = AppSettings::new();

        for url in protocols {
            let key = parse_vpn_key(url).expect("Парсинг должен быть успешным");
            let config_json = build_singbox_config(&key, &settings);
            let val: serde_json::Value =
                serde_json::from_str(&config_json).expect("Конфигурация должна быть валидным JSON");

            assert!(val.get("inbounds").is_some());
            assert!(val.get("outbounds").is_some());
            assert!(val.get("route").is_some());
            assert!(val.get("dns").is_some());
        }
    }

    #[test]
    fn test_build_config_tls_fragmentation() {
        let key = parse_vpn_key("vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@1.1.1.1:443?security=tls&sni=example.com#FragmentTest").unwrap();
        let mut settings = AppSettings::new();
        settings.enable_fragment = true;

        let config_json = build_singbox_config(&key, &settings);
        let val: serde_json::Value = serde_json::from_str(&config_json).unwrap();
        let outbounds = val["outbounds"].as_array().unwrap();
        let proxy_out = outbounds.iter().find(|o| o["tag"] == "proxy").unwrap();

        assert_eq!(proxy_out["tls"]["fragment"], true);
        assert_eq!(proxy_out["tls"]["fragment_fallback_delay"], "500ms");
    }

    #[test]
    fn test_singbox_check_with_binary_if_present() {
        if let Some(bin_path) = crate::daemon::updater::find_singbox_binary() {
            let protocols = vec![
                "trojan://password123@ams-447a0d.wb-cdn-global.com:443#TestTrojan",
                "vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@1.1.1.1:443?security=reality&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=abcd&sni=google.com&flow=xtls-rprx-vision#TestVLESS",
                "vmess://eyJ2IjoiMiIsInBzIjoiVk1lc3MiLCJhZGQiOiIxLjEuMS4xIiwicG9ydCI6NDQzLCJpZCI6ImEwYTBhMGEwLWEwYTAtYTBhMC1hMGEwLWEwYTBhMGEwYTBhMCIsIm5ldCI6IndzIn0=",
                "ss://Y2hhY2hhMjAtaWV0Zi1wb2x5MTMwNTpwYXNzd29yZA@1.1.1.1:8388#SS",
                "ss://Y2hhY2hhMjAtaWV0Zi1wb2x5MTMwNTpwYXNzd29yZA@1.1.1.1:8388?plugin=obfs-local%3Bobfs%3Dhttp%3Bobfs-host%3Dexample.com#SSPlugin",
                "hy2://pass@1.1.1.1:8443?up=100&down=500&obfs=salamander&obfs-password=123#HY2",
                "tuic://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0:pass@1.1.1.1:8443?congestion_control=bbr#TUIC",
                "wg://AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=@1.1.1.1:51820?public_key=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=&ip=10.0.0.2/32&psk=BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=&reserved=1,2,3&mtu=1280#WG",
                "socks5://user:pass@1.1.1.1:1080#SOCKS",
                "http://user:pass@1.1.1.1:8080#HTTP",
                "https://user:pass@1.1.1.1:8443#HTTPS",
            ];

            let temp_dir = std::env::temp_dir();
            let temp_file = temp_dir.join("test_vrxx_singbox_check.json");

            for url in &protocols {
                let key = parse_vpn_key(url).expect("Парсинг ключа");

                // Проверка регулярного конфига
                for tun_mode in [false, true] {
                    for fake_dns in [false, true] {
                        for sniffing in [false, true] {
                            let mut settings = AppSettings::new();
                            settings.tun_mode = tun_mode;
                            settings.enable_fake_dns = fake_dns;
                            settings.enable_sniffing = sniffing;
                            settings.disable_ipv6 = true;

                            let config_json = build_singbox_config(&key, &settings);
                            std::fs::write(&temp_file, &config_json)
                                .expect("Запись тестового конфига");

                            let output = std::process::Command::new(&bin_path)
                                .arg("check")
                                .arg("-c")
                                .arg(&temp_file)
                                .output();

                            if let Ok(res) = output {
                                let stderr = String::from_utf8_lossy(&res.stderr);
                                assert!(
                                    res.status.success(),
                                    "sing-box check завершился ошибкой для URL {} (tun={}, fake_dns={}, sniffing={}):\nSTDERR:\n{}\nКонфиг:\n{}",
                                    url,
                                    tun_mode,
                                    fake_dns,
                                    sniffing,
                                    stderr,
                                    config_json
                                );
                            }
                        }
                    }
                }

                // Проверка probe конфига
                let probe_json = build_singbox_probe_config(&key, 19998);
                std::fs::write(&temp_file, &probe_json).expect("Запись probe конфига");
                let output = std::process::Command::new(&bin_path)
                    .arg("check")
                    .arg("-c")
                    .arg(&temp_file)
                    .output();
                if let Ok(res) = output {
                    let stderr = String::from_utf8_lossy(&res.stderr);
                    assert!(
                        res.status.success(),
                        "sing-box check для PROBE завершился ошибкой для URL {}:\nSTDERR:\n{}\nКонфиг:\n{}",
                        url,
                        stderr,
                        probe_json
                    );
                }
            }

            let _ = std::fs::remove_file(&temp_file);
        }
    }

    #[test]
    fn test_build_config_from_daemon_config_options_directly() {
        use crate::domain::key_parser::parse_vpn_key;
        use crate::protocol::{DaemonConfigOptions, DomainStrategy, LogLevel, RoutingMode};

        let key = parse_vpn_key("vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@1.1.1.1:443?security=reality&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=abcd&sni=gateway.example.com#TestKey").unwrap();

        let options = DaemonConfigOptions {
            tun_mode: true,
            socks_port: 10808,
            http_port: 10809,
            enable_mux: true,
            mux_concurrency: 16,
            domain_strategy: DomainStrategy::PreferIpv4,
            routing_mode: RoutingMode::Proxy,
            log_level: LogLevel::Debug,
            ..Default::default()
        };

        let config_str = build_singbox_config(&key, &options);
        assert!(!config_str.is_empty());

        let val: serde_json::Value = serde_json::from_str(&config_str).unwrap();
        assert_eq!(val["log"]["level"], "debug");
        assert_eq!(val["dns"]["strategy"], "prefer_ipv4");
        assert_eq!(val["route"]["final"], "direct");
        assert!(val["inbounds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["type"] == "tun"));
    }

    #[test]
    fn test_connectivity_check_domains_bypass_fakeip() {
        use crate::domain::key_parser::parse_vpn_key;
        use crate::protocol::DaemonConfigOptions;

        let key = parse_vpn_key("vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@1.1.1.1:443?security=reality&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=abcd&sni=gateway.example.com#TestKey").unwrap();
        let options = DaemonConfigOptions {
            tun_mode: true,
            enable_fake_dns: true,
            ..Default::default()
        };

        let val: serde_json::Value =
            serde_json::from_str(&build_singbox_config(&key, &options)).unwrap();

        let dns_rules = val["dns"]["rules"].as_array().unwrap();
        let connectivity_dns_idx = dns_rules
            .iter()
            .position(|r| {
                r["server"] == "local-dns"
                    && r["domain"]
                        .as_array()
                        .is_some_and(|d| d.iter().any(|x| x == "ping.archlinux.org"))
            })
            .expect("Должно быть DNS-правило local-dns для доменов проверки связности");
        let fake_dns_idx = dns_rules
            .iter()
            .position(|r| r["server"] == "fake-dns" && r.get("inbound").is_some())
            .expect("Должно быть catch-all правило fake-dns");
        assert!(
            connectivity_dns_idx < fake_dns_idx,
            "Правило local-dns для connectivity-check должно стоять раньше fake-dns"
        );

        let route_rules = val["route"]["rules"].as_array().unwrap();
        assert!(
            route_rules.iter().any(|r| {
                r["outbound"] == "direct"
                    && r["domain"].as_array().is_some_and(|d| {
                        d.iter().any(|x| x == "ping.archlinux.org")
                            && d.iter().any(|x| x == "nmcheck.gnome.org")
                    })
            }),
            "Домены проверки связности должны иметь direct-правило в route.rules"
        );
    }

    #[test]
    fn test_alpn_and_http_transport_parsing() {
        use crate::domain::key_parser::parse_vpn_key;

        let key = parse_vpn_key(
            "vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@example.com:443?security=tls&sni=example.com&alpn=h2,http/1.1&type=http&host=cdn.example.com,edge.example.com&path=/api#AlpnHttp",
        )
        .unwrap();

        let (outbound, _) = build_proxy_outbound_and_endpoints(&key, false, 8, false);
        assert_eq!(outbound["tls"]["alpn"], json!(["h2", "http/1.1"]));
        assert_eq!(outbound["transport"]["type"], "http");
        assert_eq!(outbound["transport"]["path"], "/api");
        assert_eq!(
            outbound["transport"]["host"],
            json!(["cdn.example.com", "edge.example.com"])
        );
    }

    #[test]
    fn test_probe_config_disables_ipv6_by_default() {
        use crate::domain::key_parser::parse_vpn_key;

        let key = parse_vpn_key(
            "vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@1.1.1.1:443?security=tls&sni=example.com#ProbeTest",
        )
        .unwrap();
        let val: serde_json::Value =
            serde_json::from_str(&build_singbox_probe_config(&key, 12345)).unwrap();

        assert!(val["dns"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["action"] == "reject" && r["query_type"] == json!(["AAAA"])));
        assert!(val["route"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["action"] == "reject" && r["ip_version"] == 6));
    }

    #[test]
    fn test_kill_switch_sets_default_mark_in_tun_mode() {
        use crate::domain::key_parser::parse_vpn_key;
        use crate::protocol::DaemonConfigOptions;

        let key = parse_vpn_key(
            "vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@1.1.1.1:443?security=reality&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=abcd&sni=gateway.example.com#MarkTest",
        )
        .unwrap();

        let opts_ks = DaemonConfigOptions {
            tun_mode: true,
            kill_switch: true,
            ..Default::default()
        };
        let val_ks: serde_json::Value =
            serde_json::from_str(&build_singbox_config(&key, &opts_ks)).unwrap();
        assert_eq!(val_ks["route"]["default_mark"], SINGBOX_ROUTING_MARK);

        let opts_no_ks = DaemonConfigOptions {
            tun_mode: true,
            kill_switch: false,
            ..Default::default()
        };
        let val_no_ks: serde_json::Value =
            serde_json::from_str(&build_singbox_config(&key, &opts_no_ks)).unwrap();
        assert!(val_no_ks["route"].get("default_mark").is_none());
    }

    #[test]
    fn test_ipv6_reject_rule_precedes_bypass_lan_and_geo_rules() {
        use crate::domain::key_parser::parse_vpn_key;
        use crate::protocol::{DaemonConfigOptions, Ipv6Mode};

        let key = parse_vpn_key(
            "vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@example.com:443?security=tls&sni=example.com#IPv6Order",
        )
        .unwrap();
        let options = DaemonConfigOptions {
            disable_ipv6: false,
            ipv6_mode: Ipv6Mode::Block,
            bypass_lan: true,
            route_ru_sites: true,
            ..Default::default()
        };

        let val: serde_json::Value =
            serde_json::from_str(&build_singbox_config(&key, &options)).unwrap();
        let route_rules = val["route"]["rules"].as_array().unwrap();
        let ipv6_idx = route_rules
            .iter()
            .position(|r| r["ip_version"] == 6 && r["action"] == "reject")
            .unwrap();
        let lan_idx = route_rules
            .iter()
            .position(|r| r["rule_set"] == json!(["geoip-private"]))
            .unwrap();
        assert!(
            ipv6_idx < lan_idx,
            "Правило блокировки IPv6 должно стоять раньше bypass_lan"
        );

        let dns_rules = val["dns"]["rules"].as_array().unwrap();
        assert_eq!(dns_rules[0]["query_type"], json!(["AAAA"]));
        assert_eq!(dns_rules[0]["action"], "reject");
    }

    #[test]
    fn test_stun_blocking_auto_blocks_http_allows_vless() {
        use crate::domain::key_parser::parse_vpn_key;
        use crate::protocol::{BlockStunMode, DaemonConfigOptions};

        let http_key = parse_vpn_key("http://user:pass@1.2.3.4:8080#HTTP").unwrap();
        let vless_key =
            parse_vpn_key("vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@1.1.1.1:443#VLESS")
                .unwrap();

        let opts = DaemonConfigOptions {
            block_stun: BlockStunMode::Auto,
            ..Default::default()
        };

        let http_val: serde_json::Value =
            serde_json::from_str(&build_singbox_config(&http_key, &opts)).unwrap();
        assert!(http_val["route"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["action"] == "reject" && r["port"] == json!(STUN_TURN_PORTS)));

        let vless_val: serde_json::Value =
            serde_json::from_str(&build_singbox_config(&vless_key, &opts)).unwrap();
        assert!(!vless_val["route"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["action"] == "reject" && r["port"] == json!(STUN_TURN_PORTS)));
    }

    #[test]
    fn test_stun_blocking_explicit_on_and_off() {
        use crate::domain::key_parser::parse_vpn_key;
        use crate::protocol::{BlockStunMode, DaemonConfigOptions};

        let vless_key =
            parse_vpn_key("vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@1.1.1.1:443#VLESS")
                .unwrap();
        let http_key = parse_vpn_key("http://user:pass@1.2.3.4:8080#HTTP").unwrap();

        let opts_on = DaemonConfigOptions {
            block_stun: BlockStunMode::On,
            ..Default::default()
        };
        let vless_val: serde_json::Value =
            serde_json::from_str(&build_singbox_config(&vless_key, &opts_on)).unwrap();
        assert!(vless_val["route"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["action"] == "reject" && r["port"] == json!(STUN_TURN_PORTS)));

        let opts_off = DaemonConfigOptions {
            block_stun: BlockStunMode::Off,
            ..Default::default()
        };
        let http_val: serde_json::Value =
            serde_json::from_str(&build_singbox_config(&http_key, &opts_off)).unwrap();
        assert!(!http_val["route"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["action"] == "reject" && r["port"] == json!(STUN_TURN_PORTS)));
    }

    #[test]
    fn test_full_protection_mode_has_no_country_split_or_lan_bypass() {
        use crate::domain::key_parser::parse_vpn_key;
        use crate::protocol::{DaemonConfigOptions, RoutingMode};

        let key =
            parse_vpn_key("vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@1.1.1.1:443#FullTest")
                .unwrap();
        let opts = DaemonConfigOptions {
            routing_mode: RoutingMode::Full,
            bypass_lan: true,
            route_ru_sites: true,
            direct_countries: vec!["ru".to_string(), "cn".to_string()],
            ..Default::default()
        };

        let val: serde_json::Value =
            serde_json::from_str(&build_singbox_config(&key, &opts)).unwrap();
        assert_eq!(val["route"]["final"], "proxy");

        let route_rules = val["route"]["rules"].as_array().unwrap();
        assert!(!route_rules
            .iter()
            .any(|r| r.get("rule_set").is_some_and(|rs| {
                let s = rs.to_string();
                s.contains("geosite-ru") || s.contains("geoip-private")
            })));

        let dns_rules = val["dns"]["rules"].as_array().unwrap();
        assert!(!dns_rules.iter().any(|r| r
            .get("rule_set")
            .is_some_and(|rs| rs.to_string().contains("geosite-ru"))));
    }

    #[test]
    fn test_smart_mode_batches_multi_country_srs_and_uses_encrypted_direct_dns() {
        use crate::domain::key_parser::parse_vpn_key;
        use crate::protocol::{DaemonConfigOptions, DirectDnsPreset, RoutingMode};

        let key =
            parse_vpn_key("vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@1.1.1.1:443#SmartTest")
                .unwrap();
        let opts = DaemonConfigOptions {
            routing_mode: RoutingMode::Smart,
            direct_countries: vec!["ru".to_string(), "cn".to_string(), "ir".to_string()],
            direct_dns: DirectDnsPreset::Quad9,
            ..Default::default()
        };

        let val: serde_json::Value =
            serde_json::from_str(&build_singbox_config(&key, &opts)).unwrap();
        assert_eq!(val["route"]["final"], "proxy");

        let route_rules = val["route"]["rules"].as_array().unwrap();
        let batch_sites = route_rules.iter().find(|r| {
            r["outbound"] == "direct"
                && r["rule_set"] == json!(["geosite-ru", "geosite-cn", "geosite-ir"])
        });
        assert!(
            batch_sites.is_some(),
            "Ожидалось объединённое правило geosite для стран"
        );

        let dns_servers = val["dns"]["servers"].as_array().unwrap();
        assert!(dns_servers.iter().any(|s| {
            s["tag"] == "direct-dns"
                && s["type"] == "https"
                && s["server"] == "9.9.9.9"
                && s.get("detour").is_none()
        }));

        let dns_rules = val["dns"]["rules"].as_array().unwrap();
        assert!(dns_rules.iter().any(|r| {
            r["server"] == "direct-dns"
                && r["rule_set"] == json!(["geosite-ru", "geosite-cn", "geosite-ir"])
        }));
    }

    #[test]
    fn test_compat_mode_uses_local_dns_for_direct_countries() {
        use crate::domain::key_parser::parse_vpn_key;
        use crate::protocol::{DaemonConfigOptions, DirectDnsPreset, RoutingMode};

        let key =
            parse_vpn_key("vless://a0a0a0a0-a0a0-a0a0-a0a0-a0a0a0a0a0a0@1.1.1.1:443#CompatTest")
                .unwrap();
        let opts = DaemonConfigOptions {
            routing_mode: RoutingMode::Compat,
            direct_countries: vec!["ru".to_string()],
            direct_dns: DirectDnsPreset::Cloudflare,
            ..Default::default()
        };

        let val: serde_json::Value =
            serde_json::from_str(&build_singbox_config(&key, &opts)).unwrap();
        let dns_rules = val["dns"]["rules"].as_array().unwrap();
        assert!(dns_rules
            .iter()
            .any(|r| r["server"] == "local-dns" && r["rule_set"] == json!(["geosite-ru"])));
    }
}
