use super::*;
use std::collections::{BTreeSet, HashMap};

const MAX_QUERY_BYTES: usize = 1024;
const MAX_QUERY_TERMS: usize = 32;
const MAX_HITS: u32 = 50;
const MAX_MATCHES_PER_HIT: u32 = 32;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;

type RankedPassage = (u64, u64, u64, u64, u32, u64);
type PassageKey = (u64, u64, u64);
type PassageRow = (u64, u64, u64, String, Vec<u8>);
type MatchRow = (u64, u64, u64, u64, u64, u64, u64, Vec<u8>);

impl MariaDbCatalog {
    /// Searches current keyword publications. Results are ranked and hydrated
    /// from immutable output IDs, and the final grant check uses a fresh read.
    pub async fn search_keywords(
        &self,
        caller: &Caller,
        library: &LibraryId,
        query: &str,
        hit_limit: u32,
        matches_per_hit: u32,
    ) -> Result<KeywordSearchPage, KeywordSearchError> {
        self.check_keyword_reader(caller, library).await?;
        if query.len() > MAX_QUERY_BYTES {
            return Err(KeywordSearchError::QueryTooLong);
        }
        if hit_limit == 0 || matches_per_hit == 0 {
            return Err(KeywordSearchError::InvalidLimit);
        }
        let terms: BTreeSet<_> = passages::tokens(query)
            .map(|range| passages::normalize(&query[range]))
            .collect();
        if terms.len() > MAX_QUERY_TERMS {
            return Err(KeywordSearchError::TooManyTerms);
        }
        let mut page = KeywordSearchPage {
            hits: Vec::new(),
            more_hits: false,
        };
        if terms.is_empty() {
            return Ok(page);
        }

        let mut tx = self
            .pool
            .begin_with("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY")
            .await
            .map_err(storage)?;
        let unsupported = sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM keyword_source_state s
             JOIN keyword_publications p ON p.id = s.current_publication
             JOIN keyword_requests r ON r.id = p.request_id
             WHERE s.workspace_id = ? AND s.library_id = ?
               AND (r.profile <> 1 OR r.unicode_profile <> ?) LIMIT 1",
        )
        .bind(caller.workspace_id.0.as_bytes())
        .bind(library.0.as_bytes())
        .bind(passages::UNICODE_PROFILE)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        if unsupported.is_some() {
            return Err(publication::profile_unavailable().into());
        }

        let mut ranking = QueryBuilder::<MySql>::new(
            "SELECT p.id, p.request_id, p.fence, o.passage_id,
                    CAST(COUNT(DISTINCT o.term) AS UNSIGNED), CAST(COUNT(*) AS UNSIGNED)
             FROM keyword_source_state s
             JOIN keyword_publications p ON p.id = s.current_publication
             JOIN keyword_requests r ON r.id = p.request_id
               AND (r.workspace_id, r.library_id, r.source_id) = (s.workspace_id, s.library_id, s.source_id)
             JOIN keyword_occurrences o ON o.request_id = p.request_id AND o.fence = p.fence
             WHERE s.workspace_id = ",
        );
        ranking
            .push_bind(caller.workspace_id.0.as_bytes())
            .push(" AND s.library_id = ")
            .push_bind(library.0.as_bytes())
            .push(" AND r.profile = 1 AND r.unicode_profile = ")
            .push_bind(passages::UNICODE_PROFILE)
            .push(" AND ");
        term_predicate(&mut ranking, &terms);
        let limit = hit_limit.min(MAX_HITS);
        ranking
            .push(
                " GROUP BY p.id, p.request_id, p.fence, o.passage_id, s.source_id
                       ORDER BY 5 DESC, 6 DESC, s.source_id, o.passage_id LIMIT ",
            )
            .push_bind(limit + 1);
        let ranked = ranking
            .build_query_as::<RankedPassage>()
            .persistent(false)
            .fetch_all(&mut *tx)
            .await
            .map_err(storage)?;
        page.more_hits = ranked.len() > limit as usize;
        // The empty page with false is the larger JSON envelope. Add each
        // compactly serialized hit plus its comma to bound the actual encoding.
        let mut encoded_bytes = serde_json::to_vec(&KeywordSearchPage {
            hits: Vec::new(),
            more_hits: false,
        })
        .map_err(storage)?
        .len();

