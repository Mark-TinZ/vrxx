/* settings.rs
 *
 * Copyright 2026 Mark
 *
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 *
 * SPDX-License-Identifier: MPL-2.0
 */

//! # Менеджер настроек приложения (SettingsManager)
//!
//! Отвечает за:
//! - Структуры хранения конфигурации (`AppSettings`, `VpnKeyData`, `RoutingRule`)
//! - Персистентное сохранение на диске в `~/.config/vrxx/settings.json`
//! - Ограничение прав доступа к файлу настроек (`0600`) для защиты ключей и паролей
//! - Асинхронный канал уведомления о необходимости перезапуска ядра (`core_restart_channel`)

use async_channel::{Receiver, Sender};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

/// Глобальный асинхронный канал для отправки сигнала перезапуска ядра при изменении критических настроек.
pub fn core_restart_channel() -> (Sender<()>, Receiver<()>) {
    static CHANNEL: OnceLock<(Sender<()>, Receiver<()>)> = OnceLock::new();
    CHANNEL.get_or_init(async_channel::unbounded).clone()
}

/// Пользовательское правило маршрутизации трафика (домен или IP-диапазон).
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct RoutingRule {
    /// Человекочитаемое имя правила
    pub name: String,
    /// Тип правила (domain, domain_suffix, domain_keyword, ip_cidr, geosite, geoip)
    pub type_: String,
    /// Значение правила (например, "google.com", "192.168.1.0/24", "geosite:youtube")
    pub value: String,
    /// Действие правила ("proxy", "direct", "block")
    pub action: String,
}

/// Структура метаданных пользовательской группы VPN-профилей.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct VpnGroupData {
    /// Уникальный идентификатор группы
    pub id: String,
    /// Пользовательское название группы
    pub name: String,
    /// Развернута ли группа в списке (аккордеон)
    #[serde(default = "default_expanded")]
    pub is_expanded: bool,
}

/// Структура метаданных подписки VPN (удаленный источник ключей по URL).
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct VpnSubscriptionData {
    /// Уникальный идентификатор подписки
    pub id: String,
    /// Отображаемое название подписки
    pub name: String,
    /// URL-адрес подписки (HTTP/HTTPS)
    pub url: String,
    /// Время последнего успешного обновления в читаемом виде
    #[serde(default)]
    pub last_updated: String,
    /// Развернута ли подписка в списке (аккордеон)
    #[serde(default = "default_expanded")]
    pub is_expanded: bool,
}

fn default_expanded() -> bool {
    true
}

/// Структура метаданных сохраненного VPN-профиля / ключа.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct VpnKeyData {
    /// Отображаемое имя профиля
    pub name: String,
    /// Протокол подключения (VLESS, VMess, Shadowsocks, Trojan, Hysteria2, WireGuard, TUIC)
    pub protocol: String,
    /// Флаг активного подключения в текущий момент
    #[serde(default)]
    pub is_active: bool,
    /// Объем входящего трафика (динамическое поле UI, не сериализуется)
    #[serde(skip, default)]
    pub traffic_down: String,
    /// Объем исходящего трафика (динамическое поле UI, не сериализуется)
    #[serde(skip, default)]
    pub traffic_up: String,
    /// Время непрерывного подключения (динамическое поле UI, не сериализуется)
    #[serde(skip, default)]
    pub time_connected: String,
    /// Измеренная задержка/пинг (сохраняется в кеш настроек)
    #[serde(default)]
    pub ping: String,
    /// Географическая локация сервера (страна/город)
    #[serde(default)]
    pub location: String,
    /// Двухбуквенный ISO-код страны (например, "DE", "NL")
    #[serde(default)]
    pub country_code: String,
    /// Город сервера (например, "Frankfurt", "Amsterdam")
    #[serde(default)]
    pub city: String,
    /// Провайдер или хостинг сервера (ISP)
    #[serde(default)]
    pub isp: String,
    /// Часовой пояс сервера
    #[serde(default)]
    pub timezone: String,
    /// Сырой URI ключ подключения (например, "vless://...")
    #[serde(default)]
    pub url: String,
    /// Идентификатор группы или подписки (пусто = без группы)
    #[serde(default)]
    pub group: String,
}

/// Актуальная версия схемы настроек `AppSettings`.
pub const CURRENT_SETTINGS_VERSION: u32 = 2;

