use super::*;
use crate::{
    BlockKind, EvidenceGapKind, EvidenceRun, PackageAnchorV2, PackageManifestV2, ParseStatus,
};
use icu_casemap::CaseMapper;
use icu_properties::{
    CodePointMapData, CodePointSetData,
    props::{Alphabetic, GeneralCategory, GeneralCategoryGroup},
};
use std::{collections::HashMap, ops::Range};

pub(super) const MAX_PASSAGE_BYTES: usize = 4096;
const MAX_SEGMENTS: usize = 128;
const MAX_DIAGNOSTICS: usize = 128;

pub(super) struct IndexedPassage {
    pub passage: Passage,
    pub occurrences: Vec<Occurrence>,
}

pub(super) struct Occurrence {
    pub term: String,
    pub anchor: AnchorId,
    pub passage: PassageByteSpan,
    pub selection: MarkdownByteSpan,
}

#[derive(Serialize)]
pub(super) struct Coverage {
    source_partial: bool,
    skipped_tokens: u64,
    diagnostics: Vec<SkippedToken>,
}

#[derive(Serialize)]
struct SkippedToken {
    anchor: AnchorId,
    start: usize,
    byte_len: usize,
}

// This identifies the pinned ICU data and the tokenization and folding rules.
pub(super) const UNICODE_PROFILE: &[u8] = b"icu4x-2.4.0-fold-v1";

pub(super) fn tokens(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut chars = text.char_indices().peekable();
    let categories = CodePointMapData::<GeneralCategory>::new();
    let alphabetic = CodePointSetData::new::<Alphabetic>();
    let alphanumeric = move |ch| {
        alphabetic.contains(ch) || GeneralCategoryGroup::Number.contains(categories.get(ch))
    };
    std::iter::from_fn(move || {
        let (start, first) = chars.find(|(_, ch)| alphanumeric(*ch))?;
        let mut end = start + first.len_utf8();
        while let Some(&(offset, ch)) = chars.peek() {
            if alphanumeric(ch) || GeneralCategoryGroup::Mark.contains(categories.get(ch)) {
                chars.next();
                end = offset + ch.len_utf8();
            } else if ch == '-' {
                let mut after = chars.clone();
                after.next();
                if !after.peek().is_some_and(|(_, next)| alphanumeric(*next)) {
                    break;
                }
                chars.next();
            } else {
                break;
            }
        }
        Some(start..end)
    })
}

pub(super) fn normalize(term: &str) -> String {
    CaseMapper::new().fold_string(term).into_owned()
}

pub(super) fn build(
    manifest: &PackageManifestV2,
    markdown: &str,
    mut write: impl FnMut(IndexedPassage) -> Result<(), CatalogError>,
) -> Result<Coverage, CatalogError> {
    let mut coverage = Coverage {
        source_partial: manifest.report.status == ParseStatus::Partial,
        skipped_tokens: 0,
        diagnostics: Vec::new(),
    };
    let anchors: HashMap<_, _> = manifest.anchors.iter().map(|a| (a.id, a)).collect();
    let mut passage_id = 0;
    for block in &manifest.blocks {
        let role = match block.kind {
            BlockKind::Paragraph => PassageTextRole::Body,
            BlockKind::Heading { .. } => PassageTextRole::Heading,
            _ => continue,
        };
        for id in &block.anchors {
            let anchor = anchors.get(id).ok_or(CatalogError::InvalidBinding)?;
            let visible = anchor
                .visible_text
                .as_deref()
                .ok_or(CatalogError::InvalidBinding)?;
            let ranges = ranges(anchor, visible, &mut coverage)?;
            let mut passage = empty_passage();
            let mut end = None;
            for (range, boundary) in ranges {
                let split = !passage.text.is_empty()
                    && (passage.text.len() + range.len() + usize::from(boundary)
                        > MAX_PASSAGE_BYTES
                        || passage.segments.len() + 1 + usize::from(boundary) > MAX_SEGMENTS);
                if split {
                    passage_id += 1;
                    passage.id = PassageId(passage_id);
                    write(indexed(passage, anchor, markdown)?)?;
                    passage = empty_passage();
                    end = None;
                }
                if boundary && end.is_some() {
                    let start = passage.text.len() as u64;
                    passage.text.push(' ');
                    passage.segments.push(PassageSegment::Separator {
                        passage: PassageByteSpan {
                            start,
                            end: start + 1,
                        },
                        crosses_omission: true,
                    });
                }
                let start = passage.text.len() as u64;
                let text = visible
                    .get(range.clone())
                    .ok_or(CatalogError::InvalidBinding)?;
                passage.text.push_str(text);
                passage.segments.push(PassageSegment::Source {
                    passage: PassageByteSpan {
                        start,
                        end: passage.text.len() as u64,
                    },
                    anchor_id: *id,
                    visible: VisibleByteSpan::new(range.start as u64, range.end as u64, visible)
                        .ok_or(CatalogError::InvalidBinding)?,
                    role,
                });
                end = Some(range.end);
            }
            if !passage.text.is_empty() {
                passage_id += 1;
                passage.id = PassageId(passage_id);
                write(indexed(passage, anchor, markdown)?)?;
            }
        }
    }
    Ok(coverage)
}

fn empty_passage() -> Passage {
    Passage {
        id: PassageId(0),
        text: String::new(),
        segments: Vec::new(),
    }
}

