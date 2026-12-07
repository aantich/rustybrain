use super::*;
use crate::SourceRevision;
use crate::catalog::tests::{caller, docx_import::docx, migrate, with_test_database};
use sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions};
use std::{fs, process};

const PROJECT: &str = "PO-42 / 🦀 / PO-42";
const LIMITS: EvidenceReadLimits = EvidenceReadLimits {
    max_total_bytes: 8 * 1024 * 1024,
    max_output_bytes: 4096,
    max_buffered_text_bytes: 1024 * 1024,
};

fn body(deadline: &str, changed: &str) -> String {
    format!(
        r#"
        <w:p><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>Heading-only HX-12</w:t></w:r></w:p>
        <w:p><w:r><w:t xml:space="preserve">PO-42 / 🦀 / P</w:t></w:r>
          <w:r><w:rPr><w:b/></w:rPr><w:t>O-4</w:t></w:r><w:r><w:t>2</w:t></w:r></w:p>
        <w:p><w:r><w:t>Maya handles migration due {deadline}. Leo handles validation due Monday. {changed}</w:t></w:r></w:p>
        <w:p><w:r><w:t>budget budget forecast 00123</w:t></w:r></w:p>
        <w:p><w:r><w:t>budget forecast forecast 123</w:t></w:r></w:p>
        <w:p><w:r><w:t>ZZ-</w:t></w:r><w:ins><w:r><w:t>omit</w:t></w:r></w:ins><w:r><w:t>40</w:t></w:r></w:p>
        <w:p><w:r><w:t>&quot;İ&quot; İ İ İ</w:t></w:r></w:p>
        <w:p><w:r><w:t>scholarly {} appendix</w:t></w:r></w:p>
        <w:p><w:r><w:t>ΟΣ Straße</w:t></w:r></w:p>
        "#,
        "z".repeat(4100),
    )
}

async fn import(
    catalog: &MariaDbCatalog,
    owner: &Caller,
    library: &LibraryId,
    revision: &str,
    original: &[u8],
) -> RepresentationRef {
    let target = RepresentationRef {
        source_id: SourceId("report".into()),
        revision_id: RevisionId(revision.into()),
        representation_id: RepresentationId("word".into()),
    };
    let source = SourceRevision {
        library_id: library.clone(),
        source_id: target.source_id.clone(),
        revision_id: target.revision_id.clone(),
        filename: Some("report.docx".into()),
        media_type_hint: None,
        byte_len: original.len() as u64,
        sha256: Sha256::digest(original).into(),
    };
    let context = ParseContext {
        max_input_bytes: 256 * 1024,
        max_buffered_text_bytes: 1024 * 1024,
        max_blocks: 256,
        max_diagnostics: 16,
        max_diagnostic_bytes: 8192,
        max_coverage_ranges: 16,
        is_cancelled: &|| false,
    };
    catalog
        .import_package(
            owner,
            &source,
            &target.representation_id,
            Path::new(revision),
            original,
            &context,
        )
        .await
        .unwrap();
    target
}

async fn page(
    catalog: &MariaDbCatalog,
    reader: &Caller,
    library: &LibraryId,
    query: &str,
) -> KeywordSearchPage {
    catalog
        .search_keywords(reader, library, query, 50, 32)
        .await
        .unwrap()
}

