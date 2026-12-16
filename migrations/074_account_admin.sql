ALTER TABLE users ADD COLUMN kyc_level smallint NOT NULL DEFAULT 0 CHECK(kyc_level BETWEEN 0 AND 9);
UPDATE users SET kyc_level=1 WHERE kyc_status='APPROVED';

-- Reserve a separate directory for non-login identities. No user credentials or demo wallet.
CREATE SEQUENCE system_identity_seq START 2199023255552 MAXVALUE 4503599627370495;
CREATE TABLE system_identities(
    id bigint PRIMARY KEY DEFAULT nextval('system_identity_seq'),
    kind text NOT NULL CHECK(kind IN ('internal','insurance_fund','system')),
    purpose text NOT NULL,
    risk_group integer NOT NULL CHECK(risk_group>0),
    label text NOT NULL,
    opened_by bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE(kind,purpose,risk_group)
);
CREATE TABLE account_admin_changes(
    operator_id bigint NOT NULL,
    operation_id text NOT NULL,
    action text NOT NULL,
    target_id bigint NOT NULL,
    reason text NOT NULL,
    fingerprint bytea NOT NULL,
    result jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(operator_id,operation_id)
);
CREATE TABLE insurance_balance_log(
    id bigserial PRIMARY KEY,
    kind text NOT NULL,
    delta_atoms numeric NOT NULL,
    balance_atoms bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
LOCK TABLE insurance_fund IN SHARE ROW EXCLUSIVE MODE;
INSERT INTO insurance_balance_log(kind,delta_atoms,balance_atoms)
 SELECT 'opening',0,balance_atoms FROM insurance_fund;
CREATE FUNCTION log_insurance_balance() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO insurance_balance_log(kind,delta_atoms,balance_atoms)
      VALUES('batch',NEW.balance_atoms::numeric-OLD.balance_atoms,NEW.balance_atoms);
    RETURN NEW;
END
$$;
CREATE TRIGGER insurance_balance_change AFTER UPDATE OF balance_atoms ON insurance_fund
 FOR EACH ROW WHEN (NEW.balance_atoms IS DISTINCT FROM OLD.balance_atoms)
 EXECUTE FUNCTION log_insurance_balance();
