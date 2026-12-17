//! Legacy individual switches only prepare cases. INSURANCE_FUND_CONFIG enables
//! the complete flow, including automatic settlement, in both services.

pub const ACK_ENV: &str = "LIQUIDATOR_ADL_INCOMPLETE_OK";

/// `switches` are (name, is it on). Fails when any is on and the incomplete path is not acknowledged.
pub fn check(switches: &[(&str, bool)], acknowledged: bool) -> Result<(), String> {
    let on: Vec<&str> = switches.iter().filter(|(_, on)| *on).map(|(name, _)| *name).collect();
    if on.is_empty() || acknowledged {
        return Ok(());
    }
    Err(format!(
        "{} is on, but no insurance policy enables automatic ADL settlement: every case would expire \
         and freeze both accounts again and again. Turn the switch off; set {ACK_ENV}=1 only for tests that commit by hand",
        on.join(", ")
    ))
}

/// Reads the named switches (on when `1`) and `ACK_ENV` from the environment.
pub fn require_from_env(names: &[&str]) -> Result<(), String> {
    let switches: Vec<(&str, bool)> = names.iter().map(|name| (*name, std::env::var(name).as_deref() == Ok("1"))).collect();
    check(&switches, std::env::var(ACK_ENV).as_deref() == Ok("1"))
}

#[cfg(test)]
mod tests {
    use super::check;

    #[test]
    fn switches_off_start() {
        assert!(check(&[("A", false), ("B", false)], false).is_ok());
    }

    #[test]
    fn a_switch_on_without_acknowledgement_refuses_and_names_the_switch() {
        let error = check(&[("LIQUIDATOR_PREPARE_ADL", true), ("LIQUIDATOR_VALIDATE_ADL", false)], false).unwrap_err();
        assert!(error.contains("LIQUIDATOR_PREPARE_ADL") && !error.contains("LIQUIDATOR_VALIDATE_ADL"), "{error}");
    }

    #[test]
    fn acknowledgement_lets_the_tests_run() {
        assert!(check(&[("LIQUIDATOR_PREPARE_ADL", true)], true).is_ok());
    }
}
