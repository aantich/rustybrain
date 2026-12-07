use super::{invalid, selection};
use crate::{
    AnchorId, ArtifactId, CatalogError, CitationEvidence, CitationEvidenceError, EvidenceFragment,
    EvidenceOperation, EvidencePayload, EvidenceReadLimits, IntakeError, MarkdownByteSpan,
    NativeContainer, NativeContainerId, NativeEvidenceResolver, PackageManifestV2, TextByteSpan,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, hash_map::Entry},
    fs, io,
    path::Path,
    sync::Arc,
};

pub(crate) const SOURCE_TEXT_SCHEME: &str = "rustybrain/source-text";

#[derive(Clone, Default)]
pub(crate) struct NativeResolvers {
    schemes: HashMap<&'static str, HashMap<u32, Arc<dyn NativeEvidenceResolver>>>,
}

impl NativeResolvers {
    pub(crate) fn register(
        &mut self,
        resolver: Arc<dyn NativeEvidenceResolver>,
    ) -> Result<(), IntakeError> {
        let scheme = resolver.scheme();
        let version = resolver.version();
        match self.schemes.entry(scheme).or_default().entry(version) {
            Entry::Vacant(slot) => {
                slot.insert(resolver);
                Ok(())
            }
            Entry::Occupied(_) => Err(IntakeError::InvalidInput(format!(
                "duplicate evidence resolver {scheme} version {version}"
            ))),
        }
    }

    fn get(
        &self,
        container: &NativeContainer,
    ) -> Result<&dyn NativeEvidenceResolver, CitationEvidenceError> {
        let locator = &container.locator;
        self.schemes
            .get(locator.scheme.as_str())
            .and_then(|versions| versions.get(&locator.version))
            .map(Arc::as_ref)
            .ok_or_else(|| CitationEvidenceError::UnsupportedLocator {
                scheme: locator.scheme.clone(),
                version: locator.version,
            })
    }
}

pub(crate) struct SourceTextResolver;

impl NativeEvidenceResolver for SourceTextResolver {
    fn scheme(&self) -> &'static str {
        SOURCE_TEXT_SCHEME
    }
    fn version(&self) -> u32 {
        1
    }

    fn validate(&self, container: &NativeContainer) -> Result<(), IntakeError> {
        if !container.locator.address.is_null() {
            return Err(invalid("invalid retained text address"));
        }
        Ok(())
    }

    fn resolve(
        &self,
        container: &NativeContainer,
        requests: &[Option<TextByteSpan>],
        operation: &mut dyn EvidenceOperation,
    ) -> Result<(), IntakeError> {
        let bytes = operation.read_verified(&container.artifact)?;
        let source =
            std::str::from_utf8(&bytes).map_err(|_| invalid("retained text is not UTF-8"))?;
        for (index, requested) in requests.iter().enumerate() {
            let excerpt = match requested {
                Some(span) => span
                    .slice(source)
                    .ok_or_else(|| invalid("invalid retained text span"))?,
                None => source,
            };
            operation.write_payload_chunk(index, excerpt.as_bytes())?;
            operation.finish_payload(index, "text/plain; charset=utf-8")?;
        }
        Ok(())
    }
}

