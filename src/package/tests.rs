use super::*;

#[test]
fn reader_reopens_published_v1_packages_without_rewriting_them() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/package-v1")
        .canonicalize()
        .unwrap();
    for (directory, anchor, selection, expected, decoded) in [
        ("plain-text", AnchorId(1), 3..4, &b"B"[..], false),
        ("markdown", AnchorId(2), 4..9, &b"&#42;"[..], true),
    ] {
        let relative = Path::new(directory);
        let seal = fs::read(root.join(relative).join(SEAL)).unwrap();
        let (manifest, markdown, original) = read_package(&root, relative, &seal).unwrap();
        assert_eq!(manifest.schema_version, 1);
        let selection = MarkdownByteSpan::new(selection.start, selection.end, &markdown);
        assert!(selection.is_some());
        let evidence = select(&manifest, &markdown, &original, anchor, selection).unwrap();
        let start = if decoded { 4 } else { 2 };
        let span = SourceByteSpan::new(start, start + expected.len() as u64, original.len() as u64)
            .unwrap();
        let source = if decoded {
            FragmentSource::Decoded(span)
        } else {
            FragmentSource::Verbatim(span)
        };
        assert_eq!(evidence, [(source, expected.to_vec())]);
    }
}

#[test]
fn markdown_spans_require_utf8_boundaries_and_stay_within_the_text() {
    let markdown = "é🦀!";
    let span = MarkdownByteSpan::new(2, 6, markdown).expect("whole crab");
    assert_eq!((span.start(), span.end()), (2, 6));
    assert!(MarkdownByteSpan::new(7, 7, markdown).is_some());
    for (start, end) in [(1, 2), (2, 5), (3, 3), (6, 2), (0, 8), (0, u64::MAX)] {
        assert_eq!(MarkdownByteSpan::new(start, end, markdown), None);
    }
    let reversed = r#"{"start":6,"end":2}"#;
    assert!(serde_json::from_str::<MarkdownByteSpan>(reversed).is_err());
    assert!(serde_json::from_str::<VisibleByteSpan>(reversed).is_err());
    assert!(serde_json::from_str::<SourceByteSpan>(reversed).is_err());
}

fn fixture_revision(filename: &str, original: &[u8]) -> SourceRevision {
    SourceRevision {
        library_id: crate::LibraryId("library".into()),
        source_id: crate::SourceId("source".into()),
        revision_id: crate::RevisionId("revision".into()),
        filename: Some(filename.into()),
        media_type_hint: None,
        byte_len: original.len() as u64,
        sha256: Sha256::digest(original).into(),
    }
}

fn context() -> ParseContext<'static> {
    ParseContext {
        max_input_bytes: 65536,
        max_blocks: 10000,
        max_buffered_text_bytes: 65536,
        max_diagnostics: 10,
        max_diagnostic_bytes: 1024,
        max_coverage_ranges: 10,
        is_cancelled: &|| false,
    }
}

#[test]
fn package_installation_retries_directory_sync_after_rename() {
    let original = b"March: 10";
    let revision = fixture_revision("note.txt", original);
    let workspace = WorkspaceId("workspace".into());
    let representation = RepresentationId("text".into());
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let relative = scoped_package_path(
        &root,
        &workspace,
        &revision.library_id,
        Path::new("new-folder/package"),
    )
    .unwrap();
    let destination = root.join(&relative);
    let parent = destination.parent().unwrap();
    let scope = parent.parent().unwrap();
    let context = context();
    let (manifest, markdown) =
        build(&workspace, &revision, &representation, original, &context).unwrap();
    let metadata = serde_json::to_vec(&manifest).unwrap();
    let digest: [u8; 32] = Sha256::digest(&metadata).into();
    let members = [
        (ORIGINAL, original.as_slice()),
        (MARKDOWN, markdown.as_bytes()),
        (MANIFEST, metadata.as_slice()),
        (SEAL, digest.as_slice()),
    ];

    // This sync runs after rename. The sealed directory remains available
    // for retry, but installation must return an error to the caller.
    let failed = install_package(&root, &relative, &digest, members, &context, |directory| {
        if directory == parent {
            assert!(destination.join(SEAL).is_file());
            return Err(storage(io::Error::other("injected parent sync failure")));
        }
        sync_directory(directory)
    });
    assert!(matches!(failed, Err(CatalogError::Storage(error))
        if error.to_string() == "injected parent sync failure"));

    let mut synced = Vec::new();
    let retry = install_package(&root, &relative, &digest, members, &context, |directory| {
        synced.push(directory.to_owned());
        sync_directory(directory)
    })
    .unwrap();
    assert_eq!(synced, [parent.to_owned(), scope.to_owned(), root]);
    assert_eq!(retry.anchor_ids(), [AnchorId(1)]);
}

