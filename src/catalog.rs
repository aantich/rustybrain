use crate::package::{self, LoadedEvidencePackage, NativeResolvers};
use crate::{
    ArtifactId, Caller, CitationEvidence, CitationEvidenceError, CitationId, DocxParagraphByteSpan,
    DocxTextLocator, EvidenceLocation, EvidencePrecision, EvidenceReadLimits, FragmentSource,
    IntakeError, LibraryAction, LibraryId, MarkdownByteSpan, NativeEvidenceResolver,
    PackageManifest, ParseContext, PrincipalId, ResolvedEvidence, RevisionId, SourceByteSpan,
    SourceId, SourceRevision, WorkspaceId,
};
use sha2::{Digest, Sha256};
use sqlx::{Executor, MySql, MySqlPool, QueryBuilder, Transaction};
use std::{
    error::Error,
    fmt, io,
    path::{Component, Path, PathBuf},
    sync::Arc,
};
pub(crate) mod keyword;

#[cfg(test)]
mod tests;

// Hosts can set per-call limits through the rich API. The legacy wrapper
// applies these defaults only to native v2 evidence.
const LEGACY_NATIVE_LIMITS: EvidenceReadLimits = EvidenceReadLimits {
    max_total_bytes: 64 * 1024 * 1024,
    max_output_bytes: 8 * 1024 * 1024,
    max_buffered_text_bytes: 8 * 1024 * 1024,
};

/// A processed interpretation of a captured source revision.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct RepresentationId(pub String);

/// A location scoped to one representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct AnchorId(pub u64);

/// A source-backed selection in the sealed Markdown for one anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CitationSelection {
    pub anchor_id: AnchorId,
    pub markdown: MarkdownByteSpan,
}

/// Public failures from a catalog operation.
#[derive(Debug)]
pub enum CatalogError {
    Unavailable,
    InvalidBinding,
    CitationAlreadyExists,
    Storage(Box<dyn std::error::Error + Send + Sync>),
}

impl fmt::Display for CatalogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => formatter.write_str("requested evidence is unavailable"),
            Self::InvalidBinding => formatter.write_str("invalid citation binding"),
            Self::CitationAlreadyExists => formatter.write_str("citation ID already exists"),
            Self::Storage(_) => formatter.write_str("catalog storage failed"),
        }
    }
}

impl Error for CatalogError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

/// Library ownership, grants, and citation bindings backed by MariaDB.
pub struct MariaDbCatalog {
    pool: MySqlPool,
    package_root: PathBuf,
    native_resolvers: Arc<NativeResolvers>,
}

/// A package whose manifest and seal have been verified under the package root.
pub struct VerifiedPackage {
    workspace_id: WorkspaceId,
    revision: SourceRevision,
    representation_id: RepresentationId,
    relative_directory: PathBuf,
    manifest_sha256: [u8; 32],
    anchor_ids: Vec<AnchorId>,
}

impl VerifiedPackage {
    pub(crate) fn new(
        manifest: PackageManifest,
        relative_directory: PathBuf,
        manifest_sha256: [u8; 32],
    ) -> Self {
        Self {
            workspace_id: manifest.workspace_id,
            revision: manifest.revision,
            representation_id: manifest.representation_id,
            relative_directory,
            manifest_sha256,
            anchor_ids: manifest
                .anchors
                .into_iter()
                .map(|anchor| anchor.id)
                .collect(),
        }
    }

    pub fn anchor_ids(&self) -> &[AnchorId] {
        &self.anchor_ids
    }

    pub(crate) fn from_v2(
        manifest: crate::PackageManifestV2,
        relative_directory: PathBuf,
        manifest_sha256: [u8; 32],
    ) -> Self {
        Self {
            workspace_id: manifest.workspace_id,
            revision: manifest.revision,
            representation_id: manifest.representation_id,
            relative_directory,
            manifest_sha256,
            anchor_ids: manifest
                .anchors
                .into_iter()
                .map(|anchor| anchor.id)
                .collect(),
        }
    }
}

/// The workspace that owns a library.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct LibraryRecord {
    workspace_id: WorkspaceId,
    library_id: LibraryId,
}

/// One permission in a library. The four fields form the uniqueness key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct LibraryGrant {
    workspace_id: WorkspaceId,
    library_id: LibraryId,
    principal_id: PrincipalId,
    action: LibraryAction,
}

/// The immutable target of a catalog-unique citation ID.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CitationBinding {
    citation_id: CitationId,
    workspace_id: WorkspaceId,
    library_id: LibraryId,
    source_id: SourceId,
    revision_id: RevisionId,
    representation_id: RepresentationId,
    anchor_id: AnchorId,
    selection: Option<MarkdownByteSpan>,
}

impl MariaDbCatalog {
    /// Opens a catalog with the Rustybrain migrations already applied.
    /// The host configures the pool and its transport.
    pub async fn open(pool: MySqlPool, package_root: &Path) -> Result<Self, CatalogError> {
        let package_root = tokio::fs::canonicalize(package_root)
            .await
            .map_err(storage)?;
        if !tokio::fs::metadata(&package_root)
            .await
            .map_err(storage)?
            .is_dir()
        {
            return Err(storage(io::Error::new(
                io::ErrorKind::InvalidInput,
                "package root must be a directory",
            )));
        }
        let mut native_resolvers = NativeResolvers::default();
        native_resolvers
            .register(Arc::new(package::SourceTextResolver))
            .map_err(storage)?;
        native_resolvers
            .register(Arc::new(package::DocxParagraphResolver))
            .map_err(storage)?;
        Ok(Self {
            pool,
            package_root,
            native_resolvers: Arc::new(native_resolvers),
        })
    }

