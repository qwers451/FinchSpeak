//! Housekeeping: files that were uploaded but never attached to a message are removed after a day.

use std::time::Duration;

use sqlx::SqlitePool;
use tokio::task::JoinHandle;

/// An upload that is still not part of any message after this long is thrown away.
pub const ORPHAN_AGE_SECS: i64 = 24 * 3600;
const EVERY: Duration = Duration::from_secs(3600);

/// Keep this auxiliary queue outside the SQLx migration ledger so a 1.8.2 server
/// can reopen the database. SQLite fires the trigger for cascades too, and rolls
/// back the queued paths together with the parent DELETE.
pub(crate) async fn init_attachment_queue(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS pending_attachment_deletes (path TEXT PRIMARY KEY NOT NULL);
         CREATE TRIGGER IF NOT EXISTS queue_attachment_delete AFTER DELETE ON attachments
         BEGIN
           INSERT OR IGNORE INTO pending_attachment_deletes(path) VALUES (OLD.storage_path);
           INSERT OR IGNORE INTO pending_attachment_deletes(path) VALUES (OLD.thumb_path);
         END;",
    ).execute(pool).await?;
    Ok(())
}

/// Only committed rows are visible here. A missing file also counts as success,
/// including a crash between removing the file and acknowledging the queue item.
pub(crate) async fn drain_attachment_queue(pool: &SqlitePool) {
    if let Err(error) = remove_pending_files(pool).await {
        tracing::warn!("Attachment cleanup will retry: {error}");
    }
}

async fn remove_pending_files(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let paths: Vec<String> = sqlx::query_scalar("SELECT path FROM pending_attachment_deletes")
        .fetch_all(pool).await?;
    for path in paths {
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!("Attachment removal will retry: {error}");
                continue;
            }
        }
        sqlx::query("DELETE FROM pending_attachment_deletes WHERE path = ?")
            .bind(path).execute(pool).await?;
    }
    Ok(())
}

/// Remove unattached uploads older than `ORPHAN_AGE_SECS` (rows and files). Returns how many.
pub async fn remove_orphans(pool: &SqlitePool, now: i64) -> Result<usize, sqlx::Error> {
    // Claim expired uploads in one SQLite statement. Only rows actually deleted authorize
    // disk removal; a concurrent message linking an upload must keep its file intact.
    let deleted = sqlx::query(
        "DELETE FROM attachments WHERE message_id IS NULL AND created_at < ?",
    )
    .bind(now - ORPHAN_AGE_SECS)
    .execute(pool)
    .await?;
    drain_attachment_queue(pool).await;
    Ok(deleted.rows_affected() as usize)
}

/// Run `remove_orphans` now and then every hour, until the task is aborted.
pub fn spawn(pool: SqlitePool) -> JoinHandle<()> {
    spawn_with_music(pool, None)
}

