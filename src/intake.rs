mod validation;

use std::{
    io::{self, Read},
    ops::Range,
    path::Path,
};

use crate::{
    BlockId, DiagnosticCode, IntakeError, Part, PartId, SourceByteSpan, SourceFormat, SourceProbe,
    SourceRevision,
};
use validation::ValidatingSink;

const MAX_PROBE_BYTES: u64 = 4096;

/// Horizontal alignment recorded for a table column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum TableAlignment {
    Unspecified,
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BlockKind {
    Paragraph,
    Heading {
        level: u8,
    },
    List {
        start: Option<u64>,
        tight: bool,
    },
    ListItem {
        checked: Option<bool>,
    },
    Quote,
    Code {
        language: Option<String>,
        meta: Option<String>,
    },
    Table {
        alignments: Vec<TableAlignment>,
    },
    TableHead,
    TableRow,
    TableCell,
    ThematicBreak,
    RawMarkup,
    LinkDefinition {
        identifier: String,
        destination: String,
        title: Option<String>,
    },
    FootnoteDefinition {
        identifier: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BlockStart {
    pub id: BlockId,
    pub part_id: PartId,
    pub parent_id: Option<BlockId>,
    pub kind: BlockKind,
    pub source_start: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LinkTarget {
    Inline {
        destination: String,
        title: Option<String>,
    },
    Reference {
        identifier: String,
        definition: BlockId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum InlineMarkup {
    Emphasis,
    Strong,
    Strikethrough,
    Link(LinkTarget),
    Image(LinkTarget),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlineContent {
    Text(String),
    Code(String),
    SoftBreak,
    HardBreak,
    /// Preserved source markup whose visible subranges are not mapped.
    OpaqueMarkdown(String),
    /// Zero visible bytes with region evidence for the enclosing construct.
    Open(InlineMarkup),
    /// Zero visible bytes with the same region as the matching open marker.
    Close,
    /// The fragment cites the marker. The block ID cites the definition.
    FootnoteReference {
        identifier: String,
        definition: BlockId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FragmentSource {
    /// Visible bytes correspond one-to-one to source bytes.
    Verbatim(SourceByteSpan),
    /// A decoded unit maps to the whole native span, such as an entity.
    Decoded(SourceByteSpan),
    /// The enclosing region is known, without a finer mapping.
    Region(SourceByteSpan),
}

impl FragmentSource {
    pub fn span(self) -> SourceByteSpan {
        match self {
            Self::Verbatim(span) | Self::Decoded(span) | Self::Region(span) => span,
        }
    }

    /// Maps a nonempty selection in the fragment's visible UTF-8 text.
    ///
    /// For opaque markup, supply the visible text from the viewer. A valid
    /// selection retains region precision.
    pub fn source_for_selection(self, visible: &str, selection: Range<usize>) -> Option<Self> {
        if visible.get(selection.clone())?.is_empty() {
            return None;
        }

        match self {
            Self::Verbatim(span) => {
                if span.end() - span.start() != visible.len() as u64 {
                    return None;
                }
                let start = span.start() + selection.start as u64;
                let end = span.start() + selection.end as u64;
                SourceByteSpan::new(start, end, span.end()).map(Self::Verbatim)
            }
            Self::Decoded(_) | Self::Region(_) => Some(self),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineFragment {
    pub content: InlineContent,
    pub source: FragmentSource,
}

impl InlineFragment {
    /// Appends a literal text fragment and returns its byte range in the
    /// Markdown buffer. Other inline kinds require their own renderer.
    pub fn append_markdown_text(&self, markdown: &mut String) -> Option<Range<usize>> {
        let InlineContent::Text(text) = &self.content else {
            return None;
        };
        let start = markdown.len();
        for ch in text.chars() {
            append_literal_markdown_char(markdown, ch);
        }
        Some(start..markdown.len())
    }
}

pub(crate) fn append_literal_markdown_char(markdown: &mut String, ch: char) -> usize {
    if ch.is_ascii_punctuation() {
        markdown.push('\\');
    }
    let start = markdown.len();
    markdown.push(ch);
    start
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntakeEvent {
    StartPart(Part),
    StartBlock(BlockStart),
    Inline(InlineFragment),
    EndBlock { id: BlockId, source_end: u64 },
    EndPart(PartId),
}

pub struct ParseContext<'a> {
    pub max_input_bytes: u64,
    pub max_blocks: u64,
    /// Adapters bound their live text buffers. The sink also checks each
    /// individual textual payload.
    pub max_buffered_text_bytes: usize,
    pub max_diagnostics: usize,
    pub max_diagnostic_bytes: usize,
    pub max_coverage_ranges: usize,
    pub is_cancelled: &'a dyn Fn() -> bool,
}

impl ParseContext<'_> {
    pub(crate) fn check_cancelled(&self) -> Result<(), IntakeError> {
        if (self.is_cancelled)() {
            return Err(IntakeError::Cancelled);
        }
        Ok(())
    }
}

/// Completeness of the representation promised by the selected adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ParseStatus {
    Complete,
    Partial,
}

/// Source extent the adapter inspected, independent of representation status.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Coverage {
    FullyInspected,
    InspectedPrefix {
        end: u64,
    },
    InspectedRanges {
        ranges: Vec<SourceByteSpan>,
        /// Unlisted ranges have unknown coverage when this is true.
        truncated: bool,
    },
}

impl Coverage {
    fn normalize(
        &mut self,
        byte_len: u64,
        read_bytes: u64,
        max_ranges: usize,
    ) -> Result<(), IntakeError> {
        match self {
            Self::FullyInspected => {
                require_inspected_end(byte_len, read_bytes)?;
            }
            Self::InspectedPrefix { end } => {
                require_inspected_end(*end, read_bytes)?;
            }
            Self::InspectedRanges { ranges, truncated } => {
                for range in ranges.iter() {
                    require_inspected_end(range.end(), read_bytes)?;
                }
                ranges.retain(|range| range.start() != range.end());
                ranges.sort_unstable_by_key(|range| (range.start(), range.end()));

                let mut merged_count = 0;
                for index in 0..ranges.len() {
                    let current = ranges[index];
                    if merged_count > 0 && current.start() <= ranges[merged_count - 1].end() {
                        let previous = &mut ranges[merged_count - 1];
                        *previous = SourceByteSpan::new(
                            previous.start(),
                            previous.end().max(current.end()),
                            byte_len,
                        )
                        .expect("validated ranges stay within the source when merged");
                    } else {
                        ranges[merged_count] = current;
                        merged_count += 1;
                    }
                }

                *truncated |= merged_count > max_ranges;
                ranges.truncate(merged_count.min(max_ranges));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Diagnostic {
    pub part_id: Option<PartId>,
    pub code: DiagnosticCode,
    pub message: String,
    pub source: Option<SourceByteSpan>,
}

/// Result of parsing with a selected adapter. A partial result may have full
/// inspection, for example when a link is preserved as opaque Markdown.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ParseReport {
    pub status: ParseStatus,
    pub coverage: Coverage,
    pub diagnostics: Vec<Diagnostic>,
    pub omitted_diagnostics: u64,
}

impl ParseReport {
    fn bound_diagnostics(&mut self, context: &ParseContext<'_>) {
        let mut count = 0;
        let mut remaining_bytes = context.max_diagnostic_bytes;
        let mut omitted = self.omitted_diagnostics;
        self.diagnostics.retain(|diagnostic| {
            let bytes = diagnostic.message.len();
            if count == context.max_diagnostics || bytes > remaining_bytes {
                omitted = omitted.saturating_add(1);
                return false;
            }
            count += 1;
            remaining_bytes -= bytes;
            true
        });
        self.omitted_diagnostics = omitted;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntakeOutcome {
    Parsed {
        format: SourceFormat,
        report: ParseReport,
    },
    Unsupported,
}

pub trait DocumentAdapter {
    fn probe(&self, source: &SourceProbe<'_>) -> Option<SourceFormat>;

    /// Receives the captured stream from byte zero, including bytes sampled
    /// for probing. Reading past the input budget fails with an I/O error.
    ///
    /// Apply the context's bounds while building text and diagnostics.
    /// Stop immediately on a sink error. A successful report must leave all
    /// events closed, including a partial result at a safe boundary.
    fn parse(
        &self,
        revision: &SourceRevision,
        input: &mut dyn std::io::Read,
        context: &ParseContext<'_>,
        output: &mut dyn DocumentSink,
    ) -> Result<ParseReport, IntakeError>;
}

/// Receives an ordered stream for one parse attempt.
///
/// Each block belongs to the active part and its parent matches the innermost
/// open block. End events close their matching IDs. An inline fragment belongs
/// to the innermost block. Completed spans must fit within the revision and
/// enclose their children and fragments. Heading levels are 1 through 6.
///
/// Inline openings and closings are region-mapped, have zero visible bytes,
/// and balance within a block. Reference identifiers are normalized by the
/// adapter. Every reference resolves to the first matching definition of its
/// kind in source order, including when the parse report is partial.
///
/// The caller stages sink writes until dispatch succeeds. It discards the
/// attempt after cancellation, a sink failure, or a limit inside an open block.
pub trait DocumentSink {
    fn emit(&mut self, event: IntakeEvent) -> Result<(), IntakeError>;
}

/// Selects an adapter, replays the prefix, and validates the event stream at
/// the writer boundary. The caller owns the staging attempt and may only
/// accept staged events after a successful parsed outcome.
pub fn dispatch_intake(
    adapters: &[&dyn DocumentAdapter],
    revision: &SourceRevision,
    input: &mut dyn Read,
    context: &ParseContext<'_>,
    output: &mut dyn DocumentSink,
) -> Result<IntakeOutcome, IntakeError> {
    context.check_cancelled()?;

    let read_limit = revision.byte_len.min(context.max_input_bytes);
    let prefix_len = read_limit
        .min(MAX_PROBE_BYTES)
        .min(context.max_buffered_text_bytes as u64) as usize;
    let mut prefix = vec![0; prefix_len];
    input.read_exact(&mut prefix).map_err(IntakeError::Io)?;
    context.check_cancelled()?;

    let probe = SourceProbe {
        prefix: &prefix,
        filename: revision.filename.as_deref(),
        media_type_hint: revision.media_type_hint.as_deref(),
    };
    let format = hinted_format(&probe).unwrap_or(SourceFormat::PlainText);
    let mut matching_adapters = adapters
        .iter()
        .filter(|adapter| adapter.probe(&probe) == Some(format));
    let Some(adapter) = matching_adapters.next() else {
        return Ok(IntakeOutcome::Unsupported);
    };
    if matching_adapters.next().is_some() {
        return Err(IntakeError::InvalidInput(
            "more than one adapter matched the selected format".into(),
        ));
    }

    let mut replay = prefix.as_slice().chain(input);
    let mut source = BoundedSource {
        input: &mut replay,
        remaining: read_limit,
        budget_before_end: read_limit < revision.byte_len,
        is_cancelled: context.is_cancelled,
        cancelled: false,
    };
    let mut sink = ValidatingSink::new(output, revision.byte_len, context);
    let parsed = adapter.parse(revision, &mut source, context, &mut sink);
    if source.cancelled {
        return Err(IntakeError::Cancelled);
    }
    context.check_cancelled()?;
    let mut report = parsed.map_err(|error| match error {
        IntakeError::Io(source) => source
            .downcast::<IntakeError>()
            .unwrap_or_else(IntakeError::Io),
        other => other,
    })?;
    let read_bytes = read_limit - source.remaining;
    sink.finish(read_bytes)?;

    if source.budget_before_end && report.status == ParseStatus::Complete {
        return Err(IntakeError::LimitExceeded {
            resource: "input bytes",
        });
    }
    report
        .coverage
        .normalize(revision.byte_len, read_bytes, context.max_coverage_ranges)?;
    report.bound_diagnostics(context);

    Ok(IntakeOutcome::Parsed { format, report })
}

pub(crate) fn hinted_format(probe: &SourceProbe<'_>) -> Option<SourceFormat> {
    if let Some(media_type) = probe.media_type_hint {
        let media_type = media_type.split(';').next().unwrap_or_default().trim();
        if media_type.eq_ignore_ascii_case("text/markdown")
            || media_type.eq_ignore_ascii_case("text/x-markdown")
        {
            return Some(SourceFormat::Markdown);
        }
        if media_type.eq_ignore_ascii_case("text/plain") {
            return Some(SourceFormat::PlainText);
        }
        if media_type.eq_ignore_ascii_case(
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ) {
            return Some(SourceFormat::Docx);
        }
    }
    let extension = Path::new(probe.filename?).extension()?.to_str()?;
    if extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown") {
        Some(SourceFormat::Markdown)
    } else if extension.eq_ignore_ascii_case("txt") {
        Some(SourceFormat::PlainText)
    } else if extension.eq_ignore_ascii_case("docx") {
        Some(SourceFormat::Docx)
    } else {
        None
    }
}

pub(crate) fn read_utf8_source(
    revision: &SourceRevision,
    input: &mut dyn Read,
    context: &ParseContext<'_>,
    parser_limit: Option<(u64, &'static str)>,
) -> Result<String, IntakeError> {
    context.check_cancelled()?;
    let limits = [
        (context.max_input_bytes, "input bytes"),
        (
            context.max_buffered_text_bytes as u64,
            "buffered text bytes",
        ),
    ];
    for (limit, resource) in limits.into_iter().chain(parser_limit) {
        if revision.byte_len > limit {
            return Err(IntakeError::LimitExceeded { resource });
        }
    }

    let mut bytes = vec![0; revision.byte_len as usize];
    for chunk in bytes.chunks_mut(4096) {
        context.check_cancelled()?;
        input.read_exact(chunk).map_err(IntakeError::Io)?;
    }
    context.check_cancelled()?;
    // The dispatcher gives a revision-bounded reader. Also check length
    // when the adapter is called directly.
    loop {
        match input.read(&mut [0]) {
            Ok(0) => break,
            Ok(_) => {
                return Err(IntakeError::InvalidInput(
                    "source stream exceeds its recorded length".into(),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                context.check_cancelled()?
            }
            Err(error) => return Err(IntakeError::Io(error)),
        }
    }
    String::from_utf8(bytes)
        .map_err(|error| IntakeError::InvalidInput(error.utf8_error().to_string()))
}

pub(crate) fn line_ending_end(value: &str, start: usize) -> usize {
    start
        + if value[start..].starts_with("\r\n") {
            2
        } else {
            1
        }
}

fn require_inspected_end(end: u64, read_bytes: u64) -> Result<(), IntakeError> {
    if end > read_bytes {
        return Err(IntakeError::InvalidInput(
            "coverage extends past the bytes read from the source".into(),
        ));
    }
    Ok(())
}

struct BoundedSource<'a> {
    input: &'a mut dyn Read,
    remaining: u64,
    budget_before_end: bool,
    is_cancelled: &'a dyn Fn() -> bool,
    cancelled: bool,
}

impl Read for BoundedSource<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.cancelled || (self.is_cancelled)() {
            self.cancelled = true;
            return Err(io::Error::other(IntakeError::Cancelled));
        }
        if self.remaining == 0 {
            if self.budget_before_end {
                return Err(io::Error::other(IntakeError::LimitExceeded {
                    resource: "input bytes",
                }));
            }
            return Ok(0);
        }

        let limit = self.remaining.min(buffer.len() as u64) as usize;
        let read = self.input.read(&mut buffer[..limit])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "source ended before its recorded length",
            ));
        }
        self.remaining -= read as u64;
        Ok(read)
    }
}
