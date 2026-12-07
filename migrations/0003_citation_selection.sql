ALTER TABLE citation_bindings
    ADD COLUMN IF NOT EXISTS selection_start BIGINT UNSIGNED NULL,
    ADD COLUMN IF NOT EXISTS selection_end BIGINT UNSIGNED NULL,
    ADD CONSTRAINT IF NOT EXISTS citation_selection_range CHECK (
        (selection_start IS NULL AND selection_end IS NULL)
        OR (selection_start IS NOT NULL AND selection_end IS NOT NULL
            AND selection_start < selection_end)
    );
