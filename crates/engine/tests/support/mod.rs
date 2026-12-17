//! Test harness for database tests: throwaway databases on a real
//! PostgreSQL, one per test (or per test case).
//!
//! They need PostgreSQL with the roles from `db/init/01-roles.sql`:
//!
//! ```sh
//! docker compose up -d
//! MEZGEB_TEST_DATABASE_URL=postgres://postgres:postgres@localhost:55432/postgres \
//!     cargo test -p mezgeb-engine
//! ```
//!
//! The URL is a superuser's, used only to create and drop the throwaway
//! databases. Migrations run as `mezgeb_owner`; tests act as `mezgeb_app`.
//! Role passwords default to the role names (the local and CI setup) and can
//! be overridden with `MEZGEB_TEST_<ROLE>_PASSWORD`.
//!
//! Without `MEZGEB_TEST_DATABASE_URL` a test is skipped, except on CI (where
//! `CI` is set), where it fails.

#![allow(dead_code)]

use std::sync::atomic::{AtomicU32, Ordering};

use mezgeb_engine::{MIGRATOR, Scope, VerifyOptions, verify};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection, PgPool};

pub type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The PostgreSQL server the tests run on.
#[derive(Debug, Clone)]
pub struct Server {
    admin: PgConnectOptions,
}

impl Server {
    /// The server from `MEZGEB_TEST_DATABASE_URL`, or `None` to skip.
    pub fn from_env() -> Result<Option<Server>, Box<dyn std::error::Error>> {
        let Ok(url) = std::env::var("MEZGEB_TEST_DATABASE_URL") else {
            // On CI the database tests must run, never be skipped silently.
            if std::env::var_os("CI").is_some() {
                return Err("MEZGEB_TEST_DATABASE_URL must be set on CI".into());
            }
            eprintln!("skipped: MEZGEB_TEST_DATABASE_URL is not set");
            return Ok(None);
        };
        Ok(Some(Server {
            admin: url.parse()?,
        }))
    }

    /// A name no other test database has: the process, a counter, and the
    /// time. The time matters because a failed test leaves its database
    /// behind, and process IDs are reused (on Windows, often).
    fn unique_name(prefix: &str) -> String {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() % 10_000_000_000)
            .unwrap_or_default();
        format!(
            "{prefix}_{}_{}_{millis}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        )
    }

    /// A new database owned by `mezgeb_owner`, empty or copied from a
    /// template.
    async fn create(&self, template: Option<&str>) -> Result<TestDb, sqlx::Error> {
        let name = Server::unique_name("mezgeb_test");
        let mut conn = PgConnection::connect_with(&self.admin).await?;
        let template = template
            .map(|t| format!(" TEMPLATE {t}"))
            .unwrap_or_default();
        exec(
            &mut conn,
            format!("CREATE DATABASE {name} OWNER mezgeb_owner{template}"),
        )
        .await?;
        conn.close().await?;
        Ok(TestDb {
            name,
            admin: self.admin.clone(),
        })
    }

    /// A new, migrated database.
    pub async fn migrated(&self) -> Result<TestDb, Box<dyn std::error::Error>> {
        let db = self.create(None).await?;
        let mut owner = db.owner().await?;
        MIGRATOR.run(&mut owner).await?;
        owner.close().await?;
        Ok(db)
    }

    /// A migrated database to copy with [`Server::copy_of`]: much
    /// faster than migrating every time.
    pub async fn template(&self) -> Result<TestDb, Box<dyn std::error::Error>> {
        self.migrated().await
    }

    /// A new database copied from `template`.
    pub async fn copy_of(&self, template: &TestDb) -> Result<TestDb, sqlx::Error> {
        self.create(Some(&template.name)).await
    }
}

/// One throwaway database.
#[derive(Debug)]
pub struct TestDb {
    name: String,
    admin: PgConnectOptions,
}

impl TestDb {
    fn options(&self, role: &str) -> PgConnectOptions {
        let password = std::env::var(format!("MEZGEB_TEST_{}_PASSWORD", role.to_uppercase()))
            .unwrap_or_else(|_| role.to_owned());
        self.admin
            .clone()
            .database(&self.name)
            .username(role)
            .password(&password)
    }

