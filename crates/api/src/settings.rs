//! Small helpers for reading tunables from the environment, with bounds so a
//! typo fails at start-up instead of at the first request.

/// How many PostgreSQL connections the request handlers share, from
/// `DATABASE_POOL_SIZE`. It defaults to 12, which suits a small instance.
/// A larger host can raise it, but it must stay well under the database's own
/// `max_connections` once every replica and the migration task are counted.
pub fn database_pool_size() -> Result<u32, String> {
    parse_pool_size(std::env::var("DATABASE_POOL_SIZE").ok().as_deref())
}

fn parse_pool_size(value: Option<&str>) -> Result<u32, String> {
    let Some(value) = value else {
        return Ok(12);
    };
    match value.trim().parse::<u32>() {
        Ok(size) if (2..=512).contains(&size) => Ok(size),
        _ => Err("DATABASE_POOL_SIZE must be a whole number from 2 to 512".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::parse_pool_size;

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
}