/// Глобальные настройки приложения VRXX.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct AppSettings {
    /// Версия схемы настроек для безопасных однократных миграций
    #[serde(default = "default_legacy_settings_version")]
    pub settings_version: u32,
    /// Цветовая схема интерфейса ("default", "force-light", "force-dark")
    #[serde(default = "default_theme")]
    pub theme: String,
    /// Язык интерфейса ("system", "en", "ru")
    #[serde(default = "default_language")]
    pub language: String,
    /// Выбранный движок маршрутизации
    #[serde(default = "default_core")]
    pub core: String,
    /// Режим TUN (прозрачная системная виртуальная сетевая карта)
    #[serde(default = "default_tun_mode")]
    pub tun_mode: bool,

    // --- Общие параметры приложения ---
    /// Запуск приложения в фоне при старте системы
    #[serde(default = "default_autostart")]
    pub autostart: bool,
    /// Автоматическое подключение к последнему активному профилю при запуске
    #[serde(default = "default_connect_startup")]
    pub connect_on_startup: bool,
    /// Включить всплывающие системные уведомления
    #[serde(default = "default_notifications")]
    pub notifications: bool,
    /// Уровень уведомлений ("all", "important", "none")
    #[serde(default = "default_notification_level")]
    pub notification_level: String,
    /// Режим стримера (скрытие реальных IP и секретных ссылок в GUI)
    #[serde(default = "default_streamer_mode")]
    pub streamer_mode: bool,
    /// Уровень логирования процесса sing-box ("error", "warning", "info", "debug")
    #[serde(default = "default_log_level")]
    pub log_level: String,

    // --- Настройки системного и локального прокси ---
    /// Автоматическая настройка системного прокси GNOME через GSettings
    #[serde(default = "default_system_proxy")]
    pub set_system_proxy: bool,
    /// Локальный порт SOCKS5 прокси
    #[serde(default = "default_socks_port")]
    pub socks_port: u16,
    /// Локальный порт HTTP прокси
    #[serde(default = "default_http_port")]
    pub http_port: u16,
    /// Разрешить входящие подключения к прокси из локальной сети (LAN)
    #[serde(default)]
    pub allow_lan: bool,

    // --- Расширенные сетевые настройки ---
    /// Сниффинг пакетов (извлечение доменов из SNI/HTTP для маршрутизации)
    #[serde(default = "default_enable_sniffing")]
    pub enable_sniffing: bool,
    /// Блокировка QUIC (UDP 443) для принудительного использования TCP
    #[serde(default = "default_block_quic")]
    pub block_quic: bool,
    /// Стратегия разрешения доменов ("AsIs", "PreferIPv4", "PreferIPv6")
    #[serde(default = "default_domain_strategy")]
    pub domain_strategy: String,
    /// Обход локальной сети (не направлять локальный трафик в VPN)
    #[serde(default = "default_bypass_lan")]
    pub bypass_lan: bool,
    /// Использование Fake DNS (198.18.0.0/15) для ускорения ответа
    #[serde(default = "default_enable_fake_dns")]
    pub enable_fake_dns: bool,
    /// Локальный DNS сервер
    #[serde(default)]
    pub enable_local_dns: bool,
    /// Мультиплексирование TCP-соединений (Mux)
    #[serde(default)]
    pub enable_mux: bool,
    /// Количество параллельных потоков мультиплексирования
    #[serde(default = "default_mux_concurrency")]
    pub mux_concurrency: i32,
    /// Фрагментация TLS-пакетов для обхода DPI
    #[serde(default)]
    pub enable_fragment: bool,

    // --- Параметры замера задержки (Ping) ---
    /// Выбранный алгоритм пинга ("tcp_handshake", "icmp_ping", "http_get", "http_head")
    #[serde(default = "default_ping_algorithm")]
    pub ping_algorithm: String,
    /// Целевой URL для замера HTTP задержки
    #[serde(default = "default_ping_target_url")]
    pub ping_target_url: String,
    /// Автоматический замер задержки всех ключей при старте приложения
    #[serde(default = "default_auto_ping_startup")]
    pub auto_ping_on_startup: bool,
    /// Периодический автопинг по кулдауну в секундах (0 = выключен, 300 = 5 мин, 600 = 10 мин, 900 = 15 мин, 1800 = 30 мин, 3600 = 1 час)
    #[serde(default = "default_auto_ping_interval")]
    pub auto_ping_interval: u64,

    /// Список сохраненных профилей VPN (сохраняется в зашифрованном виде в data.dat)
    #[serde(skip, default)]
    pub keys: Vec<VpnKeyData>,
    /// Белый список адресов и доменов
    #[serde(default)]
    pub whitelist: Vec<String>,
    /// Флаг включения кастомной маршрутизации
    #[serde(default = "default_enable_routing")]
    pub enable_routing: bool,
    /// Глобальный режим маршрутизации ("bypass" или "proxy")
    #[serde(default = "default_routing_mode")]
    pub routing_mode: String,

    // --- Предустановленные региональные правила ---
    /// Направлять трафик РФ напрямую (обход, легаси флаг)
    #[serde(default = "default_route_ru")]
    pub route_ru: bool,
    /// Направлять сайты РФ напрямую (GeoSite RU category-ru)
    #[serde(default = "default_route_ru_sites")]
    pub route_ru_sites: bool,
    /// Направлять IP-адреса РФ напрямую (GeoIP RU ru)
    #[serde(default = "default_route_ru_ips")]
    pub route_ru_ips: bool,

    /// Направлять трафик Ирана напрямую (обход, легаси флаг)
    #[serde(default)]
    pub route_ir: bool,
    /// Направлять сайты Ирана напрямую (GeoSite IR category-ir)
    #[serde(default)]
    pub route_ir_sites: bool,
    /// Направлять IP-адреса Ирана напрямую (GeoIP IR ir)
    #[serde(default)]
    pub route_ir_ips: bool,

    /// Направлять трафик Китая напрямую (обход, легаси флаг)
    #[serde(default)]
    pub route_cn: bool,
    /// Направлять сайты Китая напрямую (GeoSite CN cn)
    #[serde(default)]
    pub route_cn_sites: bool,
    /// Направлять IP-адреса Китая напрямую (GeoIP CN geoip-cn)
    #[serde(default)]
    pub route_cn_ips: bool,

    /// Направлять ресурсы из базы Antifilter через VPN
    #[serde(default)]
    pub route_antifilter: bool,
    /// Блокировать рекламные домены (GeoSite category-ads-all)
    #[serde(default)]
    pub block_ads: bool,
    /// Автоматически обновлять базы гео-данных (GeoIP / GeoSite .srs)
    #[serde(default = "default_auto_update_geodata")]
    pub auto_update_geodata: bool,
    /// Интервал обновления баз гео-данных в днях (1, 7, 14, 30)
    #[serde(default = "default_geodata_update_interval_days")]
    pub geodata_update_interval_days: u32,

    /// Принудительно отключить IPv6 (legacy, синхронизируется с `ipv6_mode`)
    #[serde(default = "default_disable_ipv6")]
    pub disable_ipv6: bool,
    /// Системный Kill Switch на базе nftables
    #[serde(default = "default_kill_switch")]
    pub kill_switch: bool,
    /// Сохранять блокировку Kill Switch при перезапуске демона и перезагрузке
    #[serde(default = "default_kill_switch_persistent")]
    pub kill_switch_persistent: bool,
    /// Автоматическое переподключение при обрыве/падении ядра
    #[serde(default = "default_auto_reconnect")]
    pub auto_reconnect: bool,
    /// Максимальное число попыток автопереподключения до блокировки
    #[serde(default = "default_max_reconnect_attempts")]
    pub max_reconnect_attempts: u32,
    /// Интервал сквозного health-check через туннель (в секундах)
    #[serde(default = "default_health_check_interval_secs")]
    pub health_check_interval_secs: u32,
    /// URL-адреса для проверки сквозной связности туннеля
    #[serde(default = "default_health_check_urls")]
    pub health_check_urls: Vec<String>,
    /// Режим обработки IPv6 ("block" | "tunnel")
    #[serde(default = "default_ipv6_mode")]
    pub ipv6_mode: String,
    /// Политика блокировки STUN/TURN для защиты от WebRTC-утечек ("auto" | "on" | "off")
    #[serde(default = "default_block_stun")]
    pub block_stun: String,
    /// Автоматическая самопроверка защиты туннеля после подключения
    #[serde(default = "default_protection_check")]
    pub protection_check: bool,
    /// Список кодов стран (ISO-3166), направляемых напрямую в режиме умной маршрутизации
    #[serde(default)]
    pub direct_countries: Vec<String>,
    /// Пресет шифрованного DNS для прямых доменов ("cloudflare", "google", "quad9", "adguard", "yandex", "system")
    #[serde(default = "default_direct_dns")]
    pub direct_dns: String,
    /// Список пользовательских правил маршрутизации
    #[serde(default)]
    pub routing_rules: Vec<RoutingRule>,
    /// Пользовательские группы для организации ключей
    #[serde(default)]
    pub groups: Vec<VpnGroupData>,
    /// Подписки на удаленные списки VPN-ключей
    #[serde(default)]
    pub subscriptions: Vec<VpnSubscriptionData>,
}