#[test]
fn v1_package_seal_preserves_complex_markdown_and_refuses_a_changed_member() {
    let source = include_bytes!("../../tests/fixtures/markdown/full.md");
    let revision = fixture_revision("full.md", source);
    let workspace = WorkspaceId("workspace".into());
    let representation = RepresentationId("representation".into());
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let relative = Path::new("package");
    let package = write_v1_package(
        &root,
        relative,
        &workspace,
        &revision,
        &representation,
        source,
        &context(),
    )
    .unwrap();
    assert!(!package.anchor_ids().is_empty());
    let metadata = fs::read(root.join(relative).join(MANIFEST)).unwrap();
    let digest = Sha256::digest(metadata);
    let (manifest, markdown, original) = read_package(&root, relative, &digest).unwrap();
    assert_eq!(manifest.revision, revision);
    assert_eq!(markdown.as_bytes(), source);
    assert_eq!(original, source);
    let region = manifest
        .anchors
        .iter()
        .find(|anchor| matches!(anchor.source, FragmentSource::Region(_)) && anchor.runs.is_empty())
        .expect("opaque region in the fixture");
    let evidence = select(&manifest, &markdown, &original, region.id, None).unwrap();
    assert!(matches!(
        evidence.as_slice(),
        [(FragmentSource::Region(_), _)]
    ));

    let mut changed_original = source.to_vec();
    changed_original[0] ^= 1;
    fs::write(root.join(relative).join(ORIGINAL), changed_original).unwrap();
    assert!(read_package(&root, relative, &digest).is_err());
    fs::write(root.join(relative).join(ORIGINAL), source).unwrap();
    fs::write(root.join(relative).join(MARKDOWN), b"modified").unwrap();
    assert!(read_package(&root, relative, &digest).is_err());
}

#[test]
fn published_markdown_v2_seals_repository_markdown_and_the_full_syntax_fixture() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    for (name, original) in [
        (
            "full.md",
            include_bytes!("../../tests/fixtures/markdown/full.md").as_slice(),
        ),
        ("README.md", include_bytes!("../../README.md").as_slice()),
    ] {
        let revision = fixture_revision(name, original);
        let relative = Path::new(name);
        let package = write_package(
            &root,
            relative,
            &WorkspaceId("workspace".into()),
            &revision,
            &RepresentationId("text".into()),
            original,
            &context(),
        )
        .unwrap();
        assert!(!package.anchor_ids().is_empty());
        let manifest: PackageManifestV2 =
            serde_json::from_slice(&fs::read(root.join(relative).join(MANIFEST)).unwrap()).unwrap();
        assert_eq!(manifest.schema_version, 2);
        assert_eq!(manifest.revision, revision);
        assert!(!manifest.blocks.is_empty());
    }
}

#[test]
fn identical_markdown_v1_retry_keeps_the_installed_seal() {
    let original = b"# Original\n\nOrdinary text.\n";
    let revision = fixture_revision("historical.md", original);
    let workspace = WorkspaceId("workspace".into());
    let representation = RepresentationId("history".into());
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let relative = Path::new("original");
    write_v1_package(
        &root,
        relative,
        &workspace,
        &revision,
        &representation,
        original,
        &context(),
    )
    .unwrap();
    let old_seal = fs::read(root.join(relative).join(SEAL)).unwrap();
    write_package(
        &root,
        relative,
        &workspace,
        &revision,
        &representation,
        original,
        &context(),
    )
    .unwrap();
    assert_eq!(fs::read(root.join(relative).join(SEAL)).unwrap(), old_seal);
}

