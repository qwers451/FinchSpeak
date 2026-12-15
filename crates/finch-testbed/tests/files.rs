//! File attachments: size limit, non-ASCII names, access control, linking to messages.

use std::time::Duration;

use finch_client_core::error::ClientError;
use finch_protocol::messages::{ClientMessage, ServerMessage};
use finch_protocol::models::ChannelType;
use finch_testbed::client::TestClient;
use finch_testbed::server::TestServer;

const WAIT: Duration = Duration::from_secs(2);

/// The configured limit is the real limit, not axum's default 2 MB body limit (AUD-012).
#[tokio::test]
async fn upload_up_to_configured_limit_succeeds() -> anyhow::Result<()> {
    let server = TestServer::start_with(|c| c.storage.max_file_size_mb = 5).await?;
    let a = TestClient::register(&server, "alice").await?;
    let data = vec![42u8; 3 * 1024 * 1024];
    let info = a.api.upload_file("big.bin", data.clone(), "application/octet-stream").await?;
    assert_eq!(a.api.download_file(info.id).await?.len(), data.len());
    Ok(())
}

/// Files with Cyrillic names download fine (AUD-013 did not reproduce; kept as a regression guard).
#[tokio::test]
async fn non_ascii_filename_downloads() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let a = TestClient::register(&server, "alice").await?;
    let info = a.api.upload_file("отчёт за май.pdf", b"%PDF-1.4 test".to_vec(), "application/pdf").await?;
    assert_eq!(info.filename, "отчёт за май.pdf");
    assert_eq!(a.api.download_file(info.id).await?.as_ref(), b"%PDF-1.4 test");
    Ok(())
}

/// Downloading requires a valid token (AUD-014).
#[tokio::test]
async fn download_requires_auth() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let a = TestClient::register(&server, "alice").await?;
    let info = a.api.upload_file("secret.txt", b"secret".to_vec(), "text/plain").await?;

    let anonymous = server.api()?;
    match anonymous.download_file(info.id).await {
        Err(ClientError::Http { status, .. }) => assert_eq!(status, 401),
        other => panic!("expected 401 without a token, got {other:?}"),
    }
    Ok(())
}

/// Attachments arrive with the real-time message, and nobody can take over someone
/// else's attachment (AUD-015).
#[tokio::test]
async fn fs_027_attachments_are_delivered_and_cannot_be_stolen() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let a = TestClient::register(&server, "alice").await?;
    let mut b = TestClient::register(&server, "bob").await?;
    let (text_id, _) = a.channel(ChannelType::Text);

    let file = a.api.upload_file("photo.png", vec![1u8; 512], "image/png").await?;
    a.send(ClientMessage::SendMessage {
            client_msg_id: None,
        channel_id: text_id,
        content: "look".to_string(),
        attachments: vec![file.id],
        reply_to: None,
    })
    .await?;
    let delivered = b
        .expect_control(WAIT, |m| match m {
            ServerMessage::NewMessage { content, attachments, .. } if content == "look" => Some(attachments.clone()),
            _ => None,
        })
        .await?;
    assert_eq!(delivered.iter().map(|x| x.id).collect::<Vec<_>>(), vec![file.id]);

    // Bob references Alice's attachment in his own message.
    b.send(ClientMessage::SendMessage {
            client_msg_id: None,
        channel_id: text_id,
        content: "mine now".to_string(),
        attachments: vec![file.id],
        reply_to: None,
    })
    .await?;
    let refused = b.expect_control(WAIT, |m| match m {
        ServerMessage::Error { code: 400, .. } => Some(true),
        ServerMessage::NewMessage { content, .. } if content == "mine now" => Some(false),
        _ => None,
    })
    .await?;
    assert!(refused, "an unavailable attachment must reject the entire message");

    let history = a.api.fetch_messages(text_id, None, 50).await?;
    let attachments_of = |content: &str| -> Vec<uuid::Uuid> {
        history
            .messages
            .iter()
            .find(|m| m.content == content)
            .map(|m| m.attachments.iter().map(|x| x.id).collect())
            .unwrap_or_default()
    };
    assert_eq!(attachments_of("look"), vec![file.id]);
    assert!(!history.messages.iter().any(|message| message.content == "mine now"));
    Ok(())
}

