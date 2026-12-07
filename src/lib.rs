//! # FundMyClause — Tuition Installment Contract
//!
//! A production-quality Soroban smart contract that lets schools define tuition
//! plans, enroll students, and collect scheduled installment payments via any
//! SEP-41-compatible token (e.g. USDC).
//!
//! ## Module layout
//! * `lib.rs`     – contract interface and all business logic
//! * `types.rs`   – `TuitionPlan`, `Enrollment`, `PaymentRecord`, status enums
//! * `errors.rs`  – `#[contracterror]` enum
//! * `storage.rs` – `DataKey`, TTL helpers, typed getters/setters
//! * `events.rs`  – typed event emitters
//! * `fees.rs`    – late-fee accrual and unpaid-fee query
//!
//! ## Payment allocation order
//! For any payment amount `P`:
//!   1. Apply to accrued-but-unpaid late fees (oldest installment first).
//!   2. Apply remainder to unpaid principal (oldest installment first).
//!
//! ## Rounding
//! Late fees use floor integer division: `fee = principal * bps / 10_000`.
//! The discarded fraction is never collected.

#![no_std]

mod errors;
mod events;
mod fees;
mod storage;
mod types;

use soroban_sdk::{
    contract, contractimpl, token, Address, BytesN, Env, Vec,
};

use errors::Error;
use fees::{accrue_late_fees, unpaid_late_fees};
use storage::{
    get_admin, index_enrollment, index_plan_for_school, load_enrollment, load_payment_record,
    next_enrollment_id, next_plan_id, payer_enrollment_ids, plan_enrollment_ids,
    save_enrollment, save_payment_record, save_plan, school_enrollment_ids, school_plan_ids,
    set_student_enrollment, get_student_enrollment, load_plan,
};
use types::{
    BalanceDue, Enrollment, EnrollmentStatus, PaymentRecord, PlanStatus, TuitionPlan,
};

// ─────────────────────────────────────────────────────────────────────────────
// Contract
// ─────────────────────────────────────────────────────────────────────────────

#[contract]
pub struct TuitionContract;

#[contractimpl]
impl TuitionContract {
    // ═════════════════════════════════════════════════════════════════════════
    // 1. INITIALISATION
    // ═════════════════════════════════════════════════════════════════════════

    /// Initialise the contract with an admin address.
    ///
    /// May only be called once.  Subsequent calls return `Error::AlreadyInitialized`.
    pub fn initialize(env: Env, admin: Address) -> Result<(), Error> {
        if get_admin(&env).is_some() {
            return Err(Error::AlreadyInitialized);
        }
        admin.require_auth();
        storage::set_admin(&env, &admin);
        Ok(())
    }

    // ═════════════════════════════════════════════════════════════════════════
    // 2. PLAN MANAGEMENT
    // ═════════════════════════════════════════════════════════════════════════