// Функции значений по умолчанию для serde
fn default_direct_dns() -> String {
    "cloudflare".to_string()
}
fn default_legacy_settings_version() -> u32 {
    1
}
fn default_tun_mode() -> bool {
    true
}
fn default_kill_switch() -> bool {
    true
}
fn default_kill_switch_persistent() -> bool {
    true
}
fn default_auto_reconnect() -> bool {
    true
}
fn default_max_reconnect_attempts() -> u32 {
    10
}
fn default_health_check_interval_secs() -> u32 {
    15
}
fn default_health_check_urls() -> Vec<String> {
    vec![
        "https://www.gstatic.com/generate_204".to_string(),
        "https://cp.cloudflare.com/".to_string(),
    ]
}
fn default_ipv6_mode() -> String {
    "block".to_string()
}
fn default_block_stun() -> String {
    "auto".to_string()
}
fn default_protection_check() -> bool {
    true
}
fn default_theme() -> String {
    "default".to_string()
}
fn default_language() -> String {
    "system".to_string()
}
fn default_core() -> String {
    "sing-box".to_string()
}
fn default_system_proxy() -> bool {
    true
}
fn default_socks_port() -> u16 {
    10808
}
fn default_http_port() -> u16 {
    10809
}
fn default_autostart() -> bool {
    true
}
fn default_connect_startup() -> bool {
    false
}
fn default_notifications() -> bool {
    true
}
fn default_notification_level() -> String {
    "all".to_string()
}
fn default_streamer_mode() -> bool {
    false
}
fn default_log_level() -> String {
    "info".to_string()
}
fn default_domain_strategy() -> String {
    "PreferIPv4".to_string()
}
fn default_enable_sniffing() -> bool {
    true
}
fn default_block_quic() -> bool {
    true
}
fn default_bypass_lan() -> bool {
    true
}
fn default_enable_fake_dns() -> bool {
    true
}
fn default_disable_ipv6() -> bool {
    true
}
fn default_enable_routing() -> bool {
    true
}
fn default_routing_mode() -> String {
    "bypass".to_string()
}
fn default_route_ru() -> bool {
    true
}
fn default_route_ru_sites() -> bool {
    true
}
fn default_route_ru_ips() -> bool {
    true
}
fn default_mux_concurrency() -> i32 {
    8
}
fn default_ping_algorithm() -> String {
    "via_proxy_get".to_string()
}
fn default_ping_target_url() -> String {
    "https://www.gstatic.com/generate_204".to_string()
}
fn default_auto_ping_startup() -> bool {
    true
}
fn default_auto_ping_interval() -> u64 {
    0
}
fn default_auto_update_geodata() -> bool {
    false
}
fn default_geodata_update_interval_days() -> u32 {
    7
}

