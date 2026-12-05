use std::io::{self, Read};

use rustybrain::{
    BlockId, BlockKind, BlockStart, Coverage, Diagnostic, DiagnosticCode, DocumentAdapter,
    DocumentSink, FragmentSource, InlineContent, InlineFragment, IntakeError, IntakeEvent,
    IntakeOutcome, LibraryId, ParseContext, ParseReport, ParseStatus, Part, PartId, RevisionId,
    SourceByteSpan, SourceFormat, SourceId, SourceProbe, SourceRevision, dispatch_intake,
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
        let adapter = FixtureAdapter {
            events: trace.to_vec(),
            ..FixtureAdapter::new(source)
        };
        let mut staged = StagedEvents::default();
        dispatch_intake(
            &[&adapter],
            &source_revision(source),
            &mut &source[..],
            &context(),
            &mut staged,
        )
        .expect("nested quote accepted");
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
