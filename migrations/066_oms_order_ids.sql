-- Inclusive low 56 bits of the last committed reservation, including unused IDs.
CREATE TABLE oms_order_ids (
    oms_id smallint PRIMARY KEY CHECK (oms_id BETWEEN 0 AND 127),
    reserved_through bigint NOT NULL CHECK (reserved_through BETWEEN 1 AND 72057594037927935)
);
