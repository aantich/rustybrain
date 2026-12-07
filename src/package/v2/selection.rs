use crate::{
    AnchorId, CatalogError, EvidenceGap, EvidenceGapKind, EvidencePrecision, EvidenceRun,
    EvidenceTarget, MarkdownByteSpan, NativeContainerId, PackageAnchorV2, PackageManifestV2,
    TextByteSpan,
};

pub(super) struct SelectionPlan {
    pub(super) markdown: Option<MarkdownByteSpan>,
    pub(super) fragments: Vec<PlannedFragment>,
    pub(super) gaps: Vec<EvidenceGap>,
}

pub(super) struct PlannedFragment {
    pub(super) markdown: Vec<MarkdownByteSpan>,
    pub(super) container: NativeContainerId,
    pub(super) bytes: Option<TextByteSpan>,
    pub(super) precision: EvidencePrecision,
    continuity: Option<u32>,
}

impl PlannedFragment {
    pub(super) fn is_text_mapping(&self) -> bool {
        self.continuity.is_some()
    }
}

pub(crate) fn validate_selection(
    manifest: &PackageManifestV2,
    markdown: &str,
    id: AnchorId,
    selection: MarkdownByteSpan,
) -> Result<(), CatalogError> {
    if selection.is_empty()
        || plan(manifest, markdown, id, Some(selection))?
            .fragments
            .is_empty()
    {
        return Err(CatalogError::InvalidBinding);
    }
    Ok(())
}

pub(super) fn plan(
    manifest: &PackageManifestV2,
    markdown: &str,
    id: AnchorId,
    requested: Option<MarkdownByteSpan>,
) -> Result<SelectionPlan, CatalogError> {
    let anchor = manifest
        .anchors
        .iter()
        .find(|anchor| anchor.id == id)
        .ok_or(CatalogError::InvalidBinding)?;
    if let Some(requested) = requested
        && (requested.slice(markdown).is_none()
            || !anchor
                .markdown
                .is_some_and(|extent| extent.contains(requested)))
    {
        return Err(CatalogError::InvalidBinding);
    }
    let effective = requested.or(anchor.markdown);
    let gaps = selected_gaps(anchor, effective);
    let unmapped: Vec<_> = gaps
        .iter()
        .filter(|gap| gap.kind == EvidenceGapKind::Unmapped)
        .map(|gap| gap.markdown)
        .collect();
    let mut fragments: Vec<PlannedFragment> = Vec::new();
    let mut can_merge = false;
    for run in &anchor.runs {
        match run {
            EvidenceRun::Text {
                markdown,
                container,
                bytes,
                continuity,
                ..
            } => {
                let Some(clipped) =
                    effective.and_then(|selection| intersection(selection, *markdown))
                else {
                    continue;
                };
                let native = TextByteSpan::from_ordered(
                    bytes.start() + (clipped.start() - markdown.start()),
                    bytes.start() + (clipped.end() - markdown.start()),
                );
                if can_merge
                    && let Some(last) = fragments.last_mut()
                    && last.container == *container
                    && last.continuity == Some(*continuity)
                    && let Some(previous) = last.bytes
                    && previous.end() == native.start()
                    && let Some(previous_markdown) = last.markdown.last()
                    && !unmapped_between(&unmapped, previous_markdown.end(), clipped.start())
                {
                    last.bytes = Some(TextByteSpan::from_ordered(previous.start(), native.end()));
                    last.markdown.push(clipped);
                } else {
                    fragments.push(PlannedFragment {
                        markdown: vec![clipped],
                        container: *container,
                        bytes: Some(native),
                        precision: EvidencePrecision::Exact,
                        continuity: Some(*continuity),
                    });
                }
                can_merge = true;
            }
            EvidenceRun::Whole {
                markdown,
                target,
                precision,
                ..
            } => {
                can_merge = false;
                let covered = if let Some(range) = markdown {
                    let Some(clipped) =
                        effective.and_then(|selection| intersection(selection, *range))
                    else {
                        continue;
                    };
                    vec![clipped]
                } else if requested.is_none() {
                    Vec::new()
                } else {
                    continue;
                };
                let (container, bytes) = match *target {
                    EvidenceTarget::Text { container, bytes } => (container, Some(bytes)),
                    EvidenceTarget::Native(container) => (container, None),
                };
                fragments.push(PlannedFragment {
                    markdown: covered,
                    container,
                    bytes,
                    precision: *precision,
                    continuity: None,
                });
            }
        }
    }
    Ok(SelectionPlan {
        markdown: effective,
        fragments,
        gaps,
    })
}

fn selected_gaps(
    anchor: &PackageAnchorV2,
    effective: Option<MarkdownByteSpan>,
) -> Vec<EvidenceGap> {
    let Some(effective) = effective else {
        return Vec::new();
    };
    let mut gaps: Vec<_> = anchor
        .gaps
        .iter()
        .filter_map(|gap| {
            let markdown = intersection(effective, gap.markdown)?;
            Some(EvidenceGap {
                markdown,
                kind: gap.kind,
            })
        })
        .collect();
    gaps.sort_unstable_by_key(|gap| gap.markdown.start());
    gaps
}

fn unmapped_between(gaps: &[MarkdownByteSpan], start: u64, end: u64) -> bool {
    let first = gaps.partition_point(|gap| gap.end() <= start);
    gaps.get(first).is_some_and(|gap| gap.start() < end)
}

fn intersection(a: MarkdownByteSpan, b: MarkdownByteSpan) -> Option<MarkdownByteSpan> {
    let start = a.start().max(b.start());
    let end = a.end().min(b.end());
    (start < end).then(|| MarkdownByteSpan::from_ordered(start, end))
}
