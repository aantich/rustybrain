mod evidence;

use std::{collections::HashMap, io::Read};

use markdown::{ParseOptions, mdast::Node, to_mdast};

use crate::{
    BlockId, BlockKind, BlockStart, Coverage, DocumentAdapter, DocumentSink, FragmentSource,
    InlineContent, InlineFragment, InlineMarkup, IntakeError, IntakeEvent, LinkTarget,
    ParseContext, ParseReport, ParseStatus, Part, PartId, SourceByteSpan, SourceFormat,
    SourceProbe, SourceRevision, TableAlignment,
    intake::{hinted_format, read_utf8_source},
};

// The parser builds a complete syntax tree. Keep this independent of the
// caller's byte budgets until larger inputs have been qualified.
const MAX_TREE_INPUT_BYTES: u64 = 64 * 1024;
const MAX_CONTAINER_PREFIXES: usize = 1024;
const PART: PartId = PartId(0);

/// Stateless UTF-8 adapter for CommonMark and GitHub Flavored Markdown,
/// including GitHub-style footnotes. Inputs are currently capped at 64 KiB
/// before parsing, in addition to the caller's budgets.
#[derive(Clone, Copy, Debug, Default)]
pub struct MarkdownAdapter;

impl DocumentAdapter for MarkdownAdapter {
    fn probe(&self, source: &SourceProbe<'_>) -> Option<SourceFormat> {
        hinted_format(source).filter(|format| *format == SourceFormat::Markdown)
    }

    fn parse(
        &self,
        revision: &SourceRevision,
        input: &mut dyn Read,
        context: &ParseContext<'_>,
        output: &mut dyn DocumentSink,
    ) -> Result<ParseReport, IntakeError> {
        let source = read_utf8_source(
            revision,
            input,
            context,
            Some((MAX_TREE_INPUT_BYTES, "Markdown tree input bytes")),
        )?;
        check_container_prefixes(&source, context)?;
        let mut tree = to_mdast(&source, &ParseOptions::gfm())
            .map_err(|error| IntakeError::InvalidInput(error.to_string()))?;
        let result = emit_document(&tree, &source, context, output);
        // Deeply nested input should not recurse when the tree is dropped,
        // including after cancellation or a sink failure.
        let mut pending = tree.children_mut().map(std::mem::take).unwrap_or_default();
        while let Some(mut node) = pending.pop() {
            if let Some(children) = node.children_mut() {
                pending.append(children);
            }
        }
        result
    }
}

fn check_container_prefixes(source: &str, context: &ParseContext<'_>) -> Result<(), IntakeError> {
    // The parser has no nesting limit. Many container markers on one line
    // make it revisit the prefix for every nested block. Count potential
    // markers conservatively before passing the source to the parser.
    for mut line in source.split(['\r', '\n']) {
        context.check_cancelled()?;
        let mut prefixes = 0;
        while let Some(after) = after_container_prefix(line.trim_start_matches([' ', '\t'])) {
            prefixes += 1;
            if prefixes > MAX_CONTAINER_PREFIXES {
                return Err(IntakeError::LimitExceeded {
                    resource: "Markdown container prefixes per line",
                });
            }
            line = after;
        }
    }
    Ok(())
}

fn after_container_prefix(line: &str) -> Option<&str> {
    if let Some(after) = line.strip_prefix('>') {
        return Some(after);
    }
    let after = if let Some(after) = line.strip_prefix(['-', '+', '*']) {
        after
    } else {
        let digits = line.bytes().take(10).take_while(u8::is_ascii_digit).count();
        if !(1..=9).contains(&digits) {
            return None;
        }
        line[digits..].strip_prefix(['.', ')'])?
    };
    (after.is_empty() || after.starts_with([' ', '\t'])).then_some(after)
}

fn emit_document(
    tree: &Node,
    source: &str,
    context: &ParseContext<'_>,
    output: &mut dyn DocumentSink,
) -> Result<ParseReport, IntakeError> {
    let Node::Root(root) = tree else {
        return Err(invalid("expected a Markdown document root"));
    };

    // Reserve definition IDs before emitting so references can point forward.
    // The indexes store the first definition while the ID map retains duplicates.
    let mut definitions = Definitions::default();
    let mut pending: Vec<_> = root.children.iter().rev().collect();
    let mut block_count = 0;
    while let Some(node) = pending.pop() {
        context.check_cancelled()?;
        block_count += 1;
        if block_count > context.max_blocks {
            return Err(IntakeError::LimitExceeded { resource: "blocks" });
        }
        let id = BlockId(definitions.ids.len() as u64 + 1);
        match node {
            Node::Definition(definition) => {
                definitions
                    .links
                    .entry(&definition.identifier)
                    .or_insert(id);
                definitions.ids.insert(node_span(node, source)?.start(), id);
            }
            Node::FootnoteDefinition(definition) => {
                definitions
                    .footnotes
                    .entry(&definition.identifier)
                    .or_insert(id);
                definitions.ids.insert(node_span(node, source)?.start(), id);
            }
            _ => {}
        }
        pending.extend(block_children(node).iter().rev());
    }

    let next_id = definitions.ids.len() as u64 + 1;
    let mut emitter = Emitter {
        output,
        context,
        source,
        definitions,
        next_id,
    };
    emitter.emit(IntakeEvent::StartPart(Part {
        id: PART,
        label: None,
    }))?;
    let mut pending = Vec::new();
    emitter.push_blocks(&mut pending, &root.children, None, false);
    while let Some(action) = pending.pop() {
        match action {
            Action::Block {
                node,
                parent,
                table_head,
            } => {
                emitter.block(node, parent, table_head, &mut pending)?;
            }
            Action::Inline(node) => emitter.inline(node, &mut pending)?,
            Action::EndBlock { id, source_end } => {
                emitter.emit(IntakeEvent::EndBlock { id, source_end })?;
            }
            Action::CloseInline(span) => {
                emitter.fragment(InlineContent::Close, FragmentSource::Region(span))?;
            }
        }
    }
    emitter.emit(IntakeEvent::EndPart(PART))?;

    Ok(ParseReport {
        status: ParseStatus::Complete,
        coverage: Coverage::FullyInspected,
        diagnostics: Vec::new(),
        omitted_diagnostics: 0,
    })
}

