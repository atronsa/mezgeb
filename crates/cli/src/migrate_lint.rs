//! Migration linter: refuses lock-unsafe and compatibility-breaking DDL in new
//! migrations before they can merge (ADR-0033 §3/§4, roadmap 3.11 §4).
//!
//! The two biggest tables, `journal_entries` and `journal_lines`, are
//! append-only and only grow. A migration that takes a long or exclusive lock on
//! one of them, or rewrites it, stalls every posting for the duration — an outage
//! for a money service. This linter reads each migration's `*.up.sql` and rejects
//! the DDL shapes that cause that, so the rule in ADR-0033 §3 is enforced rather
//! than merely written down.
//!
//! It is a static check over SQL text, not a parser; it is deliberately
//! conservative (it would rather flag a safe statement than miss an unsafe one).
//! The only way past a flag is an explicit, reviewed annotation on the line above
//! the statement:
//!
//! ```sql
//! -- mezgeb:lint-allow <rule>: <reason>
//! ```
//!
//! which names the rule being waived and why. The annotation is in the diff, so
//! it is reviewed like any other change; a silent override is impossible.
//!
//! Migrations at or below [`BASELINE_VERSION`] predate the policy. They are
//! merged, their checksums are fixed, and the checklist forbids editing a merged
//! migration, so they are grandfathered rather than retro-fitted; the policy
//! applies from the next migration on. See `docs/runbooks/deploy.md`.

use std::fmt;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

/// Migrations with a version at or below this one predate the lock-safe-DDL
/// policy (ADR-0033) and are not linted. It is the schema head when the policy
/// was introduced in step 3.11; every later migration is linted.
pub const BASELINE_VERSION: i64 = 25;

/// Every rule the linter knows, by stable id. A `-- mezgeb:lint-allow` must name
/// one of these; a typo is itself refused ([`Rule::LintAllowUnknownRule`]).
pub const RULE_IDS: &[&str] = &[
    "index-concurrently",
    "concurrently-needs-no-transaction",
    "add-column-not-null",
    "alter-column-type",
    "set-not-null",
    "drop-column",
    "drop-table",
    "rename",
    "lock-timeout",
];

/// One problem the linter found, anchored to a migration and a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// The rule id, as in [`RULE_IDS`] (or a meta-rule for a malformed allow).
    pub rule: &'static str,
    pub version: i64,
    /// The migration's name, e.g. `0026_add_wallet_label`.
    pub migration: String,
    /// 1-based line in the `.up.sql` file.
    pub line: usize,
    pub message: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}.up.sql:{} [{}] {}",
            self.migration, self.line, self.rule, self.message
        )
    }
}

// --- regexes, compiled once -------------------------------------------------

static WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("valid lint regex"));
static CREATE_TABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^create\s+(?:unlogged\s+)?table\s+(?:if\s+not\s+exists\s+)?([^\s(]+)")
        .expect("valid lint regex")
});
static CREATE_INDEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^create\s+(?:unique\s+)?index\s+(concurrently\s+)?(?:if\s+not\s+exists\s+)?\S+\s+on\s+(?:only\s+)?([^\s(]+)",
    )
    .expect("valid lint regex")
});
static DROP_INDEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^drop\s+index\s+(concurrently\s+)?").expect("valid lint regex"));
static DROP_TABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^drop\s+table\s+(?:if\s+exists\s+)?([^\s;]+)").expect("valid lint regex")
});
static ALTER_TABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^alter\s+table\s+(?:only\s+)?(?:if\s+exists\s+)?([^\s]+)\s+(.*)$")
        .expect("valid lint regex")
});
static LOCK_TIMEOUT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^set\s+(?:local\s+)?lock_timeout").expect("valid lint regex"));
static ADD_COLUMN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"add\s+(?:column\s+)?(?:if\s+not\s+exists\s+)?").expect("valid lint regex")
});
static ALTER_COLUMN_TYPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"alter\s+column\s+\S+\s+(?:set\s+data\s+)?type\s+").expect("valid lint regex")
});
static SET_NOT_NULL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"alter\s+column\s+\S+\s+set\s+not\s+null").expect("valid lint regex")
});
static DROP_COLUMN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"drop\s+column\b").expect("valid lint regex"));
static DEFAULT_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bdefault\b").expect("valid lint regex"));
static DEFAULT_VALUE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bdefault\b\s*([^,]*)").expect("valid lint regex"));
static LINT_ALLOW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*--\s*mezgeb:lint-allow\s+([a-z0-9-]+)\s*(?::\s*(.*))?$")
        .expect("valid lint regex")
});

