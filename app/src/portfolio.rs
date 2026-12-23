//! Portfolio: envelopes ("Vopes"), the Ignore bucket, and the canonical
//! transaction collection (schema v2).
//!
//! Structural changes from v1 (Phase 2) and the Phase 2b reshape:
//!
//! * **Canonical transactions.** Transactions live once in `transactions`
//!   (a `BTreeMap` keyed by fingerprint id) and are referenced by id from
//!   envelopes. A split across N envelopes is one canonical record + N
//!   allocations (stored on the transaction side); nothing is cloned into
//!   envelopes.
//! * **Envelope map.** `envelopes` is an `IndexMap` keyed by stable slug ids
//!   (display order = insertion order). Each envelope records only *which*
//!   transactions reference it (`transaction_ids`, sorted by `(date, id)`).
//! * **Derived totals.** `budgeted` and `holdings` are computed on demand by
//!   [`Portfolio::view_budgeted`] / [`Portfolio::view_holdings`], so they can
//!   never drift from the envelopes.
//! * **Exact money.** All amounts are [`crate::money::Money`] (integer minor
//!   units). Assignment uses integer largest-remainder splitting, so splits
//!   always sum exactly to the original amount (briefing B12 fixed for new
//!   operations).
//! * **Ignore bucket** is a dedicated slot ([`vope::Vope::ignore_bucket`])
//!   with reserved id [`vope::IGNORE_BUCKET_ID`], never an ordinary envelope.
//! * **Pending import queue / undo stack.** `pending_transaction_ids` and
//!   `undo_stack` are Phase 3 features; Phase 2b defines their types, serde
//!   and validation only. They are always empty in migrated files.
//!
//! Compatibility adapter (documented, per Phase 2 scope): `transfer_holdings`
//! still moves `actual_amount` between envelopes only. It does **not** create
//! canonical transaction records (that is Phase 3), and budgets are
//! unaffected. Because balances are persisted as-is, a transfer makes the
//! envelope's persisted actual differ from the sum of its allocations;
//! [`crate::validation::validate_balances`] reports this as a diagnostic,
//! never as an error and never auto-repairing it.

use crate::{
    assign::{AssignError, AssignPlan},
    envelope,
    history::{HistoryError, HistoryKind, HistoryRow},
    money::Money,
    operation::OperationError,
    transaction,
    undo::{self, UndoError},
    vope,
};
use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{ser::SerializeMap, Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    error,
    io::ErrorKind,
};

/// A portfolio is a collection of Vopes plus the canonical transaction
/// collection and the special Ignore bucket.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Portfolio {
    /// Ordinary envelopes (never includes the Ignore bucket), keyed by stable
    /// slug id. Insertion order is the display order.
    envelopes: IndexMap<String, envelope::Envelope>,
    /// The special Ignore bucket (id [`vope::IGNORE_BUCKET_ID`]).
    ignore: vope::Vope,
    /// Canonical transaction records, keyed by fingerprint id
    /// ([`crate::fingerprint::transaction_id`]). Every transaction assigned
    /// anywhere in the account lives here exactly once.
    ///
    /// In memory this is a `BTreeMap` (stable, id-ordered); on the wire the
    /// entries are emitted sorted ascending by `date`, ties broken by id
    /// ([`serialize_transactions_sorted`], Phase 8), so saved files read
    /// chronologically and re-saving is canonical regardless of insertion
    /// order. Deserialization is unchanged.
    #[serde(serialize_with = "serialize_transactions_sorted")]
    transactions: BTreeMap<String, transaction::Transaction>,
    /// Ids of imported transactions awaiting assignment (Phase 3 feature;
    /// always empty in migrated files).
    #[serde(default)]
    pending_transaction_ids: Vec<String>,
    /// Undo stack (Phase 3 feature; always empty in migrated files).
    #[serde(default)]
    undo_stack: Vec<UndoEntry>,
}

/// Serializes the transactions map sorted ascending by `date`, ties broken
/// by id (Phase 8). The in-memory `BTreeMap` and the deserialization path
/// are untouched; only the wire order changes, and the JSON object schema is
/// identical apart from entry order.
fn serialize_transactions_sorted<S>(
    transactions: &BTreeMap<String, transaction::Transaction>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    let mut sorted: Vec<(&String, &transaction::Transaction)> = transactions.iter().collect();
    sorted.sort_by(|(id_a, tx_a), (id_b, tx_b)| {
        tx_a.date().cmp(&tx_b.date()).then_with(|| id_a.cmp(id_b))
    });
    let mut map = serializer.serialize_map(Some(sorted.len()))?;
    for (id, tx) in sorted {
        map.serialize_entry(id, tx)?;
    }
    map.end()
}

/// Extracts the current note of a canonical transaction (used by Phase 4
/// undo entries).
fn current_note(tx: &transaction::Transaction) -> Option<String> {
    match tx {
        transaction::Transaction::Bank(b) => b.note.clone(),
        transaction::Transaction::EnvelopeTransfer(t) => t.note.clone(),
        transaction::Transaction::BalanceAdjustment(t) => t.note.clone(),
    }
}

/// Intermediate per-record data while building a [`HistoryRow`] (Phase
/// 6c); owned so the row can be assembled after the running balance is
/// updated.
struct RowSeed {
    kind: HistoryKind,
    date: chrono::NaiveDate,
    description: String,
    amount: Money,
    note: Option<String>,
    actor_id: Option<String>,
    at: Option<DateTime<Utc>>,
    split_count: usize,
    total_amount: Option<Money>,
    counterparty: Option<String>,
}

/// Parses an RFC 3339 timestamp into UTC; `None` when absent or not
/// parseable (history rows then simply carry no `at`).
fn parse_utc_timestamp(raw: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw?)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// Resolves the `actor` column of a history row (Phase 6c): the user's
/// display name, else username, else the raw user id; `None` when the
/// record is unattributed. Unknown user ids fall back to the raw id
/// (structural validation rejects them on clean files).
fn resolve_actor(
    users: Option<&BTreeMap<String, crate::User>>,
    user_id: Option<&str>,
) -> Option<String> {
    let id = user_id?;
    match users.and_then(|map| map.get(id)) {
        Some(user) if !user.display_name.is_empty() => Some(user.display_name.clone()),
        Some(user) if !user.username.is_empty() => Some(user.username.clone()),
        _ => Some(id.to_string()),
    }
}

/// The lifecycle state of a canonical transaction (Phase 4). A transaction
/// is in exactly one of these states: it waits in the pending queue,
/// carries envelope allocations, or sits in the ignore bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TxState {
    /// Waiting in `pending_transaction_ids`, unallocated.
    Pending,
    /// Carries one or more envelope allocations.
    Assigned,
    /// Referenced by the ignore bucket with an empty allocation map.
    Ignored,
}

/// How an edit operation (Phase 4 reassign/unassign) treats the note on a
/// canonical transaction. `note: None` on the public API means "leave the
/// note unchanged"; `Some("")` clears it to `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NoteChange {
    /// Leave the current note exactly as it is.
    Leave,
    /// Replace the note with this value (`None` clears it).
    Set(Option<String>),
}

