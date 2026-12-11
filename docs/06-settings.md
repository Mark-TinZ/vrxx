# 06. Настройки приложения и безопасное хранилище ключей

## Обзор

Конфигурация VRXX разделена на два независимых хранилища:
1. **`~/.config/vrxx/settings.json`** — открытый JSON-файл общих настроек приложения (тема, язык, порты, параметры DNS, правила маршрутизации, белые списки).
2. **`~/.config/vrxx/data.dat`** — защищенный зашифрованный бинарный контейнер со списком VPN-профилей и секретных ключей (Host-Bound Encryption AES-256-GCM).

Управление конфигурацией выполняется через структуру `AppSettings` и объект `SettingsManager` (`src/settings.rs`), а криптографические операции — через подсистему `crate::crypto::keystore` (`src/crypto/keystore.rs`).

---

## SettingsManager и жизненный цикл данных

`SettingsManager` отвечает за жизненный цикл обоих файлов:
1. **Инициализация**: При старте проверяется наличие директории `~/.config/vrxx/` (создается при необходимости).
2. **Автоматическая миграция**: Если файл `data.dat` отсутствует, но в старом `settings.json` обнаружен открытый массив `keys`, они автоматически шифруются и переносятся в `data.dat`, а из открытого `settings.json` удаляются.
3. **Загрузка (load)**:
   - Читает параметры интерфейса и сети из `settings.json` (с fallback на `settings.json.bak`).
   - Расшифровывает список профилей из `data.dat` через `keystore::decrypt_keys` (с fallback на `data.dat.bak`).
   - Объединяет их в структуру `AppSettings`.
4. **Сохранение (save)**:
   - Сохраняет настройки в `settings.json` (поле `keys` пропускается благодаря `#[serde(skip)]`).
   - Сохраняет профили в `data.dat` в зашифрованном виде.
   - Обе записи выполняются **атомарно** (через временные файлы `.tmp` с вызовом `sync_all()`, заменой целевого файла и обновлением `.bak` копий) и со строгими правами `0600` (`-rw-------`).

---

## Полная таблица настроек (AppSettings)

