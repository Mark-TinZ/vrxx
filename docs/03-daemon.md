# 03. Привилегированный демон и IPC (Архитектура с разделением привилегий)

## 1. Обзор и Назначение
- **Слой:** Backend (`src/daemon/`, `src/ipc.rs`)
- **Назначение:** Обеспечение работы ядра `sing-box` в режимах TUN и Proxy в фоне, а также управляемый доступ GUI и CLI без вызова паролей `sudo` пользовательским процессом.

Сетевые операции в Linux (настройка TUN-интерфейсов, модификация таблиц маршрутизации, изменение глобального DNS) требуют прав суперпользователя (`root`). Чтобы не запускать весь графический интерфейс GTK4 от имени root (что создает уязвимости), VRXX использует **двухпроцессную архитектуру с разделением привилегий**: графический клиент работает в контексте обычного пользователя, а привилегированный сервис `vrxx-daemon` управляет сетевыми ресурсами в фоне.

## 2. Архитектура фонового сервиса


### 2.1. Системный сервис (`vrxx-daemon`)
1. **Режим запуска:** Бинарный файл или подкоманда запуска `vrxx --daemon`.
2. **Systemd Unit:** Запускается как системная служба через юнит `/usr/lib/systemd/system/vrxx-daemon.service` при сборке пакета (`PKGBUILD`, `.deb`, `.rpm`).
3. **Привилегии:** Служба исполняется от имени пользователя `root`.

Пример системного юнита (`vrxx-daemon.service`):
```ini
[Unit]
Description=VRXX Privileged VPN & Proxy Daemon
After=network-online.target systemd-resolved.service
Wants=network-online.target

[Service]
Type=simple
ExecStart=/usr/bin/vrxx --daemon
Restart=always
RestartSec=3s
RuntimeDirectory=vrxx
RuntimeDirectoryMode=0755

[Install]
WantedBy=multi-user.target
```

### 2.2. IPC Взаимодействие (Unix Domain Socket)
- **Путь к сокету:** `/run/vrxx/daemon.sock`
- **Права доступа:** `0666` или принадлежность к группе `wheel`/`vrxx`, чтобы графический клиент мог подключаться без повышения привилегий.
- **Движок IPC:** Реализован с помощью `Tokio Async Unix Listener` (`tokio::net::UnixListener`).
- **Протокол:** REST-like API / JSON-RPC над Unix Domain Socket.

#### Основные эндпоинты IPC:
| Метод / Вызов | Путь / Имя | Назначение | Формат / Тело |
| --- | --- | --- | --- |
| `GET` | `/api/ping` | Проверка доступности демона | Возвращает `"pong"` |
| `GET` | `/api/status` / `GetStatus` | Запрос текущего состояния демона | Статус подключения, счетчики трафика (байты), выбранный профиль |
| `GET` | `/api/is_running` | Проверка работы процесса Sing-box | JSON boolean (`true`/`false`) |
| `POST` | `/api/proxy/start` | Запуск прокси/TUN режима | `{ core_type: string, config_json: string, tun_mode: bool }` |
| `POST` | `/api/proxy/stop` | Корректная остановка ядра | SIGTERM (при таймауте — SIGKILL) |
| `GET` | `/api/events` | Поток событий реального времени (SSE/IPC) | Трансляция логов Sing-box, изменений статуса и метрик |
| `GET` | `/api/history` | История логов | Массив последних событий (до 1024 записей) |

### 2.3. Беспарольный запуск ядра (Capabilities / Root Execution)
Для исключения всплывающих окон ввода пароля `sudo` используются два подхода:
1. **Запуск от демона `root` (Основной):**
   - Фоновый сервис `vrxx-daemon`, работая от `root`, запускает бинарник ядра `sing-box run -c stdin`.
   - Сформированный JSON-конфиг передается напрямую через `stdin` (pipe) дочернего процесса, не сохраняясь на диск.
2. **Альтернативный способ (Linux Capabilities):**
   - При сборке дистрибутивных пакетов (в `PKGBUILD` или скриптах post-install) задаются сетевые права бинарнику Sing-box:
     ```bash
     sudo setcap cap_net_admin,cap_net_bind_service=+ep /usr/bin/sing-box
     ```

### 2.4. Непрерывность работы (Background Persistence)
- **Сохранение сессии:** При закрытии графического приложения (`vrxx`) демон **НЕ останавливает** процесс `sing-box`. VPN-туннель или прокси продолжает функционировать.
- **Мгновенное восстановление состояния (State Restoration):** При повторном запуске GUI клиент отправляет IPC-запрос `GetStatus` к `/run/vrxx/daemon.sock` и мгновенно восстанавливает UI:
  - Текущий статус подключения (`Connected` / `Disconnected` / `Error`).
  - Счетчик переданных и полученных байтов.
  - Активный VPN-профиль и режим маршрутизации.

