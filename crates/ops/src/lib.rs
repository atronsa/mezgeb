//! Posting templates (ADR-0002, layer 2, step 2.01).
//!
//! Named, versioned functions such as `p2p_transfer.v1` that turn a typed
//! request into an [`EntryDraft`](mezgeb_core::EntryDraft). They define
//! *how* a business event is booked, never *whether* it is allowed: that is
//! the client application's decision.
//!
//! - [`Template`]: one template version. It books [`Leg`]s against named
//!   [`Role`]s such as `payer_wallet`, never against account IDs. The
//!   request binds each role to an account, and each role fixes which chart
//!   accounts it may be bound to (TM-07).
//! - [`TemplateRegistry`]: every template version, keyed by `name.vN`. A
//!   version, once released, is never changed or removed, because the
//!   entries it booked name it forever.
//! - [`TemplateError`]: why a request could not be booked, with stable
//!   numeric codes in the 2000 range.
//! - [`AGED_ACCOUNTS`]: the clearing and suspense accounts whose open items
//!   the ageing report lists (`docs/accounting/clearing-and-suspense.md`).
//! - [`RECON_RESOLUTION_TEMPLATES`]: the templates whose entries may
//!   resolve a reconciliation break (ADR-0020).
//!
//! The draft records its template in the entry metadata under
//! [`TEMPLATE_KEY`]. The engine stores the metadata and includes it in the
//! idempotency fingerprint, but knows nothing about templates: a new
//! template is added here, without touching the engine.
//!
//! Each template maps to a worked entry in `docs/accounting/entries/` and is
//! tested against it.

mod deposits;
mod error;
mod offline;
mod p2p_transfer;
mod payments;
mod reconciliation;
mod refunds;
mod registry;
mod settlement;
mod template;
mod withdrawals;

pub use deposits::{AmountRequest, DepositConfirmedV1, DepositUnmatchedV1, SuspenseResolveV1};
pub use error::TemplateError;
pub use offline::{
    IssueVoucherV1, OfflineReceiptPayV1, OfflineReceiptSettleV1, OfflineShortfallRepayV1,
    OfflineVoucherReturnV1, RETURN_REASONS, ReceiptPayRequest,
};
pub use p2p_transfer::{P2pTransferRequest, P2pTransferV1};
pub use payments::{CHANNELS, MerchantPaymentV1, PaymentRequest, PaymentRequestSettleV1};
pub use reconciliation::{BankDebitResolveV1, BankDebitUnmatchedV1};
pub use refunds::{
    DisputeOpenV1, DisputeResolveMerchantV1, DisputeResolvePayerV1, MerchantRefundV1, RefundRequest,
};
pub use registry::{ENGINE_ONLY, RELEASED, RegisterError, TemplateRegistry, client_postable};
pub use settlement::{
    SettlementFailedV1, SettlementHoldV1, SettlementReturnedV1, SettlementSentV1,
};
pub use template::{
    Accounts, Input, Leg, MetadataField, OperationRequest, Role, TEMPLATE_KEY, Template,
    TemplateId, draft,
};
pub use withdrawals::{
    WithdrawalConfirmedV1, WithdrawalFailedV1, WithdrawalRequestV1, WithdrawalSentV1,
};

/// The chart accounts whose open items the ageing report lists: 2020 Pending
/// withdrawals, 2060 Disputed merchant funds, 9010 Suspense, 9030 Clearing:
/// withdrawals in transit and 9040 Suspense: unexplained bank debits. Each
/// sub-account is one item, open while its balance is not zero.
pub const AGED_ACCOUNTS: &[u16] = &[2020, 2060, 9010, 9030, 9040];

/// The templates whose entries may resolve a reconciliation break
/// (ADR-0020 decision 7): each moves 1010 to the bank's figure and parks the
/// difference in a suspense item.
pub const RECON_RESOLUTION_TEMPLATES: &[&str] =
    &["deposit_unmatched.v1", "bank_debit_unmatched.v1"];
