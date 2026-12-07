mod parser;

use crate::{
    BlockKind, Diagnostic, DiagnosticCode, DocxParagraphByteSpan, DocxTextLocator, IntakeError,
    ParseContext, ParseStatus, PartId,
};
use serde::{Deserialize, Serialize};

/// Stateless adapter for DOCX body paragraphs.
#[derive(Clone, Copy, Debug, Default)]
pub struct DocxAdapter;

/// Reconstruction rules for text in a retained DOCX paragraph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DocxProjectionVersion {
    V1,
}

/// A styled text range or an evidence boundary in projected paragraph text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocxInline {
    Text {
        span: DocxParagraphByteSpan,
        bold: bool,
    },
    /// Zero-width boundary at omitted content. A citation cannot merge
    /// adjacent text ranges across this boundary.
    Omission { at_utf8_byte: u64 },
}

/// Text and structure projected from one direct body paragraph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocxParagraph {
    /// Zero-based index among direct body paragraphs, including empty ones.
    pub paragraph_index: u32,
    pub kind: BlockKind,
    pub text: String,
    pub inlines: Vec<DocxInline>,
}

/// A half-open range of direct body elements, including non-paragraph blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DocxBodySpan {
    start: u32,
    end: u32,
}

impl DocxBodySpan {
    pub fn new(start: u32, end: u32) -> Option<Self> {
        (start <= end).then_some(Self { start, end })
    }

    pub fn start(self) -> u32 {
        self.start
    }

    pub fn end(self) -> u32 {
        self.end
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocxCapability {
    BodyParagraphText,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocxBodyCoverage {
    Inspected(DocxBodySpan),
    SkippedTable(DocxBodySpan),
    SkippedOther(DocxBodySpan),
    Unknown(DocxBodySpan),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocxCoverage {
    pub capability: DocxCapability,
    pub body_element_count: Option<u32>,
    /// Ordered, non-overlapping ranges. Unlisted ranges have unknown coverage.
    pub regions: Vec<DocxBodyCoverage>,
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocxLimits {
    /// Cumulative bytes expanded from package XML, including read-ahead.
    pub max_expanded_xml_bytes: u64,
    /// Total retained text and omission items, independent of their text size.
    pub max_retained_inline_items: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocxProjection {
    pub part_name: String,
    pub version: DocxProjectionVersion,
    pub paragraphs: Vec<DocxParagraph>,
    pub coverage: DocxCoverage,
    pub status: ParseStatus,
    pub diagnostics: Vec<Diagnostic>,
    pub omitted_diagnostics: u64,
}

impl DocxAdapter {
    /// Projects the bounded main body and records coverage by direct element.
    pub fn project(
        &self,
        original: &[u8],
        version: DocxProjectionVersion,
        context: &ParseContext<'_>,
        limits: &DocxLimits,
    ) -> Result<DocxProjection, IntakeError> {
        match version {
            DocxProjectionVersion::V1 => {
                let mut expanded = limits.max_expanded_xml_bytes;
                parser::project(original, context, limits, None, &mut expanded)
            }
        }
    }

    /// Reconstructs and verifies one direct paragraph, stopping at its end.
    pub fn project_paragraph(
        &self,
        original: &[u8],
        locator: &DocxTextLocator,
        version: DocxProjectionVersion,
        context: &ParseContext<'_>,
        limits: &DocxLimits,
    ) -> Result<DocxParagraph, IntakeError> {
        let mut expanded = limits.max_expanded_xml_bytes;
        self.project_paragraph_with_budget(
            original,
            locator,
            version,
            context,
            limits,
            &mut expanded,
        )
    }

    pub(crate) fn project_paragraph_with_budget(
        &self,
        original: &[u8],
        locator: &DocxTextLocator,
        version: DocxProjectionVersion,
        context: &ParseContext<'_>,
        limits: &DocxLimits,
        expanded: &mut u64,
    ) -> Result<DocxParagraph, IntakeError> {
        let projection = match version {
            DocxProjectionVersion::V1 => {
                parser::project(original, context, limits, Some(locator), expanded)
            }
        }?;
        projection
            .paragraphs
            .into_iter()
            .next()
            .ok_or_else(invalid_locator)
    }
}

impl DocxProjection {
    fn new(part_name: String) -> Self {
        Self {
            part_name,
            version: DocxProjectionVersion::V1,
            paragraphs: Vec::new(),
            coverage: DocxCoverage {
                capability: DocxCapability::BodyParagraphText,
                body_element_count: None,
                regions: Vec::new(),
                truncated: false,
            },
            status: ParseStatus::Complete,
            diagnostics: Vec::new(),
            omitted_diagnostics: 0,
        }
    }

    fn partial(
        &mut self,
        message: String,
        context: &ParseContext<'_>,
        remaining_bytes: &mut usize,
    ) {
        self.status = ParseStatus::Partial;
        if self.diagnostics.len() == context.max_diagnostics || message.len() > *remaining_bytes {
            self.omitted_diagnostics = self.omitted_diagnostics.saturating_add(1);
            return;
        }
        *remaining_bytes -= message.len();
        self.diagnostics.push(Diagnostic {
            part_id: Some(PartId(0)),
            code: DiagnosticCode::UnsupportedMarkup,
            message,
            source: None,
        });
    }
}

impl DocxCoverage {
    fn record(&mut self, region: DocxBodyCoverage, max_ranges: usize) {
        if let Some(previous) = self.regions.last_mut()
            && std::mem::discriminant(previous) == std::mem::discriminant(&region)
            && previous.span_mut().end == region.span().start
        {
            previous.span_mut().end = region.span().end;
        } else if self.regions.len() < max_ranges {
            self.regions.push(region);
        } else {
            self.truncated = true;
        }
    }
}

impl DocxBodyCoverage {
    fn span(&self) -> DocxBodySpan {
        match self {
            Self::Inspected(span)
            | Self::SkippedTable(span)
            | Self::SkippedOther(span)
            | Self::Unknown(span) => *span,
        }
    }

    fn span_mut(&mut self) -> &mut DocxBodySpan {
        match self {
            Self::Inspected(span)
            | Self::SkippedTable(span)
            | Self::SkippedOther(span)
            | Self::Unknown(span) => span,
        }
    }
}

fn invalid_locator() -> IntakeError {
    IntakeError::InvalidInput("invalid DOCX paragraph locator".into())
}
