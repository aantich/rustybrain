mod paragraph;
mod text_budget;

use super::*;
use std::{
    collections::HashMap,
    io::{self, BufReader, Cursor, Read},
};
use text_budget::BoundText;
use xml::{
    attribute::OwnedAttribute,
    name::OwnedName,
    reader::{ErrorKind, EventReader, ParserConfig, XmlEvent},
};
use zip::{ZipArchive, read::ZipFile, result::ZipError};

const WORD: &[&str] = &[
    "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
    "http://purl.oclc.org/ooxml/wordprocessingml/main",
];
const RELATIONSHIPS: &[&str] = &["http://schemas.openxmlformats.org/package/2006/relationships"];
const XML: &[&str] = &["http://www.w3.org/XML/1998/namespace"];
const OFFICE_RELATIONSHIPS: &[&str] = &[
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/",
    "http://purl.oclc.org/ooxml/officeDocument/relationships/",
];
const EXPANDED_LIMIT: &str = "DOCX expanded XML bytes";

#[derive(Default)]
struct Style {
    parent: Option<String>,
    outline: Option<u8>,
}

type Styles = HashMap<String, Style>;
type XmlReader<R> = EventReader<BoundText<R>>;
type PartReader<'a, 'data> = XmlReader<BufReader<Expanded<'a, ZipFile<'a, Cursor<&'data [u8]>>>>>;

struct Expanded<'a, R> {
    reader: R,
    remaining: &'a mut u64,
}

impl<R: Read> Read for Expanded<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if *self.remaining == 0 {
            // Probe EOF without delivering an XML byte past the budget.
            if self.reader.read(&mut [0])? == 0 {
                return Ok(0);
            }
            return Err(io::Error::other(IntakeError::LimitExceeded {
                resource: EXPANDED_LIMIT,
            }));
        }
        let limit = (*self.remaining).min(buffer.len() as u64) as usize;
        let read = self.reader.read(&mut buffer[..limit])?;
        *self.remaining -= read as u64;
        Ok(read)
    }
}

