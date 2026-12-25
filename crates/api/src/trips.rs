//! A bounded snapshot for recovering after a dropped response or browser refresh.
use axum::{
    Extension, Json,
    extract::{Query, State},
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::{
    http::ApiError,
    reservation::{Error, Reservations},
};

#[derive(Deserialize)]
pub(crate) struct Page {
    /// Read one booking, however old it is.
    booking: Option<Uuid>,
    /// Continue after the last booking of the previous page.
    before: Option<Uuid>,
}

pub(crate) async fn recent(
    State(service): State<Reservations>,
    Extension(owner): Extension<Uuid>,
    Query(page): Query<Page>,
) -> Result<Json<Value>, ApiError> {
    // A single statement sees either the offer or its booking, never a gap
    // between the two queries. Keep private identity and retry keys off the wire.
    let result = sqlx::query_scalar(
        "WITH latest AS (
            SELECT id, run_id, from_stop, to_stop, passengers, travel_class, quota, state,
                   expires_at, created_at, shared_berth, fare_minor, pnr
            FROM bookings WHERE owner_id=$1 AND ($2::uuid IS NULL OR id=$2)
              AND ($3::uuid IS NULL OR (created_at,id)<(SELECT p.created_at,p.id FROM bookings p
                   WHERE p.id=$3 AND p.owner_id=$1))
            ORDER BY created_at DESC, id DESC LIMIT 20
        ), trips AS (
            SELECT b.id, b.run_id, b.state, b.passengers, b.travel_class AS class, b.quota,
                   b.expires_at, b.created_at, b.shared_berth, b.fare_minor, b.pnr, r.service_code, r.service_name, r.origin_date,
                   a.station_code AS origin, z.station_code AS destination, a.departure_at,
                   coalesce(z.arrival_at,z.departure_at) AS destination_at,
                   EXISTS(SELECT 1 FROM charts c WHERE c.run_id=b.run_id) AS charted,
                   p.state AS payment, p.amount_minor,
                   -- What came back, or what cancelling now would return.
                   CASE WHEN b.state='CONFIRMED' AND p.state='PAID' AND $4 THEN cancellation_refund(b.id)
                        WHEN b.state='CONFIRMED' THEN p.amount_minor
                        WHEN p.state IN ('REFUND_PENDING','REFUNDED') THEN coalesce(p.refund_minor,p.amount_minor)
                        WHEN p.state='PAID' THEN p.refund_minor END AS refund_minor,
                   ARRAY(SELECT s.seat_no FROM booking_seats bs JOIN seats s USING(run_id,seat_no)
                       WHERE bs.booking_id=b.id AND (s.rac_berth IS NOT NULL)=b.shared_berth
                       ORDER BY s.seat_no) AS seat_numbers
            FROM latest b JOIN train_runs r ON r.id=b.run_id
            LEFT JOIN run_stops a ON a.run_id=b.run_id AND a.stop_index=b.from_stop
            LEFT JOIN run_stops z ON z.run_id=b.run_id AND z.stop_index=b.to_stop
            LEFT JOIN payments p ON p.booking_id=b.id
        ), waiting AS (
            SELECT w.id, w.ticket, w.unconfirmed_at IS NOT NULL AS ended, w.passengers, w.travel_class AS class, w.quota,
                   r.service_code, r.service_name, r.origin_date, a.station_code AS origin, z.station_code AS destination
            FROM waitlist_entries w JOIN train_runs r ON r.id=w.run_id
            LEFT JOIN run_stops a ON a.run_id=w.run_id AND a.stop_index=w.from_stop
            LEFT JOIN run_stops z ON z.run_id=w.run_id AND z.stop_index=w.to_stop
            WHERE w.owner_id=$1 AND (w.state='WAITING' AND w.boarding_deadline>statement_timestamp()
                OR w.unconfirmed_at>statement_timestamp()-interval '2 days')
            ORDER BY w.ticket DESC LIMIT 20
        )
        SELECT jsonb_build_object(
            'bookings', coalesce((SELECT jsonb_agg(trips ORDER BY created_at DESC,id DESC) FROM trips),'[]'),
            'waiting', coalesce((SELECT jsonb_agg(waiting ORDER BY ticket DESC) FROM waiting),'[]'),
            'next_before', (SELECT CASE WHEN count(*)=20 THEN (array_agg(id ORDER BY created_at,id))[1] END FROM latest),
            'as_of', statement_timestamp())",
    )
    .bind(owner)
    .bind(page.booking)
    .bind(page.before)
    .bind(service.cancellation_charges)
    .fetch_one(service.pool())
    .await
    .map_err(Error::from)?;
    Ok(Json(result))
}