/// One undoable operation (Phase 3 feature; Phase 2b defines the type, serde
/// and validation only — no operations push onto the stack yet).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum UndoEntry {
    /// Undo an assignment of a transaction to an envelope.
    #[serde(rename = "assign")]
    Assign {
        transaction_id: String,
        envelope_id: String,
    },
    /// Undo a Phase 3+ assignment (initial assignment or reassignment).
    /// `before_state`/`after_state` record the transaction's lifecycle state
    /// around the operation; `None` means the entry predates Phase 4 and
    /// cannot be undone (see `UndoError::UnsupportedEntry`).
    /// `before_allocations`/`after_allocations` record the allocation state
    /// around the operation. `performed_by` is `None` for anonymous
    /// assignments.
    #[serde(rename = "assignment")]
    Assignment {
        transaction_id: String,
        performed_by: Option<String>,
        performed_at: String,
        /// Missing on Phase 3 entries (hence `#[serde(default)]`).
        #[serde(default)]
        before_state: Option<TxState>,
        /// Missing on Phase 3 entries (hence `#[serde(default)]`).
        #[serde(default)]
        after_state: Option<TxState>,
        before_allocations: BTreeMap<String, Money>,
        after_allocations: BTreeMap<String, Money>,
        /// Note before the operation; missing on Phase 3 entries.
        #[serde(default)]
        before_note: Option<String>,
        /// Note after the operation; missing on Phase 3 entries.
        #[serde(default)]
        after_note: Option<String>,
        /// Full allocation records (attribution included) for the *before*
        /// state, when the operation came from a reassignment that had
        /// something to restore. `None` on Phase 3 entries and on initial
        /// assignments (nothing to restore); undo then restores amounts
        /// with unknown attribution (`null`), which validation treats like
        /// migrated records.
        #[serde(default)]
        before_allocation_details: Option<BTreeMap<String, transaction::EnvelopeAllocation>>,
    },
    /// Undo a balance transfer between two envelopes. Phase 5 entries carry
    /// the canonical record id they revert (`transaction_id`) plus
    /// attribution; placeholder entries from before the operation API carry
    /// no `transaction_id` and cannot be undone (never guess).
    #[serde(rename = "transfer")]
    Transfer {
        from_envelope_id: String,
        to_envelope_id: String,
        #[serde(rename = "amount_minor")]
        amount: Money,
        /// Canonical record the entry reverts; missing on pre-Phase-5
        /// placeholder entries (hence `#[serde(default)]`).
        #[serde(default)]
        transaction_id: Option<String>,
        /// User who performed the transfer; `None` when anonymous.
        #[serde(default)]
        performed_by: Option<String>,
        /// ISO-8601 timestamp of the operation.
        #[serde(default)]
        performed_at: Option<String>,
    },
    /// Undo a balance adjustment (Phase 5): removes the canonical record and
    /// reverses the signed delta.
    #[serde(rename = "adjustment")]
    Adjustment {
        transaction_id: String,
        envelope_id: String,
        /// Signed delta the record applies (the reversal subtracts it).
        #[serde(rename = "amount_minor")]
        amount: Money,
        /// User who performed the adjustment; `None` when anonymous.
        #[serde(default)]
        performed_by: Option<String>,
        /// ISO-8601 timestamp of the operation.
        #[serde(default)]
        performed_at: Option<String>,
    },
}

/// Canonical name for the ignore bucket. Legacy files may contain "Ignore",
/// "Ignored" or "ignore"; all are normalized to this name (with the reserved
/// id [`vope::IGNORE_BUCKET_ID`]) during migration. Routing decisions accept
/// any of the spellings case-insensitively.
pub const IGNORE_BUCKET_NAME: &str = vope::IGNORE_BUCKET_NAME;

impl Portfolio {
    // This is public only so it can be called by the account
    pub(crate) fn new() -> Portfolio {
        Self {
            envelopes: IndexMap::new(),
            ignore: vope::Vope::ignore_bucket(),
            transactions: BTreeMap::new(),
            pending_transaction_ids: Vec::new(),
            undo_stack: Vec::new(),
        }
    }

    /// Assembles a portfolio from already-built parts. Crate-internal: used
    /// by the migration engine ([`crate::migration`]) and tests. The pending
    /// queue and undo stack start empty (migration never invents them).
    pub(crate) fn assemble(
        envelopes: IndexMap<String, envelope::Envelope>,
        ignore: vope::Vope,
        transactions: BTreeMap<String, transaction::Transaction>,
    ) -> Portfolio {
        Self {
            envelopes,
            ignore,
            transactions,
            pending_transaction_ids: Vec::new(),
            undo_stack: Vec::new(),
        }
    }

    // ------------------------------------------------------------------
    // Getters
    // ------------------------------------------------------------------

    /// The envelope map (keyed by stable id, in display order).
    pub fn view_vopes(&self) -> &IndexMap<String, envelope::Envelope> {
        &self.envelopes
    }

    /// The special Ignore bucket (not an ordinary envelope).
    pub fn view_ignore(&self) -> &vope::Vope {
        &self.ignore
    }

    /// The canonical transaction collection (read-only), keyed by fingerprint
    /// id.
    pub fn view_transactions(&self) -> &BTreeMap<String, transaction::Transaction> {
        &self.transactions
    }

    /// Ids of transactions awaiting assignment (Phase 3 queue).
    pub fn view_pending_transaction_ids(&self) -> &[String] {
        &self.pending_transaction_ids
    }

    /// The undo stack (Phase 3 feature).
    pub fn view_undo_stack(&self) -> &[UndoEntry] {
        &self.undo_stack
    }

    /// Sum of envelope budgets. Derived on demand (v1 cached it; a cached
    /// value can drift, a derived one cannot).
    pub fn view_budgeted(&self) -> Money {
        self.envelopes
            .values()
            .fold(Money::ZERO, |acc, v| acc + v.budget)
    }

    /// Sum of envelope actual balances. Derived on demand; excludes the
    /// Ignore bucket (matching v1 `calc_holdings` semantics).
    pub fn view_holdings(&self) -> Money {
        self.envelopes
            .values()
            .fold(Money::ZERO, |acc, v| acc + v.actual_amount)
    }

    /// `true` if `id` names a transaction known to the portfolio: a canonical
    /// record, an Ignore-bucket reference, or a pending-import id.
    pub fn contains_transaction(&self, id: &str) -> bool {
        self.transactions.contains_key(id)
            || self.ignore.transaction_ids.iter().any(|t| t == id)
            || self.pending_transaction_ids.iter().any(|t| t == id)
    }

    // ------------------------------------------------------------------
    // Mutations
    // ------------------------------------------------------------------

    /// Catalogues a freshly imported bank record under its fingerprint id and
    /// appends the id to the pending queue (Phase 3 CSV import). Crate-
    /// internal: callers must have checked [`Self::contains_transaction`
    /// ] first (the id must be unknown to the portfolio).
    pub(crate) fn catalog_pending_transaction(&mut self, id: String, tx: transaction::Transaction) {
        self.transactions.insert(id.clone(), tx);
        self.pending_transaction_ids.push(id);
    }

