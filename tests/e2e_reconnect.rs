/* tests/e2e_reconnect.rs
 *
 * Интеграционные тесты супервизора устойчивости соединения (M3):
 * - Ошибка retry_proxy без предыдущей конфигурации
 * - Переход в DaemonStatus::Blocked с сохранением Kill Switch при исчерпании попыток
 */

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use tokio::time::Duration;
use vrxx::daemon::core::ProxyManager;
use vrxx::daemon::events::{DaemonEvent, EventManager};
use vrxx::daemon::killswitch::{KillSwitch, KillSwitchPolicy};
use vrxx::domain::key_parser::ParsedKey;
use vrxx::protocol::{CoreType, DaemonConfigOptions, DaemonStatus, StartProxyRequest};

#[tokio::test]
async fn test_retry_proxy_without_previous_request_fails() {
    let (event_manager, _) = EventManager::new(16);
    let proxy_manager = ProxyManager::new(Arc::new(event_manager));
    let res = proxy_manager.retry_proxy().await;
    assert!(res.is_err());
}

#[tokio::test]
async fn test_auto_reconnect_transitions_to_blocked_when_killswitch_engaged() {
    let temp_dir = tempfile::tempdir().unwrap();
    let fake_nft = temp_dir.path().join("fake-nft");
    std::fs::write(
        &fake_nft,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"nftables v1.0.9\"; exit 0; fi\nif [ \"$1\" = \"-f\" ]; then cat >/dev/null; fi\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_nft, std::fs::Permissions::from_mode(0o755)).unwrap();

    let ks = Arc::new(KillSwitch::with_config(
        fake_nft,
        temp_dir.path().join("state"),
        temp_dir.path().join("no-killswitch"),
    ));

    // Включаем Kill Switch заранее, имитируя активную защиту
    ks.engage(KillSwitchPolicy {
        server_ips: vec!["203.0.113.1".parse().unwrap()],
        server_port: 443,
        persistent: false,
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(ks.state().await.engaged);

    let (event_manager, mut rx) = EventManager::new(32);
    let proxy_manager = ProxyManager::new_with_killswitch(Arc::new(event_manager), ks.clone());

    // Невалидный порт/конфиг вызовет падение старта при попытке автопереподключения
    let invalid_profile = ParsedKey {
        protocol: "vless".to_string(),
        host: String::new(),
        port: 0,
        ..Default::default()
    };

    let req = StartProxyRequest {
        core_type: CoreType::SingBox,
        profile: invalid_profile,
        options: DaemonConfigOptions {
            tun_mode: true,
            kill_switch: true,
            auto_reconnect: true,
            max_reconnect_attempts: 1,
            ..Default::default()
        },
    };

    // Первый старт проваливается на валидации Tier 1, но сохраним last_request через start_proxy:
    let _ = proxy_manager.start_proxy(req).await;

    // Запускаем цикл переподключения (1 попытка = 1 с задержки -> провал -> Blocked)
    proxy_manager.trigger_reconnect("test_exhaustion").await;

    let mut reached_reconnecting = false;
    let mut reached_blocked = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(DaemonEvent::StatusChanged(st))) =
            tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
        {
            if matches!(st, DaemonStatus::Reconnecting { .. }) {
                reached_reconnecting = true;
            }
            if st == DaemonStatus::Blocked {
                reached_blocked = true;
                break;
            }
        }
    }

    assert!(reached_reconnecting, "Expected Reconnecting status event");
    assert!(reached_blocked, "Expected Blocked status event");
    assert_eq!(proxy_manager.get_status().await, DaemonStatus::Blocked);
    assert!(
        ks.state().await.engaged,
        "Kill switch must remain engaged in Blocked state"
    );

    // Штатная остановка должна снять блокировку и вернуть Disconnected
    proxy_manager.stop_proxy().await.unwrap();
    assert_eq!(proxy_manager.get_status().await, DaemonStatus::Disconnected);
    assert!(!ks.state().await.engaged);
}
