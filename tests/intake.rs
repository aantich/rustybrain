use std::io::{self, Read};

use rustybrain::{
    BlockId, BlockKind, BlockStart, Coverage, Diagnostic, DiagnosticCode, DocumentAdapter,
    DocumentSink, FragmentSource, InlineContent, InlineFragment, InlineMarkup, IntakeError,
    IntakeEvent, IntakeOutcome, LibraryId, LinkTarget, MarkdownAdapter, ParseContext, ParseReport,
    ParseStatus, Part, PartId, PlainTextAdapter, RevisionId, SourceByteSpan, SourceFormat,
    SourceId, SourceProbe, SourceRevision, TableAlignment, dispatch_intake,
};

struct FixtureAdapter<'a> {
    source: &'a [u8],
    format: SourceFormat,
    read_bytes: usize,
    events: Vec<IntakeEvent>,
    report: ParseReport,
}

impl<'a> FixtureAdapter<'a> {
    fn new(source: &'a [u8]) -> Self {
        Self {
            source,
            format: SourceFormat::Markdown,
            read_bytes: source.len(),
            events: Vec::new(),
            report: ParseReport {
                status: ParseStatus::Complete,
                coverage: Coverage::FullyInspected,
                diagnostics: Vec::new(),
                omitted_diagnostics: 0,
            },
        }
    }
}

impl DocumentAdapter for FixtureAdapter<'_> {
    fn probe(&self, probe: &SourceProbe<'_>) -> Option<SourceFormat> {
        assert!(self.source.starts_with(probe.prefix));
        Some(self.format)
    }

    fn parse(
        &self,
        _: &SourceRevision,
        input: &mut dyn Read,
        _: &ParseContext<'_>,
        output: &mut dyn DocumentSink,
    ) -> Result<ParseReport, IntakeError> {
        let mut bytes = vec![0; self.read_bytes];
        input.read_exact(&mut bytes).map_err(IntakeError::Io)?;
        assert_eq!(&bytes, &self.source[..self.read_bytes]);
        for event in &self.events {
            output.emit(event.clone())?;
        }
        Ok(self.report.clone())
    }
}

#[derive(Default)]
struct StagedEvents(Vec<IntakeEvent>);

impl DocumentSink for StagedEvents {
    fn emit(&mut self, event: IntakeEvent) -> Result<(), IntakeError> {
        self.0.push(event);
        Ok(())
    }
}

fn source_revision(source: &[u8]) -> SourceRevision {
    SourceRevision {
        library_id: LibraryId("library".to_owned()),
        source_id: SourceId("source".to_owned()),
        revision_id: RevisionId("revision".to_owned()),
        filename: Some("source.md".to_owned()),
        media_type_hint: None,
        byte_len: source.len() as u64,
        sha256: [0; 32],
    }
}

fn context() -> ParseContext<'static> {
    ParseContext {
        max_input_bytes: 100_000,
        max_blocks: 100,
        max_buffered_text_bytes: 4096,
        max_diagnostics: 20,
        max_diagnostic_bytes: 1000,
        max_coverage_ranges: 10,
        is_cancelled: &|| false,
    }
}

fn start_part() -> IntakeEvent {
    IntakeEvent::StartPart(Part {
        id: PartId(0),
        label: None,
    })
}

fn start_block(id: u64, parent: Option<u64>, kind: BlockKind, start: u64) -> IntakeEvent {
    IntakeEvent::StartBlock(BlockStart {
        id: BlockId(id),
        part_id: PartId(0),
        parent_id: parent.map(BlockId),
        kind,
        source_start: start,
    })
}

fn end_block(id: u64, end: u64) -> IntakeEvent {
    IntakeEvent::EndBlock {
        id: BlockId(id),
        source_end: end,
    }
}

fn span(start: u64, end: u64, source: &[u8]) -> SourceByteSpan {
    SourceByteSpan::new(start, end, source.len() as u64).expect("fixture span")
}

fn text(text: &str, source: FragmentSource) -> IntakeEvent {
    IntakeEvent::Inline(InlineFragment {
        content: InlineContent::Text(text.to_owned()),
        source,
    })
}