    /// Re-sorts the pending queue oldest-first by `(date, id)` (Phase 3:
    /// this replaces the old newest-first LIFO behavior). Records missing
    /// from the canonical collection (flagged by validation) sort last by
    /// id. Crate-internal: called after imports.
    pub(crate) fn sort_pending_transaction_ids(&mut self) {
        self.pending_transaction_ids.sort_by(|a, b| {
            let date_of = |id: &String| self.transactions.get(id).map(|t| t.date());
            match (date_of(a), date_of(b)) {
                (Some(x), Some(y)) => x.cmp(&y).then_with(|| a.cmp(b)),
                // Records missing from the canonical collection (a state
                // validation flags) sort last, by id.
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, None) => a.cmp(b),
            }
        });
    }

    /// Applies a fully validated assignment plan (Phase 3). All validation
    /// (existence, pending status, selection, user, overflow) happens in
    /// `Account::assign_transaction_v2` BEFORE this runs, so this method
    /// only mutates — it never fails partway.
    ///
    /// Effects: allocations with attribution are written to the canonical
    /// record (Ignore routing leaves the record's allocation map empty and
    /// references the transaction from the Ignore bucket, matching the
    /// migration convention); the id leaves the pending queue; envelope
    /// actual amounts and `(date, id)`-sorted transaction indexes update;
    /// an optional note is stored; and an `Assignment` undo entry is pushed
    /// (stack capped at 50 entries, oldest dropped first).
    pub(crate) fn apply_assignment(
        &mut self,
        tx_id: &str,
        plan: &AssignPlan,
        user: Option<&str>,
        now_rfc3339: &str,
        note: Option<String>,
        before_state: TxState,
    ) {
        let amount = match self.transactions.get(tx_id) {
            Some(tx) => tx.amount(),
            // Callers validate existence first; unreachable in practice.
            None => return,
        };

        let before_note = self
            .transactions
            .get(tx_id)
            .map(current_note)
            .unwrap_or(None);
        let mut after_allocations: BTreeMap<String, Money> = BTreeMap::new();

        if plan.ignore {
            // Ignore convention: the canonical record keeps an empty
            // allocation map; the Ignore bucket carries the reference and
            // the amount.
            self.ignore.push_allocation(tx_id.to_string(), amount);
            self.ignore.actual_amount += amount;
        } else {
            for (env_id, share) in &plan.shares {
                if let Some(env) = self.envelopes.get_mut(env_id) {
                    env.actual_amount += *share;
                    if !env.transaction_ids.contains(&tx_id.to_string()) {
                        env.transaction_ids.push(tx_id.to_string());
                    }
                }
                self.sort_transaction_ids(env_id);
                after_allocations.insert(env_id.clone(), *share);
            }
        }

        if let Some(tx) = self.transactions.get_mut(tx_id) {
            if let Some(map) = tx.bank_allocations_mut() {
                // Pending transactions are unallocated; replace deterministically.
                map.clear();
                if !plan.ignore {
                    for (env_id, share) in &plan.shares {
                        map.insert(
                            env_id.clone(),
                            transaction::EnvelopeAllocation {
                                amount: *share,
                                assigned_by: user.map(str::to_string),
                                assigned_at: Some(now_rfc3339.to_string()),
                            },
                        );
                    }
                }
            }
            if let Some(note) = note {
                match tx {
                    transaction::Transaction::Bank(bank) => bank.note = Some(note),
                    transaction::Transaction::EnvelopeTransfer(transfer) => {
                        transfer.note = Some(note)
                    }
                    transaction::Transaction::BalanceAdjustment(adjustment) => {
                        adjustment.note = Some(note)
                    }
                }
            }
        }

        self.pending_transaction_ids.retain(|id| id != tx_id);

        self.undo_stack.push(UndoEntry::Assignment {
            transaction_id: tx_id.to_string(),
            performed_by: user.map(str::to_string),
            performed_at: now_rfc3339.to_string(),
            before_state: Some(before_state),
            after_state: Some(if plan.ignore {
                TxState::Ignored
            } else {
                TxState::Assigned
            }),
            before_allocations: BTreeMap::new(),
            after_allocations,
            before_note,
            after_note: self
                .transactions
                .get(tx_id)
                .map(current_note)
                .unwrap_or(None),
            // Initial assignments consume pending (unallocated) transactions:
            // there is no previous allocation to restore.
            before_allocation_details: None,
        });
        if self.undo_stack.len() > 50 {
            self.undo_stack.remove(0);
        }
    }

    /// Phase 5: records an envelope transfer — inserts the canonical record,
    /// moves `amount` from the sender's persisted balance to the receiver's,
    /// and appends the id to both transaction indexes.
    ///
    /// All-or-nothing: both balance moves are computed with checked
    /// arithmetic BEFORE anything is mutated, so a transfer that would
    /// overflow leaves both balances exactly as they were. Callers validate
    /// endpoint distinctness, amount sign, envelope existence and attribution
    /// first. Balances may go negative (the schema allows it); no sufficiency
    /// rule is enforced.
    pub(crate) fn apply_envelope_transfer(
        &mut self,
        tx_id: String,
        tx: transaction::EnvelopeTransfer,
    ) -> Result<(), OperationError> {
        let amount = tx.amount;
        let from_id = tx.from_envelope_id.clone();
        let to_id = tx.to_envelope_id.clone();

        // Compute both moves first (immutable borrows); refuse before mutating.
        let from_new = self
            .envelopes
            .get(&from_id)
            .ok_or_else(|| OperationError::UnknownEnvelope(from_id.clone()))?
            .actual_amount
            .checked_sub(&amount)
            .ok_or(OperationError::Overflow)?;
        let to_new = self
            .envelopes
            .get(&to_id)
            .ok_or_else(|| OperationError::UnknownEnvelope(to_id.clone()))?
            .actual_amount
            .checked_add(&amount)
            .ok_or(OperationError::Overflow)?;

        let performed_by = tx.performed_by.clone();
        let performed_at = tx.performed_at.clone();
        self.transactions.insert(
            tx_id.clone(),
            transaction::Transaction::EnvelopeTransfer(tx),
        );
        if let Some(env) = self.envelopes.get_mut(&from_id) {
            env.actual_amount = from_new;
            env.transaction_ids.push(tx_id.clone());
        }
        if let Some(env) = self.envelopes.get_mut(&to_id) {
            env.actual_amount = to_new;
            env.transaction_ids.push(tx_id.clone());
        }
        self.sort_transaction_ids(&from_id);
        self.sort_transaction_ids(&to_id);

        self.undo_stack.push(UndoEntry::Transfer {
            from_envelope_id: from_id,
            to_envelope_id: to_id,
            amount,
            transaction_id: Some(tx_id),
            performed_by,
            performed_at: Some(performed_at),
        });
        if self.undo_stack.len() > 50 {
            self.undo_stack.remove(0);
        }
        Ok(())
    }

    /// Phase 5: records a balance adjustment — inserts the canonical record,
    /// applies the signed delta to the envelope's persisted balance, and
    /// appends the id to the envelope's transaction index. Same
    /// compute-before-mutate discipline as [`Self::apply_envelope_transfer`].
    pub(crate) fn apply_balance_adjustment(
        &mut self,
        tx_id: String,
        tx: transaction::BalanceAdjustment,
    ) -> Result<(), OperationError> {
        let env_id = tx.envelope_id.clone();
        let new_balance = self
            .envelopes
            .get(&env_id)
            .ok_or_else(|| OperationError::UnknownEnvelope(env_id.clone()))?
            .actual_amount
            .checked_add(&tx.amount)
            .ok_or(OperationError::Overflow)?;

        let performed_by = tx.performed_by.clone();
        let performed_at = tx.performed_at.clone();
        let tx_amount = tx.amount;
        self.transactions.insert(
            tx_id.clone(),
            transaction::Transaction::BalanceAdjustment(tx),
        );
        if let Some(env) = self.envelopes.get_mut(&env_id) {
            env.actual_amount = new_balance;
            env.transaction_ids.push(tx_id.clone());
        }
        self.sort_transaction_ids(&env_id);

        self.undo_stack.push(UndoEntry::Adjustment {
            transaction_id: tx_id,
            envelope_id: env_id,
            amount: tx_amount,
            performed_by,
            performed_at: Some(performed_at),
        });
        if self.undo_stack.len() > 50 {
            self.undo_stack.remove(0);
        }
        Ok(())
    }

    /// The lifecycle state of a canonical transaction, derived from the
    /// pending queue, the ignore bucket and its allocations. `None` if the
    /// id is unknown or the transaction is in no state (malformed; the
    /// validation layer flags it).
    pub(crate) fn state_of(&self, tx_id: &str) -> Option<TxState> {
        if self.pending_transaction_ids.iter().any(|id| id == tx_id) {
            return Some(TxState::Pending);
        }
        if self.ignore.transaction_ids.iter().any(|id| id == tx_id) {
            return Some(TxState::Ignored);
        }
        match self.transactions.get(tx_id) {
            Some(transaction::Transaction::Bank(b)) if !b.allocations.is_empty() => {
                Some(TxState::Assigned)
            }
            _ => None,
        }
    }

    /// Undoes the TOP undo entry (Phase 4). All-or-nothing: every check
    /// runs before any mutation; on error the portfolio is untouched.
    /// Pops the entry only on success. See `crate::undo` for semantics.
    pub(crate) fn undo_last_entry(&mut self) -> Result<undo::UndoOutcome, UndoError> {
        let entry = match self.undo_stack.last() {
            None => return Err(UndoError::NothingToUndo),
            Some(e) => e.clone(),
        };

        // Phase 5: transfer and adjustment entries revert through their own
        // paths (no lifecycle state, no allocations). Placeholder transfer
        // entries without a transaction id fall through to the assignment
        // match below and are refused as unsupported.
        match &entry {
            UndoEntry::Transfer {
                transaction_id: Some(tx_id),
                from_envelope_id,
                to_envelope_id,
                amount,
                ..
            } => {
                return self.undo_transfer(
                    tx_id.clone(),
                    from_envelope_id.clone(),
                    to_envelope_id.clone(),
                    *amount,
                )
            }
            UndoEntry::Adjustment {
                transaction_id,
                envelope_id,
                amount,
                ..
            } => return self.undo_adjustment(transaction_id.clone(), envelope_id.clone(), *amount),
            _ => {}
        }

        let (
            tx_id,
            before_state,
            after_state,
            before_allocs,
            after_allocs,
            before_note,
            after_note,
            before_details,
        ) = match &entry {
            UndoEntry::Assignment {
                transaction_id,
                before_state: Some(bs),
                after_state: Some(as_),
                before_allocations,
                after_allocations,
                before_note,
                after_note,
                before_allocation_details,
                ..
            } => (
                transaction_id.clone(),
                *bs,
                *as_,
                before_allocations.clone(),
                after_allocations.clone(),
                before_note.clone(),
                after_note.clone(),
                before_allocation_details.clone(),
            ),
            // Phase 3 entries carry no state information; older kinds are
            // not undoable here either. Never guess.
            _ => return Err(UndoError::UnsupportedEntry),
        };

        // ---- validation (no mutation yet) ------------------------------
        let tx = self
            .transactions
            .get(&tx_id)
            .ok_or_else(|| UndoError::UnknownTransaction(tx_id.clone()))?;
        let transaction::Transaction::Bank(bank) = tx else {
            // Assignment entries only ever target bank transactions.
            return Err(UndoError::UnsupportedEntry);
        };
        let amount = bank.amount;
        for env_id in before_allocs.keys().chain(after_allocs.keys()) {
            if !self.envelopes.contains_key(env_id) {
                return Err(UndoError::UnknownEnvelope(env_id.clone()));
            }
        }
        // Stale check: the current state and allocations must equal the
        // entry's recorded "after" state. Notes are deliberately excluded.
        if self.state_of(&tx_id) != Some(after_state) {
            return Err(UndoError::StaleUndo);
        }
        let current_allocs: BTreeMap<String, Money> = bank
            .allocations
            .iter()
            .map(|(k, v)| (k.clone(), v.amount))
            .collect();
        if current_allocs != after_allocs {
            return Err(UndoError::StaleUndo);
        }
        // Pre-compute every balance change with checked arithmetic so a
        // failure anywhere aborts before any mutation.
        let mut deltas: BTreeMap<String, Money> = BTreeMap::new();
        for (env_id, amt) in &before_allocs {
            deltas.insert(env_id.clone(), *amt);
        }
        for (env_id, amt) in &after_allocs {
            let slot = deltas.entry(env_id.clone()).or_insert(Money::ZERO);
            *slot = slot.checked_sub(amt).ok_or_else(|| UndoError::Overflow)?;
        }
        for (env_id, delta) in &deltas {
            let env = self
                .envelopes
                .get(env_id)
                .ok_or_else(|| UndoError::UnknownEnvelope(env_id.clone()))?;
            env.actual_amount
                .checked_add(delta)
                .ok_or_else(|| UndoError::Overflow)?;
        }
        let mut ignore_actual = self.ignore.actual_amount;
        if before_state == TxState::Ignored {
            ignore_actual = ignore_actual
                .checked_add(&amount)
                .ok_or_else(|| UndoError::Overflow)?;
        }
        if after_state == TxState::Ignored {
            ignore_actual = ignore_actual
                .checked_sub(&amount)
                .ok_or_else(|| UndoError::Overflow)?;
        }

        // ---- mutate ----------------------------------------------------
        // 1. Envelope balances (net deltas; already checked above).
        for (env_id, delta) in &deltas {
            if *delta == Money::ZERO {
                continue;
            }
            if let Some(env) = self.envelopes.get_mut(env_id) {
                env.actual_amount = env
                    .actual_amount
                    .checked_add(delta)
                    .ok_or_else(|| UndoError::Overflow)?;
            }
        }
        // 2. Drop the transaction from the envelope indexes named by the
        //    entry's after-state allocations.
        for env_id in after_allocs.keys() {
            if let Some(env) = self.envelopes.get_mut(env_id) {
                env.transaction_ids.retain(|id| id != &tx_id);
            }
        }
        // 3. Leave the ignore bucket exactly as ignoring had entered it.
        if after_state == TxState::Ignored {
            if let Some(pos) = self
                .ignore
                .transaction_ids
                .iter()
                .position(|id| id == &tx_id)
            {
                self.ignore.transaction_ids.remove(pos);
                if pos < self.ignore.allocations.len() {
                    self.ignore.allocations.remove(pos);
                }
            }
        }
        // 4. Leave the pending queue (only an un-assignment ends there).
        if after_state == TxState::Pending {
            self.pending_transaction_ids.retain(|id| id != &tx_id);
        }
        // 5. Restore the record's allocations for the before state.
        if let Some(tx) = self.transactions.get_mut(&tx_id) {
            if let Some(map) = tx.bank_allocations_mut() {
                map.clear();
                if before_state == TxState::Assigned {
                    for (env_id, amt) in &before_allocs {
                        let (assigned_by, assigned_at) = before_details
                            .as_ref()
                            .and_then(|d| d.get(env_id))
                            .map(|a| (a.assigned_by.clone(), a.assigned_at.clone()))
                            .unwrap_or((None, None));
                        map.insert(
                            env_id.clone(),
                            transaction::EnvelopeAllocation {
                                amount: *amt,
                                assigned_by,
                                assigned_at,
                            },
                        );
                    }
                }
            }
        }
        // 6. Envelope indexes for the before state.
        if before_state == TxState::Assigned {
            for env_id in before_allocs.keys() {
                if let Some(env) = self.envelopes.get_mut(env_id) {
                    if !env.transaction_ids.iter().any(|id| id == &tx_id) {
                        env.transaction_ids.push(tx_id.clone());
                    }
                }
                self.sort_transaction_ids(env_id);
            }
        }
        // 7. Ignore bucket for the before state (record stays unallocated
        //    per the ignore convention).
        if before_state == TxState::Ignored {
            self.ignore.push_allocation(tx_id.clone(), amount);
        }
        // 8. Pending queue for the before state, oldest-first.
        if before_state == TxState::Pending {
            self.pending_transaction_ids.push(tx_id.clone());
            self.sort_pending_transaction_ids();
        }
        // 9. Ignore bucket balance (pre-checked).
        self.ignore.actual_amount = ignore_actual;
        // 10. Note rule: restore the before note only while the current
        //     note still equals the entry's after note; a note edited after
        //     the operation is left alone.
        if let Some(tx) = self.transactions.get_mut(&tx_id) {
            if current_note(tx) == after_note {
                match tx {
                    transaction::Transaction::Bank(b) => b.note = before_note,
                    transaction::Transaction::EnvelopeTransfer(t) => t.note = before_note,
                    transaction::Transaction::BalanceAdjustment(t) => t.note = before_note,
                }
            }
        }
        // 11. Success: pop the entry.
        self.undo_stack.pop();
        Ok(undo::UndoOutcome {
            transaction_id: tx_id,
            restored_state: Some(before_state),
        })
    }

    /// Phase 5: reverts a recorded envelope transfer — removes the canonical
    /// record, moves the amount back to the sender and drops the id from
    /// both envelope indexes. All-or-nothing: the record must exist, still
    /// describe the entry's transfer, and both balance reversals must be
    /// representable; every check completes before any mutation.
    fn undo_transfer(
        &mut self,
        tx_id: String,
        from_id: String,
        to_id: String,
        amount: Money,
    ) -> Result<undo::UndoOutcome, UndoError> {
        // ---- validation (no mutation yet) ----
        match self.transactions.get(&tx_id) {
            None => return Err(UndoError::UnknownTransaction(tx_id.clone())),
            Some(transaction::Transaction::EnvelopeTransfer(record)) => {
                if record.from_envelope_id != from_id
                    || record.to_envelope_id != to_id
                    || record.amount != amount
                {
                    return Err(UndoError::StaleUndo);
                }
            }
            Some(_) => return Err(UndoError::UnsupportedEntry),
        }
        for env_id in [&from_id, &to_id] {
            if !self.envelopes.contains_key(env_id) {
                return Err(UndoError::UnknownEnvelope(env_id.clone()));
            }
        }
        // Pre-compute both reversals with checked arithmetic.
        let from_new = self
            .envelopes
            .get(&from_id)
            .ok_or_else(|| UndoError::UnknownEnvelope(from_id.clone()))?
            .actual_amount
            .checked_add(&amount)
            .ok_or(UndoError::Overflow)?;
        let to_new = self
            .envelopes
            .get(&to_id)
            .ok_or_else(|| UndoError::UnknownEnvelope(to_id.clone()))?
            .actual_amount
            .checked_sub(&amount)
            .ok_or(UndoError::Overflow)?;

        // ---- mutate ----
        if let Some(env) = self.envelopes.get_mut(&from_id) {
            env.actual_amount = from_new;
            env.transaction_ids.retain(|id| id != &tx_id);
        }
        if let Some(env) = self.envelopes.get_mut(&to_id) {
            env.actual_amount = to_new;
            env.transaction_ids.retain(|id| id != &tx_id);
        }
        self.transactions.remove(&tx_id);
        self.undo_stack.pop();
        Ok(undo::UndoOutcome {
            transaction_id: tx_id,
            restored_state: None,
        })
    }

    /// Phase 5: reverts a recorded balance adjustment — removes the canonical
    /// record, subtracts the signed delta from the envelope balance and
    /// drops the id from the envelope index. Same all-or-nothing discipline
    /// as [`Self::undo_transfer`].
    fn undo_adjustment(
        &mut self,
        tx_id: String,
        env_id: String,
        amount: Money,
    ) -> Result<undo::UndoOutcome, UndoError> {
        // ---- validation (no mutation yet) ----
        match self.transactions.get(&tx_id) {
            None => return Err(UndoError::UnknownTransaction(tx_id.clone())),
            Some(transaction::Transaction::BalanceAdjustment(record)) => {
                if record.envelope_id != env_id || record.amount != amount {
                    return Err(UndoError::StaleUndo);
                }
            }
            Some(_) => return Err(UndoError::UnsupportedEntry),
        }
        if !self.envelopes.contains_key(&env_id) {
            return Err(UndoError::UnknownEnvelope(env_id.clone()));
        }
        // Pre-computed with checked arithmetic.
        let new_balance = self
            .envelopes
            .get(&env_id)
            .ok_or_else(|| UndoError::UnknownEnvelope(env_id.clone()))?
            .actual_amount
            .checked_sub(&amount)
            .ok_or(UndoError::Overflow)?;

        // ---- mutate ----
        if let Some(env) = self.envelopes.get_mut(&env_id) {
            env.actual_amount = new_balance;
            env.transaction_ids.retain(|id| id != &tx_id);
        }
        self.transactions.remove(&tx_id);
        self.undo_stack.pop();
        Ok(undo::UndoOutcome {
            transaction_id: tx_id,
            restored_state: None,
        })
    }

    /// Phase 4: replaces the allocation plan of an already-assigned or
    /// ignored transaction (reassignment) or returns it to the pending
    /// queue (`plan == None`, unassignment). All validation happens in
    /// `Account::reassign_transaction` / `Account::unassign_transaction`
    /// BEFORE this runs; the balance checks below are re-checked so the
    /// method is safe on its own, but on any error nothing is mutated.
    ///
    /// Effects: the old allocation is removed from its envelopes (balance
    /// and index), the new plan is applied (balance, index, attribution on
    /// the canonical record), the ignore bucket and the pending queue are
    /// updated as needed, the note follows `note_change`, and an
    /// `Assignment` undo entry is pushed (stack capped at 50).
    pub(crate) fn replace_assignment(
        &mut self,
        tx_id: &str,
        plan: Option<&AssignPlan>,
        user: Option<&str>,
        now_rfc3339: &str,
        note_change: NoteChange,
    ) -> Result<(), AssignError> {
        // ---- validation & snapshot (no mutation yet) ------------------
        let tx = self
            .transactions
            .get(tx_id)
            .ok_or_else(|| AssignError::UnknownTransaction(tx_id.to_string()))?;
        let transaction::Transaction::Bank(bank) = tx else {
            return Err(AssignError::NotPending(tx_id.to_string()));
        };
        let amount = bank.amount;
        let before_state = self
            .state_of(tx_id)
            .ok_or_else(|| AssignError::NotPending(tx_id.to_string()))?;
        if before_state == TxState::Pending {
            return Err(AssignError::NotAssigned(tx_id.to_string()));
        }
        let before_allocations: BTreeMap<String, Money> = bank
            .allocations
            .iter()
            .map(|(k, v)| (k.clone(), v.amount))
            .collect();
        let before_details = if before_state == TxState::Assigned {
            Some(bank.allocations.clone())
        } else {
            None
        };
        let before_note = current_note(tx);

        // Envelope existence for the new plan.
        if let Some(plan) = plan {
            for (env_id, _) in &plan.shares {
                if !self.envelopes.contains_key(env_id) {
                    return Err(AssignError::UnknownEnvelope(env_id.clone()));
                }
            }
        }
        // Net balance deltas, checked before any mutation.
        let mut deltas: BTreeMap<String, Money> = BTreeMap::new();
        for (env_id, amt) in &before_allocations {
            let slot = deltas.entry(env_id.clone()).or_insert(Money::ZERO);
            *slot = slot.checked_sub(amt).ok_or_else(|| {
                AssignError::OverflowOrInvalid("balance delta overflow".to_string())
            })?;
        }
        if let Some(plan) = plan {
            for (env_id, share) in &plan.shares {
                let slot = deltas.entry(env_id.clone()).or_insert(Money::ZERO);
                *slot = slot.checked_add(share).ok_or_else(|| {
                    AssignError::OverflowOrInvalid("balance delta overflow".to_string())
                })?;
            }
        }
        for (env_id, delta) in &deltas {
            let env = self
                .envelopes
                .get(env_id)
                .ok_or_else(|| AssignError::UnknownEnvelope(env_id.clone()))?;
            env.actual_amount.checked_add(delta).ok_or_else(|| {
                AssignError::OverflowOrInvalid("envelope balance overflow".to_string())
            })?;
        }
        let mut ignore_actual = self.ignore.actual_amount;
        if before_state == TxState::Ignored {
            ignore_actual = ignore_actual.checked_sub(&amount).ok_or_else(|| {
                AssignError::OverflowOrInvalid("ignore bucket overflow".to_string())
            })?;
        }
        if let Some(plan) = plan {
            if plan.ignore {
                ignore_actual = ignore_actual.checked_add(&amount).ok_or_else(|| {
                    AssignError::OverflowOrInvalid("ignore bucket overflow".to_string())
                })?;
            }
        }

        // ---- mutate ----------------------------------------------------
        // 1. Leave the ignore bucket if we were ignoring.
        if before_state == TxState::Ignored {
            if let Some(pos) = self
                .ignore
                .transaction_ids
                .iter()
                .position(|id| id == tx_id)
            {
                self.ignore.transaction_ids.remove(pos);
                if pos < self.ignore.allocations.len() {
                    self.ignore.allocations.remove(pos);
                }
            }
        }
        // 2. Envelope balances (net deltas; pre-checked above).
        for (env_id, delta) in &deltas {
            if *delta == Money::ZERO {
                continue;
            }
            if let Some(env) = self.envelopes.get_mut(env_id) {
                env.actual_amount = env.actual_amount.checked_add(delta).ok_or_else(|| {
                    AssignError::OverflowOrInvalid("envelope balance overflow".to_string())
                })?;
            }
        }
        // 3. Envelope indexes: drop the id where the old plan allocated it
        //    and the new plan does not; add it where the new plan does.
        //    (Unassignment, `plan == None`, only removes.)
        let new_ids: Vec<&str> = match plan {
            Some(plan) if !plan.ignore => plan.shares.iter().map(|(id, _)| id.as_str()).collect(),
            _ => Vec::new(),
        };
        for env_id in before_allocations.keys() {
            if !new_ids.contains(&env_id.as_str()) {
                if let Some(env) = self.envelopes.get_mut(env_id) {
                    env.transaction_ids.retain(|id| id != tx_id);
                }
            }
        }
        if let Some(plan) = plan {
            if !plan.ignore {
                for (env_id, _) in &plan.shares {
                    if let Some(env) = self.envelopes.get_mut(env_id) {
                        if !env.transaction_ids.iter().any(|id| id == tx_id) {
                            env.transaction_ids.push(tx_id.to_string());
                        }
                    }
                    self.sort_transaction_ids(env_id);
                }
            }
        }
        // 4. Canonical record: replace the allocation map (empty for the
        //    ignore convention), with attribution on the new shares.
        if let Some(tx) = self.transactions.get_mut(tx_id) {
            if let Some(map) = tx.bank_allocations_mut() {
                map.clear();
                if let Some(plan) = plan {
                    if !plan.ignore {
                        for (env_id, share) in &plan.shares {
                            map.insert(
                                env_id.clone(),
                                transaction::EnvelopeAllocation {
                                    amount: *share,
                                    assigned_by: user.map(str::to_string),
                                    assigned_at: Some(now_rfc3339.to_string()),
                                },
                            );
                        }
                    }
                }
            }
            match note_change {
                NoteChange::Leave => {}
                NoteChange::Set(note) => match tx {
                    transaction::Transaction::Bank(b) => b.note = note,
                    transaction::Transaction::EnvelopeTransfer(t) => t.note = note,
                    transaction::Transaction::BalanceAdjustment(t) => t.note = note,
                },
            }
        }
        // 5. Ignore bucket: reference + balance for a new ignore routing;
        //    unassignment returns the id to the pending queue instead.
        if let Some(plan) = plan {
            if plan.ignore {
                self.ignore.push_allocation(tx_id.to_string(), amount);
            }
        } else {
            self.pending_transaction_ids.push(tx_id.to_string());
            self.sort_pending_transaction_ids();
        }
        self.ignore.actual_amount = ignore_actual;
        // 6. Undo entry (details let undo restore attribution).
        let after_allocations: BTreeMap<String, Money> = match plan {
            Some(plan) if !plan.ignore => plan
                .shares
                .iter()
                .map(|(id, share)| (id.clone(), *share))
                .collect(),
            _ => BTreeMap::new(),
        };
        let after_state = match plan {
            Some(plan) if plan.ignore => TxState::Ignored,
            Some(_) => TxState::Assigned,
            None => TxState::Pending,
        };
        let after_note = self
            .transactions
            .get(tx_id)
            .map(current_note)
            .unwrap_or(None);
        self.undo_stack.push(UndoEntry::Assignment {
            transaction_id: tx_id.to_string(),
            performed_by: user.map(str::to_string),
            performed_at: now_rfc3339.to_string(),
            before_state: Some(before_state),
            after_state: Some(after_state),
            before_allocations,
            after_allocations,
            before_note,
            after_note,
            before_allocation_details: before_details,
        });
        if self.undo_stack.len() > 50 {
            self.undo_stack.remove(0);
        }
        Ok(())
    }

    /// Sets or clears the note on a canonical transaction (bank or
    /// envelope-transfer). Returns `AssignError::UnknownTransaction` when
    /// the id is unknown.
    pub(crate) fn set_transaction_note(
        &mut self,
        tx_id: &str,
        note: Option<String>,
    ) -> Result<(), AssignError> {
        match self.transactions.get_mut(tx_id) {
            None => Err(AssignError::UnknownTransaction(tx_id.to_string())),
            Some(transaction::Transaction::Bank(bank)) => {
                bank.note = note;
                Ok(())
            }
            Some(transaction::Transaction::EnvelopeTransfer(transfer)) => {
                transfer.note = note;
                Ok(())
            }
            Some(transaction::Transaction::BalanceAdjustment(adjustment)) => {
                adjustment.note = note;
                Ok(())
            }
        }
    }

    /// Adds a new vope to the Portfolio.
    ///
    /// Returns `Ok(())` on success. The envelope id is the slug of the name
    /// (collision-suffixed with `_2`, `_3`, ...); the id is stable across
    /// later renames.
    ///
    /// Returns `Err(InvalidInput)` if the vope name is a duplicate — this
    /// includes the ignore-bucket spellings ("Ignore"/"Ignored", case
    /// insensitive), which [`Self::contains`] treats as existing.
    pub fn add_vope(&mut self, name: &str, budget: Money) -> Result<(), Box<dyn error::Error>> {
        if self.contains(name) {
            // Duplicate name (or reserved ignore spelling)
            Err(Box::new(std::io::Error::from(ErrorKind::InvalidInput)))
        } else {
            // Allowed. Budgeted total is derived, so there is no cache to bump.
            let mut used: HashSet<String> = self.envelopes.keys().cloned().collect();
            let id = envelope::unique_slug_id(name, &mut used);
            self.envelopes
                .insert(id, envelope::Envelope::new(name.to_string(), budget));
            Ok(())
        }
    }

    /// Removes a Vope from the Portfolio.
    ///
    /// Returns `Ok(())` on success.
    ///
    /// Returns `Err(InvalidInput)` if no such vope exists.
    /// Returns `Err(InvalidData)` if the vope balance is not $0.
    ///
    /// KNOWN-BUG (briefing B4): `get_vope_pos` is still `todo!()`, so this
    /// panics today. Phase 4.
    pub fn remove_vope(&mut self, name: &str) -> Result<(), Box<dyn error::Error>> {
        let pos = self.get_vope_pos(name);
        match pos {
            Some(ind) => {
                // Unwrap and remove are okay - we just checked for existence
                if self
                    .envelopes
                    .get_index(ind)
                    .unwrap()
                    .1
                    .actual_amount
                    .is_zero()
                {
                    self.envelopes.shift_remove_index(ind);
                    Ok(())
                } else {
                    Err(Box::new(std::io::Error::from(ErrorKind::InvalidData)))
                }
            }
            None => Err(Box::new(std::io::Error::from(ErrorKind::InvalidInput))),
        }
    }

    /// Moves `amount` from one envelope's persisted actual balance to another's.
    ///
    /// Compatibility adapter (Phase 2 scope): transfers adjust balances only.
    /// They deliberately create **no** canonical transaction record (the
    /// `envelope_transfer` variant exists for Phase 3) and touch no budgets
    /// (v1 semantics, preserved). Holdings are derived, so they stay
    /// consistent automatically.
    pub fn transfer_holdings(
        &mut self,
        from_name: &str,
        dest_name: &str,
        amount: Money,
    ) -> Result<(), Box<dyn error::Error>> {
        // Phase 1 fix (briefing B11): validate BOTH names BEFORE moving any
        // money. Previously the source was debited first and the destination
        // looked up afterwards, so a bad destination silently destroyed the
        // amount from the source vope.
        let from_exists = self
            .envelopes
            .values()
            .any(|v| v.name.eq_ignore_ascii_case(from_name));
        if !from_exists {
            return Err(Box::new(std::io::Error::from(ErrorKind::InvalidData)));
        }

        let dest_exists = self
            .envelopes
            .values()
            .any(|v| v.name.eq_ignore_ascii_case(dest_name));
        if !dest_exists {
            return Err(Box::new(std::io::Error::from(ErrorKind::InvalidData)));
        }

        // Both vopes exist: move the money. Only `actual_amount` is touched
        // (Vopes semantics: budgets are unaffected by transfers). No
        // transaction record is created — transfers are balance adjustments,
        // and Phase 2 forbids inventing historical transfer records.
        let from = self
            .envelopes
            .values_mut()
            .find(|v| v.name.eq_ignore_ascii_case(from_name))
            .unwrap(); // safe: existence checked above
        from.actual_amount -= amount;

        let dest = self
            .envelopes
            .values_mut()
            .find(|v| v.name.eq_ignore_ascii_case(dest_name))
            .unwrap(); // safe: existence checked above
        dest.actual_amount += amount;

        // Holdings are derived in v2; nothing to recalculate.
        Ok(())
    }

    /// Given a set of Transactions, returns a list removing all duplicates
    /// (within the input and against the canonical collection, which already
    /// includes transactions routed to the Ignore bucket).
    ///
    /// Lookup is by fingerprint id ([`crate::fingerprint::transaction_id`]),
    /// which is derived from the record's content — equivalent to the old
    /// content-equality scan, and it also filters rows already present in the
    /// Ignore bucket or the pending queue ([`Self::contains_transaction`]).
    pub fn clean_transaction_list(&self, list: &mut Vec<transaction::Transaction>) {
        // Remove any duplicates in the input
        list.sort();
        list.dedup();

        // Remove anything already catalogued (envelopes and ignore bucket
        // both reference the same canonical records).
        list.retain(|t| !self.contains_transaction(&t.fingerprint_id()));
    }

    /// Distributes `trans` across the named envelopes (and/or the Ignore
    /// bucket) using exact integer largest-remainder splitting.
    ///
    /// * All names are validated (case-insensitively, including ignore-bucket
    ///   spellings) before any mutation.
    /// * `even_weight` splits evenly. Otherwise `names[i].1` is a float
    ///   weight (UI-only, transient — not stored money), converted to integer
    ///   thousandths and clamped at zero. If the weights sum to zero, the
    ///   split falls back to even (v1 produced NaN deposits in this case).
    /// * The canonical record is created once (keyed by its fingerprint id)
    ///   or reused if a record with the same content already exists. Each
    ///   target gets one allocation; allocations always sum exactly to the
    ///   amount.
    pub fn assign_transaction(
        &mut self,
        names: &[(&str, f32)],
        trans: &transaction::Transaction,
        even_weight: bool,
    ) -> Result<(), Box<dyn error::Error>> {
        if names.is_empty() {
            return Err(Box::new(std::io::Error::from(ErrorKind::InvalidInput)));
        }

        // Validate all names BEFORE mutating anything.
        for (n, _w) in names {
            if !self.contains(n) {
                return Err(Box::new(std::io::Error::from(ErrorKind::InvalidData)));
            }
        }

        // Integer weights: thousandths, clamped at zero.
        let mut weights: Vec<i128> = if even_weight {
            names.iter().map(|_| 1).collect()
        } else {
            names
                .iter()
                .map(|(_n, w)| {
                    let scaled = (*w as f64 * 1000.0).round();
                    if scaled.is_nan() {
                        0
                    } else {
                        scaled as i128
                    }
                })
                .map(|w| w.max(0))
                .collect()
        };
        if weights.iter().sum::<i128>() == 0 {
            // Degenerate weights (e.g. the GUI's Ignore button alone): even
            // split. v1 divided by a zero total here and produced NaN.
            weights = names.iter().map(|_| 1).collect();
        }

        let shares = split_amount_minor(trans.amount().minor_units(), &weights);

        // Catalogue the canonical record under its fingerprint id (create or
        // reuse by content — the fingerprint is derived from the content).
        let canonical_id = trans.fingerprint_id();
        if !self.transactions.contains_key(&canonical_id) {
            self.transactions
                .insert(canonical_id.clone(), trans.clone());
        }
        // A transaction leaves the pending queue as soon as it is assigned
        // (Phase 3 queue semantics; the legacy path honors it too).
        self.pending_transaction_ids
            .retain(|id| id != &canonical_id);

        // Apply allocations. Overflow here is physically impossible (it would
        // require a balance within one share of i64::MAX minor units, i.e.
        // ~$9.2 quadrillion); plain operators are used deliberately.
        for ((name, _w), share) in names.iter().zip(shares.iter()) {
            let amount = Money::from_minor_units(*share);
            if self.is_ignore_name(name) {
                self.ignore.push_allocation(canonical_id.clone(), amount);
                self.ignore.actual_amount += amount;
            } else {
                let env_id = self
                    .envelopes
                    .iter()
                    .find(|(_, v)| v.name.eq_ignore_ascii_case(name))
                    .map(|(id, _)| id.clone())
                    .unwrap(); // safe: validated above
                {
                    let env = self.envelopes.get_mut(&env_id).unwrap();
                    if !env.transaction_ids.contains(&canonical_id) {
                        env.transaction_ids.push(canonical_id.clone());
                    }
                    env.actual_amount += amount;
                }
                self.sort_transaction_ids(&env_id);

                let alloc = transaction::EnvelopeAllocation {
                    amount,
                    assigned_by: None,
                    assigned_at: None,
                };
                self.transactions
                    .get_mut(&canonical_id)
                    .unwrap()
                    .bank_allocations_mut()
                    .expect("assign_transaction catalogues bank transactions")
                    .insert(env_id, alloc);
            }
        }

        Ok(())
    }

    /// History of an envelope, in `(date, id)` order, resolved from the
    /// canonical collection. Exact, case-sensitive name match (v1 semantics);
    /// returns an error for unknown names or dangling references.
    pub fn get_vope_history(
        &self,
        name: &str,
    ) -> Result<Vec<transaction::Transaction>, Box<dyn error::Error>> {
        let v = self
            .envelopes
            .values()
            .find(|v| v.name == name)
            .ok_or_else(|| Box::new(std::io::Error::from(ErrorKind::InvalidInput)))?;

        let mut out = Vec::with_capacity(v.transaction_ids.len());
        for id in &v.transaction_ids {
            let t = self.transactions.get(id).ok_or_else(|| {
                Box::new(std::io::Error::new(
                    ErrorKind::InvalidData,
                    format!("dangling transaction reference {:?} in vope {:?}", id, name),
                ))
            })?;
            out.push(t.clone());
        }
        Ok(out)
    }

    /// Phase 5: the envelope's history as display-ready rows, in
    /// `(date, id)` order (the order [`Self::sort_transaction_ids`] keeps
    /// the index in). Each row carries its signed balance impact on the
    /// queried envelope and a running balance; on validation-clean files the
    /// last row's `balance_after` equals the envelope's persisted
    /// `actual_amount`. Exact, case-sensitive envelope id lookup. The Ignore
    /// bucket is not an envelope and is not covered.
    ///
    /// Phase 6c: rows also carry `note`, `at`, `split_count`,
    /// `total_amount` and `counterparty`. The `actor` column falls back to
    /// the raw user id here (display-name and username resolution needs the
    /// account's user table); use [`crate::Account::envelope_history`] for
    /// fully resolved rows.
    pub fn envelope_history(&self, envelope_id: &str) -> Result<Vec<HistoryRow>, HistoryError> {
        self.envelope_history_with_users(envelope_id, None)
    }

    /// Phase 6c: [`Self::envelope_history`] with actor resolution. When
    /// `users` is given, every row's `actor` is resolved from the record's
    /// attribution (display name, else username, else the raw user id);
    /// `None` leaves `actor` unset.
    pub(crate) fn envelope_history_with_users(
        &self,
        envelope_id: &str,
        users: Option<&BTreeMap<String, crate::User>>,
    ) -> Result<Vec<HistoryRow>, HistoryError> {
        let env = self
            .envelopes
            .get(envelope_id)
            .ok_or_else(|| HistoryError::UnknownEnvelope(envelope_id.to_string()))?;
        let mut rows = Vec::with_capacity(env.transaction_ids.len());
        let mut balance = env.opening_balance_minor;
        for id in &env.transaction_ids {
            let tx = self
                .transactions
                .get(id)
                .ok_or_else(|| HistoryError::DanglingReference {
                    transaction_id: id.clone(),
                    envelope_id: envelope_id.to_string(),
                })?;
            let seed = match tx {
                transaction::Transaction::Bank(bank) => {
                    let alloc = bank.allocations.get(envelope_id).ok_or_else(|| {
                        HistoryError::DanglingReference {
                            transaction_id: id.clone(),
                            envelope_id: envelope_id.to_string(),
                        }
                    })?;
                    let split_count = bank.allocations.len().max(1);
                    RowSeed {
                        kind: HistoryKind::Bank,
                        date: bank.date,
                        description: bank.description.clone(),
                        amount: alloc.amount,
                        note: bank.note.clone(),
                        actor_id: alloc.assigned_by.clone(),
                        at: parse_utc_timestamp(alloc.assigned_at.as_deref()),
                        split_count,
                        total_amount: if split_count > 1 {
                            Some(bank.amount)
                        } else {
                            None
                        },
                        counterparty: None,
                    }
                }
                transaction::Transaction::EnvelopeTransfer(t) => {
                    // A clean file indexes a transfer only under the
                    // envelopes it touches; `else` is the receiving side.
                    let (amount, counterparty_id) = if t.from_envelope_id == envelope_id {
                        (
                            t.amount.checked_neg().ok_or(HistoryError::Overflow)?,
                            t.to_envelope_id.clone(),
                        )
                    } else {
                        (t.amount, t.from_envelope_id.clone())
                    };
                    RowSeed {
                        kind: HistoryKind::Transfer,
                        date: t.date,
                        description: t.description.clone(),
                        amount,
                        note: t.note.clone(),
                        actor_id: t.performed_by.clone(),
                        at: parse_utc_timestamp(Some(t.performed_at.as_str())),
                        split_count: 1,
                        total_amount: None,
                        counterparty: Some(self.envelope_display_name(&counterparty_id)),
                    }
                }
                transaction::Transaction::BalanceAdjustment(t) => RowSeed {
                    kind: HistoryKind::Adjustment,
                    date: t.date,
                    description: t.description.clone(),
                    amount: t.amount,
                    note: t.note.clone(),
                    actor_id: t.performed_by.clone(),
                    at: parse_utc_timestamp(Some(t.performed_at.as_str())),
                    split_count: 1,
                    total_amount: None,
                    counterparty: None,
                },
            };
            balance = balance
                .checked_add(&seed.amount)
                .ok_or(HistoryError::Overflow)?;
            rows.push(HistoryRow {
                transaction_id: id.clone(),
                kind: seed.kind,
                date: seed.date,
                description: seed.description,
                amount: seed.amount,
                balance_after: balance,
                note: seed.note,
                actor: resolve_actor(users, seed.actor_id.as_deref()),
                at: seed.at,
                split_count: seed.split_count,
                total_amount: seed.total_amount,
                counterparty: seed.counterparty,
            });
        }
        Ok(rows)
    }

    // ------------------------------------------------------------------
    // Phase 6c: envelope management (add / rename / budget / remove)
    // ------------------------------------------------------------------
    //
    // Every operation validates fully before mutating, so a refusal leaves
    // the portfolio byte-identical. None of them writes an undo entry; the
    // public wrappers on `Account` document this as well.

    /// Appends a new envelope at the end of the display order with the
    /// given (trimmed) name and budget, balance and opening balance zero
    /// and no transactions. The id is the collision-free slug of the name
    /// (same rule as migration: `_2`, `_3`, ... on collision, `envelope`
    /// when the name has no alphanumerics).
    ///
    /// Refusals (checked in this order): [`EnvelopeError::EmptyName`],
    /// [`EnvelopeError::NegativeBudget`],
    /// [`EnvelopeError::DuplicateName`] (case-insensitive against every
    /// existing envelope and the Ignore bucket's name).
    pub(crate) fn add_envelope(
        &mut self,
        name: &str,
        budget: Money,
    ) -> Result<String, envelope::EnvelopeError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(envelope::EnvelopeError::EmptyName);
        }
        if budget.minor_units() < 0 {
            return Err(envelope::EnvelopeError::NegativeBudget);
        }
        if self.name_taken(trimmed, None) {
            return Err(envelope::EnvelopeError::DuplicateName(trimmed.to_string()));
        }
        let mut used: HashSet<String> = self.envelopes.keys().cloned().collect();
        let id = envelope::unique_slug_id(trimmed, &mut used);
        self.envelopes.insert(
            id.clone(),
            envelope::Envelope::new(trimmed.to_string(), budget),
        );
        Ok(id)
    }

    /// Sets an envelope's display name (trimmed). The id never changes, so
    /// indexes and allocations keep working. Renaming to one's own current
    /// name in a different case is allowed (the comparison excludes the
    /// envelope itself); any other case-insensitive collision with another
    /// envelope or the Ignore bucket's name is refused.
    pub(crate) fn rename_envelope(
        &mut self,
        envelope_id: &str,
        new_name: &str,
    ) -> Result<(), envelope::EnvelopeError> {
        if envelope_id == vope::IGNORE_BUCKET_ID {
            return Err(envelope::EnvelopeError::CannotModifyIgnore { action: "rename" });
        }
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(envelope::EnvelopeError::EmptyName);
        }
        if !self.envelopes.contains_key(envelope_id) {
            return Err(envelope::EnvelopeError::UnknownEnvelope(
                envelope_id.to_string(),
            ));
        }
        if self.name_taken(trimmed, Some(envelope_id)) {
            return Err(envelope::EnvelopeError::DuplicateName(trimmed.to_string()));
        }
        if let Some(env) = self.envelopes.get_mut(envelope_id) {
            env.name = trimmed.to_string();
        }
        Ok(())
    }

    /// Sets an envelope's persisted monthly budget (must be non-negative).
    pub(crate) fn set_envelope_budget(
        &mut self,
        envelope_id: &str,
        budget: Money,
    ) -> Result<(), envelope::EnvelopeError> {
        if envelope_id == vope::IGNORE_BUCKET_ID {
            return Err(envelope::EnvelopeError::CannotModifyIgnore {
                action: "set the budget of",
            });
        }
        if budget.minor_units() < 0 {
            return Err(envelope::EnvelopeError::NegativeBudget);
        }
        match self.envelopes.get_mut(envelope_id) {
            Some(env) => {
                env.budget = budget;
                Ok(())
            }
            None => Err(envelope::EnvelopeError::UnknownEnvelope(
                envelope_id.to_string(),
            )),
        }
    }

    /// Deletes an empty envelope: only allowed when its balance is zero
    /// AND it references no transactions (otherwise
    /// [`EnvelopeError::NotEmpty`]). The rest of the envelopes keep their
    /// order. Deleting also clears the ENTIRE undo stack, so no undo entry
    /// can reference a missing envelope (documented; the GUI warns about
    /// it in the confirmation dialog).
    pub(crate) fn remove_envelope(
        &mut self,
        envelope_id: &str,
    ) -> Result<(), envelope::EnvelopeError> {
        if envelope_id == vope::IGNORE_BUCKET_ID {
            return Err(envelope::EnvelopeError::CannotModifyIgnore { action: "delete" });
        }
        if !self.envelopes.contains_key(envelope_id) {
            return Err(envelope::EnvelopeError::UnknownEnvelope(
                envelope_id.to_string(),
            ));
        }
        let env = &self.envelopes[envelope_id];
        if !env.actual_amount.is_zero() || !env.transaction_ids.is_empty() {
            return Err(envelope::EnvelopeError::NotEmpty);
        }
        self.envelopes.shift_remove(envelope_id);
        self.undo_stack.clear();
        Ok(())
    }

    /// Case-insensitive name availability: true when `name` matches the
    /// Ignore bucket's name or any envelope's name — except the envelope
    /// with id `exclude_id` (used by rename, which may keep its own name
    /// in a different case).
    fn name_taken(&self, name: &str, exclude_id: Option<&str>) -> bool {
        self.ignore.name.eq_ignore_ascii_case(name)
            || self.envelopes.iter().any(|(id, env)| {
                Some(id.as_str()) != exclude_id && env.name.eq_ignore_ascii_case(name)
            })
    }

    /// Display name of an envelope id, falling back to the id itself when
    /// the envelope is gone (used for transfer counterparties).
    fn envelope_display_name(&self, envelope_id: &str) -> String {
        self.envelopes
            .get(envelope_id)
            .map(|env| env.name.clone())
            .unwrap_or_else(|| envelope_id.to_string())
    }

    pub fn sort_vope(&mut self) {
        todo!()
    }

    pub fn move_vope(&mut self) {
        todo!()
    }

    // ------------------------------------------------------------------
    // Helpers
    // ------------------------------------------------------------------

    /*
     * Checks for if the vope exists
     */
    fn contains(&self, name: &str) -> bool {
        self.is_ignore_name(name)
            || self
                .envelopes
                .values()
                .any(|v| v.name.eq_ignore_ascii_case(name))
    }

    /// Routing predicate: matches the Ignore bucket's actual name or the
    /// canonical constant, case-insensitively (legacy spellings included).
    fn is_ignore_name(&self, name: &str) -> bool {
        name.eq_ignore_ascii_case(&self.ignore.name)
            || name.eq_ignore_ascii_case(IGNORE_BUCKET_NAME)
            // Legacy default spelling from the pre-v2 `Portfolio::new`.
            || name.eq_ignore_ascii_case("Ignored")
    }

    fn get_vope_pos(&self, _name: &str) -> Option<usize> {
        // KNOWN-BUG (briefing B4): still todo!(); remove_vope panics. Phase 4.
        todo!()
    }

    /// Re-sorts one envelope's `transaction_ids` ascending by
    /// `(date, id)`. Ids missing from the canonical collection sort first
    /// (structural validation flags dangling references).
    fn sort_transaction_ids(&mut self, env_id: &str) {
        if let Some(env) = self.envelopes.get_mut(env_id) {
            let transactions = &self.transactions;
            env.transaction_ids.sort_by(|a, b| {
                let da = transactions.get(a).map(|t| t.date());
                let db = transactions.get(b).map(|t| t.date());
                da.cmp(&db).then_with(|| a.cmp(b))
            });
        }
    }
}

