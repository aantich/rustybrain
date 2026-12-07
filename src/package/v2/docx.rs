use super::{PackageManifestV2, invalid};
use crate::package::{invalid_package, markdown_span, storage, visible_span};
use crate::{
    AnchorId, ArtifactId, BlockId, BlockKind, CatalogError, CoverageScope, CoverageState,
    DocxAdapter, DocxBodyCoverage, DocxInline, DocxLimits, DocxParagraphByteSpan,
    DocxProjectionVersion, DocxTextLocator, EvidenceGap, EvidenceGapKind, EvidenceOperation,
    EvidencePrecision, EvidenceRun, EvidenceTarget, InlineAnnotation, InlineMarkup, IntakeError,
    NativeContainer, NativeContainerId, NativeEvidenceResolver, NativeLocator, PackageAnchorV2,
    PackageBlockV2, PackageReport, ParseContext, Part, PartId, RepresentationId, SourceRevision,
    TextByteSpan, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const SCHEME: &str = "rustybrain/ooxml-paragraph";
const PROFILE: DocxProjectionVersion = DocxProjectionVersion::V1;
const LIMITS: DocxLimits = DocxLimits {
    max_expanded_xml_bytes: 64 * 1024 * 1024,
    max_retained_inline_items: 100_000,
};

#[derive(Serialize, Deserialize)]
struct ParagraphAddress {
    part: String,
    paragraph: u32,
}

pub(crate) struct DocxParagraphResolver;

impl NativeEvidenceResolver for DocxParagraphResolver {
    fn scheme(&self) -> &'static str {
        SCHEME
    }
    fn version(&self) -> u32 {
        1
    }

    fn validate(&self, container: &NativeContainer) -> Result<(), IntakeError> {
        if container.artifact != ArtifactId::Original {
            return Err(invalid("DOCX paragraph must name the retained original"));
        }
        paragraph_address(container)?;
        Ok(())
    }

    fn resolve(
        &self,
        container: &NativeContainer,
        requests: &[Option<TextByteSpan>],
        operation: &mut dyn EvidenceOperation,
    ) -> Result<(), IntakeError> {
        let address = paragraph_address(container)?;
        let original = operation.read_verified(&container.artifact)?;
        let options = ParseContext {
            max_input_bytes: original.len() as u64,
            max_buffered_text_bytes: operation.max_buffered_text_bytes(),
            max_blocks: 1,
            max_diagnostics: 0,
            max_diagnostic_bytes: 0,
            max_coverage_ranges: 0,
            is_cancelled: &|| false,
        };
        let locator = DocxTextLocator {
            part_name: address.part,
            paragraph_index: address.paragraph,
            utf8_bytes: DocxParagraphByteSpan::from_ordered(0, 0),
        };
        let allowance = operation
            .remaining_bytes()
            .min(LIMITS.max_expanded_xml_bytes);
        let mut expansion = allowance;
        let paragraph = DocxAdapter.project_paragraph_with_budget(
            &original,
            &locator,
            PROFILE,
            &options,
            &LIMITS,
            &mut expansion,
        );
        operation.charge_expanded(allowance - expansion)?;
        let paragraph = paragraph?;
        for (index, range) in requests.iter().enumerate() {
            let text = match range {
                Some(range) => range
                    .slice(&paragraph.text)
                    .ok_or_else(|| invalid("DOCX evidence exceeds its paragraph"))?,
                None => &paragraph.text,
            };
            operation.write_payload_chunk(index, text.as_bytes())?;
            operation.finish_payload(index, "text/plain; charset=utf-8")?;
        }
        Ok(())
    }
}

fn paragraph_address(container: &NativeContainer) -> Result<ParagraphAddress, IntakeError> {
    serde_json::from_value(container.locator.address.clone())
        .map_err(|_| invalid("invalid DOCX paragraph address"))
}