/// A single statement, lower-cased and whitespace-collapsed for matching, with
/// the 1-based line where it starts in the original file.
struct Stmt {
    start_line: usize,
    text: String,
}

/// An allow annotation found in the file: the comment's line and the rule it
/// waives.
struct Allow {
    line: usize,
    rule: String,
}

/// Lint one migration's up-SQL. `name` is the file's stem (e.g.
/// `0026_add_label`). Returns every violation, already filtered by the
/// annotations present.
pub fn lint_sql(version: i64, name: &str, sql: &str) -> Vec<Violation> {
    // Migrations at or below the baseline predate the policy and are not linted.
    if version <= BASELINE_VERSION {
        return Vec::new();
    }
    let mut out = Vec::new();
    let orig_lines: Vec<&str> = sql.lines().collect();
    let no_transaction = sql.starts_with("-- no-transaction");

    // 1. Validate every lint-allow annotation, and collect the valid ones.
    let mut allows: Vec<Allow> = Vec::new();
    for (i, raw) in orig_lines.iter().enumerate() {
        let line = i + 1;
        if let Some(caps) = LINT_ALLOW.captures(raw) {
            let rule = caps
                .get(1)
                .map(|m| m.as_str().to_owned())
                .unwrap_or_default();
            let reason = caps.get(2).map(|m| m.as_str().trim()).unwrap_or("");
            if !RULE_IDS.contains(&rule.as_str()) {
                out.push(meta(
                    version,
                    name,
                    line,
                    "lint-allow-unknown-rule",
                    format!(
                        "unknown rule {rule:?}; known rules: {}",
                        RULE_IDS.join(", ")
                    ),
                ));
                continue;
            }
            if reason.is_empty() {
                out.push(meta(version, name, line, "lint-allow-needs-reason",
                    format!("`lint-allow {rule}` must give a reason: `-- mezgeb:lint-allow {rule}: <why it is safe>`")));
                continue;
            }
            allows.push(Allow { line, rule });
        }
    }

    // 2. Mask strings, comments and $$-bodies, then split into statements.
    let masked = mask(sql);
    let statements = split_statements(&masked);
    let created = created_tables(&statements);

    // 3. Apply the rules, collecting unsuppressed violations.
    let mut file_sets_lock_timeout = false;
    let mut existing_ddl_line: Option<usize> = None;
    let mut raw_violations: Vec<Violation> = Vec::new();

    for st in &statements {
        let s = &st.text;
        if LOCK_TIMEOUT.is_match(s) {
            file_sets_lock_timeout = true;
        }

        if let Some(caps) = CREATE_INDEX.captures(s) {
            let concurrently = caps.get(1).is_some();
            let table = norm_table(&caps[2]);
            let on_existing = !created.contains(&table);
            if on_existing {
                existing_ddl_line.get_or_insert(st.start_line);
                if !concurrently {
                    raw_violations.push(v(version, name, st.start_line, "index-concurrently",
                        format!("CREATE INDEX on existing table {table} locks it against writes while the index builds; use CREATE INDEX CONCURRENTLY (and `-- no-transaction`).")));
                }
            }
            if concurrently && !no_transaction {
                raw_violations.push(v(version, name, st.start_line, "concurrently-needs-no-transaction",
                    "CONCURRENTLY cannot run inside a transaction; put `-- no-transaction` on the first line of the migration.".to_owned()));
            }
        } else if DROP_INDEX.captures(s).is_some() {
            existing_ddl_line.get_or_insert(st.start_line);
            let concurrently = s.contains("concurrently");
            if concurrently && !no_transaction {
                raw_violations.push(v(version, name, st.start_line, "concurrently-needs-no-transaction",
                    "DROP INDEX CONCURRENTLY cannot run inside a transaction; put `-- no-transaction` on the first line of the migration.".to_owned()));
            }
        } else if let Some(caps) = DROP_TABLE.captures(s) {
            let table = norm_table(&caps[1]);
            if !created.contains(&table) {
                existing_ddl_line.get_or_insert(st.start_line);
                raw_violations.push(v(version, name, st.start_line, "drop-table",
                    format!("DROP TABLE {table} breaks a still-running old version and loses data; drop only as a contract step once no version reads it, then allow this rule.")));
            }
        } else if let Some(caps) = ALTER_TABLE.captures(s) {
            let table = norm_table(&caps[1]);
            let rest = caps[2].to_owned();
            if !created.contains(&table) {
                existing_ddl_line.get_or_insert(st.start_line);
                lint_alter(
                    version,
                    name,
                    st.start_line,
                    &table,
                    &rest,
                    &mut raw_violations,
                );
            }
        }
    }

    if let Some(line) = existing_ddl_line.filter(|_| !file_sets_lock_timeout) {
        raw_violations.push(v(version, name, line, "lock-timeout",
            "a migration that alters an existing table or builds an index on one must `SET lock_timeout` (e.g. `SET lock_timeout = '3s';`) so it fails fast instead of blocking postings behind a lock.".to_owned()));
    }

    // 4. Drop any violation whose rule is allowed on the line(s) directly above.
    for viol in raw_violations {
        if !is_allowed(&orig_lines, viol.line, viol.rule, &allows) {
            out.push(viol);
        }
    }
    out.sort_by_key(|x| (x.line, x.rule));
    out
}