## 3. Управление ядром (ProxyManager)

Файл `src/daemon/core.rs` управляет дочерним процессом `sing-box`.

### Запуск и Остановка:
1. **Запуск:**
   - Если прокси уже запущен — текущий процесс принудительно останавливается.
   - Поиск бинарника `sing-box` (в `$PATH` или `~/.local/share/vrxx/bin/sing-box`).
   - `Command::spawn()` с перенаправленными `stdin`, `stdout` и `stderr`.
   - Конфигурация подается в `stdin`.
   - Фоновая задача мониторинга считывает `stdout`/`stderr` и пересылает события в `EventManager`.
2. **Остановка:**
   - Отправка сигнала `SIGTERM`.
   - 5-секундный таймер ожидания корректного завершения.
   - Если процесс завис — отправка `SIGKILL`.
   - Очистка сетевых интерфейсов и DNS-правил.

## 4. Сетевые компоненты и самовосстановление (`network.rs`)

### TUN-режим (`src/daemon/network.rs` & `sing-box`):
- Управление интерфейсом `vrxx-tun`, назначение IP-адресов (`172.19.0.1/30` IPv4, `fdfe:dcba:9876::1/126` IPv6), маршрутизация (`auto_route: true, strict_route: true`) и перехват DNS (`hijack-dns`) выполняются нативно ядром `sing-box`.
- **Демон (`network::self_heal` и `ProxyManager::stop_proxy`)** очищает возможные сиротские интерфейсы `vrxx-tun`, устаревшие правила `ip rule table 100` и `table 2022` (sing-box 1.13+) и сбрасывает `org.gnome.system.proxy` при старте и после остановки ядра.

### Kill Switch (`src/daemon/killswitch.rs`):
- Использует отдельную таблицу `inet vrxx_killswitch` с приоритетом `-100` (`policy drop`), пропуская только `lo`, `vrxx-tun`, трафик ядра с `fwmark 0x255` (`route.default_mark`), IP сервера и (опционально) DHCP/LAN.
- При неожиданном падении ядра блокировка **не снимается**. При штатном `stop_proxy` или `systemctl stop vrxx-daemon` блокировка снимается.
- Эндпоинты: `GET /api/killswitch` (состояние и счётчик дропнутых пакетов), `POST /api/killswitch/release`, `GET /api/protection` (самопроверка egress-локации через туннель без сохранения реального IP на диск).

### Supervisor и автопереподключение (`src/daemon/supervisor.rs`):
- При неожиданном завершении ядра или 2 подряд неудачных сквозных health-check (`check_tunnel_health` через `socks5h://127.0.0.1:<port>`) демон переходит в `DaemonStatus::Reconnecting` с экспоненциальным backoff (`1 → 2 → 4 → 8 → 16 → 30 с`, ±20% jitter), сохраняя Kill Switch активным на время переподключения.
- После исчерпания попыток при активном Kill Switch демон переходит в `DaemonStatus::Blocked` (ручной повтор — `POST /api/proxy/retry`, снятие блокировки — `POST /api/killswitch/release`).
- Демон отслеживает пробуждение системы по D-Bus (`org.freedesktop.login1.Manager.PrepareForSleep`) и запускает немедленную проверку туннеля.

### Что делать, если пропала сеть (аварийное снятие блокировки):
1. Выполнить в терминале: `sudo vrxx --release-killswitch` (работает даже при остановленном демоне).
2. Либо остановить службу: `sudo systemctl stop vrxx-daemon` (при штатной остановке демон сам удаляет таблицу `inet vrxx_killswitch`).
3. Для постоянной блокировки включения Kill Switch при старте системы создайте файл `/etc/vrxx/no-killswitch`.

## 5. Стандарты реализации и CONTRIBUTING

1. **Обработка ошибок:**
   - Полный отказ от `.unwrap()` и `.expect()` в производственном коде.
   - Все ошибки IPC-сокета и системных сервисов оборачиваются с использованием `anyhow::Result` или `thiserror`.
2. **Логирование:**
   - Вывод событий осуществляется исключительно через макросы `tracing::info!`, `tracing::warn!`, `tracing::error!`.
   - Все логи процесса `sing-box` и самого демона транслируются подписчикам IPC/SSE в реальном времени.
3. **Неблокирующий главный поток:**
   - Опрос сокета клиентом выполняется полностью асинхронно с помощью `tokio::task`.
   - Запрещено выполнять синхронный ввода-вывод или блокировать главный поток UI (GTK main loop).

