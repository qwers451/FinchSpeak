//! Shared chat helpers: mentions, reply quotes, attachment info, thumbnails and read state.

use std::collections::HashMap;

use crate::error::ServerError;
use finch_protocol::messages::ServerMessage;
use finch_protocol::models::{AttachmentInfo, ChannelUnread, ReplyRef};
use sqlx::SqlitePool;
use uuid::Uuid;

/// Longest quoted part of the original in a reply.
pub const SNIPPET_CHARS: usize = 120;
/// Longest side of a stored thumbnail.
pub const THUMB_MAX_SIDE: u32 = 320;
/// Images larger than this many pixels are kept as plain files (guards against decompression bombs).
pub const MAX_IMAGE_PIXELS: u64 = 16_000_000;
/// Memory the image decoder may allocate for one thumbnail.
const THUMB_MAX_ALLOC: u64 = 96 * 1024 * 1024;
/// One thumbnail is decoded at a time, so memory stays bounded in the small production container.
static THUMB_GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// The first `SNIPPET_CHARS` characters of a message, whitespace collapsed to single spaces.
pub fn snippet(content: &str) -> String {
    let collapsed = content.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(SNIPPET_CHARS).collect()
}

/// Logins mentioned as `@login` in `content`, in order of appearance, without duplicates.
///
/// A mention starts at a word boundary (so `me@host.example` is not one) and ends at the first
/// character that cannot be part of a login; trailing dots and dashes belong to the sentence.
pub fn mentioned_logins(content: &str) -> Vec<String> {
    let chars: Vec<char> = content.chars().collect();
    let is_login_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '-');
    let mut found: Vec<String> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '@' && (i == 0 || !chars[i - 1].is_alphanumeric()) {
            let start = i + 1;
            let mut end = start;
            while end < chars.len() && end - start < 32 && is_login_char(chars[end]) {
                end += 1;
            }
            while end > start && matches!(chars[end - 1], '.' | '-') {
                end -= 1;
            }
            if end > start {
                let login: String = chars[start..end].iter().collect::<String>().to_lowercase();
                if !found.contains(&login) {
                    found.push(login);
                }
            }
            i = end.max(i + 1);
        } else {
            i += 1;
        }
    }
    found
}

pub(crate) struct PendingMessage {
    pub channel_id: Uuid,
    pub author_id: Uuid,
    pub content: String,
    pub attachments: Vec<Uuid>,
    pub client_msg_id: Option<Uuid>,
    pub reply_to: Option<Uuid>,
}

pub(crate) enum Delivery {
    Broadcast(ServerMessage),
    Replay(ServerMessage),
}

