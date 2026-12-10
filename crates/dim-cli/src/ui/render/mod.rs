pub mod fullscreen;
pub mod markdown;
pub mod osc8;
pub mod panel;
pub mod screen;
#[cfg(test)]
pub mod testterm;

pub use fullscreen::FullScreen;
pub use screen::{Frame, Overlay, Screen};

pub fn live_row_budget(rows: usize, history: usize) -> usize {
    rows.saturating_sub(history).max(rows.min(8)).max(1)
}