pub(super) fn project(
    original: &[u8],
    context: &ParseContext<'_>,
    limits: &DocxLimits,
    locator: Option<&DocxTextLocator>,
    expanded: &mut u64,
) -> Result<DocxProjection, IntakeError> {
    context.check_cancelled()?;
    if original.len() as u64 > context.max_input_bytes {
        return Err(IntakeError::LimitExceeded {
            resource: "input bytes",
        });
    }
    let mut archive = ZipArchive::new(Cursor::new(original)).map_err(zip_error)?;
    let part_name = relationship(
        &mut archive,
        "_rels/.rels",
        "/",
        "officeDocument",
        expanded,
        context,
    )?
    .ok_or_else(|| invalid("DOCX main document relationship is missing"))?;
    if locator.is_some_and(|locator| locator.part_name != part_name) {
        return Err(invalid_locator());
    }
    let styles = styles(&mut archive, &part_name, expanded, context)?;
    let mut reader = open_xml(&mut archive, &part_name, expanded)?;
    reader
        .source_mut()
        .set_limit(context.max_buffered_text_bytes);
    let preserve_space = enter_body(&mut reader, context)?;
    let mut projection = DocxProjection::new(part_name);
    let mut remaining_text = context.max_buffered_text_bytes;
    let mut remaining_inlines = limits.max_retained_inline_items;
    let mut remaining_diagnostics = context.max_diagnostic_bytes;
    let mut body_index = 0_u32;
    let mut paragraph_index = 0_u32;
    loop {
        match event(&mut reader, context)? {
            XmlEvent::StartElement {
                name, attributes, ..
            } => {
                let next_body = body_index
                    .checked_add(1)
                    .ok_or(IntakeError::LimitExceeded {
                        resource: "DOCX body elements",
                    })?;
                let span = DocxBodySpan {
                    start: body_index,
                    end: next_body,
                };
                if word(&name, "p") {
                    if locator.is_none_or(|target| target.paragraph_index == paragraph_index) {
                        if projection.paragraphs.len() as u64 >= context.max_blocks {
                            return Err(IntakeError::LimitExceeded { resource: "blocks" });
                        }
                        let mut paragraph = DocxParagraph {
                            paragraph_index,
                            kind: BlockKind::Paragraph,
                            text: String::new(),
                            inlines: Vec::new(),
                        };
                        let has_named_character_style = paragraph::reconstruct(
                            &mut reader,
                            context,
                            &styles,
                            space(&attributes, preserve_space),
                            &mut paragraph,
                            &mut remaining_text,
                            &mut remaining_inlines,
                        )?;
                        if let Some(target) = locator {
                            validate_range(target, &paragraph)?;
                            projection.paragraphs.push(paragraph);
                            return Ok(projection);
                        }
                        if paragraph
                            .inlines
                            .iter()
                            .any(|item| matches!(item, DocxInline::Omission { .. }))
                        {
                            projection.partial(
                                format!("DOCX paragraph {paragraph_index} contains omitted inline content"),
                                context, &mut remaining_diagnostics,
                            );
                        }
                        if has_named_character_style {
                            projection.partial(
                                format!("DOCX paragraph {paragraph_index} contains named character formatting outside this projection"),
                                context, &mut remaining_diagnostics,
                            );
                        }
                        projection.paragraphs.push(paragraph);
                    } else {
                        skip(&mut reader, context)?;
                    }
                    paragraph_index =
                        paragraph_index
                            .checked_add(1)
                            .ok_or(IntakeError::LimitExceeded {
                                resource: "DOCX paragraph indexes",
                            })?;
                    if locator.is_none() {
                        projection.coverage.record(
                            DocxBodyCoverage::Inspected(span),
                            context.max_coverage_ranges,
                        );
                    }
                } else {
                    skip(&mut reader, context)?;
                    if locator.is_none() {
                        let region = if word(&name, "sectPr") {
                            DocxBodyCoverage::Inspected(span)
                        } else {
                            let (kind, message) = if word(&name, "tbl") {
                                (
                                    DocxBodyCoverage::SkippedTable(span),
                                    format!("Skipped DOCX table at body element {body_index}"),
                                )
                            } else {
                                (
                                    DocxBodyCoverage::SkippedOther(span),
                                    format!("Skipped unsupported DOCX body element {body_index}"),
                                )
                            };
                            projection.partial(message, context, &mut remaining_diagnostics);
                            kind
                        };
                        projection
                            .coverage
                            .record(region, context.max_coverage_ranges);
                    }
                }
                body_index = next_body;
            }
            XmlEvent::EndElement { name } if word(&name, "body") => {
                if locator.is_some() {
                    return Err(invalid_locator());
                }
                finish_document(&mut reader, context)?;
                projection.coverage.body_element_count = Some(body_index);
                return Ok(projection);
            }
            XmlEvent::EndDocument => return Err(invalid("DOCX body is incomplete")),
            XmlEvent::Characters(text) if !text.trim().is_empty() => {
                return Err(invalid("unexpected text outside a DOCX body element"));
            }
            _ => {}
        }
    }
}

fn validate_range(locator: &DocxTextLocator, paragraph: &DocxParagraph) -> Result<(), IntakeError> {
    DocxParagraphByteSpan::new(
        locator.utf8_bytes.start(),
        locator.utf8_bytes.end(),
        &paragraph.text,
    )
    .ok_or_else(invalid_locator)?;
    Ok(())
}

fn enter_body(
    reader: &mut XmlReader<impl Read>,
    context: &ParseContext<'_>,
) -> Result<bool, IntakeError> {
    let attributes = root(reader, "document", WORD, context)?;
    loop {
        match event(reader, context)? {
            XmlEvent::StartElement {
                name,
                attributes: body_attributes,
                ..
            } if word(&name, "body") => {
                return Ok(space(&body_attributes, space(&attributes, false)));
            }
            XmlEvent::StartElement { .. } => skip(reader, context)?,
            XmlEvent::EndElement { .. } | XmlEvent::EndDocument => {
                return Err(invalid("DOCX main part has no body"));
            }
            _ => {}
        }
    }
}

fn finish_document(
    reader: &mut XmlReader<impl Read>,
    context: &ParseContext<'_>,
) -> Result<(), IntakeError> {
    loop {
        match event(reader, context)? {
            XmlEvent::EndDocument => return Ok(()),
            XmlEvent::StartElement { name, .. } if word(&name, "body") => {
                return Err(invalid("DOCX main part has multiple bodies"));
            }
            XmlEvent::StartElement { .. } => skip(reader, context)?,
            _ => {}
        }
    }
}

