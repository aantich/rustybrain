mod render;

use crate::{
    AnchorId, BlockId, BlockKind, CatalogError, FragmentSource, IntakeEvent, IntakeOutcome,
    LibraryId, MarkdownAdapter, ParseContext, ParseReport, Part, PartId, PlainTextAdapter,
    RepresentationId, SourceByteSpan, SourceFormat, SourceRevision, VerifiedPackage, WorkspaceId,
    dispatch_intake,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fs::{self, File},
    io::{self, Write},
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
    let (manifest, markdown) = build(workspace_id, revision, representation_id, original, context)?;
    let metadata = serde_json::to_vec(&manifest).map_err(storage)?;
    let digest: [u8; 32] = Sha256::digest(&metadata).into();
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
        for (name, bytes) in [
            (ORIGINAL, original),
            (MARKDOWN, markdown.as_bytes()),
            (MANIFEST, &metadata),
            (SEAL, &digest),
        ] {
            let mut file = File::create(staging.path().join(name)).map_err(storage)?;
            file.write_all(bytes).map_err(storage)?;
            file.sync_all().map_err(storage)?;
        }
        sync_directory(staging.path())?;
        context.check_cancelled().map_err(storage)?;
        match fs::rename(staging.path(), &destination) {
            Ok(()) => sync_directory(&parent)?,
            Err(error) if !destination.exists() => return Err(storage(error)),
            Err(_) => {}
        }
    }

    // Reuse an identical sealed package if registration was interrupted.
    let (verified, _, _) = read_package(root, relative, &digest)?;
    Ok(VerifiedPackage::new(verified, relative.to_owned(), digest))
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
    let metadata = read_member(&directory, MANIFEST)?;
    let digest = Sha256::digest(&metadata);
    if digest.as_slice() != expected_digest || read_member(&directory, SEAL)? != digest.as_slice() {
        return Err(invalid_package());
    }
    let manifest: PackageManifest = serde_json::from_slice(&metadata).map_err(storage)?;
    let original = read_member(&directory, ORIGINAL)?;
    let markdown = String::from_utf8(read_member(&directory, MARKDOWN)?).map_err(storage)?;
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

fn build(
    workspace_id: &WorkspaceId,
    revision: &SourceRevision,
    representation_id: &RepresentationId,
    original: &[u8],
    context: &ParseContext<'_>,
) -> Result<(PackageManifest, String), CatalogError> {
    context.check_cancelled().map_err(storage)?;
    if original.len() as u64 > context.max_input_bytes
        || original.len() > context.max_buffered_text_bytes
    {
        return Err(storage(crate::IntakeError::LimitExceeded {
            resource: "package input bytes",
        }));
    }
    if original.len() as u64 != revision.byte_len
        || Sha256::digest(original).as_slice() != revision.sha256
    {
        return Err(invalid_package());
    }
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
    let markdown = render::render(&mut manifest, original_text, events)?;
    manifest.markdown_sha256 = Sha256::digest(markdown.as_bytes()).into();
    Ok((manifest, markdown))
}

impl crate::DocumentSink for Vec<IntakeEvent> {
    fn emit(&mut self, event: IntakeEvent) -> Result<(), crate::IntakeError> {
        self.push(event);
        Ok(())
    }
}

pub(crate) fn select(
    manifest: &PackageManifest,
    markdown: &str,
    original: &[u8],
    id: AnchorId,
    selection: Option<MarkdownByteSpan>,
) -> Result<Vec<(FragmentSource, Vec<u8>)>, CatalogError> {
    let anchor = manifest
        .anchors
        .iter()
        .find(|anchor| anchor.id == id)
        .ok_or_else(invalid_package)?;
    let mut fragments: Vec<FragmentSource> = Vec::new();
    if let Some(selection) = selection {
        if selection.slice(markdown).is_none() || !contains_markdown(anchor.markdown, selection) {
            return Err(invalid_package());
        }
        // V1 represents source-backed opaque markup (including a footnote
        // use) by a region anchor without selectable child runs.
        if selection.start() < selection.end()
            && anchor.runs.is_empty()
            && matches!(anchor.source, FragmentSource::Region(_))
        {
            fragments.push(anchor.source);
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
            if let Some(FragmentSource::Verbatim(previous)) = fragments.last_mut()
                && let FragmentSource::Verbatim(next) = mapped
                && previous.end() == next.start()
            {
                *previous = source_span(previous.start(), next.end(), manifest.revision.byte_len)?;
            } else if fragments.last() != Some(&mapped) {
                fragments.push(mapped);
            }
        }
    } else {
        fragments.push(anchor.source);
    }

    fragments
        .into_iter()
        .map(|source| {
            let span = source.span();
            let bytes = original
                .get(span.start() as usize..span.end() as usize)
                .ok_or_else(invalid_package)?;
            Ok((source, bytes.to_vec()))
        })
        .collect()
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
