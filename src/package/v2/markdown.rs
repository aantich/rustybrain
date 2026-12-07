use super::{PackageManifestV2, resolver::SOURCE_TEXT_SCHEME};
use crate::package::{
    PackageManifest, invalid_package, render::RenderedText, slice_source, storage,
};
use crate::{
    AnchorId, ArtifactId, CatalogError, Coverage, CoverageScope, CoverageState, EvidenceGap,
    EvidenceGapKind, EvidencePrecision, EvidenceRun, EvidenceTarget, FragmentSource,
    MarkdownByteSpan, NativeContainer, NativeContainerId, NativeLocator, PackageAnchorV2,
    PackageBlockV2, PackageReport, TextByteSpan, VisibleByteSpan,
};
use std::collections::HashMap;

pub(in crate::package) fn build_markdown(
    previous: PackageManifest,
    rendered: RenderedText,
    original: &str,
) -> Result<(PackageManifestV2, String), CatalogError> {
    let mut manifest = PackageManifestV2 {
        schema_version: 2,
        workspace_id: previous.workspace_id,
        revision: previous.revision,
        representation_id: previous.representation_id,
        source_format: "markdown".into(),
        adapter_version: previous.adapter_version,
        renderer_version: previous.renderer_version,
        options_sha256: previous.options_sha256,
        markdown_sha256: previous.markdown_sha256,
        parts: previous.parts,
        blocks: Vec::new(),
        anchors: Vec::new(),
        artifacts: Vec::new(),
        report: PackageReport {
            status: previous.report.status,
            coverage: vec![source_coverage(
                previous.report.coverage,
                original.len() as u64,
            )],
            diagnostics: previous.report.diagnostics,
            omitted_diagnostics: previous.report.omitted_diagnostics,
        },
        containers: vec![NativeContainer {
            id: NativeContainerId(0),
            artifact: ArtifactId::Original,
            locator: NativeLocator {
                scheme: SOURCE_TEXT_SCHEME.into(),
                version: 1,
                address: serde_json::Value::Null,
            },
        }],
    };
    let mut by_block = HashMap::<_, Vec<_>>::new();
    for fragment in previous.anchors {
        by_block
            .entry(fragment.block_id)
            .or_default()
            .push(fragment);
    }
    let markdown = rendered.markdown;
    for ((block, visible), inline) in previous
        .blocks
        .into_iter()
        .zip(rendered.visible)
        .zip(rendered.annotations)
    {
        let mut anchors = Vec::new();
        if let Some(fragments) = by_block.remove(&block.id) {
            let mut runs = Vec::new();
            for fragment in fragments {
                if fragment.runs.is_empty() && !fragment.markdown.is_empty() {
                    append_whole(
                        &mut runs,
                        original,
                        &visible,
                        fragment.source,
                        fragment.markdown,
                        None,
                    )?;
                }
                for run in fragment.runs {
                    let source =
                        slice_source(original, run.source.span()).ok_or_else(invalid_package)?;
                    if matches!(run.source, FragmentSource::Verbatim(_))
                        && run.markdown.slice(&markdown) == Some(source)
                        && run.visible.slice(&visible) == Some(source)
                    {
                        runs.push(EvidenceRun::Text {
                            markdown: run.markdown,
                            visible: run.visible,
                            container: NativeContainerId(0),
                            bytes: TextByteSpan::from_ordered(
                                run.source.span().start(),
                                run.source.span().end(),
                            ),
                            continuity: 0,
                        });
                    } else {
                        append_whole(
                            &mut runs,
                            original,
                            &visible,
                            run.source,
                            run.markdown,
                            Some(run.visible),
                        )?;
                    }
                }
            }
            if !runs.is_empty() {
                let gaps = gaps_in(block.markdown, &runs);
                let id = AnchorId(block.id.0);
                anchors.push(id);
                manifest.anchors.push(PackageAnchorV2 {
                    id,
                    markdown: Some(block.markdown),
                    visible_text: Some(visible),
                    runs,
                    gaps,
                });
            }
        }
        manifest.blocks.push(PackageBlockV2 {
            id: block.id,
            part_id: block.part_id,
            parent_id: block.parent_id,
            kind: block.kind,
            markdown: Some(block.markdown),
            anchors,
            inline,
        });
    }
    manifest
        .validate_mappings(&markdown, |id| {
            (id == NativeContainerId(0)).then_some(original)
        })
        .map_err(storage)?;
    Ok((manifest, markdown))
}

