pub mod http;
pub mod reservation;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");
pub mod availability;
pub mod events;
pub mod payments;
pub mod sessions;
