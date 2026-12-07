mod render;
mod v2;

pub use v2::{
    CoverageScope, CoverageState, InlineAnnotation, PackageArtifact, PackageBlockV2,
    PackageManifestV2, PackageReport,
};
pub(crate) use v2::{
    DocxParagraphResolver, NativeResolvers, SOURCE_TEXT_SCHEME, SourceTextResolver, resolve_native,
    validate_selection,
};

use crate::{
    AnchorId, ArtifactId, BlockId, BlockKind, CatalogError, CitationEvidence, EvidenceFragment,
    EvidenceGap, EvidenceGapKind, EvidencePayload, EvidencePrecision, EvidenceReadLimits,
    FragmentSource, IntakeError, IntakeEvent, IntakeOutcome, LibraryId, MarkdownAdapter,
    NativeContainer, NativeContainerId, NativeLocator, ParseContext, ParseReport, Part, PartId,
    PlainTextAdapter, RepresentationId, SourceByteSpan, SourceFormat, SourceRevision, TextByteSpan,
    VerifiedPackage, WorkspaceId, dispatch_intake,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

const SCHEMA_VERSION: u32 = 1;
const RENDERER_VERSION: &str = "1";
const MANIFEST: &str = "manifest.json";
const MARKDOWN: &str = "content.md";
const ORIGINAL: &str = "original.bin";
const SEAL: &str = "seal";

/// A half-open range on UTF-8 character boundaries in canonical Markdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct MarkdownByteSpan {
    start: u64,
    end: u64,
}

impl<'de> Deserialize<'de> for MarkdownByteSpan {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (start, end) = crate::deserialize_ordered_range(deserializer)?;
        Ok(Self { start, end })
    }
}

impl MarkdownByteSpan {
    /// Checks ordering, bounds, and character boundaries against the Markdown.
    pub fn new(start: u64, end: u64, markdown: &str) -> Option<Self> {
        let byte_start = usize::try_from(start).ok()?;
        let byte_end = usize::try_from(end).ok()?;
        markdown.get(byte_start..byte_end)?;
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

    pub(crate) fn is_empty(self) -> bool {
        self.start == self.end
    }

    pub(crate) fn contains(self, other: Self) -> bool {
        self.start <= other.start && other.end <= self.end
    }

    fn overlaps(self, other: Self) -> bool {
        self.start.max(other.start) < self.end.min(other.end)
    }

    fn slice(self, markdown: &str) -> Option<&str> {
        markdown.get(usize::try_from(self.start).ok()?..usize::try_from(self.end).ok()?)
    }
}

/// A half-open UTF-8 byte range in one block's visible text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct VisibleByteSpan {
    start: u64,
    end: u64,
}

impl<'de> Deserialize<'de> for VisibleByteSpan {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (start, end) = crate::deserialize_ordered_range(deserializer)?;
        Ok(Self { start, end })
    }
}

impl VisibleByteSpan {
    pub fn new(start: u64, end: u64, visible: &str) -> Option<Self> {
        visible.get(usize::try_from(start).ok()?..usize::try_from(end).ok()?)?;
        Some(Self { start, end })
    }

    pub fn start(self) -> u64 {
        self.start
    }

    pub fn end(self) -> u64 {
        self.end
    }