    /// Registers a format's versioned native locator decoder and reader.
    pub fn register_evidence_resolver(
        &mut self,
        resolver: Arc<dyn NativeEvidenceResolver>,
    ) -> Result<(), IntakeError> {
        Arc::make_mut(&mut self.native_resolvers).register(resolver)
    }

    /// Creates a library and grants its owner all three actions atomically.
    /// The host establishes the owner's workspace authority before calling.
    pub async fn create_library(
        &self,
        owner: &Caller,
        library: &LibraryId,
    ) -> Result<(), CatalogError> {
        validate_ids(&[&owner.workspace_id.0, &owner.principal_id.0, &library.0])?;
        let record = LibraryRecord {
            workspace_id: owner.workspace_id.clone(),
            library_id: library.clone(),
        };
        let mut transaction = self.pool.begin().await.map_err(storage)?;
        sqlx::query("INSERT INTO libraries (workspace_id, library_id) VALUES (?, ?)")
            .bind(record.workspace_id.0.as_bytes())
            .bind(record.library_id.0.as_bytes())
            .execute(&mut *transaction)
            .await
            .map_err(storage)?;
        for action in [
            LibraryAction::ReadContent,
            LibraryAction::MaintainContent,
            LibraryAction::ManageAccess,
        ] {
            insert_grant(
                &mut transaction,
                &LibraryGrant::new(owner, library, &owner.principal_id, action),
            )
            .await?;
        }
        transaction.commit().await.map_err(storage)
    }

    pub async fn grant_action(
        &self,
        caller: &Caller,
        library: &LibraryId,
        principal: &PrincipalId,
        action: LibraryAction,
    ) -> Result<(), CatalogError> {
        let mut transaction = self.pool.begin().await.map_err(storage)?;
        require_action(
            &mut transaction,
            caller,
            library,
            LibraryAction::ManageAccess,
        )
        .await?;
        validate_ids(&[&principal.0])?;
        insert_grant(
            &mut transaction,
            &LibraryGrant::new(caller, library, principal, action),
        )
        .await?;
        transaction.commit().await.map_err(storage)
    }

    pub async fn revoke_action(
        &self,
        caller: &Caller,
        library: &LibraryId,
        principal: &PrincipalId,
        action: LibraryAction,
    ) -> Result<(), CatalogError> {
        let mut transaction = self.pool.begin().await.map_err(storage)?;
        require_action(
            &mut transaction,
            caller,
            library,
            LibraryAction::ManageAccess,
        )
        .await?;
        let grant = LibraryGrant::new(caller, library, principal, action);
        sqlx::query(
            "DELETE FROM library_grants
                     WHERE workspace_id = ? AND library_id = ? AND principal_id = ? AND action = ?",
        )
        .bind(grant.workspace_id.0.as_bytes())
        .bind(grant.library_id.0.as_bytes())
        .bind(grant.principal_id.0.as_bytes())
        .bind(action_bytes(grant.action))
        .execute(&mut *transaction)
        .await
        .map_err(storage)?;
        transaction.commit().await.map_err(storage)
    }

    /// Registers a verified representation and its complete anchor membership
    /// in one transaction. The representation is immutable once registered.
    pub async fn register_package(
        &self,
        caller: &Caller,
        package: &VerifiedPackage,
    ) -> Result<(), CatalogError> {
        self.register_package_checked(caller, package, || Ok(()))
            .await
    }