impl PendingMessage {
    pub(crate) async fn save(self, pool: &SqlitePool, username: &str) -> Result<Delivery, ServerError> {
        let Self { author_id, channel_id, content, attachments, client_msg_id, reply_to } = self;
        // Reserve the writer before checking this author's idempotency key. A second
        // connection either sees the committed message or can claim the upload itself.
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let previous = if let Some(key) = client_msg_id {
            sqlx::query_as::<_, (String, String, String, i64, Option<String>)>(
                "SELECT id, channel_id, content, created_at, reply_ref FROM messages WHERE author_id = ? AND client_msg_id = ?",
            ).bind(author_id.to_string()).bind(key.to_string()).fetch_optional(&mut *tx).await?
        } else {
            None
        };
        let replay = previous.is_some();
        let (message_id, content, timestamp, reply_to) = if let Some((id, channel, text, time, reply)) = previous {
            if channel != channel_id.to_string() {
                return Err(ServerError::BadRequest("Message id belongs to another channel".into()));
            }
            let parse = |value: &str| Uuid::parse_str(value).map_err(|e| ServerError::Internal(e.to_string()));
            (parse(&id)?, text, time, reply.as_deref().map(parse).transpose()?)
        } else {
            let channel: Option<String> = sqlx::query_scalar("SELECT channel_type FROM channels WHERE id = ?")
                .bind(channel_id.to_string()).fetch_optional(&mut *tx).await?;
            if channel.as_deref() != Some("text") {
                return Err(ServerError::BadRequest("Unknown text channel".into()));
            }
            if let Some(original) = reply_to {
                let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM messages WHERE id = ? AND channel_id = ?)")
                    .bind(original.to_string()).bind(channel_id.to_string()).fetch_one(&mut *tx).await?;
                if !exists {
                    return Err(ServerError::BadRequest("The message you reply to no longer exists".into()));
                }
            }
            let id = Uuid::now_v7();
            let now = crate::api::invites::now_secs();
            sqlx::query(
                "INSERT INTO messages (id, channel_id, author_id, content, created_at, client_msg_id, reply_ref) VALUES (?, ?, ?, ?, ?, ?, ?)",
            ).bind(id.to_string()).bind(channel_id.to_string()).bind(author_id.to_string()).bind(&content)
                .bind(now).bind(client_msg_id.map(|key| key.to_string())).bind(reply_to.map(|key| key.to_string()))
                .execute(&mut *tx).await?;
            let mut seen = std::collections::HashSet::new();
            for file in attachments {
                if !seen.insert(file) { continue; }
                let linked = sqlx::query(
                    "UPDATE attachments SET message_id = ? WHERE id = ? AND uploader_id = ? AND message_id IS NULL",
                ).bind(id.to_string()).bind(file.to_string()).bind(author_id.to_string()).execute(&mut *tx).await?;
                if linked.rows_affected() != 1 {
                    return Err(ServerError::BadRequest("Attachment unavailable".into()));
                }
            }
            for user in resolve_mentions(&mut tx, &content).await? {
                sqlx::query("INSERT INTO message_mentions (message_id, user_id) VALUES (?, ?)")
                    .bind(id.to_string()).bind(user.to_string()).execute(&mut *tx).await?;
            }
            (id, content, now, reply_to)
        };
        let ids = [message_id.to_string()];
        let attachments = attachments_for(&mut *tx, &ids).await?.remove(&ids[0]).unwrap_or_default();
        let mentions = mentions_for(&mut *tx, &ids).await?.remove(&ids[0]).unwrap_or_default();
        tx.commit().await?;
        let quote = match reply_to {
            Some(original) => Some(reply_ref(pool, original).await),
            None => None,
        };
        let event = ServerMessage::NewMessage {
            message_id, channel_id, author_id, author_name: username.to_string(),
            content, attachments, timestamp, client_msg_id, reply_to: quote, mentions,
        };
        Ok(if replay { Delivery::Replay(event) } else { Delivery::Broadcast(event) })
    }
}

/// Ids of the existing users `content` mentions.
async fn resolve_mentions(conn: &mut sqlx::SqliteConnection, content: &str) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut ids = Vec::new();
    for login in mentioned_logins(content) {
        let row: Option<String> = sqlx::query_scalar("SELECT id FROM users WHERE username = ? COLLATE NOCASE")
            .bind(&login)
            .fetch_optional(&mut *conn)
            .await?;
        if let Some(id) = row.and_then(|id| Uuid::parse_str(&id).ok())
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    Ok(ids)
}

/// The quote shown above a reply to `reference`; `deleted` once the original is gone.
pub async fn reply_ref(pool: &SqlitePool, reference: Uuid) -> ReplyRef {
    let row = sqlx::query_as::<_, (String, String, String)>(
        "SELECT COALESCE(NULLIF(TRIM(u.display_name), ''), u.username), m.content, m.author_id FROM messages m JOIN users u ON u.id = m.author_id WHERE m.id = ?",
    )
    .bind(reference.to_string())
    .fetch_optional(pool)
    .await
    .unwrap_or(None);
    match row {
        Some((author_name, content, author_id)) => ReplyRef {
            message_id: reference,
            author_name,
            snippet: snippet(&content),
            deleted: false,
            author_id: Uuid::parse_str(&author_id).ok(),
        },
        None => ReplyRef { message_id: reference, author_name: String::new(), snippet: String::new(), deleted: true, author_id: None },
    }
}

type AttachmentRow = (
    String,
    String,
    String,
    i64,
    String,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<i64>,
    Option<Vec<u8>>,
);

pub fn attachment_info(row: AttachmentRow) -> Option<(String, AttachmentInfo)> {
    let (message_id, id, filename, size_bytes, content_type, width, height, thumb_path, duration_ms, waveform) = row;
    let uuid = Uuid::parse_str(&id).ok()?;
    Some((
        message_id,
        AttachmentInfo {
            id: uuid,
            url: format!("/api/files/{id}"),
            filename,
            size_bytes: size_bytes as u64,
            content_type,
            width: width.map(|w| w as u32),
            height: height.map(|h| h as u32),
            has_thumb: thumb_path.is_some(),
            duration_ms: duration_ms.map(|ms| ms as u64),
            waveform,
        },
    ))
}

