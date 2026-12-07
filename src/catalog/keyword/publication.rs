use super::*;
use passages::{Coverage, IndexedPassage};
use sqlx::{MySqlConnection, Row};

const STAGING_BATCH: usize = 16;
const POSTING_BATCH: usize = 128;

struct Request {
    id: u64,
    intent: KeywordIndexIntent,
    unicode_profile: Vec<u8>,
    fence: u64,
    ready_fence: Option<u64>,
}

pub(super) struct Attempt {
    request: u64,
    fence: u64,
}

impl MariaDbCatalog {
    /// Recovers the original generation on a retry, even after newer work starts.
    pub async fn begin_keyword_index(
        &self,
        caller: &Caller,
        library: &LibraryId,
        request_id: &KeywordIndexRequestId,
        target: &RepresentationRef,
        profile: KeywordIndexProfile,
    ) -> Result<KeywordIndexIntent, CatalogError> {
        validate_ids(&[
            &request_id.0,
            &caller.principal_id.0,
            &target.source_id.0,
            &target.revision_id.0,
            &target.representation_id.0,
        ])?;
        if request_id.0.is_empty() {
            return Err(CatalogError::InvalidBinding);
        }
        let mut tx = self.pool.begin().await.map_err(storage)?;
        require_action(&mut tx, caller, library, LibraryAction::MaintainContent).await?;
        // The request key is library-wide, including concurrent requests for different sources.
        sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM libraries WHERE workspace_id = ? AND library_id = ? FOR UPDATE",
        )
        .bind(caller.workspace_id.0.as_bytes())
        .bind(library.0.as_bytes())
        .fetch_one(&mut *tx)
        .await
        .map_err(storage)?;

        if let Some(prior) = request(&mut tx, &caller.workspace_id, library, request_id).await? {
            if &prior.intent.target != target
                || prior.intent.profile != profile
                || prior.intent.requester_id != caller.principal_id
            {
                return Err(CatalogError::InvalidBinding);
            }
            tx.commit().await.map_err(storage)?;
            return Ok(prior.intent);
        }

        sqlx::query(
            "INSERT INTO keyword_source_state (workspace_id, library_id, source_id)
                     VALUES (?, ?, ?) ON DUPLICATE KEY UPDATE source_id = VALUES(source_id)",
        )
        .bind(caller.workspace_id.0.as_bytes())
        .bind(library.0.as_bytes())
        .bind(target.source_id.0.as_bytes())
        .execute(&mut *tx)
        .await
        .map_err(registration_error)?;
        let (generation, current) =
            source_state(&mut tx, &caller.workspace_id, library, &target.source_id).await?;
        let generation = generation
            .checked_add(1)
            .ok_or(CatalogError::InvalidBinding)?;
        sqlx::query(
            "INSERT INTO keyword_requests
                    (workspace_id, library_id, source_id, revision_id, representation_id,
                     request_key, requester_id, profile, unicode_profile, generation, expected_current)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(caller.workspace_id.0.as_bytes())
        .bind(library.0.as_bytes())
        .bind(target.source_id.0.as_bytes())
        .bind(target.revision_id.0.as_bytes())
        .bind(target.representation_id.0.as_bytes())
        .bind(request_id.0.as_bytes())
        .bind(caller.principal_id.0.as_bytes())
        .bind(profile_number(profile))
        .bind(passages::UNICODE_PROFILE)
        .bind(generation)
        .bind(current)
        .execute(&mut *tx)
        .await
        .map_err(registration_error)?;
        sqlx::query(
            "UPDATE keyword_source_state SET generation = ?
                     WHERE workspace_id = ? AND library_id = ? AND source_id = ?",
        )
        .bind(generation)
        .bind(caller.workspace_id.0.as_bytes())
        .bind(library.0.as_bytes())
        .bind(target.source_id.0.as_bytes())
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        tx.commit().await.map_err(storage)?;
        Ok(KeywordIndexIntent {
            workspace_id: caller.workspace_id.clone(),
            library_id: library.clone(),
            request_id: request_id.clone(),
            requester_id: caller.principal_id.clone(),
            target: target.clone(),
            profile,
            generation,
            expected_current: current.map(PublicationId),
        })
    }