#[test]
fn plain_text_preserves_utf8_and_line_ending_byte_ranges() {
    let source = "A!B\r\ncafé\r\n \t\r\nnext\ré".as_bytes();
    let mut revision = source_revision(source);
    revision.filename = Some("notes.txt".to_owned());
    let mut output = StagedEvents::default();
    let outcome = dispatch_intake(
        &[&MarkdownAdapter, &PlainTextAdapter],
        &revision,
        &mut source[..4].chain(&source[4..]),
        &context(),
        &mut output,
    )
    .expect("plain text parse");
    assert_eq!(
        outcome,
        IntakeOutcome::Parsed {
            format: SourceFormat::PlainText,
            report: ParseReport {
                status: ParseStatus::Complete,
                coverage: Coverage::FullyInspected,
                diagnostics: Vec::new(),
                omitted_diagnostics: 0,
            },
        },
    );
    let soft_break = |start, end| {
        IntakeEvent::Inline(InlineFragment {
            content: InlineContent::SoftBreak,
            source: FragmentSource::Decoded(span(start, end, source)),
        })
    };
    assert_eq!(
        output.0,
        [
            start_part(),
            start_block(1, None, BlockKind::Paragraph, 0),
            text("A!B", FragmentSource::Verbatim(span(0, 3, source))),
            soft_break(3, 5),
            text("café", FragmentSource::Verbatim(span(5, 10, source))),
            end_block(1, 10),
            start_block(2, None, BlockKind::Paragraph, 16),
            text("next", FragmentSource::Verbatim(span(16, 20, source))),
            soft_break(20, 21),
            text("é", FragmentSource::Verbatim(span(21, 23, source))),
            end_block(2, 23),
            IntakeEvent::EndPart(PartId(0)),
        ],
    );

    let IntakeEvent::Inline(fragment) = &output.0[2] else {
        panic!("paragraph text");
    };
    let mut markdown = String::new();
    assert_eq!(fragment.append_markdown_text(&mut markdown), Some(0..4));
    assert_eq!(markdown, "A\\!B");
    let evidence = fragment.source.source_for_selection("A!B", 2..3).unwrap();
    assert_eq!(
        &source[evidence.span().start() as usize..evidence.span().end() as usize],
        b"B"
    );

    let IntakeEvent::Inline(fragment) = &output.0[4] else {
        panic!("second line");
    };
    let evidence = fragment.source.source_for_selection("café", 3..5).unwrap();
    assert_eq!(
        &source[evidence.span().start() as usize..evidence.span().end() as usize],
        "é".as_bytes()
    );
}

#[test]
fn plain_text_handles_a_split_utf8_probe_and_skips_the_bom() {
    let source = "\u{feff}🦀\nend".as_bytes();
    let mut revision = source_revision(source);
    revision.filename = None;
    let mut output = StagedEvents::default();
    // The prefix ends inside the first visible character after the BOM.
    assert_eq!(
        PlainTextAdapter.probe(&SourceProbe {
            prefix: &source[..4],
            filename: None,
            media_type_hint: None,
        }),
        Some(SourceFormat::PlainText),
    );
    let mut input = source;
    dispatch_intake(
        &[&PlainTextAdapter],
        &revision,
        &mut input,
        &context(),
        &mut output,
    )
    .expect("UTF-8 plain text without a hint");
    assert_eq!(
        output.0,
        [
            start_part(),
            start_block(1, None, BlockKind::Paragraph, 3),
            text("🦀", FragmentSource::Verbatim(span(3, 7, source))),
            IntakeEvent::Inline(InlineFragment {
                content: InlineContent::SoftBreak,
                source: FragmentSource::Verbatim(span(7, 8, source)),
            }),
            text("end", FragmentSource::Verbatim(span(8, 11, source))),
            end_block(1, 11),
            IntakeEvent::EndPart(PartId(0)),
        ],
    );
}

#[test]
fn plain_text_checks_the_input_before_emitting() {
    let mut revision = source_revision(b"abcde");
    revision.filename = Some("notes.txt".into());
    let mut output = StagedEvents::default();
    let mut limited = context();
    limited.max_buffered_text_bytes = 4;
    assert!(matches!(
        dispatch_intake(
            &[&PlainTextAdapter],
            &revision,
            &mut &b"abcde"[..],
            &limited,
            &mut output,
        ),
        Err(IntakeError::LimitExceeded {
            resource: "buffered text bytes"
        }),
    ));
    assert!(matches!(
        dispatch_intake(
            &[&PlainTextAdapter],
            &revision,
            &mut &b"abcd\xff"[..],
            &context(),
            &mut output,
        ),
        Err(IntakeError::InvalidInput(_)),
    ));
    assert!(output.0.is_empty());
}

#[test]
fn docx_hints_reserve_the_input_for_a_native_adapter() {
    // This prefix would match the generic plain-text probe without the DOCX hint.
    let source = b"plain-looking prefix";
    for (filename, media_type) in [
        ("notes.DOCX", None),
        (
            "notes.txt",
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        ),
    ] {
        let mut revision = source_revision(source);
        revision.filename = Some(filename.into());
        revision.media_type_hint = media_type.map(str::to_owned);
        let mut output = StagedEvents::default();
        let outcome = dispatch_intake(
            &[&PlainTextAdapter, &MarkdownAdapter],
            &revision,
            &mut source.as_slice(),
            &context(),
            &mut output,
        )
        .expect("intake with a DOCX hint");
        assert_eq!(outcome, IntakeOutcome::Unsupported);
        assert!(output.0.is_empty());
    }
}