    /// Create a new tuition plan.
    ///
    /// # Arguments
    /// * `school`             – The school's address (must auth this call).
    /// * `token`              – SEP-41 token contract (e.g. USDC).
    /// * `installment_amounts`– Principal per installment; length == `installment_count`.
    /// * `due_dates`          – Ledger timestamps for each installment; must be strictly
    ///                          increasing and all in the future.
    /// * `grace_period_secs`  – Seconds after a due date before a late fee accrues.
    /// * `late_fee_bps`       – Basis points per overdue installment (0 – 10 000).
    ///
    /// Returns the new plan's ID.
    ///
    /// # Errors
    /// `UnauthorizedSchool`, `ZeroInstallments`, `LengthMismatch`,
    /// `InvalidAmount`, `InvalidDueDates`, `InvalidLateFee`, `TotalMismatch`.
    pub fn create_plan(
        env: Env,
        school: Address,
        token: Address,
        installment_amounts: Vec<i128>,
        due_dates: Vec<u64>,
        grace_period_secs: u64,
        late_fee_bps: u32,
    ) -> Result<u64, Error> {
        school.require_auth();

        // ── Validation ────────────────────────────────────────────────────────
        let count = installment_amounts.len();
        if count == 0 {
            return Err(Error::ZeroInstallments);
        }
        if due_dates.len() != count {
            return Err(Error::LengthMismatch);
        }
        if late_fee_bps > 10_000 {
            return Err(Error::InvalidLateFee);
        }

        let now = env.ledger().timestamp();
        let mut total: i128 = 0;
        let mut prev_due: u64 = 0;

        for i in 0..count {
            let amt = installment_amounts.get(i).unwrap();
            if amt <= 0 {
                return Err(Error::InvalidAmount);
            }
            total = total.checked_add(amt).ok_or(Error::Overflow)?;

            let due = due_dates.get(i).unwrap();
            if due <= now {
                return Err(Error::InvalidDueDates);
            }
            if i > 0 && due <= prev_due {
                return Err(Error::InvalidDueDates);
            }
            prev_due = due;
        }

        // Build and store the plan.
        let plan_id = next_plan_id(&env);
        let plan = TuitionPlan {
            id: plan_id,
            school: school.clone(),
            token,
            total_amount: total,
            installment_count: count,
            installment_amounts,
            due_dates,
            grace_period_secs,
            late_fee_bps,
            status: PlanStatus::Active,
        };

        save_plan(&env, &plan);
        index_plan_for_school(&env, &school, plan_id);
        events::emit_plan_created(&env, plan_id, &school, total);

        Ok(plan_id)
    }

    // ═════════════════════════════════════════════════════════════════════════
    // 3. ENROLLMENT
    // ═════════════════════════════════════════════════════════════════════════

    /// Enroll a student in a plan.
    ///
    /// Either the school **or** the payer may initiate the enrollment; the
    /// initiator must auth.  If the school calls this, the payer does NOT need
    /// to auth (the school is sponsoring the enrollment setup).  If the payer
    /// calls this, only the payer needs to auth.
    ///
    /// Returns the new enrollment ID.
    ///
    /// # Errors
    /// `PlanNotFound`, `PlanCancelled`, `PlanCompleted`, `AlreadyEnrolled`,
    /// `UnauthorizedSchool` / `UnauthorizedPayer`.
    pub fn enroll(
        env: Env,
        plan_id: u64,
        student_id: BytesN<32>,
        payer: Address,
        initiated_by_school: bool,
    ) -> Result<u64, Error> {
        let plan = load_plan(&env, plan_id).ok_or(Error::PlanNotFound)?;
        match plan.status {
            PlanStatus::Cancelled => return Err(Error::PlanCancelled),
            PlanStatus::Completed => return Err(Error::PlanCompleted),
            PlanStatus::Active => {}
        }

        // Auth: either the school that owns the plan, or the payer.
        if initiated_by_school {
            plan.school.require_auth();
        } else {
            payer.require_auth();
        }

        // Prevent double-enrollment for the same (plan, student).
        if get_student_enrollment(&env, plan_id, &student_id).is_some() {
            return Err(Error::AlreadyEnrolled);
        }

        // Build the late_fee_charged bitvec (all false).
        let mut late_fee_charged: Vec<bool> = Vec::new(&env);
        for _ in 0..plan.installment_count {
            late_fee_charged.push_back(false);
        }

        let enrollment_id = next_enrollment_id(&env);
        let enrollment = Enrollment {
            id: enrollment_id,
            plan_id,
            student_id: student_id.clone(),
            payer: payer.clone(),
            installments_paid: 0,
            amount_paid: 0,
            late_fees_accrued: 0,
            late_fees_paid: 0,
            waived_fees: 0,
            late_fee_charged,
            status: EnrollmentStatus::Current,
            payment_count: 0,
        };

        save_enrollment(&env, &enrollment);
        set_student_enrollment(&env, plan_id, &student_id, enrollment_id);
        index_enrollment(&env, &payer, &plan.school, plan_id, enrollment_id);
        events::emit_enrolled(&env, enrollment_id, plan_id, &student_id, &payer);

        Ok(enrollment_id)
    }

    // ═════════════════════════════════════════════════════════════════════════
    // 4. PAYMENTS
    // ═════════════════════════════════════════════════════════════════════════

