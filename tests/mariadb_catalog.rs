use std::{
    io::Write,
    panic,
    process::{self, Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static TEST_DATABASE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

const INITIAL_SCHEMA: &str = include_str!("../migrations/0001_catalog.sql");
const REVISION_IDENTITY_MIGRATION: &str =
    include_str!("../migrations/0002_source_revision_identity.sql");
const CITATION_SELECTION_MIGRATION: &str =
    include_str!("../migrations/0003_citation_selection.sql");

fn sql(database: Option<&str>, statements: &str) -> Output {
    let socket = std::env::var_os("RUSTYBRAIN_MARIADB_TEST_SOCKET")
        .expect("set RUSTYBRAIN_MARIADB_TEST_SOCKET to a disposable MariaDB server's socket");
    let mut command = Command::new("mariadb");
    command
        .args(["--no-defaults", "--protocol=SOCKET", "--socket"])
        .arg(socket)
        .args(["--user=root", "--batch", "--raw", "--skip-column-names"]);
    if let Some(database) = database {
        command.arg(database);
    }
    let mut client = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the MariaDB client");
    client
        .stdin
        .take()
        .expect("client stdin")
        .write_all(statements.as_bytes())
        .expect("send the SQL");
    client.wait_with_output().expect("MariaDB client response")
}

fn succeeded(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 test query output")
}

fn rejected(output: Output, error_code: u16) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "expected MariaDB error {error_code}"
    );
    assert!(stderr.contains(&format!("ERROR {error_code} ")), "{stderr}");
}

fn resolve(database: &str, library: &str, reader: &str, citation: &str) -> String {
    // Each probe opens a fresh client connection. Inputs are fixture literals.
    succeeded(sql(
        Some(database),
        &format!(
            "SELECT c.revision_id, c.representation_id, c.anchor_id, LOWER(HEX(r.manifest_sha256))
             FROM citation_bindings c
             JOIN library_grants g ON (g.workspace_id, g.library_id) = (c.workspace_id, c.library_id)
             JOIN representations r
               ON (r.workspace_id, r.library_id, r.source_id, r.revision_id, r.representation_id)
                = (c.workspace_id, c.library_id, c.source_id, c.revision_id, c.representation_id)
             WHERE c.workspace_id = 'work' AND c.library_id = '{library}' AND c.citation_id = '{citation}'
               AND g.principal_id = '{reader}' AND g.action = 'read_content';"
        ),
    ))
}

#[test]
#[ignore = "requires a disposable MariaDB server and the mariadb client"]
fn mariadb_catalog_enforces_ownership_history_and_revocation() {
    with_test_database(exercise_catalog);
}

#[test]
#[ignore = "requires a disposable MariaDB server and the mariadb client"]
fn mariadb_catalog_resumes_revision_identity_migration() {
    with_test_database(exercise_interrupted_migration);
}

fn with_test_database(exercise: impl FnOnce(&str) + panic::UnwindSafe) {
    let clock = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sequence = TEST_DATABASE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let database = format!("rustybrain_catalog_{}_{clock}_{sequence}", process::id());
    succeeded(sql(None, &format!("CREATE DATABASE {database};")));
    let result = panic::catch_unwind(|| exercise(&database));
    succeeded(sql(None, &format!("DROP DATABASE {database};")));
    if let Err(error) = result {
        panic::resume_unwind(error);
    }
}

