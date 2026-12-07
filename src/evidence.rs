use crate::{
    AnchorId, CatalogError, FragmentSource, IntakeError, MarkdownByteSpan, VisibleByteSpan,
};
use serde::{Deserialize, Serialize};
use std::{error::Error, fmt, sync::Arc};

/// A half-open UTF-8 byte range in the text projected from one Word paragraph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct DocxParagraphByteSpan {
    start: u64,
    end: u64,
}

impl DocxParagraphByteSpan {
    pub fn new(start: u64, end: u64, paragraph: &str) -> Option<Self> {
        paragraph.get(usize::try_from(start).ok()?..usize::try_from(end).ok()?)?;
        Some(Self { start, end })
    }

    pub fn start(self) -> u64 {
        self.start
    }

    pub fn end(self) -> u64 {
        self.end
    }

    pub(crate) fn from_ordered(start: u64, end: u64) -> Self {
        debug_assert!(start <= end);
        Self { start, end }
    }
}

impl<'de> Deserialize<'de> for DocxParagraphByteSpan {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (start, end) = crate::deserialize_ordered_range(deserializer)?;
        Ok(Self { start, end })
    }
}

/// A text location in an Open Packaging Conventions (OPC) part of a retained DOCX.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DocxTextLocator {
    pub part_name: String,
    /// Zero-based index of a direct body paragraph in XML order, including
    /// empty paragraphs.
    pub paragraph_index: u32,
    pub utf8_bytes: DocxParagraphByteSpan,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidenceLocation {
    SourceBytes(FragmentSource),
    DocxText(DocxTextLocator),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedEvidence {
    pub location: EvidenceLocation,
    /// Original bytes for `SourceBytes` or UTF-8 text reconstructed from the
    /// verified Word paragraph projection for `DocxText`.
    pub bytes: Vec<u8>,
}

/// A versioned address interpreted by a registered native resolver.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeLocator {
    pub scheme: String,
    pub version: u32,
    pub address: serde_json::Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArtifactId {
    Original,
    Member(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NativeContainerId(pub u64);

/// The address and retained artifact shared by evidence runs in one package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeContainer {
    pub id: NativeContainerId,
    pub artifact: ArtifactId,
    pub locator: NativeLocator,
}

/// A half-open UTF-8 byte range in the text projected from a native container.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct TextByteSpan {
    start: u64,
    end: u64,
}

impl TextByteSpan {
    pub fn new(start: u64, end: u64, text: &str) -> Option<Self> {
        text.get(usize::try_from(start).ok()?..usize::try_from(end).ok()?)?;
        Some(Self { start, end })
    }

    pub fn start(self) -> u64 {
        self.start
    }

    pub fn end(self) -> u64 {
        self.end
    }

    pub(crate) fn slice(self, text: &str) -> Option<&str> {
        text.get(usize::try_from(self.start).ok()?..usize::try_from(self.end).ok()?)
    }

    pub(crate) fn from_ordered(start: u64, end: u64) -> Self {
        debug_assert!(start <= end);
        Self { start, end }
    }
}

impl<'de> Deserialize<'de> for TextByteSpan {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (start, end) = crate::deserialize_ordered_range(deserializer)?;
        Ok(Self { start, end })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidenceTarget {
    Text {
        container: NativeContainerId,
        bytes: TextByteSpan,
    },
    Native(NativeContainerId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidencePrecision {
    Exact,
    Decoded,
    Region,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidenceRun {
    /// Corresponding bytes of canonical Markdown, anchor-local visible text,
    /// and the native projection are identical.
    Text {
        markdown: MarkdownByteSpan,
        visible: VisibleByteSpan,
        container: NativeContainerId,
        bytes: TextByteSpan,
        continuity: u32,
    },
    /// Open the entire target for any intersection with the mapped range.
    Whole {
        markdown: Option<MarkdownByteSpan>,
        visible: Option<VisibleByteSpan>,
        target: EvidenceTarget,
        precision: EvidencePrecision,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceGap {
    pub markdown: MarkdownByteSpan,
    pub kind: EvidenceGapKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidenceGapKind {
    GeneratedSyntax,
    Unmapped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageAnchorV2 {
    pub id: AnchorId,
    pub markdown: Option<MarkdownByteSpan>,
    pub visible_text: Option<String>,
    pub runs: Vec<EvidenceRun>,
    pub gaps: Vec<EvidenceGap>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EvidenceReadLimits {
    pub max_total_bytes: u64,
    pub max_output_bytes: u64,
    pub max_buffered_text_bytes: usize,
}

/// Package-scoped I/O and a shared budget for one citation lookup.
pub trait EvidenceOperation {
    fn read_verified(&mut self, id: &ArtifactId) -> Result<Arc<[u8]>, IntakeError>;
    fn remaining_bytes(&self) -> u64;
    fn max_buffered_text_bytes(&self) -> usize;
    fn charge_expanded(&mut self, bytes: u64) -> Result<(), IntakeError>;

    /// Appends bytes to an unfinished request in the current container batch.
    fn write_payload_chunk(
        &mut self,
        request_index: usize,
        bytes: &[u8],
    ) -> Result<(), IntakeError>;

    /// Completes a request, including an empty payload, with its media type.
    fn finish_payload(&mut self, request_index: usize, media_type: &str)
    -> Result<(), IntakeError>;
}

pub trait NativeEvidenceResolver: Send + Sync {
    fn scheme(&self) -> &'static str;
    fn version(&self) -> u32;

    fn validate(&self, container: &NativeContainer) -> Result<(), IntakeError>;

    /// Each index is local to this container's batch. Complete every request
    /// exactly once. A missing range requests the whole native target.
    fn resolve(
        &self,
        container: &NativeContainer,
        requests: &[Option<TextByteSpan>],
        operation: &mut dyn EvidenceOperation,
    ) -> Result<(), IntakeError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidencePayload {
    pub media_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CitationEvidence {
    pub selection: Option<MarkdownByteSpan>,
    pub fragments: Vec<EvidenceFragment>,
    pub gaps: Vec<EvidenceGap>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceFragment {
    pub markdown: Vec<MarkdownByteSpan>,
    pub location: NativeContainer,
    pub text_bytes: Option<TextByteSpan>,
    pub precision: EvidencePrecision,
    pub payload: EvidencePayload,
}

#[derive(Debug)]
pub enum CitationEvidenceError {
    Catalog(CatalogError),
    UnsupportedLocator { scheme: String, version: u32 },
}

impl fmt::Display for CitationEvidenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Catalog(error) => error.fmt(formatter),
            Self::UnsupportedLocator { scheme, version } => {
                write!(
                    formatter,
                    "unsupported evidence locator {scheme} version {version}"
                )
            }
        }
    }
}

impl Error for CitationEvidenceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Catalog(error) => Some(error),
            Self::UnsupportedLocator { .. } => None,
        }
    }
}

impl From<CatalogError> for CitationEvidenceError {
    fn from(error: CatalogError) -> Self {
        Self::Catalog(error)
    }
}

#[cfg(test)]
mod tests {
    use super::DocxParagraphByteSpan;

    #[test]
    fn docx_byte_span_checks_the_projected_paragraph() {
        let paragraph = "alpha beta | 🦀 | alpha beta!";
        let span = DocxParagraphByteSpan::new(20, 30, paragraph).unwrap();
        assert_eq!(
            &paragraph[span.start() as usize..span.end() as usize],
            "alpha beta"
        );
        for (start, end) in [(13, 15), (30, 20), (20, 32)] {
            assert!(DocxParagraphByteSpan::new(start, end, paragraph).is_none());
        }
        assert!(serde_json::from_str::<DocxParagraphByteSpan>(r#"{"start":30,"end":20}"#).is_err());
    }
}
