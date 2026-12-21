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

## Adding Envelopes

Begin by navigating to the 'Vope Mgr' tab. Adding the '+' button allows new envelopes to be created. There will already be a default envelope of 'Saftey'. Add as many as desired, giving each a unique name! Use the 'edit' button to delete envelopes. Don't delete the 'Saftey' envelope!

## Categorize!

Categorize your transactions by clicking 'start' under the 'Assign' tab. You will be prompted to select one or more '.csv' files containing transactions to be categorized (see [Transactions CSV format](#transactions-csv-format) for details). The details will appear at the top of the page, and a cateogry to assign the transaction can be selected. Click the '->' button to categorize the transaction! You can see the envelope 'Actual' value be adjusted on the right side.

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
