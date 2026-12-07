//! Storage helpers: key definitions, TTL management, and typed getters/setters.
//!
//! # TTL strategy
//! * **Instance storage** (config, counters): extended on every read/write that
//!   touches the contract instance.
//! * **Persistent storage** (plans, enrollments, payment history, indexes):
//!   extended on every access with a generous TTL so records are never
//!   accidentally archived while a plan is active.
//!
//! Constants are expressed in ledgers.  At ~5 s/ledger:
//! * `LEDGER_THRESHOLD` = 100 000 ≈ 5.8 days (bump when closer than this)
//! * `LEDGER_EXTEND_TO` = 535 000 ≈ ~31 days

use soroban_sdk::{contracttype, Address, Env, Vec};

use crate::types::{Enrollment, PaymentRecord, TuitionPlan};

// ── TTL constants ─────────────────────────────────────────────────────────────

/// Bump persistent storage when remaining TTL is below this many ledgers.
pub const LEDGER_THRESHOLD: u32 = 100_000;
/// Extend persistent storage to this many ledgers from now.
pub const LEDGER_EXTEND_TO: u32 = 535_000; // ~31 days at 5 s/ledger

/// Bump instance storage when remaining TTL is below this many ledgers.
pub const INSTANCE_LEDGER_THRESHOLD: u32 = 50_000;
/// Extend instance storage to this many ledgers from now.
pub const INSTANCE_LEDGER_EXTEND_TO: u32 = 100_000;

// ── Storage keys ─────────────────────────────────────────────────────────────

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DataKey {
    // ── Instance storage (config & counters) ────────────────────────────────
    /// Admin address set at initialisation.
    Admin,
    /// Auto-incrementing plan ID counter.
    PlanCounter,
    /// Auto-incrementing enrollment ID counter.
    EnrollmentCounter,

    // ── Persistent: plans ────────────────────────────────────────────────────
    /// `TuitionPlan` keyed by plan_id.
    Plan(u64),
    /// Index: Vec<u64> of plan IDs created by a school.
    SchoolPlans(Address),

    // ── Persistent: enrollments ───────────────────────────────────────────────
    /// `Enrollment` keyed by enrollment_id.
    Enrollment(u64),
    /// Index: Vec<u64> of enrollment IDs for a payer.
    PayerEnrollments(Address),
    /// Index: Vec<u64> of enrollment IDs for a school.
    SchoolEnrollments(Address),
    /// Index: Vec<u64> of enrollment IDs for a plan (all students).
    PlanEnrollments(u64),
    /// Guard key: (plan_id, student_id_bytes) -> enrollment_id.
    StudentEnrollment(u64, soroban_sdk::BytesN<32>),

    // ── Persistent: payment history ───────────────────────────────────────────
    /// Individual `PaymentRecord` keyed by (enrollment_id, record_index).
    PaymentRecord(u64, u32),
}

// ── Instance storage helpers ──────────────────────────────────────────────────

/// Bump instance TTL and return the admin address.
pub fn get_admin(env: &Env) -> Option<Address> {
    bump_instance(env);
    env.storage().instance().get(&DataKey::Admin)
}

/// Store the admin address in instance storage.
pub fn set_admin(env: &Env, admin: &Address) {
    bump_instance(env);
    env.storage().instance().set(&DataKey::Admin, admin);
}

/// Return the current plan counter (defaults to 0).
pub fn get_plan_counter(env: &Env) -> u64 {
    bump_instance(env);
    env.storage()
        .instance()
        .get(&DataKey::PlanCounter)
        .unwrap_or(0u64)
}

/// Atomically increment and return the new plan ID.
pub fn next_plan_id(env: &Env) -> u64 {
    let id = get_plan_counter(env)
        .checked_add(1)
        .expect("plan counter overflow");
    env.storage().instance().set(&DataKey::PlanCounter, &id);
    id
}

/// Return the current enrollment counter (defaults to 0).
pub fn get_enrollment_counter(env: &Env) -> u64 {
    bump_instance(env);
    env.storage()
        .instance()
        .get(&DataKey::EnrollmentCounter)
        .unwrap_or(0u64)
}

/// Atomically increment and return the new enrollment ID.
pub fn next_enrollment_id(env: &Env) -> u64 {
    let id = get_enrollment_counter(env)
        .checked_add(1)
        .expect("enrollment counter overflow");
    env.storage()
        .instance()
        .set(&DataKey::EnrollmentCounter, &id);
    id
}

fn bump_instance(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_LEDGER_THRESHOLD, INSTANCE_LEDGER_EXTEND_TO);
}

// ── Plan storage helpers ──────────────────────────────────────────────────────

pub fn save_plan(env: &Env, plan: &TuitionPlan) {
    let key = DataKey::Plan(plan.id);
    env.storage().persistent().set(&key, plan);
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_THRESHOLD, LEDGER_EXTEND_TO);
}

pub fn load_plan(env: &Env, plan_id: u64) -> Option<TuitionPlan> {
    let key = DataKey::Plan(plan_id);
    let result: Option<TuitionPlan> = env.storage().persistent().get(&key);
    if result.is_some() {
        env.storage()
            .persistent()
            .extend_ttl(&key, LEDGER_THRESHOLD, LEDGER_EXTEND_TO);
    }
    result
}

/// Append `plan_id` to the school's plan index.
pub fn index_plan_for_school(env: &Env, school: &Address, plan_id: u64) {
    let key = DataKey::SchoolPlans(school.clone());
    let mut ids: Vec<u64> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env));
    ids.push_back(plan_id);
    env.storage().persistent().set(&key, &ids);
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_THRESHOLD, LEDGER_EXTEND_TO);
}

