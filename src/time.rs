//! Canonical wall-clock and civil-date helpers.
//!
//! Before this module, `now_ms()` was defined 13 times (two return
//! types), `civil_from_days` 6 times and `days_from_civil` 4 times
//! (two signatures). The copies had not drifted in behaviour yet;
//! this module is the one definition each of them now delegates to,
//! so they cannot. Local wrappers keep their historical signatures
//! (`u128` vs `u64` epoch-ms) until a caller is touched for another
//! reason — new code should call `now_ms()` here directly.

/// Milliseconds since the Unix epoch, `0` if the system clock is
/// set before the epoch. The canonical epoch-ms type is `u64`
/// (good until the year 2554 in milliseconds); `u128` call sites
/// are legacy and delegate to [`now_ms_u128`].
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// [`now_ms`] in the legacy `u128` shape some stored timestamps use.
pub fn now_ms_u128() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Days since 1970-01-01 to a civil `(year, month, day)`
/// (Howard Hinnant's algorithm). Exact for negative days too.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// Inverse of [`civil_from_days`]. `month` is 1-12, `day` 1-31;
/// callers parsing untrusted text validate the ranges first.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(20_619), (2026, 6, 15));
        // Leap day, and the century non-leap year 1900.
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
        assert_eq!(civil_from_days(days_from_civil(1900, 3, 1)), (1900, 3, 1));
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
    }

    #[test]
    fn civil_round_trips_across_eras() {
        // Every day in a 400-year era cycle would be 146k iterations;
        // stride 97 (coprime with week/month lengths) samples all
        // month/day shapes, plus both sides of the epoch.
        let mut days = -200_000;
        while days < 200_000 {
            let (y, m, d) = civil_from_days(days);
            assert!((1..=12).contains(&m), "month out of range at {days}");
            assert!((1..=31).contains(&d), "day out of range at {days}");
            assert_eq!(days_from_civil(y, m, d), days, "round trip at {days}");
            days += 97;
        }
    }

    #[test]
    fn now_ms_shapes_agree() {
        let before = now_ms_u128();
        let mid = now_ms();
        let after = now_ms_u128();
        assert!(before <= u128::from(mid) && u128::from(mid) <= after);
        // Sanity: after 2020-01-01, so a broken clock read fails loudly.
        assert!(mid > 1_577_836_800_000);
    }
}
