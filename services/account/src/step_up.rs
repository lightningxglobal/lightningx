use super::*;
use totp::Proof;

#[derive(Clone, Copy)]
pub enum Action {
    ChangePassword,
    RevokeSessions,
    Freeze,
    Unfreeze,
    ChangeEmail(bool),
    LinkGoogle,
    SetPassword,
    CreateKey,
    RevokeKey,
    Address,
    Phrase,
    ConfirmTotp(bool),
    DisableTotp,
    Regenerate,
    ResetPassword,
    AddPasskey,
    RemovePasskey,
}

impl Action {
    fn policy(self, enabled: bool, recovery: bool) -> (bool, Option<Proof>, Option<&'static str>) {
        use Action::*;
        use Proof::*;
        match self {
            ChangePassword | RevokeSessions | Freeze | LinkGoogle | Address | Phrase => {
                (true, Some(Current), None)
            }
            ChangeEmail(verified) => (true, Some(Current), verified.then_some("email_change")),
            Unfreeze => (true, Some(OrRecovery), Some("unfreeze")),
            CreateKey => (true, Some(Required), None),
            RevokeKey | Regenerate => (false, Some(Required), None),
            SetPassword | AddPasskey | RemovePasskey if enabled => (false, Some(Required), None),
            SetPassword => (false, None, Some("password_set")),
            AddPasskey => (false, None, Some("passkey_add")),
            RemovePasskey => (false, None, Some("passkey_remove")),
            ConfirmTotp(google) => (!google, Some(Pending), (!google).then_some("totp_confirm")),
            DisableTotp => (false, Some(OrRecovery), recovery.then_some("totp_disable")),
            ResetPassword => (false, Some(OrRecovery), None),
        }
    }

    // The caller holds the user lock. Login tickets, reset tokens and Google
    // reauthentication have their own binding checks before this step.
    pub async fn check(
        self,
        mut tx: Tx,
        uid: i64,
        password: Option<String>,
        code: &str,
        mail: &str,
    ) -> Result<Tx> {
        let enabled = matches!(
            self,
            Self::SetPassword | Self::AddPasskey | Self::RemovePasskey
        ) && totp::enabled(&mut tx, uid).await?;
        let (needs_password, factor, purpose) = self.policy(enabled, code.len() >= 10);
        if needs_password {
            tx = sessions::prove(tx, uid, password.ok_or(Failure::Unauthorized)?).await?;
        }
        if let Some(p) = purpose {
            tx = email::check(tx, uid, p, mail)
                .await
                .map_err(|e| match (self, e) {
                    (Self::Unfreeze, Failure::Input) => Failure::Unauthorized,
                    (_, e) => e,
                })?;
        }
        if let Some(proof) = factor {
            tx = totp::check(tx, uid, code, proof).await?;
        }
        if let Some(p) = purpose {
            email::consume(&mut tx, uid, p).await?;
        }
        Ok(tx)
    }
}

#[test]
fn no_recovery_or_mail_substitution_for_authenticator() {
    use Action::*;
    for action in [
        CreateKey,
        RevokeKey,
        Regenerate,
        AddPasskey,
        RemovePasskey,
        SetPassword,
    ] {
        assert!(matches!(
            action.policy(true, true),
            (_, Some(Proof::Required), None)
        ));
    }
    assert!(matches!(
        AddPasskey.policy(false, false),
        (_, None, Some("passkey_add"))
    ));
    assert!(matches!(
        DisableTotp.policy(true, true),
        (_, _, Some("totp_disable"))
    ));
}
