//! Posting engine (ADR-0002, layer 1).
//!
//! Knows accounts, entries, lines, holds, reversals and periods, and enforces
//! accounting rules and nothing else. Each posting is one PostgreSQL
//! transaction (ADR-0008) that locks its accounts in ascending id order
//! (ADR-0007). Database constraints and triggers are a second line of
//! defence, never the only one.
//!
//! Migrations live in the top-level `migrations/` directory.

mod accounts;
mod adjustments;
mod ageing;
pub mod archival;
mod clients;
mod close;
mod concurrency;
mod entries;
mod events;
mod fee_revenue;
mod holds;
mod metrics;
mod offline;
mod offline_exposure;
mod offline_lifecycle;
mod offline_receipts;
pub mod partitions;
mod periods;
mod post;
pub mod recon;
mod reports;
mod rows;
mod settlement;
pub mod signing;
mod statements;
mod store;
pub mod tamper;
pub mod verification;
pub mod verify;

pub use accounts::{
    Opened, account_by_reference, account_opener, get_account, line_count_at, list_accounts,
    open_account_keyed, totals_at,
};
pub use adjustments::{
    AdjustmentRequest, AdjustmentStatus, NewAdjustment, Outcome, approve_adjustment,
    get_adjustment, reject_adjustment, request_adjustment,
};
pub use ageing::{OpenItem, ageing};
pub use archival::{ArchiveMonth, ArchiveReport, ArchivedTable, archive_month, restore_month};
pub use clients::{
    Client, ClientError, Credential, EXCLUSIVE_ROLES, ROLES, TokenOwner, add_credential,
    check_roles, client_by_name, create_client, credential_for_login, disable_client,
    generate_secret, generate_token, hash_secret, list_clients, list_credentials,
    purge_expired_tokens, revoke_credential, store_token, token_digest, token_owner, verify_secret,
};
pub use close::{
    CloseReport, PeriodFinding, Snapshot, begin_close, close_period, finish_close, period_snapshots,
};
pub use concurrency::{FaultPoint, Isolation, PostOptions, RetryStats};
pub use entries::{EntryRecord, entry_record, entry_record_by_key};
pub use events::{Event, EventPage, MAX_PAGE, events_after, prune_outbox};
pub use fee_revenue::{FeeRevenue, FeeRevenueRow, FeeWindow, fee_revenue};
pub use holds::{
    CaptureHold, HoldRequest, PlaceHold, all_holds, capture_hold, expire_due_holds, expire_hold,
    get_hold, hold_of, place_hold, release_hold,
};
pub use metrics::{
    ClearingAge, CurrencyBalance, FinancialMetrics, OpenDisputes, VerifyStatus, financial_metrics,
};
pub use offline::{
    Attestation, AttestationKind, Device, DeviceStatus, EscrowFinding, IssuedVoucher, IssuerKey,
    NewDevice, NewVoucher, OfflineError, Registered, VoucherStatus, escrow_findings, get_device,
    get_voucher, issue_offline_voucher, issuer_key_revoked, issuer_keys, register_device,
    revoke_issuer_key, set_device_status, set_tier_limits, tier_limits,
};
pub use offline_exposure::{OfflineExposure, Pending, offline_exposure};
pub use offline_lifecycle::{
    Dispute, DisputeResolution, GAP_TIMEOUT_MICROS, Shortfall, TickReport, disputes, get_dispute,
    offline_tick, repay_shortfall, resolve_dispute, shortfalls,
};
pub use offline_receipts::{
    IngestResult, OfflineAccounts, OfflineBooks, Parts, PayRequest, ReceiptRecord, RepayRequest,
    ReturnRequest, SettleRequest, Settled, Upload, digest_hex, ingest_receipt, offline_fee_bps,
    set_late_deadline, set_offline_fee, voucher_receipts,
};
pub use partitions::{
    PARTITIONED_TABLES, PartitionMaintenanceReport, TablePartitions, ensure_partitions_ahead,
};
pub use periods::{Period, PeriodStatus, all_periods, current_period};
pub use post::{
    PostRequest, lookup_by_idempotency_key, post_batch, post_batch_with_retry, post_entry,
    post_entry_with, reverse_entry, reverse_entry_with,
};
pub use reports::{
    AsOf, GeneralLedger, GeneralLedgerLine, LedgerCursor, LedgerPage, TrialBalance,
    TrialBalanceRow, general_ledger, general_ledger_page, trial_balance,
};
pub use settlement::{
    BatchRecord, HeldBatch, Merchant, close_batch, customer_funds, held_batches_for, merchants,
    payable_as_of, record_batch, record_items,
};
pub use signing::Signer;
pub use statements::{
    BalanceSheet, BalanceSheetLine, IncomeStatement, IncomeStatementLine, balance_sheet,
    income_statement,
};
pub use store::PgStore;
pub use tamper::{
    AuditEvent, ChainReport, Checkpoint, NewAuditEvent, Receipt, append_audit, audit_events,
    checkpoints, receipt, record_checkpoint, revoke_signing_key, signing_key_revoked, signing_keys,
    verify_chains,
};
pub use verification::{Finding, Scope, VerificationReport, VerifyOptions, verify};
pub use verify::{IntegrityReport, integrity_report};

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");