#[test]
fn dispatcher_replays_the_probe_prefix_to_a_non_seekable_reader() {
    let mut source = vec![b'a'; 4500];
    source[..8].copy_from_slice(b"prefix!!");
    source.extend_from_slice(b"distinct bytes past the probe");
    let markdown = FixtureAdapter::new(&source);
    let plain = FixtureAdapter {
        format: SourceFormat::PlainText,
        ..FixtureAdapter::new(&source)
    };
    let mut revision = source_revision(&source);
    revision.filename = Some("source.txt".into());
    revision.media_type_hint = Some("Text/Markdown; charset=UTF-8".into());

    for adapters in [
        [&plain as &dyn DocumentAdapter, &markdown],
        [&markdown as &dyn DocumentAdapter, &plain],
    ] {
        // Chain implements Read and has no Seek implementation.
        let mut input = source[..3].chain(&source[3..]);
        let result = dispatch_intake(
            &adapters,
            &revision,
            &mut input,
            &context(),
            &mut StagedEvents::default(),
        )
        .expect("Markdown parse");
        assert!(matches!(
            result,
            IntakeOutcome::Parsed {
                format: SourceFormat::Markdown,
                ..
            }
        ));
    }
}

#[test]
fn a_markdown_hint_does_not_fall_back_to_a_plain_text_adapter() {
    let source = b"# title";
    let plain = FixtureAdapter {
        format: SourceFormat::PlainText,
        ..FixtureAdapter::new(source)
    };
    let mut staged = StagedEvents::default();
    let result = dispatch_intake(
        &[&plain],
        &source_revision(source),
        &mut &source[..],
        &context(),
        &mut staged,
    )
    .expect("unsupported is a dispatcher outcome");
    assert_eq!(result, IntakeOutcome::Unsupported);
    assert!(staged.0.is_empty());
}

#[test]
fn entity_trace_keeps_visible_markdown_and_native_byte_ranges_distinct() {
    for (source, star_end) in [
        (b"> A \\* B\n".as_slice(), 6),
        (b"> A &#42; B\n".as_slice(), 9),
    ] {
        let paragraph_end = star_end + 2;
        let trace = [
            start_part(),
            start_block(1, None, BlockKind::Quote, 0),
            start_block(2, Some(1), BlockKind::Paragraph, 2),
            text("A ", FragmentSource::Verbatim(span(2, 4, source))),
            text("*", FragmentSource::Decoded(span(4, star_end, source))),
            text(
                " B",
                FragmentSource::Verbatim(span(star_end, paragraph_end, source)),
            ),
            end_block(2, paragraph_end),
            end_block(1, paragraph_end),
            IntakeEvent::EndPart(PartId(0)),
        ];
        let mut staged = StagedEvents::default();
        dispatch_intake(
            &[&MarkdownAdapter],
            &source_revision(source),
            &mut &source[..],
            &context(),
            &mut staged,
        )
        .expect("nested quote accepted");
        // The adapter assigns revision-local IDs. This fixture has no definitions.
        assert_eq!(staged.0, trace);

        let mut markdown = String::from("> ");
        let mut visible = String::new();
        for event in staged.0 {
            let IntakeEvent::Inline(fragment) = event else {
                continue;
            };
            let InlineContent::Text(ref value) = fragment.content else {
                panic!("expected text in quote");
            };
            let visible_start = visible.len();
            visible.push_str(value);
            let markdown_range = fragment
                .append_markdown_text(&mut markdown)
                .expect("render text fragment");
            if value == "*" {
                let visible_range = visible_start..visible.len();
                let native = fragment
                    .source
                    .source_for_selection(value, 0..value.len())
                    .expect("exact decoded unit");
                assert_eq!(visible_range, 2..3);
                assert_eq!(&visible[visible_range], "*");
                assert_eq!(markdown_range, 4..6);
                assert_eq!(&markdown[markdown_range], "\\*");
                assert_eq!(native, FragmentSource::Decoded(span(4, star_end, source)));
                assert_eq!(
                    &source[4..star_end as usize],
                    if star_end == 9 {
                        b"&#42;".as_slice()
                    } else {
                        b"\\*"
                    }
                );
            }
        }
        assert_eq!(visible, "A * B");
        assert_eq!(&markdown, "> A \\* B");
    }
}

#[test]
fn opaque_markup_keeps_region_precision_even_when_fully_inspected() {
    let source = b"[label](target)";
    let region = FragmentSource::Region(span(0, source.len() as u64, source));
    let fragment = InlineFragment {
        content: InlineContent::OpaqueMarkdown("[label](target)".to_owned()),
        source: region,
    };
    let mut adapter = FixtureAdapter::new(source);
    adapter.events = vec![
        start_part(),
        start_block(1, None, BlockKind::Paragraph, 0),
        IntakeEvent::Inline(fragment.clone()),
        end_block(1, source.len() as u64),
        IntakeEvent::EndPart(PartId(0)),
    ];
    adapter.report.status = ParseStatus::Partial;

    let mut staged = StagedEvents::default();
    let result = dispatch_intake(
        &[&adapter],
        &source_revision(source),
        &mut &source[..],
        &context(),
        &mut staged,
    )
    .expect("fully inspected partial output");
    assert!(matches!(
        result,
        IntakeOutcome::Parsed {
            report: ParseReport {
                status: ParseStatus::Partial,
                coverage: Coverage::FullyInspected,
                ..
            },
            ..
        }
    ));
    let IntakeEvent::Inline(fragment) = &staged.0[2] else {
        panic!("expected the opaque fragment");
    };
    assert_eq!(
        fragment.source.source_for_selection("label", 0..3),
        Some(region)
    );
    assert_eq!(fragment.source.source_for_selection("label", 0..6), None);

    adapter.events[2] = IntakeEvent::Inline(InlineFragment {
        content: fragment.content.clone(),
        source: FragmentSource::Decoded(region.span()),
    });
    assert!(matches!(
        dispatch_intake(
            &[&adapter],
            &source_revision(source),
            &mut &source[..],
            &context(),
            &mut StagedEvents::default(),
        ),
        Err(IntakeError::InvalidInput(message)) if message.contains("requires a region")
    ));
}