async fn start(
    catalog: &MariaDbCatalog,
    owner: &Caller,
    library: &LibraryId,
    id: &str,
    target: &RepresentationRef,
) -> KeywordIndexIntent {
    catalog
        .begin_keyword_index(
            owner,
            library,
            &KeywordIndexRequestId(id.into()),
            target,
            KeywordIndexProfile::V1,
        )
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires a disposable MariaDB server"]
async fn keyword_search_publishes_scoped_terms_and_reopens_read_only_citations() {
    with_test_database(exercise_keyword_search).await;
}

async fn exercise_keyword_search(options: MySqlConnectOptions) {
    let root = tempfile::tempdir().unwrap();
    let pool = MySqlPoolOptions::new()
        .max_connections(8)
        .connect_with(options.clone())
        .await
        .unwrap();
    migrate(&pool).await;
    let catalog = MariaDbCatalog::open(pool.clone(), root.path())
        .await
        .unwrap();
    let owner = caller("owner");
    let reader = caller("reader");
    let other = caller("other-reader");
    let finance = LibraryId("finance".into());
    let sales = LibraryId("sales".into());
    catalog.create_library(&owner, &finance).await.unwrap();
    catalog.create_library(&owner, &sales).await.unwrap();
    for who in [&reader, &other] {
        catalog
            .grant_action(
                &owner,
                &finance,
                &who.principal_id,
                LibraryAction::ReadContent,
            )
            .await
            .unwrap();
    }

    let original = root.path().join("report.docx");
    fs::write(&original, docx(&body("Friday", "initial"))).unwrap();
    let first = import(
        &catalog,
        &owner,
        &finance,
        "r1",
        &fs::read(&original).unwrap(),
    )
    .await;
    let (first_intent, duplicate) = tokio::join!(
        start(&catalog, &owner, &finance, "first", &first),
        start(&catalog, &owner, &finance, "first", &first),
    );
    assert_eq!(first_intent, duplicate);
    assert_eq!(first_intent.generation, 1);
    for conflicting in [
        RepresentationRef {
            source_id: SourceId("other".into()),
            ..first.clone()
        },
        RepresentationRef {
            revision_id: RevisionId("other".into()),
            ..first.clone()
        },
        RepresentationRef {
            representation_id: RepresentationId("other".into()),
            ..first.clone()
        },
    ] {
        assert!(matches!(
            catalog
                .begin_keyword_index(
                    &owner,
                    &finance,
                    &first_intent.request_id,
                    &conflicting,
                    KeywordIndexProfile::V1,
                )
                .await,
            Err(CatalogError::InvalidBinding)
        ));
    }

    // Worker A commits its first batch and is paused while B takes over.
    let (late, already_ready) = catalog
        .begin_attempt(&owner, &first_intent)
        .await
        .unwrap()
        .unwrap();
    assert!(!already_ready);
    let (stale_passages, stale_coverage) =
        catalog.index_representation(&first_intent).await.unwrap();
    assert!(
        catalog
            .write_keyword_batch(&owner, &first_intent, &late, &stale_passages[..2])
            .await
            .unwrap()
    );
    let hidden: Vec<u8> = sqlx::query_scalar(
        "SELECT citation_id FROM keyword_anchor_citations
                                           WHERE fence = 1 AND anchor_id = 2",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let hidden = CitationId(String::from_utf8(hidden).unwrap());
    let selection = stale_passages[1].occurrences[0].selection;
    assert!(matches!(
        catalog
            .read_citation_manifest(&reader, &finance, &hidden)
            .await,
        Err(CatalogError::Unavailable)
    ));
    assert!(matches!(
        catalog
            .resolve_evidence(&reader, &finance, &hidden, None)
            .await,
        Err(CatalogError::Unavailable)
    ));
    assert!(matches!(
        catalog
            .resolve_citation_evidence(&reader, &finance, &hidden, None, &LIMITS)
            .await,
        Err(CitationEvidenceError::Catalog(CatalogError::Unavailable))
    ));
    assert!(matches!(
        catalog
            .save_citation_selection(&reader, &finance, &hidden, selection)
            .await,
        Err(CatalogError::Unavailable)
    ));
    assert!(
        page(&catalog, &reader, &finance, "PO-42")
            .await
            .hits
            .is_empty()
    );

    let winner = catalog
        .stage_keyword_index(&owner, &first_intent)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(winner.fence, 2);
    let p1 = catalog
        .publish_keyword_index(&owner, &winner)
        .await
        .unwrap()
        .unwrap();
    let first_hits = page(&catalog, &reader, &finance, "PO-42").await;
    assert!(
        !catalog
            .write_keyword_batch(&owner, &first_intent, &late, &stale_passages[2..])
            .await
            .unwrap()
    );
    assert_eq!(
        catalog
            .finish_keyword_attempt(&owner, &first_intent, &late, &stale_coverage)
            .await
            .unwrap(),
        Some(winner.clone())
    );
    assert_eq!(page(&catalog, &reader, &finance, "PO-42").await, first_hits);
    assert!(matches!(
        catalog
            .read_citation_manifest(&reader, &finance, &hidden)
            .await,
        Err(CatalogError::Unavailable)
    ));

    assert_eq!(first_hits.hits.len(), 1);
    let hit = &first_hits.hits[0];
    assert_eq!(
        (
            hit.publication_id,
            hit.distinct_terms,
            hit.total_occurrences
        ),
        (p1, 1, 2)
    );
    assert_eq!(hit.passage.text, PROJECT);
    assert_eq!(
        page(&catalog, &reader, &finance, "PO-42 PO-42").await,
        first_hits
    );
    assert!(
        page(&catalog, &reader, &finance, "ZZ-40")
            .await
            .hits
            .is_empty()
    );
    for (term, expected) in [
        ("00123", "budget budget forecast 00123"),
        ("123", "budget forecast forecast 123"),
    ] {
        let hits = page(&catalog, &reader, &finance, term).await.hits;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].passage.text, expected);
    }
    let heading = page(&catalog, &reader, &finance, "HX-12")
        .await
        .hits
        .remove(0);
    assert!(matches!(
        heading.passage.segments[0],
        PassageSegment::Source {
            role: PassageTextRole::Heading,
            ..
        }
    ));
    assert_word(
        &catalog,
        &reader,
        &finance,
        &heading.matches[0].citation_id,
        Some(heading.matches[0].selection),
        (0, 13),
        b"HX-12",
    )
    .await;

    let before_writes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM citation_bindings")
        .fetch_one(&pool)
        .await
        .unwrap();
    let unicode = catalog
        .search_keywords(&reader, &finance, "İ", 2, 1)
        .await
        .unwrap();
    assert_eq!(unicode.hits[0].total_occurrences, 4);
    assert_eq!(unicode.hits[0].matches.len(), 1);
    assert_eq!(unicode.hits[0].passage.text, "\"İ\" İ İ İ");
    assert!(serde_json::to_vec(&unicode).unwrap().len() <= 256 * 1024);
    let unicode_match = &unicode.hits[0].matches[0];
    assert_word(
        &catalog,
        &reader,
        &finance,
        &unicode_match.citation_id,
        Some(unicode_match.selection),
        (6, 1),
        "İ".as_bytes(),
    )
    .await;
    assert_eq!(
        before_writes,
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM citation_bindings")
            .fetch_one(&pool)
            .await
            .unwrap()
    );
    let greek = page(&catalog, &reader, &finance, "ος").await;
    assert_eq!(greek, page(&catalog, &reader, &finance, "ΟΣ").await);
    let sigma = &greek.hits[0].matches[0];
    assert_word(
        &catalog,
        &reader,
        &finance,
        &sigma.citation_id,
        Some(sigma.selection),
        (8, 0),
        "ΟΣ".as_bytes(),
    )
    .await;
    let german = page(&catalog, &reader, &finance, "STRASSE").await;
    let sharp_s = &german.hits[0].matches[0];
    assert_word(
        &catalog,
        &reader,
        &finance,
        &sharp_s.citation_id,
        Some(sharp_s.selection),
        (8, 5),
        "Straße".as_bytes(),
    )
    .await;
    let diagnostics: Vec<u8> = sqlx::query_scalar(
        "SELECT a.coverage_diagnostics FROM keyword_publications p
         JOIN keyword_attempts a USING (request_id, fence) WHERE p.id = ?",
    )
    .bind(p1.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    let diagnostics: serde_json::Value = serde_json::from_slice(&diagnostics).unwrap();
    assert_eq!(diagnostics["skipped_tokens"], 1);
    assert_eq!(diagnostics["diagnostics"][0]["byte_len"], 4100);
    assert!(
        !page(&catalog, &reader, &finance, "scholarly appendix")
            .await
            .hits
            .is_empty()
    );

    let selected = &hit.matches[1];
    let saved = catalog
        .save_citation_selection(&reader, &finance, &selected.citation_id, selected.selection)
        .await
        .unwrap();
    let inside =
        MarkdownByteSpan::from_ordered(selected.selection.start(), selected.selection.start() + 1);
    let narrower = catalog
        .save_citation_selection(&reader, &finance, &saved, inside)
        .await
        .unwrap();
    assert_word(&catalog, &reader, &finance, &narrower, None, (1, 15), b"P").await;
    let widened =
        MarkdownByteSpan::from_ordered(hit.matches[0].selection.start(), selected.selection.end());
    for invalid in [widened, hit.matches[0].selection] {
        assert!(matches!(
            catalog
                .save_citation_selection(&reader, &finance, &saved, invalid)
                .await,
            Err(CatalogError::InvalidBinding)
        ));
    }

    let ranking = page(&catalog, &reader, &finance, "budget forecast").await;
    let sales_body = body("Friday", &"budget ".repeat(200));
    let sales_rep = import(&catalog, &owner, &sales, "r1", &docx(&sales_body)).await;
    let sales_job = start(&catalog, &owner, &sales, "first", &sales_rep).await;
    let sales_stage = catalog
        .stage_keyword_index(&owner, &sales_job)
        .await
        .unwrap()
        .unwrap();
    catalog
        .publish_keyword_index(&owner, &sales_stage)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        page(&catalog, &reader, &finance, "budget forecast").await,
        ranking
    );
    assert!(matches!(
        catalog
            .search_keywords(&reader, &sales, "budget", 1, 1)
            .await,
        Err(KeywordSearchError::Catalog(CatalogError::Unavailable))
    ));

    let second = import(
        &catalog,
        &owner,
        &finance,
        "r2",
        &docx(&body("Thursday", &"forecast ".repeat(200))),
    )
    .await;
    let abandoned = start(&catalog, &owner, &finance, "abandoned", &first).await;
    let in_flight = start(&catalog, &owner, &finance, "in-flight", &first).await;
    let (in_flight_attempt, _) = catalog
        .begin_attempt(&owner, &in_flight)
        .await
        .unwrap()
        .unwrap();
    assert!(
        catalog
            .write_keyword_batch(&owner, &in_flight, &in_flight_attempt, &stale_passages[..2])
            .await
            .unwrap()
    );
    let second_intent = start(&catalog, &owner, &finance, "second", &second).await;
    let retry = start(&catalog, &owner, &finance, "abandoned", &first).await;
    assert_eq!(retry, abandoned);
    assert!(retry.generation < second_intent.generation);
    let counts = staged_counts(&pool).await;
    assert!(
        catalog
            .stage_keyword_index(&owner, &retry)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !catalog
            .write_keyword_batch(&owner, &in_flight, &in_flight_attempt, &stale_passages[2..])
            .await
            .unwrap()
    );
    assert!(
        catalog
            .finish_keyword_attempt(&owner, &in_flight, &in_flight_attempt, &stale_coverage)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(staged_counts(&pool).await, counts);
    catalog
        .begin_attempt(&owner, &second_intent)
        .await
        .unwrap()
        .unwrap();
    assert_keyword_citation_owner(
        &catalog,
        &owner,
        &pool,
        &second_intent,
        [(&sales, &sales_rep), (&finance, &first)],
    )
    .await;
    let second_stage = catalog
        .stage_keyword_index(&owner, &second_intent)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        page(&catalog, &reader, &finance, "budget forecast").await,
        ranking
    );
    let p2 = catalog
        .publish_keyword_index(&owner, &second_stage)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(p1, p2);
    assert!(
        page(&catalog, &reader, &finance, "Thursday")
            .await
            .hits
            .iter()
            .all(|hit| hit.publication_id == p2)
    );
    assert_eq!(
        page(&catalog, &reader, &finance, "Thursday")
            .await
            .hits
            .len(),
        1
    );

    fs::write(&original, b"input replaced").unwrap();
    drop(catalog);
    pool.close().await;
    let child = process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "catalog::keyword::tests::keyword_restart_child",
            "--nocapture",
        ])
        .env("RUSTYBRAIN_KEYWORD_DB", options.get_database().unwrap())
        .env("RUSTYBRAIN_KEYWORD_ROOT", root.path())
        .env("RUSTYBRAIN_KEYWORD_CITATION", &saved.0)
        .env("RUSTYBRAIN_KEYWORD_PUBLICATION", p1.0.to_string())
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(String::from_utf8_lossy(&child.stdout).contains("verified the keyword restart"));

    let pool = MySqlPoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await
        .unwrap();
    let catalog = MariaDbCatalog::open(pool.clone(), root.path())
        .await
        .unwrap();
    revoke_while_saving(&catalog, &pool, &reader, &finance, &saved, inside).await;
    assert!(matches!(
        catalog
            .search_keywords(&reader, &finance, "PO-42", 1, 1)
            .await,
        Err(KeywordSearchError::Catalog(CatalogError::Unavailable))
    ));
    assert!(matches!(
        catalog
            .resolve_citation_evidence(&reader, &finance, &saved, None, &LIMITS)
            .await,
        Err(CitationEvidenceError::Catalog(CatalogError::Unavailable))
    ));
    assert_eq!(
        page(&catalog, &other, &finance, "PO-42").await.hits[0].publication_id,
        p2
    );
    assert_word(&catalog, &other, &finance, &saved, None, (1, 15), b"PO-42").await;
    pool.close().await;
}

