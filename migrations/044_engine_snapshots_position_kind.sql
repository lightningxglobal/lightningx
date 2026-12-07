-- 044: what an engine snapshot's journal position means.
--
-- 0 (the default, every row written before this column): the archive's
-- recorded position at snapshot time. Under sustained input the archive
-- runs ahead of or behind what the engine has applied, so a restart from
-- such a row skips or repeats orders; the engine never loads these rows.
-- 1: the end position of the last order frame the engine applied; the
-- only kind a restart resumes from.
ALTER TABLE engine_snapshots
    ADD COLUMN IF NOT EXISTS position_kind SMALLINT NOT NULL DEFAULT 0;
