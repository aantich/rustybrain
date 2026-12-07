mod passages;
mod publication;
mod search;
#[cfg(test)]
mod tests;

use super::*;
use crate::VisibleByteSpan;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PassageId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PublicationId(pub u64);

/// A nonempty, half-open byte range in a passage's original UTF-8 text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PassageByteSpan {
    start: u64,
    end: u64,
}

impl PassageByteSpan {
    pub fn new(start: u64, end: u64, text: &str) -> Option<Self> {
        let valid = text.get(usize::try_from(start).ok()?..usize::try_from(end).ok()?)?;
        (!valid.is_empty()).then_some(Self { start, end })
    }

    pub fn start(self) -> u64 {
        self.start
    }

    pub fn end(self) -> u64 {
        self.end
    }
}

impl<'de> Deserialize<'de> for PassageByteSpan {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (start, end) = crate::deserialize_ordered_range(deserializer)?;
        if start == end {
            return Err(serde::de::Error::custom("empty passage range"));
        }
        Ok(Self { start, end })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PassageTextRole {
    Body,
    Heading,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PassageSegment {
    Source {
        passage: PassageByteSpan,
        anchor_id: AnchorId,
        visible: VisibleByteSpan,
        role: PassageTextRole,
    },
    Separator {
        passage: PassageByteSpan,
        crosses_omission: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Passage {
    pub id: PassageId,
    pub text: String,
    pub segments: Vec<PassageSegment>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct KeywordMatch {
    pub passage: PassageByteSpan,
    pub citation_id: CitationId,
    pub selection: MarkdownByteSpan,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct KeywordHit {
    pub publication_id: PublicationId,
    pub passage: Passage,
    pub distinct_terms: u32,
    pub total_occurrences: u64,
    pub matches: Vec<KeywordMatch>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct KeywordSearchPage {
    pub hits: Vec<KeywordHit>,
    pub more_hits: bool,
}

#[derive(Debug)]
pub enum KeywordSearchError {
    Catalog(CatalogError),
    QueryTooLong,
    TooManyTerms,
    InvalidLimit,
}

impl fmt::Display for KeywordSearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Catalog(error) => error.fmt(f),
            Self::QueryTooLong => f.write_str("keyword query exceeds the byte limit"),
            Self::TooManyTerms => f.write_str("keyword query has too many distinct terms"),
            Self::InvalidLimit => f.write_str("keyword search limits must be positive"),
        }
    }
}

impl Error for KeywordSearchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Catalog(error) => Some(error),
            _ => None,
        }
    }
}

impl From<CatalogError> for KeywordSearchError {
    fn from(error: CatalogError) -> Self {
        Self::Catalog(error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepresentationRef {
    pub source_id: SourceId,
    pub revision_id: RevisionId,
    pub representation_id: RepresentationId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeywordIndexRequestId(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeywordIndexProfile {
    V1,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeywordIndexIntent {
    workspace_id: WorkspaceId,
    library_id: LibraryId,
    request_id: KeywordIndexRequestId,
    requester_id: PrincipalId,
    target: RepresentationRef,
    profile: KeywordIndexProfile,
    generation: u64,
    expected_current: Option<PublicationId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedKeywordIndex {
    intent: KeywordIndexIntent,
    fence: u64,
}