/// The actions inside an `ALTER TABLE <existing> …` body.
fn lint_alter(
    version: i64,
    name: &str,
    line: usize,
    table: &str,
    rest: &str,
    out: &mut Vec<Violation>,
) {
    if ALTER_COLUMN_TYPE.is_match(rest) {
        out.push(v(version, name, line, "alter-column-type",
            format!("ALTER COLUMN … TYPE on {table} rewrites the whole table under an exclusive lock; add a new column, backfill, then switch over across releases.")));
    }
    if SET_NOT_NULL.is_match(rest) {
        out.push(v(version, name, line, "set-not-null",
            format!("SET NOT NULL on {table} scans the whole table under ACCESS EXCLUSIVE; add a `CHECK (col IS NOT NULL) NOT VALID` then `VALIDATE CONSTRAINT`, which PostgreSQL lets SET NOT NULL reuse cheaply.")));
    }
    if DROP_COLUMN.is_match(rest) {
        out.push(v(version, name, line, "drop-column",
            format!("DROP COLUMN on {table} breaks a still-running old version that selects it; drop only as a contract step once no version reads it, then allow this rule.")));
    }
    if rest.contains("rename") {
        out.push(v(version, name, line, "rename",
            format!("RENAME on {table} breaks a still-running old version; add the new name, backfill, switch over, then drop the old across releases.")));
    }
    // ADD COLUMN … NOT NULL: unsafe without a constant default. (A string- or
    // numeric-literal default is safe and masking has blanked string literals,
    // so an empty captured value means a constant was present.)
    if ADD_COLUMN.is_match(rest) && rest.contains("not null") {
        if !DEFAULT_WORD.is_match(rest) {
            out.push(v(version, name, line, "add-column-not-null",
                format!("ADD COLUMN … NOT NULL without a DEFAULT on {table} fails on a non-empty table; give a constant default, or add nullable, backfill, then SET NOT NULL via a validated CHECK.")));
        } else if let Some(caps) = DEFAULT_VALUE.captures(rest) {
            let value = caps[1].trim();
            if is_volatile_default(value) {
                out.push(v(version, name, line, "add-column-not-null",
                    format!("ADD COLUMN … NOT NULL DEFAULT {value} on {table} rewrites the whole table; use a constant default, or add nullable, backfill, then SET NOT NULL via a validated CHECK.")));
            }
        }
    }
}

/// A default that forces a table rewrite (a function call or a non-constant time
/// function). A string- or numeric-literal constant is safe (PostgreSQL 11+
/// stores it as metadata) and masking has already blanked string literals.
fn is_volatile_default(value: &str) -> bool {
    value.contains('(')
        || value.contains("current_date")
        || value.contains("current_time")
        || value.contains("current_timestamp")
        || value.contains("localtime")
}

fn v(version: i64, name: &str, line: usize, rule: &'static str, message: String) -> Violation {
    Violation {
        rule,
        version,
        migration: name.to_owned(),
        line,
        message,
    }
}

