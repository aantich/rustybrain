use super::*;
use crate::{
    ArtifactId, EvidenceOperation, EvidencePrecision, EvidenceRun, EvidenceTarget, NativeContainer,
    NativeContainerId, NativeLocator, PackageAnchorV2, PackageArtifact, PackageManifestV2,
    PackageReport, ParseStatus, TextByteSpan, VisibleByteSpan,
};
use std::sync::{
    Mutex,
    atomic::{AtomicU8, AtomicUsize},
};

const SCHEME: &str = "test/placement";
const NORMAL: u8 = 0;
const MISSING_COMPLETION: u8 = 1;
const DUPLICATE_COMPLETION: u8 = 2;
const IGNORE_BUDGET: u8 = 3;
const WRITE_AFTER_COMPLETION: u8 = 4;
const OUT_OF_RANGE: u8 = 5;

type Pause = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

#[derive(Default)]
struct TestResolver {
    a_calls: AtomicUsize,
    b_calls: AtomicUsize,
    mode: AtomicU8,
    paused: Mutex<Option<Pause>>,
}

impl NativeEvidenceResolver for TestResolver {
    fn scheme(&self) -> &'static str {
        SCHEME
    }
    fn version(&self) -> u32 {
        1
    }

    fn validate(&self, container: &NativeContainer) -> Result<(), IntakeError> {
        if matches!(
            container.locator.address["occurrence"].as_u64(),
            Some(1 | 2)
        ) {
            Ok(())
        } else {
            Err(IntakeError::InvalidInput(
                "invalid fixture occurrence".into(),
            ))
        }
    }

    fn resolve(
        &self,
        container: &NativeContainer,
        requests: &[Option<TextByteSpan>],
        operation: &mut dyn EvidenceOperation,
    ) -> Result<(), IntakeError> {
        let mode = self.mode.load(Ordering::Relaxed);
        let asset = operation.read_verified(&container.artifact)?;
        if container.locator.address["occurrence"] == 2 {
            self.b_calls.fetch_add(1, Ordering::Relaxed);
            assert_eq!(requests, [None]);
            let paused = self.paused.lock().unwrap().take();
            if let Some((entered, resume)) = paused {
                entered.send(()).unwrap();
                resume.blocking_recv().unwrap();
            }
            if mode != MISSING_COMPLETION {
                operation.finish_payload(0, "image/png")?;
            }
            return Ok(());
        }

        self.a_calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(requests.len(), 2);
        operation.charge_expanded(4096)?;
        // Deliberately complete A's requests in reverse batch order.
        for (index, request) in requests.iter().enumerate().rev() {
            let request = request.expect("text request");
            let bytes = &asset[request.start() as usize..request.end() as usize];
            let write = operation.write_payload_chunk(index, bytes);
            let finish = operation.finish_payload(index, "text/plain");
            if mode != IGNORE_BUDGET {
                write?;
                finish?;
            }
        }
        match mode {
            DUPLICATE_COMPLETION => {
                let _ = operation.finish_payload(0, "text/plain");
            }
            WRITE_AFTER_COMPLETION => {
                let _ = operation.write_payload_chunk(0, b"!");
            }
            OUT_OF_RANGE => {
                let _ = operation.finish_payload(2, "text/plain");
            }
            _ => {}
        }
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires a disposable MariaDB server"]
async fn native_resolver_batches_in_selection_order_and_discards_failed_lookups() {
    with_test_database(exercise_native_resolver).await;
}

async fn exercise_native_resolver(options: MySqlConnectOptions) {
    let root = tempfile::tempdir().unwrap();
    let pool = MySqlPoolOptions::new().connect_with(options).await.unwrap();
    migrate(&pool).await;
    let mut catalog = MariaDbCatalog::open(pool.clone(), root.path())
        .await
        .unwrap();
    let owner = caller("owner");
    let reader = caller("reader");
    let library = LibraryId("native".into());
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
    let registered = Arc::new(TestResolver::default());
    catalog
        .register_evidence_resolver(registered.clone())
        .unwrap();
    assert!(
        catalog
            .register_evidence_resolver(Arc::new(TestResolver::default()))
            .is_err()
    );

    let (package, markdown, header_bytes) =
        fixture_package(&catalog.package_root, &owner, &library);
    catalog.register_package(&owner, &package).await.unwrap();
    let citation = catalog
        .issue_citation_for_selection(
            &owner,
            &library,
            &package.revision.source_id,
            &package.revision.revision_id,
            &package.representation_id,
            CitationSelection {
                anchor_id: AnchorId(1),
                markdown: MarkdownByteSpan::new(0, 101, &markdown).unwrap(),
            },
        )
        .await
        .unwrap();
    let limits = EvidenceReadLimits {
        max_total_bytes: header_bytes + 5220,
        max_output_bytes: 100,
        max_buffered_text_bytes: 4096,
    };
    let evidence = catalog
        .resolve_citation_evidence(&reader, &library, &citation, None, &limits)
        .await
        .unwrap();
    assert_eq!(registered.a_calls.load(Ordering::Relaxed), 1);
    assert_eq!(registered.b_calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        evidence
            .fragments
            .iter()
            .map(|item| item.location.id.0)
            .collect::<Vec<_>>(),
        [1, 2, 1]
    );
    assert_eq!(evidence.fragments[0].payload.bytes, [b'A'; 40]);
    assert_eq!(evidence.fragments[1].payload.bytes, b"");
    assert_eq!(evidence.fragments[1].payload.media_type, "image/png");
    assert_eq!(
        evidence.fragments[1].location.locator.address["occurrence"],
        2
    );
    assert_eq!(evidence.fragments[2].payload.bytes, [b'z'; 60]);
    let image = catalog
        .issue_citation(
            &owner,
            &library,
            &package.revision.source_id,
            &package.revision.revision_id,
            &package.representation_id,
            AnchorId(2),
        )
        .await
        .unwrap();
    let image = catalog
        .resolve_citation_evidence(&reader, &library, &image, None, &limits)
        .await
        .unwrap();
    assert!(image.selection.is_none());
    assert!(image.fragments[0].markdown.is_empty());
    assert_eq!(image.fragments[0].location.artifact, ArtifactId::Member(1));
    assert_eq!(
        image.fragments[0].location.locator.address,
        serde_json::json!({"occurrence":2,"crop":[12,20,8,9]})
    );
    assert!(matches!(
        catalog.resolve_evidence(&reader, &library, &citation, None).await,
        Err(CatalogError::Storage(source)) if source.downcast_ref::<io::Error>()
            .is_some_and(|error| error.kind() == io::ErrorKind::Unsupported)
    ));

    for (mode, expected, limits) in [
        (MISSING_COMPLETION, "failed to complete a payload", limits),
        (DUPLICATE_COMPLETION, "duplicate payload completion", limits),
        (WRITE_AFTER_COMPLETION, "write after completion", limits),
        (OUT_OF_RANGE, "index is outside the batch", limits),
        (
            IGNORE_BUDGET,
            "citation output bytes",
            EvidenceReadLimits {
                max_output_bytes: 99,
                ..limits
            },
        ),
        (
            IGNORE_BUDGET,
            "citation bytes",
            EvidenceReadLimits {
                max_total_bytes: limits.max_total_bytes - 1,
                ..limits
            },
        ),
    ] {
        registered.mode.store(mode, Ordering::Relaxed);
        let result = catalog
            .resolve_citation_evidence(&reader, &library, &citation, None, &limits)
            .await;
        assert!(
            matches!(result,
            Err(CitationEvidenceError::Catalog(CatalogError::Storage(error)))
                if error.to_string().contains(expected)),
            "expected {expected}"
        );
    }
    registered.mode.store(NORMAL, Ordering::Relaxed);

    let no_plugin = MariaDbCatalog::open(pool.clone(), root.path())
        .await
        .unwrap();
    assert!(matches!(
        no_plugin.resolve_citation_evidence(&reader, &library, &citation, None, &limits).await,
        Err(CitationEvidenceError::UnsupportedLocator { scheme, version: 1 }) if scheme == SCHEME
    ));
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, resume) = tokio::sync::oneshot::channel();
    *registered.paused.lock().unwrap() = Some((entered, resume));
    let (result, ()) = tokio::join!(
        catalog.resolve_citation_evidence(&reader, &library, &citation, None, &limits),
        async {
            tokio::time::timeout(Duration::from_secs(5), waiting)
                .await
                .unwrap()
                .unwrap();
            catalog
                .revoke_action(
                    &owner,
                    &library,
                    &reader.principal_id,
                    LibraryAction::ReadContent,
                )
                .await
                .unwrap();
            release.send(()).unwrap();
        }
    );
    assert!(matches!(
        result,
        Err(CitationEvidenceError::Catalog(CatalogError::Unavailable))
    ));
    let package_path = root.path().join(&package.relative_directory);
    for member in ["manifest.json", "content.md"] {
        let path = package_path.join(member);
        let bytes = fs::read(&path).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(LEGACY_NATIVE_LIMITS.max_total_bytes + 1)
            .unwrap();
        let legacy = catalog
            .resolve_evidence(&owner, &library, &citation, None)
            .await;
        let issuance = catalog
            .issue_citation_for_selection(
                &owner,
                &library,
                &package.revision.source_id,
                &package.revision.revision_id,
                &package.representation_id,
                CitationSelection {
                    anchor_id: AnchorId(1),
                    markdown: MarkdownByteSpan::new(0, 101, &markdown).unwrap(),
                },
            )
            .await;
        for error in [legacy.unwrap_err(), issuance.unwrap_err()] {
            assert!(matches!(error, CatalogError::Storage(error)
                if matches!(error.downcast_ref::<IntakeError>(),
                    Some(IntakeError::LimitExceeded { resource: "citation bytes" }))
            ));
        }
        fs::write(path, bytes).unwrap();
    }
    pool.close().await;
}

