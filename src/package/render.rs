use super::*;
use crate::{InlineContent, InlineFragment, IntakeEvent};

pub(super) struct RenderedText {
    pub(super) markdown: String,
    pub(super) visible: Vec<String>,
    pub(super) annotations: Vec<Vec<InlineAnnotation>>,
}

pub(super) fn render(
    manifest: &mut PackageManifest,
    original: &str,
    events: Vec<IntakeEvent>,
) -> Result<RenderedText, CatalogError> {
    // Markdown already has a parsed surface syntax. Preserve that syntax,
    // including entity tokens, while normalizing its physical line endings.
    let (mut markdown, offsets) = if manifest.source_format == SourceFormat::Markdown {
        normalized_markdown(original)
    } else {
        (String::new(), Vec::new())
    };

    let mut open_blocks = Vec::new();
    let mut visible = Vec::new();
    let mut annotations = Vec::new();
    for event in events {
        match event {
            IntakeEvent::StartPart(part) => manifest.parts.push(part),
            IntakeEvent::StartBlock(start) => {
                if offsets.is_empty() && !manifest.blocks.is_empty() {
                    markdown.push_str("\n\n");
                }
                let index = manifest.blocks.len();
                let at = markdown_offset(&offsets, start.source_start, &markdown)?;
                manifest.blocks.push(PackageBlock {
                    id: start.id,
                    part_id: start.part_id,
                    parent_id: start.parent_id,
                    kind: start.kind,
                    source: source_span(
                        start.source_start,
                        start.source_start,
                        manifest.revision.byte_len,
                    )?,
                    markdown: markdown_span(at, at, &markdown)?,
                });
                open_blocks.push(index);
                visible.push(String::new());
                annotations.push(Vec::new());
            }
            IntakeEvent::Inline(fragment) => {
                let index = *open_blocks.last().ok_or_else(invalid_package)?;
                let block = &manifest.blocks[index];
                if !offsets.is_empty() {
                    let annotation = match &fragment.content {
                        InlineContent::Open(markup) => {
                            let span = fragment.source.span();
                            Some(InlineAnnotation::Markup {
                                markdown: markdown_span(
                                    markdown_offset(&offsets, span.start(), &markdown)?,
                                    markdown_offset(&offsets, span.end(), &markdown)?,
                                    &markdown,
                                )?,
                                markup: markup.clone(),
                            })
                        }
                        InlineContent::FootnoteReference {
                            identifier,
                            definition,
                        } => {
                            let span = fragment.source.span();
                            Some(InlineAnnotation::FootnoteReference {
                                markdown: markdown_span(
                                    markdown_offset(&offsets, span.start(), &markdown)?,
                                    markdown_offset(&offsets, span.end(), &markdown)?,
                                    &markdown,
                                )?,
                                identifier: identifier.clone(),
                                definition: *definition,
                            })
                        }
                        _ => None,
                    };
                    if let Some(annotation) = annotation {
                        annotations[index].push(annotation);
                    }
                }
                if let Some((range, runs)) =
                    render_fragment(&fragment, &mut markdown, &offsets, &mut visible[index])?
                {
                    let anchor = PackageAnchor {
                        id: AnchorId(manifest.anchors.len() as u64 + 1),
                        block_id: block.id,
                        markdown: range,
                        source: fragment.source,
                        runs,
                    };
                    manifest.anchors.push(anchor);
                }
            }
            IntakeEvent::EndBlock { source_end, .. } => {
                let index = open_blocks.pop().ok_or_else(invalid_package)?;
                let block = &mut manifest.blocks[index];
                block.source =
                    source_span(block.source.start(), source_end, manifest.revision.byte_len)?;
                block.markdown = markdown_span(
                    block.markdown.start(),
                    markdown_offset(&offsets, source_end, &markdown)?,
                    &markdown,
                )?;
            }
            IntakeEvent::EndPart(_) => {}
        }
    }

    validate_runs(manifest, original, &markdown, &visible)?;

    Ok(RenderedText {
        markdown,
        visible,
        annotations,
    })
}

fn render_fragment(
    fragment: &InlineFragment,
    markdown: &mut String,
    offsets: &[u64],
    visible: &mut String,
) -> Result<Option<(MarkdownByteSpan, Vec<SelectionRun>)>, CatalogError> {
    let visible_value = match &fragment.content {
        InlineContent::Text(text) | InlineContent::Code(text) => Some(text.as_str()),
        InlineContent::SoftBreak | InlineContent::HardBreak => Some("\n"),
        InlineContent::OpaqueMarkdown(_) | InlineContent::FootnoteReference { .. } => None,
        InlineContent::Open(_) | InlineContent::Close => return Ok(None),
    };
    if offsets.is_empty() {
        if let InlineContent::Text(text) = &fragment.content {
            let begin = markdown.len() as u64;
            let runs = render_plain_text(text, fragment.source, markdown, visible)?;
            return Ok(Some((
                markdown_span(begin, markdown.len() as u64, markdown)?,
                runs,
            )));
        }
        if !matches!(fragment.content, InlineContent::SoftBreak) {
            return Err(invalid_package());
        }
    }
    let source = fragment.source.span();
    let start = markdown_offset(offsets, source.start(), markdown)?;
    if offsets.is_empty() {
        markdown.push('\n');
    }
    let end = markdown_offset(offsets, source.end(), markdown)?;
    let range = markdown_span(start, end, markdown)?;
    let mut runs = Vec::new();
    if let Some(value) = visible_value.filter(|text| !text.is_empty() && start != end) {
        let visible_start = visible.len();
        visible.push_str(value);
        runs.push(SelectionRun {
            visible: visible_span(visible_start, visible.len(), visible)?,
            markdown: range,
            source: fragment.source,
        });
    }
    Ok(Some((range, runs)))
}

