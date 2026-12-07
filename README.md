# Rustybrain Design

Rustybrain is a proposed open-source Rust engine for analyzing document libraries with agents. A library brings together files, web snapshots, searchable passages, queryable tables, and a graph of source-backed claims. An agent should be able to calculate a result from Excel, find the explanation in a slide deck, and connect it to actions in meeting notes. Every part of the answer should open the evidence that supports it.

Build one engine for a single-user laptop and a multi-tenant service. Start with the local edition and MariaDB. Keep source evidence, revision semantics, and library isolation in the shared engine so the server edition can add distributed execution without replacing the ingest or query paths.

## Architecture

```mermaid
flowchart LR
    Client["Local app, service client, or agent"] --> API["Knowledge API"]
    API --> DB[("MariaDB")]
    API --> Store["File or object storage"]
    DB -->|"Durable jobs"| Worker["Rust workers"]
    Worker -->|"Commit document publications"| DB
    Worker -->|"Read and stage artifacts"| Store
    Worker --> Parser["Document and workbook parsers"]
    Worker --> Models["CPU or GPU inference"]
    API --> Tables["DuckDB table analysis"]
    Store --> Tables
```

Use one Cargo workspace with a small set of components. The suggested crate boundaries can start as modules while the interfaces settle.

| Component | Owns |
| --- | --- |
| Core | Types for library scope, source revisions, evidence anchors, datasets, entities, claims, observations, and domain-model versions. Shared normalization and validation. |
| Application | Import and query operations, document publication, evidence resolution, and the ingest stages. It accepts explicit scope and applies the same access and publication rules in both deployments. |
| Adapters | MariaDB repositories and migrations, file and object storage, parsers, model clients, and DuckDB. Use Rust traits where implementations vary across deployments or tests. |
| Execution | Job admission, scheduling, cancellation, resource budgets, and worker coordination. It calls the shared application stages. |

The local app and server expose the same knowledge operations. A desktop app can call the library in process or connect to a loopback service. Other applications and agents can use thin clients for the server API. [Cargo workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html)

## Libraries and source evidence

[Document adapter and internal representation design](docs/document-representation.md) specifies the Markdown package, source anchors, and adapter interface used by intake.

A library owns its source material and every representation, index entry, vector, table, and fact derived from it. Each library has independent permissions, including when two libraries contain identical documents. The catalog enforces this boundary for reads, publication, and background work. [Library isolation and permissions](docs/library-isolation.md)

A source item has a stable identity scoped to its library and connector. A revision records the exact input bytes or snapshot, its content hash, observed provider version when available, and processing status. Display paths and filenames can change independently of identity.

Extract source anchors before chunking. Store a reference from each passage, fact observation, and table projection back to its anchors. The citation resolver uses the recorded revision and checks current access every time it opens evidence.

| Source | Evidence opens at |
| --- | --- |
| PDF | Page and highlight rectangles for a quote, OCR text, table, or figure. |
| Word | Heading, paragraph, and quoted span. Page numbers refer to a retained render of that revision where available. |
| PowerPoint | Slide and, where parser fidelity permits, a shape, chart, or image region. Retain a slide render for evidence conveyed by layout. |
| Excel and Google Sheets | Workbook revision, sheet, and A1 range, including context cells such as headers. |
| CSV | Logical record and column with a source line range where available. |
| HTML | A retained snapshot of the URL, section or element, and quoted span. |
| Images | The actual image or reproducible crop, with placement references for each page or slide that contains it. |