| Поле | Тип | По умолчанию | Описание |
| --- | --- | --- | --- |
| `settings_version` | u32 | `2` | Версия схемы настроек (v2: безопасные дефолты TUN + Kill Switch + Auto-Reconnect) |
| `theme` | String | `"default"` | Тема оформления UI: `"default"` (авто), `"force-light"`, `"force-dark"` |
| `language` | String | `"system"` | Язык интерфейса: `"system"` (по переменным окружения), `"ru"`, `"en"` |
| `core` | String | `"sing-box"` | Выбранное ядро проксирования (Sing-box) |
| `tun_mode` | bool | `true` | Режим прозрачного проксирования через сетевой интерфейс (TUN, gVisor stack) |
| `autostart` | bool | `true` | Добавление в автозагрузку системы (`~/.config/autostart/`) |
| `connect_on_startup` | bool | `false` | Автоматически подключать активный профиль при старте |
| `notifications` | bool | `true` | Системные уведомления (desktop notifications) |
| `notification_level` | String | `"all"` | Уровень уведомлений: `"all"` (все), `"important"`, `"none"` |
| `streamer_mode` | bool | `false` | Режим стримера (скрытие IP, SNI и UUID в интерфейсе) |
| `log_level` | String | `"info"` | Уровень логгирования: `"error"`, `"warning"`, `"info"`, `"debug"` |
| `set_system_proxy` | bool | `true` | Устанавливать системный прокси GNOME при подключении |
| `socks_port` | u16 | `10808` | Локальный порт для SOCKS5 прокси |
| `http_port` | u16 | `10809` | Локальный порт для HTTP прокси |
| `allow_lan` | bool | `false` | Открыть локальные порты для других устройств в сети (`0.0.0.0`) |
| `enable_sniffing` | bool | `true` | Включить сниффинг трафика (определение доменов из TLS SNI и HTTP) |
| `block_quic` | bool | `true` | Блокировать QUIC (UDP 443) для принудительного использования TCP |
| `domain_strategy` | String | `"PreferIPv4"` | Стратегия разрешения доменных имён (`PreferIPv4`, `PreferIPv6`, `AsIs`) |
| `bypass_lan` | bool | `true` | Направлять трафик к локальной сети напрямую (`geoip-private.srs`) |
| `enable_fake_dns` | bool | `true` | Включить Fake DNS (`198.18.0.0/15` для ускорения маршрутизации) |
| `enable_local_dns` | bool | `false` | Использовать локальный DNS-сервер |
| `enable_mux` | bool | `false` | Включить мультиплексирование TCP соединений (`h2mux`) для VLESS, VMess, Trojan, Shadowsocks |
| `mux_concurrency` | i32 | `8` | Количество потоков мультиплексирования (1–128) |
| `enable_fragment` | bool | `false` | Включить TLS-фрагментацию ClientHello для обхода блокировок DPI/SNI (TLS и Reality) |
| `ping_algorithm` | String | `"via_proxy_get"` | Алгоритм пинга: `"via_proxy_get"` (дефолтный универсальный), `"via_proxy_head"`, `"tcp_handshake"`, `"icmp_ping"` |
| `ping_target_url` | String | `"https://www.gstatic.com/generate_204"` | URL-адрес для HTTP проверки задержки через прокси |
| `auto_ping_on_startup`| bool | `true` | Автоматический замер задержки профилей при старте |
| `auto_ping_interval`  | u64  | `0` | Интервал периодического замера задержки в секундах (0 = выключен) |
| `keys` | Vec<VpnKeyData>| `[]` | Список VPN-ключей (в памяти; сохраняется в зашифрованном `data.dat`) |
| `whitelist` | Vec<String>| `[]` | Белый список доменов |
| `enable_routing` | bool | `true` | Активировать продвинутую маршрутизацию |
| `routing_mode` | String | `"bypass"` | Режим маршрутизации: `"full"` (полная защита), `"smart"` (страны через SRS + DoH), `"compat"` (совместимый), `"bypass"` / `"proxy"` |
| `direct_countries` | Vec<String> | `[]` | Список кодов стран (ISO-3166: `ru`, `cn`, `ir`, `by`, `kz`, `tr`, `ua`) для прямого маршрута |
| `direct_dns` | String | `"cloudflare"` | Пресет шифрованного DoH для прямых доменов (`"cloudflare"`, `"google"`, `"quad9"`, `"adguard"`, `"yandex"`, `"system"`) |
| `route_ru` | bool | `true` | Подключить правила для РФ (legacy флаг) |
| `route_ru_sites` | bool | `true` | Направлять сайты РФ напрямую (`geosite-ru`) |
| `route_ru_ips` | bool | `true` | Направлять IP РФ напрямую (`geoip-ru`) |
| `route_ir` | bool | `false` | Подключить правила для Ирана (legacy флаг) |
| `route_ir_sites` | bool | `false` | Направлять сайты Ирана напрямую (`geosite-ir`) |
| `route_ir_ips` | bool | `false` | Направлять IP Ирана напрямую (`geoip-ir`) |
| `route_cn` | bool | `false` | Подключить правила для Китая (legacy флаг) |
| `route_cn_sites` | bool | `false` | Направлять сайты Китая напрямую (`geosite-cn`) |
| `route_cn_ips` | bool | `false` | Направлять IP Китая напрямую (`geoip-cn`) |
| `route_antifilter`| bool | `false` | Подключить правила Antifilter |
| `block_ads` | bool | `false` | Блокировать рекламные домены (`geosite-ads`) |
| `auto_update_geodata` | bool | `true` | Автоматически обновлять базы гео-данных (GeoIP / GeoSite .srs) |
| `geodata_update_interval_days` | u32 | `7` | Интервал автообновления гео-баз в днях (1, 7, 14, 30) |
| `disable_ipv6` | bool | `true` | Блокировать весь IPv6 трафик (legacy, синхронизируется с `ipv6_mode`) |
| `ipv6_mode` | String | `"block"` | Режим обработки IPv6: `"block"` (блокировка) или `"tunnel"` (через туннель) |
| `block_stun` | String | `"auto"` | Блокировка STUN/TURN для защиты WebRTC: `"auto"` (если outbound без UDP), `"on"`, `"off"` |
| `kill_switch` | bool | `true` | Системный Kill Switch на `nftables` (`inet vrxx_killswitch`) |
| `kill_switch_persistent` | bool | `true` | Сохранять блокировку Kill Switch при перезапуске демона и перезагрузке |
| `auto_reconnect` | bool | `true` | Автоматическое переподключение с backoff при падении ядра или сбое health-check |
| `max_reconnect_attempts` | u32 | `10` | Максимум попыток переподключения до перехода в `Blocked` |
| `health_check_interval_secs` | u32 | `15` | Интервал сквозного health-check через туннель в секундах |
| `health_check_urls` | Vec<String> | 2 URL | Список URL для проверки связности туннеля |
| `routing_rules` | Vec<RoutingRule>| `[]` | Пользовательские правила маршрутизации |
| `groups` | Vec<VpnGroupData> | `[]` | Пользовательские группы для организации ключей |
| `subscriptions` | Vec<VpnSubscriptionData> | `[]` | Подписки на удаленные списки VPN-ключей |

