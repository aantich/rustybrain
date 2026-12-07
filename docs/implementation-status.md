# Rustybrain implementation tracker

**First citation milestone complete for small Markdown and UTF-8 plain-text packages.** The acceptance test captures the source bytes, seals and registers the packages, replaces the input files, and opens exact citations in a fresh inspector process. The full inspector milestone adds larger packages, native-format fixtures, bounded reads, and recovery checks.

**Implemented** means there is working code and acceptance evidence for the stated scope. **Partial** means part of the acceptance check has passed. **Planned** means the work remains ahead. **Candidate** means the option or scope is awaiting selection or qualification.

## Product acceptance

| Capability | Milestone | Status | Acceptance evidence |
| --- | --- | --- | --- |
| Markdown and plain-text citation round trip | First citation | Implemented | Import and seal both formats, replace the input files, and start a fresh inspector process. MariaDB resolves the original citation and current grants. The reader returns `B` with verbatim precision and `&#42;` with decoded precision. Selecting the generated backslash yields no source span. See the [restart test](../src/catalog/tests.rs). |
| Workbook, deck, and meeting notes analysis | Local analysis | Planned | Use a workbook to identify which regions missed plan, find management’s explanation in a deck, and identify the assigned action in meeting notes. Reopen the cell ranges, slide region, and note passage used for the answer. See the [local workflow acceptance scenario](../README.md#implementation-sequence-and-acceptance). |

## Intake, package, and evidence

| Capability | Milestone | Status | Acceptance evidence |
| --- | --- | --- | --- |
| Source identity and revision metadata | Intake foundation | Implemented | The contract carries library, source, and revision IDs alongside input length and SHA-256. A revision ID is independent of the digest. See [source metadata](../src/lib.rs). |
| Pluggable adapter interface and dispatcher | Intake foundation | Implemented | Intake tests cover deterministic Markdown selection, bounded probing, byte-zero replay through a non-seekable reader, and unsupported formats. See [intake tests](../tests/intake.rs). |
| Validated intake events and source-byte mappings | Intake foundation | Implemented | The sink validates event nesting, source containment, balanced inline markers, and references even for partial output. Tests exercise verbatim, decoded, and region evidence, including a quoted escaped or encoded asterisk. See [sink validation](../src/intake/validation.rs) and [intake tests](../tests/intake.rs). |
| Immutable local source capture | First citation | Implemented | The package retains `original.bin` with the revision's length and hash. The MariaDB restart test replaces both inputs at their original paths and opens citations against the retained bytes. |
| Caller identity, library actions, and citation IDs | First citation | Implemented | The Rust API carries a host-established identity, three independently grantable actions, and an opaque identifier for catalog-issued citations. See the [Rust library contract](../src/library.rs). |
| Library, grant, and citation record shapes | First citation | Implemented | The records carry workspace and library ownership, grant identity, and the full citation target through representation and anchor. See the [catalog record shapes](../src/catalog.rs). |
| MariaDB catalog schema | First citation | Implemented | The [migration](../migrations/0001_catalog.sql) and [MariaDB integration test](../tests/mariadb_catalog.rs) cover scoped foreign keys, manifest digests, immutable citation rows, and grant set semantics. The test uses fresh connections and passes on MariaDB 12.3.3. |
| Catalog writes and durable bindings through the Rust API | First citation | Implemented | The SQLx catalog registers representations and their batched anchors in MariaDB. It rejects cross-library bindings and conflicting originals under a single revision ID. See the [Rust catalog integration tests](../src/catalog/tests.rs) and [revision identity migration](../migrations/0002_source_revision_identity.sql). |
| Library ownership and scoped evidence reads | First citation | Implemented | Both citation readers recheck the current grant after loading the requested data. MariaDB tests cover wrong-library access and revocation during and after reads. See [library isolation acceptance](library-isolation.md#acceptance-by-milestone). |
| Batch library import and source acquisition | Local analysis | Planned | Register an explicit file list, folder enumeration, uploads, and web snapshots through a shared acquisition interface. Track each item’s import state. The first citation milestone covers one captured input per Rust API call. |
| Deterministic package writer and sealing | First citation | Implemented | The writer stages the original, canonical Markdown, manifest, and seal before installing the directory. Retrying the same package preserves the registered representation and its anchors. See the [package implementation](../src/package.rs). |
| Bounded import execution | Local analysis | Planned | Run parsing and sealing on blocking workers with an explicit concurrency limit and preserve cancellation before registration. Verify that catalog reads stay responsive while imports occupy the worker slots. |
| Persisted Markdown ranges and span maps | First citation | Implemented | The restart test maps `B` in rendered `A\!B` to the original `B` with verbatim precision and maps the decoded `*` to all of `&#42;`. The generated escape has no selectable run. See [source anchors and ranges](document-representation.md#source-anchors-and-ranges). |
| Durable Markdown selections | First citation | Implemented | The MariaDB binding stores a paired range. The restart inspector reopens by citation ID, permits narrowing, rejects widening or relocation, and enforces revocation. See the [selection migration](../migrations/0003_citation_selection.sql). |
| Shared v2 package and native evidence | DOCX citation | Implemented for Markdown and DOCX | Public import seals both formats through the [shared v2 model](../src/package/v2.rs). The validator checks byte correspondence, complete Markdown mapping, containment, and first-definition links. The [catalog test](../src/catalog/tests/native.rs) enforces the shared lookup budget and discards staged results on resolver failure or revocation. |
| Native locators and asset placements | Full inspector | Planned | Round-trip a paragraph range, page region, slide shape, sheet cell range, HTML element, and image placement against retained sources. Distinguish an asset shared across placements from each occurrence. |
| Evidence reader and local inspector | First citation | Implemented through the Rust API | The [restart tests](../src/catalog/tests.rs) reopen frozen v1 packages through a fresh catalog and resolve evidence after replacing both source files and restarting the inspector process. The v1 reader verifies artifacts and resolves persisted coordinates directly. |
| Bounded citation reads | Full inspector | Planned | Cold-open equal-size late citations in small and large packages. Measure reads, bytes fetched, and peak memory against a declared budget. A lookup that scans the entire large manifest or fetches the original in full fails the check. |
| Package integrity and interrupted-write recovery | Full inspector | Partial | Tests reject changed originals, changed Markdown, and overlapping selection runs. The catalog test cancels after installation and exercises identical and corrected retries. Segmented reads and broader fault injection remain planned. See [inspector acceptance](document-representation.md#first-implementation-and-acceptance). |

## Adapters and image processing

| Capability | Milestone | Status | Acceptance evidence |
| --- | --- | --- | --- |
| Markdown | Intake foundation | **Implemented, 64 KiB input ceiling** | CommonMark and GFM with GitHub-style footnotes. The [regression fixture](../tests/fixtures/markdown/full.md) exercises references, tables, decoded alt text, and other syntax. The [manual smoke test](#manual-markdown-smoke-test) covers eight real files. [Parser qualification](document-representation.md#markdown-intake) measured 42–50 MiB peak process RSS for dense inline markup and 142–145 MiB for a similarly sized GFM table. |
| Plain text | First citation | Implemented | An adapter emits UTF-8 paragraphs and line breaks. Tests verify Unicode selections and original CRLF, CR, and LF offsets with non-seekable input. See the [plain-text adapter](../src/plain_text_adapter.rs). |
| DOCX body projection and targeted lookup | Native DOCX evidence | Implemented | The projector preserves separate paragraph and body-element indexes, records skipped tables and inline omissions, and enforces cumulative XML and retained-record limits. An early-paragraph lookup succeeds within a budget that rejects full projection. See the [projection tests](../tests/docx_projection.rs). |
| Word headings and body paragraphs (.docx) | Native DOCX evidence | Implemented | The [public import restart test](../src/catalog/tests/docx_import.rs) reopens the second occurrence by citation ID at paragraph 2, bytes `20..30`, and verifies two excerpts across an omission and skipped-table coverage. The [projection tests](../tests/docx_projection.rs) exercise the live-text budget and early-paragraph lookup. |
| Evidence resolver API and version 1 package compatibility | Native DOCX evidence | Implemented | The Rust resolver exposes typed evidence locations for DOCX. The [frozen version 1 packages](../tests/fixtures/package-v1/README.md) reopen through the MariaDB resolver with their original bytes and precision, including an empty result for a generated escape. |
| Word tables and embedded images | Full inspector | Planned | Retain typed tables and repeated images with separate placements and native evidence. |
| Google Docs | Acquisition extensions | Planned | Qualify native snapshots or DOCX exports. Open a citation against the retained input using the locators supported by the chosen route. |
| PDF | Full inspector | Planned | Cite native text, scanned text, tables, placed images, and drawn figures by page and region. Reconcile OCR and native text by location and validate a crop on a rotated page. |
| PowerPoint (.pptx) | Full inspector | Planned | Cite a slide and a shape or visual region. Preserve slide text, tables, and embedded images alongside a retained slide render. |
| HTML and web snapshots | Full inspector | Planned | Open an element or exact text span in a retained HTML snapshot. Preserve document structure, tables, and image placements. |
| Excel (.xlsx) | Full inspector | Planned | Cite individual cells and ranges in a sparse workbook with multiple tables on a sheet. Qualify the shared source grid before projecting analytical datasets. |
| Google Sheets | Acquisition extensions | Planned | Import a native sheet snapshot that preserves cell addresses, formulas, effective values, and displayed values. |
| CSV | Local analysis | Planned | Open a field by record, column, and available line range. Preserve quoted multiline fields and original values such as `00123`. |
| Database snapshots | Acquisition extensions | Planned | Capture an authorized table or query result as a versioned source with provenance and reproducible row evidence. |
| Legacy Office formats | Acquisition extensions | Candidate | Decide whether to qualify legacy .doc, .xls, and .ppt through direct adapters or conversion based on representative files. |
| Standalone images and embedded assets | Full inspector | Planned | Treat a standalone image as an asset with a root placement. Extract repeated embedded images and rendered crops with per-placement context and anchors. |
| Shared OCR and visual descriptions | Full inspector | Planned | Return OCR text with regions and provenance. Keep native captions, OCR, and model descriptions separately identified. Reopen original pixels or a crop when visual interpretation supports the answer. |
| Image embeddings and image-derived facts | Retrieval extensions | Candidate | Qualify text-to-image retrieval and fact extraction on visual evidence. Require a resolvable image or crop citation for visual claims. |

## Structured data, retrieval, and storage

| Capability | Milestone | Status | Acceptance evidence |
| --- | --- | --- | --- |
| Source grid fidelity | Full inspector | Planned | Keep two increasingly distant populated cells sparse. Preserve blanks, missing cells, zero, leading zeros, merges, errors, and formulas with or without a saved result. This check can pass independently of analytical queries. |
| Analytical projections and coverage | Local analysis | Planned | Query typed, versioned Parquet projections with DuckDB and drill down to contributing cells. A subtotal over 11 inspected sheets identifies the unreadable twelfth and states the coverage of the result. |
| DOCX passage indexing and keyword search | One-document analysis | Implemented for the DOCX pilot | Scoped MariaDB term ranking, exact identifiers, bounded search results, and read-only saved selections. The [MariaDB acceptance tests](../src/catalog/keyword/tests.rs) verify publication races, restart, and revocation. |
| Vector embeddings and hybrid search | Local analysis | Planned | Store vectors in MariaDB and combine scoped keyword and vector rankings. Reuse an embedding only when its full input and profile match, and build new anchors for the target representation. |
| Entities, facts, and domain models | Local analysis | Planned | Extract typed claims with approved domain schemas and source-backed observations. Retain independent support, conflicting observations, and qualifiers across document revisions. |
| Datalog or specialized graph and search engines | Retrieval extensions | Candidate | Use measured inference or retrieval workloads to qualify alternatives to relational claims, bounded traversal, and MariaDB search. |
| Catalog and immutable publication | Local analysis | Planned | Store library, revision, and output metadata in MariaDB. Publish a generation atomically. Concurrent fact and table completions both remain visible, and a stale generation cannot replace a newer one. |
| Retention and catalog recovery | Shared operation | Planned | Restore catalog records and blobs to a consistent recovery point. Reopen retained historical evidence, report expired revisions, and verify cleanup preserves artifacts held by active work. |
| Agent queries and publication pinning | Local analysis | Planned | Exercise search, evidence, fact, and table query operations. Keep a calculation tied to its pinned workbook publication through replacement and report the versions actually used. |
| Authorization and revocation for derived outputs | Shared operation | Planned | A revocation removes inaccessible evidence and unsupported fact qualifiers. Revoking a dataset used solely in a join prevents a cached aggregate from being returned. |

## Execution and synchronization

| Capability | Milestone | Status | Acceptance evidence |
| --- | --- | --- | --- |
| Local resource budgets and concurrency | Local analysis | Planned | Keep parsing, DuckDB, and inference within shared laptop CPU, memory, and temporary-disk budgets. Exercise cancellation and backpressure. Parser byte limits already exist at the intake boundary. |
| Durable jobs and multi-worker recovery | Shared operation | Planned | Stop a worker mid-ingest, resume on another worker, and verify output consistency. A worker with a superseded lease cannot publish. Test bounded admission across tenants. |
| Provider synchronization and revision tracking | Acquisition extensions | Planned | Track provider IDs, versions or fingerprints, cursors, and `lastProcessedAt`. Replaying a provider page preserves the item set. An interrupted rescan cannot turn unseen items into deletions. Reprocess entire changed sources initially. |
| Provider connector selection | Acquisition extensions | Candidate | Qualify a first connector from OneDrive, SharePoint, or Dropbox. Select additional connectors after proving page replay, cursor recovery, and deletion handling. |
| Local model providers | Local analysis | Planned | Qualify CPU-backed local embedding and fact extraction profiles on representative evidence. Record model revision and preprocessing with the outputs. |
| GPU backends | Execution extensions | Candidate | Qualify one accelerated path for embeddings, OCR, layout, or vision. Measure speed and retrieval compatibility before sharing an index with CPU output. |

The [document representation design](document-representation.md) and [engine design](../README.md) define the broader contracts and test scenarios.

## First citation verification

The locked test suite passed with the MariaDB 12.3.3 integration tests enabled, including a child process that reopens both citations after input replacement. Package unit tests reject modified originals, modified Markdown, and overlapping selection runs. For the disposable-server test command, see [library isolation acceptance](library-isolation.md#acceptance-by-milestone).

## Manual Markdown smoke test

The release-build smoke test passed all eight project documents through the Rustybrain dispatcher with a non-seekable reader and an inspecting sink. Every document reported complete extraction and full byte inspection with zero diagnostics. All **1,691** verbatim text fragments and one character selection per fragment matched the original bytes. Heading, table, fenced code block, and link counts agreed with Pandoc’s GFM parser. Fenced code bodies, including three Mermaid diagrams, matched their source text.

| Document | Input bytes | Blocks | Tables | Links |
| --- | ---: | ---: | ---: | ---: |
| [Rustybrain architecture](../README.md) | 21,712 | 125 | 3 | 29 |
| [Document representation design](document-representation.md) | 27,123 | 137 | 3 | 12 |
| Integrail project guide (`AGENTS.md`) | 12,394 | 80 | 2 | 30 |
| Integrail relaunch overview (`docs/relaunch/README.md`) | 9,367 | 64 | 2 | 21 |
| Integrail Knowledge Engine migration (`docs/relaunch/knowledge-engine.md`) | 41,058 | 167 | 5 | 117 |
| Integrail agent runtime (`docs/relaunch/agents.md`) | 22,635 | 100 | 3 | 88 |
| Integrail platform architecture (`docs/relaunch/platform.md`) | 22,117 | 156 | 5 | 45 |
| Integrail workflow runtime (`docs/relaunch/workflows.md`) | 32,111 | 118 | 3 | 107 |

The six Integrail paths are relative to the parent project checkout. These documents exercise prose, lists, tables, links, and code. Images, footnotes, duplicate reference definitions, and decoded entities are covered by the checked-in [Markdown fixture](../tests/fixtures/markdown/full.md) and [intake tests](../tests/intake.rs).
