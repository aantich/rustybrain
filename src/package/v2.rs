mod docx;
mod html;
mod markdown;
mod resolver;
mod selection;

pub(crate) use docx::DocxParagraphResolver;
pub(super) use docx::build_docx;
pub(super) use markdown::build_markdown;
pub(crate) use resolver::{
    NativeResolvers, SOURCE_TEXT_SCHEME, SourceTextResolver, resolve_native,
};
pub(crate) use selection::validate_selection;

use crate::{
    AnchorId, ArtifactId, BlockId, BlockKind, Diagnostic, EvidenceRun, EvidenceTarget,
    InlineMarkup, IntakeError, LinkTarget, MarkdownByteSpan, NativeContainer, NativeContainerId,
    NativeLocator, PackageAnchorV2, ParseStatus, Part, PartId, RepresentationId, SourceRevision,
    VisibleByteSpan, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageManifestV2 {
    pub schema_version: u32,
    pub workspace_id: WorkspaceId,
    pub revision: SourceRevision,
    pub representation_id: RepresentationId,
    pub source_format: String,
    pub adapter_version: String,
    pub renderer_version: String,
    pub options_sha256: [u8; 32],
    pub markdown_sha256: [u8; 32],
    pub parts: Vec<Part>,
    pub blocks: Vec<PackageBlockV2>,
    pub anchors: Vec<PackageAnchorV2>,
    pub artifacts: Vec<PackageArtifact>,
    pub report: PackageReport,
    pub containers: Vec<NativeContainer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageBlockV2 {
    pub id: BlockId,
    pub part_id: PartId,
    pub parent_id: Option<BlockId>,
    pub kind: BlockKind,
    pub markdown: Option<MarkdownByteSpan>,
    pub anchors: Vec<AnchorId>,
    pub inline: Vec<InlineAnnotation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InlineAnnotation {
    Markup {
        markdown: MarkdownByteSpan,
        markup: InlineMarkup,
    },
    FootnoteReference {
        markdown: MarkdownByteSpan,
        identifier: String,
        definition: BlockId,
    },
}

/// Metadata for a supplemental member. The original uses the revision digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageArtifact {
    pub id: ArtifactId,
    pub byte_len: u64,
    pub sha256: [u8; 32],
    pub media_type: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageReport {
    pub status: ParseStatus,
    pub coverage: Vec<CoverageScope>,
    pub diagnostics: Vec<Diagnostic>,
    pub omitted_diagnostics: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageScope {
    pub scope: NativeLocator,
    pub capability: String,
    pub total_units: Option<u64>,
    pub regions: Vec<(NativeLocator, CoverageState)>,
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoverageState {
    Inspected,
    Skipped,
    Unknown,
}

impl PackageManifestV2 {
    /// Checks package references and selection geometry against the canonical
    /// Markdown and the versioned text projections used by the writer.
    pub fn validate_mappings<'a>(
        &self,
        markdown: &str,
        mut native_text: impl FnMut(NativeContainerId) -> Option<&'a str>,
    ) -> Result<(), IntakeError> {
        self.validate(markdown, Some(&mut native_text))
    }

    pub(super) fn validate_layout(&self, markdown: &str) -> Result<(), IntakeError> {
        self.validate(markdown, None)
    }

    fn validate<'a>(
        &self,
        markdown: &str,
        mut native_text: Option<&mut dyn FnMut(NativeContainerId) -> Option<&'a str>>,
    ) -> Result<(), IntakeError> {
        if self.schema_version != 2
            || self.markdown_sha256.as_slice() != Sha256::digest(markdown.as_bytes()).as_slice()
        {
            return Err(invalid("invalid v2 package version or Markdown digest"));
        }

        let mut artifacts = HashSet::from([ArtifactId::Original]);
        for artifact in &self.artifacts {
            if !artifacts.insert(artifact.id) {
                return Err(invalid("duplicate or reserved package artifact ID"));
            }
        }

        let mut containers = HashSet::new();
        let mut addresses = HashSet::new();
        for container in &self.containers {
            let address = serde_json::to_vec(&container.locator)
                .map_err(|error| IntakeError::Sink(Box::new(error)))?;
            if !artifacts.contains(&container.artifact)
                || !containers.insert(container.id)
                || !addresses.insert((container.artifact, address))
            {
                return Err(invalid("invalid or duplicate native container"));
            }
        }
        let mut anchors = HashSet::new();
        for anchor in &self.anchors {
            if !anchors.insert(anchor.id) {
                return Err(invalid("duplicate package anchor ID"));
            }
            anchor.validate_mapping(markdown, &containers, &mut native_text)?;
        }

        let parts: HashSet<_> = self.parts.iter().map(|part| part.id).collect();
        let blocks: HashMap<_, _> = self.blocks.iter().map(|block| (block.id, block)).collect();
        if parts.len() != self.parts.len() || blocks.len() != self.blocks.len() {
            return Err(invalid("duplicate package part or block ID"));
        }
        let mut links = HashMap::new();
        let mut footnotes = HashMap::new();
        for block in &self.blocks {
            let (index, identifier) = match &block.kind {
                BlockKind::LinkDefinition { identifier, .. } => (&mut links, identifier),
                BlockKind::FootnoteDefinition { identifier } => (&mut footnotes, identifier),
                _ => continue,
            };
            let offset = block.markdown.map_or(u64::MAX, MarkdownByteSpan::start);
            index
                .entry(identifier.as_str())
                .and_modify(|first: &mut (u64, BlockId)| {
                    if offset < first.0 {
                        *first = (offset, block.id);
                    }
                })
                .or_insert((offset, block.id));
        }
        let mut parents = HashSet::new();
        for block in &self.blocks {
            if !parts.contains(&block.part_id)
                || block.parent_id.is_some_and(|parent| {
                    !parents.contains(&parent)
                        || blocks[&parent].part_id != block.part_id
                        || blocks[&parent]
                            .markdown
                            .zip(block.markdown)
                            .is_some_and(|(outer, inner)| !outer.contains(inner))
                })
                || block
                    .markdown
                    .is_some_and(|span| span.slice(markdown).is_none())
                || block.anchors.iter().any(|id| !anchors.contains(id))
            {
                return Err(invalid("invalid package block or block reference"));
            }
            parents.insert(block.id);
            for inline in &block.inline {
                inline.validate(markdown, block.markdown, &links, &footnotes)?;
            }
        }
        Ok(())
    }
}

impl InlineAnnotation {
    fn validate(
        &self,
        markdown: &str,
        block_span: Option<MarkdownByteSpan>,
        links: &HashMap<&str, (u64, BlockId)>,
        footnotes: &HashMap<&str, (u64, BlockId)>,
    ) -> Result<(), IntakeError> {
        let span = match self {
            Self::FootnoteReference {
                markdown,
                identifier,
                definition,
            } => {
                if !footnotes
                    .get(identifier.as_str())
                    .is_some_and(|(_, first)| first == definition)
                {
                    return Err(invalid("invalid sealed footnote reference"));
                }
                *markdown
            }
            Self::Markup { markdown, markup } => {
                if let InlineMarkup::Link(LinkTarget::Reference {
                    identifier,
                    definition,
                })
                | InlineMarkup::Image(LinkTarget::Reference {
                    identifier,
                    definition,
                }) = markup
                    && !links
                        .get(identifier.as_str())
                        .is_some_and(|(_, first)| first == definition)
                {
                    return Err(invalid("invalid sealed link or image reference"));
                }
                *markdown
            }
        };
        if span.slice(markdown).is_none() || !block_span.is_some_and(|block| block.contains(span)) {
            return Err(invalid("inline annotation is outside its block"));
        }
        Ok(())
    }
}

impl PackageAnchorV2 {
    fn validate_mapping<'a>(
        &self,
        markdown: &str,
        containers: &HashSet<NativeContainerId>,
        native_text: &mut Option<&mut dyn FnMut(NativeContainerId) -> Option<&'a str>>,
    ) -> Result<(), IntakeError> {
        let mut ranges = Vec::new();
        let mut run_end = 0;
        let mut visible_end = 0;
        for run in &self.runs {
            let (mapped, visible) = match run {
                EvidenceRun::Text {
                    markdown: mapped,
                    visible,
                    container,
                    bytes,
                    ..
                } => {
                    validate_container(containers, *container)?;
                    if let Some(rendered) = mapped.slice(markdown)
                        && !rendered.is_empty()
                        && bytes.end() - bytes.start() == rendered.len() as u64
                        && self.visible_slice(*visible) == Some(rendered)
                        && native_text.as_mut().is_none_or(|project| {
                            project(*container).and_then(|text| bytes.slice(text)) == Some(rendered)
                        })
                    {
                        (Some(*mapped), Some(*visible))
                    } else {
                        return Err(invalid("text run bytes disagree across address spaces"));
                    }
                }
                EvidenceRun::Whole {
                    markdown,
                    visible,
                    target,
                    ..
                } => {
                    match target {
                        EvidenceTarget::Text { container, bytes } => {
                            validate_container(containers, *container)?;
                            if bytes.start() == bytes.end()
                                || native_text.as_mut().is_some_and(|project| {
                                    project(*container)
                                        .and_then(|text| bytes.slice(text))
                                        .is_none()
                                })
                            {
                                return Err(invalid("whole run exceeds its native text"));
                            }
                        }
                        EvidenceTarget::Native(container) => {
                            validate_container(containers, *container)?;
                        }
                    }
                    (*markdown, *visible)
                }
            };
            if let Some(visible) = visible {
                if visible.start() < visible_end
                    || self.visible_slice(visible).is_none_or(str::is_empty)
                {
                    return Err(invalid("invalid or out-of-order visible run"));
                }
                visible_end = visible.end();
            }
            if let Some(mapped) = mapped {
                if mapped.start() < run_end {
                    return Err(invalid("Markdown runs must be in selection order"));
                }
                run_end = mapped.end();
                ranges.push(mapped);
            }
        }
        ranges.extend(self.gaps.iter().map(|gap| gap.markdown));
        if let Some(extent) = self.markdown {
            if extent.slice(markdown).is_none_or(str::is_empty) {
                return Err(invalid("invalid anchor Markdown extent"));
            }
            ranges.sort_unstable_by_key(|range| range.start());
            let mut cursor = extent.start();
            for range in ranges {
                if range.start() != cursor || range.slice(markdown).is_none_or(str::is_empty) {
                    return Err(invalid("overlapping or unaccounted Markdown in anchor"));
                }
                cursor = range.end();
            }
            if cursor != extent.end() {
                return Err(invalid("runs and gaps must cover the anchor Markdown"));
            }
        } else if !ranges.is_empty() {
            return Err(invalid(
                "Markdown runs and gaps require an anchor Markdown range",
            ));
        }
        Ok(())
    }

    fn visible_slice(&self, span: VisibleByteSpan) -> Option<&str> {
        span.slice(self.visible_text.as_deref()?)
    }
}

fn validate_container(
    containers: &HashSet<NativeContainerId>,
    container: NativeContainerId,
) -> Result<(), IntakeError> {
    if containers.contains(&container) {
        Ok(())
    } else {
        Err(invalid("evidence run names an unknown native container"))
    }
}

fn invalid(message: &str) -> IntakeError {
    IntakeError::InvalidInput(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        EvidenceGap, EvidenceGapKind, EvidencePrecision, LibraryId, RevisionId, SourceId,
        TextByteSpan,
    };

    fn manifest(markdown: &str) -> PackageManifestV2 {
        PackageManifestV2 {
            schema_version: 2,
            workspace_id: WorkspaceId("workspace".into()),
            revision: SourceRevision {
                library_id: LibraryId("library".into()),
                source_id: SourceId("source".into()),
                revision_id: RevisionId("revision".into()),
                filename: None,
                media_type_hint: None,
                byte_len: 0,
                sha256: Sha256::digest([]).into(),
            },
            representation_id: RepresentationId("representation".into()),
            source_format: "markdown".into(),
            adapter_version: "1".into(),
            renderer_version: "1".into(),
            options_sha256: Sha256::digest([]).into(),
            markdown_sha256: Sha256::digest(markdown.as_bytes()).into(),
            parts: vec![Part {
                id: PartId(0),
                label: None,
            }],
            blocks: Vec::new(),
            anchors: Vec::new(),
            artifacts: Vec::new(),
            report: PackageReport {
                status: ParseStatus::Complete,
                coverage: Vec::new(),
                diagnostics: Vec::new(),
                omitted_diagnostics: 0,
            },
            containers: Vec::new(),
        }
    }

    #[test]
    fn html_preview_escapes_markdown_source_html_and_checks_the_digest() {
        let markdown = "Text <!----> <br> **bold**";
        let manifest = manifest(markdown);
        assert_eq!(
            manifest.render_html(markdown).unwrap(),
            "<p>Text &lt;!----&gt; &lt;br&gt; <strong>bold</strong></p>"
        );
        assert!(manifest.render_html("Different Markdown").is_err());
    }

    #[test]
    fn v2_checks_identical_bytes_and_accounts_for_generated_syntax() {
        let markdown = "A**B**C";
        let visible = "ABC";
        let mut manifest = manifest(markdown);
        let container = NativeContainerId(1);
        manifest.containers.push(NativeContainer {
            id: container,
            artifact: ArtifactId::Original,
            locator: NativeLocator {
                scheme: "rustybrain/ooxml-paragraph".into(),
                version: 1,
                address: serde_json::json!({"part":"/word/document.xml","paragraph":2}),
            },
        });
        manifest.anchors.push(PackageAnchorV2 {
            id: AnchorId(1),
            markdown: MarkdownByteSpan::new(0, 7, markdown),
            visible_text: Some(visible.into()),
            runs: [(0, 0), (3, 1), (6, 2)]
                .map(|(rendered, native)| EvidenceRun::Text {
                    markdown: MarkdownByteSpan::new(rendered, rendered + 1, markdown).unwrap(),
                    visible: VisibleByteSpan::new(native, native + 1, visible).unwrap(),
                    container,
                    bytes: TextByteSpan::new(native, native + 1, visible).unwrap(),
                    continuity: 0,
                })
                .to_vec(),
            gaps: [(1, 3), (4, 6)]
                .map(|(start, end)| EvidenceGap {
                    markdown: MarkdownByteSpan::new(start, end, markdown).unwrap(),
                    kind: EvidenceGapKind::GeneratedSyntax,
                })
                .to_vec(),
        });

        let encoded = serde_json::to_vec(&manifest).unwrap();
        let mut decoded: PackageManifestV2 = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded, manifest);
        decoded
            .validate_mappings(markdown, |id| (id == container).then_some(visible))
            .unwrap();
        let styled = selection::plan(&decoded, markdown, AnchorId(1), None).unwrap();
        assert_eq!(styled.fragments.len(), 1);
        assert_eq!(styled.fragments[0].bytes, TextByteSpan::new(0, 3, visible));
        assert_eq!(styled.gaps.len(), 2);
        let clip = MarkdownByteSpan::new(2, 5, markdown).unwrap();
        let clipped = selection::plan(&decoded, markdown, AnchorId(1), Some(clip)).unwrap();
        assert_eq!(clipped.fragments[0].bytes, TextByteSpan::new(1, 2, visible));
        assert_eq!(
            clipped
                .gaps
                .iter()
                .map(|gap| (gap.markdown.start(), gap.markdown.end()))
                .collect::<Vec<_>>(),
            [(2, 3), (4, 5)],
        );
        let mut omitted = decoded.clone();
        omitted.anchors[0].gaps[0].kind = EvidenceGapKind::Unmapped;
        let split = selection::plan(&omitted, markdown, AnchorId(1), None).unwrap();
        assert_eq!(split.fragments.len(), 2);
        assert_eq!(split.fragments[0].bytes, TextByteSpan::new(0, 1, visible));
        assert_eq!(split.fragments[1].bytes, TextByteSpan::new(1, 3, visible));
        // A zero-width omission is recorded by a new continuity group.
        omitted.anchors[0].gaps[0].kind = EvidenceGapKind::GeneratedSyntax;
        for run in &mut omitted.anchors[0].runs[1..] {
            if let EvidenceRun::Text { continuity, .. } = run {
                *continuity = 1;
            }
        }
        let split = selection::plan(&omitted, markdown, AnchorId(1), None).unwrap();
        assert_eq!(split.fragments.len(), 2);
        assert_eq!(split.fragments[0].bytes, TextByteSpan::new(0, 1, visible));
        assert_eq!(split.fragments[1].bytes, TextByteSpan::new(1, 3, visible));
        assert!(
            decoded
                .validate_mappings(markdown, |_| Some("AXC"))
                .is_err()
        );
        decoded.anchors[0].gaps[0].markdown = MarkdownByteSpan::new(1, 4, markdown).unwrap();
        assert!(
            decoded
                .validate_mappings(markdown, |_| Some(visible))
                .is_err()
        );
        decoded.anchors[0].gaps.remove(0);
        assert!(
            decoded
                .validate_mappings(markdown, |_| Some(visible))
                .is_err()
        );
    }

    #[test]
    fn v2_keeps_forward_reference_ids_and_distinct_asset_occurrences() {
        let markdown = "[label][id]\n\n[id]: https://example.test";
        let mut manifest = manifest(markdown);
        let use_span = MarkdownByteSpan::new(0, 11, markdown).unwrap();
        manifest.blocks = vec![
            PackageBlockV2 {
                id: BlockId(1),
                part_id: PartId(0),
                parent_id: None,
                kind: BlockKind::Paragraph,
                markdown: Some(use_span),
                anchors: Vec::new(),
                inline: vec![InlineAnnotation::Markup {
                    markdown: use_span,
                    markup: InlineMarkup::Link(LinkTarget::Reference {
                        identifier: "id".into(),
                        definition: BlockId(2),
                    }),
                }],
            },
            PackageBlockV2 {
                id: BlockId(2),
                part_id: PartId(0),
                parent_id: None,
                kind: BlockKind::LinkDefinition {
                    identifier: "id".into(),
                    destination: "https://example.test".into(),
                    title: None,
                },
                markdown: MarkdownByteSpan::new(13, markdown.len() as u64, markdown),
                anchors: Vec::new(),
                inline: Vec::new(),
            },
        ];
        let artifact = ArtifactId::Member(1);
        manifest.artifacts.push(PackageArtifact {
            id: artifact,
            byte_len: 5,
            sha256: Sha256::digest(b"image").into(),
            media_type: "image/png".into(),
        });
        for occurrence in [1, 2] {
            let container = NativeContainerId(occurrence);
            manifest.containers.push(NativeContainer {
                id: container,
                artifact,
                locator: NativeLocator {
                    scheme: "test/image-crop".into(),
                    version: 1,
                    address: serde_json::json!({"occurrence":occurrence,"crop":[0,0,2,2]}),
                },
            });
            manifest.anchors.push(PackageAnchorV2 {
                id: AnchorId(occurrence),
                markdown: None,
                visible_text: None,
                runs: vec![EvidenceRun::Whole {
                    markdown: None,
                    visible: None,
                    target: EvidenceTarget::Native(container),
                    precision: EvidencePrecision::Region,
                }],
                gaps: Vec::new(),
            });
        }
        let mut decoded: PackageManifestV2 =
            serde_json::from_slice(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        decoded.validate_mappings(markdown, |_| None).unwrap();
        assert!(matches!(
            &decoded.blocks[0].inline[0],
            InlineAnnotation::Markup {
                markup: InlineMarkup::Link(LinkTarget::Reference {
                    definition: BlockId(2),
                    ..
                }),
                ..
            }
        ));
        assert_eq!(decoded.containers[1].locator.address["occurrence"], 2);
        decoded.containers[1].locator = decoded.containers[0].locator.clone();
        assert!(decoded.validate_mappings(markdown, |_| None).is_err());
    }

    #[test]
    fn v2_rejects_later_duplicate_definitions_and_children_outside_their_parent() {
        let markdown = "[one][id]\n\n[id]: /first\n[id]: /second\n";
        let mut manifest = manifest(markdown);
        let use_span = MarkdownByteSpan::new(0, 9, markdown).unwrap();
        let first = markdown.find("[id]: /first").unwrap() as u64;
        let second = markdown.find("[id]: /second").unwrap() as u64;
        let definition = |id, start, end, destination: &str| PackageBlockV2 {
            id: BlockId(id),
            part_id: PartId(0),
            parent_id: None,
            kind: BlockKind::LinkDefinition {
                identifier: "id".into(),
                destination: destination.into(),
                title: None,
            },
            markdown: MarkdownByteSpan::new(start, end, markdown),
            anchors: Vec::new(),
            inline: Vec::new(),
        };
        let link = |definition| {
            InlineMarkup::Link(LinkTarget::Reference {
                identifier: "id".into(),
                definition,
            })
        };
        let image = |definition| {
            InlineMarkup::Image(LinkTarget::Reference {
                identifier: "id".into(),
                definition,
            })
        };
        manifest.blocks = vec![
            PackageBlockV2 {
                id: BlockId(1),
                part_id: PartId(0),
                parent_id: None,
                kind: BlockKind::Paragraph,
                markdown: Some(use_span),
                anchors: Vec::new(),
                inline: vec![InlineAnnotation::Markup {
                    markdown: use_span,
                    markup: link(BlockId(2)),
                }],
            },
            definition(3, second, markdown.len() as u64, "/second"),
            definition(2, first, second, "/first"),
        ];
        manifest.validate_layout(markdown).unwrap();
        for markup in [link(BlockId(3)), image(BlockId(3))] {
            manifest.blocks[0].inline[0] = InlineAnnotation::Markup {
                markdown: use_span,
                markup,
            };
            assert!(manifest.validate_layout(markdown).is_err());
        }
        manifest.blocks[1].kind = BlockKind::FootnoteDefinition {
            identifier: "id".into(),
        };
        manifest.blocks[2].kind = BlockKind::FootnoteDefinition {
            identifier: "id".into(),
        };
        manifest.blocks[0].inline[0] = InlineAnnotation::FootnoteReference {
            markdown: use_span,
            identifier: "id".into(),
            definition: BlockId(3),
        };
        assert!(manifest.validate_layout(markdown).is_err());
        manifest.blocks[0].inline[0] = InlineAnnotation::FootnoteReference {
            markdown: use_span,
            identifier: "id".into(),
            definition: BlockId(2),
        };
        manifest.validate_layout(markdown).unwrap();
        manifest.blocks[1].parent_id = Some(BlockId(1));
        assert!(manifest.validate_layout(markdown).is_err());
    }
}