impl Default for AppSettings {
    fn default() -> Self {
        Self::new()
    }
}

impl AppSettings {
    /// Создает новый экземпляр настроек с параметрами по умолчанию.
    pub fn new() -> Self {
        Self {
            settings_version: CURRENT_SETTINGS_VERSION,
            theme: "default".to_string(),
            language: default_language(),
            core: default_core(),
            tun_mode: default_tun_mode(),
            autostart: default_autostart(),
            connect_on_startup: default_connect_startup(),
            notifications: default_notifications(),
            notification_level: default_notification_level(),
            streamer_mode: default_streamer_mode(),
            log_level: default_log_level(),
            set_system_proxy: default_system_proxy(),
            socks_port: default_socks_port(),
            http_port: default_http_port(),
            allow_lan: false,
            enable_sniffing: default_enable_sniffing(),
            block_quic: default_block_quic(),
            domain_strategy: default_domain_strategy(),
            bypass_lan: default_bypass_lan(),
            enable_fake_dns: default_enable_fake_dns(),
            enable_local_dns: false,
            enable_mux: false,
            mux_concurrency: default_mux_concurrency(),
            enable_fragment: false,
            ping_algorithm: default_ping_algorithm(),
            ping_target_url: default_ping_target_url(),
            auto_ping_on_startup: default_auto_ping_startup(),
            auto_ping_interval: default_auto_ping_interval(),
            keys: vec![],
            whitelist: vec![],
            enable_routing: default_enable_routing(),
            routing_mode: default_routing_mode(),
            routing_rules: vec![],
            route_ru: default_route_ru(),
            route_ru_sites: default_route_ru_sites(),
            route_ru_ips: default_route_ru_ips(),
            route_ir: false,
            route_ir_sites: false,
            route_ir_ips: false,
            route_cn: false,
            route_cn_sites: false,
            route_cn_ips: false,
            route_antifilter: false,
            block_ads: false,
            auto_update_geodata: default_auto_update_geodata(),
            geodata_update_interval_days: default_geodata_update_interval_days(),
            disable_ipv6: default_disable_ipv6(),
            kill_switch: default_kill_switch(),
            kill_switch_persistent: default_kill_switch_persistent(),
            auto_reconnect: default_auto_reconnect(),
            max_reconnect_attempts: default_max_reconnect_attempts(),
            health_check_interval_secs: default_health_check_interval_secs(),
            health_check_urls: default_health_check_urls(),
            ipv6_mode: default_ipv6_mode(),
            block_stun: default_block_stun(),
            protection_check: default_protection_check(),
            direct_countries: Vec::new(),
            direct_dns: default_direct_dns(),
            groups: Vec::new(),
            subscriptions: Vec::new(),
        }
    }
}

/// Управляющий объект для чтения и записи настроек и защищенного хранилища ключей на диск.
pub struct SettingsManager {
    config_path: PathBuf,
    data_path: PathBuf,
}

impl Default for SettingsManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsManager {
    /// Создает экземпляр менеджера и инициализирует пути `~/.config/vrxx/settings.json` и `~/.config/vrxx/data.dat`.
    pub fn new() -> Self {
        let mut path = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("vrxx");
        let _ = fs::create_dir_all(&path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
        }
        let config_path = path.join("settings.json");
        let data_path = path.join("data.dat");
        Self {
            config_path,
            data_path,
        }
    }

    /// Создает экземпляр менеджера с заданными путями (для изолированного модульного тестирования).
    pub fn with_paths(config_path: PathBuf, data_path: PathBuf) -> Self {
        Self {
            config_path,
            data_path,
        }
    }

    /// Загружает список пользовательских групп.
    pub fn load_groups(&self) -> Vec<VpnGroupData> {
        self.load().groups
    }

    /// Сохраняет список пользовательских групп.
    pub fn save_groups(&self, groups: &[VpnGroupData]) {
        let mut settings = self.load();
        settings.groups = groups.to_vec();
        self.save_settings_only(&settings);
    }

    /// Загружает список подписок.
    pub fn load_subscriptions(&self) -> Vec<VpnSubscriptionData> {
        self.load().subscriptions
    }

    /// Сохраняет список подписок.
    pub fn save_subscriptions(&self, subs: &[VpnSubscriptionData]) {
        let mut settings = self.load();
        settings.subscriptions = subs.to_vec();
        self.save_settings_only(&settings);
    }

    /// Загружает настройки из JSON файла на диске и профили из зашифрованного `data.dat`.
    pub fn load(&self) -> AppSettings {
        // 1. Проверка на необходимость миграции старого формата settings.json в зашифрованный data.dat
        self.try_migrate_legacy_keys();

        // 2. Попытка прочитать и распарсить открытый файл настроек
        let mut settings = if let Ok(content) = fs::read_to_string(&self.config_path) {
            if let Ok(mut parsed) = serde_json::from_str::<AppSettings>(&content) {
                self.migrate_legacy_rules(&mut parsed);
                parsed
            } else {
                tracing::warn!(
                    "Settings file {:?} is corrupt or empty. Attempting backup restore...",
                    self.config_path
                );
                self.load_settings_backup()
            }
        } else {
            self.load_settings_backup()
        };

        // 3. Загрузка профилей из зашифрованного data.dat
        settings.keys = self.load_keys();

        settings
    }