    /// Pay the next due installment plus any accrued late fee.
    ///
    /// The payer must auth.  Funds transfer directly payer → school via the
    /// token contract.  State is updated **before** the transfer.
    ///
    /// # Errors
    /// `EnrollmentNotFound`, `EnrollmentTerminated`, `UnauthorizedPayer`,
    /// `AlreadyFullyPaid`, `NotYetDue`.
    pub fn pay_installment(env: Env, enrollment_id: u64) -> Result<(), Error> {
        let (mut enrollment, plan) = Self::load_active_enrollment(&env, enrollment_id)?;
        enrollment.payer.require_auth();

        if enrollment.installments_paid >= plan.installment_count {
            return Err(Error::AlreadyFullyPaid);
        }

        let idx = enrollment.installments_paid;
        let due_date = plan.due_dates.get(idx).ok_or(Error::Overflow)?;

        // The installment must be due (allow payment on or after due_date,
        // including within the grace window).
        let now = env.ledger().timestamp();
        if now < due_date {
            return Err(Error::NotYetDue);
        }

        // Accrue late fees for all currently-overdue unpaid installments.
        accrue_late_fees(&env, &plan, &mut enrollment)?;

        // Amount owed for this single installment.
        let principal = plan.installment_amounts.get(idx).ok_or(Error::Overflow)?;
        let fees_due = unpaid_late_fees(&enrollment);

        let total = principal.checked_add(fees_due).ok_or(Error::Overflow)?;

        // Update state before transfer.
        enrollment.installments_paid = enrollment
            .installments_paid
            .checked_add(1)
            .ok_or(Error::Overflow)?;
        enrollment.amount_paid = enrollment
            .amount_paid
            .checked_add(principal)
            .ok_or(Error::Overflow)?;
        enrollment.late_fees_paid = enrollment
            .late_fees_paid
            .checked_add(fees_due)
            .ok_or(Error::Overflow)?;

        let new_status = compute_status(&plan, &enrollment, now);
        let old_status = enrollment.status.clone();
        enrollment.status = new_status.clone();

        // Record the payment.
        let record_index = enrollment.payment_count;
        enrollment.payment_count = enrollment
            .payment_count
            .checked_add(1)
            .ok_or(Error::Overflow)?;

        let mut covered = Vec::new(&env);
        covered.push_back(idx);
        let record = PaymentRecord {
            enrollment_id,
            index: record_index,
            timestamp: now,
            principal_paid: principal,
            fees_paid: fees_due,
            installments_covered: covered,
        };

        save_enrollment(&env, &enrollment);
        save_payment_record(&env, &record);

        // Events.
        events::emit_payment_made(
            &env,
            enrollment_id,
            &enrollment.payer,
            principal,
            fees_due,
            enrollment.installments_paid,
        );
        if old_status != new_status {
            events::emit_status_changed(&env, enrollment_id, &old_status, &new_status);
        }

        // Transfer funds: payer → school.
        let token_client = token::Client::new(&env, &plan.token);
        token_client.transfer(&enrollment.payer, &plan.school, &total);

        Ok(())
    }