    fn slice(self, visible: &str) -> Option<&str> {
        visible.get(usize::try_from(self.start).ok()?..usize::try_from(self.end).ok()?)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageBlock {
    pub id: BlockId,
    pub part_id: PartId,
    pub parent_id: Option<BlockId>,
    pub kind: BlockKind,
    pub source: SourceByteSpan,
    pub markdown: MarkdownByteSpan,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionRun {
    pub visible: VisibleByteSpan,
    pub markdown: MarkdownByteSpan,
    pub source: FragmentSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageAnchor {
    pub id: AnchorId,
    pub block_id: BlockId,
    pub markdown: MarkdownByteSpan,
    pub source: FragmentSource,
    pub runs: Vec<SelectionRun>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageManifest {
    pub schema_version: u32,
    pub workspace_id: WorkspaceId,
    pub revision: SourceRevision,
    pub representation_id: RepresentationId,
    pub source_format: SourceFormat,
    pub adapter_version: String,
    pub renderer_version: String,
    pub options_sha256: [u8; 32],
    pub markdown_sha256: [u8; 32],
    pub report: ParseReport,
    pub parts: Vec<Part>,
    pub blocks: Vec<PackageBlock>,
    pub anchors: Vec<PackageAnchor>,
}

pub(crate) fn write_package(
    root: &Path,
    relative: &Path,
    workspace_id: &WorkspaceId,
    revision: &SourceRevision,
    representation_id: &RepresentationId,
    original: &[u8],
    context: &ParseContext<'_>,
) -> Result<VerifiedPackage, CatalogError> {
    check_relative(relative)?;
    let probe = crate::SourceProbe {
        prefix: original.get(..4096).unwrap_or(original),
        filename: revision.filename.as_deref(),
        media_type_hint: revision.media_type_hint.as_deref(),
    };
    if crate::intake::hinted_format(&probe) == Some(SourceFormat::Docx) {
        validate_original(revision, original)?;
        let (manifest, markdown) =
            v2::build_docx(workspace_id, revision, representation_id, original, context)?;
        return write_sealed(
            root,
            relative,
            original,
            &markdown,
            &serde_json::to_vec(&manifest).map_err(storage)?,
            context,
        );
    }
    let (manifest, rendered) =
        build_text(workspace_id, revision, representation_id, original, context)?;
    let metadata = serde_json::to_vec(&manifest).map_err(storage)?;
    // A retry against an installed v1 package keeps the original wire format
    // when its seal exactly matches the capture and representation.
    let mut seal_budget = 32;
    let old_seal = Sha256::digest(&metadata);
    let identical_v1 = resolve_directory(root, relative).is_ok_and(|directory| {
        read_bounded_file(&directory.join(SEAL), &mut seal_budget)
            .is_ok_and(|seal| seal.as_slice() == old_seal.as_slice())
    });
    if manifest.source_format == SourceFormat::Markdown && !identical_v1 {
        let original_text = std::str::from_utf8(original).map_err(storage)?;
        let (manifest, markdown) = v2::build_markdown(manifest, rendered, original_text)?;
        let metadata = serde_json::to_vec(&manifest).map_err(storage)?;
        return write_sealed(root, relative, original, &markdown, &metadata, context);
    }
    write_sealed(
        root,
        relative,
        original,
        &rendered.markdown,
        &metadata,
        context,
    )
}

fn write_sealed(
    root: &Path,
    relative: &Path,
    original: &[u8],
    markdown: &str,
    metadata: &[u8],
    context: &ParseContext<'_>,
) -> Result<VerifiedPackage, CatalogError> {
    let digest: [u8; 32] = Sha256::digest(metadata).into();
    install_package(
        root,
        relative,
        &digest,
        [
            (ORIGINAL, original),
            (MARKDOWN, markdown.as_bytes()),
            (MANIFEST, metadata),
            (SEAL, &digest),
        ],
        context,
        sync_directory,
    )
}

fn install_package(
    root: &Path,
    relative: &Path,
    digest: &[u8; 32],
    members: [(&str, &[u8]); 4],
    context: &ParseContext<'_>,
    mut sync: impl FnMut(&Path) -> Result<(), CatalogError>,
) -> Result<VerifiedPackage, CatalogError> {
    check_relative(relative)?;
    let parent = relative.parent().ok_or_else(invalid_package)?;
    let parent = if parent.as_os_str().is_empty() {
        root.to_owned()
    } else {
        resolve_directory(root, parent)?
    };
    let destination = parent.join(relative.file_name().ok_or_else(invalid_package)?);

    if !destination.exists() {
        let staging = tempfile::tempdir_in(&parent).map_err(storage)?;
        for (name, bytes) in members {
            let mut file = File::create(staging.path().join(name)).map_err(storage)?;
            file.write_all(bytes).map_err(storage)?;
            file.sync_all().map_err(storage)?;
        }
        sync(staging.path())?;
        context.check_cancelled().map_err(storage)?;
        match fs::rename(staging.path(), &destination) {
            Ok(()) => {}
            Err(error) if !destination.exists() => return Err(storage(error)),
            Err(_) => {}
        }
    }

    let mut remaining = members.iter().map(|(_, bytes)| bytes.len() as u64).sum();
    let verified = match load_evidence_package(root, relative, digest, &mut remaining)? {
        LoadedEvidencePackage::V1(manifest, ..) => {
            VerifiedPackage::new(manifest, relative.to_owned(), *digest)
        }
        LoadedEvidencePackage::V2(manifest, _, directory) => {
            let original =
                read_bounded_file(&directory.join(ORIGINAL), &mut remaining).map_err(storage)?;
            validate_original(&manifest.revision, &original)?;
            VerifiedPackage::from_v2(manifest, relative.to_owned(), *digest)
        }
    };
    // The installed name may survive an earlier sync error, or a concurrent
    // writer may have created a parent. Sync every containing directory up
    // through the configured root before giving the catalog a package.
    for directory in parent.ancestors().take_while(|path| path.starts_with(root)) {
        sync(directory)?;
    }
    Ok(verified)
}

fn sync_directory(path: &Path) -> Result<(), CatalogError> {
    if cfg!(unix) {
        File::open(path)
            .and_then(|directory| directory.sync_all())
            .map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn read_package(
    root: &Path,
    relative: &Path,
    expected_digest: &[u8],
) -> Result<(PackageManifest, String, Vec<u8>), CatalogError> {
    let directory = resolve_directory(root, relative)?;
    let metadata = read_sealed_manifest(&directory, expected_digest, read_member)?;
    read_v1_members(&directory, &metadata, read_member)
}

pub(crate) enum LoadedEvidencePackage {
    V1(PackageManifest, String, Vec<u8>),
    V2(PackageManifestV2, String, PathBuf),
}

impl LoadedEvidencePackage {
    pub(crate) fn owner(&self) -> (&WorkspaceId, &SourceRevision, &RepresentationId) {
        match self {
            Self::V1(manifest, ..) => (
                &manifest.workspace_id,
                &manifest.revision,
                &manifest.representation_id,
            ),
            Self::V2(manifest, ..) => (
                &manifest.workspace_id,
                &manifest.revision,
                &manifest.representation_id,
            ),
        }
    }
}

pub(crate) fn load_evidence_package(
    root: &Path,
    relative: &Path,
    expected_digest: &[u8],
    remaining: &mut u64,
) -> Result<LoadedEvidencePackage, CatalogError> {
    load_package_version(
        root,
        relative,
        expected_digest,
        remaining,
        read_v1_members_bounded,
    )
}

pub(crate) fn load_legacy_evidence_package(
    root: &Path,
    relative: &Path,
    expected_digest: &[u8],
    remaining: &mut u64,
) -> Result<LoadedEvidencePackage, CatalogError> {
    load_package_version(
        root,
        relative,
        expected_digest,
        remaining,
        |directory, metadata, _| read_v1_members(directory, metadata, read_member),
    )
}

fn load_package_version(
    root: &Path,
    relative: &Path,
    expected_digest: &[u8],
    remaining: &mut u64,
    read_v1: impl FnOnce(
        &Path,
        &[u8],
        &mut u64,
    ) -> Result<(PackageManifest, String, Vec<u8>), CatalogError>,
) -> Result<LoadedEvidencePackage, CatalogError> {
    #[derive(Deserialize)]
    struct Header {
        schema_version: u32,
    }

    let directory = resolve_directory(root, relative)?;
    let mut read = |directory: &Path, name: &str| {
        read_bounded_file(&directory.join(name), remaining).map_err(storage)
    };
    let metadata = read_sealed_manifest(&directory, expected_digest, &mut read)?;
    let header: Header = serde_json::from_slice(&metadata).map_err(storage)?;
    match header.schema_version {
        1 => {
            let (manifest, markdown, original) = read_v1(&directory, &metadata, remaining)?;
            Ok(LoadedEvidencePackage::V1(manifest, markdown, original))
        }
        2 => {
            let manifest: PackageManifestV2 = serde_json::from_slice(&metadata).map_err(storage)?;
            let markdown = String::from_utf8(read(&directory, MARKDOWN)?).map_err(storage)?;
            manifest.validate_layout(&markdown).map_err(storage)?;
            Ok(LoadedEvidencePackage::V2(manifest, markdown, directory))
        }
        _ => Err(invalid_package()),
    }
}

fn read_v1_members_bounded(
    directory: &Path,
    metadata: &[u8],
    remaining: &mut u64,
) -> Result<(PackageManifest, String, Vec<u8>), CatalogError> {
    read_v1_members(directory, metadata, |directory, name| {
        read_bounded_file(&directory.join(name), remaining).map_err(storage)
    })
}

fn read_sealed_manifest(
    directory: &Path,
    expected_digest: &[u8],
    mut read: impl FnMut(&Path, &str) -> Result<Vec<u8>, CatalogError>,
) -> Result<Vec<u8>, CatalogError> {
    let metadata = read(directory, MANIFEST)?;
    let digest = Sha256::digest(&metadata);
    if digest.as_slice() != expected_digest || read(directory, SEAL)? != digest.as_slice() {
        return Err(invalid_package());
    }
    Ok(metadata)
}

fn read_v1_members(
    directory: &Path,
    metadata: &[u8],
    mut read: impl FnMut(&Path, &str) -> Result<Vec<u8>, CatalogError>,
) -> Result<(PackageManifest, String, Vec<u8>), CatalogError> {
    let manifest: PackageManifest = serde_json::from_slice(metadata).map_err(storage)?;
    let original = read(directory, ORIGINAL)?;
    let markdown = String::from_utf8(read(directory, MARKDOWN)?).map_err(storage)?;
    if original.len() as u64 != manifest.revision.byte_len
        || Sha256::digest(&original).as_slice() != manifest.revision.sha256
        || Sha256::digest(markdown.as_bytes()).as_slice() != manifest.markdown_sha256
    {
        return Err(invalid_package());
    }
    match manifest.schema_version {
        1 => validate_v1_mapping(&manifest, &markdown, &original)?,
        _ => return Err(invalid_package()),
    }
    Ok((manifest, markdown, original))
}

fn read_bounded_file(path: &Path, remaining: &mut u64) -> Result<Vec<u8>, IntakeError> {
    if !fs::symlink_metadata(path)
        .map_err(IntakeError::Io)?
        .is_file()
    {
        return Err(IntakeError::InvalidInput(
            "invalid retained package member".into(),
        ));
    }
    let mut file = File::open(path).map_err(IntakeError::Io)?;
    let size = file.metadata().map_err(IntakeError::Io)?.len();
    let budget = remaining
        .checked_sub(size)
        .ok_or(IntakeError::LimitExceeded {
            resource: "citation bytes",
        })?;
    let length = usize::try_from(size).map_err(|_| IntakeError::LimitExceeded {
        resource: "citation bytes",
    })?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|error| IntakeError::Io(io::Error::other(error)))?;
    bytes.resize(length, 0);
    file.read_exact(&mut bytes).map_err(IntakeError::Io)?;
    if file.metadata().map_err(IntakeError::Io)?.len() != size {
        return Err(IntakeError::InvalidInput(
            "retained package member changed while reading".into(),
        ));
    }
    *remaining = budget;
    Ok(bytes)
}

fn validate_v1_mapping(
    manifest: &PackageManifest,
    markdown: &str,
    original: &[u8],
) -> Result<(), CatalogError> {
    let original = std::str::from_utf8(original).map_err(storage)?;
    let parts: HashSet<_> = manifest.parts.iter().map(|part| part.id).collect();
    if parts.len() != manifest.parts.len() {
        return Err(invalid_package());
    }
    let mut blocks: HashMap<BlockId, &PackageBlock> = HashMap::new();
    for block in &manifest.blocks {
        if !parts.contains(&block.part_id)
            || block.markdown.slice(markdown).is_none()
            || slice_source(original, block.source).is_none()
        {
            return Err(invalid_package());
        }
        if let Some(parent_id) = block.parent_id {
            let parent = blocks.get(&parent_id).ok_or_else(invalid_package)?;
            if parent.part_id != block.part_id
                || !contains_markdown(parent.markdown, block.markdown)
                || !contains_source(parent.source, block.source)
            {
                return Err(invalid_package());
            }
        }
        if blocks.insert(block.id, block).is_some() {
            return Err(invalid_package());
        }
    }
    let mut anchors = HashSet::new();
    for anchor in &manifest.anchors {
        let block = blocks.get(&anchor.block_id).ok_or_else(invalid_package)?;
        if !anchors.insert(anchor.id)
            || anchor.markdown.slice(markdown).is_none()
            || slice_source(original, anchor.source.span()).is_none()
            || !contains_markdown(block.markdown, anchor.markdown)
            || !contains_source(block.source, anchor.source.span())
        {
            return Err(invalid_package());
        }
        // V1 stores visible coordinates without the visible string. The
        // renderer verifies that string when sealing. The evidence reader
        // needs the stored Markdown and source coordinates.
        let mut previous_markdown = anchor.markdown.start();
        let mut previous_visible = 0;
        for run in &anchor.runs {
            let source = slice_source(original, run.source.span()).ok_or_else(invalid_package)?;
            let rendered = run.markdown.slice(markdown).ok_or_else(invalid_package)?;
            if run.visible.start() < previous_visible
                || run.visible.start() >= run.visible.end()
                || run.markdown.start() < previous_markdown
                || rendered.is_empty()
                || !contains_markdown(anchor.markdown, run.markdown)
                || !contains_source(anchor.source.span(), run.source.span())
                || (matches!(run.source, FragmentSource::Verbatim(_))
                    && (run.visible.end() - run.visible.start() != source.len() as u64
                        || (source.len() == rendered.len() && source != rendered)))
            {
                return Err(invalid_package());
            }
            previous_markdown = run.markdown.end();
            previous_visible = run.visible.end();
        }
    }
    Ok(())
}

fn contains_markdown(outer: MarkdownByteSpan, inner: MarkdownByteSpan) -> bool {
    outer.start() <= inner.start() && inner.end() <= outer.end()
}

fn contains_source(outer: SourceByteSpan, inner: SourceByteSpan) -> bool {
    outer.start() <= inner.start() && inner.end() <= outer.end()
}

fn slice_source(original: &str, span: SourceByteSpan) -> Option<&str> {
    original.get(usize::try_from(span.start()).ok()?..usize::try_from(span.end()).ok()?)
}

#[cfg(test)]
fn build(
    workspace_id: &WorkspaceId,
    revision: &SourceRevision,
    representation_id: &RepresentationId,
    original: &[u8],
    context: &ParseContext<'_>,
) -> Result<(PackageManifest, String), CatalogError> {
    let (manifest, rendered) =
        build_text(workspace_id, revision, representation_id, original, context)?;
    Ok((manifest, rendered.markdown))
}

fn build_text(
    workspace_id: &WorkspaceId,
    revision: &SourceRevision,
    representation_id: &RepresentationId,
    original: &[u8],
    context: &ParseContext<'_>,
) -> Result<(PackageManifest, render::RenderedText), CatalogError> {
    context.check_cancelled().map_err(storage)?;
    if original.len() as u64 > context.max_input_bytes
        || original.len() > context.max_buffered_text_bytes
    {
        return Err(storage(crate::IntakeError::LimitExceeded {
            resource: "package input bytes",
        }));
    }
    validate_original(revision, original)?;
    let mut input = original;
    let mut events = Vec::new();
    let outcome = dispatch_intake(
        &[&MarkdownAdapter, &PlainTextAdapter],
        revision,
        &mut input,
        context,
        &mut events,
    )
    .map_err(storage)?;
    let IntakeOutcome::Parsed { format, report } = outcome else {
        return Err(invalid_package());
    };
    let adapter_version = match format {
        SourceFormat::Markdown => "1+markdown-rs.1.0.0",
        SourceFormat::PlainText => "1",
        SourceFormat::Docx => return Err(invalid_package()),
    };
    let original_text = std::str::from_utf8(original).map_err(storage)?;
    let mut manifest = PackageManifest {
        schema_version: SCHEMA_VERSION,
        workspace_id: workspace_id.clone(),
        revision: revision.clone(),
        representation_id: representation_id.clone(),
        source_format: format,
        adapter_version: adapter_version.into(),
        renderer_version: RENDERER_VERSION.into(),
        options_sha256: Sha256::digest(b"{}").into(),
        markdown_sha256: [0; 32],
        report,
        parts: Vec::new(),
        blocks: Vec::new(),
        anchors: Vec::new(),
    };
    let rendered = render::render(&mut manifest, original_text, events)?;
    manifest.markdown_sha256 = Sha256::digest(rendered.markdown.as_bytes()).into();
    Ok((manifest, rendered))
}

fn validate_original(revision: &SourceRevision, original: &[u8]) -> Result<(), CatalogError> {
    if original.len() as u64 != revision.byte_len
        || Sha256::digest(original).as_slice() != revision.sha256
    {
        return Err(invalid_package());
    }
    Ok(())
}

impl crate::DocumentSink for Vec<IntakeEvent> {
    fn emit(&mut self, event: IntakeEvent) -> Result<(), crate::IntakeError> {
        self.push(event);
        Ok(())
    }
}

pub(crate) fn validate_citation_selection(
    manifest: &PackageManifest,
    markdown: &str,
    id: AnchorId,
    selection: MarkdownByteSpan,
) -> Result<(), CatalogError> {
    let anchor = manifest
        .anchors
        .iter()
        .find(|anchor| anchor.id == id)
        .ok_or(CatalogError::InvalidBinding)?;
    if selection.is_empty()
        || selection.slice(markdown).is_none()
        || !anchor.markdown.contains(selection)
        || !(anchor_has_opaque_region(anchor)
            || anchor
                .runs
                .iter()
                .any(|run| run.markdown.overlaps(selection)))
    {
        return Err(CatalogError::InvalidBinding);
    }
    Ok(())
}

fn anchor_has_opaque_region(anchor: &PackageAnchor) -> bool {
    anchor.runs.is_empty() && matches!(anchor.source, FragmentSource::Region(_))
}

pub(crate) fn select(
    manifest: &PackageManifest,
    markdown: &str,
    original: &[u8],
    id: AnchorId,
    selection: Option<MarkdownByteSpan>,
) -> Result<Vec<(FragmentSource, Vec<u8>)>, CatalogError> {
    v1_source_selections(manifest, markdown, id, selection, true)?
        .into_iter()
        .map(|(_, source)| Ok((source, slice_original(original, source)?.to_vec())))
        .collect()
}

fn v1_source_selections(
    manifest: &PackageManifest,
    markdown: &str,
    id: AnchorId,
    selection: Option<MarkdownByteSpan>,
    merge_across_gaps: bool,
) -> Result<Vec<(Vec<MarkdownByteSpan>, FragmentSource)>, CatalogError> {
    let anchor = manifest
        .anchors
        .iter()
        .find(|anchor| anchor.id == id)
        .ok_or_else(invalid_package)?;
    let mut fragments: Vec<(Vec<MarkdownByteSpan>, FragmentSource)> = Vec::new();
    if let Some(selection) = selection {
        if selection.slice(markdown).is_none() || !contains_markdown(anchor.markdown, selection) {
            return Err(invalid_package());
        }
        // V1 represents source-backed opaque markup (including a footnote
        // use) by a region anchor without selectable child runs.
        if !selection.is_empty() && anchor_has_opaque_region(anchor) {
            fragments.push((vec![selection], anchor.source));
        }
        for run in &anchor.runs {
            let start = selection.start().max(run.markdown.start());
            let end = selection.end().min(run.markdown.end());
            if start >= end {
                continue;
            }
            let mapped = match run.source {
                FragmentSource::Verbatim(span)
                    if run.markdown.end() - run.markdown.start() == span.end() - span.start() =>
                {
                    FragmentSource::Verbatim(source_span(
                        span.start() + (start - run.markdown.start()),
                        span.start() + (end - run.markdown.start()),
                        manifest.revision.byte_len,
                    )?)
                }
                other => other,
            };
            let selected = MarkdownByteSpan::from_ordered(start, end);
            if let Some((ranges, source)) = fragments.last_mut()
                && (merge_across_gaps || ranges.last().is_some_and(|range| range.end() == start))
            {
                if let (FragmentSource::Verbatim(previous), FragmentSource::Verbatim(next)) =
                    (*source, mapped)
                    && previous.end() == next.start()
                {
                    *source = FragmentSource::Verbatim(source_span(
                        previous.start(),
                        next.end(),
                        manifest.revision.byte_len,
                    )?);
                    ranges.push(selected);
                    continue;
                }
                if *source == mapped {
                    ranges.push(selected);
                    continue;
                }
            }
            fragments.push((vec![selected], mapped));
        }
    } else {
        fragments.push((vec![anchor.markdown], anchor.source));
    }
    Ok(fragments)
}

pub(crate) fn select_v1_rich(
    manifest: &PackageManifest,
    markdown: &str,
    original: &[u8],
    id: AnchorId,
    selection: Option<MarkdownByteSpan>,
    limits: &EvidenceReadLimits,
    remaining: u64,
) -> Result<CitationEvidence, CatalogError> {
    let extent = manifest
        .anchors
        .iter()
        .find(|anchor| anchor.id == id)
        .ok_or_else(invalid_package)?
        .markdown;
    let selection = selection.unwrap_or(extent);
    let selected = v1_source_selections(manifest, markdown, id, Some(selection), false)?;
    let mut output_bytes = 0_u64;
    let mut fragments = Vec::new();
    let mut gaps = Vec::new();
    let mut cursor = selection.start();
    let projected = std::str::from_utf8(original).map_err(storage)?;
    for (ranges, native) in selected {
        for range in &ranges {
            if cursor < range.start() {
                gaps.push(unmapped(cursor, range.start()));
            }
            cursor = range.end();
        }
        let bytes = slice_original(original, native)?;
        output_bytes = output_bytes
            .checked_add(bytes.len() as u64)
            .filter(|bytes| *bytes <= limits.max_output_bytes)
            .ok_or_else(|| evidence_limit("citation output bytes"))?;
        if output_bytes > remaining {
            return Err(evidence_limit("citation bytes"));
        }
        let precision = match native {
            FragmentSource::Verbatim(_) => EvidencePrecision::Exact,
            FragmentSource::Decoded(_) => EvidencePrecision::Decoded,
            FragmentSource::Region(_) => EvidencePrecision::Region,
        };
        let span = native.span();
        fragments.push(EvidenceFragment {
            markdown: ranges,
            location: NativeContainer {
                id: NativeContainerId(0),
                artifact: ArtifactId::Original,
                locator: NativeLocator {
                    scheme: "rustybrain/source-text".into(),
                    version: 1,
                    address: serde_json::Value::Null,
                },
            },
            text_bytes: Some(
                TextByteSpan::new(span.start(), span.end(), projected)
                    .ok_or_else(invalid_package)?,
            ),
            precision,
            payload: EvidencePayload {
                media_type: "text/plain; charset=utf-8".into(),
                bytes: bytes.to_vec(),
            },
        });
    }
    if cursor < selection.end() {
        gaps.push(unmapped(cursor, selection.end()));
    }
    Ok(CitationEvidence {
        selection: Some(selection),
        fragments,
        gaps,
    })
}

fn unmapped(start: u64, end: u64) -> EvidenceGap {
    EvidenceGap {
        markdown: MarkdownByteSpan::from_ordered(start, end),
        kind: EvidenceGapKind::Unmapped,
    }
}

fn slice_original(original: &[u8], source: FragmentSource) -> Result<&[u8], CatalogError> {
    let span = source.span();
    original
        .get(span.start() as usize..span.end() as usize)
        .ok_or_else(invalid_package)
}

fn evidence_limit(resource: &'static str) -> CatalogError {
    storage(IntakeError::LimitExceeded { resource })
}

fn read_member(directory: &Path, name: &str) -> Result<Vec<u8>, CatalogError> {
    let path = directory.join(name);
    if !fs::symlink_metadata(&path).map_err(storage)?.is_file() {
        return Err(invalid_package());
    }
    fs::read(path).map_err(storage)
}

pub(crate) fn scoped_package_path(
    root: &Path,
    workspace: &WorkspaceId,
    library: &LibraryId,
    relative: &Path,
) -> Result<PathBuf, CatalogError> {
    check_relative(relative)?;
    let mut scope = Sha256::new();
    scope.update((workspace.0.len() as u64).to_be_bytes());
    scope.update(workspace.0.as_bytes());
    scope.update(library.0.as_bytes());
    let relative: PathBuf = PathBuf::from(format!("{:x}", scope.finalize()))
        .join(relative.components().collect::<PathBuf>());
    if relative.to_str().is_none_or(|path| path.len() > 1024) {
        return Err(invalid_package());
    }

    let mut directory = root.to_owned();
    for component in relative.parent().ok_or_else(invalid_package)?.components() {
        directory.push(component);
        match fs::create_dir(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(storage(error)),
        }
        if !fs::symlink_metadata(&directory).map_err(storage)?.is_dir() {
            return Err(invalid_package());
        }
    }
    Ok(relative)
}

fn check_relative(relative: &Path) -> Result<(), CatalogError> {
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(invalid_package());
    }
    Ok(())
}

fn resolve_directory(root: &Path, relative: &Path) -> Result<PathBuf, CatalogError> {
    check_relative(relative)?;
    let directory = fs::canonicalize(root.join(relative)).map_err(storage)?;
    if directory == root || !directory.starts_with(root) || !directory.is_dir() {
        return Err(invalid_package());
    }
    Ok(directory)
}

fn source_span(start: u64, end: u64, limit: u64) -> Result<SourceByteSpan, CatalogError> {
    SourceByteSpan::new(start, end, limit).ok_or_else(invalid_package)
}

fn markdown_span(start: u64, end: u64, markdown: &str) -> Result<MarkdownByteSpan, CatalogError> {
    MarkdownByteSpan::new(start, end, markdown).ok_or_else(invalid_package)
}

fn visible_span(start: usize, end: usize, visible: &str) -> Result<VisibleByteSpan, CatalogError> {
    VisibleByteSpan::new(start as u64, end as u64, visible).ok_or_else(invalid_package)
}

fn invalid_package() -> CatalogError {
    storage(io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid sealed package or selection",
    ))
}

fn storage(error: impl Error + Send + Sync + 'static) -> CatalogError {
    CatalogError::Storage(Box::new(error))
}

#[cfg(test)]
mod tests;