/// Exact largest-remainder split of `amount_minor` across integer `weights`.
///
/// Uses floor division so negative amounts behave symmetrically, then hands
/// the leftover minor units to the largest remainders (ties: earliest index).
/// The result always sums exactly to `amount_minor`. `weights` must not be
/// empty and must not sum to zero (callers guarantee this).
pub(crate) fn split_amount_minor(amount_minor: i64, weights: &[i128]) -> Vec<i64> {
    let total: i128 = weights.iter().sum();
    debug_assert!(total > 0);
    let amount = amount_minor as i128;

    let mut shares: Vec<i128> = Vec::with_capacity(weights.len());
    let mut rems: Vec<i128> = Vec::with_capacity(weights.len());
    for w in weights {
        let prod = amount * w; // i128: safe for any i64 amount and sane weights
        shares.push(prod.div_euclid(total));
        rems.push(prod.rem_euclid(total));
    }

    let distributed: i128 = shares.iter().sum();
    let mut deficit = amount - distributed; // in [0, weights.len())

    let mut order: Vec<usize> = (0..rems.len()).collect();
    order.sort_by(|&a, &b| rems[b].cmp(&rems[a]).then(a.cmp(&b)));
    for &i in &order {
        if deficit == 0 {
            break;
        }
        shares[i] += 1;
        deficit -= 1;
    }

    shares.into_iter().map(|s| s as i64).collect()
}

impl std::fmt::Display for Portfolio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "Budgeted: {}\nHoldings: {}\n",
            self.view_budgeted(),
            self.view_holdings()
        )?;

        for v in self.envelopes.values() {
            writeln!(f, "  {} | {} | {}\n", v.name, v.actual_amount, v.budget)?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn largest_remainder_sums_exactly() {
        // Positive amount, even split: leftover goes to the first envelope.
        assert_eq!(split_amount_minor(1000, &[1, 1, 1]), vec![334, 333, 333]);
        // Negative amount, even split.
        assert_eq!(
            split_amount_minor(-1001, &[1, 1, 1]),
            vec![-333, -334, -334]
        );
        // Weighted, exact.
        assert_eq!(split_amount_minor(-3000, &[2, 1]), vec![-2000, -1000]);
        // Weighted with remainder.
        assert_eq!(split_amount_minor(100, &[1, 1]), vec![50, 50]);
        // Zero amount.
        assert_eq!(split_amount_minor(0, &[3, 1]), vec![0, 0]);
    }
}