    /// Flexible payment: apply `amount` to the oldest outstanding obligation
    /// (late fees first, then principal, oldest installment first).
    ///
    /// Rejects the payment if `amount > total_remaining` (overpayment).
    ///
    /// # Errors
    /// `ZeroPayment`, `Overpayment`, `AlreadyFullyPaid`, `EnrollmentTerminated`.
    pub fn pay_amount(env: Env, enrollment_id: u64, amount: i128) -> Result<(), Error> {
        let (mut enrollment, plan) = Self::load_active_enrollment(&env, enrollment_id)?;
        enrollment.payer.require_auth();

        if amount <= 0 {
            return Err(Error::ZeroPayment);
        }
        if enrollment.installments_paid >= plan.installment_count {
            return Err(Error::AlreadyFullyPaid);
        }

        let now = env.ledger().timestamp();
        accrue_late_fees(&env, &plan, &mut enrollment)?;

        // Compute total remaining (principal + fees).
        let total_remaining = Self::compute_total_remaining(&plan, &enrollment)?;
        if amount > total_remaining {
            return Err(Error::Overpayment);
        }

        let (principal_paid, fees_paid, installments_covered) =
            Self::allocate_payment(&env, &plan, &mut enrollment, amount)?;

        let old_status = enrollment.status.clone();
        let new_status = compute_status(&plan, &enrollment, now);
        enrollment.status = new_status.clone();

        // Record the payment.
        let record_index = enrollment.payment_count;
        enrollment.payment_count = enrollment
            .payment_count
            .checked_add(1)
            .ok_or(Error::Overflow)?;

        let record = PaymentRecord {
            enrollment_id,
            index: record_index,
            timestamp: now,
            principal_paid,
            fees_paid,
            installments_covered,
        };

        save_enrollment(&env, &enrollment);
        save_payment_record(&env, &record);

        events::emit_payment_made(
            &env,
            enrollment_id,
            &enrollment.payer,
            principal_paid,
            fees_paid,
            enrollment.installments_paid,
        );
        if old_status != new_status {
            events::emit_status_changed(&env, enrollment_id, &old_status, &new_status);
        }

        // Transfer.
        let total_transfer = principal_paid.checked_add(fees_paid).ok_or(Error::Overflow)?;
        if total_transfer > 0 {
            let token_client = token::Client::new(&env, &plan.token);
            token_client.transfer(&enrollment.payer, &plan.school, &total_transfer);
        }

        Ok(())
    }

    /// Prepay the next `n` installments (principal only; no fee accrual for
    /// future installments that are not yet overdue).
    ///
    /// # Errors
    /// `ZeroPrepay`, `PrepayExceedsRemaining`, `AlreadyFullyPaid`.
    pub fn pay_ahead(env: Env, enrollment_id: u64, n: u32) -> Result<(), Error> {
        let (mut enrollment, plan) = Self::load_active_enrollment(&env, enrollment_id)?;
        enrollment.payer.require_auth();

        if n == 0 {
            return Err(Error::ZeroPrepay);
        }
        let remaining = plan
            .installment_count
            .checked_sub(enrollment.installments_paid)
            .unwrap_or(0);
        if remaining == 0 {
            return Err(Error::AlreadyFullyPaid);
        }
        if n > remaining {
            return Err(Error::PrepayExceedsRemaining);
        }

        let now = env.ledger().timestamp();
        // Only accrue fees for currently-overdue installments (not future ones).
        accrue_late_fees(&env, &plan, &mut enrollment)?;

        // Sum the principals for the next n installments.
        let start = enrollment.installments_paid;
        let end = start.checked_add(n).ok_or(Error::Overflow)?;
        let mut total_principal: i128 = 0;
        let mut covered = Vec::new(&env);
        for i in start..end {
            let amt = plan.installment_amounts.get(i).ok_or(Error::Overflow)?;
            total_principal = total_principal.checked_add(amt).ok_or(Error::Overflow)?;
            covered.push_back(i);
        }

        enrollment.installments_paid = end;
        enrollment.amount_paid = enrollment
            .amount_paid
            .checked_add(total_principal)
            .ok_or(Error::Overflow)?;

        let old_status = enrollment.status.clone();
        let new_status = compute_status(&plan, &enrollment, now);
        enrollment.status = new_status.clone();

        let record_index = enrollment.payment_count;
        enrollment.payment_count = enrollment
            .payment_count
            .checked_add(1)
            .ok_or(Error::Overflow)?;

        let record = PaymentRecord {
            enrollment_id,
            index: record_index,
            timestamp: now,
            principal_paid: total_principal,
            fees_paid: 0,
            installments_covered: covered,
        };

        save_enrollment(&env, &enrollment);
        save_payment_record(&env, &record);

        events::emit_payment_made(
            &env,
            enrollment_id,
            &enrollment.payer,
            total_principal,
            0,
            enrollment.installments_paid,
        );
        if old_status != new_status {
            events::emit_status_changed(&env, enrollment_id, &old_status, &new_status);
        }

        let token_client = token::Client::new(&env, &plan.token);
        token_client.transfer(&enrollment.payer, &plan.school, &total_principal);

        Ok(())
    }