---

## Архитектура защиты ключей (User-Isolated Keystore V2)

Для защиты чувствительных данных (URL-адреса, пароли, UUID, приватные ключи WireGuard) используется современная изолированная модель безопасности `VRXXDAT2` с автоматической миграцией:

1. **Изолированный ключ пользователя (`~/.config/vrxx/.user_key`)**:
   - Генерируется криптографически стойким генератором `OsRng` (32 байта энтропии).
   - Сохраняется со строгими POSIX-правами доступа `0600` (`-rw-------`), исключая доступ других локальных пользователей системы.
2. **Деривация рабочего ключа**:
   - `KEY = HKDF-SHA256(Salt, user_secret, info: "vrxx-keystore-v2")`
   - На выходе формируется 256-битный ключ для AES-256-GCM.
3. **Шифрование контейнера `data.dat` (`VRXXDAT2`)**:
   - Формат контейнера: `VRXXDAT2` (8 байт) + `Nonce` (12 байт из `OsRng`) + `Ciphertext` + `Auth Tag` (16 байт).
   - Алгоритм: **AES-256-GCM** (аутентифицированное шифрование с аппаратным ускорением и защитой целостности).
4. **Обратная совместимость и авто-миграция**:
   - При чтении контейнера распознается как актуальный заголовок `VRXXDAT2`, так и устаревший `VRXXDAT1` (на базе `machine-id`).
   - Legacy-контейнеры `VRXXDAT1` прозрачно дешифруются и автоматически перешифровываются в защищенный формат `VRXXDAT2`.

---

## Экспорт и импорт конфигурации (`ExportBundle`)

При экспорте конфигурации через меню программы пользователю открывается интерактивный диалог с независимыми чекбоксами:
- **Настройки приложения** (по умолчанию **включено**).
- **VPN-профили и ключи** (по умолчанию **выключено** с предупреждением о конфиденциальности).

Экспортируемый файл представляет собой JSON-контейнер `ExportBundle`:
```json
{
  "version": 1,
  "settings": { ... },
  "keys": [ ... ]
}
```

При импорте VRXX автоматически определяет структуру файла: настройки сохраняются в `settings.json`, а ключи немедленно шифруются под `machine-id` текущей системы и сохраняются в `data.dat`. Также полностью поддерживается импорт старых файлов `settings.json`.

---

## Канал перезапуска ядра (Core Restart Channel)

Некоторые изменения настроек (например, переключение тумблера `tun_mode` или смена порта) требуют полного перезапуска процесса Sing-box, чтобы они вступили в силу.

Для этого в `src/settings.rs` реализован глобальный канал `core_restart_channel()`, использующий паттерн `OnceLock` и `async_channel`. Если настройка, требующая перезапуска, меняется, UI-код отправляет сигнал в этот канал, и ядро автоматически рестартует (если оно было включено).

---

## Системный прокси GNOME

Функция `update_system_proxy(enable: bool, http_port: u16, socks_port: u16)` модифицирует D-Bus хранилище настроек (GSettings) рабочего стола GNOME.
- Если `enable = true`, в `org.gnome.system.proxy` устанавливается режим `manual`, и прописываются порты `127.0.0.1`.
- Если `enable = false`, устанавливается режим `none`.
