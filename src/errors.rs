use soroban_sdk::contracterror;

/// All contract-level errors.  Each variant maps to a unique u32 so callers
/// can pattern-match on the numeric code returned by the host.
#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Error {
    // ── Initialisation ──────────────────────────────────────────────────────
    /// Contract has already been initialised; `initialize` may only be called once.
    AlreadyInitialized = 1,
    /// Contract has not been initialised yet.
    NotInitialized = 2,

    // ── Authorisation ───────────────────────────────────────────────────────
    /// Caller is not the admin.
    UnauthorizedAdmin = 10,
    /// Caller is not the school that owns the plan.
    UnauthorizedSchool = 11,
    /// Caller is not the payer for this enrollment.
    UnauthorizedPayer = 12,

    // ── Plan validation ─────────────────────────────────────────────────────
    /// Requested plan does not exist.
    PlanNotFound = 20,
    /// Plan has been cancelled.
    PlanCancelled = 21,
    /// Plan has already been completed (all enrollments paid).
    PlanCompleted = 22,
    /// `installment_amounts` and `due_dates` lengths do not match `installment_count`.
    LengthMismatch = 23,
    /// At least one installment amount must be > 0.
    InvalidAmount = 24,
    /// `due_dates` must be strictly increasing and each must be in the future.
    InvalidDueDates = 25,
    /// `late_fee_bps` exceeds 10 000 (100 %).
    InvalidLateFee = 26,
    /// Sum of `installment_amounts` does not equal `total_amount`.
    TotalMismatch = 27,
    /// `installment_count` must be at least 1.
    ZeroInstallments = 28,

    // ── Enrollment ──────────────────────────────────────────────────────────
    /// Requested enrollment does not exist.
    EnrollmentNotFound = 30,
    /// Enrollment is already in a terminal state (Completed or Defaulted).
    EnrollmentTerminated = 31,
    /// Student is already enrolled in this plan.
    AlreadyEnrolled = 32,

    // ── Payments ────────────────────────────────────────────────────────────
    /// All installments for this enrollment are already paid.
    AlreadyFullyPaid = 40,
    /// Payment amount is 0.
    ZeroPayment = 41,
    /// Payment would exceed the total amount owed.
    Overpayment = 42,
    /// Requested installment is not yet due.
    NotYetDue = 43,
    /// Cannot prepay 0 installments.
    ZeroPrepay = 44,
    /// `n` would exceed remaining unpaid installments.
    PrepayExceedsRemaining = 45,

    // ── Fees ────────────────────────────────────────────────────────────────
    /// Waiver amount exceeds the accrued-but-unpaid late fees.
    WaiverExceedsAccrued = 50,

    // ── Arithmetic ──────────────────────────────────────────────────────────
    /// An arithmetic operation overflowed or produced an impossible result.
    Overflow = 60,

    // ── Pagination ──────────────────────────────────────────────────────────
    /// The requested page or index is out of range.
    OutOfRange = 70,
}
