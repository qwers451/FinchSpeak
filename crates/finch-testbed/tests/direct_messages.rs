use finch_testbed::{client::TestClient, server::TestServer};
use uuid::Uuid;

#[tokio::test]
async fn direct_messages_are_private_ordered_and_retry_safe() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = TestClient::register(&server, "boss").await?;
    let alice = TestClient::register(&server, "alice").await?;
    let bob = TestClient::register(&server, "bob").await?;
    let a = alice.user.id.parse()?;
    let b = bob.user.id.parse()?;
    assert!(
        bob.api
            .server_state()
            .await?
            .features
            .iter()
            .any(|f| f == "direct_messages")
    );
    let nonce = Uuid::new_v4();
    let first = alice.api.direct_send(b, "  hello  ", nonce).await?;
    assert_eq!(first.body, "hello");
    assert_eq!(alice.api.direct_send(b, "hello", nonce).await?.id, first.id);
    assert!(alice.api.direct_send(b, "different", nonce).await.is_err());
    assert!(
        alice
            .api
            .direct_send(a, "self", Uuid::new_v4())
            .await
            .is_err()
    );
    assert!(
        alice
            .api
            .direct_send(b, "  ", Uuid::new_v4())
            .await
            .is_err()
    );
    assert!(
        alice
            .api
            .direct_send(Uuid::new_v4(), "missing", Uuid::new_v4())
            .await
            .is_err()
    );
    assert!(
        alice
            .api
            .direct_send(b, &"x".repeat(32_001), Uuid::new_v4())
            .await
            .is_err()
    );
    assert!(admin.api.direct_inbox().await?.is_empty());
    assert!(admin.api.direct_history(a, None).await?.is_empty());
    assert!(admin.api.direct_history(b, None).await?.is_empty());
    admin.api.direct_read(a, first.id).await?;
    assert_eq!(bob.api.direct_inbox().await?[0].unread, 1);
    assert_eq!(alice.api.direct_inbox().await?[0].unread, 0);
    let second = alice.api.direct_send(b, "second", Uuid::new_v4()).await?;
    bob.api.direct_read(a, first.id).await?;
    assert_eq!(bob.api.direct_inbox().await?[0].unread, 1);
    bob.api.direct_read(a, second.id).await?;
    bob.api.direct_read(a, first.id).await?;
    assert_eq!(bob.api.direct_inbox().await?[0].unread, 0);
    bob.api.direct_send(a, "reply", Uuid::new_v4()).await?;
    let history = alice.api.direct_history(b, None).await?;
    assert_eq!(
        history.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(),
        ["hello", "second", "reply"]
    );
    assert_eq!(bob.api.direct_history(a, Some(second.id)).await?.len(), 1);
    assert_eq!(alice.api.direct_inbox().await?[0].unread, 1);
    Ok(())
}
