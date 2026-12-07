use soroban_sdk::{contracttype, Address, BytesN, Vec};

// ── Plan status ──────────────────────────────────────────────────────────────

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlanStatus {
    Active,
    Completed,
    Cancelled,
}

// ── Enrollment status ────────────────────────────────────────────────────────

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EnrollmentStatus {
    Current,
    Overdue,
    Completed,
    Defaulted,
}

// ── Core data structures ─────────────────────────────────────────────────────

/// A tuition plan created by a school.
///
/// * `installment_amounts[i]` is the principal due on `due_dates[i]`.
/// * `late_fee_bps` is applied **once** per overdue installment:
///   `fee = installment_amounts[i] * late_fee_bps / 10_000`  (integer round-down).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct TuitionPlan {
    pub id: u64,
    pub school: Address,
    pub token: Address,
    /// Denominated in the token's smallest unit.
    pub total_amount: i128,
    pub installment_count: u32,
    /// Length == installment_count.
    pub installment_amounts: Vec<i128>,
    /// Length == installment_count; ledger timestamps (unix seconds).
    pub due_dates: Vec<u64>,
    /// Seconds added to a due_date before an installment is considered overdue.
    pub grace_period_secs: u64,
    /// Basis points (0 – 10 000).  Fee = principal * bps / 10_000.
    pub late_fee_bps: u32,
    pub status: PlanStatus,
}

/// One student's enrollment in a plan.
///
/// **Allocation order** (oldest-first within type):
///   1. All accrued late fees (oldest installment first)
///   2. Oldest unpaid principal
///   3. Next unpaid principal, and so on
///
/// `installments_paid` tracks the index of the next installment to pay.
/// An installment whose index < `installments_paid` is fully settled.
///
/// `late_fees_charged[i]` is 1 when the late fee for installment `i` has been
/// accrued; this prevents double-charging.  We store it as a u32 bitmask
/// (up to 32 installments natively; for more, we rely on the Vec).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct Enrollment {
    pub id: u64,
    pub plan_id: u64,
    /// Opaque 32-byte student identifier (may be a hash of an address or any school-side ID).
    pub student_id: BytesN<32>,
    /// The address that is authorised to call `pay_*` functions.
    pub payer: Address,
    /// Number of installments whose principal is fully paid.
    pub installments_paid: u32,
    /// Total principal collected so far.
    pub amount_paid: i128,
    /// Total late fees accrued (may be larger than `late_fees_paid` while unpaid fees remain).
    pub late_fees_accrued: i128,
    /// Total late fees actually paid to the school.
    pub late_fees_paid: i128,
    /// Total late fees waived by the school (never collected).
    pub waived_fees: i128,
    /// Per-installment late-fee accrual tracker: element `i` is true when
    /// the late fee for installment `i` has been computed and added to
    /// `late_fees_accrued`.
    pub late_fee_charged: Vec<bool>,
    pub status: EnrollmentStatus,
    /// Sequential count of payment records; used as the history index key.
    pub payment_count: u32,
}

/// An immutable payment record stored per (enrollment_id, index).
#[contracttype]
#[derive(Clone, Debug)]
pub struct PaymentRecord {
    pub enrollment_id: u64,
    pub index: u32,
    /// Ledger timestamp at which the payment was made.
    pub timestamp: u64,
    /// Principal amount paid in this transaction.
    pub principal_paid: i128,
    /// Late fees paid in this transaction.
    pub fees_paid: i128,
    /// Installment index(es) that were fully settled (informational).
    pub installments_covered: Vec<u32>,
}

// ── Query response types ──────────────────────────────────────────────────────

/// Return value of `get_balance_due`.
#[contracttype]
#[derive(Clone, Debug)]
pub struct BalanceDue {
    /// Total principal that is currently due (all past-due + current installments unpaid).
    pub principal_due: i128,
    /// Accrued late fees not yet paid (after waivers).
    pub late_fees_due: i128,
    /// Ledger timestamp of the next unpaid installment's due date.
    pub next_due_date: u64,
}