    /// Stages an immutable, attempt-scoped output. A newer attempt can take over
    /// an unfinished stage. Only the attempt that reaches ready is publishable.
    pub async fn stage_keyword_index(
        &self,
        caller: &Caller,
        intent: &KeywordIndexIntent,
    ) -> Result<Option<StagedKeywordIndex>, CatalogError> {
        let Some((attempt, ready)) = self.begin_attempt(caller, intent).await? else {
            return Ok(None);
        };
        if ready {
            return Ok(Some(StagedKeywordIndex {
                intent: intent.clone(),
                fence: attempt.fence,
            }));
        }
        let (passages, coverage) = self.index_representation(intent).await?;
        for batch in passages.chunks(STAGING_BATCH) {
            if !self
                .write_keyword_batch(caller, intent, &attempt, batch)
                .await?
            {
                return self.ready_keyword_index(caller, intent).await;
            }
        }
        self.finish_keyword_attempt(caller, intent, &attempt, &coverage)
            .await
    }

    /// Promotes one ready output or recovers its original publication on replay.
    pub async fn publish_keyword_index(
        &self,
        caller: &Caller,
        staged: &StagedKeywordIndex,
    ) -> Result<Option<PublicationId>, CatalogError> {
        let intent = &staged.intent;
        let mut tx = self.pool.begin().await.map_err(storage)?;
        authorize_intent(&mut tx, caller, intent).await?;
        let (generation, current) = source_state(
            &mut tx,
            &intent.workspace_id,
            &intent.library_id,
            &intent.target.source_id,
        )
        .await?;
        let row = checked_request(&mut tx, intent).await?;
        let published: Option<(u64, u64)> =
            sqlx::query_as("SELECT id, fence FROM keyword_publications WHERE request_id = ?")
                .bind(row.id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(storage)?;
        if let Some((id, fence)) = published {
            if staged.fence != fence {
                return Ok(None);
            }
            tx.commit().await.map_err(storage)?;
            return Ok(Some(PublicationId(id)));
        }
        if generation != intent.generation
            || current.map(PublicationId) != intent.expected_current
            || row.fence != staged.fence
            || row.ready_fence != Some(staged.fence)
        {
            return Ok(None);
        }
        if row.unicode_profile != passages::UNICODE_PROFILE {
            return Err(profile_unavailable());
        }
        let publication =
            sqlx::query("INSERT INTO keyword_publications (request_id, fence) VALUES (?, ?)")
                .bind(row.id)
                .bind(staged.fence)
                .execute(&mut *tx)
                .await
                .map_err(storage)?
                .last_insert_id();
        sqlx::query(
            "UPDATE keyword_source_state SET current_publication = ?
                     WHERE workspace_id = ? AND library_id = ? AND source_id = ?",
        )
        .bind(publication)
        .bind(intent.workspace_id.0.as_bytes())
        .bind(intent.library_id.0.as_bytes())
        .bind(intent.target.source_id.0.as_bytes())
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        tx.commit().await.map_err(storage)?;
        Ok(Some(PublicationId(publication)))
    }

    pub(super) async fn begin_attempt(
        &self,
        caller: &Caller,
        intent: &KeywordIndexIntent,
    ) -> Result<Option<(Attempt, bool)>, CatalogError> {
        let mut tx = self.pool.begin().await.map_err(storage)?;
        authorize_intent(&mut tx, caller, intent).await?;
        let current = is_current_generation(&mut tx, intent).await?;
        let row = checked_request(&mut tx, intent).await?;
        if let Some(fence) = recoverable_fence(&mut tx, &row, current).await? {
            tx.commit().await.map_err(storage)?;
            return Ok(Some((
                Attempt {
                    request: row.id,
                    fence,
                },
                true,
            )));
        }
        if !current {
            return Ok(None);
        }
        if row.unicode_profile != passages::UNICODE_PROFILE {
            return Err(profile_unavailable());
        }
        let fence = row
            .fence
            .checked_add(1)
            .ok_or(CatalogError::InvalidBinding)?;
        sqlx::query("INSERT INTO keyword_attempts (request_id, fence) VALUES (?, ?)")
            .bind(row.id)
            .bind(fence)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        sqlx::query("UPDATE keyword_requests SET fence = ? WHERE id = ?")
            .bind(fence)
            .bind(row.id)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        tx.commit().await.map_err(storage)?;
        Ok(Some((
            Attempt {
                request: row.id,
                fence,
            },
            false,
        )))
    }

    pub(super) async fn index_representation(
        &self,
        intent: &KeywordIndexIntent,
    ) -> Result<(Vec<IndexedPassage>, Coverage), CatalogError> {
        let (directory, digest): (Vec<u8>, Vec<u8>) = sqlx::query_as(
            "SELECT package_relative_directory, manifest_sha256 FROM representations
             WHERE workspace_id = ? AND library_id = ? AND source_id = ?
               AND revision_id = ? AND representation_id = ?",
        )
        .bind(intent.workspace_id.0.as_bytes())
        .bind(intent.library_id.0.as_bytes())
        .bind(intent.target.source_id.0.as_bytes())
        .bind(intent.target.revision_id.0.as_bytes())
        .bind(intent.target.representation_id.0.as_bytes())
        .fetch_optional(&self.pool)
        .await
        .map_err(storage)?
        .ok_or(CatalogError::InvalidBinding)?;
        let intent = intent.clone();
        let root = self.package_root.clone();
        tokio::task::spawn_blocking(move || {
            let directory = String::from_utf8(directory).map_err(storage)?;
            let mut remaining = LEGACY_NATIVE_LIMITS.max_total_bytes;
            let package = package::load_evidence_package(
                &root,
                Path::new(&directory),
                &digest,
                &mut remaining,
            )?;
            let (workspace, revision, representation) = package.owner();
            if workspace != &intent.workspace_id
                || revision.library_id != intent.library_id
                || revision.source_id != intent.target.source_id
                || revision.revision_id != intent.target.revision_id
                || representation != &intent.target.representation_id
            {
                return Err(CatalogError::InvalidBinding);
            }
            let LoadedEvidencePackage::V2(manifest, markdown, _) = package else {
                return Err(unsupported_keyword_source());
            };
            if manifest.source_format != "docx" {
                return Err(unsupported_keyword_source());
            }
            let mut output = Vec::new();
            let mut occurrences = 0;
            let coverage = passages::build(&manifest, &markdown, |passage| {
                if output.len() >= 16_384 {
                    return Err(storage(IntakeError::LimitExceeded {
                        resource: "keyword passages",
                    }));
                }
                occurrences += passage.occurrences.len();
                if occurrences > 262_144 {
                    return Err(storage(IntakeError::LimitExceeded {
                        resource: "keyword occurrences",
                    }));
                }
                output.push(passage);
                Ok(())
            })?;
            Ok((output, coverage))
        })
        .await
        .map_err(storage)?
    }

    pub(super) async fn write_keyword_batch(
        &self,
        caller: &Caller,
        intent: &KeywordIndexIntent,
        attempt: &Attempt,
        passages: &[IndexedPassage],
    ) -> Result<bool, CatalogError> {
        let mut tx = self.pool.begin().await.map_err(storage)?;
        authorize_intent(&mut tx, caller, intent).await?;
        if !is_current_generation(&mut tx, intent).await? {
            return Ok(false);
        }
        let row = checked_request(&mut tx, intent).await?;
        if !attempt.can_write(&row) {
            return Ok(false);
        }
        for indexed in passages {
            let passage = &indexed.passage;
            sqlx::query(
                "INSERT INTO keyword_passages (request_id, fence, passage_id, text, segments)
                         VALUES (?, ?, ?, ?, ?)",
            )
            .bind(attempt.request)
            .bind(attempt.fence)
            .bind(passage.id.0)
            .bind(&passage.text)
            .bind(serde_json::to_string(&passage.segments).map_err(storage)?)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
            if let Some(first) = indexed.occurrences.first() {
                prepare_anchor_citation(&mut tx, intent, attempt, first.anchor).await?;
            }
            for postings in indexed.occurrences.chunks(POSTING_BATCH) {
                let mut sql = QueryBuilder::<MySql>::new(
                    "INSERT INTO keyword_occurrences (request_id, fence, passage_id,
                        passage_start, passage_end, anchor_id, markdown_start, markdown_end,
                        term_sha256, term) ",
                );
                sql.push_values(postings, |mut row, occurrence| {
                    row.push_bind(attempt.request)
                        .push_bind(attempt.fence)
                        .push_bind(passage.id.0)
                        .push_bind(occurrence.passage.start)
                        .push_bind(occurrence.passage.end)
                        .push_bind(occurrence.anchor.0)
                        .push_bind(occurrence.selection.start())
                        .push_bind(occurrence.selection.end())
                        .push_bind(Sha256::digest(occurrence.term.as_bytes()).to_vec())
                        .push_bind(occurrence.term.as_bytes());
                });
                sql.build()
                    .persistent(false)
                    .execute(&mut *tx)
                    .await
                    .map_err(storage)?;
            }
        }
        tx.commit().await.map_err(storage)?;
        Ok(true)
    }