#[test]
fn report_coalesces_coverage_before_limiting_ranges_and_caps_diagnostic_bytes() {
    let source = b"0123456789abcdef";
    let mut adapter = FixtureAdapter::new(source);
    adapter.report.status = ParseStatus::Partial;
    adapter.report.coverage = Coverage::InspectedRanges {
        ranges: vec![
            span(10, 11, source),
            span(2, 4, source),
            span(0, 2, source),
            span(3, 5, source),
            span(7, 8, source),
        ],
        truncated: false,
    };
    adapter.report.omitted_diagnostics = 1;
    adapter.report.diagnostics = ["é", "huge", "x", "y"]
        .into_iter()
        .map(|message| Diagnostic {
            part_id: None,
            code: DiagnosticCode::UnsupportedMarkup,
            message: message.to_owned(),
            source: None,
        })
        .collect();
    let mut context = context();
    context.max_coverage_ranges = 2;
    context.max_diagnostics = 2;
    context.max_diagnostic_bytes = 3;

    let IntakeOutcome::Parsed { report, .. } = dispatch_intake(
        &[&adapter],
        &source_revision(source),
        &mut &source[..],
        &context,
        &mut StagedEvents::default(),
    )
    .expect("valid report") else {
        panic!("expected Markdown");
    };
    assert_eq!(
        report.coverage,
        Coverage::InspectedRanges {
            ranges: vec![span(0, 5, source), span(7, 8, source)],
            truncated: true,
        }
    );
    assert_eq!(report.omitted_diagnostics, 3);
    assert_eq!(
        report
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>(),
        ["é", "x"]
    );
}

#[test]
fn writer_boundary_rejects_invalid_nesting_spans_and_headings() {
    let source = b"ab";
    let checks = [
        (
            vec![start_block(1, None, BlockKind::Paragraph, 0)],
            "active part",
        ),
        (
            vec![
                start_part(),
                start_block(1, None, BlockKind::Quote, 0),
                start_block(2, None, BlockKind::Paragraph, 1),
            ],
            "block parent",
        ),
        (
            vec![
                start_part(),
                start_block(1, None, BlockKind::Paragraph, 0),
                end_block(2, 2),
            ],
            "block end",
        ),
        (
            vec![
                start_part(),
                start_block(1, None, BlockKind::Quote, 0),
                start_block(2, Some(1), BlockKind::Paragraph, 1),
                end_block(2, 2),
                end_block(1, 1),
            ],
            "span must enclose",
        ),
        (
            vec![
                start_part(),
                start_block(1, None, BlockKind::Heading { level: 7 }, 0),
            ],
            "heading level",
        ),
        (
            vec![
                start_part(),
                start_block(1, None, BlockKind::Paragraph, 0),
                end_block(1, 3),
            ],
            "completed block span",
        ),
    ];

    for (events, expected_error) in checks {
        let adapter = FixtureAdapter {
            events,
            ..FixtureAdapter::new(source)
        };
        assert!(matches!(
            dispatch_intake(
                &[&adapter],
                &source_revision(source),
                &mut &source[..],
                &context(),
                &mut StagedEvents::default(),
            ),
            Err(IntakeError::InvalidInput(message)) if message.contains(expected_error)
        ));
    }
}

#[test]
fn partial_attempt_requires_a_closed_part_and_respects_the_input_limit() {
    let source = b"abcdef";
    let mut context = context();
    context.max_input_bytes = 3;
    let mut adapter = FixtureAdapter::new(source);
    let revision = source_revision(source);
    let mut staged = StagedEvents::default();
    assert!(matches!(
        dispatch_intake(
            &[&adapter],
            &revision,
            &mut &source[..],
            &context,
            &mut staged
        ),
        Err(IntakeError::LimitExceeded {
            resource: "input bytes"
        })
    ));

    adapter.read_bytes = 3;
    adapter.report.status = ParseStatus::Partial;
    adapter.report.coverage = Coverage::InspectedPrefix { end: 3 };
    adapter.events = vec![
        start_part(),
        start_block(1, None, BlockKind::Paragraph, 0),
        end_block(1, 3),
    ];
    assert!(matches!(
        dispatch_intake(&[&adapter], &revision, &mut &source[..], &context, &mut staged),
        Err(IntakeError::InvalidInput(message)) if message.contains("open part")
    ));

    adapter.events.push(IntakeEvent::EndPart(PartId(0)));
    let result = dispatch_intake(
        &[&adapter],
        &revision,
        &mut &source[..],
        &context,
        &mut StagedEvents::default(),
    )
    .expect("partial parse with closed part");
    assert!(matches!(
        result,
        IntakeOutcome::Parsed {
            report: ParseReport {
                status: ParseStatus::Partial,
                coverage: Coverage::InspectedPrefix { end: 3 },
                ..
            },
            ..
        }
    ));
}

