use std::ops::Range;

use super::{Emitter, byte_span, raw};
use crate::{FragmentSource, InlineContent, IntakeError, SourceByteSpan, intake::line_ending_end};

impl Emitter<'_, '_> {
    pub(super) fn text(&mut self, value: &str, span: SourceByteSpan) -> Result<(), IntakeError> {
        self.mapped_text(value, span, span)
    }

    pub(super) fn alt_text(
        &mut self,
        value: &str,
        image: SourceByteSpan,
    ) -> Result<(), IntakeError> {
        if let Some(label) = simple_image_label(raw(self.source, image)) {
            let start = image.start() as usize + label.start;
            let end = image.start() as usize + label.end;
            return self.mapped_text(value, byte_span(start, end, self.source), image);
        }
        self.text_region(value, image)
    }

    fn mapped_text(
        &mut self,
        value: &str,
        span: SourceByteSpan,
        fallback: SourceByteSpan,
    ) -> Result<(), IntakeError> {
        let source = raw(self.source, span);
        let base = span.start() as usize;
        if value == source {
            return self.literal_lines(value, base);
        }

        // Verify the entire text before emitting any precise fragment.
        // Markdown can omit indentation and container prefixes inside a
        // single text node. Guessing across those gaps can cite repetitions
        // of the same word at the wrong offset.
        let Some(edits) = verified_decodings(source, value) else {
            return self.text_region(value, fallback);
        };
        let mut raw_start = 0;
        for edit in edits {
            self.literal_lines(&source[raw_start..edit.source.start], base + raw_start)?;
            let span = byte_span(
                base + edit.source.start,
                base + edit.source.end,
                self.source,
            );
            self.fragment(
                InlineContent::Text(value[edit.visible].to_owned()),
                FragmentSource::Decoded(span),
            )?;
            raw_start = edit.source.end;
        }
        self.literal_lines(&source[raw_start..], base + raw_start)
    }

    fn literal_lines(&mut self, mut value: &str, mut offset: usize) -> Result<(), IntakeError> {
        while let Some(break_start) = value.find(['\r', '\n']) {
            let after_break = line_ending_end(value, break_start);
            self.literal_text(&value[..break_start], offset)?;
            let span = byte_span(offset + break_start, offset + after_break, self.source);
            let evidence =
                if after_break - break_start == 1 && value.as_bytes()[break_start] == b'\n' {
                    FragmentSource::Verbatim(span)
                } else {
                    FragmentSource::Decoded(span)
                };
            self.fragment(InlineContent::SoftBreak, evidence)?;
            value = &value[after_break..];
            offset += after_break;
        }
        self.literal_text(value, offset)
    }

    fn literal_text(&mut self, value: &str, offset: usize) -> Result<(), IntakeError> {
        if !value.is_empty() {
            self.fragment(
                InlineContent::Text(value.to_owned()),
                FragmentSource::Verbatim(byte_span(offset, offset + value.len(), self.source)),
            )?;
        }
        Ok(())
    }

    fn text_region(&mut self, mut value: &str, span: SourceByteSpan) -> Result<(), IntakeError> {
        let evidence = FragmentSource::Region(span);
        while let Some(break_start) = value.find(['\r', '\n']) {
            if break_start > 0 {
                self.fragment(
                    InlineContent::Text(value[..break_start].to_owned()),
                    evidence,
                )?;
            }
            self.fragment(InlineContent::SoftBreak, evidence)?;
            value = &value[line_ending_end(value, break_start)..];
        }
        if !value.is_empty() {
            self.fragment(InlineContent::Text(value.to_owned()), evidence)?;
        }
        Ok(())
    }
}

// Precise alt citations require a label whose lexical extent we can verify.
// A richer label (e.g. one with code or nested brackets) keeps image-region
// evidence when the parser provides only its flattened text.
fn simple_image_label(source: &str) -> Option<Range<usize>> {
    let label = source.strip_prefix("![")?;
    let mut bytes = label.bytes().enumerate();
    while let Some((index, byte)) = bytes.next() {
        match byte {
            b']' => return Some(2..index + 2),
            b'[' | b'`' => return None,
            b'\\'
                if label
                    .as_bytes()
                    .get(index + 1)
                    .is_some_and(u8::is_ascii_punctuation) =>
            {
                bytes.next();
            }
            _ => {}
        }
    }
    None
}

struct Decoding {
    source: Range<usize>,
    visible: Range<usize>,
}

fn verified_decodings(source: &str, visible: &str) -> Option<Vec<Decoding>> {
    let mut edits = Vec::new();
    let mut start = 0;
    let mut cursor = 0;
    let mut visible_cursor = 0;
    while let Some(relative) = source[cursor..].find(['\\', '&']) {
        cursor += relative;
        let tail = &source[cursor..];
        let Some((source_bytes, decoded)) = decode(tail) else {
            cursor += 1;
            continue;
        };

        let unchanged = &source[start..cursor];
        let remainder = visible[visible_cursor..].strip_prefix(unchanged)?;
        remainder.strip_prefix(&decoded)?;
        visible_cursor += unchanged.len();
        edits.push(Decoding {
            source: cursor..cursor + source_bytes,
            visible: visible_cursor..visible_cursor + decoded.len(),
        });
        visible_cursor += decoded.len();
        cursor += source_bytes;
        start = cursor;
    }
    (source[start..] == visible[visible_cursor..]).then_some(edits)
}

fn decode(source: &str) -> Option<(usize, String)> {
    if source.starts_with('\\') {
        let byte = *source.as_bytes().get(1)?;
        return byte
            .is_ascii_punctuation()
            .then(|| (2, char::from(byte).to_string()));
    }

    // CommonMark bounds the entity name and the decimal/hex digit counts.
    let end = source.bytes().take(33).position(|byte| byte == b';')?;
    let reference = &source[1..end];
    let decoded = if let Some(number) = reference.strip_prefix('#') {
        if let Some(hex) = number.strip_prefix(['x', 'X']) {
            if hex.is_empty() || hex.len() > 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return None;
            }
            markdown::decode_numeric(hex, 16)
        } else {
            if number.is_empty()
                || number.len() > 7
                || !number.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            markdown::decode_numeric(number, 10)
        }
    } else {
        if reference.is_empty() || !reference.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return None;
        }
        markdown::decode_named(reference, true)?
    };
    Some((end + 1, decoded))
}
