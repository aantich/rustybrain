use super::*;
use crate::{
    ArtifactId, BlockKind, EvidenceGapKind, InlineAnnotation, InlineMarkup, PackageManifestV2,
};
use markdown::mdast::Node;
use std::io::{Cursor, Write};
use zip::{ZipWriter, write::SimpleFileOptions};

const PART: &str = "/word/document.xml";
const PHRASE: &str = "alpha **beta**";

#[tokio::test]
#[ignore = "requires a disposable MariaDB server"]
async fn public_docx_import_reopens_the_saved_native_selection_after_restart() {
    with_test_database(exercise_docx_import).await;
}

async fn exercise_docx_import(options: MySqlConnectOptions) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("packages");
    fs::create_dir(&root).unwrap();
    let pool = MySqlPoolOptions::new()
        .connect_with(options.clone())
        .await
        .unwrap();
    migrate(&pool).await;
    let catalog = MariaDbCatalog::open(pool.clone(), &root).await.unwrap();
    let owner = caller("owner");
    let library = LibraryId("word".into());
    catalog.create_library(&owner, &library).await.unwrap();
    let original = docx(
        r#"<w:p><w:r><w:t>Heading</w:t></w:r></w:p>
           <w:p/>
           <w:p><w:r><w:t xml:space="preserve">alpha beta | 🦀 | alpha </w:t></w:r>
                <w:r><w:rPr><w:b/></w:rPr><w:t>beta</w:t></w:r><w:r><w:t>!</w:t></w:r></w:p>
           <w:tbl/>
           <w:p><w:r><w:t xml:space="preserve">alpha </w:t></w:r>
                <w:ins><w:r><w:t>omitted</w:t></w:r></w:ins><w:r><w:t>beta</w:t></w:r></w:p>"#,
    );
    let input = directory.path().join("example.docx");
    fs::write(&input, &original).unwrap();
    let revision = SourceRevision {
        library_id: library.clone(),
        source_id: SourceId("doc".into()),
        revision_id: RevisionId("revision".into()),
        filename: Some("example.docx".into()),
        media_type_hint: None,
        byte_len: original.len() as u64,
        sha256: Sha256::digest(&original).into(),
    };
    let context = ParseContext {
        max_input_bytes: 8192,
        max_buffered_text_bytes: 4096,
        max_blocks: 20,
        max_diagnostics: 10,
        max_diagnostic_bytes: 4096,
        max_coverage_ranges: 20,
        is_cancelled: &|| false,
    };
    let representation = RepresentationId("docx".into());
    let package = catalog
        .import_package(
            &owner,
            &revision,
            &representation,
            Path::new("word/example"),
            &fs::read(&input).unwrap(),
            &context,
        )
        .await
        .unwrap();
    let package_path = root.join(&package.relative_directory);
    let manifest: PackageManifestV2 =
        serde_json::from_slice(&fs::read(package_path.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest.schema_version, 2);
    assert_eq!(manifest.report.coverage[0].total_units, Some(5));
    assert!(
        manifest.report.coverage[0]
            .regions
            .iter()
            .any(|(region, state)| {
                *state == crate::CoverageState::Skipped
                    && region.address
                        == serde_json::json!({"part": PART, "start": 3, "end": 4, "kind": "table"})
            })
    );
    let markdown = fs::read_to_string(package_path.join("content.md")).unwrap();
    let start = markdown.find(PHRASE).unwrap() as u64;
    let ranges = [
        (AnchorId(3), start, start + PHRASE.len() as u64),
        (
            AnchorId(4),
            markdown.rfind("alpha beta").unwrap() as u64,
            markdown.trim_end().len() as u64,
        ),
    ];
    let mut ids = Vec::new();
    for (anchor_id, start, end) in ranges {
        ids.push(
            catalog
                .issue_citation_for_selection(
                    &owner,
                    &library,
                    &revision.source_id,
                    &revision.revision_id,
                    &representation,
                    CitationSelection {
                        anchor_id,
                        markdown: MarkdownByteSpan::new(start, end, &markdown).unwrap(),
                    },
                )
                .await
                .unwrap(),
        );
    }
    fs::write(input, b"replacement").unwrap();
    drop(catalog);
    pool.close().await;
    let restarted = process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "catalog::tests::docx_import::docx_inspector_restart_child",
            "--nocapture",
        ])
        .env(
            "RUSTYBRAIN_DOCX_RESTART_DB",
            options.get_database().unwrap(),
        )
        .env("RUSTYBRAIN_DOCX_RESTART_PACKAGES", root)
        .env("RUSTYBRAIN_DOCX_RESTART_STYLED", &ids[0].0)
        .env("RUSTYBRAIN_DOCX_RESTART_OMISSION", &ids[1].0)
        .output()
        .unwrap();
    assert!(
        restarted.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&restarted.stdout),
        String::from_utf8_lossy(&restarted.stderr)
    );
    assert!(String::from_utf8_lossy(&restarted.stdout).contains("Verified saved DOCX locations"));
}