pub(crate) fn resolve_native(
    directory: &Path,
    manifest: &PackageManifestV2,
    markdown: &str,
    id: AnchorId,
    selected: Option<MarkdownByteSpan>,
    limits: EvidenceReadLimits,
    resolvers: &NativeResolvers,
) -> Result<CitationEvidence, CitationEvidenceError> {
    let plan = selection::plan(manifest, markdown, id, selected)?;
    let containers: HashMap<_, _> = manifest
        .containers
        .iter()
        .map(|item| (item.id, item))
        .collect();
    let mut batch_by_id = HashMap::new();
    let mut batches: Vec<(NativeContainerId, Vec<usize>)> = Vec::new();
    for (index, fragment) in plan.fragments.iter().enumerate() {
        let batch = *batch_by_id.entry(fragment.container).or_insert_with(|| {
            let at = batches.len();
            batches.push((fragment.container, Vec::new()));
            at
        });
        batches[batch].1.push(index);
    }
    let mut lookup = Lookup {
        directory,
        manifest,
        remaining: limits.max_total_bytes,
        output: limits.max_output_bytes,
        max_buffered_text: limits.max_buffered_text_bytes,
        cached: HashMap::new(),
        failure: None,
    };
    let mut staged = vec![None; plan.fragments.len()];
    for (id, indices) in batches {
        let container = containers.get(&id).ok_or(CatalogError::InvalidBinding)?;
        let resolver = resolvers.get(container)?;
        resolver.validate(container).map_err(storage)?;
        let requests: Vec<_> = indices
            .iter()
            .map(|&index| plan.fragments[index].bytes)
            .collect();
        let mut batch = Batch {
            lookup: &mut lookup,
            slots: indices.iter().map(|_| (Vec::new(), None)).collect(),
        };
        let outcome = resolver.resolve(container, &requests, &mut batch);
        let payloads = batch.complete(outcome).map_err(storage)?;
        for (index, payload) in indices.into_iter().zip(payloads) {
            if plan.fragments[index].is_text_mapping()
                && !matches_markdown(&payload.bytes, &plan.fragments[index].markdown, markdown)
            {
                return Err(storage(invalid(
                    "resolved text does not match its sealed byte mapping",
                ))
                .into());
            }
            staged[index] = Some(payload);
        }
    }
    let fragments = plan
        .fragments
        .into_iter()
        .zip(staged)
        .map(|(fragment, payload)| {
            Ok(EvidenceFragment {
                markdown: fragment.markdown,
                location: (*containers
                    .get(&fragment.container)
                    .ok_or(CatalogError::InvalidBinding)?)
                .clone(),
                text_bytes: fragment.bytes,
                precision: fragment.precision,
                payload: payload
                    .ok_or_else(|| storage(invalid("resolver did not stage its payload")))?,
            })
        })
        .collect::<Result<_, CatalogError>>()?;
    Ok(CitationEvidence {
        selection: plan.markdown,
        fragments,
        gaps: plan.gaps,
    })
}

fn matches_markdown(mut bytes: &[u8], ranges: &[MarkdownByteSpan], markdown: &str) -> bool {
    for range in ranges {
        let Some(part) = range.slice(markdown) else {
            return false;
        };
        let Some(remaining) = bytes.strip_prefix(part.as_bytes()) else {
            return false;
        };
        bytes = remaining;
    }
    bytes.is_empty()
}

struct Lookup<'a> {
    directory: &'a Path,
    manifest: &'a PackageManifestV2,
    remaining: u64,
    output: u64,
    max_buffered_text: usize,
    cached: HashMap<ArtifactId, Arc<[u8]>>,
    failure: Option<Arc<IntakeError>>,
}

impl Lookup<'_> {
    fn verified(&mut self, id: ArtifactId) -> Result<Arc<[u8]>, IntakeError> {
        if let Some(bytes) = self.cached.get(&id) {
            return Ok(Arc::clone(bytes));
        }
        let (path, length, hash) = match id {
            ArtifactId::Original => (
                self.directory.join(super::super::ORIGINAL),
                self.manifest.revision.byte_len,
                self.manifest.revision.sha256,
            ),
            ArtifactId::Member(slot) => {
                let metadata = self
                    .manifest
                    .artifacts
                    .iter()
                    .find(|artifact| artifact.id == id)
                    .ok_or_else(|| invalid("resolver requested an unlisted artifact"))?;
                let artifacts = self.directory.join("artifacts");
                if !fs::symlink_metadata(&artifacts)
                    .map_err(IntakeError::Io)?
                    .is_dir()
                {
                    return Err(invalid("invalid retained artifact directory"));
                }
                (
                    artifacts.join(format!("{slot}.bin")),
                    metadata.byte_len,
                    metadata.sha256,
                )
            }
        };
        let bytes = super::super::read_bounded_file(&path, &mut self.remaining)?;
        if bytes.len() as u64 != length || Sha256::digest(&bytes).as_slice() != hash {
            return Err(invalid("retained artifact integrity check failed"));
        }
        let bytes: Arc<[u8]> = bytes.into();
        self.cached.insert(id, Arc::clone(&bytes));
        Ok(bytes)
    }
}

