//! Small helpers for reading tunables from the environment, with bounds so a
//! typo fails at start-up instead of at the first request.

/// How many PostgreSQL connections the request handlers share, from
/// `DATABASE_POOL_SIZE`. It defaults to 12, which suits a small instance.
/// A larger host can raise it, but it must stay well under the database's own
/// `max_connections` once every replica and the migration task are counted.
///
/// Only the API server reads this. One-off commands and the publish-outbox
/// relay keep a fixed pool, so the relay's connection budget does not move.
pub fn database_pool_size() -> Result<u32, String> {
    match std::env::var("DATABASE_POOL_SIZE") {
        Ok(value) => parse_pool_size(Some(&value)),
        Err(std::env::VarError::NotPresent) => Ok(12),
        // A present-but-garbled value is a mistake worth stopping for, not one
        // to paper over with the default.
        Err(std::env::VarError::NotUnicode(_)) => Err(POOL_SIZE_ERROR.into()),
    }
}

const POOL_SIZE_ERROR: &str = "DATABASE_POOL_SIZE must be a whole number from 2 to 512";

fn parse_pool_size(value: Option<&str>) -> Result<u32, String> {
    let Some(value) = value else {
        return Ok(12);
    };
    match value.trim().parse::<u32>() {
        Ok(size) if (2..=512).contains(&size) => Ok(size),
        _ => Err(POOL_SIZE_ERROR.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::{database_pool_size, parse_pool_size};

    #[test]
    fn unset_is_the_small_default() {
        assert_eq!(parse_pool_size(None).unwrap(), 12);
    }

    #[test]
    fn a_larger_host_can_raise_it() {
        assert_eq!(parse_pool_size(Some("40")).unwrap(), 40);
        assert_eq!(parse_pool_size(Some(" 8 ")).unwrap(), 8);
        assert_eq!(parse_pool_size(Some("512")).unwrap(), 512);
    }

    #[test]
    fn a_pool_too_small_to_work_is_refused() {
        // One connection deadlocks against the separate migration/queue pool.
        for bad in ["0", "1", "513", "-4", "12.5", "abc", ""] {
            assert!(parse_pool_size(Some(bad)).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_garbled_value_is_refused_not_ignored() {
        use std::os::unix::ffi::OsStrExt;
        // SAFETY: single-threaded test; the var is removed before it returns.
        unsafe {
            std::env::set_var(
                "DATABASE_POOL_SIZE",
                std::ffi::OsStr::from_bytes(&[0x66, 0x80, 0x30]),
            );
        }
        let result = database_pool_size();
        unsafe { std::env::remove_var("DATABASE_POOL_SIZE") };
        assert!(result.is_err(), "non-UTF-8 should be rejected");
    }
}