    /// Загружает настройки из резервной копии `.bak`.
    fn load_settings_backup(&self) -> AppSettings {
        let bak_path = self.config_path.with_extension("json.bak");
        if bak_path.exists() {
            if let Ok(bak_content) = fs::read_to_string(&bak_path) {
                if let Ok(mut settings) = serde_json::from_str::<AppSettings>(&bak_content) {
                    tracing::info!("Settings successfully restored from {:?}", bak_path);
                    self.migrate_legacy_rules(&mut settings);
                    let _ = fs::copy(&bak_path, &self.config_path);
                    return settings;
                }
            }
        }
        AppSettings::new()
    }

    /// Проверяет наличие открытых ключей в старом файле `settings.json` и переносит их в `data.dat`.
    fn try_migrate_legacy_keys(&self) {
        if self.data_path.exists() || !self.config_path.exists() {
            return;
        }

        if let Ok(content) = fs::read_to_string(&self.config_path) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Some(keys_val) = val.get("keys") {
                    if let Ok(legacy_keys) =
                        serde_json::from_value::<Vec<VpnKeyData>>(keys_val.clone())
                    {
                        if !legacy_keys.is_empty() {
                            tracing::info!(
                                "Found {} plain keys in settings.json. Migrating to encrypted data.dat...",
                                legacy_keys.len()
                            );
                            self.save_keys(&legacy_keys);

                            // Перезаписываем settings.json в чистом виде без открытых ключей
                            if let Ok(settings) = serde_json::from_value::<AppSettings>(val.clone())
                            {
                                self.save_settings_only(&settings);
                            }
                        }
                    }
                }
            }
        }
    }

    fn migrate_legacy_rules(&self, settings: &mut AppSettings) {
        if settings.core == "xray" || settings.core.is_empty() {
            settings.core = "sing-box".to_string();
        }
        if settings.route_ru && !settings.route_ru_sites && !settings.route_ru_ips {
            settings.route_ru_sites = true;
            settings.route_ru_ips = true;
        }
        if settings.route_cn && !settings.route_cn_sites && !settings.route_cn_ips {
            settings.route_cn_sites = true;
            settings.route_cn_ips = true;
        }
        if settings.route_ir && !settings.route_ir_sites && !settings.route_ir_ips {
            settings.route_ir_sites = true;
            settings.route_ir_ips = true;
        }
        if settings.settings_version < CURRENT_SETTINGS_VERSION {
            settings.ipv6_mode = if settings.disable_ipv6 {
                "block".to_string()
            } else {
                "tunnel".to_string()
            };
            if settings.direct_countries.is_empty() {
                if settings.route_ru || settings.route_ru_sites || settings.route_ru_ips {
                    settings.direct_countries.push("ru".to_string());
                }
                if settings.route_cn || settings.route_cn_sites || settings.route_cn_ips {
                    settings.direct_countries.push("cn".to_string());
                }
                if settings.route_ir || settings.route_ir_sites || settings.route_ir_ips {
                    settings.direct_countries.push("ir".to_string());
                }
            }
            settings.settings_version = CURRENT_SETTINGS_VERSION;
        }
    }

    /// Синхронно и атомарно сохраняет только настройки приложения в `settings.json` (права 0600).
    pub fn save_settings_only(&self, settings: &AppSettings) {
        if let Ok(content) = serde_json::to_string_pretty(settings) {
            let tmp_path = self.config_path.with_extension("json.tmp");
            let bak_path = self.config_path.with_extension("json.bak");

            let write_res = (|| -> std::io::Result<()> {
                if let Some(parent) = self.config_path.parent() {
                    let _ = fs::create_dir_all(parent);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
                    }
                }

                #[cfg(unix)]
                {
                    use std::io::Write;
                    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
                    let mut opts = std::fs::OpenOptions::new();
                    opts.create(true).write(true).truncate(true).mode(0o600);

                    let mut file = opts.open(&tmp_path)?;
                    let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
                    file.write_all(content.as_bytes())?;
                    file.sync_all()?;
                }
                #[cfg(not(unix))]
                {
                    std::fs::write(&tmp_path, content.as_bytes())?;
                }

                std::fs::rename(&tmp_path, &self.config_path)?;
                let _ = std::fs::copy(&self.config_path, &bak_path);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(&bak_path, std::fs::Permissions::from_mode(0o600));
                }
                Ok(())
            })();

            if let Err(e) = write_res {
                tracing::error!(
                    "Error saving settings atomically to {:?}: {}",
                    self.config_path,
                    e
                );
            }
        }
    }

    /// Синхронно и атомарно сохраняет настройки в `settings.json` и профили в `data.dat`.
    pub fn save(&self, settings: &AppSettings) {
        self.save_settings_only(settings);
        self.save_keys(&settings.keys);
    }

    /// Загружает и расшифровывает список VPN-профилей из `data.dat` (с fallback на `data.dat.bak`).
    /// При обнаружении устаревшего контейнера VRXXDAT1 автоматически выполняет прозрачную миграцию в VRXXDAT2.
    pub fn load_keys(&self) -> Vec<VpnKeyData> {
        // 1. Попытка чтения и дешифрования основного файла data.dat
        if self.data_path.exists() {
            match fs::read(&self.data_path) {
                Ok(bytes) => {
                    let is_legacy = bytes.starts_with(crate::crypto::keystore::MAGIC_HEADER_V1);
                    match crate::crypto::keystore::decrypt_keys(&bytes) {
                        Ok(keys) => {
                            if is_legacy {
                                tracing::info!(
                                    "Migrated legacy VRXXDAT1 keys to user-isolated VRXXDAT2 container format"
                                );
                                self.save_keys(&keys);
                            }
                            return keys;
                        }
                        Err(e) => {
                            tracing::warn!(
                                "Failed to decrypt {:?}: {e}. Attempting backup restore...",
                                self.data_path
                            );
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("Failed to read file {:?}: {e}", self.data_path);
                }
            }
        }

        // 2. Попытка восстановления из резервной копии data.dat.bak
        let bak_path = self.data_path.with_extension("dat.bak");
        if bak_path.exists() {
            if let Ok(bak_bytes) = fs::read(&bak_path) {
                let is_bak_legacy = bak_bytes.starts_with(crate::crypto::keystore::MAGIC_HEADER_V1);
                if let Ok(keys) = crate::crypto::keystore::decrypt_keys(&bak_bytes) {
                    if is_bak_legacy {
                        tracing::info!(
                            "Migrated legacy VRXXDAT1 keys to user-isolated VRXXDAT2 container format"
                        );
                        self.save_keys(&keys);
                    } else {
                        tracing::info!(
                            "Encrypted keys successfully restored from backup {:?}",
                            bak_path
                        );
                        let _ = fs::copy(&bak_path, &self.data_path);
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let _ = fs::set_permissions(
                                &self.data_path,
                                std::fs::Permissions::from_mode(0o600),
                            );
                        }
                    }
                    return keys;
                }
            }
        }

        Vec::new()
    }

    /// Атомарно сохраняет список VPN-профилей в зашифрованный файл `data.dat` с правами 0600.
    pub fn save_keys(&self, keys: &[VpnKeyData]) {
        let encrypted_container = match crate::crypto::keystore::encrypt_keys(keys) {
            Ok(data) => data,
            Err(e) => {
                tracing::error!("Critical error encrypting VPN profiles: {e}");
                return;
            }
        };

        let tmp_path = self.data_path.with_extension("dat.tmp");
        let bak_path = self.data_path.with_extension("dat.bak");

        let write_res = (|| -> std::io::Result<()> {
            if let Some(parent) = self.data_path.parent() {
                let _ = fs::create_dir_all(parent);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
                }
            }

            #[cfg(unix)]
            {
                use std::io::Write;
                use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
                let mut opts = std::fs::OpenOptions::new();
                opts.create(true).write(true).truncate(true).mode(0o600);

                let mut file = opts.open(&tmp_path)?;
                let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
                file.write_all(&encrypted_container)?;
                file.sync_all()?;
            }
            #[cfg(not(unix))]
            {
                std::fs::write(&tmp_path, &encrypted_container)?;
            }

            std::fs::rename(&tmp_path, &self.data_path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &self.data_path,
                    std::fs::Permissions::from_mode(0o600),
                );
            }
            let _ = std::fs::copy(&self.data_path, &bak_path);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&bak_path, std::fs::Permissions::from_mode(0o600));
            }
            Ok(())
        })();

        if let Err(e) = write_res {
            tracing::error!(
                "Error saving encrypted keys atomically to {:?}: {}",
                self.data_path,
                e
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_settings_manager_atomic_save_and_backup() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("settings.json");
        let data_path = temp_dir.path().join("data.dat");
        let manager = SettingsManager::with_paths(config_path.clone(), data_path.clone());

        let mut settings = AppSettings::new();
        settings.enable_fake_dns = true;
        settings.keys.push(VpnKeyData {
            name: "Test Server".to_string(),
            protocol: "VLESS".to_string(),
            is_active: false,
            traffic_down: "0 MB".to_string(),
            traffic_up: "0 MB".to_string(),
            time_connected: "00:00:00".to_string(),
            ping: "50 ms".to_string(),
            location: "DE".to_string(),
            country_code: "DE".to_string(),
            city: "Frankfurt".to_string(),
            isp: "Hetzner".to_string(),
            timezone: "UTC+1".to_string(),
            url: "vless://test@1.1.1.1:443#Test".to_string(),
            group: String::new(),
        });

        manager.save(&settings);

        // Проверяем, что созданы оба файла: открытый settings.json и зашифрованный data.dat
        assert!(config_path.exists(), "settings.json должен существовать");
        assert!(data_path.exists(), "data.dat должен существовать");

        // Проверяем, что в settings.json нет открытых ссылок vless://
        let json_content = fs::read_to_string(&config_path).unwrap();
        assert!(
            !json_content.contains("vless://"),
            "settings.json не должен содержать открытые ключи"
        );

        // Проверяем, что data.dat является зашифрованным бинарным файлом
        let dat_content = fs::read(&data_path).unwrap();
        assert_eq!(&dat_content[0..8], crate::crypto::keystore::MAGIC_HEADER);

        // Проверяем корректность загрузки
        let loaded = manager.load();
        assert!(loaded.enable_fake_dns);
        assert_eq!(loaded.keys.len(), 1);
        assert_eq!(loaded.keys[0].name, "Test Server");
        assert_eq!(loaded.keys[0].ping, "50 ms");
        assert_eq!(loaded.keys[0].url, "vless://test@1.1.1.1:443#Test");

        // Проверяем обновление и создание бэкапа data.dat.bak
        let mut updated = loaded.clone();
        updated.keys.push(VpnKeyData {
            name: "Second Server".to_string(),
            protocol: "Trojan".to_string(),
            is_active: false,
            traffic_down: "0 MB".to_string(),
            traffic_up: "0 MB".to_string(),
            time_connected: "00:00:00".to_string(),
            ping: "30 ms".to_string(),
            location: "NL".to_string(),
            country_code: "NL".to_string(),
            city: "Amsterdam".to_string(),
            isp: "DigitalOcean".to_string(),
            timezone: "UTC+1".to_string(),
            url: "trojan://test@1.1.1.1:443#Trojan".to_string(),
            group: String::new(),
        });
        manager.save(&updated);

        let bak_path = data_path.with_extension("dat.bak");
        assert!(
            bak_path.exists(),
            "Резервная копия data.dat.bak должна быть создана"
        );
        let cfg_bak_path = config_path.with_extension("json.bak");
        assert!(
            cfg_bak_path.exists(),
            "Резервная копия settings.json.bak должна быть создана"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(&bak_path).unwrap();
            assert_eq!(
                meta.permissions().mode() & 0o777,
                0o600,
                "Права на backup файл data.dat.bak должны быть 0600"
            );
            let cfg_meta = std::fs::metadata(&cfg_bak_path).unwrap();
            assert_eq!(
                cfg_meta.permissions().mode() & 0o777,
                0o600,
                "Права на backup файл settings.json.bak должны быть 0600"
            );
        }

        // Симулируем повреждение основного data.dat -> должен восстановиться из .bak
        std::fs::write(&data_path, b"corrupted data").unwrap();
        let recovered = manager.load();
        assert_eq!(
            recovered.keys.len(),
            2,
            "Должны восстановиться 2 ключа из data.dat.bak"
        );
    }

    #[test]
    fn test_settings_manager_legacy_migration() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("settings.json");
        let data_path = temp_dir.path().join("data.dat");
        let manager = SettingsManager::with_paths(config_path.clone(), data_path.clone());

        // Создаем старый settings.json с открытым массивом keys
        let legacy_json = r#"{
            "theme": "force-dark",
            "language": "ru",
            "keys": [
                {
                    "name": "Legacy Server",
                    "protocol": "VLESS",
                    "url": "vless://legacy-uuid@1.1.1.1:443#Legacy",
                    "location": "FI",
                    "timezone": "UTC+2",
                    "ping": "25 ms"
                }
            ]
        }"#;
        fs::write(&config_path, legacy_json).unwrap();

        // Загрузка должна обнаружить старые ключи, зашифровать их в data.dat и очистить settings.json
        let loaded = manager.load();
        assert_eq!(loaded.theme, "force-dark");
        assert_eq!(loaded.language, "ru");
        assert_eq!(loaded.keys.len(), 1);
        assert_eq!(loaded.keys[0].name, "Legacy Server");
        assert_eq!(loaded.keys[0].url, "vless://legacy-uuid@1.1.1.1:443#Legacy");

        // Проверяем, что data.dat теперь существует
        assert!(
            data_path.exists(),
            "data.dat должен быть создан после миграции"
        );

        // Проверяем, что исходный settings.json очищен от открытых ключей
        let cleaned_json = fs::read_to_string(&config_path).unwrap();
        assert!(
            !cleaned_json.contains("vless://"),
            "settings.json больше не должен содержать открытых ключей"
        );
    }

    #[test]
    fn test_settings_geo_data_fields() {
        let defaults = AppSettings::new();
        assert!(!defaults.auto_update_geodata);
        assert_eq!(defaults.geodata_update_interval_days, 7);

        // Проверяем десериализацию из JSON без этих полей (обратная совместимость)
        let json_without_geo = "{}";
        let parsed: AppSettings = serde_json::from_str(json_without_geo).unwrap();
        assert!(!parsed.auto_update_geodata);
        assert_eq!(parsed.geodata_update_interval_days, 7);

        // Проверяем явные значения
        let json_with_geo = r#"{"auto_update_geodata": true, "geodata_update_interval_days": 14}"#;
        let parsed_with_geo: AppSettings = serde_json::from_str(json_with_geo).unwrap();
        assert!(parsed_with_geo.auto_update_geodata);
        assert_eq!(parsed_with_geo.geodata_update_interval_days, 14);
    }

    #[test]
    fn test_settings_manager_vrxxdat1_auto_migration_to_vrxxdat2() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("settings.json");
        let data_path = temp_dir.path().join("data.dat");
        let bak_path = temp_dir.path().join("data.dat.bak");
        let manager = SettingsManager::with_paths(config_path, data_path.clone());

        // 1. Prepare legacy V1 encrypted container using machine_id
        let legacy_machine_id = crate::crypto::keystore::get_machine_id()
            .unwrap_or_else(|_| "0123456789abcdef0123456789abcdef".to_string());
        let initial_keys = vec![VpnKeyData {
            name: "Legacy Germany Server".to_string(),
            protocol: "VLESS".to_string(),
            is_active: false,
            traffic_down: "0 MB".to_string(),
            traffic_up: "0 MB".to_string(),
            time_connected: "00:00:00".to_string(),
            ping: "45 ms".to_string(),
            location: "DE".to_string(),
            country_code: "DE".to_string(),
            city: "Frankfurt".to_string(),
            isp: "Hetzner".to_string(),
            timezone: "UTC+1".to_string(),
            url: "vless://test-uuid@1.2.3.4:443?security=reality&sni=example.com#Germany"
                .to_string(),
            group: String::new(),
        }];

        let legacy_encrypted =
            crate::crypto::keystore::encrypt_keys_with_id(&initial_keys, &legacy_machine_id)
                .expect("Legacy encryption should succeed");
        assert_eq!(
            &legacy_encrypted[0..8],
            crate::crypto::keystore::MAGIC_HEADER_V1
        );

        // Write legacy container to data.dat
        fs::write(&data_path, &legacy_encrypted).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&data_path, fs::Permissions::from_mode(0o600)).unwrap();
        }

        // 2. Call load_keys() -> should detect VRXXDAT1, decrypt, re-encrypt as VRXXDAT2, and persist
        let loaded_keys = manager.load_keys();
        assert_eq!(loaded_keys.len(), 1);
        assert_eq!(loaded_keys[0].name, "Legacy Germany Server");
        assert_eq!(loaded_keys[0].url, initial_keys[0].url);

        // 3. Verify data.dat on disk is now VRXXDAT2 with 0600 permissions
        let migrated_bytes = fs::read(&data_path).unwrap();
        assert_eq!(
            &migrated_bytes[0..8],
            crate::crypto::keystore::MAGIC_HEADER_V2
        );
        assert_eq!(
            crate::crypto::keystore::container_version(&migrated_bytes).unwrap(),
            2
        );

        // 4. Verify data.dat.bak is also created/updated with VRXXDAT2 and 0600
        assert!(bak_path.exists());
        let bak_bytes = fs::read(&bak_path).unwrap();
        assert_eq!(&bak_bytes[0..8], crate::crypto::keystore::MAGIC_HEADER_V2);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&data_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let bak_mode = fs::metadata(&bak_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(bak_mode, 0o600);
        }
    }

    #[test]
    fn test_settings_manager_backup_vrxxdat1_auto_migration() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("settings.json");
        let data_path = temp_dir.path().join("data.dat");
        let bak_path = temp_dir.path().join("data.dat.bak");
        let manager = SettingsManager::with_paths(config_path, data_path.clone());

        let legacy_machine_id = crate::crypto::keystore::get_machine_id()
            .unwrap_or_else(|_| "0123456789abcdef0123456789abcdef".to_string());
        let initial_keys = vec![VpnKeyData {
            name: "Backup Recovered Server".to_string(),
            protocol: "Shadowsocks".to_string(),
            is_active: false,
            traffic_down: "0 MB".to_string(),
            traffic_up: "0 MB".to_string(),
            time_connected: "00:00:00".to_string(),
            ping: "30 ms".to_string(),
            location: "NL".to_string(),
            country_code: "NL".to_string(),
            city: "Amsterdam".to_string(),
            isp: "DigitalOcean".to_string(),
            timezone: "UTC+1".to_string(),
            url: "ss://test@5.6.7.8:8388#Backup".to_string(),
            group: String::new(),
        }];

        let legacy_encrypted =
            crate::crypto::keystore::encrypt_keys_with_id(&initial_keys, &legacy_machine_id)
                .expect("Legacy encryption should succeed");

        // Primary data.dat is corrupted
        fs::write(&data_path, b"corrupted garbage bytes").unwrap();
        // Backup is legacy V1
        fs::write(&bak_path, &legacy_encrypted).unwrap();

        let loaded_keys = manager.load_keys();
        assert_eq!(loaded_keys.len(), 1);
        assert_eq!(loaded_keys[0].name, "Backup Recovered Server");

        // Now data.dat should be migrated to V2
        let restored_bytes = fs::read(&data_path).unwrap();
        assert_eq!(
            &restored_bytes[0..8],
            crate::crypto::keystore::MAGIC_HEADER_V2
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&data_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn test_new_settings_have_secure_defaults() {
        let s = AppSettings::new();
        assert_eq!(s.settings_version, CURRENT_SETTINGS_VERSION);
        assert!(s.tun_mode);
        assert!(s.kill_switch);
        assert!(s.kill_switch_persistent);
        assert!(s.auto_reconnect);
        assert_eq!(s.max_reconnect_attempts, 10);
        assert_eq!(s.health_check_interval_secs, 15);
        assert_eq!(s.health_check_urls.len(), 2);
        assert_eq!(s.ipv6_mode, "block");
        assert_eq!(s.block_stun, "auto");
        assert!(s.disable_ipv6);
    }

    #[test]
    fn test_legacy_settings_json_migration_preserves_explicit_proxy_mode() {
        let legacy_json = r#"{
            "tun_mode": false,
            "disable_ipv6": false
        }"#;
        let mut settings: AppSettings = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(settings.settings_version, 1);
        assert!(!settings.tun_mode);

        let manager = SettingsManager::new();
        manager.migrate_legacy_rules(&mut settings);

        assert_eq!(settings.settings_version, CURRENT_SETTINGS_VERSION);
        assert!(
            !settings.tun_mode,
            "Явный выбор режима прокси должен сохраниться"
        );
        assert_eq!(settings.ipv6_mode, "tunnel");
        assert!(settings.kill_switch);
        assert!(settings.auto_reconnect);
    }

    #[test]
    fn test_legacy_settings_json_without_tun_mode_defaults_to_tun() {
        let legacy_json = r#"{
            "theme": "force-dark"
        }"#;
        let mut settings: AppSettings = serde_json::from_str(legacy_json).unwrap();
        let manager = SettingsManager::new();
        manager.migrate_legacy_rules(&mut settings);

        assert_eq!(settings.settings_version, CURRENT_SETTINGS_VERSION);
        assert!(settings.tun_mode);
        assert_eq!(settings.ipv6_mode, "block");
    }
}
