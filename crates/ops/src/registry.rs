//! Every template version, keyed by `name.vN`.

use std::collections::BTreeMap;
use std::fmt;

use mezgeb_core::{AccountsView, EntryDraft};

use crate::deposits::{DepositConfirmedV1, DepositUnmatchedV1, SuspenseResolveV1};
use crate::error::TemplateError;
use crate::offline::{
    IssueVoucherV1, OfflineReceiptPayV1, OfflineReceiptSettleV1, OfflineShortfallRepayV1,
    OfflineVoucherReturnV1,
};
use crate::p2p_transfer::P2pTransferV1;
use crate::payments::{MerchantPaymentV1, PaymentRequestSettleV1};
use crate::reconciliation::{BankDebitResolveV1, BankDebitUnmatchedV1};
use crate::refunds::{
    DisputeOpenV1, DisputeResolveMerchantV1, DisputeResolvePayerV1, MerchantRefundV1,
};
use crate::settlement::{
    SettlementFailedV1, SettlementHoldV1, SettlementReturnedV1, SettlementSentV1,
};
use crate::template::{
    MetadataField, OperationRequest, Role, Template, TemplateId, book_operation,
};
use crate::withdrawals::{
    WithdrawalConfirmedV1, WithdrawalFailedV1, WithdrawalRequestV1, WithdrawalSentV1,
};

/// Every template version this crate has released, in release order.
///
/// Append only. Entries name the version that booked them, so a released
/// version is never changed or removed; a test checks that
/// [`TemplateRegistry::standard`] registers exactly these.
pub const RELEASED: &[&str] = &[
    // Step 2.01.
    "p2p_transfer.v1",
    // Step 2.02.
    "deposit_confirmed.v1",
    "deposit_unmatched.v1",
    "suspense_resolve.v1",
    "withdrawal_request.v1",
    "withdrawal_sent.v1",
    "withdrawal_confirmed.v1",
    "withdrawal_failed.v1",
    // Step 2.03.
    "merchant_payment.v1",
    "payment_request_settle.v1",
    // Step 2.04.
    "merchant_refund.v1",
    "dispute_open.v1",
    "dispute_resolve_payer.v1",
    "dispute_resolve_merchant.v1",
    // Step 2.11.
    "issue_voucher.v1",
    // Step 2.12.
    "offline_receipt_settle.v1",
    // Step 2.13.
    "offline_voucher_return.v1",
    "offline_receipt_pay.v1",
    "offline_shortfall_repay.v1",
    // Step 2.15.
    "bank_debit_unmatched.v1",
    "bank_debit_resolve.v1",
    // Step 3.07.
    "settlement_hold.v1",
    "settlement_sent.v1",
    "settlement_failed.v1",
    "settlement_returned.v1",
];

/// Released templates that only the engine books, never a client through
/// `POST /v1/operations`: each is one step of a larger operation the engine
/// does in one transaction. `issue_voucher.v1` reserves the escrow of a
/// voucher the engine checks against its tier and signs; booked alone, it
/// would leave escrow with no voucher. `offline_receipt_settle.v1` pays a
/// receipt the engine has verified and records; booked alone, it would
/// spend escrow with no receipt. The step 2.13 templates return a
/// voucher's escrow, pay late and disputed receipts, and repay a shortfall,
/// each tied to a record the engine keeps.
pub const ENGINE_ONLY: &[&str] = &[
    "issue_voucher.v1",
    "offline_receipt_settle.v1",
    "offline_voucher_return.v1",
    "offline_receipt_pay.v1",
    "offline_shortfall_repay.v1",
];

/// The released templates a client may post: [`RELEASED`] without
/// [`ENGINE_ONLY`].
pub fn client_postable() -> Vec<&'static str> {
    RELEASED
        .iter()
        .copied()
        .filter(|id| !ENGINE_ONLY.contains(id))
        .collect()
}

type Book = fn(&OperationRequest, &dyn AccountsView) -> Result<EntryDraft, TemplateError>;

#[derive(Clone, Copy)]
struct Registered {
    roles: &'static [Role],
    amounts: &'static [&'static str],
    optional_amounts: &'static [&'static str],
    metadata: &'static [MetadataField],
    refunds: bool,
    book: Book,
}

/// Why a template could not be registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterError {
    /// This version is already registered.
    Duplicate(TemplateId),
    /// The template's name or version is not a valid [`TemplateId`].
    InvalidId(TemplateError),
}

impl fmt::Display for RegisterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegisterError::Duplicate(id) => write!(f, "template {id} is already registered"),
            RegisterError::InvalidId(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for RegisterError {}

/// The templates a ledger accepts, keyed by `name.vN`.
#[derive(Clone, Default)]
pub struct TemplateRegistry {
    templates: BTreeMap<TemplateId, Registered>,
}

impl fmt::Debug for TemplateRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.templates.keys()).finish()
    }
}

