use crate::FragmentSource;
use serde::{Deserialize, Serialize};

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
