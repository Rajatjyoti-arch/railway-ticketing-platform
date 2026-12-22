//! Traveller details for a held booking. They are fixed once payment starts.
use crate::{
    accounts::clean_name,
    http::ApiError,
    reservation::{Booking, Error, Reservations},
};
use axum::{
    Extension, Json,
    extract::{Path, State},
};
use serde::Deserialize;
use uuid::Uuid;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Traveller {
    pub name: String,
    pub age: i16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Travellers {
    travellers: Vec<Traveller>,
}

impl Reservations {
    /// Replaces the whole list, so a repeated request has the same effect.
    pub async fn set_travellers(
        &self,
        owner: Uuid,
        id: Uuid,
        travellers: &[Traveller],
    ) -> Result<Booking, Error> {
        let mut names = Vec::new();
        for traveller in travellers {
            names.push(clean_name(&traveller.name)?);
            if !(0..=120).contains(&traveller.age) {
                return Err(Error::Invalid("ages must be between 0 and 120"));
            }
        }
        let ages: Vec<i16> = travellers.iter().map(|t| t.age).collect();
        let mut tx = self.pool().begin().await?;
        sqlx::query("SELECT id FROM bookings WHERE id=$1 AND owner_id=$2 FOR UPDATE")
            .bind(id)
            .bind(owner)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
        // A separate statement sees a checkout that committed during the lock wait.
        let (passengers, open): (i32, bool) = sqlx::query_as(
            "SELECT passengers, state='HELD' AND expires_at>clock_timestamp()
                 AND NOT EXISTS(SELECT 1 FROM payments p WHERE p.booking_id=b.id)
             FROM bookings b WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if !open {
            return Err(Error::TransitionConflict);
        }
        if passengers as usize != travellers.len() {
            return Err(Error::Invalid("enter details for every passenger"));
        }
        sqlx::query("DELETE FROM booking_passengers WHERE booking_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO booking_passengers(booking_id,position,full_name,age)
             SELECT $1,position,name,age FROM unnest($2::text[],$3::smallint[])
                 WITH ORDINALITY AS t(name,age,position)",
        )
        .bind(id)
        .bind(&names)
        .bind(&ages)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.get(owner, id).await
    }
}

pub(crate) async fn put(
    State(service): State<Reservations>,
    Extension(owner): Extension<Uuid>,
    Path(id): Path<Uuid>,
    Json(input): Json<Travellers>,
) -> Result<Json<Booking>, ApiError> {
    Ok(Json(
        service.set_travellers(owner, id, &input.travellers).await?,
    ))
}
