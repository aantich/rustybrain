use super::*;
pub(super) mod docx_import;
mod markdown_import;
mod native;
use sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions};
use std::{
    cell::Cell,
    fs,
    future::Future,
    panic, process,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

static TEST_DATABASE_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const INITIAL_SCHEMA: &str = include_str!("../../migrations/0001_catalog.sql");
const REVISION_IDENTITY_MIGRATION: &str =
    include_str!("../../migrations/0002_source_revision_identity.sql");
const CITATION_SELECTION_MIGRATION: &str =
    include_str!("../../migrations/0003_citation_selection.sql");
const KEYWORD_SEARCH_MIGRATION: &str = include_str!("../../migrations/0004_keyword_search.sql");

pub(super) async fn migrate(pool: &MySqlPool) {
    sqlx::raw_sql(INITIAL_SCHEMA).execute(pool).await.unwrap();
    migrate_revision_identity(pool).await;
    sqlx::raw_sql(CITATION_SELECTION_MIGRATION)
        .execute(pool)
        .await
        .unwrap();
    sqlx::raw_sql(KEYWORD_SEARCH_MIGRATION)
        .execute(pool)
        .await
        .unwrap();
}

async fn migrate_revision_identity(pool: &MySqlPool) {
    // DELIMITER belongs to the MariaDB client, so send the trigger body as
    // one statement when applying the same migration through SQLx.
    let (columns, trigger) = REVISION_IDENTITY_MIGRATION
        .split_once("\nDELIMITER //\n")
        .unwrap();
    let trigger = trigger.trim_end().strip_suffix("//\nDELIMITER ;").unwrap();
    sqlx::raw_sql(columns).execute(pool).await.unwrap();
    sqlx::raw_sql(trigger).execute(pool).await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable MariaDB server"]
async fn mariadb_catalog_reopens_verified_manifests_with_current_grants() {
    with_test_database(exercise_catalog).await;
}

pub(super) async fn with_test_database<F>(exercise: impl FnOnce(MySqlConnectOptions) -> F)
where
    F: Future<Output = ()> + 'static,
{
    let socket = std::env::var_os("RUSTYBRAIN_MARIADB_TEST_SOCKET")
        .expect("set RUSTYBRAIN_MARIADB_TEST_SOCKET to a disposable MariaDB server's socket");
    let options = MySqlConnectOptions::new().socket(socket).username("root");
    let administrator = MySqlPoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
        .expect("connect on the test socket");
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sequence = TEST_DATABASE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let database = format!("rb_catalog_api_{}_{timestamp}_{sequence}", process::id());
    sqlx::query(&format!("CREATE DATABASE {database}"))
        .execute(&administrator)
        .await
        .expect("create disposable database");
    let catalog_options = options.database(&database);

    let result = tokio::task::LocalSet::new()
        .run_until(async { tokio::task::spawn_local(exercise(catalog_options)).await })
        .await;
    sqlx::query(&format!("DROP DATABASE {database}"))
        .execute(&administrator)
        .await
        .expect("remove test database");
    administrator.close().await;
    if let Err(error) = result {
        panic::resume_unwind(error.into_panic());
    }
}

async fn exercise_catalog(options: MySqlConnectOptions) {
    let root = tempfile::tempdir().expect("temporary package root");
    let pool = MySqlPoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
        .unwrap();
    migrate(&pool).await;

    let catalog = MariaDbCatalog::open(pool.clone(), root.path())
        .await
        .unwrap();
    let owner = caller("owner");
    let reader = caller("reader");
    let both = caller("both");
    let finance = LibraryId("Finance".into());
    let sales = LibraryId("Sales".into());
    catalog.create_library(&owner, &finance).await.unwrap();
    catalog.create_library(&owner, &sales).await.unwrap();
    for (library, principal, action) in [
        (&finance, &reader.principal_id, LibraryAction::ReadContent),
        (&finance, &reader.principal_id, LibraryAction::ReadContent),
        (
            &finance,
            &reader.principal_id,
            LibraryAction::MaintainContent,
        ),
        (&finance, &both.principal_id, LibraryAction::ReadContent),
        (&sales, &both.principal_id, LibraryAction::ReadContent),
    ] {
        catalog
            .grant_action(&owner, library, principal, action)
            .await
            .unwrap();
    }
    assert!(matches!(
        catalog
            .grant_action(
                &reader,
                &finance,
                &reader.principal_id,
                LibraryAction::ManageAccess
            )
            .await,
        Err(CatalogError::Unavailable)
    ));

    let identical_input = b"> A &#42; B\n";
    let finance_manifest = br#"{"fixture":"Finance original","anchor":1}"#;
    let sales_manifest = br#"{"fixture":"Sales original","anchor":1}"#;
    let finance_package = fixture(
        root.path(),
        &finance,
        "r1",
        "finance-original",
        identical_input,
        finance_manifest,
    );
    let sales_package = fixture(
        root.path(),
        &sales,
        "r1",
        "sales-original",
        identical_input,
        sales_manifest,
    );
    assert_eq!(
        finance_package.revision.sha256,
        sales_package.revision.sha256
    );
    assert!(matches!(
        catalog.register_package(&reader, &sales_package).await,
        Err(CatalogError::Unavailable)
    ));
    catalog
        .register_package(&owner, &finance_package)
        .await
        .unwrap();
    catalog
        .register_package(&owner, &sales_package)
        .await
        .unwrap();
    let mut reprocessed = fixture(
        root.path(),
        &finance,
        "r1",
        "finance-reprocessed",
        identical_input,
        br#"{"fixture":"Finance reparsed"}"#,
    );
    reprocessed.anchor_ids = (1..=600).map(AnchorId).collect();
    catalog
        .register_package(&owner, &reprocessed)
        .await
        .unwrap();
    catalog
        .register_package(&owner, &reprocessed)
        .await
        .unwrap();
    let anchor_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM representation_anchors WHERE representation_id = 'finance-reprocessed'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(anchor_count, 600);
    let conflicting = fixture(
        root.path(),
        &finance,
        "r1",
        "finance-conflicting",
        b"> A &#43; B\n",
        br#"{"fixture":"Finance conflicting revision"}"#,
    );
    assert_eq!(
        conflicting.revision.byte_len,
        finance_package.revision.byte_len
    );
    assert!(matches!(
        catalog.register_package(&owner, &conflicting).await,
        Err(CatalogError::InvalidBinding)
    ));
    let mut wrong_length = reprocessed;
    wrong_length.revision.byte_len += 1;
    assert!(matches!(
        catalog.register_package(&owner, &wrong_length).await,
        Err(CatalogError::InvalidBinding)
    ));

    let anchor = AnchorId(1);
    let source = &finance_package.revision.source_id;
    let old_revision = &finance_package.revision.revision_id;
    assert!(matches!(
        catalog
            .issue_citation(
                &owner,
                &finance,
                source,
                old_revision,
                &sales_package.representation_id,
                anchor
            )
            .await,
        Err(CatalogError::InvalidBinding)
    ));
    let finance_citation = catalog
        .issue_citation(
            &owner,
            &finance,
            source,
            old_revision,
            &finance_package.representation_id,
            anchor,
        )
        .await
        .unwrap();
    let sales_citation = catalog
        .issue_citation(
            &owner,
            &sales,
            source,
            old_revision,
            &sales_package.representation_id,
            anchor,
        )
        .await
        .unwrap();
    assert_ne!(finance_citation, sales_citation);

    drop(catalog);
    pool.close().await;

    let pool = MySqlPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    let catalog = MariaDbCatalog::open(pool.clone(), root.path())
        .await
        .unwrap();
    assert_eq!(
        catalog
            .read_citation_manifest(&reader, &finance, &finance_citation)
            .await
            .unwrap(),
        (anchor, finance_manifest.to_vec()),
    );
    assert_eq!(
        catalog
            .read_citation_manifest(&both, &sales, &sales_citation)
            .await
            .unwrap(),
        (anchor, sales_manifest.to_vec()),
    );
    let unknown = CitationId("unknown".into());
    let wrong_workspace = Caller {
        workspace_id: WorkspaceId("elsewhere".into()),
        ..both.clone()
    };
    for (who, library, citation) in [
        (&reader, &sales, &sales_citation),
        (&reader, &finance, &sales_citation),
        (&both, &finance, &sales_citation),
        (&both, &finance, &unknown),
        (&wrong_workspace, &finance, &finance_citation),
    ] {
        assert!(matches!(
            catalog.read_citation_manifest(who, library, citation).await,
            Err(CatalogError::Unavailable)
        ));
    }

    let replacement_manifest = br#"{"fixture":"Finance replacement","anchor":1}"#;
    let replacement = fixture(
        root.path(),
        &finance,
        "r2",
        "finance-replaced",
        b"changed",
        replacement_manifest,
    );
    catalog
        .register_package(&owner, &replacement)
        .await
        .unwrap();
    let replacement_citation = catalog
        .issue_citation(
            &owner,
            &finance,
            source,
            &replacement.revision.revision_id,
            &replacement.representation_id,
            anchor,
        )
        .await
        .unwrap();
    assert_eq!(
        catalog
            .read_citation_manifest(&reader, &finance, &replacement_citation)
            .await
            .unwrap(),
        (anchor, replacement_manifest.to_vec()),
    );
    // The delivery hook runs after the first lookup, then commits revocation
    // before returning its payload to the common authorization path.
    let revoked_during_read = catalog
        .read_authorized(
            &reader,
            &finance,
            &finance_citation,
            async |anchor, directory, digest, _| {
                let manifest = catalog.read_manifest(&directory, &digest).await?;
                catalog
                    .revoke_action(
                        &owner,
                        &finance,
                        &reader.principal_id,
                        LibraryAction::ReadContent,
                    )
                    .await?;
                Ok((anchor, manifest))
            },
        )
        .await;
    assert!(matches!(
        revoked_during_read,
        Err(CatalogError::Unavailable)
    ));
    assert!(matches!(
        catalog
            .read_citation_manifest(&reader, &finance, &finance_citation)
            .await,
        Err(CatalogError::Unavailable)
    ));
    assert_eq!(
        catalog
            .read_citation_manifest(&both, &finance, &finance_citation)
            .await
            .unwrap(),
        (anchor, finance_manifest.to_vec()),
    );

    // Authority is checked before touching the artifact, even when it is damaged.
    fs::write(
        root.path()
            .join(finance_package.relative_directory)
            .join("manifest.json"),
        b"changed",
    )
    .unwrap();
    assert!(matches!(
        catalog
            .read_citation_manifest(&reader, &finance, &finance_citation)
            .await,
        Err(CatalogError::Unavailable)
    ));
    let error = catalog
        .read_citation_manifest(&both, &finance, &finance_citation)
        .await
        .unwrap_err();
    assert!(
        error
            .source()
            .and_then(|source| source.downcast_ref::<io::Error>())
            .is_some_and(|error| error.kind() == io::ErrorKind::InvalidData)
    );
    pool.close().await;
}

pub(super) fn caller(principal: &str) -> Caller {
    Caller {
        workspace_id: WorkspaceId("test-workspace".into()),
        principal_id: PrincipalId(principal.into()),
    }
}

fn fixture(
    root: &Path,
    library: &LibraryId,
    revision: &str,
    representation: &str,
    source: &[u8],
    manifest: &[u8],
) -> VerifiedPackage {
    let relative_directory = PathBuf::from(representation);
    let directory = root.join(&relative_directory);
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("manifest.json"), manifest).unwrap();
    // The fixture supplies the verifier's output. The seal format and the
    // public package verifier are reviewed independently of these catalog checks.
    VerifiedPackage {
        workspace_id: caller("owner").workspace_id,
        revision: SourceRevision {
            library_id: library.clone(),
            source_id: SourceId("same-document".into()),
            revision_id: RevisionId(revision.into()),
            filename: Some("same.md".into()),
            media_type_hint: Some("text/markdown".into()),
            byte_len: source.len() as u64,
            sha256: Sha256::digest(source).into(),
        },
        representation_id: RepresentationId(representation.into()),
        relative_directory,
        manifest_sha256: Sha256::digest(manifest).into(),
        anchor_ids: vec![AnchorId(1)],
    }
}

const PLAIN_INPUT: &[u8] = "A!B\r\ncafé\r\n".as_bytes();
const MARKDOWN_INPUT: &[u8] = b"> A &#42; B\n\n[label][id]\n\n[id]: /first\n[id]: /second\n";

#[tokio::test]
#[ignore = "requires a disposable MariaDB server"]
async fn mariadb_catalog_rolls_back_an_import_cancelled_while_waiting_for_its_grant_lock() {
    with_test_database(exercise_cancelled_registration).await;
}

async fn exercise_cancelled_registration(options: MySqlConnectOptions) {
    let root = tempfile::tempdir().unwrap();
    let pool = MySqlPoolOptions::new()
        .max_connections(3)
        .connect_with(options)
        .await
        .unwrap();
    migrate(&pool).await;
    let catalog = MariaDbCatalog::open(pool.clone(), root.path())
        .await
        .unwrap();
    let owner = caller("owner");
    let library = LibraryId("locked".into());
    catalog.create_library(&owner, &library).await.unwrap();

    let original = b"March: 10";
    let revision = SourceRevision {
        library_id: library.clone(),
        source_id: SourceId("document".into()),
        revision_id: RevisionId("first".into()),
        filename: Some("text.txt".into()),
        media_type_hint: None,
        byte_len: original.len() as u64,
        sha256: Sha256::digest(original).into(),
    };
    let representation = RepresentationId("text".into());
    let relative = Path::new("document");
    let cancelled = Cell::new(false);
    let context = ParseContext {
        max_input_bytes: 4096,
        max_buffered_text_bytes: 4096,
        max_blocks: 20,
        max_diagnostics: 10,
        max_diagnostic_bytes: 1024,
        max_coverage_ranges: 10,
        is_cancelled: &|| cancelled.get(),
    };

    let mut blocker = pool.begin().await.unwrap();
    let blocker_id: u64 = sqlx::query_scalar("SELECT CONNECTION_ID()")
        .fetch_one(&mut *blocker)
        .await
        .unwrap();
    require_action(
        &mut blocker,
        &owner,
        &library,
        LibraryAction::MaintainContent,
    )
    .await
    .unwrap();
    let import = catalog.import_package(
        &owner,
        &revision,
        &representation,
        relative,
        original,
        &context,
    );
    let cancel_when_blocked = async {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let waiters: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM information_schema.INNODB_LOCK_WAITS w
                     JOIN information_schema.INNODB_TRX b ON b.trx_id = w.blocking_trx_id
                     WHERE b.trx_mysql_thread_id = ?",
                )
                .bind(blocker_id)
                .fetch_one(&pool)
                .await
                .unwrap();
                if waiters > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        })
        .await
        .expect("registration should wait on the held grant lock");
        cancelled.set(true);
        blocker.rollback().await.unwrap();
    };
    let (result, ()) = tokio::join!(import, cancel_when_blocked);
    let error = result.err().expect("cancelled import returned success");
    assert!(matches!(
        error
            .source()
            .and_then(|error| error.downcast_ref::<crate::IntakeError>()),
        Some(crate::IntakeError::Cancelled)
    ));

    let rows: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM sources), (SELECT COUNT(*) FROM source_revisions),
                (SELECT COUNT(*) FROM representations), (SELECT COUNT(*) FROM representation_anchors)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, (0, 0, 0, 0));
    cancelled.set(false);
    catalog
        .import_package(
            &owner,
            &revision,
            &representation,
            relative,
            original,
            &context,
        )
        .await
        .unwrap();
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable MariaDB server"]
async fn mariadb_catalog_recovers_an_import_cancelled_after_installation() {
    with_test_database(exercise_interrupted_import).await;
}