    // ═════════════════════════════════════════════════════════════════════════
    // 5. STATUS / QUERIES
    // ═════════════════════════════════════════════════════════════════════════

    /// Recompute and persist the enrollment status from the current ledger
    /// timestamp.  Callable by anyone (no auth required).
    pub fn refresh_status(env: Env, enrollment_id: u64) -> Result<EnrollmentStatus, Error> {
        let mut enrollment =
            load_enrollment(&env, enrollment_id).ok_or(Error::EnrollmentNotFound)?;

        // Terminal states never change.
        match enrollment.status {
            EnrollmentStatus::Completed | EnrollmentStatus::Defaulted => {
                return Ok(enrollment.status)
            }
            _ => {}
        }

        let plan = load_plan(&env, enrollment.plan_id).ok_or(Error::PlanNotFound)?;
        accrue_late_fees(&env, &plan, &mut enrollment)?;

        let now = env.ledger().timestamp();
        let old_status = enrollment.status.clone();
        let new_status = compute_status(&plan, &enrollment, now);

        if old_status != new_status {
            enrollment.status = new_status.clone();
            save_enrollment(&env, &enrollment);
            events::emit_status_changed(&env, enrollment_id, &old_status, &new_status);
        }

        Ok(new_status)
    }

    /// Return outstanding principal and late fees for an enrollment.
    pub fn get_balance_due(env: Env, enrollment_id: u64) -> Result<BalanceDue, Error> {
        let mut enrollment =
            load_enrollment(&env, enrollment_id).ok_or(Error::EnrollmentNotFound)?;
        let plan = load_plan(&env, enrollment.plan_id).ok_or(Error::PlanNotFound)?;

        // Accrue lazily so the response is current (but don't save here — read-only).
        accrue_late_fees(&env, &plan, &mut enrollment)?;

        let mut principal_due: i128 = 0;
        let now = env.ledger().timestamp();

        for i in enrollment.installments_paid..plan.installment_count {
            let due_date = plan.due_dates.get(i).ok_or(Error::Overflow)?;
            if due_date <= now {
                let amt = plan.installment_amounts.get(i).ok_or(Error::Overflow)?;
                principal_due = principal_due.checked_add(amt).ok_or(Error::Overflow)?;
            } else {
                break; // dates are strictly increasing; no later due date can be <= now
            }
        }

        let late_fees_due = unpaid_late_fees(&enrollment);

        // Next unpaid installment's due date (0 if all paid).
        let next_due_date = if enrollment.installments_paid < plan.installment_count {
            plan.due_dates
                .get(enrollment.installments_paid)
                .unwrap_or(0)
        } else {
            0
        };

        Ok(BalanceDue {
            principal_due,
            late_fees_due,
            next_due_date,
        })
    }

    /// Total amount currently in arrears (past-due principal + unpaid late fees).
    pub fn get_arrears(env: Env, enrollment_id: u64) -> Result<i128, Error> {
        let balance = Self::get_balance_due(env, enrollment_id)?;
        balance
            .principal_due
            .checked_add(balance.late_fees_due)
            .ok_or(Error::Overflow)
    }

    // ═════════════════════════════════════════════════════════════════════════
    // 6. SCHOOL ACTIONS
    // ═════════════════════════════════════════════════════════════════════════

    /// Waive up to `amount` in accrued-but-unpaid late fees for an enrollment.
    ///
    /// School only.  Excess waivers (> unpaid fees) are rejected.
    pub fn waive_late_fee(env: Env, enrollment_id: u64, amount: i128) -> Result<(), Error> {
        let mut enrollment =
            load_enrollment(&env, enrollment_id).ok_or(Error::EnrollmentNotFound)?;
        let plan = load_plan(&env, enrollment.plan_id).ok_or(Error::PlanNotFound)?;
        plan.school.require_auth();

        // Lazily accrue so the waiver is against an up-to-date balance.
        accrue_late_fees(&env, &plan, &mut enrollment)?;

        let unpaid = unpaid_late_fees(&enrollment);
        if amount > unpaid {
            return Err(Error::WaiverExceedsAccrued);
        }

        enrollment.waived_fees = enrollment
            .waived_fees
            .checked_add(amount)
            .ok_or(Error::Overflow)?;

        save_enrollment(&env, &enrollment);
        events::emit_fee_waived(&env, enrollment_id, amount, &plan.school);

        Ok(())
    }

