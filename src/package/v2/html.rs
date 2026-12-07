use super::{PackageManifestV2, invalid};
use crate::{BlockKind, EvidenceRun, InlineAnnotation, InlineMarkup, IntakeError};
use std::collections::HashMap;

impl PackageManifestV2 {
    /// Renders a verified package's canonical Markdown as an HTML fragment.
    /// Word previews use the sealed block text and formatting. Other formats
    /// use the Markdown renderer with source HTML escaped.
    pub fn render_html(&self, markdown: &str) -> Result<String, IntakeError> {
        self.validate_layout(markdown)?;
        if self.source_format != "docx" {
            return ::markdown::to_html_with_options(markdown, &::markdown::Options::gfm())
                .map_err(|error| invalid(&error.to_string()));
        }

        let anchors: HashMap<_, _> = self
            .anchors
            .iter()
            .map(|anchor| (anchor.id, anchor))
            .collect();
        let mut html = String::new();
        for block in &self.blocks {
            let tag = match block.kind {
                BlockKind::Paragraph => "p",
                BlockKind::Heading { level: 1 } => "h1",
                BlockKind::Heading { level: 2 } => "h2",
                BlockKind::Heading { level: 3 } => "h3",
                BlockKind::Heading { level: 4 } => "h4",
                BlockKind::Heading { level: 5 } => "h5",
                BlockKind::Heading { level: 6 } => "h6",
                _ => return Err(invalid("unsupported block in Word HTML preview")),
            };
            let anchor = match block.anchors.as_slice() {
                [] if block.inline.is_empty() => continue,
                [id] => anchors[id],
                _ => return Err(invalid("invalid anchor count in Word HTML preview")),
            };
            let text = anchor
                .visible_text
                .as_deref()
                .ok_or_else(|| invalid("missing text in Word HTML preview"))?;
            let mut runs = anchor
                .runs
                .iter()
                .filter_map(|run| match *run {
                    EvidenceRun::Text {
                        markdown, visible, ..
                    }
                    | EvidenceRun::Whole {
                        markdown: Some(markdown),
                        visible: Some(visible),
                        ..
                    } => Some((markdown, visible)),
                    _ => None,
                })
                .peekable();

            html.push('<');
            html.push_str(tag);
            html.push('>');
            let mut cursor = 0;
            let mut leading = true;
            for annotation in &block.inline {
                let InlineAnnotation::Markup {
                    markdown,
                    markup: InlineMarkup::Strong,
                } = annotation
                else {
                    return Err(invalid("unsupported inline in Word HTML preview"));
                };
                while runs
                    .next_if(|(run, _)| run.end() <= markdown.start())
                    .is_some()
                {}
                let (_, first) = runs
                    .next_if(|(run, _)| markdown.contains(*run))
                    .ok_or_else(|| invalid("missing strong text in Word HTML preview"))?;
                let mut last = first;
                while let Some((_, visible)) = runs.next_if(|(run, _)| markdown.contains(*run)) {
                    last = visible;
                }
                let start = first.start() as usize;
                let end = last.end() as usize;
                let plain = text
                    .get(cursor..start)
                    .ok_or_else(|| invalid("out-of-order strong text in Word HTML preview"))?;
                render_word_text(&mut html, plain, &mut leading);
                html.push_str("<strong>");
                render_word_text(&mut html, &text[start..end], &mut leading);
                html.push_str("</strong>");
                cursor = end;
            }
            render_word_text(&mut html, &text[cursor..], &mut leading);
            html.push_str("</");
            html.push_str(tag);
            html.push_str(">\n");
        }
        Ok(html)
    }
}

fn render_word_text(html: &mut String, text: &str, leading: &mut bool) {
    for character in text.chars() {
        match character {
            '\n' => {
                html.push_str("<br>");
                *leading = true;
                continue;
            }
            ' ' if *leading => {
                html.push_str("&nbsp;");
                continue;
            }
            '&' => html.push_str("&amp;"),
            '<' => html.push_str("&lt;"),
            '>' => html.push_str("&gt;"),
            _ => html.push(character),
        }
        *leading = false;
    }
}