For mixed PDFs and slides, preserve native text and render the visual layer. Enumerate embedded images, OCR scans and image text, and retain the original pixels or a crop. Index OCR, captions, and generated descriptions so agents can find the image by text. Use the image itself when interpreting graphics, charts, or relationships conveyed by layout. Reconcile OCR and native text by location before creating passages or fact observations. Record coverage and surface partial processing when a parser cannot recover a region. [Docling](https://github.com/docling-project/docling.rs) · [Word page-break semantics](https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.wordprocessing.lastrenderedpagebreak)

## Storage and search

**MariaDB is the system of record.** Use InnoDB for the catalog, revisions, jobs, facts, and evidence metadata. Keep originals, spreadsheet projections, previews, and image assets in file or object storage. The same schema supports a single local owner and scoped SaaS workspaces.

- **Keyword search.** Use InnoDB `FULLTEXT` for passage text, titles, headings, OCR, and captions. Use indexed fields for exact identifiers that full-text tokenization can weaken. [MariaDB full-text indexes](https://mariadb.com/docs/server/ha-and-performance/optimization-and-tuning/optimization-and-indexes/full-text-indexes/full-text-index-overview)
- **Text and image vectors.** Use MariaDB `VECTOR` indexes with versioned embedding profiles. Start with a text embedding model. Test a multimodal model for text-to-image retrieval and keep its vectors in a separate index table. Return the underlying evidence after ranking. [MariaDB vector indexes](https://mariadb.com/docs/server/reference/sql-structure/vectors/create-table-with-vectors) · [EmbeddingGemma 2](https://gemma.ai/models/embeddinggemma/multimodal/)
- **Hybrid query.** Combine scoped keyword and vector rankings using reciprocal rank fusion. Compare approximate vector results with exact ranking over the same authorized, current candidates. Exercise a small library alongside unrelated documents and superseded outputs during bulk indexing. Measure recall at `k`, the fraction of queries returning fewer than `k` hits when enough eligible items exist, and p95/p99 latency. Use the measured crossover to select exact search for selective scopes. Evaluate an external index or upstream MariaDB improvement if the pilot misses its targets. [MariaDB hybrid search](https://mariadb.com/docs/server/reference/sql-structure/vectors/optimizing-hybrid-search-query-with-reciprocal-rank-fusion-rrf) · [Filtered-vector case study](https://mariadb.org/bagisto-mariadb-vector-semantic-search/)
- **Tabular analysis.** Preserve original cells and coordinates, including values, types, formulas, and saved or effective results. Identify rectangular datasets within a sheet and publish typed projections with a mapping back to their source cells. Use read-only DuckDB queries over versioned Parquet for cross-file analysis. Stable datasets used in recurring workflows can also have ordinary MariaDB tables. Return the calculation and source ranges alongside the result. [DuckDB Parquet support](https://duckdb.org/docs/data/parquet) · [Google Sheets cell data](https://developers.google.com/workspace/sheets/api/reference/rest/v4/spreadsheets/cells)

The DOCX pilot uses a scoped term index in MariaDB. It ranks current library passages by distinct query terms, then occurrence count, then source and passage order. It preserves exact tokens such as `PO-42` and `00123`. Keyword profile V1 uses pinned ICU4X property and case-folding tables. Publication checks the output's profile before switching the current pointer. Search fetches passages and matches in two batches, returns a ranked prefix capped at 256 KiB of compact JSON, and provides checked selections that readers can save explicitly. Oversized tokens are skipped with a coverage diagnostic, and the rest of the document is indexed.

Start with stock MariaDB and a versioned SQL schema. Database-side filtering, indexes, joins, and short publication transactions are the first integration surface. Filter-aware vector search is the strongest candidate for deeper MariaDB collaboration if the pilot isolates a repeatable bottleneck.

## Document publication and retention

Sealing makes one interpretation of a source revision available to indexers. Publishing selects what readers can query. A **publication** is an immutable catalog record for one document. It names the source revision, sealed representation, and readiness of each applicable search, fact, or table output. Each ready output references a specific version built from that representation under a recorded processing profile. For facts, this is the document’s set of observations. A graph query can combine observations from several documents. An output can be ready to query with partial extraction coverage.

1. Record the intended processing generation for the document, including the target revision, profiles, and required outputs. Stage immutable artifacts and output rows under durable work records. A deliberate reparse can supersede an earlier generation of the same revision.
2. Once required outputs are ready, insert the publication and switch the document’s current pointer in one short MariaDB transaction. Check the intended generation, the committing worker’s current lease and fencing token, the expected prior pointer, and the document’s deletion state. Until this succeeds, the previous authorized publication remains readable with its freshness status.
3. Optional outputs can be pending or failed in a publication. For example, publication `P1` can expose workbook search while the table projection is pending. When the projection succeeds, create `P2` with the same representation and search output plus the ready table. A read pinned to `P1` still reports the table pending. Report live job progress separately.
4. If two optional outputs finish together, the worker that loses the pointer update rereads the winner and adds its completed output only if its generation, representation, and lease are still valid. Preserve the winner’s other outputs. Replaying the same completion is idempotent. A superseded job cannot republish its generation.

The catalog tracks artifacts reachable from retained publications and protects artifacts reserved by active staging attempts. Before the shared catalog ships, define retention periods for published history and abandoned attempts. Cleanup claims an unreferenced artifact for deletion in the catalog. Publication checks the claim before establishing a reference, and failed deletions persist for retry. Enforce revocation and document deletion at the read boundary. An authorized request for expired history reports expiry without substituting the current version. Restore catalog records and their referenced blobs to a matching recovery point.

## Facts and domain models

Use indexed relational tables for entities, claims, and observations. A claim names a typed relationship between entities or an entity and a typed value. An observation records the source revision, exact evidence, and any dates, units, negation, or uncertainty that qualify the claim. Several observations can support a claim independently. Conflicting observations remain inspectable with their sources and dates. [Source-backed graph updates](https://arxiv.org/abs/2611.11010)

Ship a small vocabulary for people, organizations, meetings, projects, and actions. An AI-assisted editor can propose domain entity types, attributes, relationships, identity keys, examples, and table-column mappings from sample files. A user reviews and publishes a model version. For example, a procurement model can define a contract's supplier, renewal date, and identity key scoped to the issuing organization.

Apply approved mappings directly where the source is structured. Ask the extractor for candidates and evidence IDs when interpreting text or images. Validate those candidates against the published schema, verify that the evidence resolves, and apply exact identity rules where reliable. Surface ambiguous matches for review. A new domain-model version can re-extract scoped observations from retained evidence independently of passage search. [Anchor-constrained extraction](https://www.mdpi.com/2073-431X/15/3/178)

Use indexed joins and bounded graph traversal first. Consider Datalog when recurring deductions justify a rule engine. A derived claim should cite the rule version and its supporting observations, and remain visible only while an authorized proof supports it. An absent observation normally means the answer is unknown. [MariaDB recursive queries](https://mariadb.com/docs/server/reference/sql-statements/data-manipulation/selecting-data/common-table-expressions/with) · [Modern Datalog](https://drops.dagstuhl.de/storage/01oasics/oasics-vol138-rw2024%2Brw2025/html/OASIcs.RW.2024-2025.7/OASIcs.RW.2024-2025.7.html)

## Agent operations

| Operation | Returns |
| --- | --- |
| `search_library` | Ranked passages and assets, bounded excerpts, citation IDs, and the publication used for each hit. |
| `open_evidence` | The retained excerpt, range, or image crop with its source location and verified precision, or an explicit resolution status. |
| `query_facts` | Typed claims, qualifiers, and bounded paths backed by visible observations or proofs, with publication IDs and relevant extraction coverage. |
| `query_table` | A result, query and parameters, pinned input publications and projection versions, coverage, and authorized drill-down to contributing rows and cells. Long analyses can return a job ID. |

Fresh searches use current authorized publications. Follow-up calls can pin the publications already selected for particular documents. A calculation pinned to workbook A uses that publication even after a replacement. A subsequent search for a slide deck can discover newly added documents. Return the actual pins used across inputs or a handle to that list. If a requested output is pending, expired, or unavailable, surface that state subject to access. A pin applies to the selected documents only.

Resolve workspace, library, and user or service identity from trusted request context. Scope candidates before ranking, then check current access when returning excerpts, assets, diagnostics, claims, and results, including asynchronous results and cache hits. For connected libraries, define the freshness limit for viewer permissions and withhold content when authority cannot be established. A graph qualifier needs its own visible support. A cached calculation requires access to every input used, including datasets used solely to join or filter rows.

Start table analysis with typed operations compiled to read-only SQL over approved dataset IDs. The service resolves the IDs to pinned projections and restricts the worker to those inputs. Budget threads, process memory, temporary disk, elapsed time, and output size. Running arbitrary agent-supplied SQL would require an isolated process with enforced filesystem and resource limits. For large aggregates, return a drill-down handle in place of enumerating every cell. Claim a complete total only when coverage is complete for the declared inputs. A subtotal identifies its inspected scope and any visible omissions. An empty fact result carries any known gaps in the searched evidence.

Route broad questions and unfamiliar domains through passage search. Use the graph to connect named entities, and use typed tables for calculations. For research papers, preserve passage context and distinguish study methods, populations, results, and limitations when a synthesis needs them. Add a domain-specific extraction profile when that task becomes a recurring workflow. [RAG and GraphRAG evaluation](https://arxiv.org/abs/2502.11371) · [OpenScholar](https://pubmed.ncbi.nlm.nih.gov/41639446/)

## Processing, synchronization, and concurrency

Start with uploads, local folders, and explicit web links behind a common file-list interface. Add OneDrive, SharePoint, Dropbox, and other connectors through the same interface. Track provider item IDs, revisions or content fingerprints, and sync cursors. Record `lastProcessedAt` for operators. Detect changes independently of that timestamp. Reprocess a changed file in full initially, then evaluate reusing unchanged extraction and vectors while rebuilding anchors for the new revision. [Microsoft Graph delta](https://learn.microsoft.com/en-us/graph/api/driveitem-delta) · [Dropbox change cursors](https://docs.dropboxapi.com/dropbox-api/docs/detecting-changes)

Keep provider discovery progress separate from index freshness. For each page, commit its item changes, explicit deletions, durable work records, and continuation checkpoint together. Advance the completed-sync cursor after the final page is durably accounted for. Replayed pages must be safe. Following cursor expiry or an interrupted scan, infer deletion from absence only after a successful authoritative enumeration of the same source scope. Index workers can finish later. Key their work by library, document, processing generation, stage, and profile.

On a laptop, one process can host the API and workers, with local file storage and either local or TLS-verified remote MariaDB. Offline operation requires local storage, MariaDB, and models. Use a bounded CPU pool and budget for the parser's internal parallelism, DuckDB, and local inference together. Keep the desktop responsive while processing multiple files. [Rust parallelism](https://doc.rust-lang.org/std/thread/fn.available_parallelism.html) · [SQLx TLS modes](https://docs.rs/sqlx/latest/sqlx/mysql/enum.MySqlSslMode.html)

In SaaS, deploy the API and workers independently. Use async I/O, short query deadlines, a connection budget across replicas, and separate capacity for search and ingestion. A worker can claim a durable job using `FOR UPDATE SKIP LOCKED` in a short transaction, then work under a renewable lease. Enforce tenant-wide limits across replicas and apply backpressure at admission. Use shared object storage so another worker can resume a job. Run heavyweight parsing or analysis in a subprocess when it needs a hard timeout or independent memory limit. [MariaDB job-claim primitive](https://mariadb.com/docs/server/reference/sql-statements/data-manipulation/selecting-data/select#skip-locked) · [Tokio blocking work](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html)

## Local models and acceleration

Use a small local model in direct mode for explicitly stated facts and a dedicated embedding model for search. Evaluate Qwen3.5-4B with thinking disabled and Qwen3-Embedding-0.6B as initial candidates. Use vision selectively for evidence that needs visual interpretation. Keep extraction and answer synthesis independently configurable. [Qwen3.5-4B](https://huggingface.co/Qwen/Qwen3.5-4B) · [Qwen3-Embedding-0.6B](https://huggingface.co/Qwen/Qwen3-Embedding-0.6B)

Keep CPU support as the baseline. The worker chooses a supported backend for batched embeddings, reranking, OCR, layout, or vision. Local workers can use an available accelerator. SaaS workers advertise supported models and accelerator capacity so the scheduler can route eligible work. Reserve interactive capacity separately from ingestion batches. Record the actual backend used. [ONNX Runtime execution providers](https://onnxruntime.ai/docs/execution-providers/) · [Ollama hardware support](https://docs.ollama.com/gpu)

Pin the embedding model revision, preprocessing, dimensions, and normalization in the index profile. Qualify CPU and accelerated output for retrieval compatibility before sharing an index. A different embedding model uses a separate profile and explicit reindex. Benchmark the first accelerated path on a representative corpus before extending GPU scheduling.

## Implementation sequence and acceptance

The [implementation tracker](docs/implementation-status.md) records completed features and their acceptance tests.

1. **Prove the evidence contract in the local inspector.** Use native and scanned text, a sparse workbook, a repeated image, and an ambiguous quote. Measure cold reads for a late citation and peak resources for sparse import. Interrupt a write and reopen the previous sealed package. See the [adapter fixtures and acceptance criteria](docs/document-representation.md#first-implementation-and-acceptance).
2. **Deliver the local file-list workflow.** Search, calculate which regions missed plan, and trace explanations and assigned actions to evidence in a deck and meeting notes. Verify search hits and facts open the correct source. Replace a workbook between search and a pinned calculation. Pause its replacement with the table pending, then publish the table and facts concurrently. Check both historical pins and the final outputs. Exercise a partial subtotal and two parser generations racing on one revision. Change one caption in a deck and verify that unchanged embedding inputs reuse their vectors and all new hits resolve against the new representation.
3. **Qualify shared execution and recovery.** Run fixed-output fixtures on one and multiple workers. Stop a worker mid-ingest, race cleanup against publication, and open a historical citation after restoring catalog and blobs. With the first permissioned query service, revoke one of two sources supporting a claim and verify its unique qualifier disappears. Exercise document deletion separately. When caching ships, revoke a join input before serving a cached aggregate. Measure scoped retrieval quality, p95/p99 latency, connection wait, peak memory, and job age during bulk import.
4. **Qualify extensions as they ship.** For the first cloud connector, crash on each side of a page checkpoint, replay a page, and interrupt a full rescan. Verify the completed cursor, item set, and indexing backlog independently. Qualify a domain-model editor and one accelerated path. Consider specialized search, a graph engine, or Datalog when measured workloads justify them.

Keep parser selection by format, the first connector, hardware packaging, and pilot performance targets open until the fixture tests and representative libraries provide data for those decisions.

## License

Rustybrain is licensed under the GNU Affero General Public License version 3 only (`AGPL-3.0-only`). See [LICENSE](LICENSE).
