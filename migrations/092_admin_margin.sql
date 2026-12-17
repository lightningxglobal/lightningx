-- Historical actions have no reliable leg. Keep them queryable without guessing.
ALTER TABLE oms_admin_actions ADD COLUMN IF NOT EXISTS margin_mode text
    CHECK (margin_mode IN ('cross', 'isolated'));