fn exercise_catalog(database: &str) {
    succeeded(sql(Some(database), INITIAL_SCHEMA));
    succeeded(sql(Some(database), REVISION_IDENTITY_MIGRATION));
    succeeded(sql(Some(database), CITATION_SELECTION_MIGRATION));
    succeeded(sql(
        Some(database),
        include_str!("../migrations/0004_keyword_search.sql"),
    ));
    succeeded(sql(
        Some(database),
        "INSERT INTO libraries VALUES ('work', 'finance'), ('work', 'sales');
         INSERT INTO sources VALUES ('work', 'finance', 'shared-file'), ('work', 'sales', 'shared-file');
         INSERT INTO source_revisions VALUES
            ('work', 'finance', 'shared-file', 'r1', UNHEX(REPEAT('11', 32)), 10),
            ('work', 'sales', 'shared-file', 'r1', UNHEX(REPEAT('11', 32)), 10);
         INSERT INTO representations VALUES
            ('work', 'finance', 'shared-file', 'r1', 'finance-rep', UNHEX(REPEAT('aa', 32)), 'finance/first'),
            ('work', 'sales', 'shared-file', 'r1', 'sales-rep', UNHEX(REPEAT('bb', 32)), 'sales/first');
         INSERT INTO representation_anchors VALUES
            ('work', 'finance', 'shared-file', 'r1', 'finance-rep', 1),
            ('work', 'sales', 'shared-file', 'r1', 'sales-rep', 1);
         INSERT INTO citation_bindings VALUES
            ('finance-citation', 'work', 'finance', 'shared-file', 'r1', 'finance-rep', 1, NULL, NULL),
            ('sales-citation', 'work', 'sales', 'shared-file', 'r1', 'sales-rep', 1, NULL, NULL);
         INSERT INTO library_grants VALUES
            ('work', 'finance', 'reader', 'read_content'),
            ('work', 'finance', 'reader', 'maintain_content'),
            ('work', 'finance', 'both', 'read_content'),
            ('work', 'sales', 'both', 'read_content');
         INSERT INTO library_grants VALUES ('work', 'finance', 'reader', 'read_content')
            ON DUPLICATE KEY UPDATE action = VALUES(action);",
    ));

    rejected(
        sql(
            Some(database),
            "INSERT INTO citation_bindings VALUES
                ('wrong-owner', 'work', 'finance', 'shared-file', 'r1', 'sales-rep', 1, NULL, NULL);",
        ),
        1452,
    );
    rejected(
        sql(
            Some(database),
            "INSERT INTO citation_bindings VALUES
                ('finance-citation', 'work', 'sales', 'shared-file', 'r1', 'sales-rep', 1, NULL, NULL);",
        ),
        1062,
    );
    for range in ["NULL, 5", "5, NULL", "5, 5", "7, 5"] {
        rejected(
            sql(
                Some(database),
                &format!("INSERT INTO citation_bindings VALUES
                    ('bad-selection', 'work', 'finance', 'shared-file', 'r1', 'finance-rep', 1, {range});"),
            ),
            4025,
        );
    }
    succeeded(sql(
        Some(database),
        "INSERT INTO citation_bindings VALUES
            ('selected', 'work', 'finance', 'shared-file', 'r1', 'finance-rep', 1, 3, 4);",
    ));
    rejected(
        sql(
            Some(database),
            "UPDATE citation_bindings SET selection_end = 5 WHERE citation_id = 'selected';",
        ),
        1644,
    );
    rejected(
        sql(
            Some(database),
            "UPDATE citation_bindings SET library_id = 'sales', representation_id = 'sales-rep'
             WHERE citation_id = 'finance-citation';",
        ),
        1644,
    );
    rejected(
        sql(
            Some(database),
            "UPDATE representations SET manifest_sha256 = UNHEX(REPEAT('ff', 32))
             WHERE library_id = 'finance' AND representation_id = 'finance-rep';",
        ),
        1644,
    );

    succeeded(sql(
        Some(database),
        "INSERT INTO source_revisions VALUES ('work', 'finance', 'shared-file', 'legacy', NULL, NULL);
         UPDATE source_revisions SET original_sha256 = UNHEX(REPEAT('33', 32)), original_byte_len = 30
             WHERE library_id = 'finance' AND revision_id = 'legacy';
         INSERT INTO source_revisions VALUES
             ('work', 'finance', 'shared-file', 'legacy', UNHEX(REPEAT('33', 32)), 30)
             ON DUPLICATE KEY UPDATE original_sha256 = VALUES(original_sha256),
                                     original_byte_len = VALUES(original_byte_len);",
    ));
    for attempted_update in [
        "original_sha256 = UNHEX(REPEAT('44', 32))",
        "original_byte_len = 31",
        "original_sha256 = UNHEX(REPEAT('44', 32)), original_byte_len = 31",
        "original_sha256 = NULL, original_byte_len = NULL",
    ] {
        rejected(
            sql(
                Some(database),
                &format!(
                    "UPDATE source_revisions SET {attempted_update}
                     WHERE library_id = 'finance' AND revision_id = 'legacy';"
                ),
            ),
            1644,
        );
    }
    assert_eq!(
        succeeded(sql(
            Some(database),
            "SELECT LOWER(HEX(original_sha256)), original_byte_len FROM source_revisions
             WHERE library_id = 'finance' AND revision_id = 'legacy';",
        )),
        format!("{}\t30\n", "33".repeat(32)),
    );

    let original = format!("r1\tfinance-rep\t1\t{}\n", "aa".repeat(32));
    assert_eq!(
        resolve(database, "finance", "reader", "finance-citation"),
        original
    );
    assert_eq!(resolve(database, "sales", "reader", "sales-citation"), "");
    assert_eq!(resolve(database, "finance", "both", "sales-citation"), "");
    assert_eq!(resolve(database, "finance", "both", "wrong-owner"), "");
    assert_eq!(
        resolve(database, "sales", "both", "sales-citation"),
        format!("r1\tsales-rep\t1\t{}\n", "bb".repeat(32))
    );

    succeeded(sql(
        Some(database),
        "INSERT INTO source_revisions VALUES
            ('work', 'finance', 'shared-file', 'r2', UNHEX(REPEAT('22', 32)), 20);
         INSERT INTO representations VALUES
            ('work', 'finance', 'shared-file', 'r2', 'finance-new', UNHEX(REPEAT('cc', 32)), 'finance/second');
         INSERT INTO representation_anchors VALUES ('work', 'finance', 'shared-file', 'r2', 'finance-new', 1);
         INSERT INTO citation_bindings VALUES
            ('finance-replacement', 'work', 'finance', 'shared-file', 'r2', 'finance-new', 1, NULL, NULL);",
    ));
    assert_eq!(
        resolve(database, "finance", "reader", "finance-citation"),
        original
    );
    assert_eq!(
        resolve(database, "finance", "reader", "finance-replacement"),
        format!("r2\tfinance-new\t1\t{}\n", "cc".repeat(32))
    );

    let removed = succeeded(sql(
        Some(database),
        "DELETE FROM library_grants
         WHERE workspace_id = 'work' AND library_id = 'finance'
             AND principal_id = 'reader' AND action = 'read_content';
         SELECT ROW_COUNT();",
    ));
    assert_eq!(removed, "1\n");
    assert_eq!(
        resolve(database, "finance", "reader", "finance-citation"),
        ""
    );
    assert_eq!(
        resolve(database, "finance", "both", "finance-citation"),
        original
    );
}

fn exercise_interrupted_migration(database: &str) {
    succeeded(sql(Some(database), INITIAL_SCHEMA));
    let (columns, _) = REVISION_IDENTITY_MIGRATION
        .split_once("\nDELIMITER //\n")
        .unwrap();
    succeeded(sql(Some(database), columns));
    succeeded(sql(
        Some(database),
        "INSERT INTO libraries VALUES ('work', 'finance');
         INSERT INTO sources VALUES ('work', 'finance', 'document');
         INSERT INTO source_revisions VALUES
            ('work', 'finance', 'document', 'pinned', UNHEX(REPEAT('11', 32)), 10),
            ('work', 'finance', 'document', 'legacy', NULL, NULL);",
    ));
    let trigger_count = "SELECT COUNT(*) FROM information_schema.TRIGGERS
                         WHERE TRIGGER_SCHEMA = DATABASE()
                           AND TRIGGER_NAME = 'source_revision_original_immutable';";
    assert_eq!(succeeded(sql(Some(database), trigger_count)), "0\n");

    for _ in 0..2 {
        succeeded(sql(Some(database), REVISION_IDENTITY_MIGRATION));
        assert_eq!(succeeded(sql(Some(database), trigger_count)), "1\n");
    }
    assert_eq!(
        succeeded(sql(
            Some(database),
            "SELECT revision_id, LOWER(HEX(original_sha256)), original_byte_len
             FROM source_revisions ORDER BY revision_id;",
        )),
        format!("legacy\tNULL\tNULL\npinned\t{}\t10\n", "11".repeat(32)),
    );
    rejected(
        sql(
            Some(database),
            "UPDATE source_revisions SET original_byte_len = 11 WHERE revision_id = 'pinned';",
        ),
        1644,
    );
    rejected(
        sql(
            Some(database),
            "UPDATE source_revisions SET original_byte_len = 11 WHERE revision_id = 'legacy';",
        ),
        4025,
    );
}
