CREATE INDEX account_sessions_expiry ON account_sessions(expires_at);
CREATE INDEX account_email_code_expiry ON account_email_codes(expires_at);
CREATE INDEX account_pending_otp_expiry ON account_totp(pending_until) WHERE NOT enabled;
CREATE INDEX audit_log_time_brin ON audit_log USING brin(created_at);