struct Batch<'a, 'b> {
    lookup: &'a mut Lookup<'b>,
    slots: Vec<(Vec<u8>, Option<String>)>,
}

impl Batch<'_, '_> {
    fn perform<T>(
        &mut self,
        action: impl FnOnce(&mut Self) -> Result<T, IntakeError>,
    ) -> Result<T, IntakeError> {
        if let Some(first) = &self.lookup.failure {
            return Err(IntakeError::Sink(Box::new(Arc::clone(first))));
        }
        match action(self) {
            Ok(value) => Ok(value),
            Err(error) => {
                let error = Arc::new(error);
                self.lookup.failure = Some(Arc::clone(&error));
                Err(IntakeError::Sink(Box::new(error)))
            }
        }
    }

    fn complete(
        self,
        outcome: Result<(), IntakeError>,
    ) -> Result<Vec<EvidencePayload>, IntakeError> {
        if let Some(first) = self.lookup.failure.take() {
            drop(outcome);
            return Err(
                Arc::try_unwrap(first).unwrap_or_else(|first| IntakeError::Sink(Box::new(first)))
            );
        }
        outcome?;
        self.slots
            .into_iter()
            .map(|(bytes, media_type)| {
                Ok(EvidencePayload {
                    bytes,
                    media_type: media_type
                        .ok_or_else(|| invalid("resolver failed to complete a payload"))?,
                })
            })
            .collect()
    }
}

impl EvidenceOperation for Batch<'_, '_> {
    fn read_verified(&mut self, id: &ArtifactId) -> Result<Arc<[u8]>, IntakeError> {
        self.perform(|batch| batch.lookup.verified(*id))
    }

    fn remaining_bytes(&self) -> u64 {
        if self.lookup.failure.is_some() {
            0
        } else {
            self.lookup.remaining
        }
    }

    fn max_buffered_text_bytes(&self) -> usize {
        self.lookup.max_buffered_text
    }

    fn charge_expanded(&mut self, bytes: u64) -> Result<(), IntakeError> {
        self.perform(|batch| {
            batch.lookup.remaining = subtract(batch.lookup.remaining, bytes, "citation bytes")?;
            Ok(())
        })
    }

    fn write_payload_chunk(
        &mut self,
        request_index: usize,
        bytes: &[u8],
    ) -> Result<(), IntakeError> {
        self.perform(|batch| {
            let (buffer, completed) = batch
                .slots
                .get_mut(request_index)
                .ok_or_else(|| invalid("payload request index is outside the batch"))?;
            if completed.is_some() {
                return Err(invalid("payload write after completion"));
            }
            let size = bytes.len() as u64;
            let remaining = subtract(batch.lookup.remaining, size, "citation bytes")?;
            let output = subtract(batch.lookup.output, size, "citation output bytes")?;
            buffer
                .try_reserve_exact(bytes.len())
                .map_err(|error| IntakeError::Io(io::Error::other(error)))?;
            buffer.extend_from_slice(bytes);
            batch.lookup.remaining = remaining;
            batch.lookup.output = output;
            Ok(())
        })
    }

    fn finish_payload(
        &mut self,
        request_index: usize,
        media_type: &str,
    ) -> Result<(), IntakeError> {
        self.perform(|batch| {
            let (_, completed) = batch
                .slots
                .get_mut(request_index)
                .ok_or_else(|| invalid("payload request index is outside the batch"))?;
            if completed.is_some() {
                return Err(invalid("duplicate payload completion"));
            }
            *completed = Some(media_type.to_owned());
            Ok(())
        })
    }
}

fn subtract(remaining: u64, spent: u64, resource: &'static str) -> Result<u64, IntakeError> {
    remaining
        .checked_sub(spent)
        .ok_or(IntakeError::LimitExceeded { resource })
}

fn storage(error: IntakeError) -> CatalogError {
    CatalogError::Storage(Box::new(error))
}
