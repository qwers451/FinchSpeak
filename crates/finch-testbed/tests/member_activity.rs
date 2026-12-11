use finch_client_core::error::ClientError;
use finch_testbed::{client::TestClient, server::TestServer};

#[tokio::test]
async fn ordinary_members_can_read_activity_for_other_users() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let alice = TestClient::register(&server, "alice").await?;
    let bob = TestClient::register(&server, "bob").await?;

    let members = bob.api.member_activity("7").await?;
    assert!(members.iter().any(|entry| entry.user_id == alice.session.user_id.to_string()));
    assert!(matches!(
        server.api()?.member_activity("7").await,
        Err(ClientError::Http { status: 401, .. })
    ));
    assert!(matches!(
        bob.api.member_activity("invalid").await,
        Err(ClientError::Http { status: 400, .. })
    ));
    Ok(())
}
