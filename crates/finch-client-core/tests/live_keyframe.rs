//! Key frames of a running share must not outlive their usefulness on a slow uplink.
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use finch_client_core::session::{LiveKeyframe, send_live_keyframe};
use finch_protocol::media::{MEDIA_HEADER_SIZE, MediaHeader};

/// Client and server ends; the receiver grants `window` bytes per stream.
async fn pair(window: u32) -> (quinn::Endpoint, quinn::Endpoint, quinn::Connection, quinn::Connection) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let der = cert.cert.der().clone();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der());
    let mut config = quinn::ServerConfig::with_single_cert(vec![der.clone()], key.into()).unwrap();
    let mut transport = quinn::TransportConfig::default();
    transport.stream_receive_window(window.into());
    config.transport_config(Arc::new(transport));
    let server = quinn::Endpoint::server(config, "127.0.0.1:0".parse().unwrap()).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(der).unwrap();
    let mut client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    client.set_default_client_config(quinn::ClientConfig::with_root_certificates(Arc::new(roots)).unwrap());
    let connecting = client.connect(server.local_addr().unwrap(), "localhost").unwrap();
    let (out, inbound) = tokio::join!(connecting, async { server.accept().await.unwrap().await });
    (client, server, out.unwrap(), inbound.unwrap())
}

fn header() -> MediaHeader {
    MediaHeader::new_video_key(1, 2, 0, 0, 0, false)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delivered_key_frame_is_done() {
    let (_c, _s, out, inbound) = pair(1 << 20).await;
    let cuts = tokio::sync::watch::Sender::new(0);
    let reading = tokio::spawn(async move {
        inbound.accept_uni().await.unwrap().read_to_end(1 << 20).await.unwrap().len()
    });
    let sent = send_live_keyframe(&out, &header(), Bytes::from(vec![7; 50_000]), cuts.subscribe()).await;
    assert_eq!(sent, LiveKeyframe::Done);
    assert_eq!(reading.await.unwrap(), 50_000 + MEDIA_HEADER_SIZE);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_quality_cut_withdraws_an_undelivered_key_frame() {
    let (_c, _s, out, inbound) = pair(1024).await;
    let cuts = tokio::sync::watch::Sender::new(0);
    let obsolete = cuts.subscribe();
    let connection = out.clone(); // `out` stays open so the reset can be delivered
    let sending = tokio::spawn(async move {
        send_live_keyframe(&connection, &header(), Bytes::from(vec![7; 50_000]), obsolete).await
    });
    let mut stream = inbound.accept_uni().await.unwrap();
    cuts.send_modify(|n| *n += 1);
    assert_eq!(sending.await.unwrap(), LiveKeyframe::Superseded);
    assert!(matches!(stream.read_to_end(1 << 20).await,
        Err(quinn::ReadToEndError::Read(quinn::ReadError::Reset(_)))));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_key_frame_expires_and_a_refused_one_is_not_retried() {
    let (_c, _s, out, inbound) = pair(1024).await;
    let cuts = tokio::sync::watch::Sender::new(0);
    let body = Bytes::from(vec![7; 50_000]);
    let refusing = tokio::spawn(async move {
        inbound.accept_uni().await.unwrap().stop(0u32.into()).unwrap();
        let stalled = inbound.accept_uni().await.unwrap();
        (inbound, stalled)
    });
    assert_eq!(send_live_keyframe(&out, &header(), body.clone(), cuts.subscribe()).await, LiveKeyframe::Refused);
    let key = header();
    let sent = tokio::time::timeout(Duration::from_secs(3), send_live_keyframe(&out, &key, body, cuts.subscribe()));
    assert_eq!(sent.await.unwrap(), LiveKeyframe::Lost);
    drop(refusing.await.unwrap());
}