#[test]
fn a_limit_inside_an_open_block_fails_the_attempt() {
    let source = b"> a";
    let mut context = context();
    context.max_blocks = 1;
    let adapter = FixtureAdapter {
        events: vec![
            start_part(),
            start_block(1, None, BlockKind::Quote, 0),
            start_block(2, Some(1), BlockKind::Paragraph, 2),
            end_block(2, 3),
            end_block(1, 3),
            IntakeEvent::EndPart(PartId(0)),
        ],
        ..FixtureAdapter::new(source)
    };
    let mut staged = StagedEvents::default();
    assert!(matches!(
        dispatch_intake(
            &[&adapter],
            &source_revision(source),
            &mut &source[..],
            &context,
            &mut staged,
        ),
        Err(IntakeError::LimitExceeded { resource: "blocks" })
    ));
    assert_eq!(staged.0, adapter.events[..2]);
}

#[test]
fn dispatch_preserves_a_writer_failure() {
    struct RejectWrites;

    impl DocumentSink for RejectWrites {
        fn emit(&mut self, _: IntakeEvent) -> Result<(), IntakeError> {
            Err(IntakeError::Sink(Box::new(io::Error::from(
                io::ErrorKind::BrokenPipe,
            ))))
        }
    }

    let source = b"abc";
    let adapter = FixtureAdapter {
        events: vec![start_part(), IntakeEvent::EndPart(PartId(0))],
        ..FixtureAdapter::new(source)
    };
    assert!(matches!(
        dispatch_intake(
            &[&adapter],
            &source_revision(source),
            &mut &source[..],
            &context(),
            &mut RejectWrites,
        ),
        Err(IntakeError::Sink(error))
            if error.downcast_ref::<io::Error>().is_some_and(|io| io.kind() == io::ErrorKind::BrokenPipe)
    ));
}

const FULL_MARKDOWN: &str = include_str!("fixtures/markdown/full.md");

fn markdown_events(source: &str, context: &ParseContext<'_>) -> Vec<IntakeEvent> {
    let bytes = source.as_bytes();
    let mut input = bytes[..bytes.len().min(3)].chain(&bytes[bytes.len().min(3)..]);
    let mut staged = StagedEvents::default();
    let outcome = dispatch_intake(
        &[&MarkdownAdapter],
        &source_revision(bytes),
        &mut input,
        context,
        &mut staged,
    )
    .expect("valid Markdown stream");
    assert_eq!(
        outcome,
        IntakeOutcome::Parsed {
            format: SourceFormat::Markdown,
            report: ParseReport {
                status: ParseStatus::Complete,
                coverage: Coverage::FullyInspected,
                diagnostics: vec![],
                omitted_diagnostics: 0,
            },
        }
    );
    staged.0
}

fn source_slice(source: &str, span: SourceByteSpan) -> &str {
    &source[span.start() as usize..span.end() as usize]
}

fn block_source<'a>(events: &[IntakeEvent], block: &BlockStart, source: &'a str) -> &'a str {
    let end = events
        .iter()
        .find_map(|event| match event {
            IntakeEvent::EndBlock { id, source_end } if *id == block.id => Some(*source_end),
            _ => None,
        })
        .expect("closed block");
    &source[block.source_start as usize..end as usize]
}

#[test]
fn markdown_adapter_emits_commonmark_and_gfm_structure() {
    let events = markdown_events(FULL_MARKDOWN, &context());
    let mut blocks = events.iter().filter_map(|event| match event {
        IntakeEvent::StartBlock(block) => Some(&block.kind),
        _ => None,
    });
    assert_eq!(blocks.next(), Some(&BlockKind::Heading { level: 1 }));
    assert_eq!(blocks.next(), Some(&BlockKind::Heading { level: 2 }));
    let blocks: Vec<_> = blocks.collect();
    for expected in [
        BlockKind::Quote,
        BlockKind::List {
            start: Some(3),
            tight: true,
        },
        BlockKind::ListItem {
            checked: Some(true),
        },
        BlockKind::ListItem {
            checked: Some(false),
        },
        BlockKind::Table {
            alignments: vec![
                TableAlignment::Left,
                TableAlignment::Right,
                TableAlignment::Center,
            ],
        },
        BlockKind::TableHead,
        BlockKind::TableRow,
        BlockKind::TableCell,
        BlockKind::Code {
            language: Some("text".into()),
            meta: Some("example".into()),
        },
        BlockKind::Code {
            language: None,
            meta: None,
        },
        BlockKind::ThematicBreak,
        BlockKind::RawMarkup,
    ] {
        assert!(blocks.contains(&&expected), "missing {expected:?}");
    }
    let inlines: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            IntakeEvent::Inline(fragment) => Some(&fragment.content),
            _ => None,
        })
        .collect();
    for expected in [
        InlineContent::Open(InlineMarkup::Emphasis),
        InlineContent::Open(InlineMarkup::Strong),
        InlineContent::Open(InlineMarkup::Strikethrough),
        InlineContent::Code("code".into()),
        InlineContent::SoftBreak,
        InlineContent::HardBreak,
        InlineContent::OpaqueMarkdown("<span>".into()),
    ] {
        assert!(inlines.contains(&&expected), "missing {expected:?}");
    }
    assert!(inlines.iter().any(|content| {
        matches!(content, InlineContent::Text(value) if value.contains("[label][missing]"))
    }));
}

