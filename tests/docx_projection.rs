use std::io::{Cursor, Write};

use rustybrain::{
    BlockKind, DocxAdapter, DocxBodyCoverage, DocxBodySpan, DocxCapability, DocxInline, DocxLimits,
    DocxParagraphByteSpan, DocxProjectionVersion, DocxTextLocator, IntakeError, ParseContext,
    ParseStatus,
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

const VERSION: DocxProjectionVersion = DocxProjectionVersion::V1;
const MAIN: &str = "/word/document.xml";
const COVERAGE_BODY: &str = r#"
    <w:p><w:r><w:t xml:space="preserve">alpha </w:t></w:r>
         <w:r><w:rPr><w:b/></w:rPr><w:t>beta</w:t></w:r></w:p>
    <w:tbl><w:tr><w:tc><w:p><w:r><w:t>table text</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
    <w:p><w:r><w:t xml:space="preserve">alpha </w:t></w:r>
         <w:ins w:id="1"><w:r><w:t>omitted</w:t></w:r></w:ins>
         <w:r><w:t>beta</w:t></w:r></w:p>
"#;

fn context() -> ParseContext<'static> {
    ParseContext {
        max_input_bytes: 256 * 1024,
        max_blocks: 1000,
        max_buffered_text_bytes: 256 * 1024,
        max_diagnostics: 20,
        max_diagnostic_bytes: 1024,
        max_coverage_ranges: 100,
        is_cancelled: &|| false,
    }
}

fn limits() -> DocxLimits {
    DocxLimits {
        max_expanded_xml_bytes: 256 * 1024,
        max_retained_inline_items: 1000,
    }
}

fn locator(
    part: &str,
    index: u32,
    range: std::ops::Range<u64>,
    paragraph: &str,
) -> DocxTextLocator {
    DocxTextLocator {
        part_name: part.into(),
        paragraph_index: index,
        utf8_bytes: DocxParagraphByteSpan::new(range.start, range.end, paragraph).unwrap(),
    }
}

fn span(start: u32, end: u32) -> DocxBodySpan {
    DocxBodySpan::new(start, end).unwrap()
}

fn text(start: u64, end: u64, paragraph: &str, bold: bool) -> DocxInline {
    DocxInline::Text {
        span: DocxParagraphByteSpan::new(start, end, paragraph).unwrap(),
        bold,
    }
}

fn docx(body: &str, styles: Option<&str>) -> Vec<u8> {
    let relationships = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
      <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
    </Relationships>"#;
    let main_relationships = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
      <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
    </Relationships>"#;
    let document = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}</w:body></w:document>"#,
    );
    let content_types = r#"
      <Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
        <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
        <Default Extension="xml" ContentType="application/xml"/>
        <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
        <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
      </Types>"#;
    let mut members = vec![
        ("[Content_Types].xml", content_types),
        ("_rels/.rels", relationships),
        ("word/document.xml", document.as_str()),
    ];
    if let Some(styles) = styles {
        members.push(("word/_rels/document.xml.rels", main_relationships));
        members.push(("word/styles.xml", styles));
    }
    archive(&members)
}

fn archive<T: AsRef<[u8]>>(members: &[(&str, T)]) -> Vec<u8> {
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, contents) in members {
        archive
            .start_file(
                *name,
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
            )
            .unwrap();
        archive.write_all(contents.as_ref()).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

#[test]
fn docx_projection_separates_paragraph_indexes_from_body_coverage_and_tracks_omissions() {
    let original = docx(COVERAGE_BODY, None);
    let projection = DocxAdapter
        .project(&original, VERSION, &context(), &limits())
        .unwrap();

    assert_eq!(projection.part_name, MAIN);
    assert_eq!(projection.version, VERSION);
    assert_eq!(projection.status, ParseStatus::Partial);
    assert_eq!(
        projection.coverage.capability,
        DocxCapability::BodyParagraphText
    );
    assert_eq!(projection.coverage.body_element_count, Some(3));
    assert!(!projection.coverage.truncated);
    assert_eq!(
        projection.coverage.regions,
        [
            DocxBodyCoverage::Inspected(span(0, 1)),
            DocxBodyCoverage::SkippedTable(span(1, 2)),
            DocxBodyCoverage::Inspected(span(2, 3)),
        ],
    );
    let [first, second] = projection.paragraphs.as_slice() else {
        panic!("two direct paragraphs");
    };
    assert_eq!(first.paragraph_index, 0);
    assert_eq!(second.paragraph_index, 1);
    let phrase = "alpha beta";
    assert_eq!(first.text, phrase);
    assert_eq!(second.text, phrase);
    assert_eq!(
        first.inlines,
        [text(0, 6, phrase, false), text(6, 10, phrase, true)]
    );
    assert_eq!(
        second.inlines,
        [
            text(0, 6, phrase, false),
            DocxInline::Omission { at_utf8_byte: 6 },
            text(6, 10, phrase, false)
        ],
    );
    assert_eq!(projection.diagnostics.len(), 2);
    assert!(
        projection
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.source.is_none())
    );
    let found = DocxAdapter
        .project_paragraph(
            &original,
            &locator(MAIN, 1, 0..10, phrase),
            VERSION,
            &context(),
            &limits(),
        )
        .unwrap();
    assert_eq!(&found, second);
}

