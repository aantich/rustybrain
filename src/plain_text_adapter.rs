use std::{io::Read, str};

use crate::{
    BlockId, BlockKind, BlockStart, Coverage, DocumentAdapter, DocumentSink, FragmentSource,
    InlineContent, InlineFragment, IntakeError, IntakeEvent, ParseContext, ParseReport,
    ParseStatus, Part, PartId, SourceByteSpan, SourceFormat, SourceProbe, SourceRevision,
    intake::{hinted_format, line_ending_end, read_utf8_source},
};

const PART: PartId = PartId(0);

/// Stateless adapter for UTF-8 plain text with source-backed paragraph and
/// line-break ranges.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlainTextAdapter;

impl DocumentAdapter for PlainTextAdapter {
    fn probe(&self, source: &SourceProbe<'_>) -> Option<SourceFormat> {
        if let Some(format) = hinted_format(source) {
            return (format == SourceFormat::PlainText).then_some(format);
        }
        // The prefix may end partway through a UTF-8 character.
        let valid_prefix = match str::from_utf8(source.prefix) {
            Ok(_) => true,
            Err(error) => error.error_len().is_none(),
        };
        let has_binary_controls = source
            .prefix
            .iter()
            .any(|byte| byte.is_ascii_control() && !matches!(byte, b'\r' | b'\n' | b'\t'));
        (valid_prefix && !has_binary_controls).then_some(SourceFormat::PlainText)
    }

    fn parse(
        &self,
        revision: &SourceRevision,
        input: &mut dyn Read,
        context: &ParseContext<'_>,
        output: &mut dyn DocumentSink,
    ) -> Result<ParseReport, IntakeError> {
        let text = read_utf8_source(revision, input, context, None)?;
        let mut emit = |event| {
            context.check_cancelled()?;
            output.emit(event)
        };
        emit(IntakeEvent::StartPart(Part {
            id: PART,
            label: None,
        }))?;

        let mut line_start = if text.starts_with('\u{feff}') { 3 } else { 0 };
        let mut paragraph = None;
        let mut paragraph_end = line_start;
        let mut block_count = 0;
        while line_start < text.len() {
            context.check_cancelled()?;
            let tail = &text[line_start..];
            let line_end = tail
                .find(['\r', '\n'])
                .map_or(text.len(), |end| line_start + end);
            let line = &text[line_start..line_end];

            if line.bytes().all(|byte| matches!(byte, b' ' | b'\t')) {
                if let Some(id) = paragraph.take() {
                    emit(IntakeEvent::EndBlock {
                        id,
                        source_end: paragraph_end as u64,
                    })?;
                }
            } else {
                if paragraph.is_some() {
                    let span = source_span(paragraph_end, line_start, revision.byte_len);
                    let source = if &text[paragraph_end..line_start] == "\n" {
                        FragmentSource::Verbatim(span)
                    } else {
                        FragmentSource::Decoded(span)
                    };
                    emit(IntakeEvent::Inline(InlineFragment {
                        content: InlineContent::SoftBreak,
                        source,
                    }))?;
                } else {
                    if block_count >= context.max_blocks {
                        return Err(IntakeError::LimitExceeded { resource: "blocks" });
                    }
                    block_count += 1;
                    let id = BlockId(block_count);
                    emit(IntakeEvent::StartBlock(BlockStart {
                        id,
                        part_id: PART,
                        parent_id: None,
                        kind: BlockKind::Paragraph,
                        source_start: line_start as u64,
                    }))?;
                    paragraph = Some(id);
                }
                emit(IntakeEvent::Inline(InlineFragment {
                    content: InlineContent::Text(line.to_owned()),
                    source: FragmentSource::Verbatim(source_span(
                        line_start,
                        line_end,
                        revision.byte_len,
                    )),
                }))?;
                paragraph_end = line_end;
            }

            line_start = if line_end == text.len() {
                line_end
            } else {
                line_ending_end(&text, line_end)
            };
        }

        if let Some(id) = paragraph {
            emit(IntakeEvent::EndBlock {
                id,
                source_end: paragraph_end as u64,
            })?;
        }
        emit(IntakeEvent::EndPart(PART))?;
        Ok(ParseReport {
            status: ParseStatus::Complete,
            coverage: Coverage::FullyInspected,
            diagnostics: Vec::new(),
            omitted_diagnostics: 0,
        })
    }
}

fn source_span(start: usize, end: usize, byte_len: u64) -> SourceByteSpan {
    SourceByteSpan::new(start as u64, end as u64, byte_len)
        .expect("validated input positions belong to the captured revision")
}