#[test]
fn markdown_references_preserve_duplicates_and_select_the_first_definition() {
    let events = markdown_events(FULL_MARKDOWN, &context());
    let mut reference = None;
    let mut definitions = Vec::new();
    let mut footnote = None;
    let mut footnote_block = None;
    for event in &events {
        match event {
            IntakeEvent::Inline(InlineFragment {
                content:
                    InlineContent::Open(InlineMarkup::Link(LinkTarget::Reference {
                        identifier,
                        definition,
                    })),
                source,
            }) if identifier == "release" => {
                assert!(definitions.is_empty(), "release reference is forward");
                assert!(source_slice(FULL_MARKDOWN, source.span()).ends_with("[release]"));
                assert!(reference.is_none_or(|prior| prior == *definition));
                reference = Some(*definition);
            }
            IntakeEvent::StartBlock(
                block @ BlockStart {
                    kind: BlockKind::LinkDefinition { identifier, .. },
                    ..
                },
            ) if identifier == "release" => {
                definitions.push(block);
            }
            IntakeEvent::Inline(InlineFragment {
                content:
                    InlineContent::FootnoteReference {
                        identifier,
                        definition,
                    },
                source,
            }) if identifier == "note" => {
                assert_eq!(source_slice(FULL_MARKDOWN, source.span()), "[^note]");
                footnote = Some(*definition);
            }
            IntakeEvent::StartBlock(
                block @ BlockStart {
                    kind: BlockKind::FootnoteDefinition { .. },
                    ..
                },
            ) => {
                footnote_block = Some(block);
            }
            _ => {}
        }
    }
    let [first, duplicate] = definitions.as_slice() else {
        panic!("both release definitions should survive");
    };
    assert_eq!(reference, Some(first.id));
    assert_ne!(first.id, duplicate.id);
    assert_eq!(
        block_source(&events, first, FULL_MARKDOWN),
        "[release]: https://example.com/releases/v1 \"Release v1\""
    );
    assert_eq!(
        block_source(&events, duplicate, FULL_MARKDOWN),
        "[RELEASE]: https://example.com/releases/duplicate \"Later definition\""
    );
    let footnote_block = footnote_block.expect("footnote definition");
    assert_eq!(footnote, Some(footnote_block.id));
    assert_eq!(
        block_source(&events, footnote_block, FULL_MARKDOWN),
        "[^note]: Keep the native citation for this note.\n\n    The note has a second paragraph.\n"
    );
    assert!(events.iter().any(|event| matches!(
        event, IntakeEvent::StartBlock(BlockStart {
            kind: BlockKind::LinkDefinition { identifier, .. }, ..
        }) if identifier == "unused"
    )));
}

#[test]
fn markdown_url_selection_uses_the_text_between_zero_width_markers() {
    let events = markdown_events(FULL_MARKDOWN, &context());
    for (label, region) in [
        (
            "https://example.com/releases",
            "https://example.com/releases",
        ),
        ("https://example.com/status", "<https://example.com/status>"),
    ] {
        let open = events
            .iter()
            .position(|event| {
                matches!(event,
                    IntakeEvent::Inline(InlineFragment {
                        content: InlineContent::Open(InlineMarkup::Link(LinkTarget::Inline {
                            destination, ..
                        })),
                        source: FragmentSource::Region(span),
                    }) if destination == label && source_slice(FULL_MARKDOWN, *span) == region
                )
            })
            .expect("link with region evidence");
        let [
            IntakeEvent::Inline(open),
            IntakeEvent::Inline(text),
            IntakeEvent::Inline(close),
        ] = &events[open..open + 3]
        else {
            panic!("expected open, label, close")
        };
        assert_eq!(close.content, InlineContent::Close);
        assert_eq!(open.source, close.source);
        let mut visible = String::new();
        assert_eq!(open.append_markdown_text(&mut visible), None);
        assert!(visible.is_empty());
        assert_eq!(text.content, InlineContent::Text(label.into()));
        let source = text
            .source
            .source_for_selection(label, 8..19)
            .expect("URL host citation");
        assert!(matches!(source, FragmentSource::Verbatim(_)));
        assert_eq!(source_slice(FULL_MARKDOWN, source.span()), "example.com");
        assert_eq!(close.append_markdown_text(&mut visible), None);
        assert!(visible.is_empty());
    }
}