#[tokio::test]
#[ignore = "child process for the keyword restart test"]
async fn keyword_restart_child() {
    let Ok(database) = std::env::var("RUSTYBRAIN_KEYWORD_DB") else {
        return;
    };
    let root = PathBuf::from(std::env::var_os("RUSTYBRAIN_KEYWORD_ROOT").unwrap());
    let pool = MySqlPoolOptions::new()
        .connect_with(
            MySqlConnectOptions::new()
                .socket(std::env::var_os("RUSTYBRAIN_MARIADB_TEST_SOCKET").unwrap())
                .username("root")
                .database(&database),
        )
        .await
        .unwrap();
    let catalog = MariaDbCatalog::open(pool, &root).await.unwrap();
    let owner = caller("owner");
    let reader = caller("reader");
    let library = LibraryId("finance".into());
    let saved = CitationId(std::env::var("RUSTYBRAIN_KEYWORD_CITATION").unwrap());
    assert_word(&catalog, &reader, &library, &saved, None, (1, 15), b"PO-42").await;
    let target = RepresentationRef {
        source_id: SourceId("report".into()),
        revision_id: RevisionId("r1".into()),
        representation_id: RepresentationId("word".into()),
    };
    let prior = PublicationId(
        std::env::var("RUSTYBRAIN_KEYWORD_PUBLICATION")
            .unwrap()
            .parse()
            .unwrap(),
    );
    let recovered = start(&catalog, &owner, &library, "first", &target).await;
    let staged = catalog
        .stage_keyword_index(&owner, &recovered)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        catalog
            .publish_keyword_index(&owner, &staged)
            .await
            .unwrap(),
        Some(prior)
    );
    let hits = page(&catalog, &reader, &library, "Thursday").await.hits;
    assert_eq!(hits.len(), 1);
    assert_ne!(hits[0].publication_id, prior);
    println!("verified the keyword restart");
}