#[derive(Default)]
struct Definitions<'a> {
    ids: HashMap<u64, BlockId>,
    links: HashMap<&'a str, BlockId>,
    footnotes: HashMap<&'a str, BlockId>,
}

enum Action<'a> {
    Block {
        node: &'a Node,
        parent: Option<BlockId>,
        table_head: bool,
    },
    Inline(&'a Node),
    EndBlock {
        id: BlockId,
        source_end: u64,
    },
    CloseInline(SourceByteSpan),
}

struct Emitter<'a, 'context> {
    output: &'a mut dyn DocumentSink,
    context: &'context ParseContext<'context>,
    source: &'a str,
    definitions: Definitions<'a>,
    next_id: u64,
}

impl<'a> Emitter<'a, '_> {
    fn emit(&mut self, event: IntakeEvent) -> Result<(), IntakeError> {
        self.context.check_cancelled()?;
        self.output.emit(event)
    }

    fn fragment(
        &mut self,
        content: InlineContent,
        source: FragmentSource,
    ) -> Result<(), IntakeError> {
        self.emit(IntakeEvent::Inline(InlineFragment { content, source }))
    }

    fn push_blocks(
        &self,
        pending: &mut Vec<Action<'a>>,
        nodes: &'a [Node],
        parent: Option<BlockId>,
        table_rows: bool,
    ) {
        pending.extend(
            nodes
                .iter()
                .enumerate()
                .rev()
                .map(|(index, node)| Action::Block {
                    node,
                    parent,
                    table_head: table_rows && index == 0,
                }),
        );
    }

    fn block(
        &mut self,
        node: &'a Node,
        parent: Option<BlockId>,
        table_head: bool,
        pending: &mut Vec<Action<'a>>,
    ) -> Result<(), IntakeError> {
        let span = node_span(node, self.source)?;
        let kind = match node {
            Node::Paragraph(_) => BlockKind::Paragraph,
            Node::Heading(heading) => BlockKind::Heading {
                level: heading.depth,
            },
            Node::Blockquote(_) => BlockKind::Quote,
            Node::List(list) => BlockKind::List {
                start: list.start.map(u64::from),
                tight: !list.spread
                    && !list
                        .children
                        .iter()
                        .any(|item| matches!(item, Node::ListItem(item) if item.spread)),
            },
            Node::ListItem(item) => BlockKind::ListItem {
                checked: item.checked,
            },
            Node::Code(code) => BlockKind::Code {
                language: code.lang.clone(),
                meta: code.meta.clone(),
            },
            Node::Table(table) => BlockKind::Table {
                alignments: table
                    .align
                    .iter()
                    .map(|alignment| {
                        use markdown::mdast::AlignKind;
                        match alignment {
                            AlignKind::None => TableAlignment::Unspecified,
                            AlignKind::Left => TableAlignment::Left,
                            AlignKind::Center => TableAlignment::Center,
                            AlignKind::Right => TableAlignment::Right,
                        }
                    })
                    .collect(),
            },
            Node::TableRow(_) if table_head => BlockKind::TableHead,
            Node::TableRow(_) => BlockKind::TableRow,
            Node::TableCell(_) => BlockKind::TableCell,
            Node::ThematicBreak(_) => BlockKind::ThematicBreak,
            Node::Html(_) => BlockKind::RawMarkup,
            Node::Definition(definition) => BlockKind::LinkDefinition {
                identifier: definition.identifier.clone(),
                destination: definition.url.clone(),
                title: definition.title.clone(),
            },
            Node::FootnoteDefinition(definition) => BlockKind::FootnoteDefinition {
                identifier: definition.identifier.clone(),
            },
            _ => return Err(invalid("unexpected Markdown block node")),
        };
        let id = if matches!(node, Node::Definition(_) | Node::FootnoteDefinition(_)) {
            self.definitions.ids[&span.start()]
        } else {
            let id = BlockId(self.next_id);
            self.next_id += 1;
            id
        };
        self.emit(IntakeEvent::StartBlock(BlockStart {
            id,
            part_id: PART,
            parent_id: parent,
            kind,
            source_start: span.start(),
        }))?;
        pending.push(Action::EndBlock {
            id,
            source_end: span.end(),
        });

        match node {
            Node::Paragraph(_) | Node::Heading(_) | Node::TableCell(_) => {
                pending.extend(children(node).iter().rev().map(Action::Inline));
            }
            Node::Code(code) => self.code(&code.value, span)?,
            Node::Html(html) => self.opaque(&html.value, span)?,
            _ => self.push_blocks(
                pending,
                block_children(node),
                Some(id),
                matches!(node, Node::Table(_)),
            ),
        }
        Ok(())
    }

    fn inline(&mut self, node: &'a Node, pending: &mut Vec<Action<'a>>) -> Result<(), IntakeError> {
        let span = node_span(node, self.source)?;
        let (markup, alt) = match node {
            Node::Text(text) => return self.text(&text.value, span),
            Node::InlineCode(code) => return self.code(&code.value, span),
            Node::Break(_) => {
                return self.fragment(InlineContent::HardBreak, FragmentSource::Decoded(span));
            }
            Node::Html(html) => return self.opaque(&html.value, span),
            Node::Emphasis(_) => (InlineMarkup::Emphasis, None),
            Node::Strong(_) => (InlineMarkup::Strong, None),
            Node::Delete(_) => (InlineMarkup::Strikethrough, None),
            Node::Link(link) => (
                InlineMarkup::Link(inline_target(&link.url, &link.title)),
                None,
            ),
            Node::Image(image) => (
                InlineMarkup::Image(inline_target(&image.url, &image.title)),
                Some(image.alt.as_str()),
            ),
            Node::LinkReference(link) => {
                let Some(target) = self.link_reference(&link.identifier) else {
                    return self.text(raw(self.source, span), span);
                };
                (InlineMarkup::Link(target), None)
            }
            Node::ImageReference(image) => {
                let Some(target) = self.link_reference(&image.identifier) else {
                    return self.text(raw(self.source, span), span);
                };
                (InlineMarkup::Image(target), Some(image.alt.as_str()))
            }
            Node::FootnoteReference(note) => {
                let Some(&definition) = self.definitions.footnotes.get(note.identifier.as_str())
                else {
                    return self.text(raw(self.source, span), span);
                };
                return self.fragment(
                    InlineContent::FootnoteReference {
                        identifier: note.identifier.clone(),
                        definition,
                    },
                    FragmentSource::Region(span),
                );
            }
            _ => return Err(invalid("unexpected Markdown inline node")),
        };

        self.fragment(InlineContent::Open(markup), FragmentSource::Region(span))?;
        pending.push(Action::CloseInline(span));
        if let Some(alt) = alt {
            self.alt_text(alt, span)?;
        } else {
            pending.extend(children(node).iter().rev().map(Action::Inline));
        }
        Ok(())
    }

    fn link_reference(&self, identifier: &str) -> Option<LinkTarget> {
        Some(LinkTarget::Reference {
            identifier: identifier.to_owned(),
            definition: *self.definitions.links.get(identifier)?,
        })
    }

    fn code(&mut self, value: &str, span: SourceByteSpan) -> Result<(), IntakeError> {
        self.fragment(
            InlineContent::Code(value.to_owned()),
            FragmentSource::Region(span),
        )
    }

    fn opaque(&mut self, value: &str, span: SourceByteSpan) -> Result<(), IntakeError> {
        self.fragment(
            InlineContent::OpaqueMarkdown(value.to_owned()),
            FragmentSource::Region(span),
        )
    }
}

