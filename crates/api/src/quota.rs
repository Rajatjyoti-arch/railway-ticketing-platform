use crate::reservation::{Error, HoldRequest};
use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[sqlx(type_name = "text")]
pub enum TravelClass {
    #[default]
    SL,
    #[serde(rename = "2S")]
    #[sqlx(rename = "2S")]
    SecondSitting,
    FC,
    #[serde(rename = "3E")]
    #[sqlx(rename = "3E")]
    EconomyAc,
    #[serde(rename = "3A")]
    #[sqlx(rename = "3A")]
    ThreeTierAc,
    #[serde(rename = "2A")]
    #[sqlx(rename = "2A")]
    TwoTierAc,
    CC,
    EC,
    #[serde(rename = "1A")]
    #[sqlx(rename = "1A")]
    FirstAc,
}

impl TravelClass {
    pub fn is_default(&self) -> bool {
        *self == Self::SL
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::SL => "SL",
            Self::SecondSitting => "2S",
            Self::FC => "FC",
            Self::EconomyAc => "3E",
            Self::ThreeTierAc => "3A",
            Self::TwoTierAc => "2A",
            Self::CC => "CC",
            Self::EC => "EC",
            Self::FirstAc => "1A",
        }
    }

    pub fn opening(self, origin: NaiveDate) -> Result<DateTime<Utc>, Error> {
        let hour = match self {
            Self::SL | Self::SecondSitting | Self::FC => 11,
            Self::FirstAc => return Err(Error::Invalid("Tatkal is unavailable in first AC")),
            _ => 10,
        };
        origin
            .pred_opt()
            .and_then(|day| day.and_hms_opt(hour, 0, 0))
            .and_then(|local| {
                local
                    .and_local_timezone(FixedOffset::east_opt(19_800)?)
                    .single()
            })
            .map(|opening| opening.to_utc())
            .ok_or(Error::Invalid("origin date cannot be scheduled"))
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "UPPERCASE")]
#[sqlx(type_name = "text", rename_all = "UPPERCASE")]
pub enum Quota {
    #[default]
    General,
    Tatkal,
}

impl Quota {
    pub fn is_default(&self) -> bool {
        *self == Self::General
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::General => "GENERAL",
            Self::Tatkal => "TATKAL",
        }
    }
}

pub async fn allow(pool: &PgPool, owner: Uuid) -> Result<(), Error> {
    sqlx::query("INSERT INTO tatkal_eligible_accounts VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(owner)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn configure(
    pool: &PgPool,
    run: Uuid,
    class: TravelClass,
    from: i32,
    to: i32,
    seats: &[i32],
) -> Result<DateTime<Utc>, Error> {
    let mut tx = pool.begin().await?;
    let opening = configure_on(&mut tx, run, class, from, to, seats).await?;
    tx.commit().await?;
    Ok(opening)
}

pub(crate) async fn configure_on(
    tx: &mut Transaction<'_, Postgres>,
    run: Uuid,
    class: TravelClass,
    from: i32,
    to: i32,
    seats: &[i32],
) -> Result<DateTime<Utc>, Error> {
    let (origin, stops): (NaiveDate, i32) =
        sqlx::query_as("SELECT origin_date,stop_count FROM train_runs WHERE id=$1 FOR UPDATE")
            .bind(run)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::NotFound)?;
    if from < 0 || to <= from || to >= stops || seats.is_empty() {
        return Err(Error::Invalid(
            "Tatkal requires a valid route and at least one seat",
        ));
    }
    let opening = class.opening(origin)?;
    let created = sqlx::query(
        "INSERT INTO tatkal_pools(run_id,travel_class,from_stop,to_stop,opens_at)
         VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
    )
    .bind(run)
    .bind(class.code())
    .bind(from)
    .bind(to)
    .bind(opening)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if created == 0 {
        return Err(Error::TransitionConflict);
    }
    let changed = sqlx::query(
        "UPDATE seats s SET tatkal_reserved=true
         WHERE run_id=$1 AND travel_class=$2 AND seat_no=ANY($3)
           AND rac_berth IS NULL AND NOT EXISTS
             (SELECT 1 FROM booking_seats bs WHERE bs.run_id=s.run_id AND bs.seat_no=s.seat_no)",
    )
    .bind(run)
    .bind(class.code())
    .bind(seats)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if changed != seats.len() as u64 {
        return Err(Error::Invalid(
            "Tatkal seats must be distinct, unused, full seats of the selected class",
        ));
    }
    Ok(opening)
}

pub async fn chart(pool: &PgPool, run: Uuid, class: TravelClass) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT id FROM train_runs WHERE id=$1 FOR UPDATE")
        .bind(run)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
    let changed = sqlx::query(
        "UPDATE tatkal_pools SET released_at=clock_timestamp()
         WHERE run_id=$1 AND travel_class=$2 AND released_at IS NULL AND opens_at<=clock_timestamp()",
    ).bind(run).bind(class.code()).execute(&mut *tx).await?.rows_affected();
    if changed == 0 {
        let released: Option<bool> = sqlx::query_scalar(
            "SELECT released_at IS NOT NULL FROM tatkal_pools WHERE run_id=$1 AND travel_class=$2",
        )
        .bind(run)
        .bind(class.code())
        .fetch_optional(&mut *tx)
        .await?;
        return match released {
            Some(true) => Ok(()),
            Some(false) => Err(Error::QuotaClosed),
            None => Err(Error::NotFound),
        };
    }
    sqlx::query(
        "UPDATE waitlist_entries SET state='CANCELLED'
                 WHERE run_id=$1 AND travel_class=$2 AND quota='TATKAL' AND state='WAITING' AND boarding_deadline>clock_timestamp()",
    )
    .bind(run)
    .bind(class.code())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn check(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    request: &HoldRequest,
) -> Result<(), Error> {
    if request.quota == Quota::General {
        return Ok(());
    }
    let (open, eligible): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM tatkal_pools WHERE run_id=$1 AND travel_class=$2
              AND from_stop<=$3 AND to_stop>=$4 AND opens_at<=statement_timestamp() AND released_at IS NULL),
                EXISTS(SELECT 1 FROM tatkal_eligible_accounts WHERE owner_id=$5)",
    ).bind(request.run_id).bind(request.travel_class.code()).bind(request.from_stop)
        .bind(request.to_stop).bind(owner).fetch_one(&mut **tx).await?;
    if !open {
        return Err(Error::QuotaClosed);
    }
    if !eligible {
        return Err(Error::QuotaIneligible);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_origin_date_controls_the_previous_day_opening() {
        let origin = NaiveDate::from_ymd_opt(2030, 1, 1).unwrap();
        assert_eq!(
            TravelClass::ThreeTierAc
                .opening(origin)
                .unwrap()
                .to_rfc3339(),
            "2029-12-31T04:30:00+00:00"
        );
        assert_eq!(
            TravelClass::SL.opening(origin).unwrap().to_rfc3339(),
            "2029-12-31T05:30:00+00:00"
        );
        assert!(matches!(
            TravelClass::FirstAc.opening(origin),
            Err(Error::Invalid(_))
        ));
    }
}