fn ranges(
    anchor: &PackageAnchorV2,
    visible: &str,
    coverage: &mut Coverage,
) -> Result<Vec<(Range<usize>, bool)>, CatalogError> {
    let mut boundaries = Vec::new();
    let mut previous_group = None;
    let mut previous_markdown = None;
    let mut visible_end = 0;
    let mut gaps = anchor
        .gaps
        .iter()
        .filter(|g| g.kind == EvidenceGapKind::Unmapped)
        .peekable();
    for run in &anchor.runs {
        let (rendered, span, group) = match run {
            EvidenceRun::Text {
                markdown,
                visible,
                continuity,
                ..
            } => (*markdown, *visible, Some(*continuity)),
            EvidenceRun::Whole {
                markdown: Some(markdown),
                visible: Some(visible),
                ..
            } => (*markdown, *visible, None),
            _ => return Err(CatalogError::InvalidBinding),
        };
        if span.start() != visible_end {
            return Err(CatalogError::InvalidBinding);
        }
        let mut omitted = false;
        while let Some(gap) = gaps.next_if(|g| g.markdown.end() <= rendered.start()) {
            omitted |= previous_markdown.is_some_and(|end| end <= gap.markdown.start());
        }
        if (omitted || group.zip(previous_group).is_some_and(|(a, b)| a != b))
            && span.start() > 0
            && boundaries.last().copied() != Some(span.start() as usize)
        {
            boundaries.push(span.start() as usize);
        }
        previous_group = group.or(previous_group);
        previous_markdown = Some(rendered.end());
        visible_end = span.end();
    }
    if visible_end != visible.len() as u64 {
        return Err(CatalogError::InvalidBinding);
    }

    let mut ranges = Vec::new();
    let mut group_start = 0;
    for group_end in boundaries.into_iter().chain(std::iter::once(visible.len())) {
        let group = visible
            .get(group_start..group_end)
            .ok_or(CatalogError::InvalidBinding)?;
        let mut start = group_start;
        let mut hard_boundary = group_start != 0;
        for token in tokens(group) {
            let token = token.start + group_start..token.end + group_start;
            if token.len() > MAX_PASSAGE_BYTES {
                append_ranges(visible, start..token.start, &mut hard_boundary, &mut ranges);
                coverage.skipped_tokens += 1;
                if coverage.diagnostics.len() < MAX_DIAGNOSTICS {
                    coverage.diagnostics.push(SkippedToken {
                        anchor: anchor.id,
                        start: token.start,
                        byte_len: token.len(),
                    });
                }
                start = token.end;
                hard_boundary = true;
            } else if token.end - start > MAX_PASSAGE_BYTES {
                append_ranges(visible, start..token.start, &mut hard_boundary, &mut ranges);
                start = token.start;
            }
        }
        append_ranges(visible, start..group_end, &mut hard_boundary, &mut ranges);
        group_start = group_end;
    }
    Ok(ranges)
}

fn append_ranges(
    visible: &str,
    range: Range<usize>,
    hard_boundary: &mut bool,
    output: &mut Vec<(Range<usize>, bool)>,
) {
    let mut start = range.start;
    while start < range.end {
        let end = visible.floor_char_boundary((start + MAX_PASSAGE_BYTES).min(range.end));
        output.push((start..end, std::mem::take(hard_boundary)));
        start = end;
    }
}

fn indexed(
    passage: Passage,
    anchor: &PackageAnchorV2,
    markdown: &str,
) -> Result<IndexedPassage, CatalogError> {
    let mut occurrences = Vec::new();
    for segment in &passage.segments {
        let PassageSegment::Source {
            passage: part,
            visible,
            ..
        } = segment
        else {
            continue;
        };
        let source = &passage.text[part.start as usize..part.end as usize];
        for range in tokens(source) {
            let selection = selection(
                anchor,
                range.start as u64 + visible.start()..range.end as u64 + visible.start(),
                markdown,
            )?;
            occurrences.push(Occurrence {
                term: normalize(&source[range.clone()]),
                anchor: anchor.id,
                passage: PassageByteSpan {
                    start: range.start as u64 + part.start,
                    end: range.end as u64 + part.start,
                },
                selection,
            });
        }
    }
    Ok(IndexedPassage {
        passage,
        occurrences,
    })
}

fn selection(
    anchor: &PackageAnchorV2,
    visible: Range<u64>,
    markdown: &str,
) -> Result<MarkdownByteSpan, CatalogError> {
    let first = anchor.runs.partition_point(|run| match run {
        EvidenceRun::Text { visible: span, .. }
        | EvidenceRun::Whole {
            visible: Some(span),
            ..
        } => span.end() <= visible.start,
        _ => false,
    });
    let mut start = None;
    let mut cursor = visible.start;
    for run in &anchor.runs[first..] {
        let EvidenceRun::Text {
            markdown: mapped,
            visible: span,
            ..
        } = run
        else {
            return Err(CatalogError::InvalidBinding);
        };
        let from = span.start().max(visible.start);
        let to = span.end().min(visible.end);
        if from != cursor || from >= to {
            return Err(CatalogError::InvalidBinding);
        }
        start.get_or_insert(mapped.start() + from - span.start());
        cursor = to;
        if cursor == visible.end {
            return MarkdownByteSpan::new(
                start.ok_or(CatalogError::InvalidBinding)?,
                mapped.start() + to - span.start(),
                markdown,
            )
            .ok_or(CatalogError::InvalidBinding);
        }
    }
    Err(CatalogError::InvalidBinding)
}