#[test]
fn docx_coverage_coalesces_before_capping_and_keeps_a_known_total() {
    let original = docx("<w:p/><w:p/><w:tbl/><w:tbl/><w:sdt/><w:p/>", None);
    let mut context = context();
    context.max_coverage_ranges = 2;
    context.max_diagnostics = 0;
    let projection = DocxAdapter
        .project(&original, VERSION, &context, &limits())
        .unwrap();
    assert_eq!(projection.coverage.body_element_count, Some(6));
    assert!(projection.coverage.truncated);
    assert_eq!(
        projection.coverage.regions,
        [
            DocxBodyCoverage::Inspected(span(0, 2)),
            DocxBodyCoverage::SkippedTable(span(2, 4))
        ],
    );
    assert!(projection.diagnostics.is_empty());
    assert_eq!(projection.omitted_diagnostics, 3);
    assert_eq!(
        projection
            .paragraphs
            .iter()
            .map(|paragraph| paragraph.paragraph_index)
            .collect::<Vec<_>>(),
        [0, 1, 2]
    );

    context.max_coverage_ranges = 0;
    context.max_diagnostics = 20;
    context.max_diagnostic_bytes = 0;
    let projection = DocxAdapter
        .project(&original, VERSION, &context, &limits())
        .unwrap();
    assert_eq!(projection.coverage.body_element_count, Some(6));
    assert!(projection.coverage.truncated);
    assert!(projection.coverage.regions.is_empty());
    assert_eq!(projection.omitted_diagnostics, 3);
}

#[test]
fn docx_reconstructs_the_second_occurrence_across_styled_runs() {
    let body = r#"
      <w:p><w:pPr><w:pStyle w:val="CustomHeading"/></w:pPr><w:r><w:t>Release notes</w:t></w:r></w:p>
      <w:p/>
      <w:p><w:r><w:t xml:space="preserve">alpha beta | 🦀 | </w:t></w:r>
           <w:r><w:t xml:space="preserve">alpha </w:t></w:r>
           <w:r><w:rPr><w:b w:val="true"/></w:rPr><w:t>beta</w:t></w:r>
           <w:r><w:t>!</w:t></w:r></w:p>
      <w:p><w:r><w:t> A &amp; B  </w:t><w:tab/><w:t>C</w:t><w:br/><w:t>D</w:t><w:cr/><w:t>E</w:t></w:r></w:p>
    "#;
    let styles = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
        <w:style w:type="paragraph" w:styleId="CustomHeading"><w:basedOn w:val="HeadingBase"/></w:style>
        <w:style w:type="paragraph" w:styleId="HeadingBase"><w:pPr><w:outlineLvl w:val="1"/></w:pPr></w:style>
    </w:styles>"#;
    let original = docx(body, Some(styles));
    let projection = DocxAdapter
        .project(&original, VERSION, &context(), &limits())
        .unwrap();
    assert_eq!(projection.status, ParseStatus::Complete);
    assert_eq!(
        projection.paragraphs[0].kind,
        BlockKind::Heading { level: 2 }
    );
    assert!(projection.paragraphs[1].text.is_empty());
    assert_eq!(projection.paragraphs[3].text, "A & B\tC\nD\nE");
    let paragraph = "alpha beta | 🦀 | alpha beta!";
    let target = locator(MAIN, 2, 20..30, paragraph);
    let found = DocxAdapter
        .project_paragraph(&original, &target, VERSION, &context(), &limits())
        .unwrap();
    assert_eq!(found, projection.paragraphs[2]);
    assert_eq!(found.paragraph_index, 2);
    assert_eq!(found.text, paragraph);
    assert_eq!(&found.text[20..30], "alpha beta");
    assert_eq!(
        found.inlines,
        [
            text(0, 26, paragraph, false),
            text(26, 30, paragraph, true),
            text(30, 31, paragraph, false),
        ]
    );

    let empty = locator(MAIN, 1, 0..0, "");
    assert_eq!(
        DocxAdapter
            .project_paragraph(&original, &empty, VERSION, &context(), &limits())
            .unwrap(),
        projection.paragraphs[1],
    );
}