#[test]
fn sealed_ranges_map_around_generated_punctuation() {
    let source = "A!B\r\ncafé\r\n".as_bytes();
    let revision = fixture_revision("plain.txt", source);
    let (manifest, markdown) = build(
        &WorkspaceId("workspace".into()),
        &revision,
        &RepresentationId("plain".into()),
        source,
        &context(),
    )
    .unwrap();
    assert_eq!(markdown, "A\\!B\ncafé");
    let anchor = &manifest.anchors[0];
    let b = MarkdownByteSpan::new(3, 4, &markdown).unwrap();
    assert_eq!(
        select(&manifest, &markdown, source, anchor.id, Some(b)).unwrap(),
        [(
            FragmentSource::Verbatim(SourceByteSpan::new(2, 3, source.len() as u64).unwrap()),
            b"B".to_vec()
        )],
    );
    let generated = MarkdownByteSpan::new(1, 2, &markdown).unwrap();
    assert!(
        select(&manifest, &markdown, source, anchor.id, Some(generated))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        select(&manifest, &markdown, source, anchor.id, None).unwrap(),
        [(anchor.source, b"A!B".to_vec())],
    );
    let rich = select_v1_rich(
        &manifest,
        &markdown,
        source,
        anchor.id,
        None,
        &EvidenceReadLimits {
            max_total_bytes: 3,
            max_output_bytes: 3,
            max_buffered_text_bytes: 0,
        },
        3,
    )
    .unwrap();
    assert_eq!(rich.fragments.len(), 2);
    assert_eq!(rich.fragments[0].payload.bytes, b"A");
    assert_eq!(rich.fragments[1].payload.bytes, b"!B");
    assert_eq!(
        rich.gaps,
        [EvidenceGap {
            markdown: generated,
            kind: EvidenceGapKind::Unmapped
        }]
    );
}

#[test]
fn v1_reader_selects_a_sealed_footnote_region_without_the_producing_profile() {
    let original = b"Note[^x].\n\n[^x]: Detail\n";
    let revision = fixture_revision("footnote.md", original);
    let workspace = WorkspaceId("workspace".into());
    let representation = RepresentationId("footnote".into());
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let relative = Path::new("package");
    write_v1_package(
        &root,
        relative,
        &workspace,
        &revision,
        &representation,
        original,
        &context(),
    )
    .unwrap();

    let directory = root.join(relative);
    let mut manifest: PackageManifest =
        serde_json::from_slice(&fs::read(directory.join(MANIFEST)).unwrap()).unwrap();
    manifest.adapter_version = "retired adapter".into();
    manifest.renderer_version = "retired renderer".into();
    let metadata = serde_json::to_vec(&manifest).unwrap();
    let digest = Sha256::digest(&metadata);
    fs::write(directory.join(MANIFEST), metadata).unwrap();
    fs::write(directory.join(SEAL), digest).unwrap();

    let (manifest, markdown, original) = read_package(&root, relative, &digest).unwrap();
    let marker = manifest
        .anchors
        .iter()
        .find(|anchor| anchor.markdown.slice(&markdown) == Some("[^x]") && anchor.runs.is_empty())
        .unwrap();
    let region = SourceByteSpan::new(4, 8, original.len() as u64).unwrap();
    for selection in [
        None,
        Some(marker.markdown),
        MarkdownByteSpan::new(6, 7, &markdown),
    ] {
        assert_eq!(
            select(&manifest, &markdown, &original, marker.id, selection).unwrap(),
            [(FragmentSource::Region(region), b"[^x]".to_vec())],
        );
    }
}

#[test]
fn verifier_rejects_overlapping_selection_runs_even_with_a_matching_seal() {
    let source = b"A!B";
    let revision = fixture_revision("plain.txt", source);
    let workspace = WorkspaceId("workspace".into());
    let representation = RepresentationId("plain".into());
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let relative = Path::new("package");
    write_package(
        &root,
        relative,
        &workspace,
        &revision,
        &representation,
        source,
        &context(),
    )
    .unwrap();
    let directory = root.join(relative);
    let mut manifest: PackageManifest =
        serde_json::from_slice(&fs::read(directory.join(MANIFEST)).unwrap()).unwrap();
    manifest.anchors[0].runs[1].visible = manifest.anchors[0].runs[0].visible;
    let metadata = serde_json::to_vec(&manifest).unwrap();
    let digest = Sha256::digest(&metadata);
    fs::write(directory.join(MANIFEST), metadata).unwrap();
    fs::write(directory.join(SEAL), digest).unwrap();
    assert!(read_package(&root, relative, &digest).is_err());
}

fn write_v1_package(
    root: &Path,
    relative: &Path,
    workspace: &WorkspaceId,
    revision: &SourceRevision,
    representation: &RepresentationId,
    original: &[u8],
    context: &ParseContext<'_>,
) -> Result<VerifiedPackage, CatalogError> {
    let (manifest, markdown) = build(workspace, revision, representation, original, context)?;
    let metadata = serde_json::to_vec(&manifest).map_err(storage)?;
    write_sealed(root, relative, original, &markdown, &metadata, context)
}
