# Money Man

A budgeting app based on the Envelope budgeting method.

## Getting started

To begin, make sure Rust and Cargo are installed - https://www.rust-lang.org/tools/install

Make sure to ensure cargo is installed by running `cargo --version` in a Command Prompt.

### Windows

* From [Tags](https://github.com/isaacbutz280/money_man/tags), select the lastest version. NOTE - must be version v.0.2.0 or later.
* Download the zip file associated with the tag.
* Naviagte to the Downloads folder in file explorer and find 'money_man-X.X.X.zip', where 'X.X.X' is the version number.
* Extract the zip to any temporary location. C:\Users\<Username>\Downloads\ is recommended.
* In this temporary location should now be a 'money_man-X.X.X' folder, open it.
* Run the 'install.bat' script. This will build the application and create a desktop shortcut.
* Start budgeting!

### Linux
Not supported at the moment!

### MacOS
Not supported at the moment!

## The account file

Money Man stores everything in a single JSON file (schema version 2).

* **Default location**: `<home>/OneDrive/Documents/Finances/acc_v2.json`, so
  the account lives in your synced OneDrive folder. The welcome screen offers
  **Open from…**, **New** and **Migrate legacy file…** and points you at
  those two options whenever no default file exists yet.
* **Dated backups**: before every save, the account file is copied to
  `<directory>/<YYYY-MM-DD>_<filename>.bak` (at most one backup per day,
  never overwritten). If the backup fails, the save is aborted — the account
  file is never replaced without a backup attempt in the same session.
* The v2 format is **not readable by older Money Man versions**. If you are
  coming from a legacy `acc.json`, migrate first (below) and keep the old
  file as an archive.

## The Envelopes screen

The sidebar switches between **Home**, **Assign** and **Envelopes**.

* **New envelope…** creates an envelope (name + monthly budget).
* **Rename…**, **Edit budget…** and **Delete** manage existing envelopes;
  an envelope can only be deleted when its balance is zero and it has no
  transactions.
* **Transfer…** moves money between two envelopes; **Adjust balance…**
  corrects an envelope's recorded balance with an audit-trailed adjustment.
* Selecting an envelope shows its transaction history (date, description,
  amount) in the right-hand panel.
* The sidebar also carries the **Undo** section (up to 50 steps) and, while
  a save is failing, a **Retry save** button.

## Importing transactions (CSV)

On the **Assign** screen, **Import CSV…** opens a multi-select file picker.
Money Man reads the bank's raw export files directly — no pre-processing
script needed (see [Transactions CSV format](#transactions-csv-format)).
Imported rows that are already known (same date + description + amount) are
counted, never duplicated; bad rows are reported individually and never abort
the rest of the file. Pending rows are skipped.

## Assigning transactions

Also on the **Assign** screen: select one or more envelopes, pick a split
mode and confirm with **Assign**.

* **Split evenly** — the amount is divided equally between the selected
  envelopes (leftover cents go to the first envelope by id).
* **Split by budget share** — the amount is divided proportionally to the
  selected envelopes' budgets. The live preview shows each envelope's
  percentage and dollar share; envelopes with a zero budget are flagged
  `(no budget)`, and a selection without any budgeted envelope is refused
  with a readable error.
* **Specific amounts** — type the exact amount for each selected envelope.

The preview updates live and money math is exact integer cents throughout;
every assignment is atomic (all envelopes or none) and undoable. The
**Ignore** button parks a transaction in the Ignore bucket instead.

## Migrating a legacy account file

Two ways to convert an old (pre-v2) `acc.json`:

* **In the app**: welcome screen → **Migrate legacy file…** → pick the
  legacy file. Money Man writes `<source stem>_v2.json` next to it, prints a
  migration report and offers to open the result. By default every legacy
  transaction is archived into the Ignore bucket while each envelope keeps
  its stored balance and budget, so re-importing the old bank CSVs shows
  nothing as new.
* **From the command line**:

  ```
  cargo run --release -p app --example migrate_report -- --history archive <legacy.json> <new.json>
  ```

  (`--history preserve` keeps the older allocation-preserving behavior;
  `--check-csv <file>...` dry-run classifies CSV rows against the migrated
  account without saving.)

See [docs/migrating-to-v2.md](docs/migrating-to-v2.md) for the full step-by-step
guide. Never point either tool at your live account file — work on a copy.

## Additional information

### Transactions CSV format

Money Man reads the bank's raw export files directly — no pre-processing
script needed. Two layouts are recognized automatically from the header row
(columns are found by name, in any order):

**Simple format** — `Date,Description,Amount`:

| Date       | Description                               | Amount |
| -----------|-------------------------------------------|--------|
| MM/DD/YYYY | Text that doesn't contain a `\|` character | float  |

**Bank export format** — any header containing at least `Post Date`,
`Description`, `Debit` and `Credit`. Other columns (e.g. `Account Number`,
`Check`, `Balance`, `Status`, `Classification`) are ignored:

| Post Date  | Description      | Debit | Credit | Status |
| ---------- | ---------------- | ----- | ------ | ------ |
| MM/DD/YYYY | Text description | 12.34 |        | Posted |

* Debit = money spent (stored as a negative amount); Credit = money earned
  (positive). Each row must set exactly one of the two.
* If a `Status` column exists, rows whose status is `pending` (any case)
  are skipped and counted — they are never imported.
* Amounts are parsed leniently: optional `$`, thousands separators and a
  missing leading zero (`.50`) are accepted.
* CRLF line endings and a UTF-8 BOM are tolerated.
* You can import several files at once (the file picker is multi-select).
  Every row is identified by a fingerprint of date + description + amount,
  so overlapping exports are safe: already-known rows are counted, not
  duplicated, and the final result is the same in any file order.
* Bad rows (invalid date/amount, empty description, wrong column count) are
  reported individually and never abort the rest of the file.