async fn assert_word(
    catalog: &MariaDbCatalog,
    reader: &Caller,
    library: &LibraryId,
    citation: &CitationId,
    selection: Option<MarkdownByteSpan>,
    (paragraph, start): (u32, u64),
    expected: &[u8],
) {
    let evidence = catalog
        .resolve_citation_evidence(reader, library, citation, selection, &LIMITS)
        .await
        .unwrap();
    let [fragment] = evidence.fragments.as_slice() else {
        panic!("{evidence:?}")
    };
    assert_eq!(
        fragment.location.locator.address["part"],
        "/word/document.xml"
    );
    assert_eq!(fragment.location.locator.address["paragraph"], paragraph);
    assert_eq!(fragment.payload.bytes, expected);
    assert_eq!(fragment.precision, EvidencePrecision::Exact);
    let span = fragment.text_bytes.unwrap();
    assert_eq!(
        (span.start(), span.end()),
        (start, start + expected.len() as u64)
    );
}

async fn revoke_while_saving(
    catalog: &MariaDbCatalog,
    pool: &MySqlPool,
    reader: &Caller,
    library: &LibraryId,
    citation: &CitationId,
    selection: MarkdownByteSpan,
) {
    let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM citation_bindings")
        .fetch_one(pool)
        .await
        .unwrap();
    let (original, verified) = catalog
        .prepare_citation_save(reader, library, citation, selection)
        .await
        .unwrap();
    catalog
        .revoke_action(
            &caller("owner"),
            library,
            &reader.principal_id,
            LibraryAction::ReadContent,
        )
        .await
        .unwrap();
    let result = catalog
        .commit_citation_save(reader, original, selection, verified)
        .await;
    assert!(matches!(result, Err(CatalogError::Unavailable)));
    assert_eq!(
        before,
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM citation_bindings")
            .fetch_one(pool)
            .await
            .unwrap()
    );
}

