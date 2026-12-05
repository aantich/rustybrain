use std::collections::{HashMap, HashSet, hash_map::Entry};

use super::{
    BlockKind, BlockStart, DocumentSink, FragmentSource, InlineContent, InlineFragment,
    InlineMarkup, IntakeEvent, LinkTarget, ParseContext,
};
use crate::{BlockId, IntakeError, PartId, SourceByteSpan};

pub(super) struct ValidatingSink<'a> {
    output: &'a mut dyn DocumentSink,
    source_len: u64,
    context: &'a ParseContext<'a>,
    active_part: Option<PartId>,
    parts_seen: HashSet<PartId>,
    blocks_seen: HashSet<BlockId>,
    open_blocks: Vec<OpenBlock>,
    links: ReferenceIndex,
    footnotes: ReferenceIndex,
    farthest_closed_end: u64,
    failed: bool,
}

struct OpenBlock {
    id: BlockId,
    start: u64,
    required_end: u64,
    inline_regions: Vec<SourceByteSpan>,
}

#[derive(Default)]
struct ReferenceIndex {
    first_definitions: HashMap<String, (u64, BlockId)>,
    uses: HashMap<BlockId, String>,
}

impl ReferenceIndex {
    fn define(&mut self, identifier: &str, start: u64, id: BlockId) {
        match self.first_definitions.entry(identifier.to_owned()) {
            Entry::Vacant(entry) => {
                entry.insert((start, id));
            }
            Entry::Occupied(mut entry) if start < entry.get().0 => {
                entry.insert((start, id));
            }
            Entry::Occupied(_) => {}
        }
    }

    fn reference(&mut self, identifier: &str, definition: BlockId) -> Result<(), IntakeError> {
        if let Some(previous) = self.uses.get(&definition) {
            if previous != identifier {
                return Err(invalid_event(
                    "a definition ID has conflicting reference identifiers",
                ));
            }
        } else {
            self.uses.insert(definition, identifier.to_owned());
        }
        Ok(())
    }

    fn resolved(&self) -> bool {
        self.uses.iter().all(|(id, identifier)| {
            self.first_definitions
                .get(identifier)
                .is_some_and(|(_, first)| first == id)
        })
    }
}

impl<'a> ValidatingSink<'a> {
    pub(super) fn new(
        output: &'a mut dyn DocumentSink,
        source_len: u64,
        context: &'a ParseContext<'a>,
    ) -> Self {
        Self {
            output,
            source_len,
            context,
            active_part: None,
            parts_seen: HashSet::new(),
            blocks_seen: HashSet::new(),
            open_blocks: Vec::new(),
            links: ReferenceIndex::default(),
            footnotes: ReferenceIndex::default(),
            farthest_closed_end: 0,
            failed: false,
        }
    }

    pub(super) fn finish(&self, read_bytes: u64) -> Result<(), IntakeError> {
        if self.failed {
            return Err(invalid_event("adapter continued after a sink failure"));
        }
        if self.active_part.is_some() || !self.open_blocks.is_empty() {
            return Err(invalid_event("adapter returned with an open part or block"));
        }
        if self.farthest_closed_end > read_bytes {
            return Err(invalid_event(
                "block extends past the bytes read from the source",
            ));
        }
        if !self.links.resolved() || !self.footnotes.resolved() {
            return Err(invalid_event(
                "reference must resolve to the first matching definition of its kind",
            ));
        }
        Ok(())
    }

    fn validate(&mut self, event: &IntakeEvent) -> Result<(), IntakeError> {
        match event {
            IntakeEvent::StartPart(part) => {
                if self.active_part.is_some() {
                    return Err(invalid_event("a part is already active"));
                }
                if !self.parts_seen.insert(part.id) {
                    return Err(invalid_event("duplicate part ID"));
                }
                self.active_part = Some(part.id);
            }
            IntakeEvent::StartBlock(block) => self.start_block(block)?,
            IntakeEvent::Inline(fragment) => self.inline(fragment)?,
            IntakeEvent::EndBlock { id, source_end } => self.end_block(*id, *source_end)?,
            IntakeEvent::EndPart(id) => {
                if self.active_part != Some(*id) || !self.open_blocks.is_empty() {
                    return Err(invalid_event(
                        "part end must close the active part and all its blocks",
                    ));
                }
                self.active_part = None;
            }
        }
        Ok(())
    }

