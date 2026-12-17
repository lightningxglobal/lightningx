-- Admin identities and sessions are separate from exchange customers.
CREATE TABLE IF NOT EXISTS admin_roles (
    name text PRIMARY KEY,
    grants jsonb NOT NULL,
    note text NOT NULL DEFAULT '',
    builtin boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE IF NOT EXISTS admin_operators (
    name text PRIMARY KEY,
    password_hash text NOT NULL,
    factor bytea NOT NULL,
    last_step bigint NOT NULL DEFAULT -1,
    enabled boolean NOT NULL DEFAULT true,
    note text NOT NULL DEFAULT '',
    created_at timestamptz NOT NULL DEFAULT now(),
    last_active_at timestamptz,
    attempts integer NOT NULL DEFAULT 0,
    window_start timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE IF NOT EXISTS admin_memberships (
    operator text REFERENCES admin_operators(name),
    role text REFERENCES admin_roles(name),
    PRIMARY KEY(operator, role)
);
CREATE TABLE IF NOT EXISTS admin_sessions (
    token_hash bytea PRIMARY KEY,
    operator text NOT NULL REFERENCES admin_operators(name),
    expires_at timestamptz NOT NULL
);
CREATE INDEX IF NOT EXISTS admin_sessions_operator ON admin_sessions(operator);
CREATE INDEX IF NOT EXISTS admin_sessions_expires ON admin_sessions(expires_at);

-- A re-enabled operator must never inherit a previous browser session.
CREATE OR REPLACE FUNCTION admin_revoke_sessions() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_TABLE_NAME = 'admin_roles' THEN
        DELETE FROM admin_sessions WHERE operator IN
            (SELECT operator FROM admin_memberships WHERE role=OLD.name);
    ELSIF TG_TABLE_NAME = 'admin_memberships' THEN
        DELETE FROM admin_sessions WHERE operator IN (OLD.operator, NEW.operator);
    ELSE
        DELETE FROM admin_sessions WHERE operator=OLD.name;
    END IF;
    RETURN NULL;
END $$;
CREATE OR REPLACE TRIGGER operator_revoke AFTER UPDATE OF enabled,password_hash,factor
    ON admin_operators FOR EACH ROW EXECUTE FUNCTION admin_revoke_sessions();
CREATE OR REPLACE TRIGGER membership_revoke AFTER INSERT OR UPDATE OR DELETE
    ON admin_memberships FOR EACH ROW EXECUTE FUNCTION admin_revoke_sessions();
CREATE OR REPLACE TRIGGER role_revoke AFTER UPDATE OF grants
    ON admin_roles FOR EACH ROW EXECUTE FUNCTION admin_revoke_sessions();
