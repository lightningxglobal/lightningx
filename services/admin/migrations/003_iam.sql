ALTER TABLE admin_operators ADD COLUMN IF NOT EXISTS allowed_sources text[] NOT NULL DEFAULT '{}';
CREATE OR REPLACE TRIGGER operator_revoke AFTER UPDATE OF enabled,password_hash,factor,allowed_sources
    ON admin_operators FOR EACH ROW EXECUTE FUNCTION admin_revoke_sessions();
CREATE TABLE IF NOT EXISTS admin_enrollments(
    name text PRIMARY KEY,
    factor bytea NOT NULL,
    expires_at timestamptz NOT NULL
);