#[tokio::test]
#[ignore = "child process for the public DOCX inspector restart test"]
async fn docx_inspector_restart_child() {
    let Ok(database) = std::env::var("RUSTYBRAIN_DOCX_RESTART_DB") else {
        return;
    };
    let root = PathBuf::from(std::env::var_os("RUSTYBRAIN_DOCX_RESTART_PACKAGES").unwrap());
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
    let library = LibraryId("word".into());
    let owner = caller("owner");
    let limits = EvidenceReadLimits {
        max_total_bytes: 65_536,
        max_output_bytes: 100,
        max_buffered_text_bytes: 4096,
    };
    for (key, paragraph, ranges) in [
        (
            "RUSTYBRAIN_DOCX_RESTART_STYLED",
            2,
            &[(20, 30, "alpha beta")][..],
        ),
        (
            "RUSTYBRAIN_DOCX_RESTART_OMISSION",
            3,
            &[(0, 6, "alpha "), (6, 10, "beta")][..],
        ),
    ] {
        let citation = CitationId(std::env::var(key).unwrap());
        let evidence = catalog
            .resolve_citation_evidence(&owner, &library, &citation, None, &limits)
            .await
            .unwrap();
        assert_eq!(evidence.fragments.len(), ranges.len());
        for (fragment, (start, end, excerpt)) in evidence.fragments.iter().zip(ranges) {
            assert_eq!(fragment.location.artifact, ArtifactId::Original);
            assert_eq!(
                fragment.location.locator.address,
                serde_json::json!({
                    "part": PART, "paragraph": paragraph,
                })
            );
            let native = fragment.text_bytes.unwrap();
            assert_eq!((native.start(), native.end()), (*start, *end));
            assert_eq!(fragment.payload.bytes, excerpt.as_bytes());
        }
        if paragraph == 2 {
            assert_eq!(evidence.gaps.len(), 2);
            assert!(
                evidence
                    .gaps
                    .iter()
                    .all(|gap| gap.kind == EvidenceGapKind::GeneratedSyntax)
            );
            let legacy = catalog
                .resolve_evidence(&owner, &library, &citation, None)
                .await
                .unwrap();
            assert!(matches!(&legacy.as_slice(),
                [ResolvedEvidence { location: EvidenceLocation::DocxText(locator), bytes }]
                    if locator.part_name == PART && locator.paragraph_index == 2
                    && (locator.utf8_bytes.start(), locator.utf8_bytes.end()) == (20,30)
                    && bytes == b"alpha beta"
            ));
        }
    }
    println!("Verified saved DOCX locations");
}

#[tokio::test]
#[ignore = "requires a disposable MariaDB server"]
async fn docx_markdown_reparse_agrees_with_sealed_structure_and_evidence() {
    with_test_database(exercise_rendered_structure).await;
}