#[test]
fn markdown_image_alt_selection_keeps_decoded_and_region_evidence() {
    let events = markdown_events(FULL_MARKDOWN, &context());
    let open = events
        .iter()
        .position(|event| {
            matches!(event,
                IntakeEvent::Inline(InlineFragment {
                    content: InlineContent::Open(InlineMarkup::Image(LinkTarget::Reference {
                        identifier, ..
                    })),
                    ..
                }) if identifier == "diagram"
            )
        })
        .expect("image reference");
    let IntakeEvent::Inline(InlineFragment {
        content: InlineContent::Open(InlineMarkup::Image(LinkTarget::Reference { definition, .. })),
        source,
    }) = events[open]
    else {
        panic!("image reference")
    };
    assert_eq!(
        source_slice(FULL_MARKDOWN, source.span()),
        "![A &#42; A][diagram]"
    );
    let fragments = &events[open + 1..open + 4];
    for (event, visible, native) in [
        (&fragments[0], "A ", "A "),
        (&fragments[1], "*", "&#42;"),
        (&fragments[2], " A", " A"),
    ] {
        let IntakeEvent::Inline(fragment) = event else {
            panic!("alt text")
        };
        assert_eq!(fragment.content, InlineContent::Text(visible.into()));
        let native_source = fragment
            .source
            .source_for_selection(visible, 0..visible.len())
            .expect("alt source");
        assert_eq!(source_slice(FULL_MARKDOWN, native_source.span()), native);
        if visible == "*" {
            assert!(matches!(native_source, FragmentSource::Decoded(_)));
        }
    }
    assert!(
        matches!(events[open + 4], IntakeEvent::Inline(InlineFragment {
        content: InlineContent::Close,
        source: close,
    }) if close == source)
    );
    let definition = events
        .iter()
        .find_map(|event| match event {
            IntakeEvent::StartBlock(block) if block.id == definition => Some(block),
            _ => None,
        })
        .expect("matching definition");
    assert_eq!(
        block_source(&events, definition, FULL_MARKDOWN),
        "[diagram]: images/launch.png \"Launch diagram\""
    );

    let rich = "![**A** `*` A](diagram.png)";
    let events = markdown_events(rich, &context());
    assert!(events.iter().any(|event| matches!(
        event, IntakeEvent::Inline(InlineFragment {
            content: InlineContent::Text(value),
            source: FragmentSource::Region(span),
        }) if value == "A * A" && source_slice(rich, *span) == rich
    )));
}

#[test]
fn markdown_checks_byte_and_block_limits_before_emitting() {
    let bytes = b"[a][r]\n\n[r]: /first\n";
    for (context, resource) in [
        (
            ParseContext {
                max_input_bytes: 5,
                ..context()
            },
            "input bytes",
        ),
        (
            ParseContext {
                max_buffered_text_bytes: 5,
                ..context()
            },
            "buffered text bytes",
        ),
        (
            ParseContext {
                max_blocks: 1,
                ..context()
            },
            "blocks",
        ),
    ] {
        let mut staged = StagedEvents::default();
        let mut input = &bytes[..];
        assert!(matches!(
            dispatch_intake(
                &[&MarkdownAdapter], &source_revision(bytes), &mut input, &context, &mut staged,
            ),
            Err(IntakeError::LimitExceeded { resource: actual }) if actual == resource
        ));
        assert!(staged.0.is_empty());
        if resource != "blocks" {
            assert_eq!(input, &bytes[5..], "limited probe only");
        }
    }

    let boundary = ParseContext {
        max_input_bytes: bytes.len() as u64,
        max_buffered_text_bytes: bytes.len(),
        max_blocks: 2,
        ..context()
    };
    markdown_events(std::str::from_utf8(bytes).unwrap(), &boundary);

    let large = vec![b'x'; 64 * 1024 + 1];
    let mut input = large.as_slice();
    let mut staged = StagedEvents::default();
    let result = dispatch_intake(
        &[&MarkdownAdapter],
        &source_revision(&large),
        &mut input,
        &ParseContext {
            max_buffered_text_bytes: large.len(),
            ..context()
        },
        &mut staged,
    );
    assert!(matches!(
        result,
        Err(IntakeError::LimitExceeded {
            resource: "Markdown tree input bytes"
        })
    ));
    assert!(staged.0.is_empty());
}