    /// A `postgres://` URL for `role` on this database, for running a
    /// separate process (such as the CLI) against it.
    pub fn url(&self, role: &str) -> String {
        let password = std::env::var(format!("MEZGEB_TEST_{}_PASSWORD", role.to_uppercase()))
            .unwrap_or_else(|_| role.to_owned());
        format!(
            "postgres://{role}:{password}@{}:{}/{}",
            self.admin.get_host(),
            self.admin.get_port(),
            self.name,
        )
    }

    pub async fn owner(&self) -> Result<PgConnection, sqlx::Error> {
        PgConnection::connect_with(&self.options("mezgeb_owner")).await
    }

    pub async fn app(&self) -> Result<PgConnection, sqlx::Error> {
        PgConnection::connect_with(&self.options("mezgeb_app")).await
    }

    pub async fn readonly(&self) -> Result<PgConnection, sqlx::Error> {
        PgConnection::connect_with(&self.options("mezgeb_readonly")).await
    }

    /// As `mezgeb_admin`, the role that manages clients and credentials.
    pub async fn admin(&self) -> Result<PgConnection, sqlx::Error> {
        PgConnection::connect_with(&self.options("mezgeb_admin")).await
    }

    /// As `mezgeb_verifier`, the role that runs verification.
    pub async fn verifier(&self) -> Result<PgConnection, sqlx::Error> {
        PgConnection::connect_with(&self.options("mezgeb_verifier")).await
    }

    /// As the superuser, which can bypass triggers and constraints: only for
    /// tests that corrupt the ledger on purpose.
    pub async fn superuser(&self) -> Result<PgConnection, sqlx::Error> {
        PgConnection::connect_with(&self.admin.clone().database(&self.name)).await
    }

    /// A connection pool as `mezgeb_app`, the service's role.
    pub async fn app_pool(&self) -> Result<PgPool, sqlx::Error> {
        self.app_pool_of(2).await
    }

    /// A connection pool as `mezgeb_app` with `size` connections. Tasks may
    /// queue for a connection for up to ten minutes: concurrency tests start
    /// far more tasks than connections, and they test locking, not how long
    /// a queue waits on a slow machine.
    pub async fn app_pool_of(&self, size: u32) -> Result<PgPool, sqlx::Error> {
        PgPoolOptions::new()
            .max_connections(size)
            .acquire_timeout(std::time::Duration::from_secs(600))
            .connect_with(self.options("mezgeb_app"))
            .await
    }

    /// Verifies the whole ledger, then drops the database. Every test that
    /// ends with `drop` therefore also proves the ledger it leaves behind is
    /// clean (step 1.13 exit gate).
    pub async fn drop(self) -> Result<(), Box<dyn std::error::Error>> {
        let mut verifier = self.verifier().await?;
        let options = VerifyOptions {
            scope: Scope::Full,
            settle: std::time::Duration::ZERO,
            record: true,
        };
        let report = verify(&mut verifier, &options).await?;
        verifier.close().await?;
        if !report.is_clean() {
            return Err(format!("the ledger is not clean after the test:\n{report}").into());
        }
        self.drop_unverified().await?;
        Ok(())
    }

    /// Drops the database without verifying it: only for tests that leave
    /// a corrupted ledger on purpose.
    pub async fn drop_unverified(self) -> Result<(), sqlx::Error> {
        let mut conn = PgConnection::connect_with(&self.admin).await?;
        exec(
            &mut conn,
            format!("DROP DATABASE {} WITH (FORCE)", self.name),
        )
        .await?;
        conn.close().await
    }
}

/// Runs one SQL statement that the test builds at run time. Only test
/// constants and generated IDs go into it, never outside input.
pub async fn exec(conn: &mut PgConnection, sql: String) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(conn)
        .await
        .map(|_| ())
}

/// A UUIDv7-shaped ID string built from a number.
pub fn uuid7(n: u64) -> String {
    format!("00000000-0000-7000-8000-{n:012x}")
}
