# Document Adapter and Internal Representation Design

Rustybrain intake converts an immutable source revision into a Markdown-based document package. Markdown carries the readable content. A typed manifest carries structure, evidence locations, tables, and asset references. Together they preserve enough information for a person to read the document and for an agent to recover the exact evidence behind a later search result or claim.

The first implementation has two components: a **document type adapter** and the **internal representation** it produces. Vector chunking and graph fact extraction will be the first downstream consumers. Each will read the same package independently. A future consumer can add another representation without teaching every adapter about it.

```mermaid
flowchart LR
    Source["Exact source revision"] --> Adapter["Document type adapter"]
    Adapter --> Package["Markdown and typed manifest"]
    Package -. later .-> Search["Passages and vector index"]
    Package -. later .-> Graph["Entities and cited fact observations"]
    Package -. later .-> Other["Other representations"]
```

## Scope and format coverage

A source revision is an exact file, captured web response, exported provider document, or typed dataset snapshot. The intake needs a place for every input it receives, even when its contents are unsupported, inaccessible, or only partly recoverable. Format support is a property of an adapter and its capabilities. Citation precision follows the evidence that adapter can actually recover.

The same representation must accommodate prose, slides, scanned pages, spreadsheets, standalone images, compound files, and future media. A known type uses typed records shared across formats. A format-specific item can use a versioned extension with an artifact reference and an optional readable fallback. An unrecognized file can still retain its original bytes, identity, and an `unsupported` status. This keeps the format open to new adapters while giving consumers a predictable contract.

## Source acquisition and document adapters

**Source acquisition** resolves the input, assigns it to the library, and captures the exact revision. It is responsible for reading a local file, downloading a provider snapshot, storing a web response, or capturing database results. It records the stable source item ID, content checksum, and provider revision or timestamp when available. For an online source, the original link can be offered alongside the retained revision. The acquisition layer owns provider credentials and access checks.

**A document type adapter** receives a readable handle to that captured input, plus format hints, parser options, and processing limits. It inspects the content to identify the format, parses its native structure, and emits typed records with source locators. A shared writer renders the Markdown, builds its byte ranges, and validates the package. This keeps Markdown formatting, identity, and validation consistent across adapters. Adapters can call shared OCR, image, and rendering capabilities through explicit interfaces when they need them.