#[test]
fn sink_validates_references_even_when_a_partial_attempt_is_closed() {
    let source = b"[a][r]\n\n[r]: /first\n[R]: /later\n";
    let marker = FragmentSource::Region(span(0, 6, source));
    let link = |identifier: &str, definition| {
        IntakeEvent::Inline(InlineFragment {
            content: InlineContent::Open(InlineMarkup::Link(LinkTarget::Reference {
                identifier: identifier.into(),
                definition: BlockId(definition),
            })),
            source: marker,
        })
    };
    let definition = |destination: &str| BlockKind::LinkDefinition {
        identifier: "r".into(),
        destination: destination.into(),
        title: None,
    };
    let valid = vec![
        start_part(),
        start_block(1, None, BlockKind::Paragraph, 0),
        link("r", 2),
        text("a", FragmentSource::Verbatim(span(1, 2, source))),
        IntakeEvent::Inline(InlineFragment {
            content: InlineContent::Close,
            source: marker,
        }),
        end_block(1, 6),
        start_block(2, None, definition("/first"), 8),
        end_block(2, 19),
        start_block(3, None, definition("/later"), 20),
        end_block(3, 31),
        IntakeEvent::EndPart(PartId(0)),
    ];

    let check = |status, events| {
        let mut adapter = FixtureAdapter {
            events,
            ..FixtureAdapter::new(source)
        };
        adapter.report.status = status;
        dispatch_intake(
            &[&adapter],
            &source_revision(source),
            &mut source.as_slice(),
            &context(),
            &mut StagedEvents::default(),
        )
    };

    for status in [ParseStatus::Complete, ParseStatus::Partial] {
        check(status, valid.clone()).expect("closed attempt with a resolved forward reference");
        let mut missing = valid.clone();
        missing.drain(6..10);
        let mut duplicate = valid.clone();
        duplicate[2] = link("r", 3);
        let mut wrong_identifier = valid.clone();
        wrong_identifier[2] = link("wrong", 2);
        let mut wrong_kind = valid.clone();
        wrong_kind.splice(
            2..5,
            [IntakeEvent::Inline(InlineFragment {
                content: InlineContent::FootnoteReference {
                    identifier: "r".into(),
                    definition: BlockId(2),
                },
                source: marker,
            })],
        );
        for events in [missing, duplicate, wrong_identifier, wrong_kind] {
            assert!(matches!(
                check(status, events),
                Err(IntakeError::InvalidInput(message)) if message.contains("first matching definition")
            ));
        }
    }
}

#[test]
fn sink_rejects_invalid_inline_structure() {
    let source = b"*a*";
    let native = span(0, 3, source);
    let region = FragmentSource::Region(native);
    let open = |source| {
        IntakeEvent::Inline(InlineFragment {
            content: InlineContent::Open(InlineMarkup::Emphasis),
            source,
        })
    };
    let close = |source| {
        IntakeEvent::Inline(InlineFragment {
            content: InlineContent::Close,
            source,
        })
    };
    for (events, problem) in [
        (vec![close(region)], "inline close"),
        (
            vec![open(FragmentSource::Verbatim(native))],
            "requires a region",
        ),
        (
            vec![open(region), close(FragmentSource::Verbatim(native))],
            "inline close",
        ),
        (vec![open(region), end_block(1, 3)], "open inline markup"),
        (
            vec![
                open(region),
                start_block(2, Some(1), BlockKind::Paragraph, 1),
            ],
            "inside inline markup",
        ),
    ] {
        let adapter = FixtureAdapter {
            events: [
                vec![start_part(), start_block(1, None, BlockKind::Paragraph, 0)],
                events,
            ]
            .concat(),
            ..FixtureAdapter::new(source)
        };
        assert!(matches!(
            dispatch_intake(
                &[&adapter], &source_revision(source), &mut source.as_slice(), &context(),
                &mut StagedEvents::default(),
            ),
            Err(IntakeError::InvalidInput(message)) if message.contains(problem)
        ));
    }
}

#[test]
#[ignore = "Run in isolation with a peak RSS measurement"]
fn markdown_dense_inline_memory_fixture() {
    const LINE: &str = "A *é* [link](dst) **x** ~~old~~ plain text.\n\n";
    const BYTES: usize = 64 * 1024;

    #[derive(Default)]
    struct CountEvents(usize);

    impl DocumentSink for CountEvents {
        fn emit(&mut self, _: IntakeEvent) -> Result<(), IntakeError> {
            self.0 += 1;
            Ok(())
        }
    }

    let mut source = LINE.repeat(BYTES / LINE.len());
    source.extend(std::iter::repeat_n('x', BYTES - source.len()));
    let bytes = source.as_bytes();
    let mut sink = CountEvents::default();
    let result = dispatch_intake(
        &[&MarkdownAdapter],
        &source_revision(bytes),
        &mut source.as_bytes(),
        &ParseContext {
            max_input_bytes: BYTES as u64,
            max_buffered_text_bytes: BYTES,
            max_blocks: BYTES as u64,
            ..context()
        },
        &mut sink,
    )
    .expect("dense Markdown at the supported limit");
    assert!(matches!(
        result,
        IntakeOutcome::Parsed {
            report: ParseReport {
                status: ParseStatus::Complete,
                ..
            },
            ..
        }
    ));
    assert!(sink.0 > 25_000);
    eprintln!("input_bytes={} events={}", bytes.len(), sink.0);
}

#[test]
fn markdown_rejects_extreme_container_prefix_runs_before_emitting() {
    for prefix in [">", "- ", "1. > "] {
        let source = format!("{}x", prefix.repeat(1025));
        let bytes = source.as_bytes();
        let mut staged = StagedEvents::default();
        assert!(matches!(
            dispatch_intake(
                &[&MarkdownAdapter],
                &source_revision(bytes),
                &mut source.as_bytes(),
                &ParseContext {
                    max_buffered_text_bytes: bytes.len(),
                    ..context()
                },
                &mut staged,
            ),
            Err(IntakeError::LimitExceeded {
                resource: "Markdown container prefixes per line"
            })
        ));
        assert!(staged.0.is_empty());
    }
}