fn inline_target(url: &str, title: &Option<String>) -> LinkTarget {
    LinkTarget::Inline {
        destination: url.to_owned(),
        title: title.clone(),
    }
}

fn block_children(node: &Node) -> &[Node] {
    match node {
        Node::Blockquote(_)
        | Node::List(_)
        | Node::ListItem(_)
        | Node::Table(_)
        | Node::TableRow(_)
        | Node::FootnoteDefinition(_) => children(node),
        _ => &[],
    }
}

fn children(node: &Node) -> &[Node] {
    node.children().map_or(&[], Vec::as_slice)
}

fn node_span(node: &Node, source: &str) -> Result<SourceByteSpan, IntakeError> {
    let position = node
        .position()
        .ok_or_else(|| invalid("Markdown node has no source position"))?;
    let start = position.start.offset;
    let end = position.end.offset;
    if source.get(start..end).is_none() {
        return Err(invalid(
            "Markdown node position lies outside the UTF-8 source",
        ));
    }
    Ok(byte_span(start, end, source))
}

fn byte_span(start: usize, end: usize, source: &str) -> SourceByteSpan {
    SourceByteSpan::new(start as u64, end as u64, source.len() as u64)
        .expect("byte range derived from the source")
}

fn raw(source: &str, span: SourceByteSpan) -> &str {
    &source[span.start() as usize..span.end() as usize]
}

fn invalid(message: &str) -> IntakeError {
    IntakeError::InvalidInput(message.into())
}