impl TemplateRegistry {
    /// A registry with no templates.
    pub fn new() -> TemplateRegistry {
        TemplateRegistry::default()
    }

    /// A registry with every released template ([`RELEASED`]).
    pub fn standard() -> TemplateRegistry {
        let mut registry = TemplateRegistry::new();
        let builtin = [
            TemplateRegistry::register::<P2pTransferV1>,
            TemplateRegistry::register::<DepositConfirmedV1>,
            TemplateRegistry::register::<DepositUnmatchedV1>,
            TemplateRegistry::register::<SuspenseResolveV1>,
            TemplateRegistry::register::<WithdrawalRequestV1>,
            TemplateRegistry::register::<WithdrawalSentV1>,
            TemplateRegistry::register::<WithdrawalConfirmedV1>,
            TemplateRegistry::register::<WithdrawalFailedV1>,
            TemplateRegistry::register::<MerchantPaymentV1>,
            TemplateRegistry::register::<PaymentRequestSettleV1>,
            TemplateRegistry::register::<MerchantRefundV1>,
            TemplateRegistry::register::<DisputeOpenV1>,
            TemplateRegistry::register::<DisputeResolvePayerV1>,
            TemplateRegistry::register::<DisputeResolveMerchantV1>,
            TemplateRegistry::register::<IssueVoucherV1>,
            TemplateRegistry::register::<OfflineReceiptSettleV1>,
            TemplateRegistry::register::<OfflineVoucherReturnV1>,
            TemplateRegistry::register::<OfflineReceiptPayV1>,
            TemplateRegistry::register::<OfflineShortfallRepayV1>,
            TemplateRegistry::register::<BankDebitUnmatchedV1>,
            TemplateRegistry::register::<BankDebitResolveV1>,
            TemplateRegistry::register::<SettlementHoldV1>,
            TemplateRegistry::register::<SettlementSentV1>,
            TemplateRegistry::register::<SettlementFailedV1>,
            TemplateRegistry::register::<SettlementReturnedV1>,
        ];
        for register in builtin {
            register(&mut registry)
                .unwrap_or_else(|e| unreachable!("built-in templates are distinct: {e}"));
        }
        registry
    }

    /// Adds template `T`. Refuses a version that is already registered, and
    /// a [`Template::NAME`] or [`Template::VERSION`] that is not a valid
    /// [`TemplateId`].
    pub fn register<T: Template>(&mut self) -> Result<(), RegisterError> {
        let id = TemplateId::new(T::NAME, T::VERSION).map_err(RegisterError::InvalidId)?;
        if self.templates.contains_key(&id) {
            return Err(RegisterError::Duplicate(id));
        }
        self.templates.insert(
            id,
            Registered {
                roles: T::ROLES,
                amounts: T::AMOUNTS,
                optional_amounts: T::OPTIONAL_AMOUNTS,
                metadata: T::METADATA,
                refunds: T::REFUNDS,
                book: book_operation::<T>,
            },
        );
        Ok(())
    }

    /// Every registered template version, in order.
    pub fn ids(&self) -> impl Iterator<Item = &TemplateId> {
        self.templates.keys()
    }

    /// The roles a template version books.
    pub fn roles(&self, template: &str) -> Result<&'static [Role], TemplateError> {
        Ok(self.find(template)?.roles)
    }

    /// The amounts a template version reads.
    pub fn amounts(&self, template: &str) -> Result<&'static [&'static str], TemplateError> {
        Ok(self.find(template)?.amounts)
    }

    /// The amounts a template version reads if they are given.
    pub fn optional_amounts(
        &self,
        template: &str,
    ) -> Result<&'static [&'static str], TemplateError> {
        Ok(self.find(template)?.optional_amounts)
    }

    /// The metadata keys a template version checks.
    pub fn metadata(&self, template: &str) -> Result<&'static [MetadataField], TemplateError> {
        Ok(self.find(template)?.metadata)
    }

    /// Whether a template version books a refund of an entry the request
    /// names.
    pub fn refunds(&self, template: &str) -> Result<bool, TemplateError> {
        Ok(self.find(template)?.refunds)
    }

    /// Books `request` with the template version it names.
    pub fn draft(
        &self,
        request: &OperationRequest,
        view: &dyn AccountsView,
    ) -> Result<EntryDraft, TemplateError> {
        (self.find(&request.template)?.book)(request, view)
    }

    fn find(&self, template: &str) -> Result<&Registered, TemplateError> {
        let id: TemplateId = template.parse()?;
        match self.templates.get(&id) {
            Some(registered) => Ok(registered),
            None if self.templates.keys().any(|k| k.name() == id.name()) => {
                Err(TemplateError::UnknownVersion(template.to_owned()))
            }
            None => Err(TemplateError::UnknownTemplate(template.to_owned())),
        }
    }
}