#[tokio::test]
#[ignore = "requires a disposable MariaDB server"]
async fn keyword_search_bounds_the_compact_json_prefix() {
    with_test_database(exercise_response_budget).await;
}

async fn exercise_response_budget(options: MySqlConnectOptions) {
    let root = tempfile::tempdir().unwrap();
    let pool = MySqlPoolOptions::new().connect_with(options).await.unwrap();
    migrate(&pool).await;
    let catalog = MariaDbCatalog::open(pool.clone(), root.path())
        .await
        .unwrap();
    let owner = caller("owner");
    let library = LibraryId("budget".into());
    catalog.create_library(&owner, &library).await.unwrap();
    let paragraph = format!(
        "<w:p><w:r><w:t>&quot;İ&quot; {}{}</w:t></w:r></w:p>",
        "İ ".repeat(90),
        "z".repeat(3600)
    );
    let original = docx(&paragraph.repeat(50));
    let target = import(&catalog, &owner, &library, "r1", &original).await;
    let intent = start(&catalog, &owner, &library, "budget", &target).await;
    let ready = catalog
        .stage_keyword_index(&owner, &intent)
        .await
        .unwrap()
        .unwrap();
    catalog
        .publish_keyword_index(&owner, &ready)
        .await
        .unwrap()
        .unwrap();

    let baseline = catalog
        .search_keywords(&owner, &library, "İ", 50, 1)
        .await
        .unwrap();
    assert_eq!(baseline.hits.len(), 50);
    assert!(!baseline.more_hits);
    let capped = page(&catalog, &owner, &library, "i\u{307}").await;
    assert!(capped.more_hits);
    assert!(!capped.hits.is_empty());
    assert!(capped.hits.len() < 50);
    assert!(serde_json::to_vec(&capped).unwrap().len() <= 256 * 1024);
    for (hit, first) in capped.hits.iter().zip(&baseline.hits) {
        assert_eq!(hit.passage, first.passage);
        assert_eq!(hit.matches[0], first.matches[0]);
        assert_eq!(hit.distinct_terms, 1);
        assert_eq!(hit.total_occurrences, 91);
        assert!((1..=32).contains(&hit.matches.len()));
    }
    let matched = &capped.hits[0].matches[0];
    assert_word(
        &catalog,
        &owner,
        &library,
        &matched.citation_id,
        Some(matched.selection),
        (0, 1),
        "İ".as_bytes(),
    )
    .await;
    pool.close().await;
}

