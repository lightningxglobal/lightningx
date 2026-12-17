CREATE INDEX account_failed_login_window ON audit_log(actor_user_id,created_at DESC) WHERE action='login_failed';
