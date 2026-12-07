# FundMyClause — Tuition Installment Contract

A production-quality [Soroban](https://soroban.stellar.org/) smart contract (soroban-sdk v30) that lets schools define tuition plans, enroll students, and collect scheduled installment payments via any SEP-41 token (e.g. USDC on Stellar testnet).

---

## Project structure

```
fund-my-clause/
├── Cargo.toml
└── src/
    ├── lib.rs        # Contract entry points and business logic
    ├── types.rs      # TuitionPlan, Enrollment, PaymentRecord, status enums
    ├── errors.rs     # #[contracterror] enum (all typed errors)
    ├── storage.rs    # DataKey enum, TTL helpers, typed getters/setters
    ├── events.rs     # #[contractevent] structs and emitters
    ├── fees.rs       # Late-fee accrual and unpaid-fee query
    └── test.rs       # 38 integration tests
```

---

## Payment lifecycle

```
School                  Contract               Payer
  │                        │                     │
  │── create_plan() ───────▶│                     │
  │                         │                     │
  │── enroll() ─────────────▶│◀── enroll() ───────│
  │   (school initiates)    │  (payer initiates)  │
  │                         │                     │
  │                         │◀── pay_installment()─│  one installment + fees
  │                         │◀── pay_amount() ─────│  flexible; fees first
  │                         │◀── pay_ahead(n) ──────│  n future installments
  │                         │                     │
  │── waive_late_fee() ─────▶│                     │
  │── cancel_plan() ─────────▶│                    │
  │── unenroll() ────────────▶│                    │
  │                         │                     │
```

Funds **never pass through the contract**. Every payment is a direct payer → school token transfer, with state updated atomically before the transfer.

---

## Allocation rules

Payments are applied in the following priority order (oldest obligation first):

1. **Accrued late fees** — oldest installment's fee first.
2. **Unpaid principal** — oldest installment first.

A single `pay_amount` call may partially settle an installment; the remaining principal carries forward. Partial installment credits are tracked through `Enrollment::amount_paid` against the cumulative sum of settled installments.

### Late fee math

```
fee = installment_amount × late_fee_bps / 10_000   (integer floor division)
```

- Applied **once** per installment, never compounded.
- An installment is overdue when `ledger_timestamp > due_date + grace_period_secs`.
- Accrual is lazy: computed at payment time or when `refresh_status` is called.
- The discarded fraction (rounding remainder) is never collected.

### Example

| Installment | Amount | late_fee_bps | Grace | Fee |
|-------------|--------|--------------|-------|-----|
| 1           | 1 000  | 500 (5 %)    | 0 s   | 50  |
| 2           | 500    | 500          | 0 s   | 25  |

If both are overdue and the payer sends 275, allocation is:
- 50 → fee for installment 1
- 25 → fee for installment 2
- 200 → principal of installment 1 (partial; installment not yet settled)

---

## Roles and authorisation

| Action | Required auth |
|--------|---------------|
| `initialize` | admin |
| `create_plan` | school |
| `enroll` (school-initiated) | school |
| `enroll` (payer-initiated) | payer |
| `pay_installment / pay_amount / pay_ahead` | payer |
| `waive_late_fee` | school that owns the plan |
| `cancel_plan` | school that owns the plan |
| `unenroll` | school that owns the plan |
| `refresh_status / get_*` | anyone (no auth) |

---

## Storage and TTL

| Bucket | Key type | TTL threshold | TTL extend-to |
|--------|----------|---------------|---------------|
| Instance | Admin, counters | 50 000 ledgers | 100 000 ledgers |
| Persistent | Plans, enrollments, history, indexes | 100 000 ledgers | 535 000 ledgers (~31 days) |

TTL is extended on every read and write to prevent archival of active plans.

---

## Build and deploy (Stellar CLI)

### Prerequisites

```bash
# Install Rust
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup target add wasm32v1-none

# Install Stellar CLI (v30+)
cargo install --locked stellar-cli --features opt
```

### Build

```bash
# Tests (requires the testutils feature)
cargo test --features testutils

# Release WASM (requires Stellar CLI to be installed)
stellar contract build
# Output: target/wasm32v1-none/release/fund_my_clause.wasm

# Or without Stellar CLI installed (set the env var manually):
STELLAR_CLI_VERSION=30.0.0 cargo build --release --target wasm32v1-none
```

### Deploy to testnet

```bash
# 1. Generate and fund a deployer account
stellar keys generate --global deployer --network testnet
stellar keys fund deployer --network testnet

# 2. Deploy the contract
stellar contract deploy \
  --wasm target/wasm32v1-none/release/fund_my_clause.wasm \
  --source deployer \
  --network testnet \
  > contract_id.txt

CONTRACT=$(cat contract_id.txt)
ADMIN=$(stellar keys address deployer)

# 3. Initialise
stellar contract invoke \
  --id "$CONTRACT" \
  --source deployer \
  --network testnet \
  -- initialize \
  --admin "$ADMIN"

# 4. Create a plan (school = deployer for this demo)
stellar contract invoke \
  --id "$CONTRACT" \
  --source deployer \
  --network testnet \
  -- create_plan \
  --school "$ADMIN" \
  --token <USDC_CONTRACT_ID> \
  --installment_amounts '[1000000, 1000000, 1000000]' \
  --due_dates '[1735689600, 1738368000, 1740787200]' \
  --grace_period_secs 86400 \
  --late_fee_bps 500

# 5. Enroll a student (payer-initiated)
stellar contract invoke \
  --id "$CONTRACT" \
  --source payer_key \
  --network testnet \
  -- enroll \
  --plan_id 1 \
  --student_id <32_BYTE_HEX> \
  --payer <PAYER_ADDRESS> \
  --initiated_by_school false
```

---

## Known limitations

1. **No refund on cancellation.** When `cancel_plan` or `unenroll` is called, all active enrollments move to `Defaulted` but no funds are returned. Refunds must be handled off-chain or via an escrow extension.

2. **Single payer per enrollment.** The spec allows one payer. Multi-payer (sponsor co-pay) is a stretch goal not yet implemented.

3. **Partial installment tracking.** `pay_amount` can partially settle an installment; the balance is tracked via `amount_paid`. However, `pay_installment` does not check whether a partial credit exists — it always pays the full remaining amount for the current installment. For partial payment resumption, use `pay_amount`.

4. **Maximum 32 installments with native bitmask.** The `late_fee_charged` field is a `Vec<bool>` so there is no hard compile-time cap, but very large installment counts (thousands) may push the enrollment entry toward storage size limits. Keep plans ≤ 1 000 installments.

5. **No escrow mode.** Funds transfer directly payer → school. An optional escrow mode (hold funds until a milestone) is listed as a stretch goal.

6. **Timestamps from ledger.** Due dates use ledger timestamps (unix seconds). Stellar's ledger closes approximately every 5 seconds, so very short grace periods (< 10 s) may behave unpredictably across ledger boundaries.

7. **Token approval required.** The payer must have granted sufficient token allowance to the contract (or rely on the payer's signature path in the SAC) before calling any `pay_*` function. The contract calls `token::transfer` from the payer's address, which requires the payer to sign the transaction.

---

## Running tests

```bash
cargo test --features testutils
```

The suite covers:
- Happy path (all installments paid, status = Completed)
- Unequal installments
- Grace period: payment inside (no fee) and after (fee applied once, never compounded)
- Partial payment allocation order
- `pay_ahead` and overpayment rejection
- School waivers, non-school waiver rejection
- Plan cancellation and unenrollment
- Unauthorized caller rejections (via `mock_auths`)
- Invalid inputs (past due dates, non-increasing dates, BPS > 10 000, length mismatch, zero installments, negative amounts, double enrollment)
- Time travel across multiple due dates with correct cumulative fee accounting
- Pagination of enrollments and payment history
- Late-fee floor rounding