/// Return a page of plan IDs for a school (0-indexed page, `page_size` items).
pub fn school_plan_ids(env: &Env, school: &Address, page: u32, page_size: u32) -> Vec<u64> {
    let key = DataKey::SchoolPlans(school.clone());
    let ids: Vec<u64> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env));
    if ids.len() == 0 {
        return Vec::new(env);
    }
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_THRESHOLD, LEDGER_EXTEND_TO);
    paginate(env, &ids, page, page_size)
}

// ── Enrollment storage helpers ────────────────────────────────────────────────

pub fn save_enrollment(env: &Env, enrollment: &Enrollment) {
    let key = DataKey::Enrollment(enrollment.id);
    env.storage().persistent().set(&key, enrollment);
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_THRESHOLD, LEDGER_EXTEND_TO);
}

pub fn load_enrollment(env: &Env, enrollment_id: u64) -> Option<Enrollment> {
    let key = DataKey::Enrollment(enrollment_id);
    let result: Option<Enrollment> = env.storage().persistent().get(&key);
    if result.is_some() {
        env.storage()
            .persistent()
            .extend_ttl(&key, LEDGER_THRESHOLD, LEDGER_EXTEND_TO);
    }
    result
}

/// Record the (plan_id, student_id) -> enrollment_id mapping to prevent
/// double-enrollment.
pub fn set_student_enrollment(
    env: &Env,
    plan_id: u64,
    student_id: &soroban_sdk::BytesN<32>,
    enrollment_id: u64,
) {
    let key = DataKey::StudentEnrollment(plan_id, student_id.clone());
    env.storage().persistent().set(&key, &enrollment_id);
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_THRESHOLD, LEDGER_EXTEND_TO);
}

/// Returns `Some(enrollment_id)` if the student is already enrolled.
pub fn get_student_enrollment(
    env: &Env,
    plan_id: u64,
    student_id: &soroban_sdk::BytesN<32>,
) -> Option<u64> {
    let key = DataKey::StudentEnrollment(plan_id, student_id.clone());
    let result: Option<u64> = env.storage().persistent().get(&key);
    if result.is_some() {
        env.storage()
            .persistent()
            .extend_ttl(&key, LEDGER_THRESHOLD, LEDGER_EXTEND_TO);
    }
    result
}

/// Append `enrollment_id` to all relevant indexes.
pub fn index_enrollment(
    env: &Env,
    payer: &Address,
    school: &Address,
    plan_id: u64,
    enrollment_id: u64,
) {
    append_to_index(env, DataKey::PayerEnrollments(payer.clone()), enrollment_id);
    append_to_index(
        env,
        DataKey::SchoolEnrollments(school.clone()),
        enrollment_id,
    );
    append_to_index(env, DataKey::PlanEnrollments(plan_id), enrollment_id);
}

pub fn payer_enrollment_ids(env: &Env, payer: &Address, page: u32, page_size: u32) -> Vec<u64> {
    read_index(env, DataKey::PayerEnrollments(payer.clone()), page, page_size)
}

pub fn school_enrollment_ids(
    env: &Env,
    school: &Address,
    page: u32,
    page_size: u32,
) -> Vec<u64> {
    read_index(
        env,
        DataKey::SchoolEnrollments(school.clone()),
        page,
        page_size,
    )
}

pub fn plan_enrollment_ids(env: &Env, plan_id: u64, page: u32, page_size: u32) -> Vec<u64> {
    read_index(env, DataKey::PlanEnrollments(plan_id), page, page_size)
}

// ── Payment history helpers ───────────────────────────────────────────────────

pub fn save_payment_record(env: &Env, record: &PaymentRecord) {
    let key = DataKey::PaymentRecord(record.enrollment_id, record.index);
    env.storage().persistent().set(&key, record);
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_THRESHOLD, LEDGER_EXTEND_TO);
}

pub fn load_payment_record(env: &Env, enrollment_id: u64, index: u32) -> Option<PaymentRecord> {
    let key = DataKey::PaymentRecord(enrollment_id, index);
    let result: Option<PaymentRecord> = env.storage().persistent().get(&key);
    if result.is_some() {
        env.storage()
            .persistent()
            .extend_ttl(&key, LEDGER_THRESHOLD, LEDGER_EXTEND_TO);
    }
    result
}

// ── Internal helpers ──────────────────────────────────────────────────────────

fn append_to_index(env: &Env, key: DataKey, id: u64) {
    let mut ids: Vec<u64> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env));
    ids.push_back(id);
    env.storage().persistent().set(&key, &ids);
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_THRESHOLD, LEDGER_EXTEND_TO);
}

fn read_index(env: &Env, key: DataKey, page: u32, page_size: u32) -> Vec<u64> {
    let ids: Vec<u64> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env));
    if ids.len() == 0 {
        return Vec::new(env);
    }
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_THRESHOLD, LEDGER_EXTEND_TO);
    paginate(env, &ids, page, page_size)
}

/// Return a slice of `ids` as a new `Vec<u64>`, corresponding to
/// `page * page_size .. (page+1) * page_size`.
fn paginate(env: &Env, ids: &Vec<u64>, page: u32, page_size: u32) -> Vec<u64> {
    if page_size == 0 {
        return Vec::new(env);
    }
    let start = (page as usize).saturating_mul(page_size as usize);
    let end = start.saturating_add(page_size as usize).min(ids.len() as usize);
    let mut result = Vec::new(env);
    for i in start..end {
        result.push_back(ids.get(i as u32).unwrap());
    }
    result
}