async fn exercise_interrupted_import(options: MySqlConnectOptions) {
    let root = tempfile::tempdir().unwrap();
    let pool = MySqlPoolOptions::new().connect_with(options).await.unwrap();
    migrate(&pool).await;
    let catalog = MariaDbCatalog::open(pool.clone(), root.path())
        .await
        .unwrap();
    let owner = caller("owner");
    let library = LibraryId("recovery".into());
    catalog.create_library(&owner, &library).await.unwrap();

    let original: &[u8] = b"March: 10";
    for (name, corrected) in [("identical", false), ("corrected", true)] {
        let relative = Path::new(name);
        let installed = crate::package::scoped_package_path(
            &catalog.package_root,
            &owner.workspace_id,
            &library,
            relative,
        )
        .unwrap();
        let is_cancelled = || catalog.package_root.join(&installed).is_dir();
        let mut revision = SourceRevision {
            library_id: library.clone(),
            source_id: SourceId(name.into()),
            revision_id: RevisionId("original".into()),
            filename: Some("text.txt".into()),
            media_type_hint: None,
            byte_len: original.len() as u64,
            sha256: Sha256::digest(original).into(),
        };
        let representation = RepresentationId("text".into());
        let context = ParseContext {
            max_input_bytes: 4096,
            max_buffered_text_bytes: 4096,
            max_blocks: 20,
            max_diagnostics: 10,
            max_diagnostic_bytes: 1024,
            max_coverage_ranges: 10,
            is_cancelled: &is_cancelled,
        };
        let error = catalog
            .import_package(
                &owner,
                &revision,
                &representation,
                relative,
                original,
                &context,
            )
            .await
            .err()
            .unwrap();
        assert!(matches!(
            error
                .source()
                .and_then(|error| error.downcast_ref::<crate::IntakeError>()),
            Some(crate::IntakeError::Cancelled)
        ));
        assert!(is_cancelled());
        assert!(matches!(
            catalog
                .issue_citation(
                    &owner,
                    &library,
                    &revision.source_id,
                    &revision.revision_id,
                    &representation,
                    AnchorId(1),
                )
                .await,
            Err(CatalogError::InvalidBinding)
        ));

        let (retry_path, retry_original) = if corrected {
            (Path::new("corrected-retry"), &b"March: 20"[..])
        } else {
            (relative, original)
        };
        revision.sha256 = Sha256::digest(retry_original).into();
        let retry_context = ParseContext {
            is_cancelled: &|| false,
            ..context
        };
        let package = catalog
            .import_package(
                &owner,
                &revision,
                &representation,
                retry_path,
                retry_original,
                &retry_context,
            )
            .await
            .unwrap();
        let citation = catalog
            .issue_citation(
                &owner,
                &library,
                &revision.source_id,
                &revision.revision_id,
                &representation,
                package.anchor_ids()[0],
            )
            .await
            .unwrap();
        let evidence = catalog
            .open_evidence(&owner, &library, &citation, None)
            .await
            .unwrap();
        assert_eq!(evidence[0].1, retry_original);
    }
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable MariaDB server"]
async fn mariadb_catalog_package_round_trip_survives_inspector_restart() {
    with_test_database(exercise_package_restart).await;
}

async fn exercise_package_restart(options: MySqlConnectOptions) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("packages");
    fs::create_dir(&root).unwrap();
    let pool = MySqlPoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
        .unwrap();
    migrate(&pool).await;
    let catalog = MariaDbCatalog::open(pool.clone(), &root).await.unwrap();
    let library = LibraryId("finance".into());
    let owner = caller("owner");
    let reader = caller("reader");
    catalog.create_library(&owner, &library).await.unwrap();
    catalog
        .grant_action(
            &owner,
            &library,
            &reader.principal_id,
            LibraryAction::ReadContent,
        )
        .await
        .unwrap();
    let mut citations = Vec::new();
    for (name, input) in [("plain.txt", PLAIN_INPUT), ("note.md", MARKDOWN_INPUT)] {
        let input_file = directory.path().join(name);
        fs::write(&input_file, input).unwrap();
        let original = fs::read(&input_file).unwrap();
        let revision = SourceRevision {
            library_id: library.clone(),
            source_id: SourceId(name.into()),
            revision_id: RevisionId("captured".into()),
            filename: Some(name.into()),
            media_type_hint: None,
            byte_len: original.len() as u64,
            sha256: Sha256::digest(&original).into(),
        };
        let representation = RepresentationId(format!("{name}-representation"));
        let context = crate::ParseContext {
            max_input_bytes: 4096,
            max_buffered_text_bytes: 4096,
            max_blocks: 20,
            max_diagnostics: 10,
            max_diagnostic_bytes: 1024,
            max_coverage_ranges: 10,
            is_cancelled: &|| false,
        };
        let relative = Path::new(name);
        let package = catalog
            .import_package(
                &owner,
                &revision,
                &representation,
                relative,
                &original,
                &context,
            )
            .await
            .unwrap();
        let retried = catalog
            .import_package(
                &owner,
                &revision,
                &representation,
                relative,
                &original,
                &context,
            )
            .await
            .unwrap();
        assert_eq!(retried.anchor_ids(), package.anchor_ids());
        let metadata =
            fs::read(root.join(&package.relative_directory).join("manifest.json")).unwrap();
        let rendered =
            fs::read_to_string(root.join(&package.relative_directory).join("content.md")).unwrap();
        let (anchor_id, selection) = if name.ends_with(".txt") {
            let manifest: PackageManifest = serde_json::from_slice(&metadata).unwrap();
            let anchor = &manifest.anchors[0];
            let unicode_anchor = manifest
                .anchors
                .iter()
                .find(|anchor| anchor.markdown.start() <= 8 && anchor.markdown.end() >= 9)
                .unwrap();
            for (anchor_id, start, end, coordinates) in [
                (anchor.id, 1, 2, rendered.as_str()),   // generated backslash
                (anchor.id, 2, 2, rendered.as_str()),   // empty
                (anchor.id, 0, 5, rendered.as_str()),   // outside the anchor
                (unicode_anchor.id, 8, 9, "123456789"), // splits the UTF-8 encoding of é
            ] {
                assert!(matches!(
                    catalog
                        .issue_citation_for_selection(
                            &owner,
                            &library,
                            &revision.source_id,
                            &revision.revision_id,
                            &representation,
                            CitationSelection {
                                anchor_id,
                                markdown: MarkdownByteSpan::new(start, end, coordinates).unwrap()
                            },
                        )
                        .await,
                    Err(CatalogError::InvalidBinding)
                ));
            }
            (anchor.id, MarkdownByteSpan::new(2, 4, &rendered).unwrap())
        } else {
            let manifest: crate::PackageManifestV2 = serde_json::from_slice(&metadata).unwrap();
            assert_eq!(manifest.schema_version, 2);
            let selection = MarkdownByteSpan::new(4, 9, &rendered).unwrap();
            let anchor = manifest
                .anchors
                .iter()
                .find(|anchor| anchor.markdown.is_some_and(|span| span.contains(selection)))
                .unwrap();
            (anchor.id, selection)
        };
        assert!(package.anchor_ids().contains(&anchor_id));
        citations.push(
            catalog
                .issue_citation_for_selection(
                    &owner,
                    &library,
                    &revision.source_id,
                    &revision.revision_id,
                    &representation,
                    CitationSelection {
                        anchor_id,
                        markdown: selection,
                    },
                )
                .await
                .unwrap(),
        );
        fs::write(&input_file, b"replacement with different contents").unwrap();
    }
    drop(catalog);
    pool.close().await;

    let restarted = process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "catalog::tests::package_inspector_restart_child",
            "--nocapture",
        ])
        .env(
            "RUSTYBRAIN_INSPECTOR_TEST_DATABASE",
            options.get_database().unwrap(),
        )
        .env("RUSTYBRAIN_INSPECTOR_TEST_ROOT", &root)
        .env("RUSTYBRAIN_INSPECTOR_TEST_PLAIN", &citations[0].0)
        .env("RUSTYBRAIN_INSPECTOR_TEST_MARKDOWN", &citations[1].0)
        .output()
        .expect("restart the inspector in a fresh process");
    assert!(
        restarted.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&restarted.stdout),
        String::from_utf8_lossy(&restarted.stderr),
    );
    assert!(
        String::from_utf8_lossy(&restarted.stdout).contains("Verified both reopened selections")
    );
}

