//! egui windows for ShotCraft. Each public module's `run` owns one process's window(s):
//! the capture overlay, editor, Quick Access, pin, scrolling capture, history, settings and the welcome window.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod agents_view;
pub mod dialogs;
mod dragout;
pub mod editor;
pub mod history_view;
pub mod mac_keys;
pub mod notify;
pub mod overlay;
mod permission_card;
pub mod pin;
pub mod platform;
pub mod quick;
pub mod scrolling;
pub mod settings_view;
#[cfg(test)]
mod test_window;
pub mod theme;
pub mod welcome;