    pub(super) async fn finish_keyword_attempt(
        &self,
        caller: &Caller,
        intent: &KeywordIndexIntent,
        attempt: &Attempt,
        coverage: &Coverage,
    ) -> Result<Option<StagedKeywordIndex>, CatalogError> {
        let mut tx = self.pool.begin().await.map_err(storage)?;
        authorize_intent(&mut tx, caller, intent).await?;
        let current = is_current_generation(&mut tx, intent).await?;
        let row = checked_request(&mut tx, intent).await?;
        let fence = if current && attempt.can_write(&row) {
            sqlx::query(
                "UPDATE keyword_attempts SET coverage_diagnostics = ?
                         WHERE request_id = ? AND fence = ?",
            )
            .bind(serde_json::to_string(coverage).map_err(storage)?)
            .bind(attempt.request)
            .bind(attempt.fence)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
            sqlx::query("UPDATE keyword_requests SET ready_fence = ? WHERE id = ?")
                .bind(attempt.fence)
                .bind(attempt.request)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
            Some(attempt.fence)
        } else {
            recoverable_fence(&mut tx, &row, current).await?
        };
        tx.commit().await.map_err(storage)?;
        Ok(fence.map(|fence| StagedKeywordIndex {
            intent: intent.clone(),
            fence,
        }))
    }

