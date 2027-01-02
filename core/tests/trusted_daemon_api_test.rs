//! Integration coverage for the headless-safe pairing approval and pinned
//! trusted-device send APIs.

use connected_core::{ConnectedClient, ConnectedEvent, DeviceType};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const IP: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn free_port() -> u16 {
    UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .expect("bind ephemeral UDP port")
        .local_addr()
        .expect("local addr")
        .port()
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "connected-daemon-api-{label}-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

async fn make_client(label: &str, root: &Path) -> Arc<ConnectedClient> {
    ConnectedClient::new_with_ip(
        label.to_string(),
        DeviceType::Linux,
        free_port(),
        IP,
        Some(root.join("storage")),
    )
    .await
    .expect("client init")
}

async fn wait_for_pairing_request(
    rx: &mut tokio::sync::broadcast::Receiver<ConnectedEvent>,
) -> (String, String, String) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(ConnectedEvent::PairingRequest {
                fingerprint,
                device_name,
                device_id,
            }) = rx.recv().await
            {
                return (fingerprint, device_name, device_id);
            }
        }
    })
    .await
    .expect("pairing request timed out")
}

async fn pair(
    a: &Arc<ConnectedClient>,
    b: &ConnectedClient,
    b_rx: &mut tokio::sync::broadcast::Receiver<ConnectedEvent>,
) {
    let target = b.local_device();
    let target_ip = target.ip_addr().expect("target ip");
    let a_clone = a.clone();
    let target_port = target.port;
    let handshake =
        tokio::spawn(async move { a_clone.send_handshake(target_ip, target_port).await });

    let (fingerprint, name, device_id) = wait_for_pairing_request(b_rx).await;
    assert_eq!(fingerprint, a.get_fingerprint());
    assert_eq!(device_id, a.local_device().id);

    b.approve_pairing_fingerprint(&fingerprint, Some(device_id), name)
        .await
        .expect("approve pairing");
    handshake
        .await
        .expect("handshake task")
        .expect("handshake should succeed");

    assert!(a.is_fingerprint_trusted(&b.get_fingerprint()));
    assert!(b.is_fingerprint_trusted(&a.get_fingerprint()));
}

async fn wait_for_transfer_completed(
    rx: &mut tokio::sync::broadcast::Receiver<ConnectedEvent>,
    filename: &str,
) {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Ok(ConnectedEvent::TransferCompleted {
                filename: completed,
                ..
            }) = rx.recv().await
                && completed == filename
            {
                return;
            }
        }
    })
    .await
    .expect("transfer completion timed out");
}

#[tokio::test]
async fn approve_by_fingerprint_pairs_and_pinned_send_reaches_trusted_device() {
    let root = temp_dir("pair-send");
    let a = make_client("Daemon A", &root.join("a")).await;
    let b = make_client("Daemon B", &root.join("b")).await;
    let mut b_rx = b.subscribe();

    // Unknown fingerprints fail closed before touching trust state.
    let error = b
        .approve_pairing_fingerprint(&"00".repeat(32), None, "Nobody".to_string())
        .await
        .expect_err("unknown pairing request must fail");
    assert!(matches!(
        error,
        connected_core::ConnectedError::PairingFailed(_)
    ));
    assert!(b.get_trusted_peers().is_empty());

    pair(&a, &b, &mut b_rx).await;

    let b_local = b.local_device();
    let b_peer = a
        .get_trusted_peers()
        .into_iter()
        .find(|peer| peer.device_id.as_deref() == Some(b_local.id.as_str()))
        .expect("A should have trusted B");
    assert_eq!(b_peer.fingerprint, b.get_fingerprint());

    let source = root.join("payload with spaces;$(x).txt");
    let payload = b"pinned trusted daemon transfer payload\n";
    tokio::fs::write(&source, payload).await.unwrap();

    // Untrusted device IDs cannot use the pinned-send path.
    let error = a
        .send_file_to_trusted_device("not-a-trusted-device", IP, b_local.port, source.clone())
        .await
        .expect_err("untrusted device id must be rejected");
    assert!(matches!(
        error,
        connected_core::ConnectedError::PeerNotTrusted
    ));

    let transfer_id = a
        .send_file_to_trusted_device(&b_local.id, IP, b_local.port, source)
        .await
        .expect("pinned send should start");
    assert!(!transfer_id.is_empty());

    wait_for_transfer_completed(&mut b_rx, "payload with spaces;$(x).txt").await;
    let received = root
        .join("b")
        .join("storage")
        .join("downloads")
        .join("payload with spaces;$(x).txt");
    assert_eq!(tokio::fs::read(&received).await.unwrap(), payload);

    a.shutdown().await;
    b.shutdown().await;
    let _ = tokio::fs::remove_dir_all(&root).await;
}

#[tokio::test]
async fn pinned_send_fails_closed_when_endpoint_presents_another_identity() {
    let root = temp_dir("pinned-impostor");
    let a = make_client("Daemon A", &root.join("a")).await;
    let b = make_client("Daemon B", &root.join("b")).await;
    let mut b_rx = b.subscribe();
    pair(&a, &b, &mut b_rx).await;

    let b_local = b.local_device();
    let port = b_local.port;
    let b_id = b_local.id.clone();
    b.shutdown().await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    // A fresh, untrusted device takes over B's old endpoint.
    let impostor = ConnectedClient::new_with_ip(
        "Impostor".to_string(),
        DeviceType::Linux,
        port,
        IP,
        Some(root.join("impostor").join("storage")),
    )
    .await
    .expect("impostor client init");

    let source = root.join("secret.txt");
    tokio::fs::write(&source, b"must not reach an impostor")
        .await
        .unwrap();
    let result = a.send_file_to_trusted_device(&b_id, IP, port, source).await;
    assert!(
        result.is_err(),
        "pinned send must reject a different TLS identity"
    );

    let impostor_downloads = root.join("impostor").join("storage").join("downloads");
    if impostor_downloads.exists() {
        let mut entries = tokio::fs::read_dir(&impostor_downloads).await.unwrap();
        assert!(
            entries.next_entry().await.unwrap().is_none(),
            "impostor must not receive any file"
        );
    }

    a.shutdown().await;
    impostor.shutdown().await;
    let _ = tokio::fs::remove_dir_all(&root).await;
}
