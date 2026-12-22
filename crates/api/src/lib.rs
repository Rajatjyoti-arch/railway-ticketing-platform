pub mod http;
pub mod quota;
pub mod reservation;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");
pub mod admission;
pub mod availability;
pub mod events;
pub mod metrics;
pub mod payment_provider;
pub mod payments;
pub mod queue_stream;
pub mod schema;
pub mod search;
pub mod sessions;
pub mod telemetry;
pub mod traffic;
mod trips;
pub mod waitlist;