fn meta(version: i64, name: &str, line: usize, rule: &'static str, message: String) -> Violation {
    Violation {
        rule,
        version,
        migration: name.to_owned(),
        line,
        message,
    }
}

/// Is `rule` waived for a statement starting at `line`? True when a
/// `-- mezgeb:lint-allow <rule>: …` sits on the run of comment/blank lines
/// directly above it (and nothing else comes between).
fn is_allowed(orig_lines: &[&str], line: usize, rule: &str, allows: &[Allow]) -> bool {
    // Walk upward over comment and blank lines; stop at the first SQL line.
    let mut i = line; // 1-based line of the statement
    while i > 1 {
        let above = i - 1;
        let text = orig_lines.get(above - 1).map(|s| s.trim()).unwrap_or("");
        let is_comment = text.starts_with("--");
        let is_blank = text.is_empty();
        if is_comment {
            if allows.iter().any(|a| a.line == above && a.rule == rule) {
                return true;
            }
        } else if !is_blank {
            break;
        }
        i = above;
    }
    false
}

/// Table names created (or recreated) in this migration, normalised. DDL on
/// these is not flagged: the table is new, so nobody else holds a lock on it.
fn created_tables(statements: &[Stmt]) -> Vec<String> {
    let mut names = Vec::new();
    for st in statements {
        if let Some(caps) = CREATE_TABLE.captures(&st.text) {
            names.push(norm_table(&caps[1]));
        }
    }
    names
}

/// Lower-case a table name and strip a schema prefix and any quotes, so
/// `public."Foo"` and `foo` compare equal.
fn norm_table(raw: &str) -> String {
    let lower = raw.trim().trim_end_matches(';').to_lowercase();
    let no_schema = lower.rsplit('.').next().unwrap_or(&lower);
    no_schema.trim_matches('"').to_owned()
}

/// Blank out string literals, line comments and `$$`-quoted bodies, replacing
/// each masked character with a space and keeping every newline, so statement
/// splitting and pattern matching never trip over a `;`, `--` or keyword that
/// lives inside one. Line and column positions are preserved.
fn mask(sql: &str) -> String {
    #[derive(PartialEq)]
    enum S {
        Normal,
        Line,
        Str,
        Dollar,
    }
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut st = S::Normal;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let c2 = chars.get(i + 1).copied();
        match st {
            S::Normal => {
                if c == '-' && c2 == Some('-') {
                    st = S::Line;
                    out.push(' ');
                    out.push(' ');
                    i += 2;
                } else if c == '\'' {
                    st = S::Str;
                    out.push(' ');
                    i += 1;
                } else if c == '$' && c2 == Some('$') {
                    st = S::Dollar;
                    out.push(' ');
                    out.push(' ');
                    i += 2;
                } else {
                    out.push(c);
                    i += 1;
                }
            }
            S::Line => {
                if c == '\n' {
                    st = S::Normal;
                    out.push('\n');
                } else {
                    out.push(' ');
                }
                i += 1;
            }
            S::Str => {
                if c == '\'' && c2 == Some('\'') {
                    out.push(' ');
                    out.push(' ');
                    i += 2;
                } else if c == '\'' {
                    st = S::Normal;
                    out.push(' ');
                    i += 1;
                } else {
                    out.push(if c == '\n' { '\n' } else { ' ' });
                    i += 1;
                }
            }
            S::Dollar => {
                if c == '$' && c2 == Some('$') {
                    st = S::Normal;
                    out.push(' ');
                    out.push(' ');
                    i += 2;
                } else {
                    out.push(if c == '\n' { '\n' } else { ' ' });
                    i += 1;
                }
            }
        }
    }
    out
}

/// Split masked SQL into statements on top-level `;`, recording each
/// statement's starting line and giving it lower-cased, whitespace-collapsed.
fn split_statements(masked: &str) -> Vec<Stmt> {
    let mut statements = Vec::new();
    let mut buf = String::new();
    let mut line = 1usize;
    let mut start_line: Option<usize> = None;
    for c in masked.chars() {
        if c == ';' {
            push_stmt(&mut statements, &buf, start_line.unwrap_or(line));
            buf.clear();
            start_line = None;
        } else {
            if !c.is_whitespace() && start_line.is_none() {
                start_line = Some(line);
            }
            buf.push(c);
        }
        if c == '\n' {
            line += 1;
        }
    }
    push_stmt(&mut statements, &buf, start_line.unwrap_or(line));
    statements
}