    async fn register_package_checked(
        &self,
        caller: &Caller,
        package: &VerifiedPackage,
        check_cancelled: impl Fn() -> Result<(), CatalogError>,
    ) -> Result<(), CatalogError> {
        if caller.workspace_id != package.workspace_id {
            return Err(CatalogError::Unavailable);
        }
        let revision = &package.revision;
        validate_ids(&[
            &revision.source_id.0,
            &revision.revision_id.0,
            &package.representation_id.0,
        ])?;
        let relative_directory = package
            .relative_directory
            .to_str()
            .filter(|path| path.len() <= 1024)
            .ok_or(CatalogError::InvalidBinding)?;
        check_cancelled()?;
        self.check_maintainer(caller, &revision.library_id).await?;
        check_cancelled()?;
        self.read_manifest(relative_directory, &package.manifest_sha256)
            .await?;
        check_cancelled()?;
        self.verify_legacy_revision(package, &check_cancelled)
            .await?;
        check_cancelled()?;

        let mut transaction = self.pool.begin().await.map_err(storage)?;
        require_action(
            &mut transaction,
            caller,
            &revision.library_id,
            LibraryAction::MaintainContent,
        )
        .await?;
        check_cancelled()?;
        let workspace = caller.workspace_id.0.as_bytes();
        let library = revision.library_id.0.as_bytes();
        let source = revision.source_id.0.as_bytes();
        let revision_id = revision.revision_id.0.as_bytes();
        let representation = package.representation_id.0.as_bytes();
        sqlx::query(
            "INSERT INTO sources (workspace_id, library_id, source_id) VALUES (?, ?, ?)
                     ON DUPLICATE KEY UPDATE source_id = VALUES(source_id)",
        )
        .bind(workspace)
        .bind(library)
        .bind(source)
        .execute(&mut *transaction)
        .await
        .map_err(storage)?;
        sqlx::query(
            "INSERT INTO source_revisions
                 (workspace_id, library_id, source_id, revision_id, original_sha256, original_byte_len)
             VALUES (?, ?, ?, ?, ?, ?)
             ON DUPLICATE KEY UPDATE
                 original_sha256 = COALESCE(original_sha256, VALUES(original_sha256)),
                 original_byte_len = COALESCE(original_byte_len, VALUES(original_byte_len))",
        )
        .bind(workspace)
        .bind(library)
        .bind(source)
        .bind(revision_id)
        .bind(revision.sha256.as_slice())
        .bind(revision.byte_len)
        .execute(&mut *transaction)
        .await
        .map_err(storage)?;
        let (sha256, byte_len): (Vec<u8>, u64) = sqlx::query_as(
            "SELECT original_sha256, original_byte_len FROM source_revisions
             WHERE workspace_id = ? AND library_id = ? AND source_id = ? AND revision_id = ?
             FOR UPDATE",
        )
        .bind(workspace)
        .bind(library)
        .bind(source)
        .bind(revision_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(storage)?;
        if sha256 != revision.sha256 || byte_len != revision.byte_len {
            return Err(CatalogError::InvalidBinding);
        }
        let inserted = sqlx::query(
            "INSERT INTO representations
                     (workspace_id, library_id, source_id, revision_id, representation_id,
                      manifest_sha256, package_relative_directory)
                     VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(workspace)
        .bind(library)
        .bind(source)
        .bind(revision_id)
        .bind(representation)
        .bind(package.manifest_sha256.as_slice())
        .bind(relative_directory.as_bytes())
        .execute(&mut *transaction)
        .await;
        if let Err(error) = inserted {
            if let sqlx::Error::Database(database) = &error
                && database.is_unique_violation()
            {
                // An interrupted import may already have registered this
                // exact package. The original transaction also wrote its anchors.
                let existing: (Vec<u8>, Vec<u8>) = sqlx::query_as(
                    "SELECT manifest_sha256, package_relative_directory FROM representations
                     WHERE workspace_id = ? AND library_id = ? AND source_id = ?
                       AND revision_id = ? AND representation_id = ? FOR UPDATE",
                )
                .bind(workspace)
                .bind(library)
                .bind(source)
                .bind(revision_id)
                .bind(representation)
                .fetch_one(&mut *transaction)
                .await
                .map_err(storage)?;
                if existing.0 == package.manifest_sha256
                    && existing.1 == relative_directory.as_bytes()
                {
                    check_cancelled()?;
                    return transaction.commit().await.map_err(storage);
                }
            }
            return Err(registration_error(error));
        }
        for batch in package.anchor_ids.chunks(256) {
            check_cancelled()?;
            let mut query = QueryBuilder::<MySql>::new(
                "INSERT INTO representation_anchors
                 (workspace_id, library_id, source_id, revision_id, representation_id, anchor_id) ",
            );
            query.push_values(batch, |mut row, anchor| {
                row.push_bind(workspace)
                    .push_bind(library)
                    .push_bind(source)
                    .push_bind(revision_id)
                    .push_bind(representation)
                    .push_bind(anchor.0);
            });
            query
                .build()
                .execute(&mut *transaction)
                .await
                .map_err(registration_error)?;
        }
        check_cancelled()?;
        transaction.commit().await.map_err(storage)
    }

    // Only migration-0001 revisions need this check. Every registration made
    // by the upgraded catalog pins the identity before inserting representations.
    async fn verify_legacy_revision(
        &self,
        package: &VerifiedPackage,
        check_cancelled: impl Fn() -> Result<(), CatalogError>,
    ) -> Result<(), CatalogError> {
        let revision = &package.revision;
        let registered: Vec<(Vec<u8>, Vec<u8>, Vec<u8>)> = sqlx::query_as(
            "SELECT p.representation_id, p.package_relative_directory, p.manifest_sha256
             FROM source_revisions s
             JOIN representations p USING (workspace_id, library_id, source_id, revision_id)
             WHERE s.workspace_id = ? AND s.library_id = ? AND s.source_id = ?
               AND s.revision_id = ? AND s.original_sha256 IS NULL",
        )
        .bind(package.workspace_id.0.as_bytes())
        .bind(revision.library_id.0.as_bytes())
        .bind(revision.source_id.0.as_bytes())
        .bind(revision.revision_id.0.as_bytes())
        .fetch_all(&self.pool)
        .await
        .map_err(storage)?;
        for (representation, directory, digest) in registered {
            check_cancelled()?;
            let directory = String::from_utf8(directory).map_err(storage)?;
            let root = self.package_root.clone();
            let (previous, _, _) = tokio::task::spawn_blocking(move || {
                crate::package::read_package(&root, Path::new(&directory), &digest)
            })
            .await
            .map_err(storage)??;
            if previous.workspace_id != package.workspace_id
                || previous.revision.library_id != revision.library_id
                || previous.revision.source_id != revision.source_id
                || previous.revision.revision_id != revision.revision_id
                || previous.representation_id.0.as_bytes() != representation
                || previous.revision.sha256 != revision.sha256
                || previous.revision.byte_len != revision.byte_len
            {
                return Err(CatalogError::InvalidBinding);
            }
        }
        Ok(())
    }

    async fn check_maintainer(
        &self,
        caller: &Caller,
        library: &LibraryId,
    ) -> Result<(), CatalogError> {
        let granted: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM library_grants
             WHERE workspace_id = ? AND library_id = ? AND principal_id = ? AND action = ?",
        )
        .bind(caller.workspace_id.0.as_bytes())
        .bind(library.0.as_bytes())
        .bind(caller.principal_id.0.as_bytes())
        .bind(action_bytes(LibraryAction::MaintainContent))
        .fetch_optional(&self.pool)
        .await
        .map_err(storage)?;
        granted.map(|_| ()).ok_or(CatalogError::Unavailable)
    }

    /// Captures the supplied original and installs its sealed representation.
    /// The package directory is relative to this catalog's configured root.
    /// Cancellation can abort registration until the transaction starts committing.
    /// If registration is interrupted after installation, an identical retry
    /// reuses the directory. Use a fresh directory for a corrected artifact.
    /// Keep the original directory until its catalog references are known.
    pub async fn import_package(
        &self,
        caller: &Caller,
        revision: &SourceRevision,
        representation: &RepresentationId,
        relative_directory: &Path,
        original: &[u8],
        context: &ParseContext<'_>,
    ) -> Result<VerifiedPackage, CatalogError> {
        self.check_maintainer(caller, &revision.library_id).await?;
        validate_ids(&[
            &revision.source_id.0,
            &revision.revision_id.0,
            &representation.0,
        ])?;
        let relative_directory = crate::package::scoped_package_path(
            &self.package_root,
            &caller.workspace_id,
            &revision.library_id,
            relative_directory,
        )?;
        let package = crate::package::write_package(
            &self.package_root,
            &relative_directory,
            &caller.workspace_id,
            revision,
            representation,
            original,
            context,
        )?;
        self.register_package_checked(caller, &package, || {
            context.check_cancelled().map_err(storage)
        })
        .await?;
        Ok(package)
    }

    /// Issues a new citation for an anchor in a registered representation.
    pub async fn issue_citation(
        &self,
        caller: &Caller,
        library: &LibraryId,
        source: &SourceId,
        revision: &RevisionId,
        representation: &RepresentationId,
        anchor: AnchorId,
    ) -> Result<CitationId, CatalogError> {
        self.issue_citation_binding(
            caller,
            library,
            source,
            revision,
            representation,
            (anchor, None),
        )
        .await
    }

    /// Issues a citation whose Markdown selection is fixed at issuance.
    pub async fn issue_citation_for_selection(
        &self,
        caller: &Caller,
        library: &LibraryId,
        source: &SourceId,
        revision: &RevisionId,
        representation: &RepresentationId,
        selection: CitationSelection,
    ) -> Result<CitationId, CatalogError> {
        self.issue_citation_binding(
            caller,
            library,
            source,
            revision,
            representation,
            (selection.anchor_id, Some(selection.markdown)),
        )
        .await
    }

    async fn issue_citation_binding(
        &self,
        caller: &Caller,
        library: &LibraryId,
        source: &SourceId,
        revision: &RevisionId,
        representation: &RepresentationId,
        (anchor, selection): (AnchorId, Option<MarkdownByteSpan>),
    ) -> Result<CitationId, CatalogError> {
        let mut binding = CitationBinding {
            citation_id: CitationId(String::new()),
            workspace_id: caller.workspace_id.clone(),
            library_id: library.clone(),
            source_id: source.clone(),
            revision_id: revision.clone(),
            representation_id: representation.clone(),
            anchor_id: anchor,
            selection,
        };
        let verified_location = if binding.selection.is_some() {
            self.check_maintainer(caller, library).await?;
            validate_ids(&[&source.0, &revision.0, &representation.0])?;
            Some(self.verify_binding_selection(&binding).await?)
        } else {
            None
        };

        let mut transaction = self.pool.begin().await.map_err(storage)?;
        require_action(
            &mut transaction,
            caller,
            library,
            LibraryAction::MaintainContent,
        )
        .await?;
        validate_ids(&[&source.0, &revision.0, &representation.0])?;
        if let Some(verified_location) = verified_location
            && binding.anchor_package(&mut *transaction).await? != verified_location
        {
            return Err(CatalogError::InvalidBinding);
        }
        binding.insert(&mut transaction).await?;
        transaction.commit().await.map_err(storage)?;
        Ok(binding.citation_id)
    }

    /// Saves a source-backed selection of an already readable citation.
    pub async fn save_citation_selection(
        &self,
        caller: &Caller,
        library: &LibraryId,
        citation: &CitationId,
        selection: MarkdownByteSpan,
    ) -> Result<CitationId, CatalogError> {
        let (original, verified) = self
            .prepare_citation_save(caller, library, citation, selection)
            .await?;
        self.commit_citation_save(caller, original, selection, verified)
            .await
    }

    async fn prepare_citation_save(
        &self,
        caller: &Caller,
        library: &LibraryId,
        citation: &CitationId,
        selection: MarkdownByteSpan,
    ) -> Result<(CitationBinding, (String, Vec<u8>)), CatalogError> {
        let (original, _, _) = lookup_citation(&self.pool, caller, library, citation).await?;
        if original
            .selection
            .is_some_and(|saved| !saved.contains(selection))
        {
            return Err(CatalogError::InvalidBinding);
        }
        let binding = CitationBinding {
            selection: Some(selection),
            ..original.clone()
        };
        let verified = self.verify_binding_selection(&binding).await?;
        Ok((original, verified))
    }

    async fn commit_citation_save(
        &self,
        caller: &Caller,
        original: CitationBinding,
        selection: MarkdownByteSpan,
        verified: (String, Vec<u8>),
    ) -> Result<CitationId, CatalogError> {
        let library = &original.library_id;
        let citation = &original.citation_id;
        let mut transaction = self.pool.begin().await.map_err(storage)?;
        require_action(
            &mut transaction,
            caller,
            library,
            LibraryAction::ReadContent,
        )
        .await?;
        let (current, directory, digest) =
            lookup_citation(&mut *transaction, caller, library, citation).await?;
        if current != original || (directory, digest) != verified {
            return Err(CatalogError::InvalidBinding);
        }
        let mut binding = CitationBinding {
            selection: Some(selection),
            ..original
        };
        binding.insert(&mut transaction).await?;
        transaction.commit().await.map_err(storage)?;
        Ok(binding.citation_id)
    }

    async fn verify_binding_selection(
        &self,
        binding: &CitationBinding,
    ) -> Result<(String, Vec<u8>), CatalogError> {
        let selection = binding.selection.ok_or(CatalogError::InvalidBinding)?;
        let (directory, digest) = binding.anchor_package(&self.pool).await?;
        let root = self.package_root.clone();
        let binding = binding.clone();
        let path = directory.clone();
        let expected_digest = digest.clone();
        tokio::task::spawn_blocking(move || {
            let mut remaining = LEGACY_NATIVE_LIMITS.max_total_bytes;
            let package = package::load_evidence_package(
                &root,
                Path::new(&path),
                &expected_digest,
                &mut remaining,
            )?;
            let (workspace, revision, representation) = package.owner();
            if workspace != &binding.workspace_id
                || revision.library_id != binding.library_id
                || revision.source_id != binding.source_id
                || revision.revision_id != binding.revision_id
                || representation != &binding.representation_id
            {
                return Err(CatalogError::InvalidBinding);
            }
            match package {
                LoadedEvidencePackage::V1(manifest, markdown, _) => {
                    package::validate_citation_selection(
                        &manifest,
                        &markdown,
                        binding.anchor_id,
                        selection,
                    )
                }
                LoadedEvidencePackage::V2(manifest, markdown, _) => {
                    package::validate_selection(&manifest, &markdown, binding.anchor_id, selection)
                }
            }
        })
        .await
        .map_err(storage)??;
        Ok((directory, digest))
    }

    /// Opens the anchor's verified manifest after checking citation ownership
    /// and the caller's current read grant.
    pub async fn read_citation_manifest(
        &self,
        caller: &Caller,
        library: &LibraryId,
        citation: &CitationId,
    ) -> Result<(AnchorId, Vec<u8>), CatalogError> {
        self.read_authorized(
            caller,
            library,
            citation,
            async |anchor, directory, digest, _| {
                Ok((anchor, self.read_manifest(&directory, &digest).await?))
            },
        )
        .await
    }

    /// Opens the original bytes for a whole anchor or a Markdown selection.
    /// A selection that covers only generated syntax returns an empty list.
    pub async fn open_evidence(
        &self,
        caller: &Caller,
        library: &LibraryId,
        citation: &CitationId,
        selection: Option<MarkdownByteSpan>,
    ) -> Result<Vec<(FragmentSource, Vec<u8>)>, CatalogError> {
        self.resolve_evidence(caller, library, citation, selection)
            .await?
            .into_iter()
            .map(|evidence| match evidence.location {
                EvidenceLocation::SourceBytes(source) => Ok((source, evidence.bytes)),
                EvidenceLocation::DocxText(_) => Err(unsupported_legacy()),
            })
            .collect()
    }

    /// Resolves a citation in selection order after checking the current grant.
    /// Generated Markdown syntax contributes no evidence.
    pub async fn resolve_evidence(
        &self,
        caller: &Caller,
        library: &LibraryId,
        citation: &CitationId,
        selection: Option<MarkdownByteSpan>,
    ) -> Result<Vec<ResolvedEvidence>, CatalogError> {
        let root = self.package_root.clone();
        let workspace = caller.workspace_id.clone();
        let owner_library = library.clone();
        let resolvers = Arc::clone(&self.native_resolvers);
        self.read_authorized(
            caller,
            library,
            citation,
            async move |anchor, directory, digest, saved| {
                tokio::task::spawn_blocking(move || {
                    let selection = effective_selection(saved, selection)?;
                    let mut remaining = LEGACY_NATIVE_LIMITS.max_total_bytes;
                    let package = package::load_legacy_evidence_package(
                        &root,
                        Path::new(&directory),
                        &digest,
                        &mut remaining,
                    )?;
                    let (package_workspace, revision, _) = package.owner();
                    if revision.library_id != owner_library || package_workspace != &workspace {
                        return Err(CatalogError::Unavailable);
                    }
                    match package {
                        LoadedEvidencePackage::V1(manifest, markdown, original) => Ok(
                            package::select(&manifest, &markdown, &original, anchor, selection)?
                                .into_iter()
                                .map(|(source, bytes)| ResolvedEvidence {
                                    location: EvidenceLocation::SourceBytes(source),
                                    bytes,
                                })
                                .collect(),
                        ),
                        LoadedEvidencePackage::V2(manifest, markdown, directory) => {
                            let evidence = package::resolve_native(
                                &directory,
                                &manifest,
                                &markdown,
                                anchor,
                                selection,
                                EvidenceReadLimits {
                                    max_total_bytes: remaining,
                                    ..LEGACY_NATIVE_LIMITS
                                },
                                &resolvers,
                            )
                            .map_err(|error| match error {
                                CitationEvidenceError::Catalog(error) => error,
                                CitationEvidenceError::UnsupportedLocator { .. } => {
                                    unsupported_legacy()
                                }
                            })?;
                            legacy_evidence(evidence, manifest.revision.byte_len)
                        }
                    }
                })
                .await
                .map_err(storage)?
            },
        )
        .await
    }

    /// Resolves a citation with its Markdown ranges, mapping precision and
    /// unmapped gaps, within the host's per-lookup limits.
    pub async fn resolve_citation_evidence(
        &self,
        caller: &Caller,
        library: &LibraryId,
        citation: &CitationId,
        selection: Option<MarkdownByteSpan>,
        limits: &EvidenceReadLimits,
    ) -> Result<CitationEvidence, CitationEvidenceError> {
        let root = self.package_root.clone();
        let workspace = caller.workspace_id.clone();
        let owner_library = library.clone();
        let limits = *limits;
        let resolvers = Arc::clone(&self.native_resolvers);
        self.read_authorized(
            caller,
            library,
            citation,
            async move |anchor, directory, digest, saved| {
                tokio::task::spawn_blocking(move || {
                    let selection = effective_selection(saved, selection)?;
                    let mut remaining = limits.max_total_bytes;
                    let package = package::load_evidence_package(
                        &root,
                        Path::new(&directory),
                        &digest,
                        &mut remaining,
                    )?;
                    let (package_workspace, revision, _) = package.owner();
                    if revision.library_id != owner_library || package_workspace != &workspace {
                        return Err(CatalogError::Unavailable.into());
                    }
                    match package {
                        LoadedEvidencePackage::V1(manifest, markdown, original) => {
                            package::select_v1_rich(
                                &manifest, &markdown, &original, anchor, selection, &limits,
                                remaining,
                            )
                            .map_err(CitationEvidenceError::from)
                        }
                        LoadedEvidencePackage::V2(manifest, markdown, directory) => {
                            package::resolve_native(
                                &directory,
                                &manifest,
                                &markdown,
                                anchor,
                                selection,
                                EvidenceReadLimits {
                                    max_total_bytes: remaining,
                                    ..limits
                                },
                                &resolvers,
                            )
                        }
                    }
                })
                .await
                .map_err(storage)?
            },
        )
        .await
    }

    async fn read_authorized<T, E: From<CatalogError>>(
        &self,
        caller: &Caller,
        library: &LibraryId,
        citation: &CitationId,
        read: impl AsyncFnOnce(AnchorId, String, Vec<u8>, Option<MarkdownByteSpan>) -> Result<T, E>,
    ) -> Result<T, E> {
        let (anchor, directory, digest, selection) =
            self.citation_location(caller, library, citation).await?;
        let result = read(anchor, directory, digest, selection).await;
        self.citation_location(caller, library, citation).await?;
        result
    }

    async fn citation_location(
        &self,
        caller: &Caller,
        library: &LibraryId,
        citation: &CitationId,
    ) -> Result<(AnchorId, String, Vec<u8>, Option<MarkdownByteSpan>), CatalogError> {
        let (binding, directory, digest) =
            lookup_citation(&self.pool, caller, library, citation).await?;
        Ok((binding.anchor_id, directory, digest, binding.selection))
    }

    async fn read_manifest(
        &self,
        relative_directory: &str,
        digest: &[u8],
    ) -> Result<Vec<u8>, CatalogError> {
        let relative_directory = Path::new(relative_directory);
        if relative_directory.as_os_str().is_empty()
            || !relative_directory
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        {
            return Err(CatalogError::InvalidBinding);
        }
        let directory = tokio::fs::canonicalize(self.package_root.join(relative_directory))
            .await
            .map_err(storage)?;
        if directory == self.package_root || !directory.starts_with(&self.package_root) {
            return Err(CatalogError::InvalidBinding);
        }
        let manifest = tokio::fs::canonicalize(directory.join("manifest.json"))
            .await
            .map_err(storage)?;
        if !manifest.starts_with(&directory)
            || !tokio::fs::metadata(&manifest)
                .await
                .map_err(storage)?
                .is_file()
        {
            return Err(CatalogError::InvalidBinding);
        }
        let bytes = tokio::fs::read(manifest).await.map_err(storage)?;
        if Sha256::digest(&bytes).as_slice() != digest {
            return Err(storage(io::Error::new(
                io::ErrorKind::InvalidData,
                "manifest digest differs from the verified registration",
            )));
        }
        Ok(bytes)
    }
}

fn effective_selection(
    saved: Option<MarkdownByteSpan>,
    requested: Option<MarkdownByteSpan>,
) -> Result<Option<MarkdownByteSpan>, CatalogError> {
    match (saved, requested) {
        (Some(saved), Some(requested)) if !saved.contains(requested) || requested.is_empty() => {
            Err(CatalogError::InvalidBinding)
        }
        (Some(saved), None) => Ok(Some(saved)),
        (_, requested) => Ok(requested),
    }
}

fn unsupported_legacy() -> CatalogError {
    storage(io::Error::new(
        io::ErrorKind::Unsupported,
        "this evidence location requires the rich citation API",
    ))
}

fn legacy_evidence(
    evidence: CitationEvidence,
    original_len: u64,
) -> Result<Vec<ResolvedEvidence>, CatalogError> {
    evidence
        .fragments
        .into_iter()
        .map(|fragment| {
            let locator = fragment.location.locator;
            if fragment.location.artifact != ArtifactId::Original || locator.version != 1 {
                return Err(unsupported_legacy());
            }
            let location = match locator.scheme.as_str() {
                package::SOURCE_TEXT_SCHEME => {
                    let (start, end) = fragment
                        .text_bytes
                        .map_or((0, original_len), |span| (span.start(), span.end()));
                    let span = SourceByteSpan::new(start, end, original_len)
                        .ok_or(CatalogError::InvalidBinding)?;
                    EvidenceLocation::SourceBytes(match fragment.precision {
                        EvidencePrecision::Exact => FragmentSource::Verbatim(span),
                        EvidencePrecision::Decoded => FragmentSource::Decoded(span),
                        EvidencePrecision::Region => FragmentSource::Region(span),
                    })
                }
                "rustybrain/ooxml-paragraph" if fragment.precision == EvidencePrecision::Exact => {
                    #[derive(serde::Deserialize)]
                    struct ParagraphAddress {
                        part: String,
                        paragraph: u32,
                    }
                    let address: ParagraphAddress =
                        serde_json::from_value(locator.address).map_err(storage)?;
                    let excerpt = std::str::from_utf8(&fragment.payload.bytes).map_err(storage)?;
                    let (start, end) = fragment
                        .text_bytes
                        .map_or((0, excerpt.len() as u64), |span| (span.start(), span.end()));
                    if excerpt.len() as u64 != end - start {
                        return Err(CatalogError::InvalidBinding);
                    }
                    EvidenceLocation::DocxText(DocxTextLocator {
                        part_name: address.part,
                        paragraph_index: address.paragraph,
                        utf8_bytes: DocxParagraphByteSpan::from_ordered(start, end),
                    })
                }
                _ => return Err(unsupported_legacy()),
            };
            Ok(ResolvedEvidence {
                location,
                bytes: fragment.payload.bytes,
            })
        })
        .collect()
}

async fn lookup_citation<'a>(
    executor: impl Executor<'a, Database = MySql>,
    caller: &Caller,
    library: &LibraryId,
    citation: &CitationId,
) -> Result<(CitationBinding, String, Vec<u8>), CatalogError> {
    use sqlx::Row;
    let row = sqlx::query(
        "SELECT c.anchor_id, r.package_relative_directory, r.manifest_sha256,
                c.selection_start, c.selection_end, c.source_id, c.revision_id, c.representation_id
         FROM readable_citation_bindings c
         JOIN library_grants g ON (g.workspace_id, g.library_id) = (c.workspace_id, c.library_id)
         JOIN representations r
           ON (r.workspace_id, r.library_id, r.source_id, r.revision_id, r.representation_id)
            = (c.workspace_id, c.library_id, c.source_id, c.revision_id, c.representation_id)
         WHERE c.workspace_id = ? AND c.library_id = ? AND c.citation_id = ?
           AND g.principal_id = ? AND g.action = ?",
    )
    .bind(caller.workspace_id.0.as_bytes())
    .bind(library.0.as_bytes())
    .bind(citation.0.as_bytes())
    .bind(caller.principal_id.0.as_bytes())
    .bind(action_bytes(LibraryAction::ReadContent))
    .fetch_optional(executor)
    .await
    .map_err(storage)?
    .ok_or(CatalogError::Unavailable)?;
    let id = |name| -> Result<String, CatalogError> {
        String::from_utf8(row.try_get(name).map_err(storage)?).map_err(storage)
    };
    let selection = match (
        row.try_get("selection_start").map_err(storage)?,
        row.try_get("selection_end").map_err(storage)?,
    ) {
        (None, None) => None,
        (Some(start), Some(end)) if start < end => Some(MarkdownByteSpan::from_ordered(start, end)),
        _ => return Err(CatalogError::InvalidBinding),
    };
    Ok((
        CitationBinding {
            citation_id: citation.clone(),
            workspace_id: caller.workspace_id.clone(),
            library_id: library.clone(),
            source_id: SourceId(id("source_id")?),
            revision_id: RevisionId(id("revision_id")?),
            representation_id: RepresentationId(id("representation_id")?),
            anchor_id: AnchorId(row.try_get("anchor_id").map_err(storage)?),
            selection,
        },
        id("package_relative_directory")?,
        row.try_get("manifest_sha256").map_err(storage)?,
    ))
}