async fn staged_counts(pool: &MySqlPool) -> (i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM keyword_attempts),
                           (SELECT COUNT(*) FROM keyword_passages),
                           (SELECT COUNT(*) FROM keyword_occurrences),
                           (SELECT COUNT(*) FROM keyword_anchor_citations)",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn assert_keyword_citation_owner(
    catalog: &MariaDbCatalog,
    owner: &Caller,
    pool: &MySqlPool,
    intent: &KeywordIndexIntent,
    foreign_targets: [(&LibraryId, &RepresentationRef); 2],
) {
    let (request, fence): (u64, u64) = sqlx::query_as(
        "SELECT id, fence FROM keyword_requests WHERE workspace_id = ? AND library_id = ? AND request_key = ?",
    ).bind(intent.workspace_id.0.as_bytes()).bind(intent.library_id.0.as_bytes())
        .bind(intent.request_id.0.as_bytes()).fetch_one(pool).await.unwrap();
    for (library, target) in foreign_targets {
        let citation = catalog
            .issue_citation(
                owner,
                library,
                &target.source_id,
                &target.revision_id,
                &target.representation_id,
                AnchorId(1),
            )
            .await
            .unwrap();
        for (claimed_library, claimed_target, expected) in [
            (
                &intent.library_id,
                &intent.target,
                "keyword_citation_binding_owner",
            ),
            (library, target, "keyword_citation_request_owner"),
        ] {
            let error = sqlx::query(
                "INSERT INTO keyword_anchor_citations
                 (request_id, fence, anchor_id, citation_id, workspace_id, library_id,
                  source_id, revision_id, representation_id)
                 VALUES (?, ?, 1, ?, ?, ?, ?, ?, ?)",
            )
            .bind(request)
            .bind(fence)
            .bind(citation.0.as_bytes())
            .bind(owner.workspace_id.0.as_bytes())
            .bind(claimed_library.0.as_bytes())
            .bind(claimed_target.source_id.0.as_bytes())
            .bind(claimed_target.revision_id.0.as_bytes())
            .bind(claimed_target.representation_id.0.as_bytes())
            .execute(pool)
            .await
            .unwrap_err();
            let error = error.as_database_error().unwrap();
            assert!(error.is_foreign_key_violation(), "{error}");
            assert!(error.message().contains(expected), "{error}");
        }
    }
}

