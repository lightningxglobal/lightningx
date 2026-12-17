CREATE TABLE account_service_controls(
 instance_id text PRIMARY KEY,
 mode text NOT NULL CHECK(mode IN ('RUNNING','DRAINING','MAINTENANCE')),
 version bigint NOT NULL DEFAULT 1,
 reason text NOT NULL DEFAULT '',
 updated_at timestamptz NOT NULL DEFAULT now(),
 updated_by bigint
);