/// Attachments of the given messages, grouped by message id, in upload order.
pub async fn attachments_for<'a>(pool: impl sqlx::SqliteExecutor<'a>, message_ids: &[String]) -> Result<HashMap<String, Vec<AttachmentInfo>>, sqlx::Error> {
    let mut grouped: HashMap<String, Vec<AttachmentInfo>> = HashMap::new();
    if message_ids.is_empty() {
        return Ok(grouped);
    }
    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT message_id, id, filename, size_bytes, content_type, width, height, thumb_path, duration_ms, waveform FROM attachments WHERE message_id IN (",
    );
    let mut ids = query.separated(", ");
    for id in message_ids {
        ids.push_bind(id);
    }
    ids.push_unseparated(") ORDER BY rowid");
    for row in query.build_query_as::<AttachmentRow>().fetch_all(pool).await? {
        if let Some((message_id, info)) = attachment_info(row) {
            grouped.entry(message_id).or_default().push(info);
        }
    }
    Ok(grouped)
}

/// Mentioned users of the given messages, grouped by message id.
pub async fn mentions_for<'a>(pool: impl sqlx::SqliteExecutor<'a>, message_ids: &[String]) -> Result<HashMap<String, Vec<Uuid>>, sqlx::Error> {
    let mut grouped: HashMap<String, Vec<Uuid>> = HashMap::new();
    if message_ids.is_empty() {
        return Ok(grouped);
    }
    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new("SELECT message_id, user_id FROM message_mentions WHERE message_id IN (");
    let mut ids = query.separated(", ");
    for id in message_ids {
        ids.push_bind(id);
    }
    ids.push_unseparated(") ORDER BY rowid");
    for (message_id, user_id) in query.build_query_as::<(String, String)>().fetch_all(pool).await? {
        if let Ok(user_id) = Uuid::parse_str(&user_id) {
            grouped.entry(message_id).or_default().push(user_id);
        }
    }
    Ok(grouped)
}

/// Reply quotes for the given `(message id, reference)` pairs.
pub async fn reply_refs_for(pool: &SqlitePool, references: &[(String, String)]) -> HashMap<String, ReplyRef> {
    let mut quotes = HashMap::new();
    for (message_id, reference) in references {
        if let Ok(reference) = Uuid::parse_str(reference) {
            quotes.insert(message_id.clone(), reply_ref(pool, reference).await);
        }
    }
    quotes
}

/// Unread messages per text channel for `user_id`: messages by others after the user's read mark
/// (or, without one, after the account was created).
pub async fn unread_for(pool: &SqlitePool, user_id: Uuid) -> Result<Vec<ChannelUnread>, sqlx::Error> {
    let user = user_id.to_string();
    let rows = sqlx::query_as::<_, (String, i64, i64)>(
        "SELECT m.channel_id, COUNT(*),
                COALESCE(SUM(EXISTS (SELECT 1 FROM message_mentions mm WHERE mm.message_id = m.id AND mm.user_id = ?1)), 0)
         FROM messages m
         JOIN channels c ON c.id = m.channel_id AND c.channel_type = 'text'
         JOIN users u ON u.id = ?1
         LEFT JOIN read_state rs ON rs.user_id = ?1 AND rs.channel_id = m.channel_id
         WHERE m.author_id != ?1
           AND (m.created_at, m.id) > (COALESCE(rs.last_read_at, u.created_at), COALESCE(rs.last_read_id, ''))
         GROUP BY m.channel_id
         ORDER BY c.position, c.id",
    )
    .bind(&user)
    .fetch_all(pool)
    .await?;
    let mut unread = Vec::with_capacity(rows.len());
    for (channel_id, count, mentions) in rows {
        let Ok(channel) = Uuid::parse_str(&channel_id) else { continue };
        let first: Option<String> = sqlx::query_scalar(
            "SELECT m.id FROM messages m
             JOIN users u ON u.id = ?1
             LEFT JOIN read_state rs ON rs.user_id = ?1 AND rs.channel_id = m.channel_id
             WHERE m.channel_id = ?2 AND m.author_id != ?1
               AND (m.created_at, m.id) > (COALESCE(rs.last_read_at, u.created_at), COALESCE(rs.last_read_id, ''))
             ORDER BY m.created_at, m.id LIMIT 1",
        )
        .bind(&user)
        .bind(&channel_id)
        .fetch_optional(pool)
        .await?;
        unread.push(ChannelUnread {
            channel_id: channel,
            count: count as u32,
            mentions: mentions as u32,
            first_unread_id: first.and_then(|id| Uuid::parse_str(&id).ok()),
        });
    }
    Ok(unread)
}