fn push_stmt(statements: &mut Vec<Stmt>, buf: &str, start_line: usize) {
    let collapsed = WS.replace_all(buf.trim(), " ").to_lowercase();
    if !collapsed.is_empty() {
        statements.push(Stmt {
            start_line,
            text: collapsed,
        });
    }
}

/// Lint every `*.up.sql` migration in `dir` with a version past
/// [`BASELINE_VERSION`]. Returns violations across all of them, oldest first.
pub fn lint_dir(dir: &Path) -> std::io::Result<Vec<Violation>> {
    let mut files: Vec<(i64, String, std::path::PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let file = match path.file_name().and_then(|f| f.to_str()) {
            Some(f) if f.ends_with(".up.sql") => f.to_owned(),
            _ => continue,
        };
        let stem = file.trim_end_matches(".up.sql").to_owned();
        let version: i64 = stem
            .split('_')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(-1);
        files.push((version, stem, path));
    }
    files.sort_by_key(|(version, _, _)| *version);

    let mut out = Vec::new();
    for (version, stem, path) in files {
        if version <= BASELINE_VERSION {
            continue;
        }
        let sql = std::fs::read_to_string(&path)?;
        out.extend(lint_sql(version, &stem, &sql));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: i64 = 26; // a version past the baseline, so rules apply

    fn rules(sql: &str) -> Vec<&'static str> {
        lint_sql(V, "0026_test", sql)
            .into_iter()
            .map(|x| x.rule)
            .collect()
    }

    #[test]
    fn additive_migration_on_new_tables_is_clean() {
        let sql = "\
CREATE TABLE wallet_labels (
    account_id UUID PRIMARY KEY,
    label TEXT NOT NULL DEFAULT ''
);
CREATE INDEX wallet_labels_label ON wallet_labels (label);
CREATE UNIQUE INDEX wallet_labels_one ON wallet_labels ((true));";
        assert!(
            lint_sql(V, "0026_labels", sql).is_empty(),
            "{:?}",
            lint_sql(V, "0026_labels", sql)
        );
    }

    #[test]
    fn index_on_existing_table_must_be_concurrent() {
        let sql = "SET lock_timeout = '3s';\nCREATE INDEX je_idx ON journal_entries (period_id);";
        assert!(rules(sql).contains(&"index-concurrently"));
    }

    #[test]
    fn concurrent_index_needs_no_transaction_and_is_otherwise_ok() {
        let bad = "SET lock_timeout = '3s';\nCREATE INDEX CONCURRENTLY je_idx ON journal_entries (period_id);";
        assert_eq!(rules(bad), vec!["concurrently-needs-no-transaction"]);
        let good = "-- no-transaction\nSET lock_timeout = '3s';\nCREATE INDEX CONCURRENTLY je_idx ON journal_entries (period_id);";
        assert!(
            lint_sql(V, "0026_idx", good).is_empty(),
            "{:?}",
            lint_sql(V, "0026_idx", good)
        );
    }

    #[test]
    fn lock_timeout_is_required_when_touching_an_existing_table() {
        let sql = "CREATE INDEX CONCURRENTLY je_idx ON journal_entries (period_id);";
        // no-transaction missing AND lock_timeout missing
        let got = lint_sql(V, "0026_idx", sql);
        let got_rules: Vec<_> = got.iter().map(|x| x.rule).collect();
        assert!(got_rules.contains(&"lock-timeout"), "{got:?}");
        assert!(
            got_rules.contains(&"concurrently-needs-no-transaction"),
            "{got:?}"
        );
    }

    #[test]
    fn add_not_null_without_default_is_unsafe() {
        let sql = "SET lock_timeout='3s';\nALTER TABLE accounts ADD COLUMN tier TEXT NOT NULL;";
        assert!(rules(sql).contains(&"add-column-not-null"));
    }

    #[test]
    fn add_not_null_with_constant_default_is_safe() {
        let sql = "SET lock_timeout='3s';\nALTER TABLE accounts ADD COLUMN tier TEXT NOT NULL DEFAULT 'basic';";
        assert!(
            lint_sql(V, "0026_tier", sql).is_empty(),
            "{:?}",
            lint_sql(V, "0026_tier", sql)
        );
    }

    #[test]
    fn add_not_null_with_volatile_default_is_unsafe() {
        let sql = "SET lock_timeout='3s';\nALTER TABLE accounts ADD COLUMN created TIMESTAMPTZ NOT NULL DEFAULT now();";
        assert!(rules(sql).contains(&"add-column-not-null"));
    }

    #[test]
    fn type_change_set_not_null_drop_column_and_rename_are_unsafe() {
        for (sql, want) in [
            (
                "SET lock_timeout='3s';\nALTER TABLE accounts ALTER COLUMN balance TYPE NUMERIC;",
                "alter-column-type",
            ),
            (
                "SET lock_timeout='3s';\nALTER TABLE accounts ALTER COLUMN tier SET NOT NULL;",
                "set-not-null",
            ),
            (
                "SET lock_timeout='3s';\nALTER TABLE accounts DROP COLUMN tier;",
                "drop-column",
            ),
            (
                "SET lock_timeout='3s';\nALTER TABLE accounts RENAME COLUMN tier TO grade;",
                "rename",
            ),
            ("SET lock_timeout='3s';\nDROP TABLE accounts;", "drop-table"),
        ] {
            assert!(
                rules(sql).contains(&want),
                "{want} not flagged for {sql:?}: {:?}",
                rules(sql)
            );
        }
    }

    #[test]
    fn an_annotated_allow_waives_exactly_that_rule() {
        let sql = "\
SET lock_timeout = '3s';
-- mezgeb:lint-allow drop-column: the reporting code that read it shipped in v0.8, gone since v0.9
ALTER TABLE accounts DROP COLUMN legacy_tier;";
        assert!(
            lint_sql(V, "0026_drop", sql).is_empty(),
            "{:?}",
            lint_sql(V, "0026_drop", sql)
        );
    }

    #[test]
    fn an_allow_does_not_waive_a_different_rule_or_a_distant_statement() {
        // Allow is for drop-column but the statement renames: rename still fires.
        let sql = "\
SET lock_timeout = '3s';
-- mezgeb:lint-allow drop-column: unrelated
ALTER TABLE accounts RENAME COLUMN tier TO grade;";
        assert!(rules(sql).contains(&"rename"));
    }

    #[test]
    fn an_allow_needs_a_reason_and_a_known_rule() {
        let no_reason = "-- mezgeb:lint-allow drop-column\nSET lock_timeout='3s';\nALTER TABLE accounts DROP COLUMN x;";
        assert!(rules(no_reason).contains(&"lint-allow-needs-reason"));
        let unknown = "-- mezgeb:lint-allow drop-colum: typo\nALTER TABLE accounts DROP COLUMN x;";
        assert!(rules(unknown).contains(&"lint-allow-unknown-rule"));
    }

    #[test]
    fn baseline_migrations_are_not_linted() {
        // The same unsafe SQL at a baseline version produces nothing.
        let sql = "CREATE INDEX je_idx ON journal_entries (period_id);";
        assert!(lint_sql(BASELINE_VERSION, "0006_refunds", sql).is_empty());
    }

    #[test]
    fn keywords_inside_strings_comments_and_function_bodies_are_ignored() {
        let sql = "\
SET lock_timeout = '3s';
-- ALTER TABLE journal_entries DROP COLUMN sequence;  (this is a comment)
CREATE TABLE note (body TEXT NOT NULL DEFAULT 'drop column x; alter table y');
CREATE FUNCTION f() RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    EXECUTE 'CREATE INDEX child_idx ON journal_entries (x)';
END;
$$;";
        assert!(
            lint_sql(V, "0026_note", sql).is_empty(),
            "{:?}",
            lint_sql(V, "0026_note", sql)
        );
    }

    /// The real migrations in the repository must stay clean, so the linter can
    /// never begin flagging a merged migration (every current one is at or below
    /// the baseline, so this is vacuous today and guards every future one).
    #[test]
    fn repository_migrations_pass() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
        let violations = lint_dir(&dir).expect("read migrations directory");
        assert!(
            violations.is_empty(),
            "migrations are not lint-clean:\n{}",
            violations
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}