#[tokio::test]
#[ignore = "child process for the MariaDB inspector restart test"]
async fn package_inspector_restart_child() {
    let Some(database) = std::env::var_os("RUSTYBRAIN_INSPECTOR_TEST_DATABASE") else {
        return;
    };
    let root = PathBuf::from(std::env::var_os("RUSTYBRAIN_INSPECTOR_TEST_ROOT").unwrap());
    let plain = CitationId(std::env::var("RUSTYBRAIN_INSPECTOR_TEST_PLAIN").unwrap());
    let markdown = CitationId(std::env::var("RUSTYBRAIN_INSPECTOR_TEST_MARKDOWN").unwrap());
    let pool = MySqlPoolOptions::new()
        .max_connections(1)
        .connect_with(
            MySqlConnectOptions::new()
                .socket(std::env::var_os("RUSTYBRAIN_MARIADB_TEST_SOCKET").unwrap())
                .username("root")
                .database(database.to_str().unwrap()),
        )
        .await
        .unwrap();
    let catalog = MariaDbCatalog::open(pool.clone(), &root).await.unwrap();
    let library = LibraryId("finance".into());
    let reader = caller("reader");

    let (plain_anchor, plain_manifest) = catalog
        .read_citation_manifest(&reader, &library, &plain)
        .await
        .unwrap();
    let plain_manifest: PackageManifest = serde_json::from_slice(&plain_manifest).unwrap();
    assert_eq!(plain_manifest.source_format, crate::SourceFormat::PlainText);
    let run = &plain_manifest
        .anchors
        .iter()
        .find(|anchor| anchor.id == plain_anchor)
        .unwrap()
        .runs[1];
    assert_eq!((run.visible.start(), run.visible.end()), (1, 3));
    assert_eq!((run.markdown.start(), run.markdown.end()), (2, 4));
    assert_eq!((run.source.span().start(), run.source.span().end()), (1, 3));
    let plain_text = "A\\!B\ncafé";
    let (_, relative, _, _) = catalog
        .citation_location(&reader, &library, &plain)
        .await
        .unwrap();
    let inspected_bytes: u64 = ["manifest.json", "seal", "original.bin", "content.md"]
        .iter()
        .map(|member| {
            fs::metadata(root.join(&relative).join(member))
                .unwrap()
                .len()
        })
        .sum();
    let limits = EvidenceReadLimits {
        max_total_bytes: inspected_bytes + 2,
        max_output_bytes: 2,
        max_buffered_text_bytes: 4096,
    };
    let rich = catalog
        .resolve_citation_evidence(&reader, &library, &plain, None, &limits)
        .await
        .unwrap();
    assert_eq!(rich.selection, MarkdownByteSpan::new(2, 4, plain_text));
    assert_eq!(rich.fragments[0].payload.bytes, b"!B");
    assert_eq!(rich.fragments[0].precision, crate::EvidencePrecision::Exact);
    for (limits, expected_resource) in [
        (
            EvidenceReadLimits {
                max_total_bytes: inspected_bytes - 1,
                ..limits
            },
            "citation bytes",
        ),
        (
            EvidenceReadLimits {
                max_total_bytes: inspected_bytes + 1,
                ..limits
            },
            "citation bytes",
        ),
        (
            EvidenceReadLimits {
                max_output_bytes: 1,
                ..limits
            },
            "citation output bytes",
        ),
    ] {
        assert!(matches!(
            catalog.resolve_citation_evidence(&reader, &library, &plain, None, &limits).await,
            Err(CitationEvidenceError::Catalog(CatalogError::Storage(error)))
                if matches!(error.downcast_ref::<crate::IntakeError>(),
                    Some(crate::IntakeError::LimitExceeded { resource }) if *resource == expected_resource)
        ));
    }
    assert_eq!(
        catalog
            .open_evidence(&reader, &library, &plain, None)
            .await
            .unwrap(),
        [(
            FragmentSource::Verbatim(
                crate::SourceByteSpan::new(1, 3, PLAIN_INPUT.len() as u64).unwrap()
            ),
            b"!B".to_vec(),
        )],
    );
    let selection = MarkdownByteSpan::new(3, 4, plain_text).unwrap();
    assert_eq!(
        catalog
            .open_evidence(&reader, &library, &plain, Some(selection))
            .await
            .unwrap(),
        [(
            FragmentSource::Verbatim(
                crate::SourceByteSpan::new(2, 3, PLAIN_INPUT.len() as u64).unwrap()
            ),
            b"B".to_vec()
        )],
    );
    for (start, end) in [(0, 4), (0, 1), (1, 2), (3, 3)] {
        let range = MarkdownByteSpan::new(start, end, plain_text).unwrap();
        assert!(matches!(
            catalog
                .open_evidence(&reader, &library, &plain, Some(range))
                .await,
            Err(CatalogError::InvalidBinding)
        ));
    }

    let (entity_anchor, manifest) = catalog
        .read_citation_manifest(&reader, &library, &markdown)
        .await
        .unwrap();
    let manifest: crate::PackageManifestV2 = serde_json::from_slice(&manifest).unwrap();
    assert_eq!(manifest.schema_version, 2);
    let entity = manifest
        .anchors
        .iter()
        .find(|anchor| anchor.id == entity_anchor)
        .unwrap();
    assert!(entity.runs.iter().any(|run| matches!(
        run,
        crate::EvidenceRun::Whole {
            markdown: Some(markdown), visible: Some(visible), precision: crate::EvidencePrecision::Decoded, ..
        } if (markdown.start(), markdown.end(), visible.start(), visible.end()) == (4, 9, 2, 3)
    )));
    let definition = manifest
        .blocks
        .iter()
        .flat_map(|block| &block.inline)
        .find_map(|inline| {
            if let crate::InlineAnnotation::Markup {
                markup: crate::InlineMarkup::Link(crate::LinkTarget::Reference { definition, .. }),
                ..
            } = inline
            {
                Some(*definition)
            } else {
                None
            }
        })
        .unwrap();
    assert!(matches!(
        &manifest.blocks.iter().find(|block| block.id == definition).unwrap().kind,
        crate::BlockKind::LinkDefinition { destination, .. } if destination == "/first"
    ));
    assert_eq!(
        catalog
            .open_evidence(&reader, &library, &markdown, None)
            .await
            .unwrap(),
        [(
            FragmentSource::Decoded(
                crate::SourceByteSpan::new(4, 9, MARKDOWN_INPUT.len() as u64).unwrap()
            ),
            b"&#42;".to_vec()
        )],
    );
    let owner = caller("owner");
    catalog
        .revoke_action(
            &owner,
            &library,
            &reader.principal_id,
            LibraryAction::ReadContent,
        )
        .await
        .unwrap();
    assert!(matches!(
        catalog.open_evidence(&reader, &library, &plain, None).await,
        Err(CatalogError::Unavailable)
    ));
    assert_eq!(
        catalog
            .open_evidence(&owner, &library, &plain, Some(selection))
            .await
            .unwrap()[0]
            .1,
        b"B"
    );
    pool.close().await;
    println!("Verified both reopened selections");
}