#[test]
fn docx_targeted_projection_stops_before_the_trailing_body() {
    let original = docx(
        &format!(
            "<w:p><w:r><w:t>target</w:t></w:r></w:p><w:p><w:r><w:t>{}</w:t></w:r></w:p>",
            "x".repeat(24_000)
        ),
        None,
    );
    let mut limits = limits();
    limits.max_expanded_xml_bytes = 1024;
    let target = locator(MAIN, 0, 0..6, "target");
    let found = DocxAdapter
        .project_paragraph(&original, &target, VERSION, &context(), &limits)
        .unwrap();
    assert_eq!(found.text, "target");
    assert!(matches!(
        DocxAdapter.project(&original, VERSION, &context(), &limits),
        Err(IntakeError::LimitExceeded {
            resource: "DOCX expanded XML bytes"
        }),
    ));
    let beyond_budget = locator(MAIN, 1, 0..1, "x");
    assert!(matches!(
        DocxAdapter.project_paragraph(&original, &beyond_budget, VERSION, &context(), &limits),
        Err(IntakeError::LimitExceeded {
            resource: "DOCX expanded XML bytes"
        }),
    ));
}

#[test]
fn docx_rejects_wrong_parts_missing_paragraphs_and_invalid_utf8_boundaries() {
    let original = docx("<w:p><w:r><w:t>🦀b</w:t></w:r></w:p>", None);
    let valid = DocxParagraphByteSpan::new(0, 1, "a").unwrap();
    for target in [
        locator("/word/header.xml", 0, 0..4, "🦀"),
        locator(MAIN, 1, 0..4, "🦀"),
        DocxTextLocator {
            part_name: MAIN.into(),
            paragraph_index: 0,
            utf8_bytes: valid,
        },
        locator(MAIN, 0, 0..6, "longer"),
    ] {
        assert!(matches!(
            DocxAdapter.project_paragraph(&original, &target, VERSION, &context(), &limits()),
            Err(IntakeError::InvalidInput(message)) if message.contains("invalid DOCX paragraph locator")
        ));
    }
}

#[test]
fn docx_counts_empty_paragraphs_and_omissions_against_retention_limits() {
    let mut context = context();
    context.max_blocks = 1;
    assert!(matches!(
        DocxAdapter.project(&docx("<w:p/><w:p/>", None), VERSION, &context, &limits()),
        Err(IntakeError::LimitExceeded { resource: "blocks" }),
    ));
    context.max_blocks = 10;
    context.max_buffered_text_bytes = 0;
    let mut limits = limits();
    limits.max_retained_inline_items = 1;
    let original = docx("<w:p><w:ins/></w:p><w:p><w:ins/></w:p>", None);
    assert!(matches!(
        DocxAdapter.project(&original, VERSION, &context, &limits),
        Err(IntakeError::LimitExceeded {
            resource: "DOCX retained inline items"
        }),
    ));

    context.max_buffered_text_bytes = 2;
    let original = docx("<w:p><w:r><w:t>ab</w:t><w:t>c</w:t></w:r></w:p>", None);
    assert!(matches!(
        DocxAdapter.project(&original, VERSION, &context, &limits),
        Err(IntakeError::LimitExceeded {
            resource: "buffered text bytes"
        }),
    ));
}

#[test]
fn docx_budget_charges_expansion_across_metadata_and_main_part() {
    let styles = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
        <w:style w:type="paragraph" w:styleId="Heading1"/>
    </w:styles>"#;
    let original = docx("<w:p><w:r><w:t>target</w:t></w:r></w:p>", Some(styles));
    let mut zip = ZipArchive::new(Cursor::new(&original)).unwrap();
    let expanded: u64 = [
        "_rels/.rels",
        "word/_rels/document.xml.rels",
        "word/styles.xml",
        "word/document.xml",
    ]
    .iter()
    .map(|part| zip.by_name(part).unwrap().size())
    .sum();
    let mut limits = limits();
    limits.max_expanded_xml_bytes = expanded - 1;
    assert!(matches!(
        DocxAdapter.project(&original, VERSION, &context(), &limits),
        Err(IntakeError::LimitExceeded {
            resource: "DOCX expanded XML bytes"
        }),
    ));
    for budget in [expanded, expanded + 1] {
        limits.max_expanded_xml_bytes = budget;
        DocxAdapter
            .project(&original, VERSION, &context(), &limits)
            .unwrap();
    }
}

