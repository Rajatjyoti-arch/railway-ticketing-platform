//! Removes records nobody needs again. Bookings, payments and claims are kept.
use sqlx::PgPool;

const BATCH: i64 = 1000;

/// Delete in small batches so cleanup never holds locks for long. Unpublished
/// events and unprocessed callbacks are never touched, whatever their age.
pub async fn purge(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let mut total = 0;
    for sql in [
        "DELETE FROM api_sessions WHERE token_hash IN (SELECT token_hash FROM api_sessions
         WHERE expires_at<now()-interval '1 day' LIMIT $1)",
        "DELETE FROM outbox_events WHERE event_id IN (SELECT event_id FROM outbox_events
         WHERE published_at<now()-interval '30 days' LIMIT $1)",
        "DELETE FROM payment_inbox WHERE event_id IN (SELECT event_id FROM payment_inbox
         WHERE processed_at<now()-interval '90 days' LIMIT $1)",
        "DELETE FROM queue_entries WHERE (run_id,owner_id) IN (SELECT q.run_id,q.owner_id
         FROM queue_entries q JOIN train_runs r ON r.id=q.run_id
         WHERE r.origin_date<current_date-30 LIMIT $1)",
    ] {
        loop {
            let removed = sqlx::query(sql)
                .bind(BATCH)
                .execute(pool)
                .await?
                .rows_affected();
            total += removed;
            if removed < BATCH as u64 {
                break;
            }
        }
    }
    Ok(total)
}
