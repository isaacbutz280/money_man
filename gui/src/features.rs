pub mod acc_table;
mod menu_bar;
pub mod piechart;
pub mod vope_hist;
pub mod welcome_msg;
pub use menu_bar::Menu;

// NOTE: the eframe_template `View`/`Feature` traits that used to live here had
// no implementations anywhere in this repo and were removed in Phase 1 to keep
// release builds (`deny(warnings)`) clean.