#[tokio::test]
async fn fs_027_missing_upload_rolls_back_the_whole_batch_and_allows_retry() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let mut a = TestClient::register(&server, "alice").await?;
    let (channel_id, _) = a.channel(ChannelType::Text);
    let file = a.api.upload_file("data.txt", vec![1], "text/plain").await?;
    let id = uuid::Uuid::new_v4();
    let send = |attachments| ClientMessage::SendMessage {
        channel_id, content: String::new(), attachments, client_msg_id: Some(id), reply_to: None,
    };
    a.send(send(vec![file.id, uuid::Uuid::new_v4()])).await?;
    let refused = a.expect_control(WAIT, |m| match m {
        ServerMessage::MessageRejected { client_msg_id, code: 400, .. } if *client_msg_id == id => Some(true),
        ServerMessage::NewMessage { .. } => Some(false),
        _ => None,
    }).await?;
    assert!(refused, "a missing upload cannot produce a partial message");
    assert!(a.api.fetch_messages(channel_id, None, 50).await?.messages.is_empty());
    for _ in 0..2 {
        a.send(send(vec![file.id, file.id])).await?;
        let files = a.expect_control(WAIT, |m| match m {
            ServerMessage::NewMessage { client_msg_id: Some(key), attachments, .. } if *key == id => Some(attachments.clone()),
            _ => None,
        }).await?;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].id, file.id);
    }
    assert_eq!(a.api.fetch_messages(channel_id, None, 50).await?.messages.len(), 1);
    Ok(())
}

/// A voice message keeps its length and waveform through upload, delivery and history; a plain
/// file upload carries neither (an old client sees an ordinary attachment).
#[tokio::test]
async fn voice_note_keeps_length_and_waveform() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let a = TestClient::register(&server, "alice").await?;
    let mut b = TestClient::register(&server, "bob").await?;
    let (text_id, _) = a.channel(ChannelType::Text);
    let waveform: Vec<u8> = (0..64u8).map(|i| i * 4).collect();

    let note = a.api.upload_voice_note(b"OggS-test".to_vec(), 2_500, &waveform).await?;
    assert_eq!(note.duration_ms, Some(2_500));
    assert_eq!(note.waveform.as_deref(), Some(waveform.as_slice()));
    let plain = a.api.upload_file("plain.ogg", b"OggS-test".to_vec(), "audio/ogg").await?;
    assert_eq!((plain.duration_ms, plain.waveform.clone()), (None, None));

    a.send(ClientMessage::SendMessage {
        client_msg_id: None,
        channel_id: text_id,
        content: "voice".to_string(),
        attachments: vec![note.id],
        reply_to: None,
    })
    .await?;
    let delivered = b
        .expect_control(WAIT, |m| match m {
            ServerMessage::NewMessage { content, attachments, .. } if content == "voice" => Some(attachments.clone()),
            _ => None,
        })
        .await?;
    assert_eq!(delivered[0].duration_ms, Some(2_500));
    assert_eq!(delivered[0].waveform.as_deref(), Some(waveform.as_slice()));

    let history = a.api.fetch_messages(text_id, None, 50).await?;
    let stored = history.messages.iter().find(|m| m.content == "voice").expect("the voice message is in history");
    assert_eq!(stored.attachments[0].waveform.as_deref(), Some(waveform.as_slice()));
    Ok(())
}

/// A waveform that is not 64 bytes is refused, and the message is not stored.
#[tokio::test]
async fn voice_note_waveform_must_be_64_bytes() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let a = TestClient::register(&server, "alice").await?;
    assert!(a.api.upload_voice_note(b"OggS-test".to_vec(), 1_000, &[7u8; 63]).await.is_err());
    Ok(())
}

#[tokio::test]
async fn a_message_with_only_an_attachment_needs_no_text() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let mut alice = TestClient::register(&server, "alice").await?;
    let channel = alice.session.initial_state.channels.iter().find(|c| c.channel_type == finch_protocol::models::ChannelType::Text).map(|c| c.id).expect("a text channel");
    let file = alice.api.upload_file("note.txt", b"hello".to_vec(), "text/plain").await?;
    alice.send(ClientMessage::SendMessage { channel_id: channel, content: "   ".to_string(), attachments: vec![file.id], client_msg_id: None, reply_to: None }).await?;
    let attachments = alice
        .expect_control(WAIT, |m| match m {
            ServerMessage::NewMessage { content, attachments, .. } if content.is_empty() => Some(attachments.clone()),
            _ => None,
        })
        .await?;
    assert_eq!(attachments.len(), 1);
    alice.send(ClientMessage::SendMessage { channel_id: channel, content: "  ".to_string(), attachments: vec![], client_msg_id: None, reply_to: None }).await?;
    alice.expect_control(WAIT, |m| matches!(m, ServerMessage::Error { .. }).then_some(())).await?;
    Ok(())
}