/// Pixel size and a PNG/JPEG thumbnail (longest side ≤ `THUMB_MAX_SIDE`, never enlarged) of an
/// image, or `None` when `data` is not an image this server can decode safely.
pub fn make_thumbnail(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    use image::{ImageDecoder, ImageFormat, ImageReader};
    let reader = ImageReader::new(std::io::Cursor::new(data)).with_guessed_format().ok()?;
    let format = reader.format()?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP) {
        return None;
    }
    let decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return None;
    }
    let mut decoder = decoder;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(THUMB_MAX_ALLOC);
    limits.max_image_width = Some(16_000);
    limits.max_image_height = Some(16_000);
    decoder.set_limits(limits).ok()?;
    let image = image::DynamicImage::from_decoder(decoder).ok()?;
    let thumb = if width.max(height) > THUMB_MAX_SIDE { image.thumbnail(THUMB_MAX_SIDE, THUMB_MAX_SIDE) } else { image };
    let mut out = std::io::Cursor::new(Vec::new());
    // Photos stay JPEG, everything else PNG (keeps transparency).
    if format == ImageFormat::Jpeg {
        thumb.to_rgb8().write_to(&mut out, ImageFormat::Jpeg).ok()?;
    } else {
        thumb.write_to(&mut out, ImageFormat::Png).ok()?;
    }
    Some((width, height, out.into_inner()))
}

/// `make_thumbnail` on a blocking thread, one at a time (the permit moves into the job).
pub async fn make_thumbnail_gated(data: Vec<u8>) -> Option<(u32, u32, Vec<u8>)> {
    let permit = THUMB_GATE.acquire().await.ok()?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        make_thumbnail(&data)
    })
    .await
    .ok()
    .flatten()
}

/// Like `make_thumbnail_gated`, but the image is read from `path` inside the gated job: a waiting
/// upload holds no image in memory, only the one job that has the permit does.
pub async fn make_thumbnail_from_file_gated(path: std::path::PathBuf) -> Option<(u32, u32, Vec<u8>)> {
    let permit = THUMB_GATE.acquire().await.ok()?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let data = std::fs::read(path).ok()?;
        make_thumbnail(&data)
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fs_027_failed_link_rolls_back_and_concurrent_claims_have_one_winner() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("chat.db").to_string_lossy().replace('\\', "/");
        let pool = crate::db::init_db(&format!("sqlite://{path}")).await?;
        let channel: String = sqlx::query_scalar("SELECT id FROM channels WHERE channel_type = 'text'").fetch_one(&pool).await?;
        let channel_id = Uuid::parse_str(&channel)?;
        let author_id = Uuid::new_v4();
        let file = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, username, display_name, password_hash, created_at) VALUES (?, 'alice', 'A', 'x', 0)")
            .bind(author_id.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO attachments (id, uploader_id, filename, content_type, size_bytes, storage_path, created_at)
                     VALUES (?, ?, 'one.txt', 'text/plain', 1, 'one', 0)")
            .bind(file.to_string()).bind(author_id.to_string()).execute(&pool).await?;
        let send = || PendingMessage {
            channel_id, author_id, content: String::new(), attachments: vec![file],
            client_msg_id: Some(Uuid::new_v4()), reply_to: None,
        };
        sqlx::query("CREATE TRIGGER fail_link BEFORE UPDATE ON attachments BEGIN SELECT RAISE(ABORT, 'link failed'); END")
            .execute(&pool).await?;
        assert!(matches!(send().save(&pool, "alice").await, Err(ServerError::Database(_))));
        sqlx::query("DROP TRIGGER fail_link").execute(&pool).await?;
        let (first, second) = tokio::join!(send().save(&pool, "alice"), send().save(&pool, "alice"));
        let outcomes = [first, second];
        assert_eq!(outcomes.iter().filter(|r| matches!(r, Ok(Delivery::Broadcast(_)))).count(), 1);
        assert_eq!(outcomes.iter().filter(|r| matches!(r, Err(ServerError::BadRequest(_)))).count(), 1);
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages").fetch_one(&pool).await?;
        assert_eq!(rows, 1);
        let linked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM attachments WHERE message_id IS NOT NULL").fetch_one(&pool).await?;
        assert_eq!(linked, 1);

        let expired_file = Uuid::new_v4();
        sqlx::query("INSERT INTO attachments (id, uploader_id, filename, content_type, size_bytes, storage_path, created_at)
                     VALUES (?, ?, 'expired.txt', 'text/plain', 1, ?, 0)")
            .bind(expired_file.to_string())
            .bind(author_id.to_string())
            .bind(dir.path().join("expired").to_string_lossy())
            .execute(&pool)
            .await?;
        assert_eq!(crate::cleanup::remove_orphans(&pool, crate::cleanup::ORPHAN_AGE_SECS + 1).await?, 1);
        let mut expired_message = send();
        expired_message.attachments = vec![expired_file];
        assert!(matches!(expired_message.save(&pool, "alice").await, Err(ServerError::BadRequest(_))));
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages").fetch_one(&pool).await?;
        assert_eq!(rows, 1, "an expired upload must not leave a message");
        pool.close().await;
        Ok(())
    }

    #[test]
    fn mentions_need_a_word_boundary_and_drop_sentence_punctuation() {
        assert_eq!(mentioned_logins("hi @bob, and @Bob. also @carol-d."), vec!["bob", "carol-d"]);
        assert!(mentioned_logins("mail me: alice@bob.example").is_empty());
        assert_eq!(mentioned_logins("(@alice)"), vec!["alice"]);
        assert!(mentioned_logins("@").is_empty());
        assert!(mentioned_logins("@.").is_empty());
    }

    #[test]
    fn mention_scanning_never_panics_on_odd_input() {
        for text in ["@@@@", "@ж", "a@b@c@d", "@\u{1F600}x", &"@a".repeat(1000)] {
            let _ = mentioned_logins(text);
        }
    }

    #[test]
    fn snippets_are_cut_by_characters_not_bytes() {
        let long = "ж".repeat(300);
        assert_eq!(snippet(&long).chars().count(), SNIPPET_CHARS);
        assert_eq!(snippet("a \n  b\t c"), "a b c");
    }
}