    async fn ready_keyword_index(
        &self,
        caller: &Caller,
        intent: &KeywordIndexIntent,
    ) -> Result<Option<StagedKeywordIndex>, CatalogError> {
        let mut tx = self.pool.begin().await.map_err(storage)?;
        authorize_intent(&mut tx, caller, intent).await?;
        let current = is_current_generation(&mut tx, intent).await?;
        let row = checked_request(&mut tx, intent).await?;
        let fence = recoverable_fence(&mut tx, &row, current).await?;
        tx.commit().await.map_err(storage)?;
        Ok(fence.map(|fence| StagedKeywordIndex {
            intent: intent.clone(),
            fence,
        }))
    }
}

impl Attempt {
    fn can_write(&self, request: &Request) -> bool {
        self.request == request.id && self.fence == request.fence && request.ready_fence.is_none()
    }
}

async fn authorize_intent(
    tx: &mut Transaction<'_, MySql>,
    caller: &Caller,
    intent: &KeywordIndexIntent,
) -> Result<(), CatalogError> {
    if caller.workspace_id != intent.workspace_id {
        return Err(CatalogError::Unavailable);
    }
    let requester = Caller {
        workspace_id: intent.workspace_id.clone(),
        principal_id: intent.requester_id.clone(),
    };
    // Always lock the two grant rows in principal order.
    let mut principals = [caller, &requester];
    principals.sort_by(|a, b| a.principal_id.0.cmp(&b.principal_id.0));
    require_action(
        tx,
        principals[0],
        &intent.library_id,
        LibraryAction::MaintainContent,
    )
    .await?;
    if principals[0].principal_id != principals[1].principal_id {
        require_action(
            tx,
            principals[1],
            &intent.library_id,
            LibraryAction::MaintainContent,
        )
        .await?;
    }
    Ok(())
}

async fn is_current_generation(
    conn: &mut MySqlConnection,
    intent: &KeywordIndexIntent,
) -> Result<bool, CatalogError> {
    let (generation, current) = source_state(
        conn,
        &intent.workspace_id,
        &intent.library_id,
        &intent.target.source_id,
    )
    .await?;
    Ok(generation == intent.generation && current.map(PublicationId) == intent.expected_current)
}

async fn recoverable_fence(
    conn: &mut MySqlConnection,
    row: &Request,
    current: bool,
) -> Result<Option<u64>, CatalogError> {
    if current {
        return Ok(row.ready_fence);
    }
    sqlx::query_scalar("SELECT fence FROM keyword_publications WHERE request_id = ?")
        .bind(row.id)
        .fetch_optional(conn)
        .await
        .map_err(storage)
}

async fn source_state(
    conn: &mut MySqlConnection,
    workspace: &WorkspaceId,
    library: &LibraryId,
    source: &SourceId,
) -> Result<(u64, Option<u64>), CatalogError> {
    sqlx::query_as(
        "SELECT generation, current_publication FROM keyword_source_state
                    WHERE workspace_id = ? AND library_id = ? AND source_id = ? FOR UPDATE",
    )
    .bind(workspace.0.as_bytes())
    .bind(library.0.as_bytes())
    .bind(source.0.as_bytes())
    .fetch_optional(conn)
    .await
    .map_err(storage)?
    .ok_or(CatalogError::Unavailable)
}