fn relationship(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    relationships_path: &str,
    source_part: &str,
    relationship_type: &str,
    remaining: &mut u64,
    context: &ParseContext<'_>,
) -> Result<Option<String>, IntakeError> {
    if archive
        .index_for_name(relationships_path.trim_start_matches('/'))
        .is_none()
    {
        return Ok(None);
    }
    let mut reader = open_xml(archive, relationships_path, remaining)?;
    root(&mut reader, "Relationships", RELATIONSHIPS, context)?;
    let mut part = None;
    loop {
        match event(&mut reader, context)? {
            XmlEvent::StartElement {
                name, attributes, ..
            } => {
                if matches_name(&name, "Relationship", RELATIONSHIPS)
                    && attribute(&attributes, "Type", &[]).is_some_and(|kind| {
                        OFFICE_RELATIONSHIPS
                            .iter()
                            .any(|base| kind.strip_prefix(base) == Some(relationship_type))
                    })
                {
                    if part.is_some() {
                        return Err(invalid("ambiguous DOCX relationship"));
                    }
                    if !matches!(
                        attribute(&attributes, "TargetMode", &[]),
                        None | Some("Internal")
                    ) {
                        return Err(invalid("DOCX relationship must target an internal part"));
                    }
                    let target = attribute(&attributes, "Target", &[])
                        .ok_or_else(|| invalid("DOCX relationship target is missing"))?;
                    part = Some(resolve_part_name(source_part, target)?);
                }
                skip(&mut reader, context)?;
            }
            XmlEvent::EndDocument => return Ok(part),
            _ => {}
        }
    }
}

fn resolve_part_name(source: &str, target: &str) -> Result<String, IntakeError> {
    if target.is_empty()
        || target.contains(['\\', ':', '?', '#'])
        || target.chars().any(char::is_control)
    {
        return Err(invalid("invalid DOCX part name"));
    }
    let parent = if target.starts_with('/') {
        ""
    } else {
        source.rsplit_once('/').map_or("", |(parent, _)| parent)
    };
    let mut components: Vec<&str> = parent.split('/').filter(|part| !part.is_empty()).collect();
    let target = target.strip_prefix('/').unwrap_or(target);
    for component in target.split('/') {
        match component {
            "." => {}
            ".." if components.pop().is_some() => {}
            "" | ".." => return Err(invalid("invalid DOCX part name")),
            component => components.push(component),
        }
    }
    if components.is_empty() {
        return Err(invalid("invalid DOCX part name"));
    }
    Ok(format!("/{}", components.join("/")))
}

fn styles(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    main_part: &str,
    remaining: &mut u64,
    context: &ParseContext<'_>,
) -> Result<Styles, IntakeError> {
    let (parent, name) = main_part
        .rsplit_once('/')
        .ok_or_else(|| invalid("invalid DOCX main part name"))?;
    let relationship_part = format!("{parent}/_rels/{name}.rels");
    let Some(part_name) = relationship(
        archive,
        &relationship_part,
        main_part,
        "styles",
        remaining,
        context,
    )?
    else {
        return Ok(Styles::new());
    };
    let mut reader = open_xml(archive, &part_name, remaining)?;
    root(&mut reader, "styles", WORD, context)?;
    let mut output = Styles::new();
    loop {
        match event(&mut reader, context)? {
            XmlEvent::StartElement {
                name, attributes, ..
            } if word(&name, "style")
                && attribute(&attributes, "type", WORD) == Some("paragraph") =>
            {
                let id = attribute(&attributes, "styleId", WORD)
                    .ok_or_else(|| invalid("DOCX paragraph style has no ID"))?;
                let properties = style_properties(&mut reader, context)?;
                if output.insert(id.to_owned(), properties).is_some() {
                    return Err(invalid("duplicate DOCX paragraph style ID"));
                }
            }
            XmlEvent::StartElement { .. } => skip(&mut reader, context)?,
            XmlEvent::EndDocument => return Ok(output),
            _ => {}
        }
    }
}

fn style_properties(
    reader: &mut XmlReader<impl Read>,
    context: &ParseContext<'_>,
) -> Result<Style, IntakeError> {
    let mut style = Style::default();
    loop {
        match event(reader, context)? {
            XmlEvent::StartElement {
                name, attributes, ..
            } if word(&name, "basedOn") => {
                style.parent = attribute(&attributes, "val", WORD).map(str::to_owned);
                skip(reader, context)?;
            }
            XmlEvent::StartElement { name, .. } if word(&name, "pPr") => {
                style.outline = paragraph::properties(reader, context)?.1;
            }
            XmlEvent::StartElement { .. } => skip(reader, context)?,
            XmlEvent::EndElement { .. } => return Ok(style),
            XmlEvent::EndDocument => return Err(invalid("incomplete DOCX paragraph style")),
            _ => {}
        }
    }
}