    /// Cancel a plan.
    ///
    /// School only.  All active enrollments under the plan are moved to
    /// `Defaulted`.  No automatic refund is issued; refunds must be handled
    /// off-chain or via an escrow extension.
    pub fn cancel_plan(env: Env, plan_id: u64) -> Result<(), Error> {
        let mut plan = load_plan(&env, plan_id).ok_or(Error::PlanNotFound)?;
        plan.school.require_auth();

        if plan.status == PlanStatus::Cancelled {
            return Err(Error::PlanCancelled);
        }

        plan.status = PlanStatus::Cancelled;
        save_plan(&env, &plan);
        events::emit_plan_cancelled(&env, plan_id, &plan.school);

        // Mark every non-terminal enrollment as Defaulted.
        // We iterate page-by-page to avoid loading an unbounded Vec.
        let mut page: u32 = 0;
        loop {
            let ids = plan_enrollment_ids(&env, plan_id, page, 50);
            if ids.len() == 0 {
                break;
            }
            for eid in ids.iter() {
                if let Some(mut enrollment) = load_enrollment(&env, eid) {
                    match enrollment.status {
                        EnrollmentStatus::Completed | EnrollmentStatus::Defaulted => {}
                        ref old => {
                            let old_clone = old.clone();
                            enrollment.status = EnrollmentStatus::Defaulted;
                            save_enrollment(&env, &enrollment);
                            events::emit_status_changed(
                                &env,
                                eid,
                                &old_clone,
                                &EnrollmentStatus::Defaulted,
                            );
                        }
                    }
                }
            }
            page = page.checked_add(1).ok_or(Error::Overflow)?;
        }

        Ok(())
    }

    /// Remove one enrollment.
    ///
    /// School only.  Moves the enrollment to `Defaulted`.  No refund is issued.
    pub fn unenroll(env: Env, enrollment_id: u64) -> Result<(), Error> {
        let mut enrollment =
            load_enrollment(&env, enrollment_id).ok_or(Error::EnrollmentNotFound)?;
        let plan = load_plan(&env, enrollment.plan_id).ok_or(Error::PlanNotFound)?;
        plan.school.require_auth();

        match enrollment.status {
            EnrollmentStatus::Completed | EnrollmentStatus::Defaulted => {
                return Err(Error::EnrollmentTerminated)
            }
            _ => {}
        }

        let old_status = enrollment.status.clone();
        enrollment.status = EnrollmentStatus::Defaulted;
        save_enrollment(&env, &enrollment);

        events::emit_status_changed(
            &env,
            enrollment_id,
            &old_status,
            &EnrollmentStatus::Defaulted,
        );
        events::emit_unenrolled(&env, enrollment_id, &plan.school);

        Ok(())
    }

    // ═════════════════════════════════════════════════════════════════════════
    // 7. READ-ONLY GETTERS
    // ═════════════════════════════════════════════════════════════════════════

    /// Fetch a plan by ID.
    pub fn get_plan(env: Env, plan_id: u64) -> Result<TuitionPlan, Error> {
        load_plan(&env, plan_id).ok_or(Error::PlanNotFound)
    }

    /// Fetch an enrollment by ID.
    pub fn get_enrollment(env: Env, enrollment_id: u64) -> Result<Enrollment, Error> {
        load_enrollment(&env, enrollment_id).ok_or(Error::EnrollmentNotFound)
    }

    /// Paginated list of enrollment IDs for a payer.
    pub fn enrollments_by_payer(
        env: Env,
        payer: Address,
        page: u32,
        page_size: u32,
    ) -> Vec<u64> {
        payer_enrollment_ids(&env, &payer, page, page_size)
    }

    /// Paginated list of enrollment IDs for a school.
    pub fn enrollments_by_school(
        env: Env,
        school: Address,
        page: u32,
        page_size: u32,
    ) -> Vec<u64> {
        school_enrollment_ids(&env, &school, page, page_size)
    }

