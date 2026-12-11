use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use finch_protocol::models::MemberActivitySummary;
use sqlx::SqlitePool;
use tokio::sync::oneshot;
use uuid::Uuid;

const DAY: i64 = 86_400;
type Daily = HashMap<(Uuid, i64), Totals>;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Totals {
    online: i64,
    voice: i64,
}

impl Totals {
    fn add(&mut self, other: Self) {
        self.online += other.online;
        self.voice += other.voice;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Peer {
    user: Uuid,
    in_voice: bool,
}

struct Member {
    online: usize,
    in_voice: usize,
    since: i64,
}

impl Member {
    fn accrue(&mut self, user: Uuid, now: i64, daily: &mut Daily) {
        while self.since < now {
            let day = self.since.div_euclid(DAY);
            let end = now.min((day + 1) * DAY);
            let seconds = end - self.since;
            daily.entry((user, day)).or_default().add(Totals {
                online: seconds,
                voice: if self.in_voice > 0 { seconds } else { 0 },
            });
            self.since = end;
        }
    }
}

#[derive(Default)]
struct Journal {
    peers: HashMap<u32, Peer>,
    members: HashMap<Uuid, Member>,
    daily: Daily,
}

impl Journal {
    fn update(&mut self, id: u32, previous: Option<Peer>, next: Option<Peer>, now: i64) {
        if previous == next {
            return;
        }
        let Some(user) = next.or(previous).map(|peer| peer.user) else { return };
        let member = self.members.entry(user).or_insert(Member { online: 0, in_voice: 0, since: now });
        member.accrue(user, now, &mut self.daily);
        if let Some(peer) = previous {
            member.online -= 1;
            member.in_voice -= usize::from(peer.in_voice);
        }
        if let Some(peer) = next {
            member.online += 1;
            member.in_voice += usize::from(peer.in_voice);
            self.peers.insert(id, peer);
        } else {
            self.peers.remove(&id);
        }
        if member.online == 0 {
            self.members.remove(&user);
        }
    }

    fn accrue(&mut self, now: i64) {
        for (&user, member) in &mut self.members {
            member.accrue(user, now, &mut self.daily);
        }
    }
}

/// Accrues one interval per user, irrespective of how many connected devices they use.
#[derive(Default)]
pub(crate) struct MemberActivity {
    journal: Mutex<Journal>,
    database: tokio::sync::Mutex<()>,
}

fn now() -> i64 {
    crate::api::invites::now_secs()
}

impl MemberActivity {
    fn journal(&self) -> std::sync::MutexGuard<'_, Journal> {
        self.journal.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn connected(&self, id: u32, user: Uuid, in_voice: bool) {
        let mut journal = self.journal();
        if !journal.peers.contains_key(&id) {
            journal.update(id, None, Some(Peer { user, in_voice }), now());
        }
    }

    pub fn voice_changed(&self, id: u32, in_voice: bool) {
        let mut journal = self.journal();
        if let Some(previous) = journal.peers.get(&id).copied() {
            journal.update(id, Some(previous), Some(Peer { in_voice, ..previous }), now());
        }
    }

    pub fn disconnected(&self, id: u32) {
        let mut journal = self.journal();
        let previous = journal.peers.get(&id).copied();
        journal.update(id, previous, None, now());
    }

    async fn save(&self, pool: &SqlitePool) -> Result<(), sqlx::Error> {
        let _database = self.database.lock().await;
        let daily = {
            let mut journal = self.journal();
            journal.accrue(now());
            std::mem::take(&mut journal.daily)
        };
        if daily.is_empty() {
            return Ok(());
        }
        let result = save_daily(pool, &daily).await;
        if result.is_err() {
            let mut journal = self.journal();
            for (key, totals) in daily {
                journal.daily.entry(key).or_default().add(totals);
            }
        }
        result
    }

    pub async fn run(&self, pool: &SqlitePool, mut stop: oneshot::Receiver<()>) {
        let interval = Duration::from_secs(30);
        let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let stopping = tokio::select! {
                _ = ticks.tick() => false,
                _ = &mut stop => true,
            };
            if let Err(error) = self.save(pool).await {
                tracing::warn!(%error, "Could not checkpoint member activity");
            }
            if stopping {
                return;
            }
        }
    }

    pub async fn summary(&self, pool: &SqlitePool, days: Option<i64>) -> Result<Vec<MemberActivitySummary>, sqlx::Error> {
        // A checkpoint cannot move increments from RAM to SQLite while a summary reads both.
        let _database = self.database.lock().await;
        let at = now();
        let start_day = days.map_or(0, |days| at.div_euclid(DAY) - days + 1);
        let pending = {
            let mut journal = self.journal();
            journal.accrue(at);
            let mut pending = HashMap::<_, Totals>::new();
            for (&(user, day), &totals) in &journal.daily {
                if day >= start_day {
                    pending.entry(user.to_string()).or_default().add(totals);
                }
            }
            pending
        };
        let rows = sqlx::query_as::<_, (String, String, String, i64, i64, i64)>(
            "WITH activity AS (
                 SELECT user_id, SUM(online_seconds) AS online, SUM(voice_seconds) AS voice
                 FROM member_activity_daily WHERE day >= ? GROUP BY user_id
             ), chat AS (
                 SELECT author_id, COUNT(*) AS messages FROM messages
                 WHERE created_at >= ? GROUP BY author_id
             )
             SELECT u.id, u.username, COALESCE(NULLIF(TRIM(u.display_name), ''), u.username),
                    COALESCE(a.online, 0), COALESCE(a.voice, 0), COALESCE(c.messages, 0)
             FROM users u LEFT JOIN activity a ON a.user_id = u.id LEFT JOIN chat c ON c.author_id = u.id
             ORDER BY u.username COLLATE NOCASE",
        )
        .bind(start_day)
        .bind(start_day * DAY)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().map(|(user_id, username, display_name, online, voice, message_count)| {
            let current = pending.get(&user_id).copied().unwrap_or_default();
            MemberActivitySummary {
                user_id, username, display_name, message_count,
                online_seconds: online + current.online,
                voice_seconds: voice + current.voice,
            }
        }).collect())
    }
}