fn open_xml<'a, 'data>(
    archive: &'a mut ZipArchive<Cursor<&'data [u8]>>,
    name: &str,
    remaining: &'a mut u64,
) -> Result<PartReader<'a, 'data>, IntakeError> {
    let member = archive
        .by_name(name.trim_start_matches('/'))
        .map_err(zip_error)?;
    let expanded = Expanded {
        reader: member,
        remaining,
    };
    let config = ParserConfig::new()
        .allow_multiple_root_elements(false)
        .coalesce_characters(false)
        .whitespace_to_characters(true)
        .max_entity_expansion_depth(0)
        .max_entity_expansion_length(0);
    Ok(EventReader::new_with_config(
        BoundText::new(BufReader::new(expanded), None),
        config,
    ))
}

fn root(
    reader: &mut XmlReader<impl Read>,
    local_name: &str,
    namespaces: &[&str],
    context: &ParseContext<'_>,
) -> Result<Vec<OwnedAttribute>, IntakeError> {
    loop {
        match event(reader, context)? {
            XmlEvent::StartElement {
                name, attributes, ..
            } if matches_name(&name, local_name, namespaces) => {
                return Ok(attributes);
            }
            XmlEvent::StartElement { .. } | XmlEvent::EndDocument => {
                return Err(invalid("unexpected DOCX XML root"));
            }
            _ => {}
        }
    }
}

fn skip(reader: &mut XmlReader<impl Read>, context: &ParseContext<'_>) -> Result<(), IntakeError> {
    let mut depth = 1_usize;
    while depth > 0 {
        match event(reader, context)? {
            XmlEvent::StartElement { .. } => depth += 1,
            XmlEvent::EndElement { .. } => depth -= 1,
            XmlEvent::EndDocument => return Err(invalid("incomplete DOCX XML element")),
            _ => {}
        }
    }
    Ok(())
}

fn event(
    reader: &mut XmlReader<impl Read>,
    context: &ParseContext<'_>,
) -> Result<XmlEvent, IntakeError> {
    context.check_cancelled()?;
    match reader.next() {
        Ok(XmlEvent::StartDocument { encoding, .. })
            if !["UTF-8", "UTF-16", "UTF-16LE", "UTF-16BE"]
                .iter()
                .any(|allowed| encoding.eq_ignore_ascii_case(allowed)) =>
        {
            Err(invalid("DOCX XML encoding must be UTF-8 or UTF-16"))
        }
        Ok(XmlEvent::Doctype { .. }) => {
            Err(invalid("DOCX XML contains a document type declaration"))
        }
        Ok(event) => Ok(event),
        Err(error) => {
            if let ErrorKind::Io(cause) = error.kind() {
                if let Some(guard) = cause
                    .get_ref()
                    .and_then(|error| error.downcast_ref::<IntakeError>())
                {
                    match guard {
                        IntakeError::LimitExceeded { resource } => {
                            return Err(IntakeError::LimitExceeded { resource });
                        }
                        IntakeError::InvalidInput(message) => {
                            return Err(IntakeError::InvalidInput(message.clone()));
                        }
                        _ => {}
                    }
                }
                return Err(IntakeError::Io(io::Error::new(cause.kind(), error)));
            }
            Err(invalid(format!("invalid DOCX XML: {error}")))
        }
    }
}

fn space(attributes: &[OwnedAttribute], inherited: bool) -> bool {
    attribute(attributes, "space", XML).map_or(inherited, |value| value == "preserve")
}

fn attribute<'a>(
    attributes: &'a [OwnedAttribute],
    local_name: &str,
    namespaces: &[&str],
) -> Option<&'a str> {
    attributes
        .iter()
        .find(|attribute| matches_name(&attribute.name, local_name, namespaces))
        .map(|attribute| attribute.value.as_str())
}

fn word(name: &OwnedName, local_name: &str) -> bool {
    matches_name(name, local_name, WORD)
}

fn matches_name(name: &OwnedName, local_name: &str, namespaces: &[&str]) -> bool {
    name.local_name == local_name
        && name
            .namespace
            .as_deref()
            .map_or(namespaces.is_empty(), |namespace| {
                namespaces.contains(&namespace)
            })
}

fn zip_error(error: ZipError) -> IntakeError {
    match error {
        ZipError::Io(error) => IntakeError::Io(error),
        other => invalid(format!("invalid DOCX archive: {other}")),
    }
}

fn invalid(message: impl Into<String>) -> IntakeError {
    IntakeError::InvalidInput(message.into())
}