    /// Paginated list of plan IDs for a school.
    pub fn plans_by_school(env: Env, school: Address, page: u32, page_size: u32) -> Vec<u64> {
        school_plan_ids(&env, &school, page, page_size)
    }

    /// Paginated list of enrollment IDs under a plan.
    pub fn enrollments_by_plan(env: Env, plan_id: u64, page: u32, page_size: u32) -> Vec<u64> {
        plan_enrollment_ids(&env, plan_id, page, page_size)
    }

    /// Fetch a page of payment records for an enrollment.
    ///
    /// Records are stored individually by (enrollment_id, index), so this
    /// function collects them by iterating the index range for the page.
    pub fn get_payment_history(
        env: Env,
        enrollment_id: u64,
        page: u32,
        page_size: u32,
    ) -> Result<Vec<PaymentRecord>, Error> {
        let enrollment =
            load_enrollment(&env, enrollment_id).ok_or(Error::EnrollmentNotFound)?;

        if page_size == 0 {
            return Ok(Vec::new(&env));
        }

        let start = (page as u64)
            .checked_mul(page_size as u64)
            .ok_or(Error::Overflow)? as u32;
        let end = start
            .saturating_add(page_size)
            .min(enrollment.payment_count);

        let mut records = Vec::new(&env);
        for i in start..end {
            if let Some(r) = load_payment_record(&env, enrollment_id, i) {
                records.push_back(r);
            }
        }
        Ok(records)
    }

    // ═════════════════════════════════════════════════════════════════════════
    // Internal helpers (private)
    // ═════════════════════════════════════════════════════════════════════════

    /// Load and validate that an enrollment exists and is not in a terminal state.
    fn load_active_enrollment(
        env: &Env,
        enrollment_id: u64,
    ) -> Result<(Enrollment, TuitionPlan), Error> {
        let enrollment =
            load_enrollment(env, enrollment_id).ok_or(Error::EnrollmentNotFound)?;
        match enrollment.status {
            EnrollmentStatus::Completed | EnrollmentStatus::Defaulted => {
                return Err(Error::EnrollmentTerminated)
            }
            _ => {}
        }
        let plan = load_plan(env, enrollment.plan_id).ok_or(Error::PlanNotFound)?;
        if plan.status == PlanStatus::Cancelled {
            return Err(Error::PlanCancelled);
        }
        Ok((enrollment, plan))
    }

    /// Total amount still owed: unpaid principal + unpaid late fees.
    fn compute_total_remaining(plan: &TuitionPlan, enrollment: &Enrollment) -> Result<i128, Error> {
        let paid_principal = enrollment.amount_paid;
        let total_principal = plan.total_amount;
        let principal_remaining = total_principal
            .checked_sub(paid_principal)
            .ok_or(Error::Overflow)?;
        let fees_remaining = unpaid_late_fees(enrollment);
        principal_remaining
            .checked_add(fees_remaining)
            .ok_or(Error::Overflow)
    }

