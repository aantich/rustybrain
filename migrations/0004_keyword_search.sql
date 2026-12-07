CREATE TABLE IF NOT EXISTS keyword_source_state (
    workspace_id VARBINARY(255) NOT NULL,
    library_id VARBINARY(255) NOT NULL,
    source_id VARBINARY(255) NOT NULL,
    generation BIGINT UNSIGNED NOT NULL DEFAULT 0,
    current_publication BIGINT UNSIGNED NULL,
    PRIMARY KEY (workspace_id, library_id, source_id),
    FOREIGN KEY (workspace_id, library_id, source_id)
        REFERENCES sources (workspace_id, library_id, source_id)
) ENGINE=InnoDB;

CREATE TABLE IF NOT EXISTS keyword_requests (
    id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
    workspace_id VARBINARY(255) NOT NULL,
    library_id VARBINARY(255) NOT NULL,
    source_id VARBINARY(255) NOT NULL,
    revision_id VARBINARY(255) NOT NULL,
    representation_id VARBINARY(255) NOT NULL,
    request_key VARBINARY(255) NOT NULL,
    requester_id VARBINARY(255) NOT NULL,
    profile TINYINT UNSIGNED NOT NULL,
    unicode_profile VARBINARY(32) NOT NULL,
    generation BIGINT UNSIGNED NOT NULL,
    expected_current BIGINT UNSIGNED NULL,
    fence BIGINT UNSIGNED NOT NULL DEFAULT 0,
    ready_fence BIGINT UNSIGNED NULL,
    UNIQUE (workspace_id, library_id, request_key),
    UNIQUE (id, workspace_id, library_id, source_id, revision_id, representation_id),
    UNIQUE (workspace_id, library_id, source_id, generation),
    FOREIGN KEY (workspace_id, library_id, source_id, revision_id, representation_id)
        REFERENCES representations (workspace_id, library_id, source_id, revision_id, representation_id)
) ENGINE=InnoDB;

CREATE TABLE IF NOT EXISTS keyword_attempts (
    request_id BIGINT UNSIGNED NOT NULL,
    fence BIGINT UNSIGNED NOT NULL,
    coverage_diagnostics JSON NULL,
    PRIMARY KEY (request_id, fence),
    FOREIGN KEY (request_id) REFERENCES keyword_requests (id)
) ENGINE=InnoDB;

CREATE TABLE IF NOT EXISTS keyword_passages (
    request_id BIGINT UNSIGNED NOT NULL,
    fence BIGINT UNSIGNED NOT NULL,
    passage_id BIGINT UNSIGNED NOT NULL,
    text TEXT CHARACTER SET utf8mb4 NOT NULL,
    segments JSON NOT NULL,
    PRIMARY KEY (request_id, fence, passage_id),
    FOREIGN KEY (request_id, fence) REFERENCES keyword_attempts (request_id, fence)
) ENGINE=InnoDB;

ALTER TABLE citation_bindings
    ADD UNIQUE INDEX IF NOT EXISTS keyword_citation_owner
        (citation_id, workspace_id, library_id, source_id, revision_id, representation_id, anchor_id);

CREATE TABLE IF NOT EXISTS keyword_anchor_citations (
    request_id BIGINT UNSIGNED NOT NULL,
    fence BIGINT UNSIGNED NOT NULL,
    anchor_id BIGINT UNSIGNED NOT NULL,
    citation_id VARBINARY(255) NOT NULL,
    workspace_id VARBINARY(255) NOT NULL,
    library_id VARBINARY(255) NOT NULL,
    source_id VARBINARY(255) NOT NULL,
    revision_id VARBINARY(255) NOT NULL,
    representation_id VARBINARY(255) NOT NULL,
    PRIMARY KEY (request_id, fence, anchor_id),
    UNIQUE (citation_id),
    FOREIGN KEY (request_id, fence) REFERENCES keyword_attempts (request_id, fence),
    CONSTRAINT keyword_citation_request_owner
        FOREIGN KEY (request_id, workspace_id, library_id, source_id, revision_id, representation_id)
        REFERENCES keyword_requests (id, workspace_id, library_id, source_id, revision_id, representation_id),
    CONSTRAINT keyword_citation_binding_owner
        FOREIGN KEY (citation_id, workspace_id, library_id, source_id, revision_id, representation_id, anchor_id)
        REFERENCES citation_bindings (citation_id, workspace_id, library_id, source_id, revision_id, representation_id, anchor_id)
) ENGINE=InnoDB;

CREATE TABLE IF NOT EXISTS keyword_occurrences (
    request_id BIGINT UNSIGNED NOT NULL,
    fence BIGINT UNSIGNED NOT NULL,
    passage_id BIGINT UNSIGNED NOT NULL,
    passage_start BIGINT UNSIGNED NOT NULL,
    passage_end BIGINT UNSIGNED NOT NULL,
    anchor_id BIGINT UNSIGNED NOT NULL,
    markdown_start BIGINT UNSIGNED NOT NULL,
    markdown_end BIGINT UNSIGNED NOT NULL,
    term_sha256 BINARY(32) NOT NULL,
    term VARBINARY(12288) NOT NULL,
    PRIMARY KEY (request_id, fence, passage_id, passage_start),
    KEY keyword_term_lookup (request_id, fence, term_sha256, passage_id),
    FOREIGN KEY (request_id, fence, passage_id)
        REFERENCES keyword_passages (request_id, fence, passage_id),
    FOREIGN KEY (request_id, fence, anchor_id)
        REFERENCES keyword_anchor_citations (request_id, fence, anchor_id),
    CHECK (passage_start < passage_end AND markdown_start < markdown_end)
) ENGINE=InnoDB;

CREATE TABLE IF NOT EXISTS keyword_publications (
    id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
    request_id BIGINT UNSIGNED NOT NULL,
    fence BIGINT UNSIGNED NOT NULL,
    UNIQUE (request_id),
    FOREIGN KEY (request_id, fence) REFERENCES keyword_attempts (request_id, fence)
) ENGINE=InnoDB;

CREATE OR REPLACE SQL SECURITY INVOKER VIEW readable_citation_bindings AS
SELECT c.*
FROM citation_bindings c
WHERE NOT EXISTS (
    SELECT 1 FROM keyword_anchor_citations a WHERE a.citation_id = c.citation_id
) OR EXISTS (
    SELECT 1 FROM keyword_anchor_citations a
    JOIN keyword_publications p ON p.request_id = a.request_id AND p.fence = a.fence
    WHERE a.citation_id = c.citation_id
);
