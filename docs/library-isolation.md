# Libraries, ownership, and permissions

## Decision

A **library** is a collection of source items, their captured history, and everything Rustybrain derives from them. It is the primary unit of ownership, isolation, and authorization. A workbook, its original cells, its searchable passages, their embeddings, a calculated result, and the observations supporting a claim all belong to the library that admitted the workbook. A library has a stable ID and its own grants. Two libraries in the same workspace are independent, even when the same person created them or they contain identical files.

For example, Finance and Sales can each import `March.xlsx`. Finance can also add private meeting notes explaining a shortfall. A Sales reader can calculate a result from the Sales workbook. Searching for its explanation in Sales cannot surface the Finance notes, a fact extracted from them, or even a count of hidden matches. Replacing the Finance workbook or removing its readers leaves the Sales copy and its citations usable.

This is a design contract for the local and hosted engines. Intake already carries a library ID on each source revision. The first persistent storage milestone establishes ownership and enforces access when reopening evidence. [Existing source revision](../src/lib.rs) · [Implementation tracker](implementation-status.md)

## What a library owns

Each library belongs to one workspace. The local inspector, hosted service, and integration tests all use MariaDB and the same schema. Libraries share tables. Scoped keys and foreign keys tie each library-owned row to its workspace and library, directly or through a constrained parent. A foreign key enforces ownership on writes. Each read must also select the requested scope and check the caller’s current grant.

### Where library data lives

MariaDB is the system of record for a library’s state and the database queried by search and fact consumers. Each sealed package preserves one interpretation of one source revision. The table describes the target design as each capability ships.

| Capability | Durable MariaDB data | Package or artifact data |
| --- | --- | --- |
| Ownership and source history | Library identity and grants, source identities and revisions, provider bindings, sync cursors, access restrictions, deletion state, and handles to retained originals. A rename preserves the scoped source ID. | Exact captured file bytes or provider snapshots. |
| Representations and evidence | Representation identity, registered manifest digest and storage location, anchor membership, and immutable public citation bindings. | Canonical Markdown, typed blocks, byte maps, native locators, extraction coverage, and referenced images, placements, renders, and crops. |
| Keyword and vector search | Searchable passage rows, their evidence references, full-text indexes, embedding vectors, model profiles, and vector indexes. A hit identifies its library, output version, and source evidence. | The retained text or image used to verify a hit. |
| Facts and domain models | Library-specific model versions, entities, claims, qualifiers, observations, and links to supporting anchors or proofs. An observation in Finance cannot support a claim in Sales. | The passages, cells, or image regions that support the observation. |
| Table analysis | Dataset identities, projection versions, input and evidence references, and dependencies for retained calculations. Recurring workloads may also use ordinary MariaDB tables. | Source-backed grids and versioned Parquet projections. DuckDB reads the authorized projections selected through MariaDB. |
| Publication and execution | Immutable publications and current pointers, output readiness, jobs, leases, staging and retention records, and cleanup progress. | Staged and retained payloads addressed by those records. |

