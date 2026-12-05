use crate::{
    Caller, CitationId, EvidenceLocation, FragmentSource, LibraryAction, LibraryId,
    MarkdownByteSpan, PackageManifest, ParseContext, PrincipalId, ResolvedEvidence, RevisionId,
    SourceId, SourceRevision, WorkspaceId,
};
use sha2::{Digest, Sha256};
use sqlx::{MySql, MySqlPool, Transaction};
use std::{
    error::Error,
    fmt, io,
    path::{Component, Path, PathBuf},
};

#[cfg(test)]
mod tests;

/// A processed interpretation of a captured source revision.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct RepresentationId(pub String);

/// A location scoped to one representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct AnchorId(pub u64);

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
}

impl MariaDbCatalog {
    /// Opens a catalog with the Rustybrain migration already applied.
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
        Ok(Self { pool, package_root })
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
        let mut transaction = self.pool.begin().await.map_err(storage)?;
        require_action(
            &mut transaction,
            caller,
            &revision.library_id,
            LibraryAction::MaintainContent,
        )
        .await?;
        self.read_manifest(relative_directory, &package.manifest_sha256)
            .await?;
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
            "INSERT INTO source_revisions (workspace_id, library_id, source_id, revision_id)
                     VALUES (?, ?, ?, ?) ON DUPLICATE KEY UPDATE revision_id = VALUES(revision_id)",
        )
        .bind(workspace)
        .bind(library)
        .bind(source)
        .bind(revision_id)
        .execute(&mut *transaction)
        .await
        .map_err(storage)?;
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
                    return transaction.commit().await.map_err(storage);
                }
            }
            return Err(registration_error(error));
        }
        for anchor in &package.anchor_ids {
            sqlx::query("INSERT INTO representation_anchors
                         (workspace_id, library_id, source_id, revision_id, representation_id, anchor_id)
                         VALUES (?, ?, ?, ?, ?, ?)")
                .bind(workspace).bind(library).bind(source).bind(revision_id).bind(representation)
                .bind(anchor.0).execute(&mut *transaction).await.map_err(registration_error)?;
        }
        transaction.commit().await.map_err(storage)
    }

    /// Captures the supplied original and installs its sealed representation.
    /// The package directory is relative to this catalog's configured root.
    pub async fn import_package(
        &self,
        caller: &Caller,
        revision: &SourceRevision,
        representation: &RepresentationId,
        relative_directory: &Path,
        original: &[u8],
        context: &ParseContext<'_>,
    ) -> Result<VerifiedPackage, CatalogError> {
        let mut transaction = self.pool.begin().await.map_err(storage)?;
        require_action(
            &mut transaction,
            caller,
            &revision.library_id,
            LibraryAction::MaintainContent,
        )
        .await?;
        transaction.commit().await.map_err(storage)?;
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
        context.check_cancelled().map_err(storage)?;
        self.register_package(caller, &package).await?;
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
        let mut transaction = self.pool.begin().await.map_err(storage)?;
        require_action(
            &mut transaction,
            caller,
            library,
            LibraryAction::MaintainContent,
        )
        .await?;
        validate_ids(&[&source.0, &revision.0, &representation.0])?;
        let binding = CitationBinding {
            citation_id: CitationId(
                sqlx::query_scalar("SELECT UUID()")
                    .fetch_one(&mut *transaction)
                    .await
                    .map_err(storage)?,
            ),
            workspace_id: caller.workspace_id.clone(),
            library_id: library.clone(),
            source_id: source.clone(),
            revision_id: revision.clone(),
            representation_id: representation.clone(),
            anchor_id: anchor,
        };
        sqlx::query("INSERT INTO citation_bindings
                     (citation_id, workspace_id, library_id, source_id, revision_id, representation_id, anchor_id)
                     VALUES (?, ?, ?, ?, ?, ?, ?)")
            .bind(binding.citation_id.0.as_bytes()).bind(binding.workspace_id.0.as_bytes())
            .bind(binding.library_id.0.as_bytes()).bind(binding.source_id.0.as_bytes())
            .bind(binding.revision_id.0.as_bytes()).bind(binding.representation_id.0.as_bytes())
            .bind(binding.anchor_id.0)
            .execute(&mut *transaction).await.map_err(citation_insert_error)?;
        transaction.commit().await.map_err(storage)?;
        Ok(binding.citation_id)
    }

    /// Opens the anchor's verified manifest after checking citation ownership
    /// and the caller's current read grant.
    pub async fn read_citation_manifest(
        &self,
        caller: &Caller,
        library: &LibraryId,
        citation: &CitationId,
    ) -> Result<(AnchorId, Vec<u8>), CatalogError> {
        let (anchor, relative_directory, digest) =
            self.citation_location(caller, library, citation).await?;
        let manifest = self.read_manifest(&relative_directory, &digest).await?;
        Ok((anchor, manifest))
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
        let (anchor, relative_directory, digest) =
            self.citation_location(caller, library, citation).await?;
        let root = self.package_root.clone();
        let (manifest, markdown, original) = tokio::task::spawn_blocking(move || {
            crate::package::read_package(&root, Path::new(&relative_directory), &digest)
        })
        .await
        .map_err(storage)??;
        if &manifest.revision.library_id != library || manifest.workspace_id != caller.workspace_id
        {
            return Err(CatalogError::Unavailable);
        }
        let evidence = crate::package::select(&manifest, &markdown, &original, anchor, selection)?;
        self.citation_location(caller, library, citation).await?;
        Ok(evidence)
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
        Ok(self
            .open_evidence(caller, library, citation, selection)
            .await?
            .into_iter()
            .map(|(source, bytes)| ResolvedEvidence {
                location: EvidenceLocation::SourceBytes(source),
                bytes,
            })
            .collect())
    }

    async fn citation_location(
        &self,
        caller: &Caller,
        library: &LibraryId,
        citation: &CitationId,
    ) -> Result<(AnchorId, String, Vec<u8>), CatalogError> {
        let (anchor, relative_directory, digest): (u64, Vec<u8>, Vec<u8>) = sqlx::query_as(
            "SELECT c.anchor_id, r.package_relative_directory, r.manifest_sha256
             FROM citation_bindings c
             JOIN library_grants g ON (g.workspace_id, g.library_id) = (c.workspace_id, c.library_id)
             JOIN representations r
               ON (r.workspace_id, r.library_id, r.source_id, r.revision_id, r.representation_id)
                = (c.workspace_id, c.library_id, c.source_id, c.revision_id, c.representation_id)
             WHERE c.workspace_id = ? AND c.library_id = ? AND c.citation_id = ?
               AND g.principal_id = ? AND g.action = ?",
        )
        .bind(caller.workspace_id.0.as_bytes()).bind(library.0.as_bytes()).bind(citation.0.as_bytes())
        .bind(caller.principal_id.0.as_bytes()).bind(action_bytes(LibraryAction::ReadContent))
        .fetch_optional(&self.pool).await.map_err(storage)?.ok_or(CatalogError::Unavailable)?;
        let relative_directory = String::from_utf8(relative_directory).map_err(storage)?;
        Ok((AnchorId(anchor), relative_directory, digest))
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
