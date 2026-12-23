//! Operator routes. Every change is recorded with the account that made it.
use crate::{
    admission,
    http::ApiError,
    quota::{self, TravelClass},
    reservation::{Error, Reservations},
};
use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post, put},
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, Postgres, Transaction};
use std::collections::HashSet;
use uuid::Uuid;

pub(crate) fn routes() -> Router<Reservations> {
    Router::new()
        .route("/v1/admin/overview", get(overview))
        .route("/v1/admin/trains", post(create_train))
        .route("/v1/admin/fares", get(fares))
        .route("/v1/admin/fares/{class}", put(set_fare))
        .route("/v1/admin/tatkal-eligibility", post(allow_tatkal))
}

async fn record(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    action: &str,
    detail: Value,
) -> Result<(), Error> {
    sqlx::query("INSERT INTO admin_actions(owner_id,action,detail) VALUES($1,$2,$3)")
        .bind(owner)
        .bind(action)
        .bind(detail)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn overview(State(service): State<Reservations>) -> Result<Json<Value>, ApiError> {
    let result = sqlx::query_scalar(
        "WITH upcoming AS (
            SELECT id,service_code,service_name,origin_date FROM train_runs
            WHERE origin_date>=(now() AT TIME ZONE 'Asia/Kolkata')::date
            ORDER BY origin_date,service_code LIMIT 50
         ), trains AS (
            SELECT u.id AS run_id,u.service_code,u.service_name,u.origin_date,
                (SELECT count(*) FROM seats s WHERE s.run_id=u.id AND s.rac_berth IS NULL) AS seats,
                (SELECT coalesce(sum(passengers),0) FROM bookings b WHERE b.run_id=u.id AND b.state='CONFIRMED') AS confirmed,
                (SELECT coalesce(sum(passengers),0) FROM bookings b WHERE b.run_id=u.id AND b.state='HELD') AS held,
                (SELECT coalesce(sum(passengers),0) FROM waitlist_entries w WHERE w.run_id=u.id
                    AND w.state='WAITING' AND w.boarding_deadline>statement_timestamp()) AS waiting
            FROM upcoming u
         ), reviews AS (
            SELECT p.booking_id,p.amount_minor,p.created_at FROM payments p
            WHERE p.state='REVIEW_REQUIRED' ORDER BY p.created_at LIMIT 50
         )
         SELECT jsonb_build_object(
            'trains',coalesce((SELECT jsonb_agg(trains ORDER BY origin_date,service_code) FROM trains),'[]'),
            'reviews',coalesce((SELECT jsonb_agg(reviews ORDER BY created_at) FROM reviews),'[]'),
            'paid_minor',(SELECT coalesce(sum(amount_minor),0) FROM payments WHERE state='PAID'),
            'refunds_pending',(SELECT count(*) FROM payments WHERE state='REFUND_PENDING'),
            'as_of',statement_timestamp())",
    )
    .fetch_one(service.pool())
    .await
    .map_err(Error::from)?;
    Ok(Json(result))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewStop {
    station_code: String,
    station_name: String,
    departure_at: DateTime<Utc>,
    distance_km: i32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewCoach {
    class: TravelClass,
    seats: i32,
    #[serde(default)]
    tatkal_seats: i32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WaitingRoom {
    grants_per_second: i32,
    capacity: i32,
    opens_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewTrain {
    service_code: String,
    service_name: String,
    origin_date: NaiveDate,
    stops: Vec<NewStop>,
    coaches: Vec<NewCoach>,
    /// Set here, so nobody can book between publishing and opening the sale.
    #[serde(default)]
    waiting_room: Option<WaitingRoom>,
}

impl NewTrain {
    fn validate(&self) -> Result<(), Error> {
        let code = |s: &str, max: usize| {
            (2..=max).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        };
        let named = |s: &str| (1..=80).contains(&s.trim().chars().count());
        if !code(&self.service_code, 12) || !named(&self.service_name) {
            return Err(Error::Invalid(
                "enter a train number of 2 to 12 capitals or digits, and a name",
            ));
        }
        if !(2..=100).contains(&self.stops.len()) {
            return Err(Error::Invalid("a route needs 2 to 100 stops"));
        }
        let mut stations = HashSet::new();
        for stop in &self.stops {
            if !code(&stop.station_code, 8) || !named(&stop.station_name) {
                return Err(Error::Invalid("each stop needs a station code and name"));
            }
            if !stations.insert(&stop.station_code) {
                return Err(Error::Invalid("a station can appear once per route"));
            }
        }
        if self.stops.windows(2).any(|pair| {
            pair[1].departure_at <= pair[0].departure_at
                || pair[1].distance_km <= pair[0].distance_km
        }) || self.stops[0].distance_km < 0
            || self.stops[self.stops.len() - 1].distance_km > 20_000
        {
            return Err(Error::Invalid(
                "stop times and distances must increase along the route",
            ));
        }
        let india = chrono::FixedOffset::east_opt(19_800).expect("valid offset");
        if self.stops[0]
            .departure_at
            .with_timezone(&india)
            .date_naive()
            != self.origin_date
        {
            return Err(Error::Invalid(
                "the first departure must be on the train date in India",
            ));
        }
        let mut classes = HashSet::new();
        let mut total = 0_i64;
        for coach in &self.coaches {
            if !classes.insert(coach.class.code()) {
                return Err(Error::Invalid("list each class once"));
            }
            if !(1..=2000).contains(&coach.seats)
                || !(0..=coach.seats).contains(&coach.tatkal_seats)
            {
                return Err(Error::Invalid(
                    "each class needs 1 to 2000 seats, including any Tatkal seats",
                ));
            }
            total += i64::from(coach.seats);
        }
        if total == 0 || total > 4000 {
            return Err(Error::Invalid("a train needs 1 to 4000 seats"));
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub(crate) struct CreatedTrain {
    run_id: Uuid,
}

async fn create_train(
    State(service): State<Reservations>,
    Extension(owner): Extension<Uuid>,
    Json(train): Json<NewTrain>,
) -> Result<(StatusCode, Json<CreatedTrain>), ApiError> {
    train.validate()?;
    let run_id = insert_train(&service, owner, &train).await?;
    Ok((StatusCode::CREATED, Json(CreatedTrain { run_id })))
}

async fn insert_train(
    service: &Reservations,
    owner: Uuid,
    train: &NewTrain,
) -> Result<Uuid, Error> {
    let run = Uuid::new_v4();
    let mut tx = service.pool().begin().await?;
    let created = sqlx::query(
        "INSERT INTO train_runs(id,service_code,origin_date,stop_count,service_name)
         VALUES($1,$2,$3,$4,$5) ON CONFLICT (service_code,origin_date) DO NOTHING",
    )
    .bind(run)
    .bind(&train.service_code)
    .bind(train.origin_date)
    .bind(train.stops.len() as i32)
    .bind(train.service_name.trim())
    .execute(&mut *tx)
    .await?;
    if created.rows_affected() == 0 {
        return Err(Error::TrainExists);
    }
    for (index, stop) in train.stops.iter().enumerate() {
        sqlx::query("INSERT INTO stations VALUES($1,$2) ON CONFLICT (code) DO NOTHING")
            .bind(&stop.station_code)
            .bind(stop.station_name.trim())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO run_stops(run_id,stop_index,station_code,departure_at,distance_km)
             VALUES($1,$2,$3,$4,$5)",
        )
        .bind(run)
        .bind(index as i32)
        .bind(&stop.station_code)
        .bind(stop.departure_at)
        .bind(stop.distance_km)
        .execute(&mut *tx)
        .await?;
    }
    let mut first = 1;
    for coach in &train.coaches {
        sqlx::query(
            "INSERT INTO seats(run_id,seat_no,travel_class)
             SELECT $1,n,$2 FROM generate_series($3::integer,$4::integer) n",
        )
        .bind(run)
        .bind(coach.class.code())
        .bind(first)
        .bind(first + coach.seats - 1)
        .execute(&mut *tx)
        .await?;
        if coach.tatkal_seats > 0 {
            let seats: Vec<i32> = (first..first + coach.tatkal_seats).collect();
            let last = train.stops.len() as i32 - 1;
            quota::configure_on(&mut tx, run, coach.class, 0, last, &seats).await?;
        }
        first += coach.seats;
    }
    if let Some(room) = &train.waiting_room {
        let (rate, capacity) = (room.grants_per_second, room.capacity);
        admission::configure_on(&mut tx, run, rate, capacity, room.opens_at).await?;
    }
    record(
        &mut tx,
        owner,
        "create_train",
        json!({"run_id":run,"train":train}),
    )
    .await?;
    tx.commit().await?;
    Ok(run)
}

#[derive(Serialize, Deserialize, FromRow)]
#[serde(deny_unknown_fields)]
pub(crate) struct Fare {
    base_minor: i32,
    per_km_minor: i32,
    tatkal_percent: i32,
}

async fn fares(State(service): State<Reservations>) -> Result<Json<Value>, ApiError> {
    let result = sqlx::query_scalar(
        "SELECT coalesce(jsonb_object_agg(travel_class,to_jsonb(f)-'travel_class'),'{}') FROM class_fares f",
    )
    .fetch_one(service.pool())
    .await
    .map_err(Error::from)?;
    Ok(Json(result))
}

async fn set_fare(
    State(service): State<Reservations>,
    Extension(owner): Extension<Uuid>,
    Path(class): Path<TravelClass>,
    Json(fare): Json<Fare>,
) -> Result<Json<Fare>, ApiError> {
    if !(0..=10_000_000).contains(&fare.base_minor)
        || !(0..=100_000).contains(&fare.per_km_minor)
        || !(0..=200).contains(&fare.tatkal_percent)
    {
        return Err(Error::Invalid("fare is outside the allowed range").into());
    }
    let mut tx = service.pool().begin().await.map_err(Error::from)?;
    let saved: Fare = sqlx::query_as(
        "INSERT INTO class_fares VALUES($1,$2,$3,$4) ON CONFLICT (travel_class) DO UPDATE SET
            base_minor=excluded.base_minor,per_km_minor=excluded.per_km_minor,
            tatkal_percent=excluded.tatkal_percent
         RETURNING base_minor,per_km_minor,tatkal_percent",
    )
    .bind(class.code())
    .bind(fare.base_minor)
    .bind(fare.per_km_minor)
    .bind(fare.tatkal_percent)
    .fetch_one(&mut *tx)
    .await
    .map_err(Error::from)?;
    let detail = json!({"class":class.code(),"fare":saved});
    record(&mut tx, owner, "set_fare", detail).await?;
    tx.commit().await.map_err(Error::from)?;
    Ok(Json(saved))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Eligible {
    email: String,
    account_id: Uuid,
}

async fn allow_tatkal(
    State(service): State<Reservations>,
    Extension(owner): Extension<Uuid>,
    Json(input): Json<Eligible>,
) -> Result<StatusCode, ApiError> {
    let mut tx = service.pool().begin().await.map_err(Error::from)?;
    let account: Uuid =
        sqlx::query_scalar("SELECT owner_id FROM accounts WHERE email=$1 AND owner_id=$2")
            .bind(input.email.trim().to_lowercase())
            .bind(input.account_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(Error::from)?
            .ok_or(Error::NotFound)?;
    sqlx::query("INSERT INTO tatkal_eligible_accounts VALUES($1) ON CONFLICT DO NOTHING")
        .bind(account)
        .execute(&mut *tx)
        .await
        .map_err(Error::from)?;
    record(&mut tx, owner, "allow_tatkal", json!({"account":account})).await?;
    tx.commit().await.map_err(Error::from)?;
    Ok(StatusCode::NO_CONTENT)
}