fn render_plain_text(
    text: &str,
    source: FragmentSource,
    markdown: &mut String,
    visible: &mut String,
) -> Result<Vec<SelectionRun>, CatalogError> {
    let visible_start = visible.len();
    visible.push_str(text);
    let leading = text.len() - text.trim_start_matches([' ', '\t']).len();
    let trailing = text.trim_end_matches([' ', '\t']).len();
    let mut runs: Vec<SelectionRun> = Vec::new();

    for (offset, ch) in text.char_indices() {
        let start = if matches!(ch, ' ' | '\t') && (offset < leading || offset >= trailing) {
            // Keep edges visible without introducing indented code or hard breaks.
            let start = markdown.len();
            markdown.push_str(if ch == ' ' { "&#32;" } else { "&#9;" });
            start
        } else {
            crate::intake::append_literal_markdown_char(markdown, ch)
        };
        let end = offset + ch.len_utf8();
        let unit_source = source
            .source_for_selection(text, offset..end)
            .ok_or_else(invalid_package)?;
        let run = SelectionRun {
            visible: visible_span(visible_start + offset, visible_start + end, visible)?,
            markdown: markdown_span(start as u64, markdown.len() as u64, markdown)?,
            source: unit_source,
        };

        if let Some(previous) = runs.last_mut()
            && previous.markdown.end() == run.markdown.start()
            && previous.markdown.end() - previous.markdown.start()
                == previous.visible.end() - previous.visible.start()
            && markdown.len() - start == ch.len_utf8()
            && let (FragmentSource::Verbatim(before), FragmentSource::Verbatim(after)) =
                (previous.source, run.source)
            && before.end() == after.start()
        {
            previous.visible = visible_span(
                previous.visible.start() as usize,
                visible_start + end,
                visible,
            )?;
            previous.markdown =
                markdown_span(previous.markdown.start(), run.markdown.end(), markdown)?;
            previous.source =
                FragmentSource::Verbatim(source_span(before.start(), after.end(), after.end())?);
        } else {
            runs.push(run);
        }
    }
    Ok(runs)
}

fn normalized_markdown(original: &str) -> (String, Vec<u64>) {
    let mut offsets = Vec::with_capacity(original.len() + 1);
    let mut markdown = Vec::with_capacity(original.len());
    let bytes = original.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        offsets.push(markdown.len() as u64);
        if bytes[index] == b'\r' {
            if bytes.get(index + 1) == Some(&b'\n') {
                offsets.push(markdown.len() as u64);
                index += 1;
            }
            markdown.push(b'\n');
        } else {
            markdown.push(bytes[index]);
        }
        index += 1;
    }
    offsets.push(markdown.len() as u64);
    (
        String::from_utf8(markdown).expect("normalizing ASCII line endings preserves UTF-8"),
        offsets,
    )
}

fn markdown_offset(offsets: &[u64], offset: u64, markdown: &str) -> Result<u64, CatalogError> {
    if offsets.is_empty() {
        return Ok(markdown.len() as u64);
    }
    offsets
        .get(offset as usize)
        .copied()
        .ok_or_else(invalid_package)
}

fn validate_runs(
    manifest: &PackageManifest,
    original: &str,
    markdown: &str,
    visible: &[String],
) -> Result<(), CatalogError> {
    let blocks: std::collections::HashMap<_, _> = manifest
        .blocks
        .iter()
        .zip(visible)
        .map(|(block, text)| (block.id, (block, text.as_str())))
        .collect();
    for anchor in &manifest.anchors {
        let (block, text) = blocks.get(&anchor.block_id).ok_or_else(invalid_package)?;
        let mut previous_markdown = anchor.markdown.start();
        let mut previous_visible = 0;
        if anchor.markdown.start() < block.markdown.start()
            || anchor.markdown.end() > block.markdown.end()
            || anchor.source.span().start() < block.source.start()
            || anchor.source.span().end() > block.source.end()
        {
            return Err(invalid_package());
        }
        for run in &anchor.runs {
            let visible_slice = run.visible.slice(text).ok_or_else(invalid_package)?;
            let rendered_slice = run.markdown.slice(markdown).ok_or_else(invalid_package)?;
            let source = run.source.span();
            if visible_slice.is_empty()
                || rendered_slice.is_empty()
                || run.visible.start() < previous_visible
                || run.markdown.start() < previous_markdown
                || run.markdown.end() > anchor.markdown.end()
                || source.start() < anchor.source.span().start()
                || source.end() > anchor.source.span().end()
                || (matches!(run.source, FragmentSource::Verbatim(_))
                    && original.get(source.start() as usize..source.end() as usize)
                        != Some(visible_slice))
            {
                return Err(invalid_package());
            }
            previous_visible = run.visible.end();
            previous_markdown = run.markdown.end();
        }
    }
    Ok(())
}
