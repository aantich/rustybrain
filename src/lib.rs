//! Source metadata and event-driven document intake.

mod catalog;
mod docx_adapter;
mod evidence;
mod intake;
mod library;
mod markdown_adapter;
mod package;
mod plain_text_adapter;

pub use catalog::keyword::{
    KeywordHit, KeywordIndexIntent, KeywordIndexProfile, KeywordIndexRequestId, KeywordMatch,
    KeywordSearchError, KeywordSearchPage, Passage, PassageByteSpan, PassageId, PassageSegment,
    PassageTextRole, PublicationId, RepresentationRef, StagedKeywordIndex,
};
pub use catalog::{
    AnchorId, CatalogError, CitationSelection, MariaDbCatalog, RepresentationId, VerifiedPackage,
};
pub use docx_adapter::{
    DocxAdapter, DocxBodyCoverage, DocxBodySpan, DocxCapability, DocxCoverage, DocxInline,
    DocxLimits, DocxParagraph, DocxProjection, DocxProjectionVersion,
};
pub use evidence::{
    ArtifactId, CitationEvidence, CitationEvidenceError, DocxParagraphByteSpan, DocxTextLocator,
    EvidenceFragment, EvidenceGap, EvidenceGapKind, EvidenceLocation, EvidenceOperation,
    EvidencePayload, EvidencePrecision, EvidenceReadLimits, EvidenceRun, EvidenceTarget,
    NativeContainer, NativeContainerId, NativeEvidenceResolver, NativeLocator, PackageAnchorV2,
    ResolvedEvidence, TextByteSpan,
};
pub use intake::{
    BlockKind, BlockStart, Coverage, Diagnostic, DocumentAdapter, DocumentSink, FragmentSource,
    InlineContent, InlineFragment, InlineMarkup, IntakeEvent, IntakeOutcome, LinkTarget,
    ParseContext, ParseReport, ParseStatus, TableAlignment, dispatch_intake,
};
pub use library::{Caller, CitationId, LibraryAction, PrincipalId, WorkspaceId};
pub use markdown_adapter::MarkdownAdapter;
pub use package::{
    CoverageScope, CoverageState, InlineAnnotation, MarkdownByteSpan, PackageAnchor,
    PackageArtifact, PackageBlock, PackageBlockV2, PackageManifest, PackageManifestV2,
    PackageReport, SelectionRun, VisibleByteSpan,
};
pub use plain_text_adapter::PlainTextAdapter;
use std::{error::Error, fmt, io};

/// The library that owns a source document.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct LibraryId(pub String);

/// A document's identity within its library across revisions.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct SourceId(pub String);

/// A captured source version, independent of its content digest.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct RevisionId(pub String);

/// Metadata for the exact bytes supplied to an adapter.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SourceRevision {
    pub library_id: LibraryId,
    pub source_id: SourceId,
    pub revision_id: RevisionId,
    pub filename: Option<String>,
    pub media_type_hint: Option<String>,
    pub byte_len: u64,
    pub sha256: [u8; 32],
}

/// A half-open range of bytes in a captured source revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub struct SourceByteSpan {
    start: u64,
    end: u64,
}

impl<'de> serde::Deserialize<'de> for SourceByteSpan {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (start, end) = deserialize_ordered_range(deserializer)?;
        Ok(Self { start, end })
    }
}

pub(crate) fn deserialize_ordered_range<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<(u64, u64), D::Error> {
    #[derive(serde::Deserialize)]
    struct Fields {
        start: u64,
        end: u64,
    }
    let Fields { start, end } = serde::Deserialize::deserialize(deserializer)?;
    if start > end {
        return Err(serde::de::Error::custom("byte range start exceeds its end"));
    }
    Ok((start, end))
}

impl SourceByteSpan {
    /// Checks that the range is ordered and lies within the given source length.
    pub fn new(start: u64, end: u64, byte_len: u64) -> Option<Self> {
        (start <= end && end <= byte_len).then_some(Self { start, end })
    }

    pub fn start(self) -> u64 {
        self.start
    }

    pub fn end(self) -> u64 {
        self.end
    }
}

/// A container such as a page or sheet, identified within one parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct PartId(pub u64);

/// A container for related document blocks.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Part {
    pub id: PartId,
    pub label: Option<String>,
}

/// A block identified within one parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct BlockId(pub u64);

/// A format recognized at the intake boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum SourceFormat {
    PlainText,
    Markdown,
    Docx,
}

/// A bounded input prefix and optional hints used to select an adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceProbe<'a> {
    pub prefix: &'a [u8],
    pub filename: Option<&'a str>,
    pub media_type_hint: Option<&'a str>,
}

/// Machine-readable reasons for intake diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum DiagnosticCode {
    UnsupportedMarkup,
    BlockLimit,
}

/// A failure that prevents an intake attempt from completing.
#[derive(Debug)]
pub enum IntakeError {
    Io(io::Error),
    InvalidInput(String),
    LimitExceeded { resource: &'static str },
    Cancelled,
    Sink(Box<dyn Error + Send + Sync>),
}

impl fmt::Display for IntakeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "source I/O failed: {error}"),
            Self::InvalidInput(message) => write!(formatter, "invalid source input: {message}"),
            Self::LimitExceeded { resource } => {
                write!(formatter, "intake limit exceeded: {resource}")
            }
            Self::Cancelled => formatter.write_str("intake cancelled"),
            Self::Sink(error) => write!(formatter, "document sink failed: {error}"),
        }
    }
}

impl Error for IntakeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Sink(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_spans_accept_empty_and_nonempty_ranges_within_the_source() {
        let span = SourceByteSpan::new(2, 5, 5).expect("valid source span");
        assert_eq!((span.start(), span.end()), (2, 5));
        assert!(SourceByteSpan::new(5, 5, 5).is_some());
        assert!(SourceByteSpan::new(0, 0, 0).is_some());
    }

    #[test]
    fn source_spans_reject_reversed_and_out_of_bounds_ranges() {
        assert!(SourceByteSpan::new(4, 3, 5).is_none());
        assert!(SourceByteSpan::new(4, 6, 5).is_none());
        assert!(SourceByteSpan::new(6, 6, 5).is_none());
    }

    #[test]
    fn intake_errors_preserve_the_underlying_io_kind() {
        for (error, expected_kind) in [
            (
                IntakeError::Io(io::Error::from(io::ErrorKind::UnexpectedEof)),
                io::ErrorKind::UnexpectedEof,
            ),
            (
                IntakeError::Sink(Box::new(io::Error::from(io::ErrorKind::BrokenPipe))),
                io::ErrorKind::BrokenPipe,
            ),
        ] {
            let source = error
                .source()
                .and_then(|source| source.downcast_ref::<io::Error>())
                .expect("underlying I/O error");
            assert_eq!(source.kind(), expected_kind);
        }
    }
}