pub(crate) fn build_docx(
    workspace_id: &WorkspaceId,
    revision: &SourceRevision,
    representation_id: &RepresentationId,
    original: &[u8],
    context: &ParseContext<'_>,
) -> Result<(PackageManifestV2, String), CatalogError> {
    let projection = DocxAdapter
        .project(original, PROFILE, context, &LIMITS)
        .map_err(storage)?;
    let coverage_locator = |address| NativeLocator {
        scheme: "rustybrain/ooxml-body".into(),
        version: 1,
        address,
    };
    let mut manifest = PackageManifestV2 {
        schema_version: 2,
        workspace_id: workspace_id.clone(),
        revision: revision.clone(),
        representation_id: representation_id.clone(),
        source_format: "docx".into(),
        adapter_version: "1".into(),
        renderer_version: "2".into(),
        options_sha256: Sha256::digest(b"{\"projection\":1}").into(),
        markdown_sha256: [0; 32],
        parts: vec![Part { id: PartId(0), label: Some(projection.part_name.clone()) }],
        blocks: Vec::new(),
        anchors: Vec::new(),
        artifacts: Vec::new(),
        report: PackageReport {
            status: projection.status,
            diagnostics: projection.diagnostics,
            omitted_diagnostics: projection.omitted_diagnostics,
            coverage: vec![CoverageScope {
                scope: coverage_locator(serde_json::json!({"part": projection.part_name})),
                capability: "body-paragraph-text".into(),
                total_units: projection.coverage.body_element_count.map(u64::from),
                truncated: projection.coverage.truncated,
                regions: projection.coverage.regions.into_iter().map(|coverage| {
                    let (span, state, kind) = match coverage {
                        DocxBodyCoverage::Inspected(span) => (span, CoverageState::Inspected, "paragraph-or-metadata"),
                        DocxBodyCoverage::SkippedTable(span) => (span, CoverageState::Skipped, "table"),
                        DocxBodyCoverage::SkippedOther(span) => (span, CoverageState::Skipped, "other"),
                        DocxBodyCoverage::Unknown(span) => (span, CoverageState::Unknown, "unknown"),
                    };
                    (coverage_locator(serde_json::json!({
                        "part": projection.part_name, "start": span.start(), "end": span.end(), "kind": kind
                    })), state)
                }).collect(),
            }],
        },
        containers: Vec::new(),
    };
    let mut markdown = String::new();
    for paragraph in &projection.paragraphs {
        context.check_cancelled().map_err(storage)?;
        let id = u64::from(paragraph.paragraph_index) + 1;
        let start = markdown.len() as u64;
        let mut block = PackageBlockV2 {
            id: BlockId(id),
            part_id: PartId(0),
            parent_id: None,
            kind: paragraph.kind.clone(),
            markdown: None,
            anchors: Vec::new(),
            inline: Vec::new(),
        };
        if !paragraph.text.is_empty() {
            let anchor_id = AnchorId(id);
            let container = NativeContainerId(id);
            let mut anchor = PackageAnchorV2 {
                id: anchor_id,
                markdown: None,
                visible_text: Some(paragraph.text.clone()),
                runs: Vec::new(),
                gaps: Vec::new(),
            };
            if let BlockKind::Heading { level } = block.kind {
                generated(
                    &mut markdown,
                    &mut anchor,
                    &format!("{} ", "#".repeat(level as usize)),
                )?;
            }
            let mut continuity = 0;
            for item in &paragraph.inlines {
                match item {
                    DocxInline::Omission { .. } => continuity += 1,
                    DocxInline::Text { span, bold } => {
                        let text = paragraph
                            .text
                            .get(span.start() as usize..span.end() as usize)
                            .ok_or_else(invalid_package)?;
                        let strong = if *bold {
                            let trimmed = text.trim_start_matches(char::is_whitespace);
                            let start = span.end() - trimmed.len() as u64;
                            let end =
                                start + trimmed.trim_end_matches(char::is_whitespace).len() as u64;
                            (start < end).then_some((start, end))
                        } else {
                            None
                        };
                        let mut strong_begin = None;
                        for (offset, character) in text.char_indices() {
                            let start = span.start() + offset as u64;
                            let end = start + character.len_utf8() as u64;
                            if strong.is_some_and(|(first, _)| first == start) {
                                // A comment adds a punctuation boundary without
                                // adding visible text or joining delimiter runs.
                                if markdown.ends_with("**")
                                    || (!character.is_alphanumeric()
                                        && markdown.chars().next_back().is_some_and(|c| {
                                            !c.is_whitespace() && !c.is_ascii_punctuation()
                                        }))
                                {
                                    generated(&mut markdown, &mut anchor, "<!---->")?;
                                }
                                strong_begin = Some(markdown.len() as u64);
                                generated(&mut markdown, &mut anchor, "**")?;
                            }
                            let current = markdown.len() as u64;
                            if let Some(entity) = match character {
                                '\t' => Some("&#9;"),
                                // Keep the break inside the Markdown block and
                                // preserve whitespace on either side of it.
                                '\n' => Some("&#10;"),
                                ' ' if start == 0 || end == paragraph.text.len() as u64 => {
                                    Some("&#32;")
                                }
                                _ => None,
                            } {
                                markdown.push_str(entity);
                                anchor.runs.push(EvidenceRun::Whole {
                                    markdown: Some(markdown_span(
                                        current,
                                        markdown.len() as u64,
                                        &markdown,
                                    )?),
                                    visible: Some(visible_span(
                                        start as usize,
                                        end as usize,
                                        &paragraph.text,
                                    )?),
                                    target: EvidenceTarget::Text {
                                        container,
                                        bytes: TextByteSpan::from_ordered(start, end),
                                    },
                                    precision: EvidencePrecision::Exact,
                                });
                            } else {
                                if character.is_ascii_punctuation() {
                                    generated(&mut markdown, &mut anchor, "\\")?;
                                }
                                let current = markdown.len() as u64;
                                markdown.push(character);
                                let rendered =
                                    markdown_span(current, markdown.len() as u64, &markdown)?;
                                if let Some(EvidenceRun::Text {
                                    markdown: previous,
                                    visible,
                                    bytes,
                                    continuity: group,
                                    ..
                                }) = anchor.runs.last_mut()
                                    && previous.end() == current
                                    && bytes.end() == start
                                    && *group == continuity
                                {
                                    *previous =
                                        markdown_span(previous.start(), rendered.end(), &markdown)?;
                                    *visible = visible_span(
                                        visible.start() as usize,
                                        end as usize,
                                        &paragraph.text,
                                    )?;
                                    *bytes = TextByteSpan::from_ordered(bytes.start(), end);
                                } else {
                                    anchor.runs.push(EvidenceRun::Text {
                                        markdown: rendered,
                                        visible: visible_span(
                                            start as usize,
                                            end as usize,
                                            &paragraph.text,
                                        )?,
                                        container,
                                        bytes: TextByteSpan::from_ordered(start, end),
                                        continuity,
                                    });
                                }
                            }
                            if strong.is_some_and(|(_, last)| last == end) {
                                generated(&mut markdown, &mut anchor, "**")?;
                                let begin = strong_begin.take().ok_or_else(invalid_package)?;
                                block.inline.push(InlineAnnotation::Markup {
                                    markdown: markdown_span(
                                        begin,
                                        markdown.len() as u64,
                                        &markdown,
                                    )?,
                                    markup: InlineMarkup::Strong,
                                });
                                if !character.is_alphanumeric()
                                    && paragraph.text[end as usize..].chars().next().is_some_and(
                                        |c| !c.is_whitespace() && !c.is_ascii_punctuation(),
                                    )
                                {
                                    generated(&mut markdown, &mut anchor, "<!---->")?;
                                }
                            }
                        }
                    }
                }
            }
            let extent = markdown_span(start, markdown.len() as u64, &markdown)?;
            anchor.markdown = Some(extent);
            block.markdown = Some(extent);
            block.anchors.push(anchor_id);
            manifest.containers.push(NativeContainer {
                id: container,
                artifact: ArtifactId::Original,
                locator: NativeLocator {
                    scheme: SCHEME.into(),
                    version: 1,
                    address: serde_json::to_value(ParagraphAddress {
                        part: projection.part_name.clone(),
                        paragraph: paragraph.paragraph_index,
                    })
                    .map_err(storage)?,
                },
            });
            manifest.anchors.push(anchor);
            markdown.push_str("\n\n");
        }
        manifest.blocks.push(block);
    }
    manifest.markdown_sha256 = Sha256::digest(markdown.as_bytes()).into();
    manifest
        .validate_mappings(&markdown, |id| {
            let index = usize::try_from(id.0.checked_sub(1)?).ok()?;
            projection
                .paragraphs
                .get(index)
                .map(|paragraph| paragraph.text.as_str())
        })
        .map_err(storage)?;
    Ok((manifest, markdown))
}

fn generated(
    markdown: &mut String,
    anchor: &mut PackageAnchorV2,
    text: &str,
) -> Result<(), CatalogError> {
    let start = markdown.len() as u64;
    markdown.push_str(text);
    anchor.gaps.push(EvidenceGap {
        markdown: markdown_span(start, markdown.len() as u64, markdown)?,
        kind: EvidenceGapKind::GeneratedSyntax,
    });
    Ok(())
}