fn append_whole(
    runs: &mut Vec<EvidenceRun>,
    original: &str,
    visible_text: &str,
    source: FragmentSource,
    markdown: MarkdownByteSpan,
    visible: Option<VisibleByteSpan>,
) -> Result<(), CatalogError> {
    let span = source.span();
    let bytes =
        TextByteSpan::new(span.start(), span.end(), original).ok_or_else(invalid_package)?;
    let precision = match source {
        FragmentSource::Verbatim(_) => EvidencePrecision::Exact,
        FragmentSource::Decoded(_) => EvidencePrecision::Decoded,
        FragmentSource::Region(_) => EvidencePrecision::Region,
    };
    let target = EvidenceTarget::Text {
        container: NativeContainerId(0),
        bytes,
    };
    // An adapter can emit several visible fragments (including soft breaks)
    // for a single verified region. Seal the group once at region precision.
    if precision == EvidencePrecision::Region
        && let Some(EvidenceRun::Whole {
            markdown: Some(previous_range),
            visible: previous_visible,
            target: previous_target,
            precision: EvidencePrecision::Region,
        }) = runs.last_mut()
        && *previous_range == markdown
        && *previous_target == target
    {
        match (*previous_visible, visible) {
            (Some(before), Some(after)) if before.end() == after.start() => {
                *previous_visible = Some(
                    VisibleByteSpan::new(before.start(), after.end(), visible_text)
                        .ok_or_else(invalid_package)?,
                );
                return Ok(());
            }
            (None, _) => {
                *previous_visible = visible;
                return Ok(());
            }
            (Some(_), None) => return Ok(()),
            _ => {}
        }
    }
    runs.push(EvidenceRun::Whole {
        markdown: Some(markdown),
        visible,
        target,
        precision,
    });
    Ok(())
}

fn gaps_in(extent: MarkdownByteSpan, runs: &[EvidenceRun]) -> Vec<EvidenceGap> {
    let mapped = runs.iter().filter_map(|run| match run {
        EvidenceRun::Text { markdown, .. } => Some(*markdown),
        EvidenceRun::Whole { markdown, .. } => *markdown,
    });
    let mut cursor = extent.start();
    mapped
        .chain(std::iter::once(MarkdownByteSpan::from_ordered(
            extent.end(),
            extent.end(),
        )))
        .filter_map(|range| {
            let start = cursor;
            cursor = range.end();
            (start < range.start()).then(|| EvidenceGap {
                markdown: MarkdownByteSpan::from_ordered(start, range.start()),
                kind: EvidenceGapKind::Unmapped,
            })
        })
        .collect()
}

fn source_coverage(coverage: Coverage, length: u64) -> CoverageScope {
    let locator = |start, end| NativeLocator {
        scheme: "rustybrain/source-byte-range".into(),
        version: 1,
        address: serde_json::json!({"start":start, "end":end}),
    };
    let (regions, truncated) = match coverage {
        Coverage::FullyInspected => (vec![(locator(0, length), CoverageState::Inspected)], false),
        Coverage::InspectedPrefix { end } => {
            (vec![(locator(0, end), CoverageState::Inspected)], false)
        }
        Coverage::InspectedRanges { ranges, truncated } => (
            ranges
                .into_iter()
                .map(|span| (locator(span.start(), span.end()), CoverageState::Inspected))
                .collect(),
            truncated,
        ),
    };
    CoverageScope {
        scope: locator(0, length),
        capability: "source-bytes".into(),
        total_units: Some(length),
        regions,
        truncated,
    }
}
