//! Removes records nobody needs again. Bookings, payments and claims are kept.
use sqlx::PgPool;

const BATCH: i64 = 1000;

/// Delete in small batches so cleanup never holds locks for long. Unpublished
/// events are kept for the relay, unless this deployment runs without one.
/// Unprocessed callbacks are never touched, whatever their age.
pub async fn purge(pool: &PgPool, events_published: bool) -> Result<u64, sqlx::Error> {
    let mut total = 0;
    let unpublished =
        "DELETE FROM outbox_events WHERE event_id IN (SELECT event_id FROM outbox_events
         WHERE published_at IS NULL AND created_at<now()-interval '30 days' LIMIT $1)";
    let extra = (!events_published).then_some(unpublished);
    for sql in [
        "DELETE FROM api_sessions WHERE token_hash IN (SELECT token_hash FROM api_sessions
         WHERE expires_at<now()-interval '1 day' LIMIT $1)",
        "DELETE FROM sign_in_failures WHERE (email_digest,network) IN (SELECT email_digest,network
         FROM sign_in_failures WHERE last_at<now()-interval '1 day' LIMIT $1)",
        "DELETE FROM email_links WHERE token_digest IN (SELECT token_digest FROM email_links
         WHERE expires_at<now() LIMIT $1)",
        // Older unsent messages would only confuse people. The limit on links reads recent ones.
        "DELETE FROM emails WHERE id IN (SELECT id FROM emails
         WHERE created_at<now()-CASE WHEN sent_at IS NULL THEN interval '2 days' ELSE interval '30 days' END LIMIT $1)",
        "DELETE FROM outbox_events WHERE event_id IN (SELECT event_id FROM outbox_events
         WHERE published_at<now()-interval '30 days' LIMIT $1)",
        "DELETE FROM payment_inbox WHERE event_id IN (SELECT event_id FROM payment_inbox
         WHERE processed_at<now()-interval '90 days' LIMIT $1)",
        "DELETE FROM queue_entries WHERE (run_id,owner_id) IN (SELECT q.run_id,q.owner_id
         FROM queue_entries q JOIN train_runs r ON r.id=q.run_id
         WHERE r.origin_date<current_date-30 LIMIT $1)",
    ]
    .into_iter()
    .chain(extra)
    {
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
