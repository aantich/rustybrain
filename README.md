# Rustybrain Design

Rustybrain is a proposed open-source Rust engine for analyzing document libraries with agents. A library brings together files, web snapshots, searchable passages, queryable tables, and a graph of source-backed claims. An agent should be able to calculate a result from Excel, find the explanation in a slide deck, and connect it to actions in meeting notes. Every part of the answer should open the evidence that supports it.

Build one engine for a single-user laptop and a multi-tenant service. Start with the local edition and MariaDB. Keep source evidence, revision semantics, and library isolation in the shared engine so the server edition can add distributed execution without replacing the ingest or query paths.

## Architecture

```mermaid
flowchart LR
    Client["Local app, Integrail, or agent"] --> API["Knowledge API"]
    API --> DB[("MariaDB")]
    API --> Store["File or object storage"]
    DB -->|"Durable jobs"| Worker["Rust workers"]
    Worker -->|"Publish revisions"| DB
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
| Application | Import and query operations, revision publication, evidence resolution, and the ingest stages. It accepts explicit scope and applies the same access and publication rules in both deployments. |
| Adapters | MariaDB repositories and migrations, file and object storage, parsers, model clients, and DuckDB. Use Rust traits where implementations vary across deployments or tests. |
| Execution | Job admission, scheduling, cancellation, resource budgets, and worker coordination. It calls the shared application stages. |

The local app and server expose the same knowledge operations. A desktop app can call the library in process or connect to a loopback service. Integrail and OneRingAI can call the server API through thin clients. [Cargo workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html) · [OneRingAI](https://oneringai.io/)

## Libraries and source evidence

A library is the unit of isolation for documents, entities, facts, and search. A source item has a stable identity scoped to its library and connector. A revision records the exact input bytes or snapshot, its content hash, observed provider version when available, and processing status. Display paths and filenames can change independently of identity.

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
- **Hybrid query.** Combine scoped keyword and vector rankings using reciprocal rank fusion. Test approximate recall and latency against exact distance search on small or highly selective library scopes. Evaluate an external vector index or an upstream MariaDB improvement if filtered workloads miss the pilot targets. [MariaDB hybrid search](https://mariadb.com/docs/server/reference/sql-structure/vectors/optimizing-hybrid-search-query-with-reciprocal-rank-fusion-rrf) · [Filtered-vector case study](https://mariadb.org/bagisto-mariadb-vector-semantic-search/)
- **Tabular analysis.** Preserve original cells and coordinates, including values, types, formulas, and saved or effective results. Identify rectangular datasets within a sheet and publish typed projections with a mapping back to their source cells. Use read-only DuckDB queries over versioned Parquet for cross-file analysis. Stable datasets used in recurring workflows can also have ordinary MariaDB tables. Return the calculation and source ranges alongside the result. [DuckDB Parquet support](https://duckdb.org/docs/data/parquet) · [Google Sheets cell data](https://developers.google.com/workspace/sheets/api/reference/rest/v4/spreadsheets/cells)

Start with stock MariaDB and a versioned SQL schema. Database-side filtering, indexes, joins, and short publication transactions are the first integration surface. Filter-aware vector search is the strongest candidate for deeper MariaDB collaboration if the pilot isolates a repeatable bottleneck.

## Facts and domain models

Use indexed relational tables for entities, claims, and observations. A claim names a typed relationship between entities or an entity and a typed value. An observation records the source revision, exact evidence, and any dates, units, negation, or uncertainty that qualify the claim. Several observations can support a claim independently. Conflicting observations remain inspectable with their sources and dates. [Source-backed graph updates](https://arxiv.org/abs/2611.11010)

Ship a small vocabulary for people, organizations, meetings, projects, and actions. An AI-assisted editor can propose domain entity types, attributes, relationships, identity keys, examples, and table-column mappings from sample files. A user reviews and publishes a model version. For example, a procurement model can define a contract's supplier, renewal date, and identity key scoped to the issuing organization.

Apply approved mappings directly where the source is structured. Ask the extractor for candidates and evidence IDs when interpreting text or images. Validate those candidates against the published schema, verify that the evidence resolves, and apply exact identity rules where reliable. Surface ambiguous matches for review. A new domain-model version can re-extract scoped observations from retained evidence independently of passage search. [Anchor-constrained extraction](https://www.mdpi.com/2073-431X/15/3/178)

Use indexed joins and bounded graph traversal first. Consider Datalog when recurring deductions justify a rule engine. A derived claim should cite the rule version and its supporting observations, and remain visible only while an authorized proof supports it. An absent observation normally means the answer is unknown. [MariaDB recursive queries](https://mariadb.com/docs/server/reference/sql-statements/data-manipulation/selecting-data/common-table-expressions/with) · [Modern Datalog](https://drops.dagstuhl.de/storage/01oasics/oasics-vol138-rw2024%2Brw2025/html/OASIcs.RW.2024-2025.7/OASIcs.RW.2024-2025.7.html)

## Agent operations

| Operation | Returns |
| --- | --- |
| `search_library` | Bounded excerpts, ranked passages and assets, and citation IDs for the authorized library scope. |
| `open_evidence` | The exact retained excerpt, range, or image crop and its source location, subject to current access. |
| `query_facts` | Typed claims, qualifying evidence, and bounded relationship paths. |
| `query_table` | A computed result from approved datasets, with the calculation and input ranges. Long analyses can return a job ID. |

Route broad questions and unfamiliar domains through passage search. Use the graph to connect named entities, and use typed tables for calculations. For research papers, preserve passage context and distinguish study methods, populations, results, and limitations when a synthesis needs them. Add a domain-specific extraction profile when that task becomes a recurring workflow. [RAG and GraphRAG evaluation](https://arxiv.org/abs/2502.11371) · [OpenScholar](https://pubmed.ncbi.nlm.nih.gov/41639446/)

## Processing, synchronization, and concurrency

Start with uploads, local folders, and explicit web links behind a common file-list interface. Add OneDrive, SharePoint, Dropbox, and other connectors through the same interface. Track provider item IDs, revisions or content fingerprints, and sync cursors. Record `lastProcessedAt` for operators. Detect changes independently of that timestamp. Reprocess a changed file in full initially, then evaluate reusing unchanged extraction and vectors while rebuilding anchors for the new revision. [Microsoft Graph delta](https://learn.microsoft.com/en-us/graph/api/driveitem-delta) · [Dropbox change cursors](https://docs.dropboxapi.com/dropbox-api/docs/detecting-changes)

Use durable, retryable jobs keyed by library, document, revision, and pipeline version. Stage artifacts before publishing. A short MariaDB transaction activates a revision only if it is still intended and the worker owns the current lease. A failed update leaves the previous authorized revision readable with stale status. Deletion and revocation take effect at the read boundary, with durable cleanup afterwards.

On a laptop, one process can host the API and workers, with local file storage and either local or TLS-verified remote MariaDB. Offline operation requires local storage, MariaDB, and models. Use a bounded CPU pool and budget for the parser's internal parallelism, DuckDB, and local inference together. Keep the desktop responsive while processing multiple files. [Rust parallelism](https://doc.rust-lang.org/std/thread/fn.available_parallelism.html) · [SQLx TLS modes](https://docs.rs/sqlx/latest/sqlx/mysql/enum.MySqlSslMode.html)

In SaaS, deploy the API and workers independently. Use async I/O, short query deadlines, a connection budget across replicas, and separate capacity for search and ingestion. A worker can claim a durable job using `FOR UPDATE SKIP LOCKED` in a short transaction, then work under a renewable lease. Enforce tenant-wide limits across replicas and apply backpressure at admission. Use shared object storage so another worker can resume a job. Run heavyweight parsing or analysis in a subprocess when it needs a hard timeout or independent memory limit. [MariaDB job-claim primitive](https://mariadb.com/docs/server/reference/sql-statements/data-manipulation/selecting-data/select#skip-locked) · [Tokio blocking work](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html)

## Local models and acceleration

Use a small local model in direct mode for explicitly stated facts and a dedicated embedding model for search. Evaluate Qwen3.5-4B with thinking disabled and Qwen3-Embedding-0.6B as initial candidates. Use vision selectively for evidence that needs visual interpretation. Keep extraction and answer synthesis independently configurable. [Qwen3.5-4B](https://huggingface.co/Qwen/Qwen3.5-4B) · [Qwen3-Embedding-0.6B](https://huggingface.co/Qwen/Qwen3-Embedding-0.6B)

Keep CPU support as the baseline. The worker chooses a supported backend for batched embeddings, reranking, OCR, layout, or vision. Local workers can use an available accelerator. SaaS workers advertise supported models and accelerator capacity so the scheduler can route eligible work. Reserve interactive capacity separately from ingestion batches. Record the actual backend used. [ONNX Runtime execution providers](https://onnxruntime.ai/docs/execution-providers/) · [Ollama hardware support](https://docs.ollama.com/gpu)

Pin the embedding model revision, preprocessing, dimensions, and normalization in the index profile. Qualify CPU and accelerated output for retrieval compatibility before sharing an index. A different embedding model uses a separate profile and explicit reindex. Benchmark the first accelerated path on a representative corpus before extending GPU scheduling.

## Implementation sequence and acceptance

1. **Prove the evidence contract.** Use a mixed text-and-scan PDF, a Word document, a visual slide, a sparse workbook, HTML, and a repeated image. Verify that both a search hit and an extracted fact open the correct passage, cell range, slide, or crop.
2. **Deliver the local file-list workflow.** Import, search, query facts and tables, inspect evidence, and replace files. Ask which regions missed plan, what reasons management gave, and which actions were assigned. Trace the calculations, explanations, and owners to separate evidence sources.
3. **Qualify shared execution.** Run the same fixtures through one local worker, several local workers, and multiple server workers with fixed model outputs. Replace a file while a job is running, stop a worker mid-ingest, revoke access, and delete one of two documents supporting a claim. Verify publication and retraction, then measure scoped retrieval recall, p95 and p99 latency, connection wait, peak memory, and job age during a bulk import.
4. **Extend from measured demand.** Qualify one cloud connector, a domain-model editor, and one accelerated path. Consider specialized search, a graph engine, or a Datalog runtime when the workload makes their value measurable.

Keep parser selection by format, the first connector, hardware packaging, and pilot performance targets open until the fixture tests and representative libraries provide data for those decisions.

## License

Rustybrain is licensed under the GNU Affero General Public License version 3 only (`AGPL-3.0-only`). See [LICENSE](LICENSE).