For example, a fact query reads claim and observation rows in MariaDB. It can return a supported claim and a citation without opening a document. When the reader follows the citation, MariaDB resolves its owner, current access, representation, and anchor. The evidence reader then opens the verified package to retrieve the exact source range. The same path connects a full-text or vector hit to its evidence. [Storage and search](../README.md#storage-and-search)

The current schema covers libraries, grants, sources, revision identities, representations, anchor membership, and citation bindings. An anchor row establishes that the anchor belongs to the representation. The sealed package supplies the anchor's byte map or native coordinates. The [keyword migration](../migrations/0004_keyword_search.sql) adds passages, term occurrences, indexing requests, and keyword publications. Vector, graph, dataset, and job tables follow with their consumers. [Initial MariaDB migration](../migrations/0001_catalog.sql) · [Implementation tracker](implementation-status.md)

A revision fixes the original's length and SHA-256. Representations can share a revision when those values match. A MariaDB trigger allows the initial pin and prevents later changes to either value. Apply migrations in order before enabling catalog writers. If migration `0002` was interrupted between adding the columns and creating the trigger, rerun the whole file to complete it. On the first registration for an old revision, the upgraded catalog checks the existing sealed representations before recording the identity. If those packages disagree, their citations remain readable and further registrations for that revision are rejected. [Revision identity migration](../migrations/0002_source_revision_identity.sql)

## Who may act

The host authenticates a person or service identity. Rustybrain resolves the requested library in the caller’s trusted workspace and checks its current grants for the requested action. Unknown grants default to denial. Workspace membership alone confers no library access. A user can read Finance, maintain Sales, and have no access to another library in the same workspace.

| Action | Operations it permits in the selected library |
| --- | --- |
| Read content | Discover and open the library, search, query facts and tables, inspect available history, and open authorized evidence. Library listings include only libraries the caller may discover. |
| Maintain content | Import, replace, remove, or reprocess sources and configure their processing. A read-only caller cannot change a source. |
| Manage access | Grant or revoke actions for people or service identities in this library. Changing another library’s grants requires authority there. |

These actions are independent checks. A host can bundle them into roles. Library creation is a workspace operation that creates the library and its initial administrator grant together. The local edition can grant its owner all three actions and call the same application entry points. Groups, role administration, and choice of identity provider can follow. The host constructs `Caller` from an authenticated session or trusted local identity. The approved identity and action types are in the [Rust library contract](../src/library.rs).

For a connected source, effective read access also requires any viewer permission the source binding demands. The credential used to ingest a shared folder authorizes acquisition. Each viewer still needs an applicable grant. When provider authorization is required, the connector defines how recently it must have been verified. Withhold the affected content when fresh authority cannot be established.

## Where enforcement happens

1. **At entry.** Every library operation carries an authenticated caller, a selected library, and an action. Resolve the caller and current policy at the application boundary shared by the inspector, API, and agent tools. Restrict handles passed to repositories, the evidence reader, and analysis workers to that scope.
2. **During selection.** Select eligible publications, sources, and datasets inside the authorized scope before ranking, traversing, aggregating, or counting. Both keyword and vector retrieval must satisfy this rule. Global top results followed by a library filter can hide valid local matches. If a shared index cannot meet the scope contract, use scoped exact retrieval or a library-specific index. Library-local results, counts, and exposed ranking statistics must exclude other libraries’ content.
3. **When opening evidence.** For an operation such as `open_evidence(caller, library_id, citation_id)`, resolve the citation in the requested library, check the caller’s current `ReadContent` grant and source access, and then fetch the excerpt or asset. An unknown ID, scope mismatch, or denied read returns the same public `Unavailable` result. Authorized callers can receive more specific states such as expired history.
4. **When serving derived or deferred results.** Recheck access when returning a cached answer, download, job result, or drill-down. Cache entries carry their library, pinned versions, and dependencies. An aggregate depends on every dataset used, including a dataset used only to filter rows. A graph qualifier needs a visible supporting observation, and a derived claim needs an authorized proof. A cache hit goes through the same access decision as a fresh read.

The initial query API operates on one library per call. A future multi-library search can query each explicitly requested and authorized library and combine the returned hits with their original library IDs and citations. Persisting combined results or copying content into another library requires a separate, explicit sharing or import operation with defined destination permissions.

## Storage, publication, and revocation

The catalog binds each package and artifact handle to its owning library. The sealed package records its source identity, representation, and evidence mappings. Mutable grants live in the catalog or its policy service. A seal verifies integrity. The catalog determines whether the caller can read the sealed bytes. Local files are private to the host OS account, and hosted object storage is private to the service. The engine’s permission checks govern access through Rustybrain. Anyone given a raw exported copy controls those bytes independently.

Registration stores the verified manifest SHA-256 alongside the representation and its directory relative to the configured package root. The verifier resolves the directory inside that root. The evidence reader checks that the manifest it opens matches the digest registered for that representation.

The catalog issues each `CitationId` and durably binds it to one workspace, library, source revision, representation, and anchor. The binding can include a validated half-open Markdown selection. Reopening by citation ID uses the saved range, and an explicit range can narrow it. A binding with null endpoints opens the whole anchor by default. A request using another library ID fails the ownership check even if both packages contain an anchor with the same local ID. [Saved selection migration](../migrations/0003_citation_selection.sql)

A citation insert must validate the entire ownership chain before committing. The source belongs to the stated workspace and library, the revision belongs to that source, and the sealed representation belongs to that revision and contains the anchor. Use the full scoped identity in each parent lookup. For example, Finance and Sales can each contain `AnchorId(1)`, and a Finance citation must fail insertion if it names the Sales representation. The [catalog record shapes](../src/catalog.rs) carry the full ownership chain.

Use a catalog-wide unique key for `CitationId` and insert bindings without an update path. Replacing a source or reparsing its revision creates a new binding when new evidence is cited. Use a unique key on `(workspace_id, library_id, principal_id, action)` for grants. Granting the same action twice has the effect of granting it once. Revoking it once removes that grant and leaves the citation binding available to other authorized readers.

Use library-scoped storage handles from the first implementation. Libraries may share a database server, object store, workers, and model binaries. Start with content reuse inside a library. If identical bytes are later deduplicated physically across libraries, keep independent library-owned references and authorize every read through one of those references. Deleting or expiring one library’s copy must preserve bytes still retained by another. The public API never exposes a global hash lookup or a cross-library deduplication result.

A publication pin identifies the versions an answer used. On every new read, check the current grant, including for an old pin. Once a local grant revocation commits, a subsequent read must observe it even if the permission or result was previously cached. Shared deployments can implement this with a transactionally updated policy version checked at read time. Publication history and evidence IDs stay stable for users who retain access. A deleted library becomes unreadable at the catalog boundary before asynchronous physical cleanup. [Document publication and retention](../README.md#document-publication-and-retention)

Jobs carry the owning workspace and library, the initiating or delegated identity, the intended generation, and the allowed operation. A worker checks its authority on claim and again before committing output. A scheduled sync can use a narrowly scoped library service identity. A user-delegated job that loses its grant cannot publish using the worker’s broader service credentials. Keyword indexing stores the initiating principal with the durable request. The worker and initiator must both retain maintenance access through staging and publication. Starting a newer generation stops unfinished older requests from staging further batches. Lease checks and publication fencing apply alongside authorization.

## Acceptance by milestone

| Milestone | Evidence required |
| --- | --- |
| First local citation | Create Finance and Sales with a minimal test policy, import the same Markdown into both, and restart the inspector. A Finance-only reader opens the Finance citation and receives `Unavailable` for the Sales citation under either library ID. A reader with access to both libraries receives `Unavailable` for the Sales citation under the Finance library ID. Revoke the Finance-only reader’s grant and retry the original Finance citation as both readers. The revoked reader receives `Unavailable` while the other still opens the original evidence. |
| First local catalog | Give Finance and Sales separate sealed representations that both contain `AnchorId(1)`. Reject an attempt to persist a Finance binding to the Sales representation, and verify that the rejected citation remains unavailable after reopening the catalog. Reject a duplicate citation ID even when the requested target is otherwise valid. Reopen a historical citation after replacement or reparse and verify its original target. Grant the same action twice, revoke it once, and check that the other authorized reader retains access. |
| Publication and derived outputs | Replace one copy while a reader holds a pin. Fresh reads use the published replacement, the authorized pin opens the original, and the other library is unaffected. Put a distinctive passage, vector match, fact, and table value in Finance. Queries in Sales return only Sales hits, counts, proofs, and calculation inputs. Attempt to publish a Sales output referencing Finance evidence and verify that storage rejects it. |
| Shared access and recovery | Repeat the scope-mismatch checks across workspaces. Revoke access between enqueue and commit, and between computation and delivery of a cached result. Remove access to one of two sources supporting a fact and verify that qualifiers supported only by the revoked source disappear. Delete one library and simulate a cleanup retry. Restore catalog and artifacts together and verify current policy before serving reads. |

The first milestone uses MariaDB and a locally configured package directory. A trusted local identity and test grants are sufficient to exercise the ownership check in the first reader that can return stored evidence. [Package and evidence design](document-representation.md#the-document-package)

The [MariaDB schema test](../tests/mariadb_catalog.rs) applies the production migration in a disposable database and uses fresh MariaDB client connections for read checks. Run it with `RUSTYBRAIN_MARIADB_TEST_SOCKET=/path/to/test.sock cargo test --test mariadb_catalog -- --ignored` against a disposable instance. The test connects as the local root account and removes only the database it created.

The [Rust catalog tests](../src/catalog/tests.rs) use SQLx and apply the same migration. One reopens the catalog with a new pool and checks grant decisions and manifest integrity. The other writes and registers real packages, replaces the inputs, and opens exact evidence in a fresh inspector process. Run the MariaDB tests with `RUSTYBRAIN_MARIADB_TEST_SOCKET=/path/to/test.sock cargo test mariadb_catalog -- --ignored`.
