//! Read-only aggregates used by the authenticated query service.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_exact_signed_values_without_floating_point() {
        assert_eq!(decimal("-1"), "-0.00000001");
        assert_eq!(
            decimal("900719925474099300000000"),
            "9007199254740993.00000000"
        );
    }
}

/// Input is an integral SUM(bigint) rendered by PostgreSQL as text.
pub fn decimal(atoms: &str) -> String {
    let sign = if atoms.starts_with('-') { "-" } else { "" };
    let padded = format!("{:0>9}", atoms.trim_start_matches('-'));
    let (units, fraction) = padded.split_at(padded.len() - 8);
    format!("{sign}{units}.{fraction}")
}

/// The fill projection does not contain funding payments or historical equity.
pub const DAILY_FILLS: &str = "
    SELECT (created_at AT TIME ZONE 'UTC')::date::text, symbol,
        SUM(realized_pnl_atoms)::text, SUM(fee_atoms)::text
    FROM fills_readable
    WHERE user_id=$1 AND created_at >= $2 AND created_at < $3
    GROUP BY 1,2 ORDER BY 1,2";