#[tokio::test]
#[ignore = "requires a disposable MariaDB server"]
async fn keyword_publication_checks_delegated_authority_and_profile() {
    with_test_database(exercise_delegated_publication).await;
}

async fn exercise_delegated_publication(options: MySqlConnectOptions) {
    let root = tempfile::tempdir().unwrap();
    let pool = MySqlPoolOptions::new().connect_with(options).await.unwrap();
    migrate(&pool).await;
    let catalog = MariaDbCatalog::open(pool.clone(), root.path())
        .await
        .unwrap();
    let owner = caller("owner");
    let requester = caller("requester");
    let worker = caller("worker");
    let library = LibraryId("delegated".into());
    catalog.create_library(&owner, &library).await.unwrap();
    for principal in [&requester, &worker] {
        catalog
            .grant_action(
                &owner,
                &library,
                &principal.principal_id,
                LibraryAction::MaintainContent,
            )
            .await
            .unwrap();
    }
    let first = import(
        &catalog,
        &owner,
        &library,
        "r1",
        &docx("<w:p><w:r><w:t>document first</w:t></w:r></w:p>"),
    )
    .await;
    let original = start(&catalog, &owner, &library, "initial", &first).await;
    let ready = catalog
        .stage_keyword_index(&owner, &original)
        .await
        .unwrap()
        .unwrap();
    let first_publication = catalog
        .publish_keyword_index(&owner, &ready)
        .await
        .unwrap()
        .unwrap();

    let second = import(
        &catalog,
        &owner,
        &library,
        "r2",
        &docx("<w:p><w:r><w:t>document second</w:t></w:r></w:p>"),
    )
    .await;
    let delegated = start(&catalog, &requester, &library, "delegated", &second).await;
    catalog
        .revoke_action(
            &owner,
            &library,
            &requester.principal_id,
            LibraryAction::MaintainContent,
        )
        .await
        .unwrap();
    let counts = staged_counts(&pool).await;
    assert!(matches!(
        catalog.stage_keyword_index(&worker, &delegated).await,
        Err(CatalogError::Unavailable)
    ));
    assert_eq!(staged_counts(&pool).await, counts);

    catalog
        .grant_action(
            &owner,
            &library,
            &requester.principal_id,
            LibraryAction::MaintainContent,
        )
        .await
        .unwrap();
    let ready = catalog
        .stage_keyword_index(&worker, &delegated)
        .await
        .unwrap()
        .unwrap();
    catalog
        .revoke_action(
            &owner,
            &library,
            &requester.principal_id,
            LibraryAction::MaintainContent,
        )
        .await
        .unwrap();
    assert!(matches!(
        catalog.publish_keyword_index(&worker, &ready).await,
        Err(CatalogError::Unavailable)
    ));
    assert_eq!(
        page(&catalog, &owner, &library, "document").await.hits[0].publication_id,
        first_publication
    );

    let incompatible = start(&catalog, &worker, &library, "incompatible", &second).await;
    let ready = catalog
        .stage_keyword_index(&worker, &incompatible)
        .await
        .unwrap()
        .unwrap();
    sqlx::query(
        "UPDATE keyword_requests SET unicode_profile = 'other-tokenizer'
                 WHERE workspace_id = ? AND library_id = ? AND request_key = ?",
    )
    .bind(owner.workspace_id.0.as_bytes())
    .bind(library.0.as_bytes())
    .bind(incompatible.request_id.0.as_bytes())
    .execute(&pool)
    .await
    .unwrap();
    let error = catalog
        .publish_keyword_index(&worker, &ready)
        .await
        .unwrap_err();
    assert_eq!(
        error.source().unwrap().to_string(),
        "invalid source input: keyword tokenizer profile is unavailable"
    );
    let hits = page(&catalog, &owner, &library, "document").await.hits;
    assert_eq!(hits[0].publication_id, first_publication);
    assert_eq!(hits[0].passage.text, "document first");

    let compatible = start(&catalog, &worker, &library, "compatible", &second).await;
    let ready = catalog
        .stage_keyword_index(&worker, &compatible)
        .await
        .unwrap()
        .unwrap();
    let second_publication = catalog
        .publish_keyword_index(&worker, &ready)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        page(&catalog, &owner, &library, "document").await.hits[0].publication_id,
        second_publication
    );
    pool.close().await;
}