The division matters for Google Docs. A connector can capture the native API response or a DOCX export. The first can preserve provider-native document structure and positions. The second uses the DOCX adapter and cites that retained export. Both produce the same internal document records. The chosen input and its actual citation precision travel with the revision. [Google Docs structure](https://developers.google.com/workspace/docs/api/concepts/structure)

An adapter should emit blocks and assets as it processes logical units such as pages or sheets. The writer can stage artifacts and append Markdown incrementally. An adapter may need seekable input for some formats. That is a capability of the input handle, independent of the source connector. Parsing a large workbook should fit within a declared memory budget even when the original file and the completed package are both large.

The Rust interface can start with a format probe and a synchronous parse method. The caller supplies the bounded reader and sink. CPU scheduling and subprocess isolation can wrap this interface at the execution layer.

```rust
pub trait DocumentAdapter {
    fn probe(&self, source: &SourceProbe<'_>) -> Option<SourceFormat>;

    fn parse(
        &self,
        revision: &SourceRevision,
        input: &mut dyn std::io::Read,
        context: &ParseContext<'_>,
        output: &mut dyn DocumentSink,
    ) -> Result<ParseReport, IntakeError>;
}
```

The dispatcher uses a bounded probe and replays its bytes before the remainder of the input, so `parse` starts at byte zero even with a non-seekable reader. A recognized media type takes precedence over the filename extension, followed by generic text detection. `ParseContext` supplies resource limits and cancellation.

The first sink accepts ordered part and block boundaries and inline content with source mappings. It validates nesting, heading levels, and completed source spans. Verbatim text maps byte for byte. A decoded unit such as `&#42;` maps to its entire source span. Opaque markup carries region precision. A successful partial import closes every part and block. The report distinguishes representation completeness from byte coverage and keeps diagnostic bytes and coverage ranges bounded. Unlisted ranges in a truncated coverage report are unknown. The caller stages sink writes until the stream is accepted. The package writer owns final serialization and sealing.

### Markdown intake

`MarkdownAdapter` handles UTF-8 CommonMark, GFM, and GitHub-style footnotes. It emits link and image labels between zero-width structural events, keeps raw HTML as opaque markup, and preserves duplicate definitions as source blocks. A reference points to the first matching definition of its kind in source order. The sink validates those links before accepting either a complete or a partial report. Text fragments carry exact byte ranges for verified literal text and escapes or entities. If the parser exposes only a flattened label and the adapter cannot verify its mapping, the citation uses the enclosing image region.

The adapter checks both caller byte limits before buffering. It also caps Markdown input at 64 KiB and checks for more than 1,024 potential quote or list markers in one line's prefix before building the syntax tree. The prefix check is conservative and can also catch literal runs of those markers. In release builds with `markdown` 1.0.0 on Apple silicon, the 64 KiB dense-inline fixture used 42–50 MiB peak process RSS over three runs. A similarly sized dense GFM table used 142–145 MiB. Input size and peak process memory are separate budgets. The supported size is provisional until the parser is qualified for larger documents. Run the isolated fixture with `cargo test --release --test intake markdown_dense_inline_memory_fixture -- --ignored --exact --nocapture`.

### Plain-text intake

`PlainTextAdapter` reads UTF-8 within the caller's input and buffered-text budgets. Blank lines and lines of spaces or tabs separate paragraphs. An initial UTF-8 BOM is skipped with the original byte offsets preserved. Literal text carries verbatim evidence. Within a paragraph, LF carries verbatim break evidence, and CRLF and bare CR carry decoded break evidence for the exact original bytes. See the [plain-text intake tests](../tests/intake.rs).

## The document package

| Component | Contract |
| --- | --- |
| `original.bin` | The first package format retains the exact captured input at this fixed member path. The source revision records its length and SHA-256. |
| `content.md` | Canonical readable text for one representation. Version 1 preserves existing Markdown syntax and normalizes line endings to LF. For plain text, it renders ordered paragraphs and escapes Markdown punctuation. |
| `manifest.json` | Versioned root for identities, structure, locators, coverage, and Markdown ranges. The producing profile records the selected source format, adapter version, renderer version, and options fingerprint. Small packages can inline these records. Large packages reference indexed metadata segments. |
| `seal` | The 32-byte SHA-256 of the persisted manifest. Files and seal are written into a staged directory before installation. The catalog registers the manifest digest and verified anchor IDs. |
| Asset payloads | Retained images, page renders, crops, and other binary artifacts. The manifest references them by scoped handles. |
| Structured payloads | Typed table grids and other data whose semantics exceed what Markdown can express. Small payloads can be inline. Large payloads use references with format, size, and checksum. |

The package is a logical unit. A local inspector can write it as a directory. A deployment can store its components in MariaDB and file or object storage. Artifacts are staged, validated, and sealed together. The manifest records artifact hashes. The seal records the manifest hash outside the manifest itself. Consumers read only sealed packages. A package can expose a separately generated HTML or PDF preview using the same anchors.

The first local inspector uses `MariaDbCatalog::import_package` and `MariaDbCatalog::open_evidence`. The writer validates visible text and source mappings when sealing. The v1 reader checks the original's length and digest, the Markdown digest, and the registered manifest digest. It checks the geometry of the sealed byte mappings and uses them directly to resolve evidence. The inspector restart test replaces both original input files and checks the returned bytes and precision in a new process. [Inspector acceptance test](../src/catalog/tests.rs)

Import checks cancellation through catalog registration, including after a grant lock wait and immediately before starting the commit. An observed cancellation rolls back the registration. Once commit begins, cancellation cannot withdraw the import. An interrupted installation or registration can leave its sealed directory on disk. On Unix, before returning a package for registration, the writer syncs each directory from the parent of the installed package through the configured package root. An identical retry verifies the existing seal and repeats those syncs. Give a corrected artifact a fresh package directory so it can register without replacing an existing seal. MariaDB is the authority on whether an installed package has a registered representation.

**Bounded citation reads are the target for large packages.** Given an anchor ID, the reader will locate its metadata and fetch the excerpt bytes or retained crop directly. Index by anchor and part, and keep the root and individual reads bounded. The writer can flush completed segments while preserving global byte offsets into the logical `content.md`. Link independently fetched metadata and content segments to the seal through their hashes so the reader can verify a partial read. The index format and size cutoff can follow inspector measurements. Fetching an entire original for download or native viewing is a separate operation.

Use CommonMark with the GFM table extension for small, rectangular previews. Emit text, headings, lists, quotations, fenced code, footnote labels, and relative asset references in a consistent style. Keep complex tables, chart data, formulas, and native locations in the manifest or structured payloads. A large table can render as a short labeled preview carrying a reference to its complete payload. Text extraction and rendering preserve content as evidence. Client renderers treat it as untrusted input and apply their link, image, and HTML policies. [CommonMark](https://spec.commonmark.org/0.31.2/) · [GFM tables](https://github.github.com/gfm/#tables-extension-)

The packages are generated artifacts. Regenerating the Markdown or changing a block creates a new representation with new offsets. An edited Markdown file can be imported as a new source revision when the user intends to change the source.

## The typed model

| Record | Purpose |
| --- | --- |
| `SourceRevision` | Library and source identity, immutable revision, source media type, original artifact, content checksum, and optional provider metadata. |
| `Representation` | Package ID, schema version, adapter and renderer versions, options fingerprint, source revision, and artifact hashes. |
| `Part` | A stable container within the revision, such as a page, slide, sheet, message body, attachment, or media track. May refer to a retained render and its coordinate system. |
| `Block` | An ordered node with ID, parent, kind, roles, source anchors, and optional Markdown range. Text kinds cover headings, paragraphs, lists, code, quotations, and notes. Other kinds include tables, figures, formulas, attachment references, and versioned extensions. |
| `Asset` and `Placement` | Asset identity, media type, checksum, and stored payload. Each placement records where that asset appears and which captions or nearby blocks belong to it. |
| `Table` | A source-backed grid, merges, headers, cell observations, and optional table metadata. A manifest reference can address the full table or a particular cell or range. |
| `Anchor` | A precise source locator with origin and precision. A block can carry several anchors when the evidence spans multiple pieces of the source. |
| `Diagnostics` | Coverage by part, region, and attempted capability, with the unit inspected, known omissions, reasons, and expected count when established. |

Logical order and physical location need separate fields. A paragraph can span two PDF pages, a chart may belong to a Word heading but be rendered elsewhere on the page, and a spreadsheet may contain two tables with notes between them. Record the best available logical order and keep alternative or uncertain positions in diagnostics. A preview or passage can use the ordered tree and then open any referenced physical location.

Keep text that the adapter recovers distinct from OCR, inferred structure, model-generated descriptions, and renderer-generated labels. Record the producing step and its version. A model description can help find an image. The underlying crop supplies the evidence for a claim about that image. OCR is evidence tied to a region, with any recognition uncertainty carried alongside it. Format-specific metadata belongs on its own record so it can be read without interpreting human-facing Markdown.

## Source anchors and ranges

Use independent address spaces for visible text, serialized Markdown, and the original source.

- **Markdown ranges** are half-open UTF-8 byte offsets into the exact sealed `content.md` bytes. The writer assigns them after escaping and rendering. Both writing and reopening validate bounds and UTF-8 character boundaries. A stored block carries its completed source and Markdown spans alongside its IDs and kind.
- **Visible ranges** are half-open UTF-8 byte offsets in the block's visible text. Selection runs relate visible ranges and their emitted Markdown bytes to original evidence. Literal runs can merge while their mappings remain byte-for-byte. A decoded unit can map the visible text to its whole original span. Renderer-generated syntax occupies Markdown bytes outside selectable runs.
- **Native locators** carry an explicit type, revision, part, and source-specific coordinates. A Google Docs text range may use UTF-16 code units. A DOCX text range can refer to a paragraph and an offset into its captured text. PDF polygons can refer to a page in a specified coordinate system. Spreadsheet locators identify a sheet and cell or range. Native coordinate units are stored explicitly and converted by the resolver. [Google Docs index units](https://developers.google.com/workspace/docs/api/concepts/structure) · [Web Annotation selectors](https://www.w3.org/TR/annotation-model/#selectors)

| Locator | Minimum retained address |
| --- | --- |
| Text or HTML | Snapshot and logical block or element path. Add an exact quote, offsets, and surrounding text when available. HTML anchors resolve against the retained DOM or snapshot. |
| Word or Google Docs | Native document part and paragraph or element range. Store page and highlight geometry only for a specific retained render with a verified mapping. |
| PDF | Page index and one or more rectangles or polygons for a text span, table region, or figure. Store page size, crop, rotation, and the transform used by the renderer. |
| PowerPoint | Slide ID and ordinal. Add a shape, chart, picture placement, or crop when available. Notes have their own container and locator. |
| Workbook or CSV | Stable sheet identifier where the provider has one, sheet label, and cell or A1 range. CSV uses logical record and column, plus line span when the parser can track it. |
| Media or attachment | Asset or attachment identity. A media locator can add an image region, frame, or time interval when supported. Compound documents keep the path through the containing parts. |

For page or image anchors, use normalized top-left coordinates in the retained preview space and store its relation to the original page or pixels. For text anchors, keep a quote or original extracted fragment when possible. Each span-map entry relates a Markdown byte interval to one or more native fragments. An exact selection can cover several styled runs if the map verifies each fragment. A quote match must identify its occurrence within the recorded location. When a quote is ambiguous or a selection includes renderer-added punctuation, expose the mapped fragments and any unmapped portions. Open a verified enclosing region at its stated precision if available, otherwise return `unresolved`. Resolve citations only against their recorded revision and representation.

A package-scoped evidence key identifies the library, source revision, representation, and anchor. Outside the service it can be an opaque ID. A resolver must check access to the source revision and any assets it opens. Stable source IDs survive renames when the connector can track them. Anchors stay valid within the retained revision and representation that created them.

For plain source `A!B`, serialized Markdown `A\!B` has a generated backslash at bytes `1..2`. Its run for `!B` maps visible bytes `1..3` and Markdown bytes `2..4` to original bytes `1..3`. Selecting `B` at Markdown bytes `3..4` therefore reopens original bytes `2..3`. A selected `*` decoded from `&#42;` reopens the whole entity.

### Resolving native evidence

Public import writes v2 packages for Markdown and DOCX. Plain text continues to use v1. An identical retry of an installed v1 Markdown package reuses its seal, and historical citations open through their original package reader.

For a registered v2 package, the catalog resolves its immutable citation selection, checks the seal, and groups native requests by container. A resolver sees one batch per container and completes each batch-local request exactly once. The caller receives fragments in selection order even when the resolver completes requests in a different order. Every batch must succeed and the current library grant must still be valid before the reader releases the staged fragments.

Reads of verified package members, decoder expansion, and returned payload bytes share one per-citation limit. Reading a 1 KiB member, expanding 4 KiB, and returning 100 bytes uses 5,220 bytes of that limit, in addition to separately read package metadata. The payloads also use 100 bytes of the shared output limit. A verified member cached within the lookup is charged once for reading. Live text held during projection has a separate cap.

### DOCX locator and resolver

The first DOCX milestone covers headings and body paragraphs. The locator carries the canonical OPC part name, a zero-based paragraph index, and a half-open UTF-8 byte range in that paragraph's reconstructed text. Resolve the main part through the package's internal office-document relationship. Count direct body paragraphs in XML order, including empty paragraphs and headings. The sealed package supplies the verified source revision for that address. [Rust evidence types](../src/evidence.rs) · [WordprocessingML structure](https://learn.microsoft.com/en-us/office/open-xml/word/structure-of-a-wordprocessingml-document) · [Open Packaging Conventions](https://learn.microsoft.com/en-us/previous-versions/windows/desktop/opc/open-packaging-conventions-overview)

The adapter and resolver use the same versioned paragraph projection. Read supported runs in document order, decode the character data in each `w:t`, honor `xml:space`, and concatenate runs without adding separators. Project `w:tab` to a tab and text-wrapping breaks and carriage returns to LF. Formatting is carried separately for Markdown rendering. Record omissions in coverage when the projection encounters unsupported content. [WordprocessingML whitespace](https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.wordprocessing.texttype.space?view=openxml-3.0.1) · [WordprocessingML line breaks](https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.wordprocessing.break?view=openxml-3.0.1)

The resolver checks current library access through the existing citation lookup and verifies the seal and retained DOCX digest. It opens the named archive member, walks to the recorded paragraph, and checks the stored range against the reconstructed paragraph's bounds and UTF-8 boundaries. It translates a Markdown selection using the sealed selection runs and returns fragments in selection order. Adjacent native ranges in the same paragraph merge when only formatting separates them. An omission between mapped pieces keeps them separate even if the projected ranges touch. A selection over generated formatting returns an empty list. An invalid native locator returns an error.

The DOCX package uses a native locator and records its paragraph projection version. During resolution that version selects the reconstruction rules for the retained original. A later change to whitespace or break handling introduces a new projection version. For `DocxText` the resolved bytes are UTF-8 from the verified paragraph projection. For `SourceBytes` the bytes are slices of the retained original, including an entire encoded entity when the source precision is decoded. MariaDB binds citations to representation and anchor IDs. The reader dispatches by manifest version. The [frozen version 1 fixtures](../tests/fixtures/package-v1/README.md) exercise the same resolver entry point with sealed Markdown and plain text.

#### DOCX adapter projection

The import helper projects the main part into ordered paragraphs before the package writer renders Markdown. Each paragraph carries its index among direct body paragraphs, a paragraph or heading kind, its reconstructed UTF-8 text, and ordered inline items. Text items mark styled ranges. An omission holds a zero-width position in the paragraph so the package writer and resolver can preserve an evidence boundary even when the ranges on either side touch. Empty paragraphs keep their indexes. The projection carries the producing version, scoped coverage, completion status, and bounded diagnostics.

The package import route selects DOCX before applying a whole-input UTF-8 decode. The captured archive uses the caller's input limit. Expanded XML has a separate cumulative byte limit, charged on actual output from decompression, including read-ahead and internal metadata reads. In the main part, the reader checks character data against the live-text allowance before passing it to the XML event parser, including whitespace that projection may trim and text in CDATA. It checks the remaining allowance when accumulating a Word text element across XML events. The retained paragraph limit counts empty paragraphs, and an independent inline-item limit counts text runs and omissions even when they carry few or zero bytes. Only the main document part and internal metadata required for projecting headings and text are read.

The first scope uses regular and directly applied bold text, paragraph headings, tabs, and line breaks. Named character styles report partial formatting fidelity and preserve the run's text and offsets. Unsupported text-bearing structures report partial representation and establish an omission boundary at their position. For body-level coverage, count direct body elements in XML order, including tables. These are different from the paragraph indexes used by Word locators. Report inspected, skipped, or unknown half-open body-element ranges for the body-paragraph text capability in the main part. An inspected paragraph can still contain inline omissions. Bound the number of coverage ranges with `max_coverage_ranges` independently of diagnostic count and bytes. Unlisted ranges are unknown, including after coverage truncation. Keep `Diagnostic.source` empty when the adapter has only a native location.

`DocxAdapter::project()` collects the bounded body projection. `project_paragraph()` checks the locator's part and UTF-8 range and stops after reconstructing the requested paragraph. Both call the same V1 reconstruction. The targeted call can finish within an expansion budget too small for full import. The retained archive may still be hashed in full for integrity. [Adapter implementation](../src/docx_adapter/parser.rs) · [Projection tests](../tests/docx_projection.rs)

The native package writer stores Word locators with the Markdown and visible-text ranges. It places leading and trailing whitespace outside strong-emphasis delimiters and inserts empty inline comments where punctuation would prevent emphasis from parsing. The delimiters and comments are generated gaps. Renderer version 2 encodes manual breaks as `&#10;` so reparsing keeps the newline and continuation spaces inside the same paragraph or heading. The entity maps as a unit to the native newline. A formatting boundary preserves continuity between adjacent native text ranges.

Clients that display a verified package as HTML can call `PackageManifestV2::render_html` with its sealed Markdown. For Word, it renders paragraphs, headings, and strong emphasis from the sealed block text and annotations. It emits `<br>` for a manual break, preserves leading spaces on the continuation, and escapes Word text as HTML. Markdown delimiter comments are absent from this preview. For Markdown input the renderer uses GFM with source HTML escaped. The acceptance test checks the HTML output, reparses the Markdown against the sealed blocks and annotations, and opens citations through the catalog.

#### DOCX acceptance fixture

The main part is `/word/document.xml`. Body paragraph 0 is a heading and paragraph 1 is empty. Body paragraph 2 reconstructs to `alpha beta | 🦀 | alpha beta!`. Its four runs contain `alpha beta | 🦀 | `, `alpha `, bold `beta`, and `!`. Mark the significant spaces in the fixture with `xml:space="preserve"`.

| Expected evidence | Part | Paragraph index | UTF-8 byte range | Excerpt |
| --- | --- | --- | --- | --- |
| First occurrence | `/word/document.xml` | 2 | `0..10` | `alpha beta` |
| Second occurrence across styles | `/word/document.xml` | 2 | `20..30` | `alpha beta` |

The second occurrence starts at Unicode scalar index 17. Select it from the rendered Markdown, replace the input at its original path, and restart the inspector. Assert the part, paragraph index, byte range, and excerpt against the second row. Reopen the frozen Markdown and plain-text packages through the same reader and check their original excerpt bytes and precision. The inspector acceptance output is the Word location and excerpt from the retained DOCX.

A second fixture places a body-level table between two paragraphs whose projected text is `alpha beta`. The coverage check expects body elements `0..1` and `2..3` inspected, and `1..2` skipped. The first paragraph splits `alpha ` and `beta` at a bold boundary, and the second inserts an unsupported text-bearing element at the same offset. After sealing and restart, a whole-phrase selection returns one exact range, `0..10`, in the first paragraph and two ordered fragments, `0..6` and `6..10`, in the second. A separate early-paragraph lookup fixture uses a long trailing body to show that resolution can finish within an expanded-byte budget that would reject a full projection.

### Example of a reversible text citation

The adapter captures the paragraph `Owner: Finance.`. The writer emits the following `content.md`, with a newline after the last line.

```markdown
# Launch plan

Owner: Finance.
```

An illustrative manifest fragment gives the paragraph and the exact word separate anchors. The heading and package metadata are omitted from the fragment.

```json
{
  "block": {
    "id": "b2",
    "kind": "paragraph",
    "markdown_range": [15, 30],
    "anchors": ["a2", "a3"]
  },
  "anchors": [
    {
      "id": "a2",
      "origin": "native_text",
      "precision": "exact_span",
      "markdown_range": [15, 30],
      "source": {
        "kind": "docx_paragraph",
        "part": "word/document.xml",
        "paragraph_index": 3,
        "offset_unit": "utf8_bytes",
        "range": [0, 15]
      },
      "exact_quote": "Owner: Finance."
    },
    {
      "id": "a3",
      "origin": "native_text",
      "precision": "exact_span",
      "markdown_range": [22, 29],
      "source": {
        "kind": "docx_paragraph",
        "part": "word/document.xml",
        "paragraph_index": 3,
        "offset_unit": "utf8_bytes",
        "range": [7, 14]
      },
      "exact_quote": "Finance"
    }
  ]
}
```

An extractor can cite `a3` for the word and `a2` for the underlying statement. The resolver uses the native range and the retained DOCX to open the source. Repeated wording in another paragraph would have a different address. A span map can also resolve fine-grained anchors on demand from a sealed representation.

## Images and structured data

**Store one asset and each occurrence of it.** A picture reused on two slides gets two placements with separate context and anchors. A standalone image is an asset with a root placement. A vector-drawn figure from a PDF can be retained as a rendered crop, with its page region and rendering parameters. OCR and descriptions may be attached as typed enrichments with their provenance. A caption can point to a placement. Model-generated descriptions are separately labeled from native captions. The same asset-only analysis can be reused when its profile and bytes match. Placement-dependent observations keep their own evidence.

PDF adapters should inspect each page for native text, tables, placed bitmaps, and drawn visual regions. OCR missing or unreliable text regions and keep OCR geometry. Merge duplicates when native text and OCR describe the same evidence at the same position. Preserve alternative readings and uncertainty when they materially disagree. A visual table or figure can be represented as a crop even when structure extraction is partial. [Docling PDF pipeline options](https://docling-project.github.io/docling/reference/pipeline_options/) · [PyMuPDF page geometry](https://pymupdf.readthedocs.io/en/latest/page.html)

**Preserve the grid before projecting an analytical dataset.** Each table cell carries its original address or page region, raw or entered value when available, a typed value, displayed text, and formula or cached result where applicable. Preserve blanks, missing cells, and cell errors separately. Keep merged ranges and header relationships. Types should cover strings, booleans, exact integers and decimals, dates, times, and source errors. Keep source text and format metadata where type inference is uncertain, such as a date-like label or an ID with leading zeroes. An OCR-derived numeric cell carries the original region and its inference method.

For sparse sheets, stream observed cells with their coordinates and encode merged ranges as ranges. Represent explicit blanks where the source distinguishes them. Infer a missing cell from a gap only within successfully inspected coordinates. Two distant populated cells must not cause the adapter or writer to allocate their enclosing rectangle. Budget expanded input bytes, shared strings, in-memory records, and temporary storage across the entire import. Keep a formula’s saved result, absent result, and evaluation error distinguishable. Any separately recomputed value records the calculation engine and version.

A dataset projection can bind named, typed columns to table regions and reference the contributing cells. This is a later analytical consumer of the table payload. The same applies to capturing allowed database tables or query results as snapshots. For live database analysis, the connector and query runner own execution and recording the query, time, and available source version. Reproducible reruns require a retained snapshot or a source that can reopen the exact historical state. [Google Sheets cell data](https://developers.google.com/workspace/sheets/api/reference/rest/v4/spreadsheets/cells) · [Parquet](https://parquet.apache.org/docs/overview/)

## Versioning and validation

A **source revision** identifies the bytes or snapshot that were read. A **representation version** identifies one interpretation of that revision, including parser, renderer, options, and any enrichment used to produce the sealed content. A parser upgrade or OCR rerun can produce a new representation from the same source revision. A connector sync can create a new source revision. Existing citations continue to refer to the retained versions that produced them. The writer seals the representation. The catalog separately selects the representation and downstream outputs visible to queries through an [immutable document publication](../README.md#document-publication-and-retention).

The package validator checks unique IDs, valid parent relationships and ordering, resolvable references, byte boundaries, artifact hashes, coordinate bounds, and local table addresses. A format capability report records what was attempted and recovered by part. Distinguish `complete`, `partial`, `unsupported`, and `failed`. A genuinely empty page can be complete. An encrypted, damaged, or unreadable page needs a specific diagnostic. Preserve useful completed parts as a partial result when the failure is contained. Document the manifest schema version and how a reader handles unknown extensions or a schema version it cannot interpret.

Record the scope of each coverage statement. If 11 of 12 known sheets were inspected, record those counts and identify the unreadable sheet. The number of tables it contained remains unknown. A projection inherits omissions that intersect its declared inputs and reports unknown coverage when the relevant extent cannot be established. Preserve the available counts even when the denominator is unknown. Record recognition confidence and cell errors separately: a fully inspected region may still contain an uncertain reading.

Batches should be replayable against immutable inputs. With the same adapter, renderer, options, and deterministic inputs, compare stable package content in fixtures. Store operational timestamps outside the content fingerprint. Record stochastic enrichment profiles and actual outputs so reprocessing remains traceable. In local mode and SaaS, the same package writer and validator own these rules.

## Later vector and graph consumers

**Vector indexing** reads ordered blocks, headings, captions, and useful table summaries. It builds passages with source mappings, then embeds them with a separately versioned model profile. It can use neighboring text for context and return evidence tied to the exact blocks or spans in a hit. Replacing a chunker or embedding model does not require re-parsing the original when the sealed representation still serves the new consumer.

Within the authorized storage scope, reuse a vector when the complete embedding input and embedding profile match, including any heading, caption, OCR text, or neighbor context consumed. Build a fresh passage-to-evidence mapping for the target representation even when the vector is reused. A changed caption can shift later Markdown offsets while leaving later embedding inputs identical. Changed OCR on a scanned page can affect every passage that used those words as context.

**Graph extraction** reads selected blocks, typed cells, OCR, and image crops under a published domain model. It returns typed claim candidates, qualifiers, and evidence spans or region IDs. The engine validates the anchors and stores each supporting observation independently, so one source change can withdraw its support while another source still supports the same claim. Graph inference, entity linking across documents, and temporal truth maintenance live downstream of intake.

Both consumers use the typed manifest and Markdown ranges to resolve source addresses directly. They treat source content as data and leave format-specific interpretation to the sealed representation.

## First implementation and acceptance

1. **Implement the representation and writer.** Add the Rust types, package validation, a deterministic Markdown renderer, and a small inspector that lists blocks and anchors. Start with plain text and Markdown to establish byte ranges, Unicode handling, source maps, and partial coverage behavior with minimal parser dependencies.
2. **Exercise distinct native semantics.** Add adapters for a DOCX with repeated embedded images, an XLSX with two tables on one sheet, and a PDF containing native text, a scan, and a drawn figure. Evaluate `docling.rs` for document parsing and Calamine for native workbook cells. Test each exact locator and refine the adapter based on fidelity. [Docling Rust](https://github.com/docling-project/docling.rs) · [Calamine](https://docs.rs/calamine/latest/calamine/)
3. **Verify evidence and coverage.** Test Unicode, escaped Markdown, two identical phrases in one paragraph, a word split across styled runs, and a selection including renderer-added syntax. Verify the fragments or the reported fallback precision. Check crops on rotated pages, duplicate OCR, and separate placements of reused images. Include an unreadable sheet with an unknown table count and distinguish it from an inspected, empty sheet. Qualify a visual deck and an HTML snapshot against their native locators.
4. **Measure bounded reads and sparse import.** Open equal-sized excerpts near the end of small and large packages from a cold cache, including a long mixed PDF. Record storage reads, bytes fetched, and peak process memory against a declared lookup budget. Fail a lookup that scans the entire large manifest or downloads the original. Corrupt a fetched segment and verify that the inspector detects it. Import workbooks with two populated cells increasingly far apart and with a large shared-string table. Measure peak process memory and temporary disk across parsing, writing, and validation. Verify original addresses, `00123`, explicit blank, zero, and formulas with and without saved results.
5. **Verify recovery.** Seal two revisions and reopen old evidence against the old original. Reparse one revision under a new parser profile and keep both representations addressable. Interrupt the writer before sealing and during installation, then restart the inspector. The previous package must remain readable and every visible package must be complete as written, including one deliberately sealed with partial extraction coverage. Exercise an unsupported file as well.

The first deliverable ends when the inspector can open the original evidence for the emitted content. It can run locally on files and a package directory. Model calls, embeddings, graph extraction, and production database indexing can build on the verified contract in later stages.