    fn start_block(&mut self, block: &BlockStart) -> Result<(), IntakeError> {
        if self.active_part != Some(block.part_id) {
            return Err(invalid_event("block must belong to the active part"));
        }
        let parent = self.open_blocks.last();
        if parent.is_some_and(|parent| !parent.inline_regions.is_empty()) {
            return Err(invalid_event("cannot start a block inside inline markup"));
        }
        if block.parent_id != parent.map(|parent| parent.id) {
            return Err(invalid_event(
                "block parent must be the innermost open block",
            ));
        }
        if block.source_start > self.source_len
            || parent.is_some_and(|parent| block.source_start < parent.start)
        {
            return Err(invalid_event("block starts outside its source or parent"));
        }
        if let BlockKind::Heading { level } = block.kind
            && !(1..=6).contains(&level)
        {
            return Err(invalid_event("heading level must be in 1..=6"));
        }
        if self.blocks_seen.len() as u64 >= self.context.max_blocks {
            return Err(IntakeError::LimitExceeded { resource: "blocks" });
        }
        if !self.blocks_seen.insert(block.id) {
            return Err(invalid_event("duplicate block ID"));
        }
        match &block.kind {
            BlockKind::LinkDefinition { identifier, .. } => {
                self.links.define(identifier, block.source_start, block.id);
            }
            BlockKind::FootnoteDefinition { identifier } => {
                self.footnotes
                    .define(identifier, block.source_start, block.id);
            }
            _ => {}
        }
        self.open_blocks.push(OpenBlock {
            id: block.id,
            start: block.source_start,
            required_end: block.source_start,
            inline_regions: Vec::new(),
        });
        Ok(())
    }

    fn inline(&mut self, fragment: &InlineFragment) -> Result<(), IntakeError> {
        let block = self
            .open_blocks
            .last_mut()
            .ok_or_else(|| invalid_event("inline content requires an open block"))?;
        let span = fragment.source.span();
        if span.start() < block.start || span.end() > self.source_len {
            return Err(invalid_event(
                "inline fragment lies outside its source or block",
            ));
        }
        if block
            .inline_regions
            .last()
            .is_some_and(|region| span.start() < region.start() || span.end() > region.end())
        {
            return Err(invalid_event(
                "inline fragment lies outside its enclosing markup",
            ));
        }

        let content_bytes = match &fragment.content {
            InlineContent::Text(text) | InlineContent::Code(text) => text.len(),
            InlineContent::SoftBreak | InlineContent::HardBreak => 1,
            InlineContent::OpaqueMarkdown(markdown) => {
                if !matches!(fragment.source, FragmentSource::Region(_)) {
                    return Err(invalid_event("opaque Markdown requires a region mapping"));
                }
                markdown.len()
            }
            InlineContent::Open(markup) => {
                if !matches!(fragment.source, FragmentSource::Region(_)) {
                    return Err(invalid_event("inline markup requires a region mapping"));
                }
                block.inline_regions.push(span);
                if let InlineMarkup::Link(LinkTarget::Reference {
                    identifier,
                    definition,
                })
                | InlineMarkup::Image(LinkTarget::Reference {
                    identifier,
                    definition,
                }) = markup
                {
                    self.links.reference(identifier, *definition)?;
                }
                0
            }
            InlineContent::Close => {
                if !matches!(fragment.source, FragmentSource::Region(_))
                    || block.inline_regions.pop() != Some(span)
                {
                    return Err(invalid_event(
                        "inline close must match the open markup region",
                    ));
                }
                0
            }
            InlineContent::FootnoteReference {
                identifier,
                definition,
            } => {
                self.footnotes.reference(identifier, *definition)?;
                identifier.len()
            }
        };
        if content_bytes > self.context.max_buffered_text_bytes {
            return Err(IntakeError::LimitExceeded {
                resource: "buffered text bytes",
            });
        }
        if matches!(fragment.source, FragmentSource::Verbatim(_))
            && span.end() - span.start() != content_bytes as u64
        {
            return Err(invalid_event(
                "verbatim fragment length must match its source span",
            ));
        }

        block.required_end = block.required_end.max(span.end());
        Ok(())
    }

    fn end_block(&mut self, id: BlockId, end: u64) -> Result<(), IntakeError> {
        let block = self
            .open_blocks
            .last()
            .filter(|block| block.id == id)
            .ok_or_else(|| invalid_event("block end must close the innermost open block"))?;
        if !block.inline_regions.is_empty() {
            return Err(invalid_event("cannot end a block with open inline markup"));
        }
        if SourceByteSpan::new(block.start, end, self.source_len).is_none()
            || end < block.required_end
        {
            return Err(invalid_event(
                "completed block span must enclose its children and fragments",
            ));
        }
        self.open_blocks.pop();
        self.farthest_closed_end = self.farthest_closed_end.max(end);
        if let Some(parent) = self.open_blocks.last_mut() {
            parent.required_end = parent.required_end.max(end);
        }
        Ok(())
    }
}

impl DocumentSink for ValidatingSink<'_> {
    fn emit(&mut self, event: IntakeEvent) -> Result<(), IntakeError> {
        if self.failed {
            return Err(invalid_event("adapter continued after a sink failure"));
        }
        let result = self
            .context
            .check_cancelled()
            .and_then(|()| self.validate(&event))
            .and_then(|()| self.output.emit(event));
        self.failed = result.is_err();
        result
    }
}

fn invalid_event(message: &str) -> IntakeError {
    IntakeError::InvalidInput(message.into())
}