async fn save_daily(pool: &SqlitePool, daily: &Daily) -> Result<(), sqlx::Error> {
    let mut transaction = pool.begin().await?;
    for (&(user, day), totals) in daily {
        sqlx::query(
            "INSERT INTO member_activity_daily (user_id, day, online_seconds, voice_seconds)
             SELECT id, ?, ?, ? FROM users WHERE id = ?
             ON CONFLICT(user_id, day) DO UPDATE SET
               online_seconds = online_seconds + excluded.online_seconds,
               voice_seconds = voice_seconds + excluded.voice_seconds",
        )
        .bind(day)
        .bind(totals.online)
        .bind(totals.voice)
        .bind(user.to_string())
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlaps_and_moves_count_once_and_split_at_utc_midnight() {
        let mut journal = Journal::default();
        let user = Uuid::new_v4();
        let online = Peer { user, in_voice: false };
        let in_voice = Peer { user, in_voice: true };
        journal.update(1, None, Some(online), DAY - 20);
        journal.update(1, Some(online), Some(in_voice), DAY - 10);
        journal.update(2, None, Some(in_voice), DAY - 5);
        journal.update(1, Some(in_voice), Some(in_voice), DAY + 5);
        journal.update(1, Some(in_voice), None, DAY + 10);
        journal.accrue(DAY + 30);
        assert_eq!(journal.daily[&(user, 0)], Totals { online: 20, voice: 10 });
        assert_eq!(journal.daily[&(user, 1)], Totals { online: 30, voice: 30 });
        journal.update(2, Some(in_voice), None, DAY + 35);
        journal.accrue(DAY + 60);
        assert_eq!(journal.daily[&(user, 1)], Totals { online: 35, voice: 35 });
    }

    #[tokio::test]
    async fn checkpoints_survive_restarting_the_tracker_and_obey_period_bounds() {
        let pool = crate::db::init_db("sqlite::memory:").await.unwrap();
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, username, display_name, password_hash, created_at) VALUES (?, 'alice', 'Alice', 'test', 0)")
            .bind(user.to_string())
            .execute(&pool)
            .await
            .unwrap();
        let today = now().div_euclid(DAY);
        let tracker = MemberActivity::default();
        tracker.journal().daily = HashMap::from([
            ((user, today - 6), Totals { online: 60, voice: 20 }),
            ((user, today - 7), Totals { online: 120, voice: 50 }),
        ]);
        tracker.save(&pool).await.unwrap();
        let restarted = MemberActivity::default();
        let recent = restarted.summary(&pool, Some(7)).await.unwrap();
        assert_eq!((recent[0].online_seconds, recent[0].voice_seconds), (60, 20));
        let all_time = restarted.summary(&pool, None).await.unwrap();
        assert_eq!((all_time[0].online_seconds, all_time[0].voice_seconds), (180, 70));
    }
}
