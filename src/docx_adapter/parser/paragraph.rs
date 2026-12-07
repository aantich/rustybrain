use super::*;

pub(super) fn reconstruct(
    reader: &mut XmlReader<impl Read>,
    context: &ParseContext<'_>,
    styles: &Styles,
    preserve_space: bool,
    paragraph: &mut DocxParagraph,
    remaining_text: &mut usize,
    remaining_inlines: &mut usize,
) -> Result<bool, IntakeError> {
    let mut style = None;
    let mut outline = None;
    let mut has_named_character_style = false;
    loop {
        match event(reader, context)? {
            XmlEvent::StartElement { name, .. } if word(&name, "pPr") => {
                (style, outline) = properties(reader, context)?;
            }
            XmlEvent::StartElement {
                name, attributes, ..
            } if word(&name, "r") => {
                has_named_character_style |= run(
                    reader,
                    context,
                    space(&attributes, preserve_space),
                    paragraph,
                    remaining_text,
                    remaining_inlines,
                )?;
            }
            XmlEvent::StartElement { name, .. } => {
                if !matches_name(&name, "bookmarkStart", WORD)
                    && !matches_name(&name, "bookmarkEnd", WORD)
                    && !matches_name(&name, "proofErr", WORD)
                    && !matches_name(&name, "commentRangeStart", WORD)
                    && !matches_name(&name, "commentRangeEnd", WORD)
                {
                    omit(paragraph, remaining_inlines)?;
                }
                skip(reader, context)?;
            }
            XmlEvent::EndElement { .. } => {
                let level =
                    outline.or_else(|| style.as_deref().and_then(|id| style_outline(styles, id)));
                if let Some(level @ 0..=5) = level {
                    paragraph.kind = BlockKind::Heading { level: level + 1 };
                }
                return Ok(has_named_character_style);
            }
            XmlEvent::Characters(text) if !text.trim_matches(xml_whitespace).is_empty() => {
                omit(paragraph, remaining_inlines)?;
            }
            XmlEvent::EndDocument => return Err(invalid("incomplete DOCX paragraph")),
            _ => {}
        }
    }
}

pub(super) fn properties(
    reader: &mut XmlReader<impl Read>,
    context: &ParseContext<'_>,
) -> Result<(Option<String>, Option<u8>), IntakeError> {
    let mut style = None;
    let mut outline = None;
    loop {
        match event(reader, context)? {
            XmlEvent::StartElement {
                name, attributes, ..
            } => {
                if word(&name, "pStyle") {
                    style = attribute(&attributes, "val", WORD).map(str::to_owned);
                } else if word(&name, "outlineLvl") {
                    let level: u8 = attribute(&attributes, "val", WORD)
                        .and_then(|value| value.parse().ok())
                        .filter(|level| *level <= 9)
                        .ok_or_else(|| invalid("invalid DOCX outline level"))?;
                    outline = Some(level);
                }
                skip(reader, context)?;
            }
            XmlEvent::EndElement { .. } => return Ok((style, outline)),
            XmlEvent::EndDocument => return Err(invalid("incomplete DOCX paragraph properties")),
            _ => {}
        }
    }
}

fn style_outline(styles: &Styles, id: &str) -> Option<u8> {
    let mut current = Some(id);
    // A malformed style cycle cannot extend resolution beyond the style count.
    for _ in 0..=styles.len() {
        let name = current?;
        if let Some(style) = styles.get(name)
            && let Some(outline) = style.outline
        {
            return Some(outline);
        }
        if let Some(level) = name
            .strip_prefix("Heading")
            .and_then(|number| number.parse::<u8>().ok())
            .filter(|level| (1..=6).contains(level))
        {
            return Some(level - 1);
        }
        current = styles.get(name).and_then(|style| style.parent.as_deref());
    }
    None
}