#[tokio::test]
#[ignore = "requires a disposable MariaDB server"]
async fn mariadb_catalog_resolves_frozen_v1_packages() {
    with_test_database(exercise_v1_resolver).await;
}

async fn exercise_v1_resolver(options: MySqlConnectOptions) {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/package-v1");
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let pool = MySqlPoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
        .unwrap();
    sqlx::raw_sql(INITIAL_SCHEMA).execute(&pool).await.unwrap();
    let catalog = MariaDbCatalog::open(pool.clone(), &root).await.unwrap();
    let owner = Caller {
        workspace_id: WorkspaceId("v1-workspace".into()),
        principal_id: PrincipalId("owner".into()),
    };
    let library = LibraryId("library".into());
    catalog.create_library(&owner, &library).await.unwrap();

    let mut checks = Vec::new();
    let mut legacy_packages = Vec::new();
    for (directory, anchor, range, expected, decoded) in [
        ("plain-text", AnchorId(1), 3..4, &b"B"[..], false),
        ("markdown", AnchorId(2), 4..9, &b"&#42;"[..], true),
    ] {
        let relative = Path::new(directory);
        fs::create_dir(root.join(relative)).unwrap();
        for member in ["original.bin", "content.md", "manifest.json", "seal"] {
            fs::copy(
                fixtures.join(relative).join(member),
                root.join(relative).join(member),
            )
            .unwrap();
        }
        let digest: [u8; 32] = fs::read(root.join(relative).join("seal"))
            .unwrap()
            .try_into()
            .unwrap();
        let (manifest, markdown, original) =
            crate::package::read_package(&root, relative, &digest).unwrap();
        let citation_revision = manifest.revision.clone();
        let representation = manifest.representation_id.clone();
        let package = VerifiedPackage::new(manifest, relative.to_owned(), digest);
        seed_legacy_package(&pool, &package).await;
        legacy_packages.push(package);
        let citation = CitationId(format!("frozen-{directory}"));
        sqlx::query("INSERT INTO citation_bindings VALUES (?, ?, ?, ?, ?, ?, ?)")
            .bind(citation.0.as_bytes())
            .bind(owner.workspace_id.0.as_bytes())
            .bind(library.0.as_bytes())
            .bind(citation_revision.source_id.0.as_bytes())
            .bind(citation_revision.revision_id.0.as_bytes())
            .bind(representation.0.as_bytes())
            .bind(anchor.0)
            .execute(&pool)
            .await
            .unwrap();
        let selection = MarkdownByteSpan::new(range.start, range.end, &markdown).unwrap();
        let start = if decoded { 4 } else { 2 };
        let span =
            crate::SourceByteSpan::new(start, start + expected.len() as u64, original.len() as u64)
                .unwrap();
        let source = if decoded {
            FragmentSource::Decoded(span)
        } else {
            FragmentSource::Verbatim(span)
        };
        checks.push((citation, selection, source, expected));
    }

    let distinct_revision = SourceRevision {
        source_id: SourceId("unambiguous-legacy-source".into()),
        ..legacy_packages[0].revision.clone()
    };
    let unambiguous = crate::package::write_package(
        &root,
        Path::new("legacy-unambiguous"),
        &owner.workspace_id,
        &distinct_revision,
        &RepresentationId("unambiguous".into()),
        &fs::read(root.join("plain-text/original.bin")).unwrap(),
        &ParseContext {
            max_input_bytes: 4096,
            max_buffered_text_bytes: 4096,
            max_blocks: 20,
            max_diagnostics: 10,
            max_diagnostic_bytes: 1024,
            max_coverage_ranges: 10,
            is_cancelled: &|| false,
        },
    )
    .unwrap();
    seed_legacy_package(&pool, &unambiguous).await;

    migrate_revision_identity(&pool).await;
    sqlx::raw_sql(CITATION_SELECTION_MIGRATION)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(KEYWORD_SEARCH_MIGRATION)
        .execute(&pool)
        .await
        .unwrap();
    // Both frozen packages use the same legacy revision ID with different
    // originals. Preserve their citations and refuse to pin either original.
    for package in &legacy_packages {
        assert!(matches!(
            catalog.register_package(&owner, package).await,
            Err(CatalogError::InvalidBinding)
        ));
    }
    catalog
        .register_package(&owner, &unambiguous)
        .await
        .unwrap();
    let stored: (Vec<u8>, u64) = sqlx::query_as(
        "SELECT original_sha256, original_byte_len FROM source_revisions
         WHERE source_id = 'unambiguous-legacy-source'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        (
            unambiguous.revision.sha256.to_vec(),
            unambiguous.revision.byte_len
        )
    );
    drop(catalog);
    pool.close().await;
    let pool = MySqlPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    let catalog = MariaDbCatalog::open(pool.clone(), &root).await.unwrap();
    for (citation, selection, source, bytes) in &checks {
        let resolved = catalog
            .resolve_evidence(&owner, &library, citation, Some(*selection))
            .await
            .unwrap();
        assert_eq!(
            resolved,
            [ResolvedEvidence {
                location: EvidenceLocation::SourceBytes(*source),
                bytes: bytes.to_vec()
            }],
        );
    }
    let generated = MarkdownByteSpan::new(1, 2, "A\\!B").unwrap();
    assert!(
        catalog
            .resolve_evidence(&owner, &library, &checks[0].0, Some(generated))
            .await
            .unwrap()
            .is_empty()
    );
    pool.close().await;
}