impl CitationBinding {
    async fn insert(
        &mut self,
        transaction: &mut Transaction<'_, MySql>,
    ) -> Result<(), CatalogError> {
        self.citation_id = CitationId(
            sqlx::query_scalar("SELECT UUID()")
                .fetch_one(&mut **transaction)
                .await
                .map_err(storage)?,
        );
        sqlx::query("INSERT INTO citation_bindings
                     (citation_id, workspace_id, library_id, source_id, revision_id, representation_id,
                      anchor_id, selection_start, selection_end)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
            .bind(self.citation_id.0.as_bytes()).bind(self.workspace_id.0.as_bytes())
            .bind(self.library_id.0.as_bytes()).bind(self.source_id.0.as_bytes())
            .bind(self.revision_id.0.as_bytes()).bind(self.representation_id.0.as_bytes())
            .bind(self.anchor_id.0)
            .bind(self.selection.map(MarkdownByteSpan::start))
            .bind(self.selection.map(MarkdownByteSpan::end))
            .execute(&mut **transaction).await.map_err(citation_insert_error)?;
        Ok(())
    }

    async fn anchor_package<'a>(
        &self,
        executor: impl Executor<'a, Database = MySql>,
    ) -> Result<(String, Vec<u8>), CatalogError> {
        let (directory, digest): (Vec<u8>, Vec<u8>) = sqlx::query_as(
            "SELECT r.package_relative_directory, r.manifest_sha256
             FROM representation_anchors a
             JOIN representations r USING (workspace_id, library_id, source_id, revision_id, representation_id)
             WHERE a.workspace_id = ? AND a.library_id = ? AND a.source_id = ?
               AND a.revision_id = ? AND a.representation_id = ? AND a.anchor_id = ?
             FOR UPDATE",
        )
        .bind(self.workspace_id.0.as_bytes())
        .bind(self.library_id.0.as_bytes())
        .bind(self.source_id.0.as_bytes())
        .bind(self.revision_id.0.as_bytes())
        .bind(self.representation_id.0.as_bytes())
        .bind(self.anchor_id.0)
        .fetch_optional(executor)
        .await
        .map_err(storage)?
        .ok_or(CatalogError::InvalidBinding)?;
        Ok((String::from_utf8(directory).map_err(storage)?, digest))
    }
}