fn run(
    reader: &mut XmlReader<impl Read>,
    context: &ParseContext<'_>,
    preserve_space: bool,
    paragraph: &mut DocxParagraph,
    remaining_text: &mut usize,
    remaining_inlines: &mut usize,
) -> Result<bool, IntakeError> {
    let mut bold = false;
    let mut has_named_character_style = false;
    loop {
        match event(reader, context)? {
            XmlEvent::StartElement {
                name, attributes, ..
            } => {
                if word(&name, "rPr") {
                    let (direct_bold, named_style) = run_properties(reader, context)?;
                    bold = direct_bold;
                    has_named_character_style |= named_style;
                    continue;
                }
                if word(&name, "t") {
                    let value = text(reader, context, *remaining_text)?;
                    reader
                        .source_mut()
                        .set_limit(context.max_buffered_text_bytes);
                    let value = if space(&attributes, preserve_space) {
                        value.as_str()
                    } else {
                        value.trim_matches(xml_whitespace)
                    };
                    append(paragraph, value, bold, remaining_text, remaining_inlines)?;
                    continue;
                }
                if word(&name, "tab") {
                    append(paragraph, "\t", bold, remaining_text, remaining_inlines)?;
                } else if word(&name, "cr")
                    || (word(&name, "br")
                        && matches!(
                            attribute(&attributes, "type", WORD),
                            None | Some("textWrapping")
                        ))
                {
                    append(paragraph, "\n", bold, remaining_text, remaining_inlines)?;
                } else if !word(&name, "lastRenderedPageBreak") {
                    omit(paragraph, remaining_inlines)?;
                }
                skip(reader, context)?;
            }
            XmlEvent::EndElement { .. } => return Ok(has_named_character_style),
            XmlEvent::Characters(text) if !text.trim_matches(xml_whitespace).is_empty() => {
                omit(paragraph, remaining_inlines)?;
            }
            XmlEvent::EndDocument => return Err(invalid("incomplete DOCX run")),
            _ => {}
        }
    }
}

fn run_properties(
    reader: &mut XmlReader<impl Read>,
    context: &ParseContext<'_>,
) -> Result<(bool, bool), IntakeError> {
    let mut bold = false;
    let mut has_named_character_style = false;
    loop {
        match event(reader, context)? {
            XmlEvent::StartElement {
                name, attributes, ..
            } => {
                if word(&name, "b") {
                    bold = match attribute(&attributes, "val", WORD) {
                        None | Some("1" | "true" | "on") => true,
                        Some("0" | "false" | "off") => false,
                        _ => return Err(invalid("invalid DOCX bold property")),
                    };
                } else if word(&name, "rStyle") {
                    has_named_character_style = true;
                }
                skip(reader, context)?;
            }
            XmlEvent::EndElement { .. } => return Ok((bold, has_named_character_style)),
            XmlEvent::EndDocument => return Err(invalid("incomplete DOCX run properties")),
            _ => {}
        }
    }
}

fn text(
    reader: &mut XmlReader<impl Read>,
    context: &ParseContext<'_>,
    available: usize,
) -> Result<String, IntakeError> {
    let mut value = String::new();
    loop {
        reader.source_mut().set_limit(available - value.len());
        match event(reader, context)? {
            XmlEvent::Characters(text) | XmlEvent::Whitespace(text) | XmlEvent::CData(text) => {
                if text.len() > available - value.len() {
                    return Err(IntakeError::LimitExceeded {
                        resource: text_budget::RESOURCE,
                    });
                }
                if value.is_empty() {
                    value = text;
                } else {
                    value.push_str(&text);
                }
            }
            XmlEvent::EndElement { .. } => return Ok(value),
            XmlEvent::StartElement { .. } | XmlEvent::EndDocument => {
                return Err(invalid("invalid DOCX text element"));
            }
            _ => {}
        }
    }
}

fn xml_whitespace(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\r' | '\n')
}

fn append(
    paragraph: &mut DocxParagraph,
    value: &str,
    bold: bool,
    remaining_text: &mut usize,
    remaining_inlines: &mut usize,
) -> Result<(), IntakeError> {
    if value.is_empty() {
        return Ok(());
    }
    if value.len() > *remaining_text {
        return Err(IntakeError::LimitExceeded {
            resource: "buffered text bytes",
        });
    }
    let start = paragraph.text.len() as u64;
    let existing = matches!(paragraph.inlines.last(), Some(DocxInline::Text { bold: previous, .. }) if *previous == bold);
    if !existing {
        charge_inline(remaining_inlines)?;
    }
    paragraph.text.push_str(value);
    *remaining_text -= value.len();
    let end = paragraph.text.len() as u64;
    if let Some(DocxInline::Text {
        span,
        bold: previous,
    }) = paragraph.inlines.last_mut()
        && *previous == bold
    {
        *span = DocxParagraphByteSpan::new(span.start(), end, &paragraph.text)
            .expect("appended UTF-8 keeps the span boundaries valid");
    } else {
        paragraph.inlines.push(DocxInline::Text {
            span: DocxParagraphByteSpan::new(start, end, &paragraph.text)
                .expect("appended text starts and ends at character boundaries"),
            bold,
        });
    }
    Ok(())
}

fn omit(paragraph: &mut DocxParagraph, remaining: &mut usize) -> Result<(), IntakeError> {
    charge_inline(remaining)?;
    paragraph.inlines.push(DocxInline::Omission {
        at_utf8_byte: paragraph.text.len() as u64,
    });
    Ok(())
}

fn charge_inline(remaining: &mut usize) -> Result<(), IntakeError> {
    *remaining = remaining.checked_sub(1).ok_or(IntakeError::LimitExceeded {
        resource: "DOCX retained inline items",
    })?;
    Ok(())
}