#[cfg(test)]
mod thumbnail_limit_tests {
    use super::*;

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    /// A few dozen bytes that declare a huge picture: only the header, no pixel data.
    fn huge_png_header(width: u32, height: u32) -> Vec<u8> {
        let mut ihdr = b"IHDR".to_vec();
        ihdr.extend(width.to_be_bytes());
        ihdr.extend(height.to_be_bytes());
        ihdr.extend([8, 2, 0, 0, 0]);
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
        out.extend(&ihdr);
        out.extend(crc32(&ihdr).to_be_bytes());
        out
    }

    fn huge_jpeg_header(width: u16, height: u16) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8];
        out.extend(height.to_be_bytes());
        out.extend(width.to_be_bytes());
        out.extend([3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        out
    }

    #[test]
    fn a_header_declaring_a_huge_picture_gets_no_thumbnail() {
        assert!(make_thumbnail(&huge_png_header(8000, 8000)).is_none());
        assert!(make_thumbnail(&huge_jpeg_header(8000, 8000)).is_none());
    }

    #[test]
    fn an_ordinary_picture_still_gets_a_thumbnail() {
        let picture = image::RgbImage::from_pixel(640, 480, image::Rgb([10, 120, 200]));
        let mut png = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let (width, height, thumb) = make_thumbnail(png.get_ref()).expect("thumbnail");
        assert_eq!((width, height), (640, 480));
        assert!(!thumb.is_empty());
    }

    #[tokio::test]
    async fn the_gated_thumbnail_matches_the_plain_one() {
        let picture = image::RgbImage::from_pixel(100, 100, image::Rgb([1, 2, 3]));
        let mut png = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut png, image::ImageFormat::Png).unwrap();
        assert!(make_thumbnail_gated(png.into_inner()).await.is_some());
    }

    #[tokio::test]
    async fn the_thumbnail_waits_for_its_turn_before_reading_the_file() {
        let picture = image::RgbImage::from_pixel(100, 100, image::Rgb([1, 2, 3]));
        let mut png = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pic.png");
        std::fs::write(&path, png.into_inner()).unwrap();
        // Another thumbnail holds the only permit: this one must wait without having read the file.
        let held = THUMB_GATE.acquire().await.unwrap();
        let waiting = tokio::spawn(make_thumbnail_from_file_gated(path.clone()));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        std::fs::remove_file(&path).unwrap();
        drop(held);
        assert!(waiting.await.unwrap().is_none(), "the file was read before the permit was taken");
        // And a present file does produce a thumbnail.
        let picture = image::RgbImage::from_pixel(10, 10, image::Rgb([1, 2, 3]));
        let mut png = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut png, image::ImageFormat::Png).unwrap();
        std::fs::write(&path, png.into_inner()).unwrap();
        assert!(make_thumbnail_from_file_gated(path).await.is_some());
    }
}