impl LibraryGrant {
    fn new(
        caller: &Caller,
        library: &LibraryId,
        principal: &PrincipalId,
        action: LibraryAction,
    ) -> Self {
        Self {
            workspace_id: caller.workspace_id.clone(),
            library_id: library.clone(),
            principal_id: principal.clone(),
            action,
        }
    }
}

async fn insert_grant(
    transaction: &mut Transaction<'_, MySql>,
    grant: &LibraryGrant,
) -> Result<(), CatalogError> {
    sqlx::query(
        "INSERT INTO library_grants (workspace_id, library_id, principal_id, action)
                 VALUES (?, ?, ?, ?) ON DUPLICATE KEY UPDATE action = VALUES(action)",
    )
    .bind(grant.workspace_id.0.as_bytes())
    .bind(grant.library_id.0.as_bytes())
    .bind(grant.principal_id.0.as_bytes())
    .bind(action_bytes(grant.action))
    .execute(&mut **transaction)
    .await
    .map_err(storage)?;
    Ok(())
}

async fn require_action(
    transaction: &mut Transaction<'_, MySql>,
    caller: &Caller,
    library: &LibraryId,
    action: LibraryAction,
) -> Result<(), CatalogError> {
    let _: i32 = sqlx::query_scalar(
        "SELECT 1 FROM library_grants
        WHERE workspace_id = ? AND library_id = ? AND principal_id = ? AND action = ? FOR UPDATE",
    )
    .bind(caller.workspace_id.0.as_bytes())
    .bind(library.0.as_bytes())
    .bind(caller.principal_id.0.as_bytes())
    .bind(action_bytes(action))
    .fetch_optional(&mut **transaction)
    .await
    .map_err(storage)?
    .ok_or(CatalogError::Unavailable)?;
    Ok(())
}

fn action_bytes(action: LibraryAction) -> &'static [u8] {
    match action {
        LibraryAction::ReadContent => b"read_content",
        LibraryAction::MaintainContent => b"maintain_content",
        LibraryAction::ManageAccess => b"manage_access",
    }
}

fn validate_ids(ids: &[&str]) -> Result<(), CatalogError> {
    if ids.iter().any(|id| id.len() > 255) {
        return Err(CatalogError::InvalidBinding);
    }
    Ok(())
}

fn storage(error: impl Error + Send + Sync + 'static) -> CatalogError {
    CatalogError::Storage(Box::new(error))
}

fn registration_error(error: sqlx::Error) -> CatalogError {
    if let sqlx::Error::Database(database) = &error
        && (database.is_foreign_key_violation() || database.is_unique_violation())
    {
        return CatalogError::InvalidBinding;
    }
    storage(error)
}

fn citation_insert_error(error: sqlx::Error) -> CatalogError {
    if let sqlx::Error::Database(database) = &error
        && database.is_unique_violation()
    {
        return CatalogError::CitationAlreadyExists;
    }
    registration_error(error)
}