async fn seed_legacy_package(pool: &MySqlPool, package: &VerifiedPackage) {
    let workspace = package.workspace_id.0.as_bytes();
    let library = package.revision.library_id.0.as_bytes();
    let source = package.revision.source_id.0.as_bytes();
    let revision = package.revision.revision_id.0.as_bytes();
    let representation = package.representation_id.0.as_bytes();
    sqlx::query("INSERT IGNORE INTO sources VALUES (?, ?, ?)")
        .bind(workspace)
        .bind(library)
        .bind(source)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT IGNORE INTO source_revisions VALUES (?, ?, ?, ?)")
        .bind(workspace)
        .bind(library)
        .bind(source)
        .bind(revision)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO representations VALUES (?, ?, ?, ?, ?, ?, ?)")
        .bind(workspace)
        .bind(library)
        .bind(source)
        .bind(revision)
        .bind(representation)
        .bind(package.manifest_sha256.as_slice())
        .bind(package.relative_directory.to_str().unwrap().as_bytes())
        .execute(pool)
        .await
        .unwrap();
    for anchor in package.anchor_ids() {
        sqlx::query("INSERT INTO representation_anchors VALUES (?, ?, ?, ?, ?, ?)")
            .bind(workspace)
            .bind(library)
            .bind(source)
            .bind(revision)
            .bind(representation)
            .bind(anchor.0)
            .execute(pool)
            .await
            .unwrap();
    }
}