async fn exercise_rendered_structure(options: MySqlConnectOptions) {
    let root = tempfile::tempdir().unwrap();
    let pool = MySqlPoolOptions::new().connect_with(options).await.unwrap();
    migrate(&pool).await;
    let catalog = MariaDbCatalog::open(pool.clone(), root.path())
        .await
        .unwrap();
    let owner = caller("owner");
    let library = LibraryId("rendered-word".into());
    catalog.create_library(&owner, &library).await.unwrap();
    let original = docx(
        r#"
        <w:p><w:r><w:t>alpha</w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve"> beta</w:t></w:r></w:p>
        <w:p><w:r><w:t>A</w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>!</w:t></w:r><w:r><w:t>B</w:t></w:r></w:p>
        <w:p><w:pPr><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>Heading</w:t><w:br/><w:t>continued</w:t></w:r></w:p>
        <w:p><w:r><w:br/></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>Hello</w:t></w:r></w:p>
        <w:p><w:r><w:t>Start</w:t><w:br/><w:t xml:space="preserve">    indented</w:t></w:r></w:p>
        <w:p><w:r><w:t>&lt;!----&gt;&lt;br&gt;&lt;script&gt;alert(1)&lt;/script&gt;</w:t></w:r></w:p>
    "#,
    );
    let revision = SourceRevision {
        library_id: library.clone(),
        source_id: SourceId("doc".into()),
        revision_id: RevisionId("r1".into()),
        filename: Some("visible.docx".into()),
        media_type_hint: None,
        byte_len: original.len() as u64,
        sha256: Sha256::digest(&original).into(),
    };
    let representation = RepresentationId("docx".into());
    let context = ParseContext {
        max_input_bytes: 8192,
        max_buffered_text_bytes: 4096,
        max_blocks: 20,
        max_diagnostics: 10,
        max_diagnostic_bytes: 4096,
        max_coverage_ranges: 20,
        is_cancelled: &|| false,
    };
    let package = catalog
        .import_package(
            &owner,
            &revision,
            &representation,
            Path::new("visible"),
            &original,
            &context,
        )
        .await
        .unwrap();
    let package_path = root.path().join(&package.relative_directory);
    let manifest: PackageManifestV2 =
        serde_json::from_slice(&fs::read(package_path.join("manifest.json")).unwrap()).unwrap();
    let markdown = fs::read_to_string(package_path.join("content.md")).unwrap();
    let Node::Root(parsed) =
        markdown::to_mdast(&markdown, &markdown::ParseOptions::default()).unwrap()
    else {
        panic!("expected a Markdown root")
    };
    assert_eq!(parsed.children.len(), 6);
    assert_eq!(manifest.blocks.len(), parsed.children.len());
    assert_eq!(manifest.renderer_version, "2");
    assert_eq!(
        manifest.render_html(&markdown).unwrap(),
        concat!(
            "<p>alpha <strong>beta</strong></p>\n",
            "<p>A<strong>!</strong>B</p>\n",
            "<h2>Heading<br>continued</h2>\n",
            "<p><br><strong>Hello</strong></p>\n",
            "<p>Start<br>&nbsp;&nbsp;&nbsp;&nbsp;indented</p>\n",
            "<p>&lt;!----&gt;&lt;br&gt;&lt;script&gt;alert(1)&lt;/script&gt;</p>\n",
        )
    );
    let limits = EvidenceReadLimits {
        max_total_bytes: 65_536,
        max_output_bytes: 100,
        max_buffered_text_bytes: 4096,
    };
    for (index, ((block, node), (visible, expected_bold, ranges))) in manifest
        .blocks
        .iter()
        .zip(&parsed.children)
        .zip([
            ("alpha beta", Some("beta"), &[(0, 10, "alpha beta")][..]),
            ("A!B", Some("!"), &[(0, 3, "A!B")][..]),
            (
                "Heading\ncontinued",
                None,
                &[(0, 7, "Heading"), (7, 8, "\n"), (8, 17, "continued")][..],
            ),
            (
                "\nHello",
                Some("Hello"),
                &[(0, 1, "\n"), (1, 6, "Hello")][..],
            ),
            (
                "Start\n    indented",
                None,
                &[(0, 5, "Start"), (5, 6, "\n"), (6, 18, "    indented")][..],
            ),
            (
                "<!----><br><script>alert(1)</script>",
                None,
                &[(0, 36, "<!----><br><script>alert(1)</script>")][..],
            ),
        ])
        .enumerate()
    {
        let children = match (&block.kind, node) {
            (BlockKind::Paragraph, Node::Paragraph(paragraph)) => &paragraph.children,
            (BlockKind::Heading { level }, Node::Heading(heading)) if *level == heading.depth => {
                &heading.children
            }
            _ => panic!("parsed block disagrees with the manifest: {node:?}"),
        };
        let position = node.position().unwrap();
        assert_eq!(
            block.markdown,
            MarkdownByteSpan::new(
                position.start.offset as u64,
                position.end.offset as u64,
                &markdown
            )
        );
        assert_eq!(visible_text(children), visible);
        let parsed_bold: Vec<_> = children
            .iter()
            .filter_map(|node| {
                let Node::Strong(strong) = node else {
                    return None;
                };
                let position = strong.position.as_ref().unwrap();
                Some((
                    MarkdownByteSpan::new(
                        position.start.offset as u64,
                        position.end.offset as u64,
                        &markdown,
                    )
                    .unwrap(),
                    visible_text(&strong.children),
                ))
            })
            .collect();
        let sealed_bold: Vec<_> = block
            .inline
            .iter()
            .filter_map(|annotation| match annotation {
                InlineAnnotation::Markup {
                    markdown,
                    markup: InlineMarkup::Strong,
                } => Some(*markdown),
                _ => None,
            })
            .collect();
        assert_eq!(
            parsed_bold
                .iter()
                .map(|(span, _)| *span)
                .collect::<Vec<_>>(),
            sealed_bold
        );
        assert_eq!(
            parsed_bold.first().map(|(_, text)| text.as_str()),
            expected_bold
        );
        let anchor_id = block.anchors[0];
        assert_eq!(
            manifest
                .anchors
                .iter()
                .find(|anchor| anchor.id == anchor_id)
                .unwrap()
                .visible_text
                .as_deref(),
            Some(visible),
        );
        let citation = catalog
            .issue_citation_for_selection(
                &owner,
                &library,
                &revision.source_id,
                &revision.revision_id,
                &representation,
                CitationSelection {
                    anchor_id,
                    markdown: block.markdown.unwrap(),
                },
            )
            .await
            .unwrap();
        let evidence = catalog
            .resolve_citation_evidence(&owner, &library, &citation, None, &limits)
            .await
            .unwrap();
        assert_eq!(evidence.fragments.len(), ranges.len());
        for (fragment, (start, end, bytes)) in evidence.fragments.iter().zip(ranges) {
            assert_eq!(fragment.location.locator.address["paragraph"], index);
            let span = fragment.text_bytes.unwrap();
            assert_eq!((span.start(), span.end()), (*start, *end));
            assert_eq!(fragment.payload.bytes, bytes.as_bytes());
        }
    }
    pool.close().await;
}

fn visible_text(children: &[Node]) -> String {
    children
        .iter()
        .map(|node| match node {
            Node::Text(text) => text.value.clone(),
            Node::Strong(strong) => visible_text(&strong.children),
            Node::Html(html) if html.value == "<!---->" => String::new(),
            _ => panic!("unexpected inline node: {node:?}"),
        })
        .collect()
}

pub(in crate::catalog) fn docx(body: &str) -> Vec<u8> {
    let document = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}</w:body></w:document>"#
    );
    let relationships = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    for (path, data) in [
        ("_rels/.rels", relationships),
        ("word/document.xml", &document),
    ] {
        archive
            .start_file(
                path,
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
        archive.write_all(data.as_bytes()).unwrap();
    }
    archive.finish().unwrap().into_inner()
}
