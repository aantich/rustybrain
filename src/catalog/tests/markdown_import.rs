use super::*;
use crate::{EvidencePrecision, EvidenceRun, PackageManifestV2};

#[tokio::test]
#[ignore = "requires a disposable MariaDB server"]
async fn public_markdown_import_reopens_multiline_regions() {
    with_test_database(exercise_multiline_markdown).await;
}

async fn exercise_multiline_markdown(options: MySqlConnectOptions) {
    let root = tempfile::tempdir().unwrap();
    let pool = MySqlPoolOptions::new().connect_with(options).await.unwrap();
    migrate(&pool).await;
    let catalog = MariaDbCatalog::open(pool.clone(), root.path())
        .await
        .unwrap();
    let owner = caller("owner");
    let library = LibraryId("markdown".into());
    catalog.create_library(&owner, &library).await.unwrap();
    let context = ParseContext {
        max_input_bytes: 8192,
        max_buffered_text_bytes: 4096,
        max_blocks: 20,
        max_diagnostics: 10,
        max_diagnostic_bytes: 1024,
        max_coverage_ranges: 20,
        is_cancelled: &|| false,
    };
    let limits = EvidenceReadLimits {
        max_total_bytes: 65_536,
        max_output_bytes: 256,
        max_buffered_text_bytes: 4096,
    };
    for (name, markdown, visible, source) in [
        ("quote.md", "> one\n> two\n", "one\ntwo", "one\n> two"),
        (
            "list.md",
            "- hello\n  there\n",
            "hello\nthere",
            "hello\n  there",
        ),
        (
            "image.md",
            "> ![one\n> two](image.png)\n",
            "one\ntwo",
            "![one\n> two](image.png)",
        ),
    ] {
        let original = markdown.as_bytes();
        let revision = SourceRevision {
            library_id: library.clone(),
            source_id: SourceId(name.into()),
            revision_id: RevisionId("r1".into()),
            filename: Some(name.into()),
            media_type_hint: None,
            byte_len: original.len() as u64,
            sha256: Sha256::digest(original).into(),
        };
        let representation = RepresentationId("markdown".into());
        let package = catalog
            .import_package(
                &owner,
                &revision,
                &representation,
                Path::new(name),
                original,
                &context,
            )
            .await
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        let manifest: PackageManifestV2 = serde_json::from_slice(
            &fs::read(
                root.path()
                    .join(&package.relative_directory)
                    .join("manifest.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let anchor = manifest
            .anchors
            .iter()
            .find(|anchor| {
                anchor.runs.iter().any(|run| {
                    matches!(
                        run,
                        EvidenceRun::Whole {
                            precision: EvidencePrecision::Region,
                            ..
                        }
                    )
                })
            })
            .unwrap();
        assert_eq!(anchor.visible_text.as_deref(), Some(visible), "{name}");
        let [
            EvidenceRun::Whole {
                markdown: Some(range),
                visible: Some(run_span),
                ..
            },
        ] = anchor.runs.as_slice()
        else {
            panic!("expected one enclosing region for {name}")
        };
        assert_eq!(
            (run_span.start(), run_span.end()),
            (0, visible.len() as u64)
        );
        let selection = CitationSelection {
            anchor_id: anchor.id,
            markdown: MarkdownByteSpan::new(range.start(), range.start() + 1, markdown).unwrap(),
        };
        let citation = catalog
            .issue_citation_for_selection(
                &owner,
                &library,
                &revision.source_id,
                &revision.revision_id,
                &representation,
                selection,
            )
            .await
            .unwrap();
        let reopened = catalog
            .resolve_citation_evidence(&owner, &library, &citation, None, &limits)
            .await
            .unwrap();
        assert_eq!(reopened.fragments.len(), 1, "{name}");
        assert_eq!(reopened.fragments[0].precision, EvidencePrecision::Region);
        assert_eq!(
            reopened.fragments[0].payload.bytes,
            source.as_bytes(),
            "{name}"
        );
        assert_eq!(reopened.fragments[0].markdown, [selection.markdown]);
    }
    pool.close().await;
}