    /// Apply `amount` to late fees first, then to installment principals
    /// (oldest first).  Returns `(principal_paid, fees_paid, covered_indices)`.
    ///
    /// Modifies `enrollment` in place.
    fn allocate_payment(
        env: &Env,
        plan: &TuitionPlan,
        enrollment: &mut Enrollment,
        mut remaining: i128,
    ) -> Result<(i128, i128, Vec<u32>), Error> {
        let mut fees_paid: i128 = 0;
        let mut principal_paid: i128 = 0;
        let mut covered: Vec<u32> = Vec::new(env);

        // 1. Apply to outstanding late fees first.
        let unpaid_fees = unpaid_late_fees(enrollment);
        if unpaid_fees > 0 && remaining > 0 {
            let apply = remaining.min(unpaid_fees);
            enrollment.late_fees_paid = enrollment
                .late_fees_paid
                .checked_add(apply)
                .ok_or(Error::Overflow)?;
            fees_paid = fees_paid.checked_add(apply).ok_or(Error::Overflow)?;
            remaining = remaining.checked_sub(apply).ok_or(Error::Overflow)?;
        }

        // 2. Apply to unpaid principal, oldest installment first.
        // We track a partial-installment balance: `installment_credit` holds
        // how much of the current installment's principal has been received
        // but not yet enough to fully settle it.  For simplicity we commit
        // only fully-settled installments to `installments_paid`, and track
        // partial amounts in `amount_paid`.
        //
        // NOTE: `pay_installment` and `pay_ahead` only deal in whole
        // installments, so the only source of partials is `pay_amount`.
        // We use `amount_paid` as a running total and derive the current
        // partial installment balance on the fly.

        let start = enrollment.installments_paid;
        let count = plan.installment_count;

        for i in start..count {
            if remaining <= 0 {
                break;
            }
            let installment_total = plan.installment_amounts.get(i).ok_or(Error::Overflow)?;

            // How much of this installment's principal is already in `amount_paid`?
            // amount_paid covers installments [0..installments_paid) fully,
            // plus any partial credit on installment `installments_paid`.
            let already_paid_for_this: i128 = {
                let full: i128 = sum_installments_up_to(plan, enrollment.installments_paid)?;
                if i == enrollment.installments_paid {
                    enrollment.amount_paid.checked_sub(full).ok_or(Error::Overflow)?
                } else {
                    0
                }
            };

            let owed_for_this = installment_total
                .checked_sub(already_paid_for_this)
                .ok_or(Error::Overflow)?;

            if owed_for_this <= 0 {
                // Already fully paid somehow — advance and continue.
                if i == enrollment.installments_paid {
                    enrollment.installments_paid = enrollment
                        .installments_paid
                        .checked_add(1)
                        .ok_or(Error::Overflow)?;
                }
                continue;
            }

            let apply = remaining.min(owed_for_this);
            enrollment.amount_paid = enrollment
                .amount_paid
                .checked_add(apply)
                .ok_or(Error::Overflow)?;
            principal_paid = principal_paid.checked_add(apply).ok_or(Error::Overflow)?;
            remaining = remaining.checked_sub(apply).ok_or(Error::Overflow)?;

            if apply == owed_for_this {
                // Fully settled.
                covered.push_back(i);
                enrollment.installments_paid = enrollment
                    .installments_paid
                    .checked_add(1)
                    .ok_or(Error::Overflow)?;
            }
            // If partial, we stop (remaining == 0).
        }

        Ok((principal_paid, fees_paid, covered))
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Free functions
// ─────────────────────────────────────────────────────────────────────────────

/// Sum the first `count` installment amounts.
fn sum_installments_up_to(plan: &TuitionPlan, count: u32) -> Result<i128, Error> {
    let mut total: i128 = 0;
    for i in 0..count {
        let amt = plan.installment_amounts.get(i).ok_or(Error::Overflow)?;
        total = total.checked_add(amt).ok_or(Error::Overflow)?;
    }
    Ok(total)
}

/// Recompute an enrollment's status from first principles.
///
/// * `Completed` if all installments are paid and no fees are owed.
/// * `Overdue`   if any installment's deadline (due + grace) has passed and
///               that installment is unpaid.
/// * `Current`   otherwise.
/// * `Defaulted` is only set by `cancel_plan` / `unenroll`; this function
///               never sets it.
fn compute_status(plan: &TuitionPlan, enrollment: &Enrollment, now: u64) -> EnrollmentStatus {
    if enrollment.installments_paid >= plan.installment_count
        && unpaid_late_fees(enrollment) == 0
    {
        return EnrollmentStatus::Completed;
    }

    // Check whether any unpaid installment is overdue.
    for i in enrollment.installments_paid..plan.installment_count {
        let due_date = plan.due_dates.get(i).unwrap_or(u64::MAX);
        let deadline = due_date.saturating_add(plan.grace_period_secs);
        if now > deadline {
            return EnrollmentStatus::Overdue;
        }
        // Due dates are strictly increasing; once we find one not yet overdue,
        // all subsequent ones are also not overdue.
        break;
    }

    EnrollmentStatus::Current
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod test;