fn fixture_package(
    root: &Path,
    owner: &Caller,
    library: &LibraryId,
) -> (VerifiedPackage, String, u64) {
    let text = format!("{}{}", "A".repeat(40), "z".repeat(60));
    let markdown = format!("{}|{}", &text[..40], &text[40..]);
    let mut asset = text.as_bytes().to_vec();
    asset.resize(1024, 0);
    let original = b"fixture";
    let artifact = ArtifactId::Member(1);
    let revision = SourceRevision {
        library_id: library.clone(),
        source_id: SourceId("source".into()),
        revision_id: RevisionId("revision".into()),
        filename: None,
        media_type_hint: None,
        byte_len: original.len() as u64,
        sha256: Sha256::digest(original).into(),
    };
    let id = AnchorId(1);
    let mapped_text = |markdown_start, markdown_end, native_start, native_end| EvidenceRun::Text {
        markdown: MarkdownByteSpan::new(markdown_start, markdown_end, &markdown).unwrap(),
        visible: VisibleByteSpan::new(markdown_start, markdown_end, &markdown).unwrap(),
        container: NativeContainerId(1),
        bytes: TextByteSpan::new(native_start, native_end, &text).unwrap(),
        continuity: 0,
    };
    let manifest = PackageManifestV2 {
        schema_version: 2,
        workspace_id: owner.workspace_id.clone(),
        revision: revision.clone(),
        representation_id: RepresentationId("representation".into()),
        source_format: "test/document".into(),
        adapter_version: "1".into(),
        renderer_version: "1".into(),
        options_sha256: Sha256::digest([]).into(),
        markdown_sha256: Sha256::digest(markdown.as_bytes()).into(),
        parts: Vec::new(),
        blocks: Vec::new(),
        anchors: vec![
            PackageAnchorV2 {
                id,
                markdown: MarkdownByteSpan::new(0, 101, &markdown),
                visible_text: Some(markdown.clone()),
                runs: vec![
                    mapped_text(0, 40, 0, 40),
                    EvidenceRun::Whole {
                        markdown: MarkdownByteSpan::new(40, 41, &markdown),
                        visible: VisibleByteSpan::new(40, 41, &markdown),
                        target: EvidenceTarget::Native(NativeContainerId(2)),
                        precision: EvidencePrecision::Region,
                    },
                    mapped_text(41, 101, 40, 100),
                ],
                gaps: Vec::new(),
            },
            PackageAnchorV2 {
                id: AnchorId(2),
                markdown: None,
                visible_text: None,
                runs: vec![EvidenceRun::Whole {
                    markdown: None,
                    visible: None,
                    target: EvidenceTarget::Native(NativeContainerId(2)),
                    precision: EvidencePrecision::Region,
                }],
                gaps: Vec::new(),
            },
        ],
        artifacts: vec![PackageArtifact {
            id: artifact,
            byte_len: asset.len() as u64,
            sha256: Sha256::digest(&asset).into(),
            media_type: "application/octet-stream".into(),
        }],
        report: PackageReport {
            status: ParseStatus::Complete,
            coverage: Vec::new(),
            diagnostics: Vec::new(),
            omitted_diagnostics: 0,
        },
        containers: [1, 2]
            .map(|occurrence| NativeContainer {
                id: NativeContainerId(occurrence),
                artifact,
                locator: NativeLocator {
                    scheme: SCHEME.into(),
                    version: 1,
                    address: serde_json::json!({"occurrence":occurrence,"crop":[12,20,8,9]}),
                },
            })
            .to_vec(),
    };
    manifest
        .validate_mappings(&markdown, |id| {
            (id == NativeContainerId(1)).then_some(text.as_str())
        })
        .unwrap();
    let relative_directory = PathBuf::from("v2-fixture");
    let directory = root.join(&relative_directory);
    fs::create_dir_all(directory.join("artifacts")).unwrap();
    let metadata = serde_json::to_vec(&manifest).unwrap();
    let manifest_sha256: [u8; 32] = Sha256::digest(&metadata).into();
    let header_bytes = (metadata.len() + manifest_sha256.len() + markdown.len()) as u64;
    fs::write(directory.join("manifest.json"), metadata).unwrap();
    fs::write(directory.join("seal"), manifest_sha256).unwrap();
    fs::write(directory.join("content.md"), &markdown).unwrap();
    fs::write(directory.join("original.bin"), original).unwrap();
    fs::write(directory.join("artifacts/1.bin"), asset).unwrap();
    (
        VerifiedPackage {
            workspace_id: manifest.workspace_id,
            revision,
            representation_id: manifest.representation_id,
            relative_directory,
            manifest_sha256,
            anchor_ids: vec![id, AnchorId(2)],
        },
        markdown,
        header_bytes,
    )
}
