/// The workspace that owns a library, including in the local edition.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceId(pub String);

/// A person or service identity in a workspace.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PrincipalId(pub String);

/// Identity that the host constructs from an authenticated session or a
/// trusted local identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub workspace_id: WorkspaceId,
    pub principal_id: PrincipalId,
}

/// An independently grantable action in a library. Each operation checks
/// its required action against the caller's current grants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LibraryAction {
    ReadContent,
    MaintainContent,
    ManageAccess,
}

/// Opaque identifier issued by the catalog and durably bound to its
/// workspace, library, source revision, representation, and anchor.
///
/// An evidence read checks the binding and the caller's current
/// `ReadContent` grant. Unknown identifiers, scope mismatches, and denied
/// reads all produce the same public unavailable result.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub struct CitationId(pub String);