async fn checked_request(
    conn: &mut MySqlConnection,
    intent: &KeywordIndexIntent,
) -> Result<Request, CatalogError> {
    let row = request(
        conn,
        &intent.workspace_id,
        &intent.library_id,
        &intent.request_id,
    )
    .await?
    .ok_or(CatalogError::Unavailable)?;
    if &row.intent != intent {
        return Err(CatalogError::InvalidBinding);
    }
    Ok(row)
}

async fn request(
    conn: &mut MySqlConnection,
    workspace: &WorkspaceId,
    library: &LibraryId,
    key: &KeywordIndexRequestId,
) -> Result<Option<Request>, CatalogError> {
    let row = sqlx::query("SELECT id, source_id, revision_id, representation_id, profile, unicode_profile,
                                  requester_id, generation, expected_current, fence, ready_fence
                           FROM keyword_requests
                           WHERE workspace_id = ? AND library_id = ? AND request_key = ? FOR UPDATE")
        .bind(workspace.0.as_bytes()).bind(library.0.as_bytes()).bind(key.0.as_bytes())
        .fetch_optional(conn).await.map_err(storage)?;
    let Some(row) = row else { return Ok(None) };
    let id_text = |name| -> Result<String, CatalogError> {
        String::from_utf8(row.try_get(name).map_err(storage)?).map_err(storage)
    };
    let profile = match row.try_get::<u8, _>("profile").map_err(storage)? {
        1 => KeywordIndexProfile::V1,
        _ => return Err(profile_unavailable()),
    };
    Ok(Some(Request {
        id: row.try_get("id").map_err(storage)?,
        unicode_profile: row.try_get("unicode_profile").map_err(storage)?,
        fence: row.try_get("fence").map_err(storage)?,
        ready_fence: row.try_get("ready_fence").map_err(storage)?,
        intent: KeywordIndexIntent {
            workspace_id: workspace.clone(),
            library_id: library.clone(),
            request_id: key.clone(),
            requester_id: PrincipalId(id_text("requester_id")?),
            target: RepresentationRef {
                source_id: SourceId(id_text("source_id")?),
                revision_id: RevisionId(id_text("revision_id")?),
                representation_id: RepresentationId(id_text("representation_id")?),
            },
            profile,
            generation: row.try_get("generation").map_err(storage)?,
            expected_current: row
                .try_get::<Option<u64>, _>("expected_current")
                .map_err(storage)?
                .map(PublicationId),
        },
    }))
}

fn profile_number(profile: KeywordIndexProfile) -> u8 {
    match profile {
        KeywordIndexProfile::V1 => 1,
    }
}

fn unsupported_keyword_source() -> CatalogError {
    storage(IntakeError::InvalidInput(
        "keyword indexing currently requires a sealed DOCX".into(),
    ))
}

pub(super) fn profile_unavailable() -> CatalogError {
    storage(IntakeError::InvalidInput(
        "keyword tokenizer profile is unavailable".into(),
    ))
}

async fn prepare_anchor_citation(
    tx: &mut Transaction<'_, MySql>,
    intent: &KeywordIndexIntent,
    attempt: &Attempt,
    anchor: AnchorId,
) -> Result<(), CatalogError> {
    let present = sqlx::query_scalar::<_, i32>(
        "SELECT 1 FROM keyword_anchor_citations WHERE request_id = ? AND fence = ? AND anchor_id = ?",
    ).bind(attempt.request).bind(attempt.fence).bind(anchor.0)
        .fetch_optional(&mut **tx).await.map_err(storage)?;
    if present.is_some() {
        return Ok(());
    }
    let mut binding = CitationBinding {
        citation_id: CitationId(String::new()),
        workspace_id: intent.workspace_id.clone(),
        library_id: intent.library_id.clone(),
        source_id: intent.target.source_id.clone(),
        revision_id: intent.target.revision_id.clone(),
        representation_id: intent.target.representation_id.clone(),
        anchor_id: anchor,
        selection: None,
    };
    binding.insert(tx).await?;
    sqlx::query(
        "INSERT INTO keyword_anchor_citations
                 (request_id, fence, anchor_id, citation_id, workspace_id, library_id,
                  source_id, revision_id, representation_id)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(attempt.request)
    .bind(attempt.fence)
    .bind(anchor.0)
    .bind(binding.citation_id.0.as_bytes())
    .bind(binding.workspace_id.0.as_bytes())
    .bind(binding.library_id.0.as_bytes())
    .bind(binding.source_id.0.as_bytes())
    .bind(binding.revision_id.0.as_bytes())
    .bind(binding.representation_id.0.as_bytes())
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    Ok(())
}
