CREATE TABLE IF NOT EXISTS admission_policies (
    version bigint PRIMARY KEY,
    body text NOT NULL,
    sent boolean NOT NULL DEFAULT false
);
ALTER TABLE admission_policies ADD COLUMN IF NOT EXISTS operation_id text;
CREATE UNIQUE INDEX IF NOT EXISTS admission_operation ON admission_policies(operation_id)
    WHERE operation_id IS NOT NULL;