        let ranked = &ranked[..ranked.len().min(limit as usize)];
        let mut hydrated = HashMap::new();
        if !ranked.is_empty() {
            let keys: Vec<_> = ranked
                .iter()
                .map(|&(_, request, fence, passage, _, _)| (request, fence, passage))
                .collect();
            let mut passages = QueryBuilder::<MySql>::new(
                "SELECT request_id, fence, passage_id, text, segments FROM keyword_passages
                 WHERE (request_id, fence, passage_id) IN (",
            );
            passage_keys(&mut passages, &keys);
            passages.push(")");
            for (request, fence, passage, text, segments) in passages
                .build_query_as::<PassageRow>()
                .persistent(false)
                .fetch_all(&mut *tx)
                .await
                .map_err(storage)?
            {
                hydrated.insert((request, fence, passage), (text, segments, Vec::new()));
            }

            let mut matches = QueryBuilder::<MySql>::new(
                "SELECT request_id, fence, passage_id, passage_start, passage_end,
                        markdown_start, markdown_end, citation_id
                 FROM (
                     SELECT o.request_id, o.fence, o.passage_id, o.passage_start, o.passage_end,
                            o.markdown_start, o.markdown_end, a.citation_id,
                            ROW_NUMBER() OVER (
                                PARTITION BY o.request_id, o.fence, o.passage_id
                                ORDER BY o.passage_start
                            ) AS occurrence_number
                     FROM keyword_occurrences o
                     JOIN keyword_anchor_citations a USING (request_id, fence, anchor_id)
                     WHERE (o.request_id, o.fence, o.passage_id) IN (",
            );
            passage_keys(&mut matches, &keys);
            matches.push(") AND ");
            term_predicate(&mut matches, &terms);
            matches
                .push(") AS ranked_matches WHERE occurrence_number <= ")
                .push_bind(matches_per_hit.min(MAX_MATCHES_PER_HIT))
                .push(" ORDER BY request_id, fence, passage_id, passage_start");
            for (request, fence, passage, start, end, md_start, md_end, citation) in matches
                .build_query_as::<MatchRow>()
                .persistent(false)
                .fetch_all(&mut *tx)
                .await
                .map_err(storage)?
            {
                let (text, _, matches) = hydrated
                    .get_mut(&(request, fence, passage))
                    .ok_or(CatalogError::InvalidBinding)?;
                matches.push(KeywordMatch {
                    passage: PassageByteSpan::new(start, end, text)
                        .ok_or(CatalogError::InvalidBinding)?,
                    citation_id: CitationId(String::from_utf8(citation).map_err(storage)?),
                    selection: MarkdownByteSpan::from_ordered(md_start, md_end),
                });
            }
        }
        tx.commit().await.map_err(storage)?;

        for &(publication, request, fence, passage, distinct_terms, total_occurrences) in ranked {
            let (text, segments, matches) = hydrated
                .remove(&(request, fence, passage))
                .ok_or(CatalogError::InvalidBinding)?;
            let mut hit = KeywordHit {
                publication_id: PublicationId(publication),
                passage: Passage {
                    id: PassageId(passage),
                    text,
                    segments: serde_json::from_slice(&segments).map_err(storage)?,
                },
                distinct_terms,
                total_occurrences,
                matches,
            };
            let comma = usize::from(!page.hits.is_empty());
            let mut size = serde_json::to_vec(&hit).map_err(storage)?.len() + comma;
            while encoded_bytes + size > MAX_RESPONSE_BYTES && hit.matches.len() > 1 {
                if let Some(last) = hit.matches.pop() {
                    size -= serde_json::to_vec(&last).map_err(storage)?.len() + 1;
                }
            }
            if encoded_bytes + size > MAX_RESPONSE_BYTES {
                page.more_hits = true;
                break;
            }
            encoded_bytes += size;
            page.hits.push(hit);
        }
        self.check_keyword_reader(caller, library).await?;
        Ok(page)
    }

    async fn check_keyword_reader(
        &self,
        caller: &Caller,
        library: &LibraryId,
    ) -> Result<(), CatalogError> {
        sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM library_grants
             WHERE workspace_id = ? AND library_id = ? AND principal_id = ? AND action = ?",
        )
        .bind(caller.workspace_id.0.as_bytes())
        .bind(library.0.as_bytes())
        .bind(caller.principal_id.0.as_bytes())
        .bind(action_bytes(LibraryAction::ReadContent))
        .fetch_optional(&self.pool)
        .await
        .map_err(storage)?
        .ok_or(CatalogError::Unavailable)?;
        Ok(())
    }
}

fn term_predicate<'a>(sql: &mut QueryBuilder<'a, MySql>, terms: &'a BTreeSet<String>) {
    sql.push("o.term_sha256 IN (");
    {
        let mut hashes = sql.separated(", ");
        for term in terms {
            hashes.push_bind(Sha256::digest(term.as_bytes()).to_vec());
        }
    }
    sql.push(") AND o.term IN (");
    {
        let mut tokens = sql.separated(", ");
        for term in terms {
            tokens.push_bind(term.as_bytes());
        }
    }
    sql.push(")");
}

fn passage_keys(sql: &mut QueryBuilder<'_, MySql>, keys: &[PassageKey]) {
    let mut tuples = sql.separated(", ");
    for &(request, fence, passage) in keys {
        tuples
            .push("(")
            .push_bind_unseparated(request)
            .push_unseparated(", ")
            .push_bind_unseparated(fence)
            .push_unseparated(", ")
            .push_bind_unseparated(passage)
            .push_unseparated(")");
    }
}
