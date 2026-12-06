-- Existing revisions are pinned when first registered by the upgraded catalog,
-- using their already registered and verified representations.
ALTER TABLE source_revisions
    ADD COLUMN original_sha256 BINARY(32) NULL,
    ADD COLUMN original_byte_len BIGINT UNSIGNED NULL,
    ADD CONSTRAINT revision_original_identity CHECK (
        (original_sha256 IS NULL) = (original_byte_len IS NULL)
    );

DELIMITER //
CREATE TRIGGER source_revision_original_immutable
    BEFORE UPDATE ON source_revisions FOR EACH ROW
BEGIN
    IF OLD.original_sha256 IS NOT NULL
       AND NOT (OLD.original_sha256 <=> NEW.original_sha256
                AND OLD.original_byte_len <=> NEW.original_byte_len) THEN
        SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'source revision original identity is immutable';
    END IF;
END//
DELIMITER ;