#[test]
fn docx_rejects_oversized_xml_text_before_trimming_or_retaining_it() {
    let mut context = context();
    context.max_buffered_text_bytes = 2;
    let valid = docx("<w:p><w:r><w:t>OK</w:t></w:r></w:p>", None);
    assert_eq!(
        DocxAdapter
            .project(&valid, VERSION, &context, &limits())
            .unwrap()
            .paragraphs[0]
            .text,
        "OK"
    );
    let encoded = docx("<w:p><w:r><w:t>&amp;K</w:t></w:r></w:p>", None);
    assert_eq!(
        DocxAdapter
            .project(&encoded, VERSION, &context, &limits())
            .unwrap()
            .paragraphs[0]
            .text,
        "&K"
    );
    for value in [
        format!("{}OK", " ".repeat(32768)),
        "x".repeat(32770),
        format!("<![CDATA[{}OK]]>", " ".repeat(32768)),
        "&#32;".repeat(6554),
    ] {
        let original = docx(&format!("<w:p><w:r><w:t>{value}</w:t></w:r><w:p/>"), None);
        assert!(matches!(
            DocxAdapter.project(&original, VERSION, &context, &limits()),
            Err(IntakeError::LimitExceeded {
                resource: "buffered text bytes"
            })
        ));
    }
}

#[test]
fn docx_live_text_budget_handles_utf16_in_both_byte_orders() {
    let relationships = br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let document = r#"<?xml version="1.0" encoding="UTF-16"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>🦀</w:t></w:r></w:p></w:body></w:document>"#;
    for little_endian in [false, true] {
        let mut encoded = Vec::new();
        for unit in std::iter::once(0xfeff).chain(document.encode_utf16()) {
            encoded.extend(if little_endian {
                unit.to_le_bytes()
            } else {
                unit.to_be_bytes()
            });
        }
        let original = archive(&[
            ("_rels/.rels", relationships.as_slice()),
            ("word/document.xml", encoded.as_slice()),
        ]);
        let mut context = context();
        context.max_buffered_text_bytes = 4;
        let parsed = DocxAdapter
            .project(&original, VERSION, &context, &limits())
            .unwrap();
        assert_eq!(parsed.paragraphs[0].text, "🦀");
        context.max_buffered_text_bytes = 3;
        assert!(matches!(
            DocxAdapter.project(&original, VERSION, &context, &limits()),
            Err(IntakeError::LimitExceeded {
                resource: "buffered text bytes"
            })
        ));
    }
}

#[test]
fn docx_numeric_references_ignore_leading_zeroes_at_the_decoded_byte_limit() {
    let zeroes = "0".repeat(32_768);
    for (spelling, expected) in [
        (format!("&#{zeroes}65;"), "A"),
        (format!("&#x{zeroes}41;"), "A"),
        (format!("&#{zeroes}129408;"), "🦀"),
        (format!("&#x{zeroes}1F980;"), "🦀"),
    ] {
        let original = docx(
            &format!("<w:p><w:r><w:t>{spelling}</w:t></w:r></w:p>"),
            None,
        );
        let mut context = context();
        context.max_buffered_text_bytes = expected.len();
        assert_eq!(
            DocxAdapter
                .project(&original, VERSION, &context, &limits())
                .unwrap()
                .paragraphs[0]
                .text,
            expected,
        );
        context.max_buffered_text_bytes -= 1;
        assert!(matches!(
            DocxAdapter.project(&original, VERSION, &context, &limits()),
            Err(IntakeError::LimitExceeded {
                resource: "buffered text bytes"
            })
        ));
    }
}

#[test]
fn docx_reports_unprojected_named_character_formatting_without_omitting_text() {
    let styles = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
        <w:style w:type="character" w:styleId="Strong"><w:rPr><w:b/></w:rPr></w:style>
    </w:styles>"#;
    let original = docx(
        r#"<w:p><w:r><w:rPr><w:rStyle w:val="Strong"/></w:rPr><w:t>alpha</w:t></w:r>
        <w:r><w:t xml:space="preserve"> beta</w:t></w:r></w:p>"#,
        Some(styles),
    );
    let projection = DocxAdapter
        .project(&original, VERSION, &context(), &limits())
        .unwrap();
    assert_eq!(projection.status, ParseStatus::Partial);
    assert_eq!(projection.paragraphs[0].text, "alpha beta");
    assert!(
        projection.paragraphs[0]
            .inlines
            .iter()
            .all(|item| matches!(item, DocxInline::Text { bold: false, .. }))
    );
    assert!(projection.diagnostics.iter().any(|diagnostic| {
        diagnostic.message.contains("named character formatting") && diagnostic.source.is_none()
    }));
}
