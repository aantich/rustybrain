-- Catalog IDs compare by their encoded bytes. Each column holds up to 255 bytes.
CREATE TABLE libraries (
    workspace_id VARBINARY(255) NOT NULL,
    library_id VARBINARY(255) NOT NULL,
    PRIMARY KEY (workspace_id, library_id)
) ENGINE=InnoDB;

CREATE TABLE library_grants (
    workspace_id VARBINARY(255) NOT NULL,
    library_id VARBINARY(255) NOT NULL,
    principal_id VARBINARY(255) NOT NULL,
    action VARBINARY(32) NOT NULL,
    PRIMARY KEY (workspace_id, library_id, principal_id, action),
    CONSTRAINT grant_action CHECK (action IN ('read_content', 'maintain_content', 'manage_access')),
    CONSTRAINT grant_library FOREIGN KEY (workspace_id, library_id)
        REFERENCES libraries (workspace_id, library_id)
) ENGINE=InnoDB;

CREATE TABLE sources (
    workspace_id VARBINARY(255) NOT NULL,
    library_id VARBINARY(255) NOT NULL,
    source_id VARBINARY(255) NOT NULL,
    PRIMARY KEY (workspace_id, library_id, source_id),
    CONSTRAINT source_library FOREIGN KEY (workspace_id, library_id)
        REFERENCES libraries (workspace_id, library_id)
) ENGINE=InnoDB;

CREATE TABLE source_revisions (
    workspace_id VARBINARY(255) NOT NULL,
    library_id VARBINARY(255) NOT NULL,
    source_id VARBINARY(255) NOT NULL,
    revision_id VARBINARY(255) NOT NULL,
    PRIMARY KEY (workspace_id, library_id, source_id, revision_id),
    CONSTRAINT revision_source FOREIGN KEY (workspace_id, library_id, source_id)
        REFERENCES sources (workspace_id, library_id, source_id)
) ENGINE=InnoDB;

CREATE TABLE representations (
    workspace_id VARBINARY(255) NOT NULL,
    library_id VARBINARY(255) NOT NULL,
    source_id VARBINARY(255) NOT NULL,
    revision_id VARBINARY(255) NOT NULL,
    representation_id VARBINARY(255) NOT NULL,
    manifest_sha256 VARBINARY(32) NOT NULL,
    package_relative_directory VARBINARY(1024) NOT NULL,
    PRIMARY KEY (workspace_id, library_id, source_id, revision_id, representation_id),
    CONSTRAINT representation_manifest_digest CHECK (OCTET_LENGTH(manifest_sha256) = 32),
    CONSTRAINT representation_revision FOREIGN KEY (workspace_id, library_id, source_id, revision_id)
        REFERENCES source_revisions (workspace_id, library_id, source_id, revision_id)
) ENGINE=InnoDB;

CREATE TABLE representation_anchors (
    workspace_id VARBINARY(255) NOT NULL,
    library_id VARBINARY(255) NOT NULL,
    source_id VARBINARY(255) NOT NULL,
    revision_id VARBINARY(255) NOT NULL,
    representation_id VARBINARY(255) NOT NULL,
    anchor_id BIGINT UNSIGNED NOT NULL,
    PRIMARY KEY (workspace_id, library_id, source_id, revision_id, representation_id, anchor_id),
    CONSTRAINT anchor_representation
        FOREIGN KEY (workspace_id, library_id, source_id, revision_id, representation_id)
        REFERENCES representations (workspace_id, library_id, source_id, revision_id, representation_id)
) ENGINE=InnoDB;

CREATE TABLE citation_bindings (
    citation_id VARBINARY(255) NOT NULL,
    workspace_id VARBINARY(255) NOT NULL,
    library_id VARBINARY(255) NOT NULL,
    source_id VARBINARY(255) NOT NULL,
    revision_id VARBINARY(255) NOT NULL,
    representation_id VARBINARY(255) NOT NULL,
    anchor_id BIGINT UNSIGNED NOT NULL,
    PRIMARY KEY (citation_id),
    CONSTRAINT citation_anchor
        FOREIGN KEY (workspace_id, library_id, source_id, revision_id, representation_id, anchor_id)
        REFERENCES representation_anchors (workspace_id, library_id, source_id, revision_id, representation_id, anchor_id)
) ENGINE=InnoDB;

CREATE TRIGGER citation_binding_immutable
    BEFORE UPDATE ON citation_bindings FOR EACH ROW
    SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'citation bindings are immutable';

CREATE TRIGGER representation_immutable
    BEFORE UPDATE ON representations FOR EACH ROW
    SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'representations are immutable';