pub fn spawn_with_music(pool: SqlitePool, music: Option<std::sync::Arc<crate::music::MusicService>>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_attachment_sweep = None;
        loop {
            let now = crate::api::invites::now_secs();
            if last_attachment_sweep.is_none_or(|last| now - last >= EVERY.as_secs() as i64) {
              match remove_orphans(&pool, now).await {
                Ok(0) => {}
                Ok(count) => tracing::info!("Removed {count} unattached uploads"),
                Err(error) => tracing::warn!("Cleaning up uploads failed: {error}"),
              }
              last_attachment_sweep = Some(now);
            }
            if let Some(music) = &music
                && let Err(error) = music.sweep(now).await
            {
                tracing::warn!("Cleaning up music failed: {error}");
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fs_028_cleanup_retries_after_a_temporary_disk_error() -> anyhow::Result<()> {
        let pool = crate::db::init_db("sqlite::memory:").await?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("locked.thumb");
        std::fs::create_dir(&path)?;
        sqlx::query("INSERT INTO pending_attachment_deletes(path) VALUES (?)")
            .bind(path.to_string_lossy()).execute(&pool).await?;
        remove_orphans(&pool, 0).await?;
        std::fs::remove_dir(&path)?;
        std::fs::write(&path, b"preview")?;
        remove_orphans(&pool, 0).await?;
        assert!(!path.exists());
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_attachment_deletes").fetch_one(&pool).await?;
        assert_eq!(count, 0);
        Ok(())
    }

    #[tokio::test]
    async fn a_file_that_was_not_deleted_from_the_database_stays_on_disk() -> anyhow::Result<()> {
        let pool = crate::db::init_db("sqlite::memory:").await?;
        sqlx::query("INSERT INTO users (id, username, display_name, password_hash, created_at) VALUES ('u1', 'u', 'U', 'x', 0)").execute(&pool).await?;
        let channel: String = sqlx::query_scalar("SELECT id FROM channels LIMIT 1").fetch_one(&pool).await?;
        sqlx::query("INSERT INTO messages (id, channel_id, author_id, content, created_at) VALUES ('m1', ?, 'u1', 'hi', 0)").bind(&channel).execute(&pool).await?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("claimed-upload");
        std::fs::write(&path, b"keep me")?;
        add(&pool, "a1", &path, None, 0).await;
        // Deterministically model an upload being claimed before the DELETE completes.
        // A skipped DELETE must never authorize removing the corresponding disk file.
        sqlx::query("CREATE TRIGGER claim_upload BEFORE DELETE ON attachments BEGIN UPDATE attachments SET message_id = 'm1' WHERE id = OLD.id; SELECT RAISE(IGNORE); END").execute(&pool).await?;
        assert_eq!(remove_orphans(&pool, ORPHAN_AGE_SECS + 1).await?, 0);
        assert_eq!(std::fs::read(&path)?, b"keep me");
        let message: String = sqlx::query_scalar("SELECT message_id FROM attachments WHERE id = 'a1'").fetch_one(&pool).await?;
        assert_eq!(message, "m1");
        Ok(())
    }

    async fn add(pool: &SqlitePool, id: &str, path: &std::path::Path, message: Option<&str>, created_at: i64) {
        sqlx::query("INSERT INTO attachments (id, uploader_id, message_id, filename, size_bytes, content_type, storage_path, created_at) VALUES (?, ?, ?, 'f', 1, 'text/plain', ?, ?)")
            .bind(id)
            .bind("u1")
            .bind(message)
            .bind(path.to_string_lossy().to_string())
            .bind(created_at)
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn old_unattached_files_go_and_everything_else_stays() -> anyhow::Result<()> {
        let pool = crate::db::init_db("sqlite::memory:").await?;
        sqlx::query("INSERT INTO users (id, username, display_name, password_hash, created_at) VALUES ('u1', 'u', 'U', 'x', 0)").execute(&pool).await?;
        let channel: String = sqlx::query_scalar("SELECT id FROM channels LIMIT 1").fetch_one(&pool).await?;
        sqlx::query("INSERT INTO messages (id, channel_id, author_id, content, created_at) VALUES ('m1', ?, 'u1', 'hi', 0)").bind(&channel).execute(&pool).await?;

        let dir = tempfile::tempdir()?;
        let now = 1_000_000;
        let paths: Vec<_> = ["old-orphan", "fresh-orphan", "attached"].iter().map(|n| dir.path().join(n)).collect();
        for path in &paths {
            std::fs::write(path, b"x")?;
        }
        add(&pool, "a1", &paths[0], None, now - ORPHAN_AGE_SECS - 1).await;
        add(&pool, "a2", &paths[1], None, now - 60).await;
        add(&pool, "a3", &paths[2], Some("m1"), now - ORPHAN_AGE_SECS * 10).await;

        assert_eq!(remove_orphans(&pool, now).await?, 1);
        assert!(!paths[0].exists());
        assert!(paths[1].exists() && paths[2].exists());
        let left: Vec<String> = sqlx::query_scalar("SELECT id FROM attachments ORDER BY id").fetch_all(&pool).await?;
        assert_eq!(left, vec!["a2", "a3"]);
        assert_eq!(remove_orphans(&pool, now).await?, 0, "nothing more to do");
        Ok(())
    }
}
